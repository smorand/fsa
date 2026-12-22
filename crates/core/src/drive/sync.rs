//! One sync of a linked folder: walk Drive, copy what is new or changed through the normal write
//! path, mark what left Drive, record a summary. Nothing is ever deleted from the project.

use super::google::{Entry, FOLDER, Failure, Google};
use super::store::{DriveStore, Link};
use crate::core::fs_ops;
use crate::errors::{Result, ToolError, code};
use crate::state::AppState;
use serde::Serialize;
use std::collections::{HashMap, HashSet, VecDeque};

/// Who the project audit names for the copies; the owner is named in the activity log.
pub(crate) const PERSON: &str = "system:drive";
const MAX_DEPTH: usize = 10;
const MAX_FILES: usize = 5000;
const MAX_ERRORS: usize = 20;

const DOCX: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml.document";
const XLSX: &str = "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet";
const PPTX: &str = "application/vnd.openxmlformats-officedocument.presentationml.presentation";

#[derive(Debug, Default, Serialize, Clone, PartialEq, Eq)]
pub(crate) struct Summary {
    pub added: u64,
    pub updated: u64,
    pub unchanged: u64,
    pub skipped_too_big: u64,
    pub skipped_unsupported: u64,
    pub absent: u64,
    pub errors: Vec<String>,
    /// Why the run did not look at everything: `quota`, `truncated`.
    pub stopped: Option<String>,
}

/// Read by the tests; the callers record it in the link row.
#[derive(Debug)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct Outcome {
    /// `ok`, `partial` or `failed`.
    pub status: String,
    pub summary: Summary,
    pub error: Option<String>,
}

/// A file or folder name that cannot leave its folder or break a path.
pub(crate) fn safe_name(name: &str) -> String {
    let mut s: String = name
        .chars()
        .map(|c| if matches!(c, '/' | '\\' | '\0') || c.is_control() { '_' } else { c })
        .collect();
    s = s.trim().to_string();
    if s.is_empty() || s == "." || s == ".." {
        s = format!("unnamed{}", if s.is_empty() { "" } else { "_" });
    }
    if s.chars().count() > 150 {
        let keep: String = s.chars().take(150).collect();
        s = keep;
    }
    s
}

fn native(mime: &str) -> Option<(&'static str, &'static str)> {
    match mime {
        "application/vnd.google-apps.document" => Some((DOCX, ".docx")),
        "application/vnd.google-apps.spreadsheet" => Some((XLSX, ".xlsx")),
        "application/vnd.google-apps.presentation" => Some((PPTX, ".pptx")),
        _ => None,
    }
}

struct Item {
    entry: Entry,
    rel: String,
    export: Option<&'static str>,
}

/// Inserts `-<id prefix>` before the extension.
pub(crate) fn disambiguate(rel: &str, id: &str) -> String {
    let tag: String = id.chars().take(8).collect();
    match rel.rsplit_once('.') {
        Some((stem, ext)) if !stem.ends_with('/') && !stem.is_empty() => {
            format!("{stem}-{tag}.{ext}")
        }
        _ => format!("{rel}-{tag}"),
    }
}

