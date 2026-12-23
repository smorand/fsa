//! Personal access tokens: format, keyed HMAC SHA256, store and engine (SPEC-0122).

use super::engine::{Accounts, address_lock_key};
use super::password::{ct_eq, normalize_email};
use super::store::AccountStore;
use crate::errors::{Result, ToolError};
use crate::storage::rel::{Query, RowValues};
use serde::Serialize;
use sha2::{Digest, Sha256};

pub const TOKEN_PREFIX: &str = "fsa_pat_";
pub const DEFAULT_DAYS: i64 = 90;
pub const MAX_DAYS: i64 = 365;
pub const MAX_NAME_LEN: usize = 100;
const TOUCH_INTERVAL: i64 = 60;
const PAT_COLS: &str = "token_id, email_key, owner_email, name, prefix, token_salt, token_hash, \
    created_at, expires_at, last_used_at, revoked_at";

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct PatView {
    pub token_id: String,
    pub owner_email: String,
    pub name: String,
    pub prefix: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub last_used_at: Option<i64>,
    pub revoked_at: Option<i64>,
}

/// Returned once on creation; `Debug` redacts the raw token.
#[derive(Clone)]
pub struct CreatedPat {
    pub view: PatView,
    pub token: String,
}

impl std::fmt::Debug for CreatedPat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreatedPat")
            .field("view", &self.view)
            .field("token", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PatOutcome {
    Ok(String),
    Invalid,
    Locked(i64),
}

#[derive(Clone, Debug)]
pub(crate) struct PatRow {
    pub token_id: String,
    pub email_key: String,
    pub owner_email: String,
    pub name: String,
    pub prefix: String,
    pub token_salt: String,
    pub token_hash: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub last_used_at: Option<i64>,
    pub revoked_at: Option<i64>,
}

impl From<PatRow> for PatView {
    fn from(r: PatRow) -> Self {
        Self {
            token_id: r.token_id,
            owner_email: r.owner_email,
            name: r.name,
            prefix: r.prefix,
            created_at: r.created_at,
            expires_at: r.expires_at,
            last_used_at: r.last_used_at,
            revoked_at: r.revoked_at,
        }
    }
}

pub fn is_pat(raw: &str) -> bool {
    raw.starts_with(TOKEN_PREFIX)
}

/// Returns `"fsa_pat_<8 lowercase hex>"` when `raw` matches the personal access token shape.
pub fn parse_prefix(raw: &str) -> Option<String> {
    let rest = raw.strip_prefix(TOKEN_PREFIX)?;
    let (id_hex, secret) = rest.split_once('_')?;
    let valid_hex = id_hex.len() == 8
        && id_hex.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if !valid_hex || secret.is_empty() {
        return None;
    }
    Some(format!("{TOKEN_PREFIX}{id_hex}"))
}

/// Generates `(raw_token, visible_prefix)` using independent random bytes for prefix and secret.
pub fn generate() -> (String, String) {
    use base64::Engine;
    use rand::RngCore;
    let mut prefix_bytes = [0u8; 4];
    let mut secret_bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut prefix_bytes);
    rand::rngs::OsRng.fill_bytes(&mut secret_bytes);
    let visible = format!("{TOKEN_PREFIX}{}", hex::encode(prefix_bytes));
    let secret = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(secret_bytes);
    (format!("{visible}_{secret}"), visible)
}

pub fn new_salt() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

fn new_token_id() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// Pure RFC 2104 HMAC SHA256 over `sha2::Sha256` (no extra crate needed).
fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        let h = Sha256::digest(key);
        block[..32].copy_from_slice(&h);
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= block[i];
        opad[i] ^= block[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(msg);
    let inner_digest = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_digest);
    outer.finalize().into()
}

fn derive_keyed(master_key: &[u8; 32], salt: &str) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"fsa-pat-key-v1\0");
    h.update(master_key);
    h.update(salt.as_bytes());
    h.finalize().into()
}

fn derive_salted(salt: &str) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"fsa-pat-salt-v1\0");
    h.update(salt.as_bytes());
    h.finalize().into()
}

/// Computes the stored hash: keyed by master key + salt when a master key is configured (`k1:`),
/// or by per token salt otherwise (`s1:`).
pub fn hash_token(raw: &str, salt: &str, master_key: Option<&[u8; 32]>) -> String {
    if let Some(mk) = master_key {
        let k = derive_keyed(mk, salt);
        format!("k1:{}", hex::encode(hmac_sha256(&k, raw.as_bytes())))
    } else {
        let k = derive_salted(salt);
        format!("s1:{}", hex::encode(hmac_sha256(&k, raw.as_bytes())))
    }
}

/// Constant time verification matching the scheme tag of `stored`.
pub fn verify_hash(raw: &str, salt: &str, stored: &str, master_key: Option<&[u8; 32]>) -> bool {
    let expected = if stored.starts_with("k1:") {
        let Some(mk) = master_key else { return false };
        hash_token(raw, salt, Some(mk))
    } else if stored.starts_with("s1:") {
        hash_token(raw, salt, None)
    } else {
        return false;
    };
    ct_eq(expected.as_bytes(), stored.as_bytes())
}

