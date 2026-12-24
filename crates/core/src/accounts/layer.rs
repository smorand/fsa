//! The layer in front of the router that turns a session cookie into a person (SPEC-0120
//! design section 3, FR-NEW-011, FR-MOD-001, FR-NEW-013).
//!
//! The existing doors read their identity with a synchronous look at the headers. This layer
//! resolves the session (a database read) first and hands the person to them in a header it
//! removes from every incoming request, so nothing outside this file can set it.

use super::engine::Accounts;
use super::pat::{PatOutcome, is_pat};
use super::session::COOKIE;
use crate::state::AppState;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::json;
use std::net::SocketAddr;
use std::sync::Arc;

/// The header the layer sets for a valid session or personal access token.
pub const LOCAL_PERSON_HEADER: &str = "x-fsa-local-person";
/// The authentication kind resolved by the layer: `"session"`, `"pat"`, `"oidc"`, or `"oidc_service"`.
pub const LOCAL_AUTH_KIND_HEADER: &str = "x-fsa-local-kind";

/// The person a valid session or personal access token stands for.
pub fn local_person(headers: &HeaderMap) -> Option<String> {
    headers.get(LOCAL_PERSON_HEADER).and_then(|v| v.to_str().ok()).map(str::to_string)
}

/// True when `local_person` came from a bearer token (a personal access token or an OIDC
/// token) rather than a cookie.
pub fn is_local_pat(headers: &HeaderMap) -> bool {
    matches!(
        headers.get(LOCAL_AUTH_KIND_HEADER).and_then(|v| v.to_str().ok()),
        Some("pat" | "oidc" | "oidc_service")
    )
}

/// Every value of one cookie of the `Cookie` headers, in the order sent: a planted first value
/// must not hide the real one.
pub fn cookie_values(headers: &HeaderMap, name: &str) -> Vec<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|raw| raw.split(';'))
        .filter_map(|pair| {
            let (k, v) = pair.trim().split_once('=')?;
            (k == name && !v.trim().is_empty()).then(|| v.trim().to_string())
        })
        .collect()
}

/// A path a person who must change the password may still use.
fn exempt(path: &str) -> bool {
    ["/app/account", "/app/assets", "/logout", "/login", "/health", "/.well-known"]
        .iter()
        .any(|p| path == *p || path.starts_with(&format!("{p}/")))
}

/// RFC 9728 Protected Resource Metadata URL advertised in `WWW-Authenticate`.
pub(crate) fn resource_metadata_url(state: &AppState, headers: &HeaderMap) -> String {
    let base = state.config.server.public_base_url.trim().trim_end_matches('/');
    if !base.is_empty() {
        return format!("{base}{}", scm_auth::PROTECTED_RESOURCE_WELL_KNOWN_PATH);
    }
    if let Some(host) = headers.get(header::HOST).and_then(|v| v.to_str().ok()).map(str::trim)
        && !host.is_empty()
    {
        return format!("http://{host}{}", scm_auth::PROTECTED_RESOURCE_WELL_KNOWN_PATH);
    }
    scm_auth::PROTECTED_RESOURCE_WELL_KNOWN_PATH.to_string()
}

fn is_bearer_resource_path(state: &AppState, path: &str) -> bool {
    let mcp = state.config.server.mcp_path.trim_end_matches('/');
    path == mcp
        || path.starts_with(&format!("{mcp}/"))
        || path == "/api"
        || path.starts_with("/api/")
}

/// Scheme, host and effective port of an origin or base URL; `None` when it is not a plain
/// origin (no user information, no path to speak of is judged).
fn origin_of(raw: &str) -> Option<(String, String, u16)> {
    let u = url::Url::parse(raw.trim()).ok()?;
    if !u.username().is_empty() || u.password().is_some() {
        return None;
    }
    let host = u.host_str()?.to_ascii_lowercase();
    Some((u.scheme().to_string(), host, u.port_or_known_default()?))
}

