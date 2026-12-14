//! Resolution of a project to its store, and the one time move of an install made before the
//! registry (`infra.blob`) into a backend called `default`.

use super::build::{self, LOCAL, S3};
use super::store::{BackendRow, BackendStore, EVERYONE, now};
use crate::config::ServerConfig;
use crate::errors::{Result, ToolError};
use crate::storage::{BlobBackend, RelationalRegistry};
use serde_json::{Value, json};
use std::sync::Arc;

pub(crate) const DEFAULT_NAME: &str = "default";

/// The store of `project`: its backend when it has one, else the legacy `infra.blob`.
pub async fn blob_store(
    config: &ServerConfig,
    registry: &RelationalRegistry,
    project: &str,
) -> Result<Arc<dyn BlobBackend>> {
    if let Some(store) = registry.backends()
        && let Some(id) = store.project_backend(project).await?
    {
        let row = store
            .by_id(&id)
            .await?
            .ok_or_else(|| ToolError::internal("the storage backend of this project is gone"))?;
        let secrets = store.secrets(&id, registry.master_key()).await?;
        return build::store_for(&row, &secrets, project, &config.drive);
    }
    crate::storage::build_blob_store(config, project)
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Migrated {
    pub backend: Option<String>,
    pub projects: usize,
}

/// Gives every project without a backend the `default` backend made from `infra.blob`.
/// Idempotent; a fresh install (no project, or `none`) changes nothing.
pub async fn migrate_legacy(
    config: &ServerConfig,
    store: &BackendStore,
    key: Option<[u8; 32]>,
) -> Result<Migrated> {
    let blob = &config.infra.blob;
    if blob.backend == "none" {
        return Ok(Migrated::default());
    }
    let orphans = store.projects_without_backend().await?;
    if orphans.is_empty() {
        return Ok(Migrated::default());
    }
    let (kind, config_json, secrets): (&str, Value, Value) = match blob.backend.as_str() {
        "local" => {
            (LOCAL, json!({"dir": blob.dir, "bucket_prefix": blob.bucket_prefix}), json!({}))
        }
        "minio" | "s3" => (
            S3,
            json!({"endpoint": blob.endpoint, "region": blob.region, "bucket_prefix": blob.bucket_prefix}),
            json!({"access_key": blob.access_key, "secret_key": blob.secret_key}),
        ),
        _ => return Ok(Migrated::default()),
    };
    let has_secrets = secrets
        .as_object()
        .is_some_and(|m| m.values().any(|v| v.as_str().is_some_and(|s| !s.is_empty())));
    if has_secrets && key.is_none() {
        // No key, no way to keep the S3 keys: the projects keep resolving through `infra.blob`.
        tracing::warn!("storage backends: no master key, the projects stay on infra.blob");
        return Ok(Migrated::default());
    }
    let id = match store.find(DEFAULT_NAME).await? {
        Some(existing) => existing.id,
        None => {
            let row = BackendRow {
                id: format!("sb-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]),
                name: DEFAULT_NAME.into(),
                kind: kind.into(),
                config: config_json,
                created_at: now(),
                created_by: "system:migration".into(),
                has_secret: has_secrets,
            };
            let secrets = if has_secrets { secrets } else { json!({}) };
            store.insert(&row, &secrets, key).await?;
            store.set_access(&row.id, &[EVERYONE.to_string()]).await?;
            row.id
        }
    };
    for project in &orphans {
        store.set_project_backend(project, &id).await?;
    }
    Ok(Migrated { backend: Some(id), projects: orphans.len() })
}
