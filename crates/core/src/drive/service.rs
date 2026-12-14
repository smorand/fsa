//! What the screen and the routes do with Drive: connect, link, sync, and the schedule loop.

use super::google::{self, FOLDER, Failure, Google};
use super::store::{Account, DriveStore, Link};
use super::sync::{self, Outcome};
use crate::errors::{Result, ToolError, code};
use crate::state::AppState;
use chrono::{DateTime, Duration, Utc};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// How long the person has to come back from Google.
const STATE_LIFETIME: std::time::Duration = std::time::Duration::from_secs(600);
const MAX_STATES: usize = 1000;
const POLL: std::time::Duration = std::time::Duration::from_secs(60);
pub(crate) const DEFAULT_TARGET: &str = "/drive";

<<<<<<< HEAD
/// `state` to (person, started, begun by an MCP or REST call and so completable with no browser session).
type Pending = (String, Instant, bool);
static STATES: Mutex<Option<HashMap<String, Pending>>> = Mutex::new(None);
=======
static STATES: Mutex<Option<HashMap<String, (String, Instant)>>> = Mutex::new(None);
>>>>>>> feat/SPEC-0137-google-drive
static BUSY: Mutex<Option<HashSet<(usize, String)>>> = Mutex::new(None);

pub(crate) fn store(state: &AppState) -> Result<DriveStore> {
    state.admin.drive().ok_or_else(|| ToolError::not_supported("Google Drive is not supported"))
}

pub(crate) fn ensure_enabled(state: &AppState) -> Result<()> {
    if state.config.drive.enabled {
        Ok(())
    } else {
        Err(ToolError::not_supported("Google Drive is not enabled"))
    }
}

fn fail(f: Failure) -> ToolError {
    match f {
        Failure::NotFound => ToolError::not_found(f.text()),
        other => ToolError::invalid_argument(other.text()),
    }
}

