//! Hardened `reqwest 0.12` implementation of [`scm_auth::HttpTransport`] and a
//! bounded process wide cache of [`scm_auth::TokenProvider`] instances for
//! outbound OAuth 2.0 `client_credentials` authentication (SPEC-0146).

use crate::settings::SecretText;
use reqwest::header::{CACHE_CONTROL, CONTENT_TYPE};
use reqwest::redirect::Policy;
use scm_auth::{
    AuthError, BoxFuture, ClientCredentialsConfig, HttpResponse, HttpTransport, SecretString,
    TokenProvider,
};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use url::Url;

/// Maximum response body read from an IdP or token endpoint (1 MiB).
pub(crate) const MAX_BODY_BYTES: usize = 1024 * 1024;
/// Maximum number of cached outbound token providers per process.
const MAX_CACHED_PROVIDERS: usize = 128;

#[cfg(not(test))]
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(test)]
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);

/// Hardened [`HttpTransport`] over `fsa`'s `reqwest 0.12` client:
/// redirects disabled, system proxies bypassed, 10s timeout, 1 MiB body cap.
#[derive(Clone)]
pub struct FsaHttpTransport {
    client: reqwest::Client,
    max_body_bytes: usize,
}

impl FsaHttpTransport {
    pub fn new() -> Result<Self, AuthError> {
        let client = reqwest::Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .connect_timeout(DEFAULT_TIMEOUT)
            .timeout(DEFAULT_TIMEOUT)
            .build()
            .map_err(|e| AuthError::Http(e.without_url().to_string()))?;
        Ok(Self { client, max_body_bytes: MAX_BODY_BYTES })
    }

    async fn read_response(&self, mut resp: reqwest::Response) -> Result<HttpResponse, AuthError> {
        let status = resp.status().as_u16();
        let cache_control =
            resp.headers().get(CACHE_CONTROL).and_then(|v| v.to_str().ok()).map(ToOwned::to_owned);
        if let Some(len) = resp.content_length()
            && len > self.max_body_bytes as u64
        {
            return Err(AuthError::ResponseTooLarge { limit_bytes: self.max_body_bytes });
        }
        let mut body = Vec::new();
        while let Some(chunk) =
            resp.chunk().await.map_err(|e| AuthError::Http(e.without_url().to_string()))?
        {
            if body.len().saturating_add(chunk.len()) > self.max_body_bytes {
                return Err(AuthError::ResponseTooLarge { limit_bytes: self.max_body_bytes });
            }
            body.extend_from_slice(&chunk);
        }
        Ok(HttpResponse { status, body, cache_control })
    }
}

impl HttpTransport for FsaHttpTransport {
    fn get_url<'a>(&'a self, url: &'a str) -> BoxFuture<'a, Result<HttpResponse, AuthError>> {
        Box::pin(async move {
            let resp = self
                .client
                .get(url)
                .send()
                .await
                .map_err(|e| AuthError::Http(e.without_url().to_string()))?;
            self.read_response(resp).await
        })
    }

    fn post_form<'a>(
        &'a self,
        url: &'a str,
        basic_auth: Option<(&'a str, &'a str)>,
        form: &'a [(String, String)],
    ) -> BoxFuture<'a, Result<HttpResponse, AuthError>> {
        Box::pin(async move {
            let encoded = encode_form(form)?;
            let mut req = self
                .client
                .post(url)
                .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(encoded);
            if let Some((user, pass)) = basic_auth {
                req = req.basic_auth(user, Some(pass));
            }
            let resp =
                req.send().await.map_err(|e| AuthError::Http(e.without_url().to_string()))?;
            self.read_response(resp).await
        })
    }
}

fn encode_form(form: &[(String, String)]) -> Result<String, AuthError> {
    let mut dummy = Url::parse("http://localhost/")
        .map_err(|e| AuthError::InvalidUrl(format!("internal url error: {e}")))?;
    {
        let mut pairs = dummy.query_pairs_mut();
        for (k, v) in form {
            pairs.append_pair(k, v);
        }
    }
    Ok(dummy.query().unwrap_or_default().to_owned())
}

/// Outbound OAuth 2.0 `client_credentials` configuration for a `doco` converter
/// or a model provider. The secret is redacted in `Debug`.
#[derive(Clone)]
pub struct OAuthClientCredentials {
    pub token_url: String,
    pub client_id: String,
    pub client_secret: SecretText,
    pub scope: Option<String>,
    pub resource: Option<String>,
}

impl fmt::Debug for OAuthClientCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuthClientCredentials")
            .field("token_url", &self.token_url)
            .field("client_id", &self.client_id)
            .field("client_secret", &"[REDACTED]")
            .field("scope", &self.scope)
            .field("resource", &self.resource)
            .finish()
    }
}

#[derive(Hash, PartialEq, Eq)]
struct PoolKey {
    token_url: String,
    client_id: String,
    secret_hash: [u8; 32],
    scope: Option<String>,
    resource: Option<String>,
}

static SHARED_TRANSPORT: OnceLock<Arc<FsaHttpTransport>> = OnceLock::new();
static PROVIDER_POOL: OnceLock<Mutex<HashMap<PoolKey, TokenProvider<FsaHttpTransport>>>> =
    OnceLock::new();

fn shared_transport() -> Result<Arc<FsaHttpTransport>, AuthError> {
    if let Some(t) = SHARED_TRANSPORT.get() {
        return Ok(Arc::clone(t));
    }
    let built = Arc::new(FsaHttpTransport::new()?);
    Ok(Arc::clone(SHARED_TRANSPORT.get_or_init(|| built)))
}

/// Returns a cached [`TokenProvider`] for `creds`, reusing the cached JWT
/// across requests while immediately switching when any field or secret changes.
pub fn token_provider(
    creds: &OAuthClientCredentials,
) -> Result<TokenProvider<FsaHttpTransport>, AuthError> {
    let key = PoolKey {
        token_url: creds.token_url.clone(),
        client_id: creds.client_id.clone(),
        secret_hash: Sha256::digest(creds.client_secret.expose().as_bytes()).into(),
        scope: creds.scope.clone(),
        resource: creds.resource.clone(),
    };
    let pool = PROVIDER_POOL.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = pool.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(existing) = map.get(&key) {
        return Ok(existing.clone());
    }
    if map.len() >= MAX_CACHED_PROVIDERS {
        map.clear();
    }
    let mut cc = ClientCredentialsConfig::new(
        creds.token_url.clone(),
        creds.client_id.clone(),
        SecretString::new(creds.client_secret.expose()),
    );
    if let Some(scope) = creds.scope.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        cc = cc.with_scope(scope);
    }
    if let Some(resource) = creds.resource.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        cc = cc.with_resource(resource);
    }
    let provider = TokenProvider::new(shared_transport()?, cc);
    map.insert(key, provider.clone());
    Ok(provider)
}
