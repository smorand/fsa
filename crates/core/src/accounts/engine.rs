//! The accounts engine: the one implementation the pages and the tools call (SPEC-0120).

use super::store::{AccountStore, UserRow};
use super::{LocalAuth, lock, mfa, password, session};
use crate::errors::{Result, ToolError};
use std::sync::Arc;

pub struct SetupRequest<'a> {
    pub code: &'a str,
    pub email: &'a str,
    pub password: &'a str,
    pub confirm: &'a str,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SetupOutcome {
    Created { session_id: String, email: String },
    Closed,
    Locked(i64),
    BadCode,
    Invalid(&'static str),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Signed {
    pub session_id: String,
    pub email: String,
    pub must_change: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum LoginOutcome {
    Ok(Signed),
    /// The password was right and the person has the second factor on: the email key, for
    /// `issue_proof`. No session exists yet.
    NeedCode(String),
    Wrong,
    Locked(i64),
}

#[derive(Debug, PartialEq, Eq)]
pub enum CodeOutcome {
    Ok(Signed),
    Wrong,
    Locked(i64),
    /// No valid proof of a right password: expired, other browser, used, or dead.
    NoProof,
}

/// A proof of a right password is valid this long, inclusive.
const PROOF_SECONDS: i64 = 300;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionUser {
    pub email: String,
    pub user_id: String,
    pub must_change: bool,
    pub session_hash: String,
    /// SPEC-0146: the session was opened by OIDC SSO (or legacy Google), which already authenticated the person.
    pub via_sso: bool,
}

pub struct ChangeRequest<'a> {
    /// The signed in person: the email and the session come from the session, never from the form.
    pub user: &'a SessionUser,
    pub current: &'a str,
    pub new: &'a str,
    pub confirm: &'a str,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ChangeOutcome {
    Changed,
    WrongCurrent,
    Locked(i64),
    Invalid(&'static str),
}

pub enum MfaStartOutcome {
    /// The secret is shown once, with its address and QR (PNG as base64).
    Started {
        secret: String,
        otpauth: String,
        qr: String,
    },
    NoKey,
    AlreadyOn,
    WrongPassword,
    Locked(i64),
}

pub enum MfaConfirmOutcome {
    /// The protection is on; the recovery codes are shown once.
    On {
        codes: Vec<String>,
    },
    WrongCode,
    NoPending,
    Locked(i64),
}

#[derive(Debug, PartialEq, Eq)]
pub enum MfaDisableOutcome {
    Off,
    NotOn,
    Required,
    WrongPassword,
    WrongCode,
    Locked(i64),
}

// Hand written so a stray `{:?}` never prints a secret or a recovery code.
impl std::fmt::Debug for MfaStartOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Started { .. } => f.write_str("Started(redacted)"),
            Self::NoKey => f.write_str("NoKey"),
            Self::AlreadyOn => f.write_str("AlreadyOn"),
            Self::WrongPassword => f.write_str("WrongPassword"),
            Self::Locked(n) => write!(f, "Locked({n})"),
        }
    }
}

