//! `GET /auth/oidc/start` and `GET /auth/oidc/callback` (SPEC-0146 FR-4).
//!
//! Fails closed: any error lands on a refusal page that creates nothing, clears
//! the browser binding cookie, and never echoes a code, token, or secret.

use super::super::engine::Accounts;
use super::super::layer::cookie_values;
use super::super::pages::{
    CSRF_COOKIE, PageState, internal, page_response, plausible, pre_session, redirect,
    session_cookie,
};
use super::super::session::COOKIE;
use super::super::url as next_url;
use super::account::Landed;
use super::{Refusal, STATE_COOKIE, STATE_SECONDS, extract_identity};
use crate::app_shell;
use crate::state::AppState;
use axum::Router;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::Response;
use axum::routing::get;
use scm_auth::{
    OidcClientConfig, SecretString, build_authorization_url, exchange_authorization_code,
};
use serde::Deserialize;

pub(in super::super) fn router(_s: PageState) -> Router<PageState> {
    Router::new().route("/auth/oidc/start", get(start)).route("/auth/oidc/callback", get(callback))
}

fn cookie_tail(app: &AppState) -> &'static str {
    if super::super::pages::secure(app) { "; Secure" } else { "" }
}

/// Lax, not Strict: the callback is a cross site redirect from the IdP and a
/// Strict cookie would not be sent. HttpOnly, scoped to `/auth/oidc`, ten minutes.
fn state_cookie(app: &AppState, binding: &str) -> String {
    format!(
        "{STATE_COOKIE}={binding}; Path=/auth/oidc; HttpOnly; SameSite=Lax; Max-Age={STATE_SECONDS}{}",
        cookie_tail(app)
    )
}

fn clear_state_cookie(app: &AppState) -> String {
    format!(
        "{STATE_COOKIE}=; Path=/auth/oidc; HttpOnly; SameSite=Lax; Max-Age=0{}",
        cookie_tail(app)
    )
}

fn with_cookies(mut r: Response, lines: &[String]) -> Response {
    for l in lines {
        if let Ok(v) = HeaderValue::from_str(l) {
            r.headers_mut().append(header::SET_COOKIE, v);
        }
    }
    r
}

/// `<public_base_url>/auth/oidc/callback`. Without a configured public base URL
/// only loopback `Host` values are accepted, preventing Host header poisoning.
fn callback_uri(app: &AppState, headers: &HeaderMap) -> Option<String> {
    let base = app.config.server.public_base_url.trim().trim_end_matches('/');
    if !base.is_empty() {
        return Some(format!("{base}/auth/oidc/callback"));
    }
    let host = headers.get(header::HOST)?.to_str().ok()?.trim().to_ascii_lowercase();
    let (name, port) = match host.rsplit_once(':') {
        Some((n, p)) if !n.ends_with(':') && !p.contains(']') => (n, Some(p)),
        _ => (host.as_str(), None),
    };
    let port_ok =
        port.is_none_or(|p| !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()));
    let local = matches!(name, "localhost" | "127.0.0.1" | "[::1]");
    (local && port_ok).then(|| format!("http://{host}/auth/oidc/callback"))
}

fn refusal_page(app: &AppState, r: &Refusal) -> Response {
    let body =
        "<p><a class=\"btn block\" href=\"/login?local=1\">Back to sign in</a></p>".to_string();
    let page = app_shell::bare("SSO sign in", body, Some(app_shell::alert(r.text())));
    with_cookies(page_response(r.status(), page), &[clear_state_cookie(app)])
}

fn refuse(app: &AppState, person: &str, r: &Refusal) -> Response {
    app.safety.record_activity(person, "login.oidc.refused", &r.reason());
    tracing::info!(reason = %r.reason(), "an OIDC sign in was refused");
    refusal_page(app, r)
}

fn oidc_client_config(
    cfg: &crate::config::OidcConfig,
    meta: &scm_auth::OidcMetadata,
    redirect_uri: String,
) -> Result<OidcClientConfig, Refusal> {
    let auth_ep = meta
        .authorization_endpoint
        .clone()
        .filter(|s| !s.trim().is_empty())
        .ok_or(Refusal::DiscoveryFailed)?;
    let secret =
        (!cfg.client_secret.is_empty()).then(|| SecretString::new(cfg.client_secret.expose()));
    Ok(OidcClientConfig {
        authorization_endpoint: auth_ep,
        token_endpoint: meta.token_endpoint.clone(),
        client_id: cfg.client_id.trim().to_string(),
        client_secret: secret,
        redirect_uri,
        scopes: vec!["openid".to_string(), "email".to_string(), "profile".to_string()],
    })
}

#[derive(Deserialize)]
struct StartQuery {
    #[serde(default)]
    next: String,
}

async fn start(
    State(s): State<PageState>,
    headers: HeaderMap,
    Query(q): Query<StartQuery>,
) -> Response {
    let app = &s.app;
    let cfg = &app.config.auth.oidc;
    if !cfg.enabled || cfg.client_id.trim().is_empty() {
        return super::super::pages::not_found();
    }
    let Some(redirect_uri) = callback_uri(app, &headers) else {
        return refuse(app, "", &Refusal::NoRedirect);
    };
    let local = app.identity.local();
    let oidc = local.oidc();
    let (meta, _) = match oidc.discover_and_verifier(cfg).await {
        Ok(m) => m,
        Err(r) => return refuse(app, "", &r),
    };
    let client_cfg = match oidc_client_config(cfg, &meta, redirect_uri.clone()) {
        Ok(c) => c,
        Err(r) => return refuse(app, "", &r),
    };
    let next = next_url::safe_next(&q.next).unwrap_or_default();
    let started = match oidc.begin(local.now(), &next, &redirect_uri) {
        Ok(st) => st,
        Err(r) => return refuse(app, "", &r),
    };
    let Ok(auth_url) =
        build_authorization_url(&client_cfg, &started.state, &started.nonce, &started.pkce)
    else {
        return refuse(app, "", &Refusal::Internal);
    };
    let mut r = redirect(&auth_url, &[state_cookie(app, &started.binding)]);
    r.headers_mut().insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    r
}