/// FR-NEW-011: a state changing request carrying a cookie must not come from another origin.
/// Fails closed: a second `Origin`, a value that is not text, or one that is not an origin.
fn origin_allows(state: &AppState, req: &Request) -> bool {
    let unsafe_method =
        matches!(*req.method(), Method::POST | Method::PUT | Method::PATCH | Method::DELETE);
    if !unsafe_method {
        return true;
    }
    let mut origins = req.headers().get_all(header::ORIGIN).iter();
    let Some(first) = origins.next() else { return true };
    if origins.next().is_some() {
        return false;
    }
    let Some(origin) = first.to_str().ok().and_then(origin_of) else { return false };
    let base = state.config.server.public_base_url.trim();
    if !base.is_empty() {
        return origin_of(base).is_some_and(|own| own == origin);
    }
    // No base URL: the Host header names this server; the scheme cannot be known.
    let Some(host) = req.headers().get(header::HOST).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    origin_of(&format!("{}://{host}", origin.0)).is_some_and(|own| own == origin)
}

fn redirect(to: &str) -> Response {
    (StatusCode::SEE_OTHER, [(header::LOCATION, to.to_string())]).into_response()
}

pub async fn session_layer(
    State(state): State<Arc<AppState>>,
    mut req: Request,
    next: Next,
) -> Response {
    req.headers_mut().remove(LOCAL_PERSON_HEADER);
    req.headers_mut().remove(LOCAL_AUTH_KIND_HEADER);
    let path = req.uri().path().to_string();
    let target =
        req.uri().path_and_query().map(|p| p.as_str().to_string()).unwrap_or_else(|| path.clone());
    let is_get = matches!(*req.method(), Method::GET | Method::HEAD);
    let headers = req.headers().clone();
    let bearer = state
        .identity
        .bearer_from_headers(|n| headers.get(n).and_then(|v| v.to_str().ok()).map(str::to_string));
    let token_present = bearer.is_some();
    let mut resolved = false;
    if let Some(ref raw) = bearer
        && is_pat(raw)
        && let Some(accounts) = Accounts::for_state(&state)
    {
        let connect = req.extensions().get::<ConnectInfo<SocketAddr>>().cloned();
        let addr = super::pages::client_addr(connect, &headers);
        match accounts.verify_pat(raw, &addr).await {
            Ok(PatOutcome::Ok(email)) => {
                if let Ok(v) = HeaderValue::from_str(&email) {
                    req.headers_mut().insert(LOCAL_PERSON_HEADER, v);
                    req.headers_mut()
                        .insert(LOCAL_AUTH_KIND_HEADER, HeaderValue::from_static("pat"));
                    resolved = true;
                }
            }
            Ok(PatOutcome::Locked(secs)) => {
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    [(header::RETRY_AFTER, secs.to_string())],
                    axum::Json(json!({
                        "error": crate::errors::code::UNAUTHENTICATED,
                        "detail": "too many failed attempts, try again later"
                    })),
                )
                    .into_response();
            }
            Ok(PatOutcome::Invalid) => {}
            Err(e) => tracing::warn!(error = %e.message, "personal access token check failed"),
        }
    }
    // SPEC-0146 FR-2: a token that is not an API key and looks like a compact JWT. An
    // invalid API key never falls back to OIDC.
    if let Some(ref raw) = bearer
        && !resolved
        && !is_pat(raw)
        && let Some(accounts) = Accounts::for_state(&state)
    {
        match super::oidc::bearer::resolve(&state, &accounts, raw).await {
            super::oidc::bearer::BearerOutcome::Authenticated { person, kind } => {
                if let Ok(v) = HeaderValue::from_str(&person) {
                    req.headers_mut().insert(LOCAL_PERSON_HEADER, v);
                    req.headers_mut()
                        .insert(LOCAL_AUTH_KIND_HEADER, HeaderValue::from_static(kind));
                    resolved = true;
                }
            }
            super::oidc::bearer::BearerOutcome::MissingScope(required) => {
                let meta_url = resource_metadata_url(&state, &headers);
                let challenge = scm_auth::www_authenticate_bearer(
                    &meta_url,
                    Some("insufficient_scope"),
                    Some(&required),
                );
                let mut resp = (
                    StatusCode::FORBIDDEN,
                    axum::Json(json!({
                        "error": crate::errors::code::FORBIDDEN,
                        "detail": format!("missing required scope: {required}")
                    })),
                )
                    .into_response();
                if let Ok(val) = HeaderValue::from_str(&challenge) {
                    resp.headers_mut().insert(header::WWW_AUTHENTICATE, val);
                }
                return resp;
            }
            super::oidc::bearer::BearerOutcome::Disabled => {
                return (
                    StatusCode::FORBIDDEN,
                    axum::Json(json!({
                        "error": crate::errors::code::FORBIDDEN,
                        "detail": "account is disabled"
                    })),
                )
                    .into_response();
            }
            super::oidc::bearer::BearerOutcome::Ignored
            | super::oidc::bearer::BearerOutcome::Rejected => {}
        }
    }
    // The verified token wins: with one present the cookie is not looked at (FR-NEW-011).
    if !token_present
        && origin_allows(&state, &req)
        && let Some(accounts) = Accounts::for_state(&state)
    {
        let mut found = None;
        for sid in cookie_values(&headers, COOKIE) {
            match accounts.session_user(&sid).await {
                Ok(Some(user)) => {
                    found = Some(Ok(user));
                    break;
                }
                Ok(None) => {}
                Err(e) => {
                    found = Some(Err(e));
                    break;
                }
            }
        }
        match found {
            Some(Ok(user)) => {
                if user.must_change && !user.via_sso && !exempt(&path) {
                    return if path.starts_with("/app/") {
                        redirect("/app/account")
                    } else {
                        (
                            StatusCode::FORBIDDEN,
                            axum::Json(json!({"error": crate::errors::code::FORBIDDEN, "detail": "change your password first"})),
                        )
                            .into_response()
                    };
                }
                // An SSO session is exempt: the IdP already authenticated the person, unless the
                // account has its own second factor, which the sign in then asked for.
                if state.identity.local().require_mfa()
                    && !user.via_sso
                    && !exempt(&path)
                    && !accounts.mfa_on(&user.email).await
                {
                    return if path.starts_with("/app/") {
                        redirect("/app/account")
                    } else {
                        (
                            StatusCode::FORBIDDEN,
                            axum::Json(json!({"error": crate::errors::code::FORBIDDEN, "detail": "enable two factor first"})),
                        )
                            .into_response()
                    };
                }
                if let Ok(v) = HeaderValue::from_str(&user.email) {
                    req.headers_mut().insert(LOCAL_PERSON_HEADER, v);
                    req.headers_mut()
                        .insert(LOCAL_AUTH_KIND_HEADER, HeaderValue::from_static("session"));
                    resolved = true;
                }
            }
            None => {}
            // Fails closed: the request goes on with no identity.
            Some(Err(e)) => tracing::warn!(error = %e.message, "a session could not be read"),
        }
    }
    let browser = crate::app_shell::wants_html(&headers);
    let mut response = next.run(req).await;
    if !resolved
        && !token_present
        && browser
        && response.status() == StatusCode::UNAUTHORIZED
        && path.starts_with("/app/")
        && !exempt(&path)
    {
        if !is_get {
            return redirect("/login");
        }
        let next_q: String = url::form_urlencoded::byte_serialize(target.as_bytes()).collect();
        return redirect(&format!("/login?next={next_q}"));
    }
    // SPEC-0146 FR-3: advertise RFC 9728 Protected Resource Metadata on 401 for MCP and REST.
    if state.config.auth.oidc.enabled
        && response.status() == StatusCode::UNAUTHORIZED
        && is_bearer_resource_path(&state, &path)
        && !response.headers().contains_key(header::WWW_AUTHENTICATE)
    {
        let meta_url = resource_metadata_url(&state, &headers);
        let err = token_present.then_some("invalid_token");
        let scopes = state.config.auth.oidc.required_scopes.join(" ");
        let scope = (!scopes.is_empty()).then_some(scopes.as_str());
        let challenge = scm_auth::www_authenticate_bearer(&meta_url, err, scope);
        if let Ok(val) = HeaderValue::from_str(&challenge) {
            response.headers_mut().insert(header::WWW_AUTHENTICATE, val);
        }
    }
    response
}