async fn walk(
    google: &Google,
    access: &str,
    root: &str,
    summary: &mut Summary,
) -> std::result::Result<(Vec<Item>, bool), Failure> {
    let mut items: Vec<Item> = Vec::new();
    let mut taken: HashSet<String> = HashSet::new();
    let mut queue = VecDeque::from([(root.to_string(), String::new(), 0usize)]);
    let mut complete = true;
    while let Some((folder, prefix, depth)) = queue.pop_front() {
        let mut page: Option<String> = None;
        loop {
            let (entries, next) = google.children(access, &folder, page.as_deref()).await?;
            for e in entries {
                let base = safe_name(&e.name);
                if e.mime == FOLDER {
                    if depth + 1 > MAX_DEPTH {
                        complete = false;
                        summary.stopped.get_or_insert_with(|| "truncated".into());
                        continue;
                    }
                    queue.push_back((e.id.clone(), format!("{prefix}{base}/"), depth + 1));
                    continue;
                }
                let (export, base) = match native(&e.mime) {
                    Some((mime, ext)) => (
                        Some(mime),
                        if base.ends_with(ext) { base } else { format!("{base}{ext}") },
                    ),
                    None if e.mime.starts_with("application/vnd.google-apps.") => {
                        summary.skipped_unsupported += 1;
                        continue;
                    }
                    None => (None, base),
                };
                if items.len() >= MAX_FILES {
                    complete = false;
                    summary.stopped.get_or_insert_with(|| "truncated".into());
                    continue;
                }
                let mut rel = format!("{prefix}{base}");
                if !taken.insert(rel.clone()) {
                    rel = disambiguate(&rel, &e.id);
                    taken.insert(rel.clone());
                }
                items.push(Item { entry: e, rel, export });
            }
            match next {
                Some(n) => page = Some(n),
                None => break,
            }
        }
    }
    Ok((items, complete))
}

pub(crate) fn note(summary: &mut Summary, text: String) {
    if summary.errors.len() < MAX_ERRORS {
        summary.errors.push(text);
    }
}

pub(crate) fn join(target: &str, rel: &str) -> String {
    format!("{}/{}", target.trim_end_matches('/'), rel)
}

/// Copies one file. Returns the size written.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn copy_one(
    state: &AppState,
    person: &str,
    project: &str,
    dest: &str,
    data: &[u8],
) -> Result<()> {
    let client = state.stores.client(project).await?;
    let doc = state.doc_service_for(project).await?;
    let documentation =
        doc.as_deref().is_some_and(|d| fs_ops::ensure_documentable(Some(d), dest).is_ok());
    if client.exists(dest).await? {
        state.safety.record_read(person, project, dest);
    }
    let result = fs_ops::write_bytes_documented(
        &client,
        &state.safety,
        doc.as_deref(),
        person,
        project,
        dest,
        data,
        true,
        true,
        documentation,
    )
    .await;
    state.safety.refund_write(person, project, data.len() as i64);
    let result = result?;
    if let Ok(text) = std::str::from_utf8(data) {
        crate::search::indexer::after_write(state, project, dest, text).await;
    }
    crate::search::indexer::after_companion(state, project, &result, &client).await;
    Ok(())
}

async fn failed(
    store: &DriveStore,
    project: &str,
    state: &str,
    error: String,
    summary: Summary,
) -> Result<Outcome> {
    let json = serde_json::to_string(&summary).unwrap_or_default();
    store.record_sync(project, state, "failed", &json, Some(&error)).await?;
    Ok(Outcome { status: "failed".into(), summary, error: Some(error) })
}

