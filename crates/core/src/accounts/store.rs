//! The SQL of the accounts tables (SPEC-0120 design section 4), on the admin store's
//! relational handle so SQLite and PostgreSQL share every query.

use super::lock::{self, Record};
use crate::errors::Result;
use crate::storage::rel::{Query, RelationalDb, RelationalTx, RowValues};
use std::sync::Arc;

type Tx = Box<dyn RelationalTx>;

const USER_COLS: &str = "email_key, user_id, email, password_hash, is_admin, disabled, \
     must_change, created_at, password_changed_at";

#[derive(Clone, Debug)]
pub struct UserRow {
    pub email_key: String,
    pub user_id: String,
    pub email: String,
    pub password_hash: String,
    pub is_admin: bool,
    pub disabled: bool,
    pub must_change: bool,
    pub created_at: i64,
    pub password_changed_at: i64,
}

impl UserRow {
    /// An active administrator: the flag set and not disabled.
    pub fn active_admin(&self) -> bool {
        self.is_admin && !self.disabled
    }
}

#[derive(Clone)]
pub struct AccountStore {
    pub(crate) db: Arc<dyn RelationalDb>,
    /// The master key of the server: seals the second factor secrets (SPEC-0121 FR-NEW-005).
    key: Option<[u8; 32]>,
}

/// The second factor columns of one user.
#[derive(Clone, Debug)]
pub struct MfaRow {
    pub secret: Option<String>,
    pub pending: Option<String>,
    pub last_step: i64,
    pub on: bool,
}

fn read_user(r: &RowValues) -> Result<UserRow> {
    Ok(UserRow {
        email_key: r.text(0)?,
        user_id: r.text(1)?,
        email: r.text(2)?,
        password_hash: r.text(3)?,
        is_admin: r.i64(4)? != 0,
        disabled: r.i64(5)? != 0,
        must_change: r.i64(6)? != 0,
        created_at: r.i64(7)?,
        password_changed_at: r.i64(8)?,
    })
}

impl AccountStore {
    pub fn new(db: Arc<dyn RelationalDb>) -> Self {
        Self { db, key: None }
    }

    /// The same store holding the master key (or none).
    pub fn with_key(mut self, key: Option<[u8; 32]>) -> Self {
        self.key = key;
        self
    }

    pub(crate) fn has_key(&self) -> bool {
        self.key.is_some()
    }

    pub(crate) fn master_key(&self) -> Option<&[u8; 32]> {
        self.key.as_ref()
    }

    /// A secret as AES-GCM hex; `None` without a key.
    pub(crate) fn seal_secret(&self, secret: &str) -> Option<String> {
        let blob = crate::git::oauth::cipher::encrypt(self.key.as_ref()?, secret).ok()?;
        Some(hex::encode(blob))
    }

    /// The secret of a sealed value; `None` without a key, with another key or when damaged.
    pub(crate) fn open_secret(&self, sealed: &str) -> Option<String> {
        let blob = hex::decode(sealed).ok()?;
        crate::git::oauth::cipher::decrypt(self.key.as_ref()?, &blob).ok()
    }

    pub(crate) async fn mfa_row(&self, key: &str) -> Result<Option<MfaRow>> {
        let q = Query::new(
            "SELECT mfa_secret, mfa_pending, mfa_last_step, mfa_on FROM local_user WHERE email_key=?1",
        )
        .bind(key);
        let Some(r) = self.db.query_opt(&q).await? else { return Ok(None) };
        Ok(Some(MfaRow {
            secret: r.opt_text(0)?,
            pending: r.opt_text(1)?,
            last_step: r.i64(2)?,
            on: r.i64(3)? != 0,
        }))
    }

    pub(crate) async fn clear_pending(&self, key: &str) -> Result<()> {
        let q =
            Query::new("UPDATE local_user SET mfa_pending=NULL WHERE email_key=?1 AND mfa_on=0")
                .bind(key);
        self.db.execute(&q).await?;
        Ok(())
    }

