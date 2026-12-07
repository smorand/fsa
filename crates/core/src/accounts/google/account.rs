//! The account step of a Google sign in (SPEC-0135 FR-3): the Google person is a normal
//! account identified by the lower cased email. A local account of that email is reused
//! as it is; otherwise one is created with no password.

use super::super::engine::{Accounts, GOOGLE_VIA, Signed};
use super::super::password;
use super::super::store::{AccountStore, UserRow};
use super::Refusal;
use crate::errors::Result;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Landed {
    /// A session is open.
    Session { signed: Signed, created: bool },
    /// The account has the second factor on: the email key for `issue_proof`.
    NeedCode(String),
}

impl Accounts {
    /// The active account of `email`, created when there is none. `Refusal::Disabled` for a
    /// disabled one. The bool says whether this call created it.
    pub(crate) async fn google_account(
        &self,
        email: &str,
    ) -> Result<std::result::Result<(UserRow, bool), Refusal>> {
        let key = password::normalize_email(email);
        if !password::valid_email(&key) {
            return Ok(Err(Refusal::NoEmail));
        }
        if let Some(u) = self.store.user(&key).await? {
            return Ok(if u.disabled { Err(Refusal::Disabled) } else { Ok((u, false)) });
        }
        let now = self.local.now();
        // An empty hash means no password: `check_password` never accepts it.
        let row = UserRow {
            email_key: key.clone(),
            user_id: uuid::Uuid::new_v4().to_string(),
            email: key.clone(),
            password_hash: String::new(),
            is_admin: false,
            disabled: false,
            must_change: false,
            created_at: now,
            password_changed_at: now,
        };
        let mut tx = self.store.begin().await?;
        let wrote = AccountStore::insert_user_in(&mut tx, &row).await?;
        tx.commit().await?;
        if wrote {
            tracing::info!(user_id = %row.user_id, "account created by Google sign in");
            return Ok(Ok((row, true)));
        }
        // Another request created it first: use that one.
        match self.store.user(&key).await? {
            Some(u) if !u.disabled => Ok(Ok((u, false))),
            Some(_) => Ok(Err(Refusal::Disabled)),
            None => Ok(Err(Refusal::Internal)),
        }
    }

    /// The interface sign in: reuse or create the account, then a session (or the code step
    /// when the account has its own second factor on).
    pub(crate) async fn google_sign_in(
        &self,
        email: &str,
        presented: Option<&str>,
    ) -> Result<std::result::Result<Landed, Refusal>> {
        let (user, created) = match self.google_account(email).await? {
            Ok(found) => found,
            Err(r) => return Ok(Err(r)),
        };
        if self.mfa_on(&user.email).await {
            return Ok(Ok(Landed::NeedCode(user.email_key)));
        }
        let session_id = self.new_session(&user.email_key, presented, Some(GOOGLE_VIA)).await?;
        tracing::info!(user_id = %user.user_id, "signed in with Google");
        // A Google session is not sent to change a one time password it never used.
        let signed = Signed { session_id, email: user.email, must_change: false };
        Ok(Ok(Landed::Session { signed, created }))
    }
}
