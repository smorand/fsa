//! One backup: dump the rows, copy the blobs, upload the snapshot, then apply
//! retention. In that order a snapshot never lists a blob that was not copied.

use super::archive::{self, Manifest, TableEntry};
use super::dump::{self, Dump};
use super::objects::Bucket;
use crate::config::ServerConfig;
use crate::errors::{Result, ToolError};
use crate::state::AppState;
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

const SNAPSHOTS: &str = "snapshots/";
const BLOBS: &str = "blobs/";

/// Tells whether two servers hold the same master key without revealing it.
pub(crate) fn fingerprint(key: &[u8; 32]) -> String {
    let mut h = Sha256::new();
    h.update(b"fsa backup master key fingerprint");
    h.update(key);
    hex::encode(h.finalize())
}

/// `fsa-<yyyymmddThhmmssZ>-<8 hex>.tar.gz`; anything else is never touched.
pub(crate) fn is_snapshot_name(name: &str) -> bool {
    let Some(core) = name.strip_prefix("fsa-").and_then(|n| n.strip_suffix(".tar.gz")) else {
        return false;
    };
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    let b = core.as_bytes();
    core.is_ascii()
        && b.len() == 25
        && digits(&core[..8])
        && b[8] == b'T'
        && digits(&core[9..15])
        && &core[15..17] == "Z-"
        && core[17..].bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[derive(Debug, Default)]
pub(crate) struct Outcome {
    pub size: u64,
    pub rows: u64,
    pub files_sent: u64,
    /// What went wrong after the snapshot was safely stored.
    pub warning: Option<String>,
}

pub(crate) async fn backup(state: &AppState, now: DateTime<Utc>) -> Result<Outcome> {
    let config = &state.config;
    let bucket = Bucket::new(&config.backup)?;
    let relational = state.stores.relational();
    let dumped = dump::dump(config, relational).await?;

    let (blobs, files_sent) = if config.backup.include_files {
        copy_blobs(config, relational, &bucket, &dumped).await?
    } else {
        Default::default()
    };

    let mut files = BTreeMap::new();
    let mut tables = Vec::new();
    let mut rows = 0;
    for (file, table) in dumped.files {
        rows += table.rows;
        tables.push(TableEntry {
            file: file.clone(),
            rows: table.rows,
            sha256: archive::sha256(&table.data),
        });
        files.insert(file, table.data);
    }
    let manifest = Manifest {
        format: archive::FORMAT,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        key_fingerprint: relational.master_key().as_ref().map(fingerprint),
        tables,
        blobs,
    };
    let data = archive::build(&manifest, &files)?;
    let unique = uuid::Uuid::new_v4().simple().to_string();
    let name = format!("fsa-{}-{}.tar.gz", now.format("%Y%m%dT%H%M%SZ"), &unique[..8]);
    bucket.put(&format!("{SNAPSHOTS}{name}"), &data).await?;

    // The snapshot is stored: a retention failure must not turn it into a failure.
    let keep = usize::try_from(config.backup.keep).unwrap_or(1);
    let warning =
        retain(&bucket, keep, &name).await.err().map(|e| format!("retention: {}", e.message));
    Ok(Outcome { size: data.len() as u64, rows, files_sent, warning })
}

type Blobs = BTreeMap<String, Vec<String>>;

/// Copies the blobs of every project that the bucket does not hold yet: what the
/// blob store lists plus what the rows point at. Returns the keys per project and
/// how many were sent.
async fn copy_blobs(
    config: &ServerConfig,
    registry: &crate::storage::RelationalRegistry,
    bucket: &Bucket,
    dumped: &Dump,
) -> Result<(Blobs, u64)> {
    let there: BTreeSet<String> = bucket.list(BLOBS).await?.into_iter().collect();
    let mut listed = Blobs::new();
    let mut sent = 0;
    for project in &dumped.projects {
        let store = crate::storage::backends::legacy::blob_store(config, registry, project).await?;
        let referenced = dumped.referenced.get(project).cloned().unwrap_or_default();
        let mut keys = referenced.clone();
        keys.extend(store.list().await?.into_iter().map(|e| e.key));
        // A `.tmp-` entry is a local write in progress, not a blob.
        keys.retain(|k| !k.starts_with("export:") && !k.starts_with(".tmp-"));
        let mut kept = Vec::with_capacity(keys.len());
        for key in keys {
            let name = format!("{BLOBS}{project}/{key}");
            if !there.contains(&name) {
                match store.get(&key, 0, None).await {
                    Ok(data) => bucket.put(&name, &data).await?,
                    // Nothing points at it and it went away: not part of the data.
                    Err(e)
                        if e.code == crate::errors::code::NOT_FOUND
                            && !referenced.contains(&key) =>
                    {
                        continue;
                    }
                    Err(e) => {
                        return Err(ToolError::internal(format!(
                            "cannot read blob {key} of project {project}: {}",
                            e.message
                        )));
                    }
                }
                sent += 1;
            }
            kept.push(key);
        }
        listed.insert(project.clone(), kept);
    }
    Ok((listed, sent))
}

/// Whether an object under `blobs/` has the shape of a blob this server writes;
/// anything else is someone else's and is never removed.
fn is_blob_object(name: &str) -> bool {
    let Some((_, key)) = name.strip_prefix(BLOBS).and_then(|n| n.split_once('/')) else {
        return false;
    };
    let hash = key.strip_prefix("git:").unwrap_or(key);
    matches!(hash.len(), 40 | 64) && hash.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The names of the snapshots in the folder, oldest first.
pub(crate) async fn snapshots(bucket: &Bucket) -> Result<Vec<String>> {
    let names = bucket.list(SNAPSHOTS).await?;
    Ok(names
        .iter()
        .filter_map(|n| n.strip_prefix(SNAPSHOTS))
        .filter(|n| is_snapshot_name(n))
        .map(str::to_string)
        .collect())
}

/// Deletes the snapshots beyond the newest `keep`, never the one just made (a
/// clock that was ahead would otherwise remove it at once), then the copied blobs
/// no retained snapshot lists. Every retained manifest is read before the first
/// blob goes: one that cannot be read may list any of them.
async fn retain(bucket: &Bucket, keep: usize, made: &str) -> Result<()> {
    let names = snapshots(bucket).await?;
    let excess = names.len().saturating_sub(keep);
    let (old, newest) = names.split_at(excess);
    for name in old.iter().filter(|n| *n != made) {
        bucket.delete(&format!("{SNAPSHOTS}{name}")).await?;
    }
    let copied = bucket.list(BLOBS).await?;
    if copied.is_empty() {
        return Ok(());
    }
    let mut listed = BTreeSet::new();
    let made = old.iter().filter(|n| *n == made);
    for name in newest.iter().chain(made) {
        let data = bucket.get(&format!("{SNAPSHOTS}{name}")).await?;
        let snapshot = archive::read(&data).map_err(|e| {
            ToolError::internal(format!("no blob removed, {name} cannot be read: {}", e.message))
        })?;
        for (project, keys) in snapshot.manifest.blobs {
            listed.extend(keys.into_iter().map(|k| format!("{BLOBS}{project}/{k}")));
        }
    }
    for name in copied.iter().filter(|n| is_blob_object(n) && !listed.contains(*n)) {
        bucket.delete(name).await?;
    }
    Ok(())
}
