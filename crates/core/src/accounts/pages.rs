//! The pages of the local accounts: setup, login, sign out, the menu page and the account page
//! (SPEC-0120 section 14.4). The users screen is in `pages_users.rs`.

use super::engine::{
    Accounts, ChangeOutcome, ChangeRequest, LoginOutcome, SessionUser, SetupOutcome, SetupRequest,
};
use super::layer::{cookie_values, local_person};
use super::session::{self, COOKIE};
use super::{password, url as next_url};
use crate::app_shell::{self, Page, Screen, Viewer};
use crate::errors::{ToolError, code};
use crate::state::AppState;
use crate::token_screen::{
    CsrfStore, IdentitySource, check_csrf, escape_html, forbidden_csrf, resolve_person,
};
use axum::extract::{ConnectInfo, Form, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

/// The cookie of the double submit token of the pages with no person yet.
pub(crate) const CSRF_COOKIE: &str = "fsa_csrf";
pub(super) const LOCKED_TEXT: &str = "Too many attempts. Try again later.";
pub(crate) const WRONG_TEXT: &str = "Wrong email or password.";
const SETUP_CODE_TEXT: &str = "The setup code is not correct.";
const CURRENT_TEXT: &str = "The current password is not correct.";
pub(crate) const CHANGED_TEXT: &str = "Your password was changed. Other sessions were closed.";

#[derive(Clone)]
pub(crate) struct PageState {
    pub(crate) app: Arc<AppState>,
    pub(crate) csrf: Arc<CsrfStore>,
}

pub fn router(state: Arc<AppState>) -> Router {
    let s = PageState { app: state, csrf: Arc::new(CsrfStore::default()) };
    Router::new()
        .route("/", get(root))
        .route("/setup", get(setup_page).post(setup_submit))
        .route("/login", get(login_page).post(login_submit))
        .route("/logout", post(logout))
        .route("/app/account", get(account_page).post(account_submit))
        .merge(super::pages_users::router(s.clone()))
        .merge(super::pages_mfa::router(s.clone()))
        .merge(super::pages_pat::router(s.clone()))
        .merge(super::oidc::router(s.clone()))
        .with_state(s)
}

// ── shared helpers ───────────────────────────────────────────────────────────

pub(crate) fn secure(state: &AppState) -> bool {
    state.config.server.public_base_url.trim().to_ascii_lowercase().starts_with("https://")
}

/// The address a lock counts: the peer of the connection, or, behind a proxy on the same
/// machine, the last `X-Forwarded-For` entry when it is an IP address (FR-NEW-006).
pub(crate) fn client_addr(connect: Option<ConnectInfo<SocketAddr>>, headers: &HeaderMap) -> String {
    let peer = connect.map(|c| c.0.ip());
    // No connection information only happens when the router is driven directly (tests).
    let behind_proxy = peer.is_none_or(|ip| ip.is_loopback());
    if behind_proxy
        && let Some(last) = headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.rsplit(',').next())
            .and_then(|v| v.trim().parse::<IpAddr>().ok())
    {
        return last.to_string();
    }
    peer.map_or_else(|| "unknown".to_string(), |ip| ip.to_string())
}

