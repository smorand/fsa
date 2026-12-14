//! Restore of a snapshot into an empty install (SPEC-0136 R5, DEC-010).
//!
//! Everything is checked before the first write: archive checksums, versions,
//! master key fingerprint, an empty destination and every listed blob present.
//! Then the blobs, meta, git and OAuth rows are written, and the admin store last
//! in one transaction, so an interrupted restore leaves no account and no project
//! and can be run again.

use super::archive::{self, Snapshot};
use super::dump::{self, Store, TablePlan};
use super::objects::Bucket;
use super::run;
use crate::config::ServerConfig;
use crate::errors::{Result, ToolError};
use crate::storage::RelationalRegistry;
use crate::storage::rel::{Query, RelationalDb, SqlValue};
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::sync::Arc;

/// What a restore wrote.
#[derive(Debug, Default)]
pub struct Report {
    pub snapshot: String,
    pub rows: u64,
    pub blobs: u64,
}

fn refuse(why: impl Into<String>) -> ToolError {
    ToolError::invalid_argument(why.into())
}

/// The snapshot names of the folder, oldest first.
pub(crate) async fn list(bucket: &Bucket) -> Result<Vec<String>> {
    run::snapshots(bucket).await
}

fn version_of(v: &str) -> Option<(u64, u64, u64)> {
    let mut it = v.split(['.', '-', '+']).map(|p| p.parse::<u64>().ok());
    Some((it.next()??, it.next()??, it.next()??))
}

/// Whether `snapshot` was made by a newer fsa than `current`.
fn is_newer(snapshot: &str, current: &str) -> bool {
    match (version_of(snapshot), version_of(current)) {
        (Some(s), Some(c)) => s > c,
        _ => false,
    }
}

fn decode_value(v: &Value) -> Result<SqlValue> {
    Ok(match v {
        Value::Null => SqlValue::Null,
        Value::Bool(b) => SqlValue::Int(i64::from(*b)),
        Value::Number(n) => match n.as_i64() {
            Some(i) => SqlValue::Int(i),
            None => SqlValue::Real(n.as_f64().unwrap_or_default()),
        },
        Value::String(s) => SqlValue::Text(s.clone()),
        Value::Object(o) => {
            let hex = o.get("$hex").and_then(Value::as_str);
            let bytes = hex.and_then(|h| hex::decode(h).ok());
            SqlValue::Blob(
                bytes.ok_or_else(|| refuse("the snapshot is corrupt: bad binary value"))?,
            )
        }
        Value::Array(_) => return Err(refuse("the snapshot is corrupt: unexpected array")),
    })
}

type Rows = Vec<Map<String, Value>>;

fn parse(snapshot: &Snapshot, table: &TablePlan) -> Result<Rows> {
    let Some(data) = snapshot.files.get(&table.file()) else { return Ok(Vec::new()) };
    let text =
        std::str::from_utf8(data).map_err(|_| refuse("the snapshot is corrupt: not text"))?;
    text.lines()
        .map(|l| {
            serde_json::from_str::<Map<String, Value>>(l)
                .map_err(|e| refuse(format!("the snapshot is corrupt: {e}")))
        })
        .collect()
}

async fn count(db: &dyn RelationalDb, table: &str) -> Result<i64> {
    db.query_opt(&Query::new(format!("SELECT COUNT(*) FROM {table}")))
        .await?
        .ok_or_else(|| ToolError::internal(format!("COUNT(*) on {table} returned no row")))?
        .i64(0)
}

async fn insert(
    tx: &mut Box<dyn crate::storage::rel::RelationalTx>,
    table: &str,
    rows: &[Map<String, Value>],
) -> Result<u64> {
    let mut n = 0;
    for row in rows {
        let names: Vec<&String> = row.keys().collect();
        let marks: Vec<String> = (1..=names.len()).map(|i| format!("?{i}")).collect();
        let sql = format!(
            "INSERT INTO {table} ({}) VALUES ({})",
            names.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", "),
            marks.join(", ")
        );
        let mut q = Query::new(sql);
        for name in names {
            q = q.bind(decode_value(&row[name])?);
        }
        n += tx.execute(&q).await?;
    }
    Ok(n)
}

/// Writes every table of `store` for one database inside one transaction.
async fn write_store(
    db: &Arc<dyn RelationalDb>,
    plan: &[TablePlan],
    snapshot: &Snapshot,
    store: Store,
    project: Option<&str>,
) -> Result<u64> {
    let mut tx = db.begin().await?;
    let mut written = 0;
    for table in plan.iter().filter(|t| t.store == store) {
        let mut rows = parse(snapshot, table)?;
        if let (Some(p), true) = (project, table.per_volume) {
            rows.retain(|r| r.get("volume_id").and_then(Value::as_str) == Some(p));
        } else if project.is_some() {
            continue;
        }
        // The destination keeps its own stores (DEC-011).
        if table.table == "server_setting" {
            rows.retain(|r| r.get("section").and_then(Value::as_str) != Some("infra"));
        }
        written += insert(&mut tx, table.table, &rows).await?;
    }
    tx.commit().await?;
    Ok(written)
}

