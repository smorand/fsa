//! The rows of `drive_account`, `drive_link` and `drive_file` over the admin database.

use crate::errors::{Result, ToolError};
use crate::settings::secrets::{self, SecretText};
use crate::storage::rel::{Query, RelationalDb, RowValues};
use chrono::{SecondsFormat, Utc};
use std::collections::HashMap;
use std::sync::Arc;

pub(crate) fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Who connected a Google account, never the token.
#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct Account {
    pub person: String,
    pub email: String,
    pub connected_at: String,
}

/// `ok`, `reconnect` (the owner's token is gone or refused) or `error` (the folder cannot be read).
#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct Link {
    pub project_id: String,
    pub folder_id: String,
    pub folder_name: String,
    pub target_dir: String,
    pub owner: String,
    pub state: String,
    pub last_at: Option<String>,
    pub last_status: Option<String>,
    pub last_summary: Option<String>,
    pub last_error: Option<String>,
}

/// One file a sync copied.
#[derive(Debug, Clone)]
pub(crate) struct Copied {
    pub path: String,
    pub version: String,
    pub absent: bool,
}

const LINK_COLS: &str = "project_id, folder_id, folder_name, target_dir, owner, state, last_at, \
                         last_status, last_summary, last_error";

fn link_of(r: &RowValues) -> Result<Link> {
    Ok(Link {
        project_id: r.text(0)?,
        folder_id: r.text(1)?,
        folder_name: r.text(2)?,
        target_dir: r.text(3)?,
        owner: r.text(4)?,
        state: r.text(5)?,
        last_at: r.opt_text(6)?,
        last_status: r.opt_text(7)?,
        last_summary: r.opt_text(8)?,
        last_error: r.opt_text(9)?,
    })
}

#[derive(Clone)]
pub struct DriveStore {
    db: Arc<dyn RelationalDb>,
    key: Option<[u8; 32]>,
}

impl DriveStore {
    pub fn new(db: Arc<dyn RelationalDb>, key: Option<[u8; 32]>) -> Self {
        Self { db, key }
    }

    /// Stores the refresh token encrypted; one account per person, a new one replaces the old.
    pub(crate) async fn save_account(&self, person: &str, email: &str, token: &str) -> Result<()> {
        let key = self.key.ok_or_else(|| {
            ToolError::invalid_argument("a master key is needed to store a Google token")
        })?;
        let blob = secrets::encrypt(&key, &SecretText::new(token))?;
        self.db
            .execute(&Query::new("DELETE FROM drive_account WHERE person=?1").bind(person))
            .await?;
        let q = Query::new(
            "INSERT INTO drive_account (person, email, secret_enc, connected_at) VALUES (?1, ?2, ?3, ?4)",
        )
        .bind(person)
        .bind(email)
        .bind(blob)
        .bind(now());
        self.db.execute(&q).await.map(|_| ())
    }

    pub(crate) async fn account(&self, person: &str) -> Result<Option<Account>> {
        let q = Query::new("SELECT person, email, connected_at FROM drive_account WHERE person=?1")
            .bind(person);
        self.db
            .query_opt(&q)
            .await?
            .map(|r| {
                Ok(Account { person: r.text(0)?, email: r.text(1)?, connected_at: r.text(2)? })
            })
            .transpose()
    }

    /// The refresh token, or `None` when none is stored or it cannot be decrypted.
    pub(crate) async fn refresh_token(&self, person: &str) -> Result<Option<SecretText>> {
        let q = Query::new("SELECT secret_enc FROM drive_account WHERE person=?1").bind(person);
        let Some(row) = self.db.query_opt(&q).await? else { return Ok(None) };
        Ok(secrets::decrypt(self.key, &row.blob(0)?))
    }

    /// Deletes the token and puts the person's links to `reconnect`.
    pub(crate) async fn delete_account(&self, person: &str) -> Result<bool> {
        let n = self
            .db
            .execute(&Query::new("DELETE FROM drive_account WHERE person=?1").bind(person))
            .await?;
        self.db
            .execute(
                &Query::new("UPDATE drive_link SET state='reconnect' WHERE owner=?1").bind(person),
            )
            .await?;
        Ok(n > 0)
    }

    /// A person connected again: the links she owns that waited for it work again.
    pub(crate) async fn reactivate_links(&self, owner: &str) -> Result<()> {
        self.db
            .execute(
                &Query::new(
                    "UPDATE drive_link SET state='ok' WHERE owner=?1 AND state='reconnect'",
                )
                .bind(owner),
            )
            .await
            .map(|_| ())
    }

