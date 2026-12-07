//! Google OAuth2 sign in (SPEC-0135): the in memory half (pending sign ins, the key cache,
//! the HTTP client), the refusal reasons, the pages and the account step.
//!
//! [`GoogleAuth`] lives inside `LocalAuth`, like the clock and the administrator set, so
//! every `AppState` built by a test literal reaches it. The settings (client, allow lists)
//! are read from `state.config.auth.google` at each use, so nothing here caches a secret.

mod account;
pub(crate) mod bearer;
pub(crate) mod oidc;
mod pages;

pub(super) use pages::router;

use super::password;
use rand::RngCore;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, RwLock};

/// How long a sign in may take between the click and the callback.
pub(crate) const STATE_SECONDS: i64 = 600;
/// Pending sign ins held at once: an anonymous visitor can start one, so the table is bounded.
const MAX_PENDING: usize = 2000;
/// Timeout of every call to Google. The tests share a loaded machine with a thousand others,
/// so they get a long one: no test depends on the limit itself.
#[cfg(not(test))]
const HTTP_SECONDS: u64 = 5;
#[cfg(test)]
const HTTP_SECONDS: u64 = 60;
/// The cookie that binds a pending sign in to the browser that started it.
pub(crate) const STATE_COOKIE: &str = "fsa_google_state";

/// Why a Google sign in or token was refused. The reason goes to the activity log; the text
/// is what a person reads. Neither ever holds a token, a code or a secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Refusal {
    NoRedirect,
    Busy,
    StateUnknown,
    StateExpired,
    StateCookie,
    /// Google sent `error=<code>` instead of a code.
    GoogleError(String),
    NoCode,
    ExchangeFailed,
    JwksUnavailable,
    UnknownKid,
    BadSignature,
    WrongAudience,
    WrongIssuer,
    Expired,
    FutureIssue,
    Malformed,
    NonceMismatch,
    NoEmail,
    EmailNotVerified,
    DomainNotAllowed,
    Disabled,
    Internal,
}

impl Refusal {
    /// A short stable code for the activity log.
    pub(crate) fn reason(&self) -> String {
        match self {
            Self::NoRedirect => "no_redirect_uri".into(),
            Self::Busy => "too_many_pending".into(),
            Self::StateUnknown => "state_unknown".into(),
            Self::StateExpired => "state_expired".into(),
            Self::StateCookie => "state_cookie".into(),
            Self::GoogleError(c) => format!("google_error:{c}"),
            Self::NoCode => "no_code".into(),
            Self::ExchangeFailed => "exchange_failed".into(),
            Self::JwksUnavailable => "jwks_unavailable".into(),
            Self::UnknownKid => "unknown_kid".into(),
            Self::BadSignature => "bad_signature".into(),
            Self::WrongAudience => "wrong_audience".into(),
            Self::WrongIssuer => "wrong_issuer".into(),
            Self::Expired => "expired".into(),
            Self::FutureIssue => "issued_in_future".into(),
            Self::Malformed => "malformed_token".into(),
            Self::NonceMismatch => "nonce_mismatch".into(),
            Self::NoEmail => "no_email".into(),
            Self::EmailNotVerified => "email_not_verified".into(),
            Self::DomainNotAllowed => "domain_not_allowed".into(),
            Self::Disabled => "disabled".into(),
            Self::Internal => "internal".into(),
        }
    }

    /// What the page says: clear, and never an echo of what Google or the caller sent.
    pub(crate) fn text(&self) -> &'static str {
        match self {
            Self::StateUnknown | Self::StateExpired | Self::StateCookie => {
                "This sign in expired or did not start in this browser. Start again from the sign in page."
            }
            Self::GoogleError(_) | Self::NoCode => "Google refused the sign in.",
            Self::EmailNotVerified => "Google has not verified this email address.",
            Self::DomainNotAllowed => "This Google account is not allowed to sign in here.",
            Self::Disabled => super::pages::WRONG_TEXT,
            Self::BadSignature
            | Self::WrongAudience
            | Self::WrongIssuer
            | Self::Expired
            | Self::FutureIssue
            | Self::Malformed
            | Self::NonceMismatch
            | Self::NoEmail
            | Self::UnknownKid => "Google sent a sign in that could not be verified.",
            Self::NoRedirect
            | Self::Busy
            | Self::ExchangeFailed
            | Self::JwksUnavailable
            | Self::Internal => "Google sign in is not available right now. Try again later.",
        }
    }

    pub(crate) fn status(&self) -> axum::http::StatusCode {
        use axum::http::StatusCode as S;
        match self {
            Self::DomainNotAllowed | Self::EmailNotVerified | Self::Disabled => S::FORBIDDEN,
            Self::NoRedirect | Self::Busy | Self::ExchangeFailed | Self::JwksUnavailable => {
                S::SERVICE_UNAVAILABLE
            }
            Self::Internal => S::INTERNAL_SERVER_ERROR,
            _ => S::BAD_REQUEST,
        }
    }
}