/// One sync of the link of `project`. A sync that cannot reach Drive is a recorded failure, not
/// an error; an error means the sync could not even be recorded.
pub(crate) async fn run(state: &AppState, link: &Link) -> Result<Outcome> {
    let project = link.project_id.as_str();
    let store = state
        .admin
        .drive()
        .ok_or_else(|| ToolError::not_supported("Google Drive is not supported by this store"))?;
    let mut summary = Summary::default();
    let cfg = &state.config.drive;
    let google = Google::new(cfg).map_err(|f| ToolError::internal(f.text()))?;

    let Some(token) = store.refresh_token(&link.owner).await? else {
        let why = "the owner of the link has no Google account connected".to_string();
        return failed(&store, project, "reconnect", why, summary).await;
    };
    let access = match google.refresh(token.expose()).await {
        Ok(a) => a,
        Err(Failure::Revoked) => {
            return failed(&store, project, "reconnect", Failure::Revoked.text(), summary).await;
        }
        Err(f) => return failed(&store, project, &link.state, f.text(), summary).await,
    };
    // Only a folder Google says is gone or unreadable marks the link `error`; a Google that is
    // down or slow leaves it as it was so the next try is not blocked.
    let after = |f: &Failure| {
        if *f == Failure::NotFound { "error".to_string() } else { link.state.clone() }
    };
    if let Err(f) = google.entry(&access, &link.folder_id).await {
        return failed(&store, project, &after(&f), f.text(), summary).await;
    }
    let (items, complete) = match walk(&google, &access, &link.folder_id, &mut summary).await {
        Ok(w) => w,
        Err(f) => return failed(&store, project, &after(&f), f.text(), summary).await,
    };

    let known: HashMap<String, _> = store.files(project).await?;
    let cap = usize::try_from(cfg.max_file_mb).unwrap_or(100) * 1024 * 1024;
    let client = state.stores.client(project).await?;
    let mut seen: HashSet<String> = HashSet::new();
    'files: for item in &items {
        seen.insert(item.entry.id.clone());
        let dest = match state.safety.normalize_path(&join(&link.target_dir, &item.rel)) {
            Ok(d) => d,
            Err(e) => {
                note(&mut summary, format!("{}: {}", item.rel, e.message));
                continue;
            }
        };
        if item.export.is_none() && item.entry.size.is_some_and(|s| s > cap as u64) {
            summary.skipped_too_big += 1;
            note(&mut summary, format!("{}: above the size limit", item.rel));
            continue;
        }
        let version = item.entry.key();
        let previous = known.get(&item.entry.id);
        let there = client.exists(&dest).await.unwrap_or(false);
        if previous.is_some_and(|p| p.version == version && p.path == dest) && there {
            if previous.is_some_and(|p| p.absent) {
                store.set_absent(project, &item.entry.id, false).await?;
            }
            summary.unchanged += 1;
            continue;
        }
        let fetched = match item.export {
            Some(mime) => google.export(&access, &item.entry.id, mime, cap).await,
            None => google.download(&access, &item.entry.id, cap).await,
        };
        let data = match fetched {
            Ok(d) => d,
            Err(Failure::TooBig) => {
                summary.skipped_too_big += 1;
                note(&mut summary, format!("{}: above the size limit", item.rel));
                continue;
            }
            Err(Failure::Revoked) => {
                return failed(&store, project, "reconnect", Failure::Revoked.text(), summary)
                    .await;
            }
            Err(f) => {
                note(&mut summary, format!("{}: {}", item.rel, f.text()));
                continue;
            }
        };
        match copy_one(state, PERSON, project, &dest, &data).await {
            Ok(()) => {
                store.put_file(project, &item.entry.id, &dest, &version).await?;
                if previous.is_some() { summary.updated += 1 } else { summary.added += 1 }
            }
            Err(e)
                if e.code == code::PROJECT_QUOTA_EXCEEDED
                    || e.code == code::WRITE_QUOTA_EXCEEDED =>
            {
                summary.stopped = Some("quota".into());
                note(&mut summary, format!("{}: {}", item.rel, e.message));
                break 'files;
            }
            Err(e) => note(&mut summary, format!("{}: {}", item.rel, e.message)),
        }
    }

    // Marked only after a walk that saw everything: a truncated walk proves nothing is gone.
    if complete && summary.stopped.is_none() {
        for (id, copied) in &known {
            if !seen.contains(id) && !copied.absent {
                store.set_absent(project, id, true).await?;
                summary.absent += 1;
            }
        }
    }
    let clean = summary.errors.is_empty() && summary.stopped.is_none();
    let status = if clean { "ok" } else { "partial" };
    let error = summary.stopped.as_ref().map(|s| format!("stopped: {s}"));
    let json = serde_json::to_string(&summary).unwrap_or_default();
    store.record_sync(project, "ok", status, &json, error.as_deref()).await?;
    state.safety.record_activity(
        &link.owner,
        "drive.sync",
        &format!("{project}: {status}, {} added, {} updated", summary.added, summary.updated),
    );
    Ok(Outcome { status: status.into(), summary, error })
}