    pub(crate) async fn set_pending(&self, key: &str, sealed: &str) -> Result<()> {
        let q = Query::new("UPDATE local_user SET mfa_pending=?2 WHERE email_key=?1")
            .bind(key)
            .bind(sealed);
        self.db.execute(&q).await?;
        Ok(())
    }

    /// Turns the protection on with the pending secret, when `step` is later than the last one
    /// used; true when the row changed (the one atomic decision against a replay).
    pub(crate) async fn enable_mfa_in(
        tx: &mut Tx,
        key: &str,
        sealed: &str,
        step: i64,
    ) -> Result<bool> {
        let q = Query::new(
            "UPDATE local_user SET mfa_secret=?2, mfa_pending=NULL, mfa_on=1, mfa_last_step=?3 \
             WHERE email_key=?1 AND mfa_last_step<?3 AND mfa_on=0 AND mfa_pending=?2",
        )
        .bind(key)
        .bind(sealed)
        .bind(step);
        Ok(tx.execute(&q).await? == 1)
    }

    /// Replaces every recovery code of a user by `hashes`.
    pub(crate) async fn replace_recovery_in(
        tx: &mut Tx,
        key: &str,
        hashes: &[String],
    ) -> Result<()> {
        tx.execute(&Query::new("DELETE FROM mfa_recovery WHERE email_key=?1").bind(key)).await?;
        for h in hashes {
            let q = Query::new("INSERT INTO mfa_recovery (email_key, code_hash) VALUES (?1, ?2)")
                .bind(key)
                .bind(h.as_str());
            tx.execute(&q).await?;
        }
        Ok(())
    }

    /// Takes `step` as the last used one, only when it is later; the one atomic decision
    /// against a replay.
    pub(crate) async fn take_step_in(tx: &mut Tx, key: &str, step: i64) -> Result<bool> {
        let q = Query::new(
            "UPDATE local_user SET mfa_last_step=?2 WHERE email_key=?1 AND mfa_last_step<?2 AND mfa_on=1",
        )
        .bind(key)
        .bind(step);
        Ok(tx.execute(&q).await? == 1)
    }

    /// Spends one recovery code; true when it existed (single use by rows affected).
    pub(crate) async fn spend_recovery_in(tx: &mut Tx, key: &str, hash: &str) -> Result<bool> {
        let q = Query::new("DELETE FROM mfa_recovery WHERE email_key=?1 AND code_hash=?2")
            .bind(key)
            .bind(hash);
        Ok(tx.execute(&q).await? == 1)
    }

    /// Turns the protection off: secret, pending, step, recovery codes and proofs go.
    pub(crate) async fn disable_mfa_in(tx: &mut Tx, key: &str) -> Result<()> {
        tx.execute(
            &Query::new(
                "UPDATE local_user SET mfa_secret=NULL, mfa_pending=NULL, mfa_last_step=0, mfa_on=0 WHERE email_key=?1",
            )
            .bind(key),
        )
        .await?;
        tx.execute(&Query::new("DELETE FROM mfa_recovery WHERE email_key=?1").bind(key)).await?;
        tx.execute(&Query::new("DELETE FROM mfa_proof WHERE email_key=?1").bind(key)).await?;
        Ok(())
    }

    /// Records that a password was right: one live proof per anti forgery cookie.
    pub(crate) async fn put_proof(
        &self,
        proof_hash: &str,
        key: &str,
        csrf_hash: &str,
        now: i64,
    ) -> Result<()> {
        let mut tx = self.db.begin().await?;
        tx.execute(&Query::new("DELETE FROM mfa_proof WHERE csrf_hash=?1").bind(csrf_hash)).await?;
        tx.execute(
            &Query::new(
                "INSERT INTO mfa_proof (proof_hash, email_key, csrf_hash, created_at) VALUES (?1, ?2, ?3, ?4)",
            )
            .bind(proof_hash)
            .bind(key)
            .bind(csrf_hash)
            .bind(now),
        )
        .await?;
        tx.commit().await
    }