<<<<<<< HEAD
/// The URL to send the person to, after remembering a one use `state` for her. `via_api` is a
/// connection started from a tool: its browser may hold no session of this server.
pub(crate) fn begin_connect(
    state: &AppState,
    person: &str,
    redirect_uri: &str,
    via_api: bool,
) -> Result<String> {
=======
/// The URL to send the person to, after remembering a one use `state` for her.
pub(crate) fn begin_connect(state: &AppState, person: &str, redirect_uri: &str) -> Result<String> {
>>>>>>> feat/SPEC-0137-google-drive
    ensure_enabled(state)?;
    let google = Google::new(&state.config.drive).map_err(fail)?;
    let token = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
    let mut guard = STATES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let map = guard.get_or_insert_default();
<<<<<<< HEAD
    map.retain(|_, (_, at, _)| at.elapsed() < STATE_LIFETIME);
    if map.len() >= MAX_STATES {
        return Err(ToolError::invalid_argument("too many Google connections in progress"));
    }
    map.insert(token.clone(), (person.to_string(), Instant::now(), via_api));
    Ok(google.authorize_url(redirect_uri, &token))
}

/// Redeems a `state`, once and in time, and says whose it was. A browser with a session must
/// be the person the state was made for; with none, only a state begun from a tool is accepted.
fn take_state(token: &str, session: Option<&str>) -> Option<String> {
    let mut guard = STATES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (who, at, via_api) = guard.get_or_insert_default().remove(token)?;
    let allowed = match session {
        Some(p) => p == who,
        None => via_api,
    };
    (allowed && at.elapsed() < STATE_LIFETIME).then_some(who)
=======
    map.retain(|_, (_, at)| at.elapsed() < STATE_LIFETIME);
    if map.len() >= MAX_STATES {
        return Err(ToolError::invalid_argument("too many Google connections in progress"));
    }
    map.insert(token.clone(), (person.to_string(), Instant::now()));
    Ok(google.authorize_url(redirect_uri, &token))
}

/// Redeems a `state`: once, by the person it was made for, in time.
fn take_state(token: &str, person: &str) -> bool {
    let mut guard = STATES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    match guard.get_or_insert_default().remove(token) {
        Some((who, at)) => who == person && at.elapsed() < STATE_LIFETIME,
        None => false,
    }
>>>>>>> feat/SPEC-0137-google-drive
}

/// The return from Google: checks the state, trades the code, stores the token.
pub(crate) async fn finish_connect(
    state: &AppState,
<<<<<<< HEAD
    session: Option<&str>,
=======
    person: &str,
>>>>>>> feat/SPEC-0137-google-drive
    code_: &str,
    st: &str,
    redirect_uri: &str,
) -> Result<Account> {
    ensure_enabled(state)?;
<<<<<<< HEAD
    let person = take_state(st, session).ok_or_else(|| {
        ToolError::forbidden("the Google connection expired or was not started here")
    })?;
    let person = person.as_str();
=======
    if !take_state(st, person) {
        return Err(ToolError::forbidden("the Google connection expired or was not started here"));
    }
>>>>>>> feat/SPEC-0137-google-drive
    let google = Google::new(&state.config.drive).map_err(fail)?;
    let tokens = google.exchange(code_, redirect_uri).await.map_err(fail)?;
    let refresh = tokens.refresh.ok_or_else(|| {
        ToolError::invalid_argument(
            "Google gave no refresh token; remove the app in your Google account permissions and connect again",
        )
    })?;
    let email = google.email(&tokens.access).await.map_err(fail)?;
    let store = store(state)?;
    store.save_account(person, &email, &refresh).await?;
    store.reactivate_links(person).await?;
    state.safety.record_activity(person, "drive.connect", &email);
    store.account(person).await?.ok_or_else(|| ToolError::internal("the account was not saved"))
}

pub(crate) async fn disconnect(state: &AppState, person: &str) -> Result<bool> {
    ensure_enabled(state)?;
    let removed = store(state)?.delete_account(person).await?;
    if removed {
        state.safety.record_activity(person, "drive.disconnect", "");
    }
    Ok(removed)
}

/// Links `folder` to `project`, after reading it with the person's own token.
pub(crate) async fn link(
    state: &AppState,
    person: &str,
    project: &str,
    folder: &str,
    target: &str,
) -> Result<Link> {
    ensure_enabled(state)?;
    state.admin.require_owner(project, person).await?;
    let id = google::folder_id(folder).ok_or_else(|| {
        ToolError::invalid_argument("not a Google Drive folder URL or identifier")
    })?;
    let target = if target.trim().is_empty() { DEFAULT_TARGET } else { target.trim() };
    let target = state.safety.normalize_path(target)?;
    if target == "/" {
        return Err(ToolError::invalid_argument("choose a folder of the project, not its root"));
    }
    let store = store(state)?;
    let token = store
        .refresh_token(person)
        .await?
        .ok_or_else(|| ToolError::invalid_argument("connect your Google account first"))?;
    let google = Google::new(&state.config.drive).map_err(fail)?;
    let access = google.refresh(token.expose()).await.map_err(fail)?;
    let entry = google.entry(&access, &id).await.map_err(fail)?;
    if entry.mime != FOLDER {
        return Err(ToolError::invalid_argument("this Drive item is a file, not a folder"));
    }
    let row = Link {
        project_id: project.to_string(),
        folder_id: id,
        folder_name: entry.name,
        target_dir: target,
        owner: person.to_string(),
        state: "ok".into(),
        last_at: None,
        last_status: None,
        last_summary: None,
        last_error: None,
    };
    store.put_link(&row).await?;
    state.safety.record_activity(person, "drive.link", &format!("{project}: {}", row.folder_name));
    Ok(row)
}

pub(crate) async fn unlink(state: &AppState, person: &str, project: &str) -> Result<bool> {
    ensure_enabled(state)?;
    state.admin.require_owner(project, person).await?;
    let gone = store(state)?.delete_link(project).await?;
    if gone {
        state.safety.record_activity(person, "drive.unlink", project);
    }
    Ok(gone)
}

/// One sync per project at a time.
pub(crate) struct Claim(usize, String);

impl Claim {
    pub(crate) fn take(state: &AppState, project: &str) -> Result<Self> {
        let key = (Arc::as_ptr(&state.stores) as usize, project.to_string());
        let mut busy = BUSY.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !busy.get_or_insert_default().insert(key.clone()) {
            return Err(ToolError::no_clobber("a sync of this project is already running"));
        }
        Ok(Self(key.0, key.1))
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        if let Some(busy) = BUSY.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_mut()
        {
            busy.remove(&(self.0, self.1.clone()));
        }
    }
}

pub(crate) fn is_busy(state: &AppState, project: &str) -> bool {
    let key = (Arc::as_ptr(&state.stores) as usize, project.to_string());
    BUSY.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .is_some_and(|b| b.contains(&key))
}

async fn linked(state: &AppState, project: &str) -> Result<Link> {
    store(state)?
        .link(project)
        .await?
        .ok_or_else(|| ToolError::not_found(format!("no Drive folder is linked to '{project}'")))
}

/// A sync, awaited. A failure is a recorded outcome, not an error.
pub(crate) async fn sync_now(state: &AppState, project: &str) -> Result<Outcome> {
    ensure_enabled(state)?;
    let link = linked(state, project).await?;
    let _claim = Claim::take(state, project)?;
    sync::run(state, &link).await
}

/// A sync asked for by `person`: refused at once when busy, made in the background.
pub(crate) async fn start_sync(state: &Arc<AppState>, person: &str, project: &str) -> Result<Link> {
    ensure_enabled(state)?;
    state.admin.require_owner(project, person).await?;
    let link = linked(state, project).await?;
    let claim = Claim::take(state, project)?;
    let (st, row) = (state.clone(), link.clone());
    tokio::spawn(async move {
        let _claim = claim;
        if let Err(e) = sync::run(&st, &row).await {
            tracing::warn!(error = %e.message, "drive sync not recorded");
        }
    });
    Ok(link)
}

/// Syncs every `ok` link that is due, and says how many it started.
pub(crate) async fn tick(state: &AppState, now: DateTime<Utc>) -> Result<usize> {
    let cfg = &state.config.drive;
    if !cfg.enabled || cfg.interval_hours == 0 {
        return Ok(0);
    }
    let mut done = 0;
    for link in store(state)?.links().await? {
        if link.state != "ok" {
            continue;
        }
        let last = link.last_at.as_deref().and_then(|t| DateTime::parse_from_rfc3339(t).ok());
        if last.is_some_and(|l| now.signed_duration_since(l) < Duration::hours(cfg.interval_hours))
        {
            continue;
        }
        match sync_now(state, &link.project_id).await {
            Ok(_) => done += 1,
            Err(e) if e.code == code::NO_CLOBBER => {}
            Err(e) => tracing::warn!(error = %e.message, "scheduled drive sync failed"),
        }
    }
    Ok(done)
}

pub(crate) fn spawn_loop(
    state: Arc<AppState>,
    mut stop: tokio::sync::oneshot::Receiver<()>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(POLL);
        loop {
            tokio::select! {
                _ = &mut stop => break,
                _ = ticker.tick() => {
                    if let Err(e) = tick(&state, Utc::now()).await {
                        tracing::warn!(error = %e.message, "drive schedule failed");
                    }
                }
            }
        }
    })
}
