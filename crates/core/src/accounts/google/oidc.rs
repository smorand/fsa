//! The OpenID Connect half of the Google sign in (SPEC-0135): the code exchange, the key set
//! of Google and the ID token checks. Every network read has a five second timeout, a 1 MiB
//! cap and no redirect; nothing a response holds is ever logged.

use super::{GoogleAuth, Refusal};
use crate::config::GoogleConfig;
use jsonwebtoken::errors::ErrorKind;
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;

/// The two spellings of the Google issuer.
const ISSUERS: [&str; 2] = ["https://accounts.google.com", "accounts.google.com"];
/// Clock skew allowed on `exp` and `iat`, in seconds.
const SKEW: i64 = 60;
/// Largest answer read from Google.
const MAX_BODY: usize = 1024 * 1024;
/// Key cache lifetime when Google sends no usable `max-age`, and its bounds.
const DEFAULT_MAX_AGE: i64 = 300;
const MAX_MAX_AGE: i64 = 24 * 3600;
/// Least gap between two refreshes caused by an unknown `kid`: an attacker choosing key ids
/// must not turn each request into a fetch.
const FORCED_REFRESH_GAP: i64 = 10;
const MAX_KEYS: usize = 20;

/// The key set as last fetched.
pub(crate) struct KeyCache {
    keys: HashMap<String, DecodingKey>,
    expires: i64,
    last_forced: i64,
}

impl Default for KeyCache {
    fn default() -> Self {
        Self { keys: HashMap::new(), expires: i64::MIN, last_forced: i64::MIN / 2 }
    }
}

/// Who Google vouches for.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Identity {
    /// Lower case.
    pub email: String,
}

#[derive(Deserialize)]
struct Claims {
    exp: Option<i64>,
    iat: Option<i64>,
    sub: Option<String>,
    email: Option<String>,
    email_verified: Option<Value>,
    nonce: Option<String>,
}

#[derive(Deserialize)]
struct TokenAnswer {
    id_token: Option<String>,
}

#[derive(Deserialize)]
struct KeySet {
    #[serde(default)]
    keys: Vec<Jwk>,
}

#[derive(Deserialize)]
struct Jwk {
    kid: Option<String>,
    kty: Option<String>,
    n: Option<String>,
    e: Option<String>,
}