    /// `(email_key, csrf_hash, created_at)` of a proof.
    pub(crate) async fn proof(&self, proof_hash: &str) -> Result<Option<(String, String, i64)>> {
        let q = Query::new(
            "SELECT email_key, csrf_hash, created_at FROM mfa_proof WHERE proof_hash=?1",
        )
        .bind(proof_hash);
        let Some(r) = self.db.query_opt(&q).await? else { return Ok(None) };
        Ok(Some((r.text(0)?, r.text(1)?, r.i64(2)?)))
    }

    /// Uses a proof up; true when this call removed it.
    pub(crate) async fn spend_proof_in(tx: &mut Tx, proof_hash: &str) -> Result<bool> {
        let q = Query::new("DELETE FROM mfa_proof WHERE proof_hash=?1").bind(proof_hash);
        Ok(tx.execute(&q).await? == 1)
    }

    pub(crate) async fn begin(&self) -> Result<Tx> {
        self.db.begin().await
    }

    // ── users ────────────────────────────────────────────────────────────────

    pub(crate) async fn user(&self, key: &str) -> Result<Option<UserRow>> {
        let q =
            Query::new(format!("SELECT {USER_COLS} FROM local_user WHERE email_key=?1")).bind(key);
        self.db.query_opt(&q).await?.as_ref().map(read_user).transpose()
    }

    pub(crate) async fn user_in(tx: &mut Tx, key: &str) -> Result<Option<UserRow>> {
        let q =
            Query::new(format!("SELECT {USER_COLS} FROM local_user WHERE email_key=?1")).bind(key);
        tx.query_opt(&q).await?.as_ref().map(read_user).transpose()
    }

    pub(crate) async fn users(&self) -> Result<Vec<UserRow>> {
        let q = Query::new(format!("SELECT {USER_COLS} FROM local_user ORDER BY email_key"));
        self.db.query(&q).await?.iter().map(read_user).collect()
    }

    /// Whether any administrator row exists, active or not (a closed setup stays closed).
    pub(crate) async fn has_admin(&self) -> Result<bool> {
        let q = Query::new("SELECT 1 FROM local_user WHERE is_admin=1 LIMIT 1");
        Ok(self.db.query_opt(&q).await?.is_some())
    }

    pub(crate) async fn has_admin_in(tx: &mut Tx) -> Result<bool> {
        let q = Query::new("SELECT 1 FROM local_user WHERE is_admin=1 LIMIT 1");
        Ok(tx.query_opt(&q).await?.is_some())
    }

    pub(crate) async fn active_admin_keys(&self) -> Result<Vec<String>> {
        let q = Query::new("SELECT email_key FROM local_user WHERE is_admin=1 AND disabled=0");
        self.db.query(&q).await?.iter().map(|r| r.text(0)).collect()
    }

    /// Other active administrators than `key`.
    pub(crate) async fn other_active_admins_in(tx: &mut Tx, key: &str) -> Result<i64> {
        let q = Query::new(
            "SELECT COUNT(*) FROM local_user WHERE is_admin=1 AND disabled=0 AND email_key<>?1",
        )
        .bind(key);
        tx.query_opt(&q).await?.map_or(Ok(0), |r| r.i64(0))
    }

    /// Insert unless the caseless email exists; true when the row was written.
    pub(crate) async fn insert_user_in(tx: &mut Tx, u: &UserRow) -> Result<bool> {
        let q = Query::new(format!(
            "INSERT INTO local_user ({USER_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) \
             ON CONFLICT (email_key) DO NOTHING"
        ))
        .bind(&u.email_key)
        .bind(&u.user_id)
        .bind(&u.email)
        .bind(&u.password_hash)
        .bind(i64::from(u.is_admin))
        .bind(i64::from(u.disabled))
        .bind(i64::from(u.must_change))
        .bind(u.created_at)
        .bind(u.password_changed_at);
        Ok(tx.execute(&q).await? == 1)
    }

