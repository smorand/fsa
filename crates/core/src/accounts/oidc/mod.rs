//! Generic OAuth 2.1 / OpenID Connect support backed by `scm-auth` (SPEC-0146):
//! lazy OIDC Discovery, single flight JWKS cache, EdDSA and RS256 Bearer JWT
//! verification, and browser Authorization Code + PKCE S256 SSO.
//!
//! [`OidcAuth`] lives inside `LocalAuth`, like the clock and the administrator
//! set, so every `AppState` built by a test literal reaches it.

mod account;
pub(crate) mod bearer;
mod pages;
pub(crate) mod transport;

pub(super) use pages::router;

use super::password;
use crate::config::OidcConfig;
use scm_auth::{
    AuthError, JwksCache, JwtVerifier, JwtVerifierConfig, OidcMetadata, PkceChallenge,
    SecretString, TokenValidationError, generate_pkce, generate_random_token,
};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use transport::FsaHttpTransport;

/// How long a browser SSO sign in may take between start and callback.
pub(crate) const STATE_SECONDS: i64 = 600;
/// Bounded pending sign ins held at once to prevent anonymous memory exhaustion.
const MAX_PENDING: usize = 2000;
/// The browser binding cookie scoped to `/auth/oidc`.
pub(crate) const STATE_COOKIE: &str = "fsa_oidc_state";

/// Why an OIDC sign in or token was refused. The reason goes to the activity
/// log; the text is shown on the browser page. Neither carries a token or secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Refusal {
    NoRedirect,
    Busy,
    StateUnknown,
    StateExpired,
    StateCookie,
    ProviderError(String),
    NoCode,
    DiscoveryFailed,
    ExchangeFailed,
    JwksUnavailable,
    UnknownKid,
    BadSignature,
    WrongAudience,
    WrongIssuer,
    Expired,
    NotYetValid,
    Malformed,
    NonceMismatch,
    MissingScope(String),
    NoEmail,
    EmailNotVerified,
    DomainNotAllowed,
    Disabled,
    Internal,
}

impl Refusal {
    pub(crate) fn reason(&self) -> String {
        match self {
            Self::NoRedirect => "no_redirect_uri".into(),
            Self::Busy => "too_many_pending".into(),
            Self::StateUnknown => "state_unknown".into(),
            Self::StateExpired => "state_expired".into(),
            Self::StateCookie => "state_cookie".into(),
            Self::ProviderError(c) => format!("provider_error:{c}"),
            Self::NoCode => "no_code".into(),
            Self::DiscoveryFailed => "discovery_failed".into(),
            Self::ExchangeFailed => "exchange_failed".into(),
            Self::JwksUnavailable => "jwks_unavailable".into(),
            Self::UnknownKid => "unknown_kid".into(),
            Self::BadSignature => "bad_signature".into(),
            Self::WrongAudience => "wrong_audience".into(),
            Self::WrongIssuer => "wrong_issuer".into(),
            Self::Expired => "expired".into(),
            Self::NotYetValid => "not_yet_valid".into(),
            Self::Malformed => "malformed_token".into(),
            Self::NonceMismatch => "nonce_mismatch".into(),
            Self::MissingScope(s) => format!("missing_scope:{s}"),
            Self::NoEmail => "no_email".into(),
            Self::EmailNotVerified => "email_not_verified".into(),
            Self::DomainNotAllowed => "domain_not_allowed".into(),
            Self::Disabled => "disabled".into(),
            Self::Internal => "internal".into(),
        }
    }