pub(crate) fn page_response(status: StatusCode, html: String) -> Response {
    let mut r = app_shell::html(status, html);
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

pub(crate) fn not_found() -> Response {
    page_response(
        StatusCode::NOT_FOUND,
        app_shell::bare("Not found", "<p class=\"muted\">Not found</p>".to_string(), None),
    )
}

pub(super) fn unauthenticated(err: &ToolError) -> Response {
    (StatusCode::UNAUTHORIZED, Json(json!({"error": err.code, "detail": err.message})))
        .into_response()
}

fn with_cookies(mut r: Response, lines: &[String]) -> Response {
    for l in lines {
        if let Ok(v) = HeaderValue::from_str(l) {
            r.headers_mut().append(header::SET_COOKIE, v);
        }
    }
    r
}

pub(crate) fn redirect(to: &str, cookies: &[String]) -> Response {
    let mut r = (StatusCode::SEE_OTHER, [(header::LOCATION, to.to_string())]).into_response();
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    with_cookies(r, cookies)
}

pub(crate) fn session_cookie(state: &AppState, id: &str) -> String {
    let s = if secure(state) { "; Secure" } else { "" };
    format!(
        "{COOKIE}={id}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}{s}",
        session::ABSOLUTE_SECONDS
    )
}

pub(super) fn clear_session_cookie(state: &AppState) -> String {
    let s = if secure(state) { "; Secure" } else { "" };
    format!("{COOKIE}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0{s}")
}

// ── the double submit token of the pages with no person (DEC-004) ───────────

fn pre_token(cookie: &str) -> String {
    hex::encode(Sha256::digest(format!("fsa-csrf\0{cookie}").as_bytes()))
}

pub(crate) fn plausible(cookie: &str) -> bool {
    cookie.len() == 43
        && cookie.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The token of a form shown to a visitor, and the cookie line that must be set when the
/// browser has none yet.
pub(crate) fn pre_session(state: &AppState, headers: &HeaderMap) -> (String, Option<String>) {
    if let Some(c) = cookie_values(headers, CSRF_COOKIE).into_iter().find(|c| plausible(c)) {
        return (pre_token(&c), None);
    }
    let fresh = session::new_id();
    let s = if secure(state) { "; Secure" } else { "" };
    let line = format!("{CSRF_COOKIE}={fresh}; Path=/; HttpOnly; SameSite=Strict; Max-Age=3600{s}");
    (pre_token(&fresh), Some(line))
}

pub(super) fn pre_token_ok(headers: &HeaderMap, token: Option<&str>) -> bool {
    let Some(token) = token else { return false };
    cookie_values(headers, CSRF_COOKIE)
        .iter()
        .filter(|c| plausible(c))
        .any(|c| password::ct_eq(pre_token(c).as_bytes(), token.as_bytes()))
}

pub(super) fn field(label: &str, name: &str, kind: &str, value: &str, extra: &str) -> String {
    format!(
        "<div class=\"field\"><label for=\"{name}\">{label}</label>\
         <input class=\"input\" id=\"{name}\" name=\"{name}\" type=\"{kind}\" value=\"{}\" {extra}></div>",
        escape_html(value)
    )
}

pub(super) fn hidden(name: &str, value: &str) -> String {
    format!("<input type=\"hidden\" name=\"{name}\" value=\"{}\">", escape_html(value))
}

// ── setup ────────────────────────────────────────────────────────────────────

async fn setup_is_open(state: &Arc<AppState>) -> bool {
    let Some(acc) = Accounts::for_state(state) else { return false };
    acc.setup_allowed
        && state.identity.local().setup_open()
        && !acc.has_admin().await.unwrap_or(true)
}

fn setup_html(token: &str, email: &str, alert: Option<String>) -> String {
    let body = format!(
        "<form method=\"post\" action=\"/setup\" class=\"col\">{}{}{}{}{}\
         <button type=\"submit\" class=\"btn primary block\">Create administrator</button></form>",
        hidden("csrf_token", token),
        field("Setup code", "setup_code", "text", "", "autocomplete=\"off\" required"),
        field("Email", "email", "email", email, "autocomplete=\"username\" required"),
        field("Password", "password", "password", "", "autocomplete=\"new-password\" required"),
        field(
            "Confirm password",
            "confirm_password",
            "password",
            "",
            "autocomplete=\"new-password\" required"
        ),
    );
    app_shell::bare("Set up FSA", body, alert)
}

async fn root(State(s): State<PageState>, headers: HeaderMap) -> Response {
    if resolve_person(&s.app.identity, &headers).is_ok() {
        return redirect("/app/home", &[]);
    }
    if setup_is_open(&s.app).await {
        let (token, cookie) = pre_session(&s.app, &headers);
        return with_cookies(
            page_response(StatusCode::OK, setup_html(&token, "", None)),
            cookie.as_slice(),
        );
    }
    redirect("/login", &[])
}

async fn setup_page(State(s): State<PageState>, headers: HeaderMap) -> Response {
    if !setup_is_open(&s.app).await {
        return not_found();
    }
    let (token, cookie) = pre_session(&s.app, &headers);
    with_cookies(page_response(StatusCode::OK, setup_html(&token, "", None)), cookie.as_slice())
}

#[derive(Deserialize)]
struct SetupForm {
    #[serde(default)]
    setup_code: String,
    #[serde(default)]
    email: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    confirm_password: String,
    #[serde(default)]
    csrf_token: Option<String>,
}

async fn setup_submit(
    State(s): State<PageState>,
    connect: Option<axum::Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Form(f): Form<SetupForm>,
) -> Response {
    if !pre_token_ok(&headers, f.csrf_token.as_deref()) {
        return forbidden_csrf();
    }
    let Some(acc) = Accounts::for_state(&s.app) else { return not_found() };
    let addr = client_addr(connect.map(|e| e.0), &headers);
    let req = SetupRequest {
        code: &f.setup_code,
        email: &f.email,
        password: &f.password,
        confirm: &f.confirm_password,
    };
    let (token, _) = pre_session(&s.app, &headers);
    let again = |status: StatusCode, text: &str| {
        let alert = Some(app_shell::alert(text));
        page_response(status, setup_html(&token, &f.email, alert))
    };
    match acc.setup(&req, &addr).await {
        Ok(SetupOutcome::Created { session_id, .. }) => {
            redirect("/app/home", &[session_cookie(&s.app, &session_id)])
        }
        Ok(SetupOutcome::Closed) => not_found(),
        Ok(SetupOutcome::Locked(n)) => {
            retry_after(again(StatusCode::TOO_MANY_REQUESTS, LOCKED_TEXT), n)
        }
        Ok(SetupOutcome::BadCode) => again(StatusCode::FORBIDDEN, SETUP_CODE_TEXT),
        Ok(SetupOutcome::Invalid(text)) => again(StatusCode::BAD_REQUEST, text),
        Err(e) => internal(&e),
    }
}

pub(super) fn retry_after(mut r: Response, seconds: i64) -> Response {
    if let Ok(v) = HeaderValue::from_str(&seconds.max(1).to_string()) {
        r.headers_mut().insert(header::RETRY_AFTER, v);
    }
    r
}

pub(crate) fn internal(e: &ToolError) -> Response {
    tracing::warn!(error = %e.message, "an accounts page failed");
    page_response(
        StatusCode::INTERNAL_SERVER_ERROR,
        app_shell::bare("Error", String::new(), Some(app_shell::alert("Something went wrong."))),
    )
}

// ── login and sign out ───────────────────────────────────────────────────────

fn oidc_sso_enabled(app: &AppState) -> bool {
    app.config.auth.oidc.enabled && !app.config.auth.oidc.client_id.trim().is_empty()
}

fn oidc_start_url(next: &str) -> String {
    if next.is_empty() {
        "/auth/oidc/start".to_string()
    } else {
        let enc: String = url::form_urlencoded::byte_serialize(next.as_bytes()).collect();
        format!("/auth/oidc/start?next={enc}")
    }
}

fn wants_local(q: &LoginQuery) -> bool {
    q.local.as_deref().is_some_and(|v| {
        let trimmed = v.trim();
        trimmed == "1" || trimmed.eq_ignore_ascii_case("true")
    })
}

fn login_html(token: &str, email: &str, next: &str, alert: Option<String>, sso: bool) -> String {
    let mut body = format!(
        "<form method=\"post\" action=\"/login\" class=\"col\">{}{}{}{}\
         <button type=\"submit\" class=\"btn primary block\">Sign in</button></form>",
        hidden("csrf_token", token),
        hidden("next", next),
        field("Email", "email", "email", email, "autocomplete=\"username\" required"),
        field("Password", "password", "password", "", "autocomplete=\"current-password\" required"),
    );
    if sso {
        // A plain link: the start route needs no form, and `next` is judged again there.
        let start = oidc_start_url(next);
        body.push_str(&format!(
            "<p class=\"muted center\">or</p>\
             <a class=\"btn block\" id=\"oidc-signin\" href=\"{start}\">\
             Sign in with SSO</a>"
        ));
    }
    app_shell::bare("Sign in", body, alert)
}

#[derive(Deserialize)]
struct LoginQuery {
    #[serde(default)]
    next: String,
    #[serde(default)]
    local: Option<String>,
}

async fn login_page(
    State(s): State<PageState>,
    headers: HeaderMap,
    axum::extract::Query(q): axum::extract::Query<LoginQuery>,
) -> Response {
    if local_person(&headers).is_some() {
        return redirect("/app/home", &[]);
    }
    let next = next_url::safe_next(&q.next).unwrap_or_default();
    if oidc_sso_enabled(&s.app) && !wants_local(&q) {
        return redirect(&oidc_start_url(&next), &[]);
    }
    let (token, cookie) = pre_session(&s.app, &headers);
    with_cookies(
        page_response(
            StatusCode::OK,
            login_html(&token, "", &next, None, oidc_sso_enabled(&s.app)),
        ),
        cookie.as_slice(),
    )
}

#[derive(Deserialize)]
struct LoginForm {
    #[serde(default)]
    email: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    next: String,
    #[serde(default)]
    csrf_token: Option<String>,
}

async fn login_submit(
    State(s): State<PageState>,
    connect: Option<axum::Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Form(f): Form<LoginForm>,
) -> Response {
    if !pre_token_ok(&headers, f.csrf_token.as_deref()) {
        return forbidden_csrf();
    }
    let Some(acc) = Accounts::for_state(&s.app) else { return not_found() };
    let addr = client_addr(connect.map(|e| e.0), &headers);
    let presented = cookie_values(&headers, COOKIE).into_iter().next();
    let (token, _) = pre_session(&s.app, &headers);
    let next = next_url::safe_next(&f.next).unwrap_or_default();
    let again = |status: StatusCode, text: &str| {
        page_response(
            status,
            login_html(
                &token,
                &f.email,
                &next,
                Some(app_shell::alert(text)),
                oidc_sso_enabled(&s.app),
            ),
        )
    };
    match acc.login(&f.email, &f.password, presented.as_deref(), &addr).await {
        Ok(LoginOutcome::Ok(signed)) => {
            let to = if signed.must_change {
                "/app/account".to_string()
            } else if next.is_empty() {
                "/app/home".to_string()
            } else {
                next
            };
            redirect(&to, &[session_cookie(&s.app, &signed.session_id)])
        }
        Ok(LoginOutcome::NeedCode(key)) => {
            let csrf = cookie_values(&headers, CSRF_COOKIE).into_iter().find(|c| plausible(c));
            let Some(csrf) = csrf else { return again(StatusCode::UNAUTHORIZED, WRONG_TEXT) };
            match acc.issue_proof(&key, &csrf).await {
                Ok(proof) => super::pages_mfa::code_page(&s.app, &token, &next, &proof, None),
                Err(e) => internal(&e),
            }
        }
        Ok(LoginOutcome::Wrong) => again(StatusCode::UNAUTHORIZED, WRONG_TEXT),
        Ok(LoginOutcome::Locked(n)) => {
            retry_after(again(StatusCode::TOO_MANY_REQUESTS, LOCKED_TEXT), n)
        }
        Err(e) => internal(&e),
    }
}

#[derive(Deserialize)]
struct LogoutForm {
    #[serde(default)]
    csrf_token: Option<String>,
}

async fn logout(
    State(s): State<PageState>,
    headers: HeaderMap,
    Form(f): Form<LogoutForm>,
) -> Response {
    let cleared = [clear_session_cookie(&s.app)];
    let Some(acc) = Accounts::for_state(&s.app) else { return redirect("/login", &cleared) };
    let sessions = cookie_values(&headers, COOKIE);
    let mut live = None;
    for sid in &sessions {
        if let Ok(Some(u)) = acc.session_user(sid).await {
            live = Some((sid.clone(), u));
            break;
        }
    }
    // With no live session there is nothing to forge: signing out twice is not an error.
    let Some((sid, user)) = live else {
        for sid in &sessions {
            let _ = acc.logout(sid).await;
        }
        return redirect("/login", &cleared);
    };
    let expected = s.app.identity.local().logout_token(&user.email);
    let ok =
        f.csrf_token.as_deref().is_some_and(|t| password::ct_eq(expected.as_bytes(), t.as_bytes()));
    if !ok {
        return forbidden_csrf();
    }
    let _ = acc.logout(&sid).await;
    redirect("/login", &cleared)
}

// ── the menu and the account page ───────────────────────────────────────────

fn needs_login(e: &ToolError) -> Response {
    unauthenticated(e)
}

/// The person of a request that comes from a local session, with the session itself.
pub(super) async fn local_session(
    s: &PageState,
    headers: &HeaderMap,
) -> Result<(SessionUser, IdentitySource), Box<Response>> {
    let (person, source) =
        resolve_person(&s.app.identity, headers).map_err(|e| Box::new(needs_login(&e)))?;
    let no_account = || {
        (
            StatusCode::FORBIDDEN,
            Json(json!({"error": code::FORBIDDEN, "detail": "no local account"})),
        )
            .into_response()
    };
    if source != IdentitySource::Cookie || local_person(headers).is_none() {
        return Err(Box::new(no_account()));
    }
    let Some(acc) = Accounts::for_state(&s.app) else { return Err(Box::new(no_account())) };
    for sid in cookie_values(headers, COOKIE) {
        if let Ok(Some(u)) = acc.session_user(&sid).await
            && u.email == person
        {
            return Ok((u, source));
        }
    }
    Err(Box::new(no_account()))
}

pub(super) fn account_html(
    viewer: &Viewer,
    token: &str,
    alert: Option<String>,
    pending: bool,
    mfa: &str,
) -> String {
    let notice = if pending {
        "<p class=\"muted\">You signed in with a one time password: choose a new password to go on.</p>"
    } else {
        ""
    };
    let body = format!(
        "{notice}<div class=\"card\" id=\"account-password\"><form method=\"post\" action=\"/app/account\">\
         <div class=\"card-b col\">{}{}{}{}</div>\
         <div class=\"card-f\"><button type=\"submit\" class=\"btn primary\">Change password</button></div>\
         </form></div><div id=\"account-mfa\">{mfa}</div>",
        hidden("csrf_token", token),
        field(
            "Current password",
            "current_password",
            "password",
            "",
            "autocomplete=\"current-password\" required"
        ),
        field(
            "New password",
            "new_password",
            "password",
            "",
            "autocomplete=\"new-password\" required"
        ),
        field(
            "Confirm new password",
            "confirm_password",
            "password",
            "",
            "autocomplete=\"new-password\" required"
        ),
    );
    app_shell::page(viewer, Page { screen: Screen::Account, title: "Account", body, alert })
}

async fn account_page(State(s): State<PageState>, headers: HeaderMap) -> Response {
    let (user, _) = match local_session(&s, &headers).await {
        Ok(x) => x,
        Err(r) => return *r,
    };
    let viewer = Viewer::load(&s.app, &user.email).await;
    let token = s.csrf.issue(&user.email);
    let on = match Accounts::for_state(&s.app) {
        Some(acc) => acc.mfa_on(&user.email).await,
        None => false,
    };
    let mfa = super::pages_mfa::section(&token, on, "");
    page_response(StatusCode::OK, account_html(&viewer, &token, None, user.must_change, &mfa))
}

#[derive(Deserialize)]
struct AccountForm {
    #[serde(default)]
    current_password: String,
    #[serde(default)]
    new_password: String,
    #[serde(default)]
    confirm_password: String,
    #[serde(default)]
    csrf_token: Option<String>,
}

async fn account_submit(
    State(s): State<PageState>,
    connect: Option<axum::Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Form(f): Form<AccountForm>,
) -> Response {
    let (user, source) = match local_session(&s, &headers).await {
        Ok(x) => x,
        Err(r) => return *r,
    };
    if let Some(refusal) = check_csrf(&s.csrf, source, &user.email, f.csrf_token.as_deref()) {
        return refusal;
    }
    let Some(acc) = Accounts::for_state(&s.app) else { return not_found() };
    let addr = client_addr(connect.map(|e| e.0), &headers);
    let req = ChangeRequest {
        user: &user,
        current: &f.current_password,
        new: &f.new_password,
        confirm: &f.confirm_password,
    };
    let outcome = acc.change_password(&req, &addr).await;
    let viewer = Viewer::load(&s.app, &user.email).await;
    let token = s.csrf.issue(&user.email);
    let mfa_on = acc.mfa_on(&user.email).await;
    let show = |status: StatusCode, alert: String, pending: bool| {
        let mfa = super::pages_mfa::section(&token, mfa_on, "");
        page_response(status, account_html(&viewer, &token, Some(alert), pending, &mfa))
    };
    match outcome {
        Ok(ChangeOutcome::Changed) => show(StatusCode::OK, app_shell::notice(CHANGED_TEXT), false),
        Ok(ChangeOutcome::WrongCurrent) => {
            show(StatusCode::FORBIDDEN, app_shell::alert(CURRENT_TEXT), user.must_change)
        }
        Ok(ChangeOutcome::Locked(n)) => retry_after(
            show(StatusCode::TOO_MANY_REQUESTS, app_shell::alert(LOCKED_TEXT), user.must_change),
            n,
        ),
        Ok(ChangeOutcome::Invalid(text)) => {
            show(StatusCode::BAD_REQUEST, app_shell::alert(text), user.must_change)
        }
        Err(e) => internal(&e),
    }
}