    pub(crate) async fn set_flags_in(
        tx: &mut Tx,
        key: &str,
        admin: bool,
        disabled: bool,
    ) -> Result<()> {
        let q = Query::new("UPDATE local_user SET is_admin=?2, disabled=?3 WHERE email_key=?1")
            .bind(key)
            .bind(i64::from(admin))
            .bind(i64::from(disabled));
        tx.execute(&q).await?;
        Ok(())
    }

    pub(crate) async fn set_password_in(
        tx: &mut Tx,
        key: &str,
        hash: &str,
        must_change: bool,
        now: i64,
    ) -> Result<()> {
        let q = Query::new(
            "UPDATE local_user SET password_hash=?2, must_change=?3, password_changed_at=?4 \
             WHERE email_key=?1",
        )
        .bind(key)
        .bind(hash)
        .bind(i64::from(must_change))
        .bind(now);
        tx.execute(&q).await?;
        Ok(())
    }

    // ── slots ────────────────────────────────────────────────────────────────

    /// Takes the row of a slot for the rest of the transaction: creates it when missing, then
    /// updates it, so a concurrent transaction on PostgreSQL waits for this one.
    pub(crate) async fn take_slot_in(tx: &mut Tx, slot: &str) -> Result<()> {
        tx.execute(
            &Query::new(
                "INSERT INTO account_lock (slot, n) VALUES (?1, 0) ON CONFLICT (slot) DO NOTHING",
            )
            .bind(slot),
        )
        .await?;
        tx.execute(&Query::new("UPDATE account_lock SET n=n+1 WHERE slot=?1").bind(slot)).await?;
        Ok(())
    }

    /// Claims the one time setup slot; false when it was claimed before.
    pub(crate) async fn claim_setup_in(tx: &mut Tx) -> Result<bool> {
        let q = Query::new(
            "INSERT INTO account_lock (slot, n) VALUES ('setup', 1) ON CONFLICT (slot) DO NOTHING",
        );
        Ok(tx.execute(&q).await? == 1)
    }

    // ── sessions ─────────────────────────────────────────────────────────────

    pub(crate) async fn insert_session(
        &self,
        hash: &str,
        key: &str,
        now: i64,
        via: Option<&str>,
    ) -> Result<()> {
        let q = Query::new(
            "INSERT INTO local_session (sid_hash, email_key, created_at, last_seen, via) \
             VALUES (?1, ?2, ?3, ?3, ?4)",
        )
        .bind(hash)
        .bind(key)
        .bind(now)
        .bind(via);
        self.db.execute(&q).await?;
        Ok(())
    }

    /// The session and its user: `(user, created_at, last_seen, via)`.
    pub(crate) async fn session(
        &self,
        hash: &str,
    ) -> Result<Option<(UserRow, i64, i64, Option<String>)>> {
        let q = Query::new(
            "SELECT u.email_key, u.user_id, u.email, u.password_hash, u.is_admin, u.disabled, \
             u.must_change, u.created_at, u.password_changed_at, s.created_at, s.last_seen, s.via \
             FROM local_session s JOIN local_user u ON u.email_key = s.email_key \
             WHERE s.sid_hash=?1",
        )
        .bind(hash);
        let Some(r) = self.db.query_opt(&q).await? else { return Ok(None) };
        Ok(Some((read_user(&r)?, r.i64(9)?, r.i64(10)?, r.opt_text(11)?)))
    }

    pub(crate) async fn touch_session(&self, hash: &str, now: i64) -> Result<()> {
        let q = Query::new("UPDATE local_session SET last_seen=?2 WHERE sid_hash=?1")
            .bind(hash)
            .bind(now);
        self.db.execute(&q).await?;
        Ok(())
    }

