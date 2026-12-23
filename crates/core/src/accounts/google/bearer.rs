//! A Google ID token as an API bearer token (SPEC-0135 FR-5): the layer calls
//! [`resolve`] for a token that is not a personal access token and looks like a Google one.

use super::super::engine::Accounts;
use super::{Refusal, oidc};
use crate::state::AppState;

/// The email a valid Google ID token stands for, `None` when the token or the account is
/// refused. Verified like the interface sign in except for the nonce. A refusal of a
/// token Google really signed (domain, unverified email, disabled account) is written to the
/// activity log; a bad token is only counted in the trace, so a flood of junk cannot fill it.
pub(crate) async fn resolve(state: &AppState, accounts: &Accounts, token: &str) -> Option<String> {
    let cfg = &state.config.auth.google;
    if !cfg.enabled || !oidc::looks_google(token) {
        return None;
    }
    let google = state.identity.local().google();
    let now = state.identity.local().now();
    let identity = match google.verify_id_token(cfg, token, None, now, true).await {
        Ok(i) => i,
        Err(r) => {
            tracing::info!(reason = %r.reason(), "a Google bearer token was refused");
            // Google signed this one: its refusal is worth a row (the person is not known).
            if r == Refusal::EmailNotVerified {
                state.safety.record_activity("", "login.google.refused", &r.reason());
            }
            return None;
        }
    };
    let refuse = |r: Refusal| {
        state.safety.record_activity(&identity.email, "login.google.refused", &r.reason());
        None
    };
    if !oidc::allowed(cfg, &identity.email) {
        return refuse(Refusal::DomainNotAllowed);
    }
    match accounts.google_account(&identity.email).await {
        Ok(Ok((user, created))) => {
            if created {
                state.safety.record_activity(&user.email, "login.google", "api, account created");
            }
            Some(user.email)
        }
        Ok(Err(r)) => refuse(r),
        Err(e) => {
            tracing::warn!(error = %e.message, "a Google account could not be read");
            None
        }
    }
}