pub fn validate_name(raw: &str) -> std::result::Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Token name is required.");
    }
    if trimmed.chars().count() > MAX_NAME_LEN {
        return Err("Token name must be at most 100 characters.");
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err("Token name must not contain control characters.");
    }
    Ok(trimmed.to_string())
}

pub fn resolve_expiry(
    days: Option<i64>,
    expires_at: Option<i64>,
    now: i64,
) -> std::result::Result<i64, &'static str> {
    let max_at = now.saturating_add(MAX_DAYS * 86_400);
    if let Some(ts) = expires_at {
        if ts <= now {
            return Err("Expiry must be in the future.");
        }
        if ts > max_at {
            return Err("Expiry cannot exceed 365 days.");
        }
        return Ok(ts);
    }
    let d = days.unwrap_or(DEFAULT_DAYS);
    if !(1..=MAX_DAYS).contains(&d) {
        return Err("Expiry must be between 1 and 365 days.");
    }
    Ok(now.saturating_add(d * 86_400))
}

fn read_pat(r: &RowValues) -> Result<PatRow> {
    Ok(PatRow {
        token_id: r.text(0)?,
        email_key: r.text(1)?,
        owner_email: r.text(2)?,
        name: r.text(3)?,
        prefix: r.text(4)?,
        token_salt: r.text(5)?,
        token_hash: r.text(6)?,
        created_at: r.i64(7)?,
        expires_at: r.i64(8)?,
        last_used_at: r.opt_i64(9)?,
        revoked_at: r.opt_i64(10)?,
    })
}

impl AccountStore {
    pub(crate) async fn insert_pat(&self, row: &PatRow) -> Result<()> {
        let q = Query::new(
            "INSERT INTO personal_access_token \
             (token_id, email_key, owner_email, name, prefix, token_salt, token_hash, \
              created_at, expires_at, last_used_at, revoked_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        )
        .bind(row.token_id.as_str())
        .bind(row.email_key.as_str())
        .bind(row.owner_email.as_str())
        .bind(row.name.as_str())
        .bind(row.prefix.as_str())
        .bind(row.token_salt.as_str())
        .bind(row.token_hash.as_str())
        .bind(row.created_at)
        .bind(row.expires_at)
        .bind(row.last_used_at)
        .bind(row.revoked_at);
        self.db.execute(&q).await?;
        Ok(())
    }

    pub(crate) async fn active_pat_name_exists(&self, email_key: &str, name: &str) -> Result<bool> {
        let q = Query::new(
            "SELECT 1 FROM personal_access_token \
             WHERE email_key=?1 AND name=?2 AND revoked_at IS NULL LIMIT 1",
        )
        .bind(email_key)
        .bind(name);
        Ok(self.db.query_opt(&q).await?.is_some())
    }

    pub(crate) async fn list_pats(&self, owner_key: Option<&str>) -> Result<Vec<PatRow>> {
        let q = if let Some(k) = owner_key {
            Query::new(format!(
                "SELECT {PAT_COLS} FROM personal_access_token WHERE email_key=?1 \
                 ORDER BY created_at DESC, token_id ASC"
            ))
            .bind(k)
        } else {
            Query::new(format!(
                "SELECT {PAT_COLS} FROM personal_access_token \
                 ORDER BY created_at DESC, token_id ASC"
            ))
        };
        let rows = self.db.query(&q).await?;
        rows.iter().map(read_pat).collect()
    }

    pub(crate) async fn pats_by_prefix(&self, prefix: &str) -> Result<Vec<PatRow>> {
        let q = Query::new(format!(
            "SELECT {PAT_COLS} FROM personal_access_token WHERE prefix=?1 AND revoked_at IS NULL"
        ))
        .bind(prefix);
        let rows = self.db.query(&q).await?;
        rows.iter().map(read_pat).collect()
    }

    pub(crate) async fn pat_by_id(&self, token_id: &str) -> Result<Option<PatRow>> {
        let q =
            Query::new(format!("SELECT {PAT_COLS} FROM personal_access_token WHERE token_id=?1"))
                .bind(token_id);
        self.db.query_opt(&q).await?.as_ref().map(read_pat).transpose()
    }

    pub(crate) async fn revoke_pat_row(&self, token_id: &str, now: i64) -> Result<()> {
        let q = Query::new(
            "UPDATE personal_access_token SET revoked_at=?2 \
             WHERE token_id=?1 AND revoked_at IS NULL",
        )
        .bind(token_id)
        .bind(now);
        self.db.execute(&q).await?;
        Ok(())
    }

    pub(crate) async fn touch_pat(&self, token_id: &str, now: i64) -> Result<()> {
        let q = Query::new("UPDATE personal_access_token SET last_used_at=?2 WHERE token_id=?1")
            .bind(token_id)
            .bind(now);
        self.db.execute(&q).await?;
        Ok(())
    }
}

impl Accounts {
    /// Creates a personal access token for `owner_email` and returns the raw value once.
    pub async fn create_pat(
        &self,
        owner_email: &str,
        name: &str,
        days: Option<i64>,
        expires_at: Option<i64>,
    ) -> Result<CreatedPat> {
        let clean_name = validate_name(name).map_err(ToolError::invalid_argument)?;
        let now = self.local.now();
        let exp = resolve_expiry(days, expires_at, now).map_err(ToolError::invalid_argument)?;
        let key = normalize_email(owner_email);
        if key.is_empty() {
            return Err(ToolError::invalid_argument("Owner identity is empty."));
        }
        if let Some(u) = self.store.user(&key).await?
            && u.disabled
        {
            return Err(ToolError::forbidden("Account is disabled."));
        }
        // SPEC-0145: the name check and the insert are one step, or two parallel calls both pass.
        static CREATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let _one_at_a_time = CREATE.lock().await;
        if self.store.active_pat_name_exists(&key, &clean_name).await? {
            return Err(ToolError::no_clobber("An active token with this name already exists."));
        }
        let (raw, prefix) = generate();
        let salt = new_salt();
        let hash = hash_token(&raw, &salt, self.store.master_key());
        let row = PatRow {
            token_id: new_token_id(),
            email_key: key.clone(),
            owner_email: key,
            name: clean_name,
            prefix,
            token_salt: salt,
            token_hash: hash,
            created_at: now,
            expires_at: exp,
            last_used_at: None,
            revoked_at: None,
        };
        self.store.insert_pat(&row).await?;
        tracing::info!(token_id = %row.token_id, "personal access token created");
        Ok(CreatedPat { view: row.into(), token: raw })
    }

