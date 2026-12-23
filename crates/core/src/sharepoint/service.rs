//! What the screen and the routes do with SharePoint: connect, link, sync. The schedule and the
//! tools come with part 2 of SPEC-0144.

use super::graph::{self, Failure, Microsoft, Poll};
use super::store::{Link, SharepointStore};
use super::sync;
use crate::drive::sync::Outcome;
use crate::errors::{Result, ToolError};
use crate::state::AppState;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Instant;

pub(crate) const DEFAULT_TARGET: &str = "/sharepoint";

/// What a person who started a connection sees until it ends.
#[derive(Clone, Debug)]
pub(crate) enum Connection {
    /// Open `verification_uri`, type `user_code`; the code lives `seconds_left` more seconds.
    Waiting { user_code: String, verification_uri: String, seconds_left: u64 },
    /// Why the last try ended without an account.
    Failed(String),
}

struct Pending {
    /// Tells a poller that a newer start replaced it.
    id: String,
    user_code: String,
    verification_uri: String,
    deadline: Instant,
    failed: Option<String>,
}

/// Keyed by the server (its admin database, so two servers in one process never meet, and a
/// freed address is never mistaken for an old one) and the person.
type Key = (String, String);
static PENDING: Mutex<Option<HashMap<Key, Pending>>> = Mutex::new(None);

fn key(state: &AppState, person: &str) -> Key {
    (state.config.infra.admin.path.clone(), person.to_string())
}
static BUSY: Mutex<Option<HashSet<(usize, String)>>> = Mutex::new(None);

pub(crate) fn store(state: &AppState) -> Result<SharepointStore> {
    state.admin.sharepoint().ok_or_else(|| ToolError::not_supported("SharePoint is not supported"))
}

/// The settings in force, or `ERR_NOT_SUPPORTED` when SharePoint is off.
pub(crate) async fn ensure_enabled(state: &AppState) -> Result<crate::config::SharepointConfig> {
    let cfg = state.sharepoint_config().await;
    if cfg.enabled { Ok(cfg) } else { Err(ToolError::not_supported("SharePoint is not enabled")) }
}

fn fail(f: Failure) -> ToolError {
    match f {
        Failure::NotFound => ToolError::not_found(f.text()),
        other => ToolError::invalid_argument(other.text()),
    }
}

/// How the connection of `person` stands, `None` when she started none (or it succeeded).
pub(crate) fn connection(state: &AppState, person: &str) -> Option<Connection> {
    let guard = PENDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let p = guard.as_ref()?.get(&key(state, person))?;
    if let Some(why) = &p.failed {
        return Some(Connection::Failed(why.clone()));
    }
    let left = p.deadline.saturating_duration_since(Instant::now()).as_secs();
    if left == 0 {
        return Some(Connection::Failed("the code expired before it was used".into()));
    }
    Some(Connection::Waiting {
        user_code: p.user_code.clone(),
        verification_uri: p.verification_uri.clone(),
        seconds_left: left,
    })
}

fn set_pending(key: Key, p: Option<Pending>) {
    let mut guard = PENDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let map = guard.get_or_insert_default();
    match p {
        Some(p) => {
            map.insert(key, p);
        }
        None => {
            map.remove(&key);
        }
    }
}

/// Whether the connection `id` of `person` is still the current one.
fn current(key: &Key, id: &str) -> bool {
    let guard = PENDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.as_ref().and_then(|m| m.get(key)).is_some_and(|p| p.id == id)
}

fn end_with(key: &Key, id: &str, failure: Option<String>) {
    if !current(key, id) {
        return;
    }
    match failure {
        Some(why) => {
            let mut guard = PENDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(p) = guard.as_mut().and_then(|m| m.get_mut(key)) {
                p.failed = Some(why);
            }
        }
        None => set_pending(key.clone(), None),
    }
}

/// Starts a sign in: Microsoft gives a code, the person types it on its page, and a background
/// task waits for her. A new start replaces the one she had.
pub(crate) async fn begin_connect(state: &Arc<AppState>, person: &str) -> Result<Connection> {
    let cfg = ensure_enabled(state).await?;
    let graph = Microsoft::new(&cfg).map_err(fail)?;
    let code = graph.start_device_code().await.map_err(fail)?;
    let id = uuid::Uuid::new_v4().simple().to_string();
    let k = key(state, person);
    set_pending(
        k.clone(),
        Some(Pending {
            id: id.clone(),
            user_code: code.user_code.clone(),
            verification_uri: code.verification_uri.clone(),
            deadline: Instant::now() + std::time::Duration::from_secs(code.expires_in),
            failed: None,
        }),
    );
    let (st, who, k2) = (state.clone(), person.to_string(), k);
    tokio::spawn(async move {
        let outcome = wait_for_sign_in(&st, &graph, &who, &k2, &id, &code).await;
        end_with(&k2, &id, outcome.err());
    });
    connection(state, person).ok_or_else(|| ToolError::internal("the sign in was not recorded"))
}

/// Polls until the person signed in, refused, or the code expired; stores the account on success.
async fn wait_for_sign_in(
    state: &AppState,
    graph: &Microsoft,
    person: &str,
    k: &Key,
    id: &str,
    code: &graph::DeviceCode,
) -> std::result::Result<(), String> {
    let deadline = Instant::now() + std::time::Duration::from_secs(code.expires_in);
    let mut interval = code.interval;
    while Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_secs(interval)).await;
        if !current(k, id) {
            return Ok(());
        }
        match graph.poll_device_code(&code.device_code).await {
            Poll::Pending => {}
            Poll::SlowDown => interval += 5,
            Poll::Failed(why) => return Err(why),
            Poll::Done(tokens) => {
                let refresh = tokens.refresh.ok_or_else(|| {
                    "Microsoft gave no refresh token; the sign in must allow offline_access"
                        .to_string()
                })?;
                let email = match tokens.id_token.as_deref().and_then(Microsoft::address_in) {
                    Some(a) => a,
                    None => graph.email(&tokens.access).await.map_err(|f| f.text())?,
                };
                let store = store(state).map_err(|e| e.message)?;
                store.save_account(person, &email, &refresh).await.map_err(|e| e.message)?;
                store.reactivate_links(person).await.map_err(|e| e.message)?;
                state.safety.record_activity(person, "sharepoint.connect", &email);
                return Ok(());
            }
        }
    }
    Err("the code expired before it was used".into())
}

pub(crate) async fn disconnect(state: &AppState, person: &str) -> Result<bool> {
    ensure_enabled(state).await?;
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
    let cfg = ensure_enabled(state).await?;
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
    let graph = Microsoft::new(&cfg).map_err(fail)?;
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
    ensure_enabled(state).await?;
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
    ensure_enabled(state).await?;
    let link = linked(state, project).await?;
    let _claim = Claim::take(state, project)?;
    sync::run(state, &link).await
}

/// A sync asked for by `person`: refused at once when busy, made in the background.
pub(crate) async fn start_sync(state: &Arc<AppState>, person: &str, project: &str) -> Result<Link> {
    ensure_enabled(state).await?;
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
