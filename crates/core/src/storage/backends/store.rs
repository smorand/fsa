//! The rows of `storage_backend`, `storage_backend_access` and `project.backend_id`.

use crate::errors::{Result, ToolError};
use crate::settings::secrets::{self, SecretText};
use crate::storage::rel::{Query, RelationalDb, RowValues};
use chrono::{SecondsFormat, Utc};
use serde_json::{Map, Value};
use std::sync::Arc;

/// The access entry that means every signed in person.
pub(crate) const EVERYONE: &str = "*";

#[derive(Debug, Clone)]
pub struct BackendRow {
    pub id: String,
    pub name: String,
    pub kind: String,
    /// Settings without secrets.
    pub config: Value,
    pub created_at: String,
    pub created_by: String,
    pub has_secret: bool,
}

const COLS: &str = "id, name, kind, config, created_at, created_by, secret_enc";

fn row_of(r: &RowValues) -> Result<BackendRow> {
    let config: Value = serde_json::from_str(&r.text(3)?).unwrap_or(Value::Null);
    Ok(BackendRow {
        id: r.text(0)?,
        name: r.text(1)?,
        kind: r.text(2)?,
        config,
        created_at: r.text(4)?,
        created_by: r.text(5)?,
        has_secret: !matches!(r.value(6)?, crate::storage::rel::SqlValue::Null),
    })
}

pub(crate) fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

#[derive(Clone)]
pub struct BackendStore {
    db: Arc<dyn RelationalDb>,
}

impl BackendStore {
    pub fn new(db: Arc<dyn RelationalDb>) -> Self {
        Self { db }
    }

    pub(crate) async fn list(&self) -> Result<Vec<BackendRow>> {
        let q = Query::new(format!("SELECT {COLS} FROM storage_backend ORDER BY lower(name)"));
        self.db.query(&q).await?.iter().map(row_of).collect()
    }

    pub(crate) async fn by_id(&self, id: &str) -> Result<Option<BackendRow>> {
        let q = Query::new(format!("SELECT {COLS} FROM storage_backend WHERE id=?1")).bind(id);
        self.db.query_opt(&q).await?.as_ref().map(row_of).transpose()
    }

    /// By identifier, else by name without regard to case.
    pub(crate) async fn find(&self, id_or_name: &str) -> Result<Option<BackendRow>> {
        if let Some(r) = self.by_id(id_or_name).await? {
            return Ok(Some(r));
        }
        let q =
            Query::new(format!("SELECT {COLS} FROM storage_backend WHERE lower(name)=lower(?1)"))
                .bind(id_or_name.trim());
        self.db.query_opt(&q).await?.as_ref().map(row_of).transpose()
    }

    /// The decrypted secrets object of a backend, empty when it has none.
    pub(crate) async fn secrets(&self, id: &str, key: Option<[u8; 32]>) -> Result<Value> {
        let q = Query::new("SELECT secret_enc FROM storage_backend WHERE id=?1").bind(id);
        let Some(row) = self.db.query_opt(&q).await? else { return Ok(Value::Object(Map::new())) };
        if matches!(row.value(0)?, crate::storage::rel::SqlValue::Null) {
            return Ok(Value::Object(Map::new()));
        }
        let text = secrets::decrypt(key, &row.blob(0)?).ok_or_else(|| {
            ToolError::internal("the secrets of this storage backend cannot be read with this key")
        })?;
        serde_json::from_str(text.expose())
            .map_err(|_| ToolError::internal("the secrets of this storage backend are damaged"))
    }

    fn seal(secrets_obj: &Value, key: Option<[u8; 32]>) -> Result<Option<Vec<u8>>> {
        let empty = secrets_obj.as_object().is_none_or(Map::is_empty);
        if empty {
            return Ok(None);
        }
        let key = key.ok_or_else(|| {
            ToolError::invalid_argument("a master key is needed to store backend secrets")
        })?;
        secrets::encrypt(&key, &SecretText::new(secrets_obj.to_string())).map(Some)
    }

    async fn name_taken(&self, name: &str, except: Option<&str>) -> Result<bool> {
        let q = Query::new("SELECT id FROM storage_backend WHERE lower(name)=lower(?1)").bind(name);
        Ok(self.db.query(&q).await?.iter().any(|r| r.text(0).ok().as_deref() != except))
    }

