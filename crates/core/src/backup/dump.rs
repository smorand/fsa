//! The rows of a backup: which tables, read how, written as NDJSON.

use crate::config::{ServerConfig, backend};
use crate::errors::{Result, ToolError};
use crate::storage::RelationalRegistry;
use crate::storage::rel::{Dialect, Query, RelationalTx, RowValues, SqlValue};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// The tables a backup leaves out, each with its reason. Every other declared
/// table is dumped, so a new table is saved without an edit here.
pub(crate) const EXCLUDED: &[(&str, &str)] = &[
    ("local_session", "a session must not survive a restore"),
    ("mfa_proof", "a second factor proof is part of a session"),
    ("export_links", "an export link is a short lived credential"),
    ("derived_job", "transient rebuild jobs"),
    ("conversion_job", "transient conversion jobs"),
    ("backup_run", "the history of the server that made the backup"),
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Store {
    Admin,
    Meta,
    Git,
    Oauth,
}

impl Store {
    pub const ALL: [Store; 4] = [Store::Admin, Store::Meta, Store::Git, Store::Oauth];

    pub fn name(self) -> &'static str {
        match self {
            Store::Admin => "admin",
            Store::Meta => "meta",
            Store::Git => "git",
            Store::Oauth => "oauth",
        }
    }
}

pub(crate) struct TablePlan {
    pub store: Store,
    pub table: &'static str,
    /// Column migrations included.
    pub columns: Vec<&'static str>,
    pub per_volume: bool,
}

impl TablePlan {
    pub fn file(&self) -> String {
        format!("tables/{}.{}.ndjson", self.store.name(), self.table)
    }
}

/// Every dumped table, derived from the declared schemas.
pub(crate) fn plan() -> Vec<TablePlan> {
    let mut out = Vec::new();
    for store in Store::ALL {
        let set = match store {
            Store::Admin => crate::storage::admin::schema(),
            Store::Meta => crate::storage::meta::schema(),
            Store::Git => crate::git::db::schema(),
            Store::Oauth => crate::git::oauth::persistence::schema(),
        };
        for table in set.tables {
            if EXCLUDED.iter().any(|(t, _)| *t == table.name) {
                continue;
            }
            let mut columns: Vec<&'static str> = table.columns.iter().map(|c| c.name).collect();
            for m in set.column_migrations.iter().filter(|m| m.table == table.name) {
                if !columns.contains(&m.column) {
                    columns.push(m.column);
                }
            }
            let per_volume = columns.contains(&"volume_id");
            out.push(TablePlan { store, table: table.name, columns, per_volume });
        }
    }
    out
}

/// One NDJSON file and its row count.
#[derive(Default)]
pub(crate) struct TableFile {
    pub data: Vec<u8>,
    pub rows: u64,
}

pub(crate) struct Dump {
    pub files: BTreeMap<String, TableFile>,
    /// Every project row, soft deleted ones included.
    pub projects: Vec<String>,
    /// The blob keys the rows of each project point at.
    pub referenced: BTreeMap<String, BTreeSet<String>>,
}

/// Records the blob a row points at, if its table is one that does.
fn reference(
    table: &str,
    row: &RowValues,
    out: &mut BTreeMap<String, BTreeSet<String>>,
) -> Result<()> {
    let (column, lead) = match table {
        "blob_refs" => ("sha256", ""),
        "git_objects" => ("hash", "git:"),
        _ => return Ok(()),
    };
    if let (SqlValue::Text(volume), SqlValue::Text(sha)) =
        (row.value_named("volume_id")?, row.value_named(column)?)
    {
        out.entry(volume.clone()).or_default().insert(format!("{lead}{sha}"));
    }
    Ok(())
}

fn encode(row: &RowValues) -> Result<Vec<u8>> {
    let mut out = Map::new();
    for (i, name) in row.columns().iter().enumerate() {
        let value = match row.value(i)? {
            SqlValue::Null => Value::Null,
            SqlValue::Int(v) => json!(v),
            SqlValue::Real(v) => json!(v),
            SqlValue::Text(v) => json!(v),
            SqlValue::Blob(v) => json!({"$hex": hex::encode(v)}),
        };
        out.insert(name.clone(), value);
    }
    let mut line = serde_json::to_vec(&out).map_err(|e| ToolError::internal(e.to_string()))?;
    line.push(b'\n');
    Ok(line)
}

/// One physical database and what is read from it.
#[derive(Default)]
struct Database {
    /// How to open it: a store, and the project when the file is per project.
    open: Option<(Store, String)>,
    reads: Vec<(Store, Option<String>)>,
}

/// Where a store keeps `project`, or `None` for a SQLite file that was never
/// created: opening it would create it.
fn location(config: &ServerConfig, store: Store, project: &str) -> Option<String> {
    let infra = &config.infra;
    let (kind, dsn, schema, path) = match store {
        Store::Admin => {
            let s = &infra.admin;
            (&s.backend, &s.dsn, &s.schema, config.admin_db_path())
        }
        Store::Meta => {
            let s = &infra.meta;
            (&s.backend, &s.dsn, &s.schema, config.volume_meta_path(project))
        }
        Store::Git => {
            let s = &infra.git;
            (&s.backend, &s.dsn, &s.schema, config.git_db_path(project))
        }
        Store::Oauth => {
            let s = &infra.oauth;
            (&s.backend, &s.dsn, &s.schema, config.oauth_db_path())
        }
    };
    if kind == backend::SQLITE {
        path.is_file().then(|| path.display().to_string())
    } else {
        Some(format!("{}\0{schema}", dsn.expose()))
    }
}

