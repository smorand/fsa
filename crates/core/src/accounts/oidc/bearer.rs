//! Inbound OAuth 2.1 / OIDC Bearer JWT verification (SPEC-0146 FR-2).

use super::super::engine::Accounts;
use super::{Refusal, extract_identity};
use crate::state::AppState;
use scm_auth::{AuthError, TokenValidationError, VerifiedToken, looks_like_jwt};

/// Outcome of inspecting a bearer token with the OIDC verifier.
pub(crate) enum BearerOutcome {
    /// OIDC is disabled, the token is not a JWT, or it belongs to a different
    /// issuer (e.g. a static PEM `auth.jwt` token) so downstream authenticators may run.
    Ignored,
    /// Verified OIDC identity.
    Authenticated { person: String, kind: &'static str },
    /// Cryptographically valid token missing a required OAuth2 scope (HTTP 403).
    MissingScope(String),
    /// Cryptographically valid user token whose local account is disabled (HTTP 403).
    Disabled,
    /// Rejected OIDC token (HTTP 401).
    Rejected,
}

/// Verifies `token` against the configured OIDC provider when `auth.oidc.enabled`
/// is true and `token` looks like a compact JWT.
pub(crate) async fn resolve(state: &AppState, accounts: &Accounts, token: &str) -> BearerOutcome {
    let cfg = &state.config.auth.oidc;
    if !cfg.enabled || !looks_like_jwt(token) {
        return BearerOutcome::Ignored;
    }
    let oidc = state.identity.local().oidc();
    let (_, verifier) = match oidc.discover_and_verifier(cfg).await {
        Ok(v) => v,
        Err(r) => {
            tracing::warn!(reason = %r.reason(), "oidc verifier unavailable for bearer check");
            return BearerOutcome::Rejected;
        }
    };
    let verified = match verifier.verify(token).await {
        Ok(v) => v,
        Err(AuthError::InvalidToken(TokenValidationError::MissingScope { required })) => {
            tracing::info!(scope = %required, "oidc bearer token missing required scope");
            return BearerOutcome::MissingScope(required);
        }
        Err(AuthError::InvalidToken(
            TokenValidationError::MissingKeyId | TokenValidationError::InvalidIssuer { .. },
        )) => {
            // Static PEM `auth.jwt` tokens often have no `kid` or a distinct issuer;
            // let `IdentityResolver` verify them instead of blocking them here.
            return BearerOutcome::Ignored;
        }
        Err(e) => {
            let r = Refusal::from_auth_error(&e);
            tracing::info!(reason = %r.reason(), "an OIDC bearer token was refused");
            return BearerOutcome::Rejected;
        }
    };

    match verified {
        VerifiedToken::User(u) => {
            let identity = match extract_identity(
                cfg,
                &u.sub,
                u.email.as_deref(),
                u.email_verified,
                u.preferred_username.as_deref(),
            ) {
                Ok(id) => id,
                Err(r) => {
                    let who = u.email.as_deref().unwrap_or("");
                    state.safety.record_activity(who, "login.oidc.refused", &r.reason());
                    tracing::info!(reason = %r.reason(), "an OIDC bearer user claim was refused");
                    return BearerOutcome::Rejected;
                }
            };
            match accounts.oidc_account(&identity).await {
                Ok(Ok((user, created))) => {
                    if created {
                        state.safety.record_activity(
                            &user.email,
                            "login.oidc",
                            "api, account created",
                        );
                    }
                    BearerOutcome::Authenticated { person: user.email, kind: "oidc" }
                }
                Ok(Err(Refusal::Disabled)) => {
                    state.safety.record_activity(&identity, "login.oidc.refused", "disabled");
                    BearerOutcome::Disabled
                }
                Ok(Err(r)) => {
                    state.safety.record_activity(&identity, "login.oidc.refused", &r.reason());
                    BearerOutcome::Rejected
                }
                Err(e) => {
                    tracing::warn!(error = %e.message, "an OIDC account could not be read");
                    BearerOutcome::Rejected
                }
            }
        }
        VerifiedToken::Service(s) => {
            let cid = s.client_id.trim().to_ascii_lowercase();
            if cid.is_empty() {
                return BearerOutcome::Rejected;
            }
            BearerOutcome::Authenticated { person: format!("service:{cid}"), kind: "oidc_service" }
        }
    }
}