    pub(crate) async fn insert(
        &self,
        row: &BackendRow,
        secrets_obj: &Value,
        key: Option<[u8; 32]>,
    ) -> Result<()> {
        if self.name_taken(&row.name, None).await? {
            return Err(ToolError::no_clobber(format!(
                "a storage backend named '{}' already exists",
                row.name
            )));
        }
        let sealed = Self::seal(secrets_obj, key)?;
        let q = Query::new(
            "INSERT INTO storage_backend (id, name, kind, config, secret_enc, created_at, created_by) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )
        .bind(&row.id)
        .bind(&row.name)
        .bind(&row.kind)
        .bind(row.config.to_string())
        .bind(sealed)
        .bind(&row.created_at)
        .bind(&row.created_by);
        self.db.execute(&q).await.map(|_| ())
    }

    /// Changes name, settings and, when given, the secrets (merged: a blank value keeps the old one).
    pub(crate) async fn update(
        &self,
        id: &str,
        name: &str,
        config: &Value,
        secrets_obj: &Value,
        key: Option<[u8; 32]>,
    ) -> Result<()> {
        if self.name_taken(name, Some(id)).await? {
            return Err(ToolError::no_clobber(format!(
                "a storage backend named '{name}' already exists"
            )));
        }
        let mut merged = self.secrets(id, key).await?;
        if let (Some(m), Some(n)) = (merged.as_object_mut(), secrets_obj.as_object()) {
            for (k, v) in n {
                if v.as_str().is_some_and(|s| !s.trim().is_empty()) {
                    m.insert(k.clone(), v.clone());
                }
            }
        }
        let sealed = Self::seal(&merged, key)?;
        let q =
            Query::new("UPDATE storage_backend SET name=?2, config=?3, secret_enc=?4 WHERE id=?1")
                .bind(id)
                .bind(name)
                .bind(config.to_string())
                .bind(sealed);
        self.db.execute(&q).await.map(|_| ())
    }

    pub(crate) async fn count_projects(&self, id: &str) -> Result<i64> {
        let q = Query::new("SELECT COUNT(*) FROM project WHERE backend_id=?1").bind(id);
        self.db.query_opt(&q).await?.map_or(Ok(0), |r| r.i64(0))
    }

    /// Refused while a project uses it.
    pub(crate) async fn delete(&self, id: &str) -> Result<bool> {
        let used = self.count_projects(id).await?;
        if used > 0 {
            return Err(ToolError::invalid_argument(format!(
                "this storage backend is used by {used} project(s); it cannot be deleted"
            )));
        }
        self.db
            .execute(&Query::new("DELETE FROM storage_backend_access WHERE backend_id=?1").bind(id))
            .await?;
        let n = self
            .db
            .execute(&Query::new("DELETE FROM storage_backend WHERE id=?1").bind(id))
            .await?;
        Ok(n > 0)
    }

    pub(crate) async fn access(&self, id: &str) -> Result<Vec<String>> {
        let q = Query::new(
            "SELECT person FROM storage_backend_access WHERE backend_id=?1 ORDER BY person",
        )
        .bind(id);
        self.db.query(&q).await?.iter().map(|r| r.text(0)).collect()
    }

    /// Replaces the access list: lower case, no blanks, no duplicates.
    pub(crate) async fn set_access(&self, id: &str, persons: &[String]) -> Result<Vec<String>> {
        let mut clean: Vec<String> = persons
            .iter()
            .map(|p| p.trim().to_ascii_lowercase())
            .filter(|p| !p.is_empty())
            .collect();
        clean.sort();
        clean.dedup();
        self.db
            .execute(&Query::new("DELETE FROM storage_backend_access WHERE backend_id=?1").bind(id))
            .await?;
        for p in &clean {
            let q = Query::new(
                "INSERT INTO storage_backend_access (backend_id, person) VALUES (?1, ?2)",
            )
            .bind(id)
            .bind(p.as_str());
            self.db.execute(&q).await?;
        }
        Ok(clean)
    }

    pub(crate) async fn may_use(&self, id: &str, person: &str, is_admin: bool) -> Result<bool> {
        if is_admin {
            return Ok(true);
        }
        let list = self.access(id).await?;
        let me = person.trim().to_ascii_lowercase();
        Ok(list.iter().any(|p| p == EVERYONE || *p == me))
    }

    /// The backends a person may use, by name.
    pub(crate) async fn usable_by(&self, person: &str, is_admin: bool) -> Result<Vec<BackendRow>> {
        let mut out = Vec::new();
        for b in self.list().await? {
            if self.may_use(&b.id, person, is_admin).await? {
                out.push(b);
            }
        }
        Ok(out)
    }

    pub(crate) async fn project_backend(&self, project: &str) -> Result<Option<String>> {
        let q = Query::new("SELECT backend_id FROM project WHERE id=?1").bind(project);
        match self.db.query_opt(&q).await? {
            Some(r) => r.opt_text(0),
            None => Ok(None),
        }
    }

    pub(crate) async fn set_project_backend(&self, project: &str, id: &str) -> Result<()> {
        let q = Query::new("UPDATE project SET backend_id=?2 WHERE id=?1").bind(project).bind(id);
        self.db.execute(&q).await.map(|_| ())
    }

    pub(crate) async fn projects_without_backend(&self) -> Result<Vec<String>> {
        let q = Query::new("SELECT id FROM project WHERE backend_id IS NULL ORDER BY id");
        self.db.query(&q).await?.iter().map(|r| r.text(0)).collect()
    }
}
