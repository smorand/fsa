//! `GET /auth/google/start` and `GET /auth/google/callback` (SPEC-0135 FR-2, FR-4, FR-6).
//!
//! Fails closed: any doubt ends on a refusal page that creates nothing, and no page, header,
//! redirect or log line carries a code, a token or the secret.

use super::super::engine::Accounts;
use super::super::layer::cookie_values;
use super::super::pages::{
    CSRF_COOKIE, PageState, internal, page_response, plausible, pre_session, redirect,
    session_cookie,
};
use super::super::session::COOKIE;
use super::super::url as next_url;
use super::account::Landed;
use super::{Refusal, STATE_COOKIE, STATE_SECONDS, oidc};
use crate::app_shell;
use crate::state::AppState;
use axum::Router;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::Response;
use axum::routing::get;
use serde::Deserialize;

pub(in super::super) fn router(_s: PageState) -> Router<PageState> {
    Router::new()
        .route("/auth/google/start", get(start))
        .route("/auth/google/callback", get(callback))
}

fn cookie_tail(app: &AppState) -> &'static str {
    if super::super::pages::secure(app) { "; Secure" } else { "" }
}

/// Lax, not Strict: the callback is a cross site navigation from Google and a Strict cookie
/// would not be sent on it. HttpOnly, scoped to the two routes, ten minutes.
fn state_cookie(app: &AppState, binding: &str) -> String {
    format!(
        "{STATE_COOKIE}={binding}; Path=/auth/google; HttpOnly; SameSite=Lax; Max-Age={STATE_SECONDS}{}",
        cookie_tail(app)
    )
}

fn clear_state_cookie(app: &AppState) -> String {
    format!(
        "{STATE_COOKIE}=; Path=/auth/google; HttpOnly; SameSite=Lax; Max-Age=0{}",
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

/// `<public_base_url>/auth/google/callback`. With no base URL the request Host is trusted
/// only when it names this machine, so a forged Host never picks where Google sends a code.
fn callback_uri(app: &AppState, headers: &HeaderMap) -> Option<String> {
    let base = app.config.server.public_base_url.trim().trim_end_matches('/');
    if !base.is_empty() {
        return Some(format!("{base}/auth/google/callback"));
    }
    let host = headers.get(header::HOST)?.to_str().ok()?.trim().to_ascii_lowercase();
    let (name, port) = match host.rsplit_once(':') {
        Some((n, p)) if !n.ends_with(':') && !p.contains(']') => (n, Some(p)),
        _ => (host.as_str(), None),
    };
    let port_ok =
        port.is_none_or(|p| !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()));
    let local = matches!(name, "localhost" | "127.0.0.1" | "[::1]");
    (local && port_ok).then(|| format!("http://{host}/auth/google/callback"))
}

fn refusal_page(app: &AppState, r: &Refusal) -> Response {
    let body = "<p><a class=\"btn block\" href=\"/login\">Back to sign in</a></p>".to_string();
    let page = app_shell::bare("Google sign in", body, Some(app_shell::alert(r.text())));
    with_cookies(page_response(r.status(), page), &[clear_state_cookie(app)])
}

/// A refusal: written to the activity log with its reason, then shown.
fn refuse(app: &AppState, person: &str, r: &Refusal) -> Response {
    app.safety.record_activity(person, "login.google.refused", &r.reason());
    tracing::info!(reason = %r.reason(), "a Google sign in was refused");
    refusal_page(app, r)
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
    let cfg = &app.config.auth.google;
    if !cfg.enabled {
        return super::super::pages::not_found();
    }
    let Some(redirect_uri) = callback_uri(app, &headers) else {
        return refuse(app, "", &Refusal::NoRedirect);
    };
    let local = app.identity.local();
    let next = next_url::safe_next(&q.next).unwrap_or_default();
    let started = match local.google().begin(local.now(), &next, &redirect_uri) {
        Ok(st) => st,
        Err(r) => return refuse(app, "", &r),
    };
    let endpoint = local.google().endpoints().auth;
    let Ok(mut url) = url::Url::parse(&endpoint) else {
        return refuse(app, "", &Refusal::Internal);
    };
    url.query_pairs_mut()
        .append_pair("client_id", cfg.client_id.trim())
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("response_type", "code")
        .append_pair("scope", "openid email profile")
        .append_pair("state", &started.state)
        .append_pair("nonce", &started.nonce)
        .append_pair("code_challenge", &started.challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("prompt", "select_account");
    let mut r = redirect(url.as_str(), &[state_cookie(app, &started.binding)]);
    // The state is in the address: keep it out of any Referer.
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

/// The `error` Google sends, kept only when it is a short code of letters and underscores.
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
    let cfg = &app.config.auth.google;
    if !cfg.enabled {
        return super::super::pages::not_found();
    }
    let local = app.identity.local();
    let google = local.google();
    // The state is spent first, whatever follows, so it can never be replayed.
    let bindings = cookie_values(&headers, STATE_COOKIE);
    let taken = match google.take(&q.state, &bindings, local.now()) {
        Ok(t) => t,
        Err(r) => return refuse(app, "", &r),
    };
    if !q.error.is_empty() {
        return refuse(app, "", &Refusal::GoogleError(clean_error(&q.error)));
    }
    if q.code.is_empty() || q.code.len() > 2048 {
        return refuse(app, "", &Refusal::NoCode);
    }
    let id_token =
        match google.exchange_code(cfg, &q.code, &taken.verifier, &taken.redirect_uri).await {
            Ok(t) => t,
            Err(r) => return refuse(app, "", &r),
        };
    let identity = match google
        .verify_id_token(cfg, &id_token, Some(&taken.nonce), local.now(), false)
        .await
    {
        Ok(i) => i,
        Err(r) => return refuse(app, "", &r),
    };
    if !oidc::allowed(cfg, &identity.email) {
        return refuse(app, &identity.email, &Refusal::DomainNotAllowed);
    }
    let Some(acc) = Accounts::for_state(app) else {
        return refuse(app, &identity.email, &Refusal::Internal);
    };
    let presented = cookie_values(&headers, COOKIE).into_iter().next();
    let landed = match acc.google_sign_in(&identity.email, presented.as_deref()).await {
        Ok(Ok(l)) => l,
        Ok(Err(r)) => return refuse(app, &identity.email, &r),
        Err(e) => return internal(&e),
    };
    let next = next_url::safe_next(&taken.next).unwrap_or_default();
    let cleared = clear_state_cookie(app);
    match landed {
        Landed::Session { signed, created } => {
            let detail = if created { "account created" } else { "existing account" };
            app.safety.record_activity(&signed.email, "login.google", detail);
            let to = if next.is_empty() { "/app/home".to_string() } else { next };
            redirect(&to, &[session_cookie(app, &signed.session_id), cleared])
        }
        Landed::NeedCode(key) => {
            // The account keeps its own second factor: the code step of the password sign in.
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
                    app.safety.record_activity(&key, "login.google", "second factor required");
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
