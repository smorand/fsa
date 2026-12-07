//! Local accounts: setup, login, sessions and users administration (SPEC-0120).
//!
//! [`LocalAuth`] is the in memory half (clock, the set of local administrators, the setup
//! code, the password check counter); it lives inside the identity resolver so the
//! synchronous `AppState::is_admin` and every test built from an `AppState` literal reach
//! it. [`engine::Accounts`] is the one implementation the pages and the tools call.

pub mod engine;
pub(crate) mod google;
pub mod layer;
pub mod lock;
pub mod mfa;
pub mod pages;
mod pages_mfa;
mod pages_pat;
mod pages_users;
pub mod password;
pub mod pat;
#[cfg(test)]
mod pat_e2e;
pub mod session;
pub mod store;
pub mod url;

use std::collections::HashSet;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Mutex, RwLock};

#[derive(Default)]
pub struct LocalAuth {
    /// Seconds added to the real clock: the seam of the time tests (design 14.3).
    offset: AtomicI64,
    admins: RwLock<HashSet<String>>,
    /// SHA-256 of the setup code while setup is open; the code itself is never kept.
    setup: Mutex<Option<[u8; 32]>>,
    checks: AtomicU64,
    /// `auth.require_mfa` as running (set once at boot).
    require_mfa: std::sync::atomic::AtomicBool,
    /// Serializes the reload of the administrator set (see `Accounts::refresh_admins`).
    pub(crate) refresh_gate: tokio::sync::Mutex<()>,
    /// Random per process: keys the sign out token.
    secret: std::sync::OnceLock<[u8; 32]>,
    /// SPEC-0135: pending Google sign ins, the Google key cache and its HTTP client.
    google: google::GoogleAuth,
}

impl LocalAuth {
    /// Unix seconds, plus the test offset.
    pub fn now(&self) -> i64 {
        chrono::Utc::now().timestamp() + self.offset.load(Ordering::SeqCst)
    }

    /// Moves the clock forward (tests only).
    pub fn advance(&self, seconds: i64) {
        self.offset.fetch_add(seconds, Ordering::SeqCst);
    }

    pub(crate) fn google(&self) -> &google::GoogleAuth {
        &self.google
    }

    pub fn require_mfa(&self) -> bool {
        self.require_mfa.load(Ordering::SeqCst)
    }

    pub fn set_require_mfa(&self, on: bool) {
        self.require_mfa.store(on, Ordering::SeqCst);
    }

    /// Whether `person` is an active local administrator.
    pub fn is_admin(&self, person: &str) -> bool {
        let key = password::normalize_email(person);
        self.admins.read().unwrap_or_else(std::sync::PoisonError::into_inner).contains(&key)
    }

    pub(crate) fn set_admins(&self, admins: HashSet<String>) {
        *self.admins.write().unwrap_or_else(std::sync::PoisonError::into_inner) = admins;
    }

    /// Opens setup: a new random code of 128 bits as 8 groups of 4 hexadecimal digits; only
    /// its hash is kept (FR-NEW-001).
    pub fn open_setup(&self) -> String {
        use rand::RngCore;
        let mut raw = [0u8; 16];
        rand::rngs::OsRng.fill_bytes(&mut raw);
        let hex = hex::encode(raw);
        let code = hex
            .as_bytes()
            .chunks(4)
            .map(|c| std::str::from_utf8(c).unwrap())
            .collect::<Vec<_>>()
            .join("-");
        *self.setup.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(code_hash(&code));
        code
    }

    pub fn setup_open(&self) -> bool {
        self.setup.lock().unwrap_or_else(std::sync::PoisonError::into_inner).is_some()
    }

    /// Constant time check of a typed code against the kept hash.
    pub(crate) fn check_setup_code(&self, typed: &str) -> bool {
        let kept = *self.setup.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match kept {
            Some(h) => password::ct_eq(&h, &code_hash(typed.trim())),
            None => false,
        }
    }

    pub(crate) fn close_setup(&self) {
        *self.setup.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    /// The token of the sign out button of `person` (FR-NEW-008): a keyed hash, so it is bound
    /// to the person and unknown to anyone else, with no state to keep.
    pub fn logout_token(&self, person: &str) -> String {
        use rand::RngCore;
        use sha2::{Digest, Sha256};
        let secret = self.secret.get_or_init(|| {
            let mut s = [0u8; 32];
            rand::rngs::OsRng.fill_bytes(&mut s);
            s
        });
        let mut h = Sha256::new();
        h.update(secret);
        h.update(b"\0logout\0");
        h.update(password::normalize_email(person).as_bytes());
        hex::encode(h.finalize())
    }

    /// How many password hash checks ran (real or against the fixed hash). Tests read it.
    pub fn password_checks(&self) -> u64 {
        self.checks.load(Ordering::SeqCst)
    }

    /// The one place a password is verified: against the stored hash, or against the fixed
    /// hash when there is none, so an unknown email costs the same work (FR-NEW-004).
    pub(crate) fn count_check(&self) {
        self.checks.fetch_add(1, Ordering::SeqCst);
    }
}

fn code_hash(code: &str) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    Sha256::digest(code.as_bytes()).into()
}

/// Opens setup and writes its one line when the server needs a first administrator: no
/// administrator in the configuration and none stored. The code goes to `out` (standard
/// output in production) and once to the log; only its hash is kept (FR-NEW-001).
/// Returns whether a code was printed.
pub async fn announce_setup(
    state: &crate::state::AppState,
    out: &mut (dyn std::io::Write + Send),
    base: &str,
) -> bool {
    let Some(accounts) = engine::Accounts::for_state(state) else {
        return false;
    };
    if !accounts.setup_allowed || accounts.has_admin().await.unwrap_or(true) {
        return false;
    }
    let code = state.identity.local().open_setup();
    let line = format!("setup code: {code} open {}/setup", base.trim_end_matches('/'));
    if writeln!(out, "{line}").and_then(|()| out.flush()).is_err() {
        return false;
    }
    tracing::info!("{line}");
    true
}

#[cfg(test)]
mod engine_e2e;
#[cfg(all(test, feature = "postgres"))]
mod engine_pg_e2e;
#[cfg(test)]
mod git_key_e2e;
#[cfg(test)]
mod google_e2e;
#[cfg(test)]
mod mfa_e2e;
#[cfg(test)]
mod mfa_login_e2e;
#[cfg(test)]
mod mfa_pages_e2e;
#[cfg(test)]
mod mfa_require_e2e;
#[cfg(test)]
mod mfa_unit_e2e;
#[cfg(test)]
mod pages_e2e;
#[cfg(test)]
mod pages_users_e2e;
#[cfg(test)]
mod reach_e2e;
#[cfg(test)]
mod start_e2e;
#[cfg(test)]
mod testkit;
#[cfg(test)]
mod tools_e2e;
#[cfg(test)]
mod unit_e2e;