async fn read_capped(mut r: reqwest::Response) -> Result<Vec<u8>, Refusal> {
    if r.content_length().is_some_and(|n| n > MAX_BODY as u64) {
        return Err(Refusal::ExchangeFailed);
    }
    let mut buf = Vec::new();
    while let Some(chunk) = r.chunk().await.map_err(|_| Refusal::ExchangeFailed)? {
        if buf.len() + chunk.len() > MAX_BODY {
            return Err(Refusal::ExchangeFailed);
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

/// `max-age=N` of a `Cache-Control` value, bounded; the default when absent or unreadable.
fn max_age(value: Option<&str>) -> i64 {
    value
        .into_iter()
        .flat_map(|v| v.split(','))
        .filter_map(|d| d.trim().to_ascii_lowercase().strip_prefix("max-age=").map(str::to_string))
        .find_map(|n| n.trim().parse::<i64>().ok())
        .map_or(DEFAULT_MAX_AGE, |n| n.clamp(0, MAX_MAX_AGE))
}

impl GoogleAuth {
    /// The code exchange: the client secret and the PKCE verifier go to Google over the
    /// token endpoint, and only the ID token of the answer is kept.
    pub(crate) async fn exchange_code(
        &self,
        cfg: &GoogleConfig,
        code: &str,
        verifier: &str,
        redirect_uri: &str,
    ) -> Result<String, Refusal> {
        let client = self.client()?;
        let form = [
            ("grant_type", "authorization_code"),
            ("code", code),
            ("client_id", cfg.client_id.trim()),
            ("client_secret", cfg.client_secret.expose()),
            ("redirect_uri", redirect_uri),
            ("code_verifier", verifier),
        ];
        let answer = client.post(self.endpoints().token).form(&form).send().await;
        let resp = answer.map_err(|e| {
            // The error text can carry the URL, never the form: log the kind only.
            tracing::warn!(timeout = e.is_timeout(), "google token request failed");
            Refusal::ExchangeFailed
        })?;
        if !resp.status().is_success() {
            tracing::warn!(status = resp.status().as_u16(), "google refused the code exchange");
            return Err(Refusal::ExchangeFailed);
        }
        let body = read_capped(resp).await?;
        let parsed: TokenAnswer =
            serde_json::from_slice(&body).map_err(|_| Refusal::ExchangeFailed)?;
        parsed.id_token.filter(|t| !t.is_empty()).ok_or(Refusal::ExchangeFailed)
    }

    async fn fetch_keys(&self) -> Result<(HashMap<String, DecodingKey>, i64), Refusal> {
        let client = self.client().map_err(|_| Refusal::JwksUnavailable)?;
        let resp = client
            .get(self.endpoints().certs)
            .send()
            .await
            .map_err(|_| Refusal::JwksUnavailable)?;
        if !resp.status().is_success() {
            return Err(Refusal::JwksUnavailable);
        }
        let age = max_age(resp.headers().get("cache-control").and_then(|v| v.to_str().ok()));
        let body = read_capped(resp).await.map_err(|_| Refusal::JwksUnavailable)?;
        let set: KeySet = serde_json::from_slice(&body).map_err(|_| Refusal::JwksUnavailable)?;
        let mut keys = HashMap::new();
        for jwk in set.keys.into_iter().take(MAX_KEYS) {
            let (Some(kid), Some(n), Some(e)) = (jwk.kid, jwk.n, jwk.e) else { continue };
            if jwk.kty.as_deref() != Some("RSA") {
                continue;
            }
            if let Ok(key) = DecodingKey::from_rsa_components(&n, &e) {
                keys.insert(kid, key);
            }
        }
        if keys.is_empty() {
            return Err(Refusal::JwksUnavailable);
        }
        Ok((keys, age))
    }

    /// The key of `kid`. An expired cache is refetched; an unknown `kid` on a fresh cache
    /// triggers one refetch (Google rotates keys), at most once per ten seconds. A failed
    /// fetch refuses: a stale key is never used.
    async fn key_for(&self, kid: &str, now: i64) -> Result<DecodingKey, Refusal> {
        let mut cache = self.jwks.lock().await;
        let mut refreshed = false;
        if now >= cache.expires {
            // A stale key is never used: a failed fetch leaves the cache empty.
            cache.keys.clear();
            let (keys, age) = self.fetch_keys().await?;
            cache.keys = keys;
            cache.expires = now + age;
            refreshed = true;
        }
        if let Some(k) = cache.keys.get(kid) {
            return Ok(k.clone());
        }
        if refreshed || now - cache.last_forced < FORCED_REFRESH_GAP {
            return Err(Refusal::UnknownKid);
        }
        cache.last_forced = now;
        // This token is refused if the fetch fails; the keys held stay valid for the others.
        let (keys, age) = self.fetch_keys().await?;
        cache.keys = keys;
        cache.expires = now + age;
        cache.keys.get(kid).cloned().ok_or(Refusal::UnknownKid)
    }

    /// Verifies an ID token as FR-2 of SPEC-0135 lists: RS256 signature against the Google
    /// key set, issuer, audience, `exp` and `iat` with 60 seconds of skew, a verified email
    /// and, when `nonce` is given, the same nonce. Domain rules are the caller's.
    pub(crate) async fn verify_id_token(
        &self,
        cfg: &GoogleConfig,
        token: &str,
        nonce: Option<&str>,
        now: i64,
        bearer: bool,
    ) -> Result<Identity, Refusal> {
        let header = jsonwebtoken::decode_header(token).map_err(|_| Refusal::Malformed)?;
        // Only RS256: `none` and the HMAC family are never accepted whatever the key set holds.
        if header.alg != Algorithm::RS256 {
            return Err(Refusal::BadSignature);
        }
        let kid = header.kid.filter(|k| !k.is_empty()).ok_or(Refusal::Malformed)?;
        let key = self.key_for(&kid, now).await?;
        let mut v = Validation::new(Algorithm::RS256);
        v.set_issuer(&ISSUERS);
        // SPEC-0145: the extra client ids count for an API bearer only, never the browser sign in.
        let mut audiences = vec![cfg.client_id.trim()];
        if bearer {
            audiences.extend(cfg.extra_client_ids.iter().map(|c| c.trim()));
        }
        v.set_audience(&audiences);
        // The time claims are judged below on the server clock, so tests can move it.
        v.validate_exp = false;
        v.validate_nbf = false;
        v.leeway = 0;
        v.required_spec_claims = ["iss", "aud"].into_iter().map(String::from).collect();
        let claims = jsonwebtoken::decode::<Claims>(token, &key, &v)
            .map_err(|e| match e.kind() {
                ErrorKind::InvalidSignature | ErrorKind::InvalidAlgorithm => Refusal::BadSignature,
                ErrorKind::InvalidAudience => Refusal::WrongAudience,
                ErrorKind::InvalidIssuer => Refusal::WrongIssuer,
                _ => Refusal::Malformed,
            })?
            .claims;
        let (Some(exp), Some(iat)) = (claims.exp, claims.iat) else {
            return Err(Refusal::Malformed);
        };
        if exp.saturating_add(SKEW) < now {
            return Err(Refusal::Expired);
        }
        if iat > now.saturating_add(SKEW) {
            return Err(Refusal::FutureIssue);
        }
        if claims.sub.as_deref().is_none_or(str::is_empty) {
            return Err(Refusal::Malformed);
        }
        if let Some(expected) = nonce {
            let same = claims
                .nonce
                .as_deref()
                .is_some_and(|n| super::password::ct_eq(n.as_bytes(), expected.as_bytes()));
            if !same {
                return Err(Refusal::NonceMismatch);
            }
        }
        let email = claims.email.as_deref().map(super::password::normalize_email);
        let Some(email) = email.filter(|e| super::password::valid_email(e)) else {
            return Err(Refusal::NoEmail);
        };
        // Google sends a boolean; an older form sent the text "true". Nothing else counts.
        let verified = match claims.email_verified {
            Some(Value::Bool(b)) => b,
            Some(Value::String(s)) => s == "true",
            _ => false,
        };
        if !verified {
            return Err(Refusal::EmailNotVerified);
        }
        Ok(Identity { email })
    }
}

/// Whether `email` (normalized) may sign in: its domain is listed, or the address itself is.
pub(crate) fn allowed(cfg: &GoogleConfig, email: &str) -> bool {
    let key = super::password::normalize_email(email);
    if cfg.allowed_emails.iter().any(|e| super::password::normalize_email(e) == key) {
        return true;
    }
    let Some((_, domain)) = key.rsplit_once('@') else { return false };
    cfg.allowed_domains.iter().any(|d| d.trim().eq_ignore_ascii_case(domain))
}

/// Whether `token` looks like a Google ID token: three dot parts whose payload names a
/// Google issuer. Only a routing hint; the real check is [`GoogleAuth::verify_id_token`].
pub(crate) fn looks_google(token: &str) -> bool {
    use base64::Engine;
    let mut parts = token.split('.');
    let (Some(_), Some(payload), Some(_), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    let Ok(raw) = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload) else {
        return false;
    };
    serde_json::from_slice::<Value>(&raw)
        .ok()
        .and_then(|v| v.get("iss").and_then(Value::as_str).map(|i| ISSUERS.contains(&i)))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn max_age_reads_the_directive_and_bounds_it() {
        assert_eq!(max_age(Some("public, max-age=3600, must-revalidate")), 3600);
        assert_eq!(max_age(Some("MAX-AGE=10")), 10);
        assert_eq!(max_age(Some("max-age=999999999")), MAX_MAX_AGE);
        assert_eq!(max_age(Some("no-store")), DEFAULT_MAX_AGE);
        assert_eq!(max_age(None), DEFAULT_MAX_AGE);
        assert_eq!(max_age(Some("max-age=abc")), DEFAULT_MAX_AGE);
    }

    #[test]
    fn allowed_matches_exact_domain_or_email() {
        let c = GoogleConfig {
            allowed_emails: vec!["Boss@Corp.example".into()],
            ..GoogleConfig::default()
        };
        assert!(allowed(&c, "a@gmail.com"));
        assert!(allowed(&c, "A@GMAIL.COM"));
        assert!(allowed(&c, "boss@corp.example"));
        assert!(!allowed(&c, "other@corp.example"));
        assert!(!allowed(&c, "a@evilgmail.com"));
        assert!(!allowed(&c, "a@gmail.com.evil.test"));
        assert!(!allowed(&c, "a@sub.gmail.com"));
    }
}