    pub(crate) fn text(&self) -> &'static str {
        match self {
            Self::StateUnknown | Self::StateExpired | Self::StateCookie => {
                "This sign in expired or did not start in this browser. Start again from the sign in page."
            }
            Self::ProviderError(_) | Self::NoCode => "The identity provider refused the sign in.",
            Self::EmailNotVerified => "The identity provider has not verified this email address.",
            Self::DomainNotAllowed => "This account is not allowed to sign in here.",
            Self::Disabled => super::pages::WRONG_TEXT,
            Self::MissingScope(_) => "This token lacks the required permission scope.",
            Self::BadSignature
            | Self::WrongAudience
            | Self::WrongIssuer
            | Self::Expired
            | Self::NotYetValid
            | Self::Malformed
            | Self::NonceMismatch
            | Self::NoEmail
            | Self::UnknownKid => {
                "The identity provider returned a sign in that could not be verified."
            }
            Self::NoRedirect
            | Self::Busy
            | Self::DiscoveryFailed
            | Self::ExchangeFailed
            | Self::JwksUnavailable
            | Self::Internal => "SSO sign in is not available right now. Try again later.",
        }
    }

    pub(crate) fn status(&self) -> axum::http::StatusCode {
        use axum::http::StatusCode as S;
        match self {
            Self::DomainNotAllowed
            | Self::EmailNotVerified
            | Self::Disabled
            | Self::MissingScope(_) => S::FORBIDDEN,
            Self::NoRedirect
            | Self::Busy
            | Self::DiscoveryFailed
            | Self::ExchangeFailed
            | Self::JwksUnavailable => S::SERVICE_UNAVAILABLE,
            Self::Internal => S::INTERNAL_SERVER_ERROR,
            _ => S::BAD_REQUEST,
        }
    }

    pub(crate) fn from_auth_error(err: &AuthError) -> Self {
        match err {
            AuthError::JwksUnavailable(_) => Self::JwksUnavailable,
            AuthError::UnknownKeyId(_) => Self::UnknownKid,
            AuthError::InvalidToken(tv) => match tv {
                TokenValidationError::InvalidSignature
                | TokenValidationError::UnsupportedAlgorithm(_)
                | TokenValidationError::KeyAlgorithmMismatch { .. } => Self::BadSignature,
                TokenValidationError::InvalidAudience => Self::WrongAudience,
                TokenValidationError::InvalidIssuer { .. } => Self::WrongIssuer,
                TokenValidationError::Expired => Self::Expired,
                TokenValidationError::NotYetValid => Self::NotYetValid,
                TokenValidationError::NonceMismatch => Self::NonceMismatch,
                TokenValidationError::MissingScope { required } => {
                    Self::MissingScope(required.clone())
                }
                _ => Self::Malformed,
            },
            AuthError::Http(_)
            | AuthError::HttpStatus { .. }
            | AuthError::ResponseTooLarge { .. }
            | AuthError::OAuthError { .. } => Self::ExchangeFailed,
            AuthError::InvalidUrl(_)
            | AuthError::InvalidMetadata(_)
            | AuthError::Serialization(_) => Self::DiscoveryFailed,
            AuthError::Crypto(_) => Self::Internal,
        }
    }
}

struct Pending {
    verifier: SecretString,
    nonce: String,
    next: String,
    redirect_uri: String,
    binding_hash: [u8; 32],
    expires: i64,
}

pub(crate) struct Started {
    pub state: String,
    pub binding: String,
    pub nonce: String,
    pub pkce: PkceChallenge,
}

pub(crate) struct Taken {
    pub verifier: SecretString,
    pub nonce: String,
    pub next: String,
    pub redirect_uri: String,
}

#[derive(PartialEq, Eq)]
struct DiscoveryKey {
    issuer_url: String,
    audiences: Vec<String>,
    required_scopes: Vec<String>,
}

struct CachedDiscovery {
    key: DiscoveryKey,
    metadata: OidcMetadata,
    verifier: JwtVerifier<FsaHttpTransport>,
}

#[derive(Default)]
pub struct OidcAuth {
    pending: Mutex<HashMap<[u8; 32], Pending>>,
    transport: OnceLock<Arc<FsaHttpTransport>>,
    discovered: tokio::sync::Mutex<Option<CachedDiscovery>>,
}