    pub(crate) async fn delete_session(&self, hash: &str) -> Result<()> {
        self.db
            .execute(&Query::new("DELETE FROM local_session WHERE sid_hash=?1").bind(hash))
            .await?;
        Ok(())
    }

    /// Every session of a user, except one that is kept.
    pub(crate) async fn delete_sessions_of_in(
        tx: &mut Tx,
        key: &str,
        keep: Option<&str>,
    ) -> Result<()> {
        let q = Query::new("DELETE FROM local_session WHERE email_key=?1 AND sid_hash<>?2")
            .bind(key)
            .bind(keep.unwrap_or(""));
        tx.execute(&q).await?;
        Ok(())
    }

    // ── lock counters ────────────────────────────────────────────────────────

    pub(crate) async fn failure(&self, key: &str) -> Result<Record> {
        let q = Query::new("SELECT failures, level, locked_until FROM login_failure WHERE fkey=?1")
            .bind(key);
        match self.db.query_opt(&q).await? {
            Some(r) => {
                Ok(Record { failures: r.i64(0)?, level: r.i64(1)?, locked_until: r.i64(2)? })
            }
            None => Ok(Record::default()),
        }
    }

    /// Counts one attempt on `key` at `now`, atomically, BEFORE its password is judged, and locks
    /// the key when the count reaches the threshold; so parallel guesses are bounded by the lock
    /// and not only sequential ones. False when the key is locked (nothing is counted then).
    pub(crate) async fn record_failure(&self, key: &str, now: i64) -> Result<bool> {
        let mut tx = self.db.begin().await?;
        let counted = tx
            .execute(
                &Query::new(
                    "INSERT INTO login_failure (fkey, failures, level, locked_until, updated_at) \
                     VALUES (?1, 1, 0, 0, ?2) \
                     ON CONFLICT (fkey) DO UPDATE SET failures = login_failure.failures + 1, \
                     updated_at = ?2 WHERE login_failure.locked_until <= ?2",
                )
                .bind(key)
                .bind(now),
            )
            .await?;
        if counted == 0 {
            return Ok(false);
        }
        let row = tx
            .query_opt(
                &Query::new(
                    "SELECT failures, level, locked_until FROM login_failure WHERE fkey=?1",
                )
                .bind(key),
            )
            .await?;
        if let Some(r) = row {
            let (failures, level, until) = (r.i64(0)?, r.i64(1)?, r.i64(2)?);
            if failures >= lock::THRESHOLD && until <= now {
                tx.execute(
                    &Query::new(
                        "UPDATE login_failure SET failures=0, level=level+1, locked_until=?2 \
                         WHERE fkey=?1 AND failures>=?3 AND locked_until<=?4",
                    )
                    .bind(key)
                    .bind(now + lock::lock_seconds(level))
                    .bind(lock::THRESHOLD)
                    .bind(now),
                )
                .await?;
            }
        }
        tx.commit().await?;
        Ok(true)
    }

    /// Gives one counted attempt back (the password was right, so it was not a failure).
    pub(crate) async fn release_attempt(&self, key: &str) -> Result<()> {
        let q =
            Query::new("UPDATE login_failure SET failures=failures-1 WHERE fkey=?1 AND failures>0")
                .bind(key);
        self.db.execute(&q).await?;
        Ok(())
    }

    pub(crate) async fn clear_failure(&self, key: &str) -> Result<()> {
        self.db.execute(&Query::new("DELETE FROM login_failure WHERE fkey=?1").bind(key)).await?;
        Ok(())
    }

    /// Removes the records with no live lock that were not touched since `before`.
    pub(crate) async fn purge_failures(&self, before: i64, now: i64) -> Result<u64> {
        let q = Query::new("DELETE FROM login_failure WHERE updated_at<?1 AND locked_until<=?2")
            .bind(before)
            .bind(now);
        self.db.execute(&q).await
    }
}