    pub(crate) async fn link(&self, project: &str) -> Result<Option<Link>> {
        let q = Query::new(format!("SELECT {LINK_COLS} FROM drive_link WHERE project_id=?1"))
            .bind(project);
        self.db.query_opt(&q).await?.as_ref().map(link_of).transpose()
    }

    pub(crate) async fn links(&self) -> Result<Vec<Link>> {
        let q = Query::new(format!("SELECT {LINK_COLS} FROM drive_link ORDER BY project_id"));
        self.db.query(&q).await?.iter().map(link_of).collect()
    }

    /// Creates or replaces the link of a project; its copies are forgotten when the folder changes.
    pub(crate) async fn put_link(&self, link: &Link) -> Result<()> {
        if let Some(old) = self.link(&link.project_id).await?
            && old.folder_id != link.folder_id
        {
            self.forget_files(&link.project_id).await?;
        }
        self.db
            .execute(
                &Query::new("DELETE FROM drive_link WHERE project_id=?1").bind(&link.project_id),
            )
            .await?;
        let q = Query::new(format!(
            "INSERT INTO drive_link ({LINK_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)"
        ))
        .bind(&link.project_id)
        .bind(&link.folder_id)
        .bind(&link.folder_name)
        .bind(&link.target_dir)
        .bind(&link.owner)
        .bind(&link.state)
        .bind(link.last_at.clone())
        .bind(link.last_status.clone())
        .bind(link.last_summary.clone())
        .bind(link.last_error.clone());
        self.db.execute(&q).await.map(|_| ())
    }

    pub(crate) async fn delete_link(&self, project: &str) -> Result<bool> {
        let n = self
            .db
            .execute(&Query::new("DELETE FROM drive_link WHERE project_id=?1").bind(project))
            .await?;
        self.forget_files(project).await?;
        Ok(n > 0)
    }

    /// Records how a sync ended; `state` is the new link state.
    pub(crate) async fn record_sync(
        &self,
        project: &str,
        state: &str,
        status: &str,
        summary: &str,
        error: Option<&str>,
    ) -> Result<()> {
        let q = Query::new(
            "UPDATE drive_link SET state=?2, last_at=?3, last_status=?4, last_summary=?5, \
             last_error=?6 WHERE project_id=?1",
        )
        .bind(project)
        .bind(state)
        .bind(now())
        .bind(status)
        .bind(summary)
        .bind(error.map(str::to_string));
        self.db.execute(&q).await.map(|_| ())
    }

    pub(crate) async fn files(&self, project: &str) -> Result<HashMap<String, Copied>> {
        let q = Query::new(
            "SELECT drive_id, path, version, absent FROM drive_file WHERE project_id=?1",
        )
        .bind(project);
        let mut out = HashMap::new();
        for r in self.db.query(&q).await? {
            out.insert(
                r.text(0)?,
                Copied { path: r.text(1)?, version: r.text(2)?, absent: r.i64(3)? != 0 },
            );
        }
        Ok(out)
    }

    pub(crate) async fn put_file(
        &self,
        project: &str,
        drive_id: &str,
        path: &str,
        version: &str,
    ) -> Result<()> {
        let del = Query::new("DELETE FROM drive_file WHERE project_id=?1 AND drive_id=?2")
            .bind(project)
            .bind(drive_id);
        self.db.execute(&del).await?;
        let q = Query::new(
            "INSERT INTO drive_file (project_id, drive_id, path, version, absent) \
             VALUES (?1, ?2, ?3, ?4, 0)",
        )
        .bind(project)
        .bind(drive_id)
        .bind(path)
        .bind(version);
        self.db.execute(&q).await.map(|_| ())
    }

    pub(crate) async fn set_absent(
        &self,
        project: &str,
        drive_id: &str,
        absent: bool,
    ) -> Result<()> {
        let q = Query::new("UPDATE drive_file SET absent=?3 WHERE project_id=?1 AND drive_id=?2")
            .bind(project)
            .bind(drive_id)
            .bind(i64::from(absent));
        self.db.execute(&q).await.map(|_| ())
    }

    async fn forget_files(&self, project: &str) -> Result<()> {
        self.db
            .execute(&Query::new("DELETE FROM drive_file WHERE project_id=?1").bind(project))
            .await
            .map(|_| ())
    }
}