impl std::fmt::Debug for MfaConfirmOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::On { .. } => f.write_str("On(redacted)"),
            Self::WrongCode => f.write_str("WrongCode"),
            Self::NoPending => f.write_str("NoPending"),
            Self::Locked(n) => write!(f, "Locked({n})"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserView {
    pub email: String,
    pub user_id: String,
    pub is_admin: bool,
    pub disabled: bool,
    pub must_change: bool,
    /// Whether the second factor is on (filled by `list_users`).
    pub mfa: bool,
    /// RFC 3339 UTC, second precision.
    pub created_at: String,
}

pub struct Accounts {
    pub(crate) store: AccountStore,
    pub(crate) local: Arc<LocalAuth>,
    /// False when `auth.admins` is not empty: setup is then closed (FR-NEW-003).
    pub(crate) setup_allowed: bool,
}

/// The `local_session.via` value of a session opened by OIDC SSO (SPEC-0146).
pub(crate) const OIDC_VIA: &str = "oidc";
/// Legacy `local_session.via` value kept readable for existing sessions during upgrade.
const LEGACY_GOOGLE_VIA: &str = "google";
const SETUP_KEY: &str = "s:setup";
/// A session is touched in the store at most once a minute (the idle limit is hours).
const TOUCH_AFTER: i64 = 60;
pub const LAST_ADMIN_TEXT: &str = "The last active administrator cannot be disabled or demoted.";
pub const EXISTS_TEXT: &str = "A user with this email already exists.";
pub const NO_USER_TEXT: &str = "No such user.";
pub const CONFIRM_TEXT: &str = "The two passwords differ.";

/// A lock key never grows with the input: an email is cut at 254 characters.
fn email_lock_key(email_key: &str) -> String {
    format!("u:{}", email_key.chars().take(254).collect::<String>())
}

pub(crate) fn address_lock_key(addr: &str) -> String {
    format!("a:{}", addr.chars().take(64).collect::<String>())
}

fn rfc3339(secs: i64) -> String {
    chrono::DateTime::from_timestamp(secs, 0)
        .map(|d| d.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_default()
}

fn view(u: &UserRow) -> UserView {
    UserView {
        email: u.email.clone(),
        user_id: u.user_id.clone(),
        is_admin: u.is_admin,
        disabled: u.disabled,
        must_change: u.must_change,
        mfa: false,
        created_at: rfc3339(u.created_at),
    }
}

/// Hashing and verifying are CPU heavy by design: they run on the blocking pool.
async fn hash_async(pw: &str) -> Result<String> {
    let pw = pw.to_string();
    tokio::task::spawn_blocking(move || password::hash(&pw))
        .await
        .map_err(|_| ToolError::internal("the password hasher stopped"))?
}

impl Accounts {
    pub fn new(store: AccountStore, local: Arc<LocalAuth>, setup_allowed: bool) -> Self {
        Self { store, local, setup_allowed }
    }

    /// The engine of a running server; `None` when its admin store has no accounts.
    pub fn for_state(state: &crate::state::AppState) -> Option<Self> {
        let store = state.admin.accounts()?;
        Some(Self::new(store, state.identity.local().clone(), state.config.auth.admins.is_empty()))
    }

    /// Whether `person` has a local account that is not disabled.
    pub async fn has_active_user(&self, person: &str) -> bool {
        let key = password::normalize_email(person);
        matches!(self.store.user(&key).await, Ok(Some(u)) if !u.disabled)
    }

    pub async fn has_admin(&self) -> Result<bool> {
        self.store.has_admin().await
    }

    /// Reloads the set of active local administrators the synchronous checks read.
    pub async fn refresh_admins(&self) -> Result<()> {
        // Read and set under one gate, so two changes that finish out of order cannot leave a
        // stale set behind.
        let _gate = self.local.refresh_gate.lock().await;
        let keys = self.store.active_admin_keys().await?;
        self.local.set_admins(keys.into_iter().collect());
        Ok(())
    }

    /// The one place a password is verified: the stored hash, or the fixed hash when there is
    /// none, so an unknown email costs the same work (FR-NEW-004).
    async fn check_password(&self, typed: &str, stored: Option<&str>) -> bool {
        self.local.count_check();
        // A password over the limit is never right: the check still runs on the fixed hash.
        let typed_len = typed.chars().count();
        let typed = if typed_len > password::MAX_LEN { String::new() } else { typed.to_string() };
        // An account made by Google sign in holds no password (an empty hash): it is judged
        // on the fixed hash like an unknown email, so it can never be signed in with one.
        let stored = stored.filter(|s| !s.is_empty());
        let (typed, phc) =
            (typed.to_string(), stored.unwrap_or(password::dummy_hash()).to_string());
        let ok = tokio::task::spawn_blocking(move || password::verify(&typed, &phc))
            .await
            .unwrap_or(false);
        ok && stored.is_some() && typed_len <= password::MAX_LEN
    }

    /// The longest lock standing on any of `keys`, in whole seconds.
    async fn locked(&self, keys: &[String]) -> Result<Option<i64>> {
        let now = self.local.now();
        let mut longest = None;
        for k in keys {
            if let Some(n) = self.store.failure(k).await?.remaining(now) {
                longest = longest.max(Some(n));
            }
        }
        Ok(longest)
    }

    /// Counts the attempt on every key before the password is judged. `Some(seconds)` when a key
    /// is locked: the attempt is refused and nothing is verified.
    async fn reserve(&self, keys: &[String]) -> Result<Option<i64>> {
        let now = self.local.now();
        for k in keys {
            if !self.store.record_failure(k, now).await? {
                return Ok(self.locked(keys).await?.or(Some(1)));
            }
        }
        Ok(None)
    }

    /// The password was right: the attempt was not a failure.
    async fn release(&self, keys: &[String]) -> Result<()> {
        for k in keys {
            self.store.release_attempt(k).await?;
        }
        Ok(())
    }

    async fn clear(&self, keys: &[String]) -> Result<()> {
        for k in keys {
            self.store.clear_failure(k).await?;
        }
        Ok(())
    }

    pub(crate) async fn new_session(
        &self,
        key: &str,
        presented: Option<&str>,
        via: Option<&str>,
    ) -> Result<String> {
        if let Some(old) = presented {
            self.store.delete_session(&session::hash_id(old)).await?;
        }
        let id = session::new_id();
        self.store.insert_session(&session::hash_id(&id), key, self.local.now(), via).await?;
        Ok(id)
    }

    pub async fn setup(&self, req: &SetupRequest<'_>, addr: &str) -> Result<SetupOutcome> {
        let closed = |this: &Self| !this.setup_allowed || !this.local.setup_open();
        if closed(self) || self.store.has_admin().await? {
            return Ok(SetupOutcome::Closed);
        }
        let keys = [address_lock_key(addr), SETUP_KEY.to_string()];
        if let Some(n) = self.locked(&keys).await? {
            return Ok(SetupOutcome::Locked(n));
        }
        // The setup code has 128 bits: counting a wrong guess after the check is enough, a
        // parallel burst cannot find it. Right codes are never counted.
        if !self.local.check_setup_code(req.code) {
            // The code may have been spent by a setup that finished meanwhile.
            if closed(self) {
                return Ok(SetupOutcome::Closed);
            }
            let now = self.local.now();
            for k in &keys {
                self.store.record_failure(k, now).await?;
            }
            return Ok(SetupOutcome::BadCode);
        }
        let email = password::normalize_email(req.email);
        if !password::valid_email(&email) {
            return Ok(SetupOutcome::Invalid(password::EMAIL_TEXT));
        }
        if let Err(text) = password::check_rules(req.password, &email) {
            return Ok(SetupOutcome::Invalid(text));
        }
        if req.password != req.confirm {
            return Ok(SetupOutcome::Invalid(CONFIRM_TEXT));
        }
        let hash = hash_async(req.password).await?;
        let now = self.local.now();
        let row = UserRow {
            email_key: email.clone(),
            user_id: uuid::Uuid::new_v4().to_string(),
            email: email.clone(),
            password_hash: hash,
            is_admin: true,
            disabled: false,
            must_change: false,
            created_at: now,
            password_changed_at: now,
        };
        let mut tx = self.store.begin().await?;
        if !AccountStore::claim_setup_in(&mut tx).await?
            || AccountStore::has_admin_in(&mut tx).await?
        {
            return Ok(SetupOutcome::Closed);
        }
        AccountStore::insert_user_in(&mut tx, &row).await?;
        tx.commit().await?;
        self.local.close_setup();
        self.clear(&[SETUP_KEY.to_string()]).await?;
        self.refresh_admins().await?;
        let session_id = self.new_session(&email, None, None).await?;
        tracing::info!(user_id = %row.user_id, "first administrator created");
        Ok(SetupOutcome::Created { session_id, email })
    }

    pub async fn login(
        &self,
        email: &str,
        password_typed: &str,
        presented: Option<&str>,
        addr: &str,
    ) -> Result<LoginOutcome> {
        let key = password::normalize_email(email);
        let keys = [email_lock_key(&key), address_lock_key(addr)];
        if let Some(n) = self.locked(&keys).await? {
            return Ok(LoginOutcome::Locked(n));
        }
        if let Some(n) = self.reserve(&keys).await? {
            return Ok(LoginOutcome::Locked(n));
        }
        let user = self.store.user(&key).await?;
        let ok = self
            .check_password(password_typed, user.as_ref().map(|u| u.password_hash.as_str()))
            .await;
        let Some(user) = user.filter(|u| ok && !u.disabled) else {
            return Ok(LoginOutcome::Wrong);
        };
        if self.mfa_on(&user.email).await {
            // A new attempt starts at the code step: nothing is cleared, the attempt is not a failure.
            self.release(&keys).await?;
            return Ok(LoginOutcome::NeedCode(user.email_key));
        }
        // Only the person's own counter is forgiven: clearing the address counter would let one
        // valid account reset the address lock and spray passwords at the others.
        self.clear(&keys[..1]).await?;
        self.release(&keys[1..]).await?;
        let session_id = self.new_session(&user.email_key, presented, None).await?;
        tracing::info!(user_id = %user.user_id, "signed in");
        Ok(LoginOutcome::Ok(Signed {
            session_id,
            email: user.email,
            must_change: user.must_change,
        }))
    }

    /// Records the right password for `csrf_cookie`'s browser; returns the proof id to set as a cookie.
    pub async fn issue_proof(&self, email_key: &str, csrf_cookie: &str) -> Result<String> {
        let id = session::new_id();
        self.store
            .put_proof(
                &session::hash_id(&id),
                email_key,
                &session::hash_id(csrf_cookie),
                self.local.now(),
            )
            .await?;
        Ok(id)
    }

    /// The code step of a sign in: `code` (6 digits) xor `recovery`, exactly one filled.
    pub async fn verify_code(
        &self,
        proof_id: &str,
        csrf_cookie: &str,
        code: &str,
        recovery: &str,
        presented: Option<&str>,
        addr: &str,
    ) -> Result<CodeOutcome> {
        let phash = session::hash_id(proof_id);
        let Some((key, csrf_hash, created)) = self.store.proof(&phash).await? else {
            return Ok(CodeOutcome::NoProof);
        };
        let bound = password::ct_eq(csrf_hash.as_bytes(), session::hash_id(csrf_cookie).as_bytes());
        if !bound || self.local.now() - created > PROOF_SECONDS {
            return Ok(CodeOutcome::NoProof);
        }
        let user = self.store.user(&key).await?.filter(|u| !u.disabled);
        let row = self.store.mfa_row(&key).await?.filter(|r| r.on);
        let (Some(user), Some(row)) = (user, row) else { return Ok(CodeOutcome::NoProof) };
        let keys = [email_lock_key(&key), address_lock_key(addr)];
        if let Some(n) = self.locked(&keys).await? {
            return Ok(CodeOutcome::Locked(n));
        }
        if let Some(n) = self.reserve(&keys).await? {
            return Ok(CodeOutcome::Locked(n));
        }
        let mut tx = self.store.begin().await?;
        let accepted = match (code.trim().is_empty(), recovery.trim().is_empty()) {
            (false, true) => {
                // A secret the key cannot open gives the same refusal as a wrong code.
                let step = row
                    .secret
                    .as_deref()
                    .and_then(|s| self.store.open_secret(s))
                    .and_then(|s| mfa::match_step(&s, code, self.local.now()));
                match step {
                    Some(st) => AccountStore::take_step_in(&mut tx, &key, st as i64).await?,
                    None => false,
                }
            }
            (true, false) => match mfa::normalize_recovery(recovery) {
                Some(n) => {
                    AccountStore::spend_recovery_in(&mut tx, &key, &mfa::recovery_hash(&n)).await?
                }
                None => false,
            },
            _ => false,
        };
        if !accepted || !AccountStore::spend_proof_in(&mut tx, &phash).await? {
            return Ok(CodeOutcome::Wrong);
        }
        tx.commit().await?;
        self.clear(&keys[..1]).await?;
        self.release(&keys[1..]).await?;
        let session_id = self.new_session(&user.email_key, presented, None).await?;
        tracing::info!(user_id = %user.user_id, "signed in with a second factor");
        Ok(CodeOutcome::Ok(Signed { session_id, email: user.email, must_change: user.must_change }))
    }

    /// Starts the second factor: a new pending secret, the current password required.
    pub async fn mfa_start(
        &self,
        user: &SessionUser,
        current: &str,
        addr: &str,
    ) -> Result<MfaStartOutcome> {
        if !self.store.has_key() {
            return Ok(MfaStartOutcome::NoKey);
        }
        let key = password::normalize_email(&user.email);
        let keys = [email_lock_key(&key), address_lock_key(addr)];
        if let Some(n) = self.reserve(&keys).await? {
            return Ok(MfaStartOutcome::Locked(n));
        }
        if self.store.mfa_row(&key).await?.is_some_and(|r| r.on) {
            self.release(&keys).await?;
            return Ok(MfaStartOutcome::AlreadyOn);
        }
        // A deleted account must not leave the attempt counted.
        let Some(row) = self.store.user(&key).await? else {
            self.release(&keys).await?;
            return Err(ToolError::forbidden("no local account"));
        };
        if !self.check_password(current, Some(&row.password_hash)).await {
            return Ok(MfaStartOutcome::WrongPassword);
        }
        self.release(&keys).await?;
        let secret = mfa::new_secret();
        let sealed = self.store.seal_secret(&secret).ok_or_else(|| ToolError::internal("seal"))?;
        self.store.set_pending(&key, &sealed).await?;
        let otpauth = mfa::otpauth(&secret, &row.email).map_err(ToolError::internal)?;
        let qr = mfa::qr_base64(&secret, &row.email).map_err(ToolError::internal)?;
        Ok(MfaStartOutcome::Started { secret, otpauth, qr })
    }

    /// Confirms the pending secret with one valid code and turns the protection on.
    pub async fn mfa_confirm(
        &self,
        user: &SessionUser,
        code: &str,
        addr: &str,
    ) -> Result<MfaConfirmOutcome> {
        let key = password::normalize_email(&user.email);
        let keys = [email_lock_key(&key), address_lock_key(addr)];
        if let Some(n) = self.reserve(&keys).await? {
            return Ok(MfaConfirmOutcome::Locked(n));
        }
        let pending = self.store.mfa_row(&key).await?.filter(|r| !r.on).and_then(|r| r.pending);
        let Some(sealed) = pending.as_deref() else {
            self.release(&keys).await?;
            return Ok(MfaConfirmOutcome::NoPending);
        };
        let Some(secret) = self.store.open_secret(sealed) else {
            // The key cannot open it: drop it, this is not a wrong code.
            self.store.clear_pending(&key).await?;
            self.release(&keys).await?;
            return Ok(MfaConfirmOutcome::NoPending);
        };
        let step = mfa::match_step(&secret, code, self.local.now());
        let Some(step) = step else { return Ok(MfaConfirmOutcome::WrongCode) };
        let codes = mfa::new_recovery_codes();
        let hashes: Vec<String> = codes
            .iter()
            .filter_map(|c| mfa::normalize_recovery(c))
            .map(|n| mfa::recovery_hash(&n))
            .collect();
        let mut tx = self.store.begin().await?;
        if !AccountStore::enable_mfa_in(&mut tx, &key, sealed, step as i64).await? {
            // The pending secret was replaced or the protection came on meanwhile: the typed
            // code was not wrong, there is simply no such setup any more.
            drop(tx);
            self.release(&keys).await?;
            return Ok(MfaConfirmOutcome::NoPending);
        }
        AccountStore::replace_recovery_in(&mut tx, &key, &hashes).await?;
        AccountStore::delete_sessions_of_in(&mut tx, &key, Some(&user.session_hash)).await?;
        tx.commit().await?;
        self.clear(&keys[..1]).await?;
        self.release(&keys[1..]).await?;
        tracing::info!(user_id = %user.user_id, "second factor on");
        Ok(MfaConfirmOutcome::On { codes })
    }

    /// Whether the person has the second factor on.
    pub async fn mfa_on(&self, email: &str) -> bool {
        let key = password::normalize_email(email);
        // A read error counts as on: failing open would skip the code step.
        match self.store.mfa_row(&key).await {
            Ok(Some(r)) => r.on,
            Ok(None) => false,
            Err(_) => true,
        }
    }

    /// Turns the protection off: the current password and a valid code or recovery code.
    /// One attempt is counted before the password is judged and stays counted unless the
    /// code is right; a right password alone is not a failure on its own.
    pub async fn mfa_disable(
        &self,
        user: &SessionUser,
        current: &str,
        code: &str,
        addr: &str,
    ) -> Result<MfaDisableOutcome> {
        use MfaDisableOutcome as D;
        let key = password::normalize_email(&user.email);
        let keys = [email_lock_key(&key), address_lock_key(addr)];
        if let Some(n) = self.locked(&keys).await? {
            return Ok(D::Locked(n));
        }
        let row = self.store.mfa_row(&key).await?;
        let Some(row) = row.filter(|r| r.on) else { return Ok(D::NotOn) };
        if self.local.require_mfa() {
            return Ok(D::Required);
        }
        if let Some(n) = self.reserve(&keys).await? {
            return Ok(D::Locked(n));
        }
        let Some(u) = self.store.user(&key).await? else {
            self.release(&keys).await?;
            return Err(ToolError::forbidden("no local account"));
        };
        if !self.check_password(current, Some(&u.password_hash)).await {
            return Ok(D::WrongPassword);
        }
        let mut tx = self.store.begin().await?;
        let accepted = if let Some(n) = mfa::normalize_recovery(code) {
            AccountStore::spend_recovery_in(&mut tx, &key, &mfa::recovery_hash(&n)).await?
        } else {
            // A secret the key cannot open makes every code wrong; recovery codes still work.
            let step = row
                .secret
                .as_deref()
                .and_then(|s| self.store.open_secret(s))
                .and_then(|s| mfa::match_step(&s, code, self.local.now()));
            match step {
                Some(st) => AccountStore::take_step_in(&mut tx, &key, st as i64).await?,
                None => false,
            }
        };
        if !accepted {
            return Ok(D::WrongCode);
        }
        AccountStore::disable_mfa_in(&mut tx, &key).await?;
        AccountStore::delete_sessions_of_in(&mut tx, &key, Some(&user.session_hash)).await?;
        tx.commit().await?;
        self.clear(&keys[..1]).await?;
        self.release(&keys[1..]).await?;
        tracing::info!(user_id = %user.user_id, "second factor off");
        Ok(D::Off)
    }

    pub async fn session_user(&self, session_id: &str) -> Result<Option<SessionUser>> {
        let hash = session::hash_id(session_id);
        let Some((user, created, seen, via)) = self.store.session(&hash).await? else {
            return Ok(None);
        };
        let now = self.local.now();
        if user.disabled || !session::is_live(created, seen, now) {
            self.store.delete_session(&hash).await?;
            return Ok(None);
        }
        if now - seen >= TOUCH_AFTER {
            self.store.touch_session(&hash, now).await?;
        }
        Ok(Some(SessionUser {
            email: user.email,
            user_id: user.user_id,
            must_change: user.must_change,
            session_hash: hash,
            via_sso: matches!(via.as_deref(), Some(OIDC_VIA | LEGACY_GOOGLE_VIA)),
        }))
    }

    pub async fn logout(&self, session_id: &str) -> Result<()> {
        self.store.delete_session(&session::hash_id(session_id)).await
    }

    pub async fn change_password(
        &self,
        req: &ChangeRequest<'_>,
        addr: &str,
    ) -> Result<ChangeOutcome> {
        let key = password::normalize_email(&req.user.email);
        let keys = [email_lock_key(&key), address_lock_key(addr)];
        if let Some(n) = self.locked(&keys).await? {
            return Ok(ChangeOutcome::Locked(n));
        }
        let user =
            self.store.user(&key).await?.ok_or_else(|| ToolError::forbidden("no local account"))?;
        if let Some(n) = self.reserve(&keys).await? {
            return Ok(ChangeOutcome::Locked(n));
        }
        // An SSO only account has no current password to give: its SSO session is the proof.
        let no_password = user.password_hash.is_empty() && req.user.via_sso;
        if !no_password && !self.check_password(req.current, Some(&user.password_hash)).await {
            return Ok(ChangeOutcome::WrongCurrent);
        }
        self.release(&keys).await?;
        if let Err(text) = password::check_rules(req.new, &user.email) {
            return Ok(ChangeOutcome::Invalid(text));
        }
        // The one time password an administrator saw must not survive the forced change.
        if self.check_password(req.new, Some(&user.password_hash)).await {
            return Ok(ChangeOutcome::Invalid("the new password must differ from the current one"));
        }
        if req.new != req.confirm {
            return Ok(ChangeOutcome::Invalid(CONFIRM_TEXT));
        }
        let hash = hash_async(req.new).await?;
        let mut tx = self.store.begin().await?;
        AccountStore::set_password_in(&mut tx, &key, &hash, false, self.local.now()).await?;
        AccountStore::delete_sessions_of_in(&mut tx, &key, Some(&req.user.session_hash)).await?;
        tx.commit().await?;
        self.clear(&keys[..1]).await?;
        tracing::info!(user_id = %user.user_id, "password changed");
        Ok(ChangeOutcome::Changed)
    }

    pub async fn create_user(&self, email: &str, is_admin: bool) -> Result<(UserView, String)> {
        let email = password::normalize_email(email);
        if !password::valid_email(&email) {
            return Err(ToolError::invalid_argument(password::EMAIL_TEXT));
        }
        let otp = password::one_time_password();
        let now = self.local.now();
        let row = UserRow {
            email_key: email.clone(),
            user_id: uuid::Uuid::new_v4().to_string(),
            email,
            password_hash: hash_async(&otp).await?,
            is_admin,
            disabled: false,
            must_change: true,
            created_at: now,
            password_changed_at: now,
        };
        let mut tx = self.store.begin().await?;
        if !AccountStore::insert_user_in(&mut tx, &row).await? {
            return Err(ToolError::no_clobber(EXISTS_TEXT));
        }
        tx.commit().await?;
        self.refresh_admins().await?;
        tracing::info!(user_id = %row.user_id, admin = is_admin, "user created");
        Ok((view(&row), otp))
    }

    pub async fn list_users(&self) -> Result<Vec<UserView>> {
        let mut out = Vec::new();
        for u in self.store.users().await? {
            let mut v = view(&u);
            v.mfa = self.mfa_on(&u.email).await;
            out.push(v);
        }
        Ok(out)
    }

    /// Applies a change to the flags of one user under the `admins` slot, refusing it when it
    /// would take the last active administrator away.
    async fn change_flags(
        &self,
        email: &str,
        apply: impl Fn(&UserRow) -> (bool, bool),
        end_sessions: bool,
    ) -> Result<UserView> {
        let key = password::normalize_email(email);
        if !password::valid_email(&key) {
            return Err(ToolError::invalid_argument(password::EMAIL_TEXT));
        }
        let mut tx = self.store.begin().await?;
        AccountStore::take_slot_in(&mut tx, "admins").await?;
        let user = AccountStore::user_in(&mut tx, &key)
            .await?
            .ok_or_else(|| ToolError::not_found(NO_USER_TEXT))?;
        let (admin, disabled) = apply(&user);
        let still_active_admin = admin && !disabled;
        if user.active_admin()
            && !still_active_admin
            && AccountStore::other_active_admins_in(&mut tx, &key).await? == 0
        {
            return Err(ToolError::no_clobber(LAST_ADMIN_TEXT));
        }
        AccountStore::set_flags_in(&mut tx, &key, admin, disabled).await?;
        if end_sessions {
            AccountStore::delete_sessions_of_in(&mut tx, &key, None).await?;
        }
        tx.commit().await?;
        self.refresh_admins().await?;
        tracing::info!(user_id = %user.user_id, admin, disabled, "user changed");
        Ok(view(&UserRow { is_admin: admin, disabled, ..user }))
    }

    pub async fn set_disabled(&self, email: &str, disabled: bool) -> Result<UserView> {
        self.change_flags(email, |u| (u.is_admin, disabled), disabled).await
    }

    pub async fn set_admin(&self, email: &str, is_admin: bool) -> Result<UserView> {
        self.change_flags(email, |u| (is_admin, u.disabled), false).await
    }

    pub async fn reset_password(&self, email: &str) -> Result<(UserView, String)> {
        let key = password::normalize_email(email);
        if !password::valid_email(&key) {
            return Err(ToolError::invalid_argument(password::EMAIL_TEXT));
        }
        let otp = password::one_time_password();
        let hash = hash_async(&otp).await?;
        let mut tx = self.store.begin().await?;
        let user = AccountStore::user_in(&mut tx, &key)
            .await?
            .ok_or_else(|| ToolError::not_found(NO_USER_TEXT))?;
        AccountStore::set_password_in(&mut tx, &key, &hash, true, self.local.now()).await?;
        AccountStore::delete_sessions_of_in(&mut tx, &key, None).await?;
        tx.commit().await?;
        self.store.clear_failure(&email_lock_key(&key)).await?;
        tracing::info!(user_id = %user.user_id, "password reset");
        Ok((view(&UserRow { must_change: true, ..user }), otp))
    }

    /// Administrator reset of the second factor (FR-NEW-010): secret, codes, proofs and every
    /// session go; idempotent. The log line holds the person id only, never a secret.
    pub async fn reset_mfa(&self, email: &str) -> Result<UserView> {
        let key = password::normalize_email(email);
        if !password::valid_email(&key) {
            return Err(ToolError::invalid_argument(password::EMAIL_TEXT));
        }
        let mut tx = self.store.begin().await?;
        let user = AccountStore::user_in(&mut tx, &key)
            .await?
            .ok_or_else(|| ToolError::not_found(NO_USER_TEXT))?;
        AccountStore::disable_mfa_in(&mut tx, &key).await?;
        AccountStore::delete_sessions_of_in(&mut tx, &key, None).await?;
        tx.commit().await?;
        self.store.clear_failure(&email_lock_key(&key)).await?;
        tracing::info!(user_id = %user.user_id, "account.mfa_reset");
        Ok(view(&user))
    }
}

#[allow(dead_code)]
const _: i64 = lock::THRESHOLD;
