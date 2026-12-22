//! What the screen and the routes do with SharePoint: connect, link, sync. The schedule and the
//! tools come with part 2 of SPEC-0144.

use super::graph::{self, Failure, Microsoft};
use super::store::{Account, Link, SharepointStore};
use super::sync;
use crate::drive::sync::Outcome;
use crate::errors::{Result, ToolError};
use crate::state::AppState;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// How long the person has to come back from Microsoft.
const STATE_LIFETIME: std::time::Duration = std::time::Duration::from_secs(600);
const MAX_STATES: usize = 1000;
pub(crate) const DEFAULT_TARGET: &str = "/sharepoint";

/// `state` to (person, started).
type Pending = (String, Instant);
static STATES: Mutex<Option<HashMap<String, Pending>>> = Mutex::new(None);
static BUSY: Mutex<Option<HashSet<(usize, String)>>> = Mutex::new(None);

pub(crate) fn store(state: &AppState) -> Result<SharepointStore> {
    state.admin.sharepoint().ok_or_else(|| ToolError::not_supported("SharePoint is not supported"))
}

pub(crate) fn ensure_enabled(state: &AppState) -> Result<()> {
    if state.config.sharepoint.enabled {
        Ok(())
    } else {
        Err(ToolError::not_supported("SharePoint is not enabled"))
    }
}

fn fail(f: Failure) -> ToolError {
    match f {
        Failure::NotFound => ToolError::not_found(f.text()),
        other => ToolError::invalid_argument(other.text()),
    }
}

/// The URL to send the person to, after remembering a one use `state` for her.
pub(crate) fn begin_connect(state: &AppState, person: &str, redirect_uri: &str) -> Result<String> {
    ensure_enabled(state)?;
    let graph = Microsoft::new(&state.config.sharepoint).map_err(fail)?;
    let token = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
    let mut guard = STATES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let map = guard.get_or_insert_default();
    map.retain(|_, (_, at)| at.elapsed() < STATE_LIFETIME);
    if map.len() >= MAX_STATES {
        return Err(ToolError::invalid_argument("too many Microsoft connections in progress"));
    }
    map.insert(token.clone(), (person.to_string(), Instant::now()));
    Ok(graph.authorize_url(redirect_uri, &token))
}

/// Redeems a `state`, once and in time, and says whose it was: the browser must be the person
/// the state was made for.
fn take_state(token: &str, session: &str) -> Option<String> {
    let mut guard = STATES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (who, at) = guard.get_or_insert_default().remove(token)?;
    (who == session && at.elapsed() < STATE_LIFETIME).then_some(who)
}

/// The return from Microsoft: checks the state, trades the code, stores the token.
pub(crate) async fn finish_connect(
    state: &AppState,
    session: &str,
    code_: &str,
    st: &str,
    redirect_uri: &str,
) -> Result<Account> {
    ensure_enabled(state)?;
    let person = take_state(st, session).ok_or_else(|| {
        ToolError::forbidden("the Microsoft connection expired or was not started here")
    })?;
    let person = person.as_str();
    let graph = Microsoft::new(&state.config.sharepoint).map_err(fail)?;
    let tokens = graph.exchange(code_, redirect_uri).await.map_err(fail)?;
    let refresh = tokens.refresh.ok_or_else(|| {
        ToolError::invalid_argument(
            "Microsoft gave no refresh token; check that the application allows offline_access and connect again",
        )
    })?;
    let email = graph.email(&tokens.access).await.map_err(fail)?;
    let store = store(state)?;
    store.save_account(person, &email, &refresh).await?;
    store.reactivate_links(person).await?;
    state.safety.record_activity(person, "sharepoint.connect", &email);
    store.account(person).await?.ok_or_else(|| ToolError::internal("the account was not saved"))
}

pub(crate) async fn disconnect(state: &AppState, person: &str) -> Result<bool> {
    ensure_enabled(state)?;
    let removed = store(state)?.delete_account(person).await?;
    if removed {
        state.safety.record_activity(person, "sharepoint.disconnect", "");
    }
    Ok(removed)
}

/// Links the folder at `address` to `project`, after reading it with the person's own token.
/// An address that is a file, or on no SharePoint host, is refused.
pub(crate) async fn link(
    state: &AppState,
    person: &str,
    project: &str,
    address: &str,
    target: &str,
) -> Result<Link> {
    ensure_enabled(state)?;
    state.admin.require_owner(project, person).await?;
    let address = graph::sharepoint_address(address).ok_or_else(|| {
        ToolError::invalid_argument(
            "not a SharePoint folder address: paste the https address of the folder as the browser shows it",
        )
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
        .ok_or_else(|| ToolError::invalid_argument("connect your Microsoft account first"))?;
    let graph = Microsoft::new(&state.config.sharepoint).map_err(fail)?;
    let access = graph.refresh(token.expose()).await.map_err(fail)?;
    let (folder_id, entry) = graph.resolve(&access, &address).await.map_err(fail)?;
    if !entry.is_folder {
        return Err(ToolError::invalid_argument("this SharePoint item is a file, not a folder"));
    }
    let row = Link {
        project_id: project.to_string(),
        folder_id,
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
    state.safety.record_activity(
        person,
        "sharepoint.link",
        &format!("{project}: {}", row.folder_name),
    );
    Ok(row)
}

pub(crate) async fn unlink(state: &AppState, person: &str, project: &str) -> Result<bool> {
    ensure_enabled(state)?;
    state.admin.require_owner(project, person).await?;
    let gone = store(state)?.delete_link(project).await?;
    if gone {
        state.safety.record_activity(person, "sharepoint.unlink", project);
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
    store(state)?.link(project).await?.ok_or_else(|| {
        ToolError::not_found(format!("no SharePoint folder is linked to '{project}'"))
    })
}

/// A sync, awaited. A failure is a recorded outcome, not an error.
#[cfg_attr(not(test), allow(dead_code))]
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
            tracing::warn!(error = %e.message, "sharepoint sync not recorded");
        }
    });
    Ok(link)
}