async fn begin(
    config: &ServerConfig,
    registry: &RelationalRegistry,
    store: Store,
    project: &str,
) -> Result<Box<dyn RelationalTx>> {
    let db = match store {
        Store::Admin => crate::storage::open_admin_db(config, registry).await?,
        Store::Meta => crate::storage::open_meta_db(config, registry, project).await?,
        Store::Git => crate::storage::open_git_db(config, registry, project).await?,
        Store::Oauth => crate::storage::open_oauth_db(config, registry).await?,
    };
    let mut tx = db.begin().await?;
    // READ COMMITTED would let two tables of one database disagree.
    if tx.dialect() == Dialect::Postgres {
        tx.execute(&Query::new("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")).await?;
    }
    Ok(tx)
}

/// Appends the rows of one table. The live columns are probed rather than the
/// schema migrated: a backup must only read, and a table recreation would drop rows.
async fn read_table(
    tx: &mut dyn RelationalTx,
    table: &TablePlan,
    project: Option<&str>,
    out: &mut TableFile,
) -> Result<Vec<RowValues>> {
    let probe = Query::new(tx.dialect().table_columns_query()).bind(table.table);
    let live: Vec<String> = tx.query(&probe).await?.iter().filter_map(|r| r.text(0).ok()).collect();
    let columns: Vec<&str> =
        table.columns.iter().copied().filter(|c| live.iter().any(|l| l == c)).collect();
    if columns.is_empty() {
        return Ok(Vec::new());
    }
    let mut sql = format!("SELECT {} FROM {}", columns.join(", "), table.table);
    if project.is_some() {
        sql.push_str(" WHERE volume_id=?1");
    }
    let mut query = Query::new(sql);
    if let Some(project) = project {
        query = query.bind(project);
    }
    let rows = tx.query(&query).await?;
    for row in &rows {
        out.data.extend(encode(row)?);
        out.rows += 1;
    }
    #[cfg(test)]
    hook::fire(table.table);
    Ok(rows)
}

/// Reads every planned table, each physical database inside one transaction.
pub(crate) async fn dump(config: &ServerConfig, registry: &RelationalRegistry) -> Result<Dump> {
    let plan = plan();
    let mut files: BTreeMap<String, TableFile> =
        plan.iter().map(|t| (t.file(), TableFile::default())).collect();
    let mut projects = Vec::new();
    let mut referenced = BTreeMap::new();

    // The admin database first: it names the projects the other stores are read for.
    let admin_at = location(config, Store::Admin, "");
    let oauth_at = location(config, Store::Oauth, "");
    let mut tx = begin(config, registry, Store::Admin, "").await?;
    for table in plan.iter().filter(|t| t.store == Store::Admin) {
        let file = files.entry(table.file()).or_default();
        let rows = read_table(tx.as_mut(), table, None, file).await?;
        if table.table == "project" {
            for row in &rows {
                if let SqlValue::Text(id) = row.value_named("id")? {
                    projects.push(id.clone());
                }
            }
        }
    }

    let mut databases: BTreeMap<String, Database> = BTreeMap::new();
    let mut add = |at: String, store: Store, project: Option<&str>| {
        let db = databases.entry(at).or_default();
        db.open.get_or_insert((store, project.unwrap_or_default().to_string()));
        db.reads.push((store, project.map(str::to_string)));
    };
    if let Some(at) = oauth_at {
        add(at, Store::Oauth, None);
    }
    for project in &projects {
        for store in [Store::Meta, Store::Git] {
            if let Some(at) = location(config, store, project) {
                add(at, store, Some(project));
            }
        }
    }

    // Stores sharing the admin database are read inside its transaction.
    if let Some(shared) = admin_at.and_then(|at| databases.remove(&at)) {
        read_database(tx.as_mut(), &plan, &shared, &mut files, &mut referenced).await?;
    }
    drop(tx);
    for database in databases.values() {
        let Some((store, project)) = &database.open else { continue };
        let mut tx = begin(config, registry, *store, project).await?;
        read_database(tx.as_mut(), &plan, database, &mut files, &mut referenced).await?;
    }
    Ok(Dump { files, projects, referenced })
}

async fn read_database(
    tx: &mut dyn RelationalTx,
    plan: &[TablePlan],
    database: &Database,
    files: &mut BTreeMap<String, TableFile>,
    referenced: &mut BTreeMap<String, BTreeSet<String>>,
) -> Result<()> {
    for (store, project) in &database.reads {
        for table in plan.iter().filter(|t| t.store == *store) {
            let file = files.entry(table.file()).or_default();
            let volume = project.as_deref().filter(|_| table.per_volume);
            for row in read_table(tx, table, volume, file).await? {
                reference(table.table, &row, referenced)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) use hook::after_table;

/// Lets a test write between two table reads of one transaction.
#[cfg(test)]
mod hook {
    use std::cell::RefCell;

    type Hook = (&'static str, Box<dyn FnOnce()>);

    thread_local! {
        static AFTER: RefCell<Option<Hook>> = const { RefCell::new(None) };
    }

    pub(crate) fn after_table(table: &'static str, run: impl FnOnce() + 'static) {
        AFTER.with(|h| *h.borrow_mut() = Some((table, Box::new(run))));
    }

    pub(super) fn fire(table: &str) {
        let due = AFTER.with(|h| {
            let mut h = h.borrow_mut();
            if h.as_ref().is_some_and(|(t, _)| *t == table) { h.take() } else { None }
        });
        if let Some((_, run)) = due {
            run();
        }
    }
}