/// The three Google URLs. Constants in production; a test points them at a fake server.
#[derive(Clone, Debug)]
pub(crate) struct Endpoints {
    pub auth: String,
    pub token: String,
    pub certs: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            auth: "https://accounts.google.com/o/oauth2/v2/auth".into(),
            token: "https://oauth2.googleapis.com/token".into(),
            certs: "https://www.googleapis.com/oauth2/v3/certs".into(),
        }
    }
}

/// One sign in waiting for its callback. Only hashes of the state and of the browser binding
/// are kept as keys; the verifier and nonce are needed in clear to be sent and compared.
struct Pending {
    verifier: String,
    nonce: String,
    next: String,
    redirect_uri: String,
    binding_hash: [u8; 32],
    expires: i64,
}

/// What `begin` returns: everything the redirect and the cookie need.
pub(crate) struct Started {
    pub state: String,
    pub binding: String,
    pub nonce: String,
    pub challenge: String,
}

/// What `take` returns: the sign in the callback belongs to.
pub(crate) struct Taken {
    pub verifier: String,
    pub nonce: String,
    pub next: String,
    pub redirect_uri: String,
}

#[derive(Default)]
pub struct GoogleAuth {
    pending: Mutex<HashMap<[u8; 32], Pending>>,
    pub(crate) jwks: tokio::sync::Mutex<oidc::KeyCache>,
    endpoints: RwLock<Option<Endpoints>>,
    client: OnceLock<reqwest::Client>,
}

fn random_token() -> String {
    use base64::Engine;
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn digest(text: &str) -> [u8; 32] {
    Sha256::digest(text.as_bytes()).into()
}

impl GoogleAuth {
    pub(crate) fn endpoints(&self) -> Endpoints {
        self.endpoints
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .unwrap_or_default()
    }

    /// Points the three URLs at a fake server. Tests only: production uses the constants.
    #[cfg(test)]
    pub(crate) fn set_endpoints(&self, e: Endpoints) {
        *self.endpoints.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(e);
    }

    /// The one HTTP client: five second timeout, never follows a redirect.
    pub(crate) fn client(&self) -> Result<&reqwest::Client, Refusal> {
        if let Some(c) = self.client.get() {
            return Ok(c);
        }
        let built = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(HTTP_SECONDS))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| Refusal::Internal)?;
        Ok(self.client.get_or_init(|| built))
    }

    /// Opens a pending sign in: a state of 256 bits, a browser binding, a PKCE verifier and
    /// a nonce. The verifier stays here; only its S256 challenge leaves.
    pub(crate) fn begin(
        &self,
        now: i64,
        next: &str,
        redirect_uri: &str,
    ) -> Result<Started, Refusal> {
        use base64::Engine;
        let (state, binding, nonce, verifier) =
            (random_token(), random_token(), random_token(), random_token());
        let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(Sha256::digest(verifier.as_bytes()));
        let mut map = self.pending.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        map.retain(|_, p| p.expires > now);
        if map.len() >= MAX_PENDING {
            return Err(Refusal::Busy);
        }
        map.insert(
            digest(&state),
            Pending {
                verifier,
                nonce: nonce.clone(),
                next: next.to_string(),
                redirect_uri: redirect_uri.to_string(),
                binding_hash: digest(&binding),
                expires: now + STATE_SECONDS,
            },
        );
        Ok(Started { state, binding, nonce, challenge })
    }

    /// Consumes a pending sign in: the state is removed whatever happens next, so a replay
    /// finds nothing. The browser binding is compared in constant time.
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
        let bound = bindings.iter().fold(false, |ok, b| {
            // Every candidate is compared, so the count of cookies does not change the work.
            password::ct_eq(&digest(b), &pending.binding_hash) | ok
        });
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
