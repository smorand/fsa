//! The accounts engine: the one implementation the pages and the tools call (SPEC-0120).

use super::store::{AccountStore, UserRow};
use super::{LocalAuth, lock, password, session};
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
    Wrong,
    Locked(i64),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionUser {
    pub email: String,
    pub user_id: String,
    pub must_change: bool,
    pub session_hash: String,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserView {
    pub email: String,
    pub user_id: String,
    pub is_admin: bool,
    pub disabled: bool,
    pub must_change: bool,
    /// RFC 3339 UTC, second precision.
    pub created_at: String,
}

pub struct Accounts {
    pub(crate) store: AccountStore,
    pub(crate) local: Arc<LocalAuth>,
    /// False when `auth.admins` is not empty: setup is then closed (FR-NEW-003).
    pub(crate) setup_allowed: bool,
}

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

fn address_lock_key(addr: &str) -> String {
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

    async fn new_session(&self, key: &str, presented: Option<&str>) -> Result<String> {
        if let Some(old) = presented {
            self.store.delete_session(&session::hash_id(old)).await?;
        }
        let id = session::new_id();
        self.store.insert_session(&session::hash_id(&id), key, self.local.now()).await?;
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
        let session_id = self.new_session(&email, None).await?;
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
        // Only the person's own counter is forgiven: clearing the address counter would let one
        // valid account reset the address lock and spray passwords at the others.
        self.clear(&keys[..1]).await?;
        self.release(&keys[1..]).await?;
        let session_id = self.new_session(&user.email_key, presented).await?;
        tracing::info!(user_id = %user.user_id, "signed in");
        Ok(LoginOutcome::Ok(Signed {
            session_id,
            email: user.email,
            must_change: user.must_change,
        }))
    }

    pub async fn session_user(&self, session_id: &str) -> Result<Option<SessionUser>> {
        let hash = session::hash_id(session_id);
        let Some((user, created, seen)) = self.store.session(&hash).await? else { return Ok(None) };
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
        if !self.check_password(req.current, Some(&user.password_hash)).await {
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
        Ok(self.store.users().await?.iter().map(view).collect())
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
}

#[allow(dead_code)]
const _: i64 = lock::THRESHOLD;
