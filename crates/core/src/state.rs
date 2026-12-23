//! Shared server state, handed to every tool handler and REST endpoint.
//!
//! Cheap to clone (everything behind `Arc`). Assembled once in `app::build`.

use crate::config::ServerConfig;
use crate::docs::DocService;
use crate::errors::{Result, ToolError};
use crate::identity::IdentityResolver;
use crate::safety::SafetyManager;
use crate::search::SearchBackend;
use crate::storage::StoreManager;
use crate::storage::traits::AdminBackend;
use crate::tools::editor::EditorRegistry;
use std::sync::Arc;

pub struct AppState {
    pub config: Arc<ServerConfig>,
    pub admin: Arc<dyn AdminBackend>,
    pub stores: Arc<StoreManager>,
    pub safety: Arc<SafetyManager>,
    pub identity: Arc<IdentityResolver>,
    pub editors: Arc<EditorRegistry>,
    /// The external document to Markdown converter, `None` when `doc_service` is
    /// disabled. Built once at boot so its HTTP connection pool is reused.
    pub doc_service: Option<Arc<dyn DocService>>,
    /// The search backend, `None` when `search.enabled` is false.
    pub search: Option<Arc<dyn SearchBackend>>,
}

impl AppState {
    /// Caseless platform-admin check.
    pub fn is_admin(&self, person: &str) -> bool {
        self.config.is_admin(person) || self.identity.local().is_admin(person)
    }

    /// Whether any signed in person may create a project (SPEC-0123). Reads the stored
    /// `auth.allow_project_creation` override when present so toggling it applies at once.
    pub async fn allow_project_creation(&self) -> bool {
        if let Some(acc) = self.admin.accounts() {
            let q = crate::storage::rel::Query::new(
                "SELECT value FROM server_setting WHERE section=?1",
            )
            .bind("auth");
            if let Ok(Some(row)) = acc.db.query_opt(&q).await
                && let Ok(raw) = row.text(0)
                && let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw)
                && let Some(b) =
                    v.get("allow_project_creation").and_then(serde_json::Value::as_bool)
            {
                return b;
            }
        }
        self.config.auth.allow_project_creation
    }

    /// The SharePoint settings in force: the stored section when there is one, else the running
    /// configuration, so a change in Settings applies at once, with no restart (SPEC-0144). The
    /// test only address of a stand in always comes from the running configuration.
    pub async fn sharepoint_config(&self) -> crate::config::SharepointConfig {
        let running = self.config.sharepoint.clone();
        let Some(store) = self.admin.settings() else { return running };
        let Ok(rows) = store.all_server_settings().await else { return running };
        let Some(row) = rows.iter().find(|r| r.section == "sharepoint") else { return running };
        match serde_json::from_str::<crate::config::SharepointConfig>(&row.value) {
            Ok(mut stored) if stored.check().is_ok() => {
                stored.keep_test_seams_of(&running);
                stored
            }
            _ => running,
        }
    }

    /// `ERR_FORBIDDEN` unless `person` is a platform admin.
    pub fn require_admin(&self, person: &str) -> Result<()> {
        if self.is_admin(person) {
            Ok(())
        } else {
            Err(ToolError::forbidden(format!("'{person}' is not a platform admin")))
        }
    }

    /// Authorize as project owner OR platform admin (the C# `RequireOwnerOrAdminAsync`).
    /// A platform admin still needs the project to exist.
    pub async fn require_owner_or_admin(&self, project_id: &str, person: &str) -> Result<()> {
        if self.is_admin(person) {
            if self.admin.get_project(project_id).await?.is_none() {
                return Err(ToolError::project_not_found(project_id));
            }
            return Ok(());
        }
        self.admin.require_owner(project_id, person).await.map(|_| ())
    }

    /// The converter a conversion in `mount_id` uses, resolved at call time
    /// (SPEC-0106 DEC-006): the project converter, else the platform default,
    /// else the configuration file converter. Built from the row at every call,
    /// never cached, so a change applies to the next conversion (FR-NEW-011);
    /// the caller holds the answer for the whole request.
    pub async fn doc_service_for(&self, mount_id: &str) -> Result<Option<Arc<dyn DocService>>> {
        match crate::settings::converters::resolved_converter(self.admin.as_ref(), mount_id).await?
        {
            Some((converter, secret)) => {
                let jobs = self.admin.settings();
                crate::docs::resolve::build(&converter, secret, jobs).map(Some)
            }
            None => Ok(self.doc_service.clone()),
        }
    }

    /// Membership gate for every `fs.*` tool. Deliberately does NOT bypass for
    /// platform admins: managing the platform is not the same as reading data.
    pub async fn authorize(&self, mount_id: &str, person: &str) -> Result<()> {
        self.admin.require_member(mount_id, person).await
    }
}
