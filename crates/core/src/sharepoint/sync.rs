//! One sync of a linked SharePoint folder: walk it, copy what is new or changed through the normal
//! write path, mark what left it, record a summary. Nothing is ever deleted from the project. The
//! pure helpers (names, joining, the copy itself, the summary) are those of the Drive sync.

use super::graph::{Entry, Failure, Microsoft};
use super::store::{Link, SharepointStore};
use crate::drive::sync::{Outcome, Summary, copy_one, disambiguate, join, note, safe_name};
use crate::errors::{Result, ToolError, code};
use crate::state::AppState;
use std::collections::{HashMap, HashSet, VecDeque};

/// Who the project audit names for the copies; the owner is named in the activity log.
pub(crate) const PERSON: &str = "system:sharepoint";
const MAX_DEPTH: usize = 10;
const MAX_FILES: usize = 5000;

struct Item {
    entry: Entry,
    rel: String,
}

/// Every file under `root`, with its path below it. The flag is false when the walk stopped short,
/// so nothing may be declared gone from it.
async fn walk(
    graph: &Microsoft,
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
            let (entries, next) = graph.children(access, &folder, page.as_deref()).await?;
            for e in entries {
                let base = safe_name(&e.name);
                if e.is_folder {
                    if depth + 1 > MAX_DEPTH {
                        complete = false;
                        summary.stopped.get_or_insert_with(|| "truncated".into());
                        continue;
                    }
                    // A child folder is read in the drive of its parent.
                    let packed = match super::graph::unpack(&folder) {
                        Some((drive, _)) => super::graph::pack(drive, &e.id),
                        None => continue,
                    };
                    queue.push_back((packed, format!("{prefix}{base}/"), depth + 1));
                    continue;
                }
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
                items.push(Item { entry: e, rel });
            }
            match next {
                Some(n) => page = Some(n),
                None => break,
            }
        }
    }
    Ok((items, complete))
}

async fn failed(
    store: &SharepointStore,
    project: &str,
    state: &str,
    error: String,
    summary: Summary,
) -> Result<Outcome> {
    let json = serde_json::to_string(&summary).unwrap_or_default();
    store.record_sync(project, state, "failed", &json, Some(&error)).await?;
    Ok(Outcome { status: "failed".into(), summary, error: Some(error) })
}

/// One sync of the link of `project`. A sync that cannot reach Microsoft is a recorded failure,
/// not an error; an error means the sync could not even be recorded.
pub(crate) async fn run(state: &AppState, link: &Link) -> Result<Outcome> {
    let project = link.project_id.as_str();
    let store = state
        .admin
        .sharepoint()
        .ok_or_else(|| ToolError::not_supported("SharePoint is not supported by this store"))?;
    let mut summary = Summary::default();
    let cfg = state.sharepoint_config().await;
    let graph = Microsoft::new(&cfg).map_err(|f| ToolError::internal(f.text()))?;

    let Some(token) = store.refresh_token(&link.owner).await? else {
        let why = "the owner of the link has no Microsoft account connected".to_string();
        return failed(&store, project, "reconnect", why, summary).await;
    };
    let access = match graph.refresh(token.expose()).await {
        Ok(a) => a,
        Err(Failure::Revoked) => {
            return failed(&store, project, "reconnect", Failure::Revoked.text(), summary).await;
        }
        Err(f) => return failed(&store, project, &link.state, f.text(), summary).await,
    };
    // Only a folder Microsoft says is gone or unreadable marks the link `error`; a Microsoft that
    // is down or slow leaves it as it was so the next try is not blocked.
    let after = |f: &Failure| {
        if *f == Failure::NotFound { "error".to_string() } else { link.state.clone() }
    };
    if let Err(f) = graph.entry(&access, &link.folder_id).await {
        return failed(&store, project, &after(&f), f.text(), summary).await;
    }
    let (items, complete) = match walk(&graph, &access, &link.folder_id, &mut summary).await {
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
        if item.entry.size.is_some_and(|s| s > cap as u64) {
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
        let fetched = graph.download(&access, &link.folder_id, &item.entry.id, cap).await;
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
        "sharepoint.sync",
        &format!("{project}: {status}, {} added, {} updated", summary.added, summary.updated),
    );
    Ok(Outcome { status: status.into(), summary, error })
}