    pub async fn list_pats(&self, owner_filter: Option<&str>) -> Result<Vec<PatView>> {
        let key = owner_filter.map(normalize_email).filter(|s| !s.is_empty());
        let rows = self.store.list_pats(key.as_deref()).await?;
        Ok(rows.into_iter().map(PatView::from).collect())
    }

    /// Revokes a token. When `owner_restriction` is `Some(owner)`, only a token owned by that
    /// person can be revoked. Revoking an already revoked token is idempotent.
    pub async fn revoke_pat(
        &self,
        token_id: &str,
        owner_restriction: Option<&str>,
    ) -> Result<PatView> {
        let id = token_id.trim();
        if id.is_empty() {
            return Err(ToolError::invalid_argument("token_id is required."));
        }
        let Some(row) = self.store.pat_by_id(id).await? else {
            return Err(ToolError::not_found("No such personal access token."));
        };
        if let Some(owner) = owner_restriction
            && normalize_email(owner) != row.email_key
        {
            return Err(ToolError::forbidden("You cannot revoke another person's token."));
        }
        if row.revoked_at.is_none() {
            let now = self.local.now();
            self.store.revoke_pat_row(id, now).await?;
            tracing::info!(token_id = %id, "personal access token revoked");
        }
        let updated = self
            .store
            .pat_by_id(id)
            .await?
            .ok_or_else(|| ToolError::not_found("No such personal access token."))?;
        Ok(updated.into())
    }

    /// Verifies a raw `fsa_pat_...` token with per address rate limiting and anti spray.
    pub async fn verify_pat(&self, raw: &str, addr: &str) -> Result<PatOutcome> {
        let now = self.local.now();
        let addr_key = address_lock_key(addr);
        if let Some(secs) = self.store.failure(&addr_key).await?.remaining(now) {
            return Ok(PatOutcome::Locked(secs));
        }
        if !self.store.record_failure(&addr_key, now).await? {
            let secs = self.store.failure(&addr_key).await?.remaining(now).unwrap_or(1);
            return Ok(PatOutcome::Locked(secs));
        }
        let Some(prefix) = parse_prefix(raw) else {
            return Ok(PatOutcome::Invalid);
        };
        let candidates = self.store.pats_by_prefix(&prefix).await?;
        let mut matched: Option<PatRow> = None;
        for row in candidates {
            if verify_hash(raw, &row.token_salt, &row.token_hash, self.store.master_key()) {
                matched = Some(row);
            }
        }
        let Some(row) = matched else {
            return Ok(PatOutcome::Invalid);
        };
        if row.revoked_at.is_some() || row.expires_at <= now {
            return Ok(PatOutcome::Invalid);
        }
        if let Some(user) = self.store.user(&row.email_key).await?
            && user.disabled
        {
            return Ok(PatOutcome::Invalid);
        }
        // Anti spray: release this attempt without clearing prior failures from this address.
        self.store.release_attempt(&addr_key).await?;
        if row.last_used_at.is_none_or(|t| now - t >= TOUCH_INTERVAL) {
            let _ = self.store.touch_pat(&row.token_id, now).await;
        }
        Ok(PatOutcome::Ok(row.owner_email))
    }
}