#[derive(Deserialize)]
struct CallbackQuery {
    #[serde(default)]
    code: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    error: String,
}

fn clean_error(raw: &str) -> String {
    let ok = !raw.is_empty()
        && raw.len() <= 40
        && raw.bytes().all(|b| b.is_ascii_lowercase() || b == b'_');
    if ok { raw.to_string() } else { "invalid".to_string() }
}

async fn callback(
    State(s): State<PageState>,
    headers: HeaderMap,
    Query(q): Query<CallbackQuery>,
) -> Response {
    let app = &s.app;
    let cfg = &app.config.auth.oidc;
    if !cfg.enabled || cfg.client_id.trim().is_empty() {
        return super::super::pages::not_found();
    }
    let local = app.identity.local();
    let oidc = local.oidc();
    // Single use state is consumed first so replays always fail.
    let bindings = cookie_values(&headers, STATE_COOKIE);
    let taken = match oidc.take(&q.state, &bindings, local.now()) {
        Ok(t) => t,
        Err(r) => return refuse(app, "", &r),
    };
    if !q.error.is_empty() {
        return refuse(app, "", &Refusal::ProviderError(clean_error(&q.error)));
    }
    if q.code.is_empty() || q.code.len() > 2048 {
        return refuse(app, "", &Refusal::NoCode);
    }
    let (meta, verifier) = match oidc.discover_and_verifier(cfg).await {
        Ok(m) => m,
        Err(r) => return refuse(app, "", &r),
    };
    let client_cfg = match oidc_client_config(cfg, &meta, taken.redirect_uri) {
        Ok(c) => c,
        Err(r) => return refuse(app, "", &r),
    };
    let transport = match oidc.transport() {
        Ok(t) => t,
        Err(r) => return refuse(app, "", &r),
    };
    let tokens = match exchange_authorization_code(
        transport.as_ref(),
        &client_cfg,
        &q.code,
        taken.verifier.expose(),
    )
    .await
    {
        Ok(t) => t,
        Err(e) => {
            tracing::warn!(error = %e, "oidc code exchange failed");
            return refuse(app, "", &Refusal::ExchangeFailed);
        }
    };
    let Some(id_token) = tokens.id_token.as_ref().filter(|t| !t.is_empty()) else {
        return refuse(app, "", &Refusal::ExchangeFailed);
    };
    let id_claims = match verifier
        .verify_id_token(id_token.expose(), cfg.client_id.trim(), Some(&taken.nonce))
        .await
    {
        Ok(c) => c,
        Err(e) => return refuse(app, "", &Refusal::from_auth_error(&e)),
    };
    let identity = match extract_identity(
        cfg,
        &id_claims.sub,
        id_claims.email.as_deref(),
        id_claims.email_verified,
        id_claims.preferred_username.as_deref(),
    ) {
        Ok(id) => id,
        Err(r) => return refuse(app, id_claims.email.as_deref().unwrap_or(""), &r),
    };
    let Some(acc) = Accounts::for_state(app) else {
        return refuse(app, &identity, &Refusal::Internal);
    };
    let presented = cookie_values(&headers, COOKIE).into_iter().next();
    let landed = match acc.oidc_sign_in(&identity, presented.as_deref()).await {
        Ok(Ok(l)) => l,
        Ok(Err(r)) => return refuse(app, &identity, &r),
        Err(e) => return internal(&e),
    };
    let next = next_url::safe_next(&taken.next).unwrap_or_default();
    let cleared = clear_state_cookie(app);
    match landed {
        Landed::Session { signed, created } => {
            let detail = if created { "account created" } else { "existing account" };
            app.safety.record_activity(&signed.email, "login.oidc", detail);
            let to = if next.is_empty() { "/app/home".to_string() } else { next };
            redirect(&to, &[session_cookie(app, &signed.session_id), cleared])
        }
        Landed::NeedCode(key) => {
            let (token, fresh) = pre_session(app, &headers);
            let csrf = fresh
                .as_deref()
                .and_then(|l| l.strip_prefix(&format!("{CSRF_COOKIE}=")))
                .and_then(|l| l.split(';').next())
                .map(str::to_string)
                .or_else(|| {
                    cookie_values(&headers, CSRF_COOKIE).into_iter().find(|c| plausible(c))
                });
            let Some(csrf) = csrf else { return refuse(app, &key, &Refusal::Internal) };
            match acc.issue_proof(&key, &csrf).await {
                Ok(proof) => {
                    app.safety.record_activity(&key, "login.oidc", "second factor required");
                    let mut cookies: Vec<String> = fresh.into_iter().collect();
                    cookies.push(cleared);
                    with_cookies(
                        super::super::pages_mfa::code_page(app, &token, &next, &proof, None),
                        &cookies,
                    )
                }
                Err(e) => internal(&e),
            }
        }
    }
}
