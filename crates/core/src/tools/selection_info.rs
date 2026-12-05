//! The numbers behind the explorer "Info" action on a selection (SPEC-0132 FR-3).
//!
//! One typed function, called by the REST route `GET /api/fs/{mount_id}/selection-info`
//! after `authorize`. REST only: it exists for the browser screen, no MCP twin.

use crate::errors::{Result, ToolError};
use crate::state::AppState;
use crate::storage::volume::VolumeClient;
use serde_json::{Value, json};
use std::collections::HashSet;

/// Paths one request may name. A bigger selection is refused, never cut, so the
/// totals the user reads always cover everything he selected.
pub(crate) const MAX_PATHS: usize = 500;

/// Totals of a selection. Folders are expanded to their files (recursively, the
/// trash left out); a file named twice, directly and through its folder, counts once.
///
/// * `up_to_date`: files whose converted metadata is current, plus the files no
///   converter would take (nothing to convert, nothing out of date).
/// * `searchable`: files with search entries or that would get some, which needs
///   an active project index mode and a text the indexer can read.
/// * `missing`: paths that no longer exist.
///
/// Cost: one walk per folder (capped by `iter_files`), then one node read per file
/// and, only with an active index mode, one read of each file to know it is text.
pub(crate) async fn selection_info(
    state: &AppState,
    mount: &str,
    paths: &[String],
) -> Result<Value> {
    if paths.is_empty() {
        return Err(ToolError::invalid_argument("path is required: name at least one path"));
    }
    if paths.len() > MAX_PATHS {
        return Err(ToolError::invalid_argument(format!(
            "too many paths: {} given, at most {MAX_PATHS} per request",
            paths.len()
        )));
    }
    let client = state.stores.client(mount).await?;
    let trash = state.safety.trash_root();
    let mut files: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let (mut folders, mut missing) = (0usize, 0usize);
    let mut named: HashSet<&str> = HashSet::new();
    for path in paths.iter().filter(|p| named.insert(p.as_str())) {
        match client.stat(path).await {
            Err(e) if e.code == crate::errors::code::NOT_FOUND => missing += 1,
            Err(e) => return Err(e),
            Ok(node) if node.is_dir() => {
                folders += 1;
                for (file, _) in crate::core::fs_ops::iter_files(&client, path, &[]).await? {
                    let in_trash = file == trash || file.starts_with(&format!("{trash}/"));
                    if !in_trash && seen.insert(file.clone()) {
                        files.push(file);
                    }
                }
            }
            Ok(_) => {
                if seen.insert(path.clone()) {
                    files.push(path.clone());
                }
            }
        }
    }
    let (bytes, up_to_date, searchable) = measure(state, mount, &client, &files).await?;
    Ok(json!({
        "files": files.len(),
        "folders": folders,
        "bytes": bytes,
        "up_to_date": up_to_date,
        "searchable": searchable,
        "missing": missing,
    }))
}

/// Bytes, up to date count and searchable count of `files`. A file that vanishes
/// during the walk is skipped: the answer describes what is there now.
async fn measure(
    state: &AppState,
    mount: &str,
    client: &VolumeClient,
    files: &[String],
) -> Result<(i64, usize, usize)> {
    let service = state.doc_service_for(mount).await?;
    let indexing = state.search.is_some() && state.admin.get_index_mode(mount).await?.is_active();
    let (mut bytes, mut up_to_date, mut searchable) = (0i64, 0usize, 0usize);
    for path in files {
        let Ok(node) = client.stat(path).await else { continue };
        bytes += node.size;
        let wants_conversion = service
            .as_ref()
            .is_some_and(|s| crate::docs::service::eligible_in(path, s.accepted_extensions()));
        if !wants_conversion || converted_is_current(client, path, &node.sha256).await? {
            up_to_date += 1;
        }
        if indexing && crate::search::indexer::index_text(client, path).await.is_some() {
            searchable += 1;
        }
    }
    Ok((bytes, up_to_date, searchable))
}

/// The stored conversion of `path` was made from the bytes the file has now.
async fn converted_is_current(
    client: &VolumeClient,
    path: &str,
    sha: &Option<String>,
) -> Result<bool> {
    let Some(store) = client.trash.as_deref() else { return Ok(false) };
    let kept = store.converted_set(path).await?;
    Ok(kept.is_some_and(|k| Some(&k.converted_sha) == sha.as_ref()))
}