fn digest(text: &str) -> [u8; 32] {
    Sha256::digest(text.as_bytes()).into()
}

/// Accepted API bearer audiences derived from `OidcConfig`.
pub(crate) fn bearer_audiences(cfg: &OidcConfig) -> Vec<String> {
    let mut out = Vec::new();
    let primary = cfg.audience.trim();
    if !primary.is_empty() {
        out.push(primary.to_string());
    } else if !cfg.client_id.trim().is_empty() {
        out.push(cfg.client_id.trim().to_string());
    }
    for extra in &cfg.extra_audiences {
        let trimmed = extra.trim();
        if !trimmed.is_empty() && !out.iter().any(|a| a == trimmed) {
            out.push(trimmed.to_string());
        }
    }
    out
}

impl OidcAuth {
    pub(crate) fn transport(&self) -> Result<Arc<FsaHttpTransport>, Refusal> {
        if let Some(t) = self.transport.get() {
            return Ok(Arc::clone(t));
        }
        let built = Arc::new(FsaHttpTransport::new().map_err(|_| Refusal::Internal)?);
        Ok(Arc::clone(self.transport.get_or_init(|| built)))
    }

    /// Lazily discovers OIDC provider metadata and builds a cached [`JwtVerifier`].
    /// A failed discovery is never cached so a subsequent call retries cleanly.
    pub(crate) async fn discover_and_verifier(
        &self,
        cfg: &OidcConfig,
    ) -> Result<(OidcMetadata, JwtVerifier<FsaHttpTransport>), Refusal> {
        let issuer = cfg.issuer_url.trim().trim_end_matches('/').to_string();
        let audiences = bearer_audiences(cfg);
        let required_scopes: Vec<String> = cfg
            .required_scopes
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let key = DiscoveryKey { issuer_url: issuer.clone(), audiences, required_scopes };

        let mut guard = self.discovered.lock().await;
        if let Some(cached) = guard.as_ref()
            && cached.key == key
        {
            return Ok((cached.metadata.clone(), cached.verifier.clone()));
        }

        let transport = self.transport()?;
        let meta = OidcMetadata::discover(transport.as_ref(), &issuer).await.map_err(|e| {
            tracing::warn!(error = %e, issuer = %issuer, "oidc discovery failed");
            Refusal::DiscoveryFailed
        })?;
        let jwks = JwksCache::new(Arc::clone(&transport), meta.jwks_uri.clone());
        let verifier_cfg = JwtVerifierConfig {
            issuer: meta.issuer.clone(),
            audiences: key.audiences.clone(),
            clock_skew_secs: scm_auth::DEFAULT_CLOCK_SKEW_SECS,
            max_age_secs: None,
            required_scopes: key.required_scopes.clone(),
        };
        let verifier = JwtVerifier::new(verifier_cfg, jwks);
        *guard = Some(CachedDiscovery { key, metadata: meta.clone(), verifier: verifier.clone() });
        Ok((meta, verifier))
    }

    pub(crate) fn begin(
        &self,
        now: i64,
        next: &str,
        redirect_uri: &str,
    ) -> Result<Started, Refusal> {
        let state = generate_random_token().map_err(|_| Refusal::Internal)?;
        let binding = generate_random_token().map_err(|_| Refusal::Internal)?;
        let nonce = generate_random_token().map_err(|_| Refusal::Internal)?;
        let pkce = generate_pkce().map_err(|_| Refusal::Internal)?;

        let mut map = self.pending.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        map.retain(|_, p| p.expires > now);
        if map.len() >= MAX_PENDING {
            return Err(Refusal::Busy);
        }
        map.insert(
            digest(&state),
            Pending {
                verifier: pkce.verifier.clone(),
                nonce: nonce.clone(),
                next: next.to_string(),
                redirect_uri: redirect_uri.to_string(),
                binding_hash: digest(&binding),
                expires: now + STATE_SECONDS,
            },
        );
        Ok(Started { state, binding, nonce, pkce })
    }