/// The store of `project` as the snapshot says: its backend row and the secrets of that row
/// decrypted with the master key, else the configured `infra.blob` (a snapshot made before
/// the registry).
fn store_of(
    config: &ServerConfig,
    snapshot: &Snapshot,
    plan: &[TablePlan],
    key: Option<[u8; 32]>,
    project: &str,
) -> Result<std::sync::Arc<dyn crate::storage::BlobBackend>> {
    use crate::storage::backends::{BackendRow, build};
    let rows = |table: &str| -> Result<Rows> {
        plan.iter().find(|t| t.table == table).map_or(Ok(Vec::new()), |t| parse(snapshot, t))
    };
    let text = |r: &Map<String, Value>, k: &str| {
        r.get(k).and_then(Value::as_str).unwrap_or_default().to_string()
    };
    let backend_id = rows("project")?
        .iter()
        .find(|r| r.get("id").and_then(Value::as_str) == Some(project))
        .map(|r| text(r, "backend_id"))
        .filter(|id| !id.is_empty());
    let Some(id) = backend_id else { return crate::storage::build_blob_store(config, project) };
    let all = rows("storage_backend")?;
    let r =
        all.iter().find(|r| r.get("id").and_then(Value::as_str) == Some(id.as_str())).ok_or_else(
            || refuse(format!("the storage backend of project {project} is not in the snapshot")),
        )?;
    let row = BackendRow {
        id: text(r, "id"),
        name: text(r, "name"),
        kind: text(r, "kind"),
        config: serde_json::from_str(&text(r, "config")).unwrap_or(Value::Null),
        created_at: text(r, "created_at"),
        created_by: text(r, "created_by"),
        has_secret: r.get("secret_enc").is_some_and(|v| !v.is_null()),
    };
    let secrets = match r.get("secret_enc") {
        Some(Value::Object(o)) => {
            let blob = o.get("$hex").and_then(Value::as_str).and_then(|h| hex::decode(h).ok());
            let plain =
                blob.and_then(|b| crate::settings::secrets::decrypt(key, &b)).ok_or_else(|| {
                    refuse("the secrets of a storage backend cannot be read with this key")
                })?;
            serde_json::from_str(plain.expose()).unwrap_or(Value::Null)
        }
        _ => Value::Object(Map::new()),
    };
    build::store_for(&row, &secrets, project, &config.drive)
}

/// Restores `name` (a snapshot name or `latest`) into `config`'s stores.
pub(crate) async fn restore(
    config: &ServerConfig,
    registry: &RelationalRegistry,
    bucket: &Bucket,
    name: &str,
    key: Option<[u8; 32]>,
) -> Result<Report> {
    let names = list(bucket).await?;
    let name = if name == "latest" {
        names.last().cloned().ok_or_else(|| refuse("the folder holds no snapshot"))?
    } else if names.iter().any(|n| n == name) {
        name.to_string()
    } else {
        return Err(refuse(format!("no snapshot named {name} in the folder")));
    };
    let data = bucket.get(&format!("snapshots/{name}")).await?;
    let snapshot = archive::read(&data)?;
    let m = &snapshot.manifest;
    if is_newer(&m.app_version, env!("CARGO_PKG_VERSION")) {
        return Err(refuse(format!(
            "the snapshot was made by fsa {}, newer than this fsa {}",
            m.app_version,
            env!("CARGO_PKG_VERSION")
        )));
    }
    if let Some(expected) = &m.key_fingerprint {
        match key {
            None => {
                return Err(refuse(
                    "the snapshot holds encrypted values and no master key is available",
                ));
            }
            Some(k) if &run::fingerprint(&k) != expected => {
                return Err(refuse("the master key is not the one the snapshot was made with"));
            }
            Some(_) => {}
        }
    }

    let admin = crate::storage::open_admin_db(config, registry).await?;
    admin.migrate(&crate::storage::admin::schema()).await?;
    for table in ["project", "local_user"] {
        if count(admin.as_ref(), table).await? > 0 {
            return Err(refuse("the destination already holds an account or a project"));
        }
    }

    let there: BTreeSet<String> = bucket.list("blobs/").await?.into_iter().collect();
    for (project, keys) in &m.blobs {
        for k in keys {
            if !there.contains(&format!("blobs/{project}/{k}")) {
                return Err(refuse(format!(
                    "blob {k} of project {project} is missing from the bucket"
                )));
            }
        }
    }

    // Every backend must answer before the first write.
    let plan = dump::plan();
    for project in m.blobs.keys() {
        let store = store_of(config, &snapshot, &plan, key, project)?;
        store.exists("fsa-restore-probe").await.map_err(|e| {
            refuse(format!(
                "the storage backend of project {project} is not reachable: {}",
                e.message
            ))
        })?;
    }

    // Checks done: from here on, writes.
    let mut report = Report { snapshot: name, ..Report::default() };
    for (project, keys) in &m.blobs {
        let store = store_of(config, &snapshot, &plan, key, project)?;
        store.ensure_bucket().await?;
        for k in keys {
            let bytes = bucket.get(&format!("blobs/{project}/{k}")).await?;
            store.put(k, &bytes).await?;
            report.blobs += 1;
        }
    }

    let project_plan = plan.iter().find(|t| t.table == "project").expect("project is planned");
    let projects: Vec<String> = parse(&snapshot, project_plan)?
        .iter()
        .filter_map(|r| r.get("id").and_then(Value::as_str).map(str::to_string))
        .collect();
    for project in &projects {
        let meta = crate::storage::open_meta_db(config, registry, project).await?;
        meta.migrate(&crate::storage::meta::schema()).await?;
        report.rows += write_store(&meta, &plan, &snapshot, Store::Meta, Some(project)).await?;
        let git = crate::storage::open_git_db(config, registry, project).await?;
        git.migrate(&crate::git::db::schema()).await?;
        report.rows += write_store(&git, &plan, &snapshot, Store::Git, Some(project)).await?;
    }
    let oauth = crate::storage::open_oauth_db(config, registry).await?;
    oauth.migrate(&crate::git::oauth::persistence::schema()).await?;
    report.rows += write_store(&oauth, &plan, &snapshot, Store::Oauth, None).await?;
    report.rows += write_store(&admin, &plan, &snapshot, Store::Admin, None).await?;
    Ok(report)
}
