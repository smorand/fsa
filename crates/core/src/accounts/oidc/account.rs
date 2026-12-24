//! Account provisioning and browser session opening for OIDC SSO (SPEC-0146).
//!
//! An OIDC user maps to a normal local account identified by their normalized
//! identity claim (default lowercased email). An existing local account is reused;
//! otherwise a passwordless account (`password_hash == ""`) is created.

use super::super::engine::{Accounts, OIDC_VIA, Signed};
use super::super::password;
use super::super::store::{AccountStore, UserRow};
use super::Refusal;
use crate::errors::Result;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Landed {
    Session { signed: Signed, created: bool },
    NeedCode(String),
}

impl Accounts {
    /// Returns the active account for `identity`, creating a passwordless row
    /// when absent. Returns `Refusal::Disabled` for a disabled account.
    pub(crate) async fn oidc_account(
        &self,
        identity: &str,
    ) -> Result<std::result::Result<(UserRow, bool), Refusal>> {
        let key = password::normalize_email(identity);
        if key.is_empty() {
            return Ok(Err(Refusal::NoEmail));
        }
        if let Some(u) = self.store.user(&key).await? {
            return Ok(if u.disabled { Err(Refusal::Disabled) } else { Ok((u, false)) });
        }
        let now = self.local.now();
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
            tracing::info!(user_id = %row.user_id, "account created by OIDC sign in");
            return Ok(Ok((row, true)));
        }
        match self.store.user(&key).await? {
            Some(u) if !u.disabled => Ok(Ok((u, false))),
            Some(_) => Ok(Err(Refusal::Disabled)),
            None => Ok(Err(Refusal::Internal)),
        }
    }

    /// Reuses or creates the account and opens an OIDC session (or routes to the
    /// local MFA step when the account has its own second factor enrolled).
    pub(crate) async fn oidc_sign_in(
        &self,
        identity: &str,
        presented: Option<&str>,
    ) -> Result<std::result::Result<Landed, Refusal>> {
        let (user, created) = match self.oidc_account(identity).await? {
            Ok(found) => found,
            Err(r) => return Ok(Err(r)),
        };
        if self.mfa_on(&user.email).await {
            return Ok(Ok(Landed::NeedCode(user.email_key)));
        }
        let session_id = self.new_session(&user.email_key, presented, Some(OIDC_VIA)).await?;
        tracing::info!(user_id = %user.user_id, "signed in with OIDC");
        let signed = Signed { session_id, email: user.email, must_change: false };
        Ok(Ok(Landed::Session { signed, created }))
    }
}
