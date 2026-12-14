//! Turns a backend row into a blob store, validates its settings and probes it.

use super::store::BackendRow;
use crate::config::BlobConfig;
use crate::errors::{Result, ToolError};
use crate::storage::BlobBackend;
use crate::storage::blob::{local::LocalBlobStore, s3::S3BlobStore};
use serde_json::{Map, Value};
use std::sync::Arc;

pub(crate) const LOCAL: &str = "local";
pub(crate) const S3: &str = "s3";
pub(crate) const GDRIVE: &str = "gdrive";
/// The secrets of a backend, one JSON object encrypted as a whole.
pub(crate) const SECRET_KEYS: [&str; 3] = ["access_key", "secret_key", "refresh_token"];

/// The secrets a kind keeps, for what is shown of them.
pub(crate) fn secret_keys_of(kind: &str) -> &'static [&'static str] {
    match kind {
        S3 => &SECRET_KEYS[..2],
        GDRIVE => &SECRET_KEYS[2..],
        _ => &[],
    }
}

/// `minio` is an S3 endpoint.
pub(crate) fn kind_of(raw: &str) -> Result<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "local" => Ok(LOCAL),
        "s3" | "minio" => Ok(S3),
        "gdrive" | "google_drive" | "drive" => Ok(GDRIVE),
        other => Err(ToolError::invalid_argument(format!(
            "unknown storage backend kind '{other}', expected local, s3 or gdrive"
        ))),
    }
}

/// The prefix the install has always used, read from the one place that defines it.
static DEFAULT_PREFIX: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| BlobConfig::default().bucket_prefix);

fn text<'a>(config: &'a Value, key: &str) -> &'a str {
    config.get(key).and_then(Value::as_str).unwrap_or_default().trim()
}

/// The settings a kind keeps, with defaults, refusing what it does not know.
pub(crate) fn normalize(kind: &str, input: &Value) -> Result<Value> {
    let mut out = Map::new();
    let prefix = match text(input, "bucket_prefix") {
        "" => &DEFAULT_PREFIX,
        p => p,
    };
    if prefix.len() > 32
        || !prefix.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(ToolError::invalid_argument(
            "bucket_prefix: at most 32 lowercase letters, digits and hyphens",
        ));
    }
    out.insert("bucket_prefix".into(), Value::String(prefix.into()));
    match kind {
        LOCAL => {
            let dir = text(input, "dir");
            if dir.is_empty() {
                return Err(ToolError::invalid_argument("dir is required for a local backend"));
            }
            out.insert("dir".into(), Value::String(dir.into()));
        }
        S3 => {
            let endpoint = text(input, "endpoint");
            if endpoint.is_empty() {
                return Err(ToolError::invalid_argument("endpoint is required for an s3 backend"));
            }
            let url = url::Url::parse(endpoint)
                .map_err(|_| ToolError::invalid_argument("endpoint must be a http or https URL"))?;
            if !matches!(url.scheme(), "http" | "https") {
                return Err(ToolError::invalid_argument("endpoint must be a http or https URL"));
            }
            let region = match text(input, "region") {
                "" => "us-east-1",
                r => r,
            };
            out.insert("endpoint".into(), Value::String(endpoint.trim_end_matches('/').into()));
            out.insert("region".into(), Value::String(region.into()));
        }
        // The root folder id is set when the Google account is connected.
        GDRIVE => {
            let root = text(input, "root_id");
            out.insert("root_id".into(), Value::String(root.into()));
        }
        _ => return Err(ToolError::invalid_argument("unknown storage backend kind")),
    }
    Ok(Value::Object(out))
}

/// A backend name: 1 to 64 characters of letters, digits, space, dot, underscore, hyphen.
pub(crate) fn valid_name(name: &str) -> Result<String> {
    let name = name.trim();
    let ok = !name.is_empty()
        && name.chars().count() <= 64
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '_' | '-'));
    if ok {
        Ok(name.to_string())
    } else {
        Err(ToolError::invalid_argument(
            "name: 1 to 64 letters, digits, spaces, dots, underscores or hyphens",
        ))
    }
}

/// The store of `project` in `row`, with the decrypted secrets of the backend.
pub(crate) fn store_for(
    row: &BackendRow,
    secrets: &Value,
    project: &str,
    drive: &crate::config::DriveConfig,
) -> Result<Arc<dyn BlobBackend>> {
    let bucket = format!("{}{project}", text(&row.config, "bucket_prefix"));
    match row.kind.as_str() {
        LOCAL => Ok(Arc::new(LocalBlobStore::new(text(&row.config, "dir"), &bucket))),
        S3 => {
            let cfg = BlobConfig {
                backend: "s3".into(),
                endpoint: text(&row.config, "endpoint").into(),
                region: text(&row.config, "region").into(),
                access_key: text(secrets, "access_key").into(),
                secret_key: text(secrets, "secret_key").into(),
                ..BlobConfig::default()
            };
            Ok(Arc::new(S3BlobStore::new(&cfg, bucket)?))
        }
        GDRIVE => {
            let root = text(&row.config, "root_id");
            if root.is_empty() {
                return Err(ToolError::invalid_argument(
                    "this Google Drive backend has no root folder; connect it again",
                ));
            }
            Ok(Arc::new(crate::storage::blob::gdrive::GdriveBlobStore::new(
                drive,
                root,
                bucket,
                text(secrets, "refresh_token"),
            )?))
        }
        other => Err(ToolError::internal(format!("unknown storage backend kind '{other}'"))),
    }
}

/// A throwaway bucket: create, put, get, delete one object, always cleaned. The text of a
/// failure never carries a secret.
pub(crate) async fn probe(
    row: &BackendRow,
    secrets: &Value,
    drive: &crate::config::DriveConfig,
) -> Result<()> {
    let id = uuid::Uuid::new_v4().simple().to_string();
    let store = store_for(row, secrets, &format!("probe-{}", &id[..12]), drive)?;
    let outcome = async {
        store.ensure_bucket().await?;
        let key = "0".repeat(64);
        store.put(&key, b"fsa probe").await?;
        if store.get(&key, 0, None).await? != b"fsa probe" {
            return Err(ToolError::internal("the probe object came back different"));
        }
        store.delete(&key).await
    }
    .await;
    let _ = store.remove_bucket().await;
    outcome.map_err(|e| {
        let mut msg = e.message;
        for k in SECRET_KEYS {
            let s = text(secrets, k);
            if !s.is_empty() {
                msg = msg.replace(s, "***");
            }
        }
        ToolError::invalid_argument(format!("the storage backend cannot be used: {msg}"))
    })
}
