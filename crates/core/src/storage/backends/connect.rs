//! The pending Google Drive connections of storage backends (SPEC-0139 G2): a one use `state`
//! that remembers who started it and for what, for ten minutes, in memory only.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const LIFETIME: Duration = Duration::from_secs(600);
const MAX_PENDING: usize = 200;

#[derive(Debug, Clone)]
pub(crate) struct Pending {
    pub person: String,
    pub name: String,
    pub access: Vec<String>,
    /// A backend whose token is being replaced.
    pub reconnect: Option<String>,
    /// Begun from a tool: the browser that comes back may hold no session of this server.
    pub via_api: bool,
    at: Instant,
}

static PENDING: Mutex<Option<HashMap<String, Pending>>> = Mutex::new(None);

/// Remembers a connection and returns its `state`; `None` when too many are waiting.
pub(crate) fn begin(
    person: &str,
    name: &str,
    access: &[String],
    reconnect: Option<String>,
    via_api: bool,
) -> Option<String> {
    let token = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
    let mut guard = PENDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let map = guard.get_or_insert_default();
    map.retain(|_, p| p.at.elapsed() < LIFETIME);
    if map.len() >= MAX_PENDING {
        return None;
    }
    map.insert(
        token.clone(),
        Pending {
            person: person.into(),
            name: name.into(),
            access: access.to_vec(),
            reconnect,
            via_api,
            at: Instant::now(),
        },
    );
    Some(token)
}

/// Redeems a `state` once and in time. A browser with a session must be the person who started it;
/// one with none is accepted only for a connection begun from a tool.
pub(crate) fn take(token: &str, session: Option<&str>) -> Option<Pending> {
    let mut guard = PENDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let p = guard.get_or_insert_default().remove(token)?;
    let allowed = match session {
        Some(s) => s.eq_ignore_ascii_case(&p.person),
        None => p.via_api,
    };
    (allowed && p.at.elapsed() < LIFETIME).then_some(p)
}