    pub(crate) fn take(
        &self,
        state: &str,
        bindings: &[String],
        now: i64,
    ) -> Result<Taken, Refusal> {
        let pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&digest(state))
            .ok_or(Refusal::StateUnknown)?;
        if now >= pending.expires {
            return Err(Refusal::StateExpired);
        }
        let bound = bindings
            .iter()
            .fold(false, |ok, b| password::ct_eq(&digest(b), &pending.binding_hash) | ok);
        if !bound {
            return Err(Refusal::StateCookie);
        }
        Ok(Taken {
            verifier: pending.verifier,
            nonce: pending.nonce,
            next: pending.next,
            redirect_uri: pending.redirect_uri,
        })
    }
}

/// Whether `email` (normalized) is allowed by `allowed_domains` and `allowed_emails`.
/// When both lists are empty, any valid email from the trusted issuer is permitted.
pub(crate) fn allowed(cfg: &OidcConfig, email: &str) -> bool {
    if cfg.allowed_domains.is_empty() && cfg.allowed_emails.is_empty() {
        return true;
    }
    let key = password::normalize_email(email);
    if cfg.allowed_emails.iter().any(|e| password::normalize_email(e) == key) {
        return true;
    }
    let Some((_, domain)) = key.rsplit_once('@') else { return false };
    cfg.allowed_domains.iter().any(|d| d.trim().eq_ignore_ascii_case(domain))
}

/// Extracts and validates the normalized user identity from verified OIDC claims.
pub(crate) fn extract_identity(
    cfg: &OidcConfig,
    sub: &str,
    email: Option<&str>,
    email_verified: Option<bool>,
    preferred_username: Option<&str>,
) -> Result<String, Refusal> {
    let claim = cfg.username_claim.trim();
    match claim {
        "" | "email" => {
            if email_verified == Some(false) {
                return Err(Refusal::EmailNotVerified);
            }
            let normalized = email.map(password::normalize_email);
            let Some(addr) = normalized.filter(|e| password::valid_email(e)) else {
                return Err(Refusal::NoEmail);
            };
            if !allowed(cfg, &addr) {
                return Err(Refusal::DomainNotAllowed);
            }
            Ok(addr)
        }
        "preferred_username" => {
            let Some(raw) = preferred_username.map(str::trim).filter(|s| !s.is_empty()) else {
                return Err(Refusal::NoEmail);
            };
            let id = password::normalize_email(raw);
            if id.contains('@') && !allowed(cfg, &id) {
                return Err(Refusal::DomainNotAllowed);
            }
            Ok(id)
        }
        "sub" => {
            let trimmed = sub.trim();
            if trimmed.is_empty() {
                return Err(Refusal::NoEmail);
            }
            let id = password::normalize_email(trimmed);
            if id.contains('@') && !allowed(cfg, &id) {
                return Err(Refusal::DomainNotAllowed);
            }
            Ok(id)
        }
        _ => Err(Refusal::Internal),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowed_empty_lists_permit_any_email_and_non_empty_lists_filter() {
        let open = OidcConfig::default();
        assert!(allowed(&open, "anyone@any.domain"));

        let restricted = OidcConfig {
            allowed_domains: vec!["example.org".into()],
            allowed_emails: vec!["Boss@Partner.io".into()],
            ..OidcConfig::default()
        };
        assert!(allowed(&restricted, "alice@example.org"));
        assert!(allowed(&restricted, "ALICE@EXAMPLE.ORG"));
        assert!(allowed(&restricted, "boss@partner.io"));
        assert!(!allowed(&restricted, "other@partner.io"));
        assert!(!allowed(&restricted, "a@evil-example.org"));
        assert!(!allowed(&restricted, "a@sub.example.org"));
    }
}
