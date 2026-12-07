//! The second factor forms of the account page (SPEC-0121 FR-NEW-001 to 003 and 008).
//!
//! Check order of every POST, the first failure is the only one reported: anti forgery token,
//! then the engine (lock, state, password, code). The secret is only in the answer of the
//! start; the recovery codes only in the answer of the confirmation.

use super::engine::{Accounts, MfaConfirmOutcome, MfaDisableOutcome, MfaStartOutcome, SessionUser};
use super::pages::{
    PageState, account_html, client_addr, field, hidden, internal, local_session, not_found,
    page_response, retry_after,
};
use crate::app_shell::{self, Viewer};
use crate::token_screen::{check_csrf, escape_html};
use axum::Router;
use axum::extract::{ConnectInfo, Form, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::post;
use serde::Deserialize;
use std::net::SocketAddr;

const LOCKED_TEXT: &str = "Too many attempts. Try again later.";
const CURRENT_TEXT: &str = "The current password is not correct.";
const BAD_CODE_TEXT: &str = "The code is not correct.";

pub(super) fn router(_s: PageState) -> Router<PageState> {
    Router::new()
        .route("/app/account/mfa/start", post(start))
        .route("/app/account/mfa/confirm", post(confirm))
        .route("/app/account/mfa/disable", post(disable))
        .route("/login/code", post(code_submit))
}

const PROOF_COOKIE: &str = "fsa_mfa";
const WRONG_CODE_TEXT: &str = "Wrong code.";

/// The code step of the sign in (SPEC-0121 FR-NEW-004): the proof rides in its own cookie.
pub(crate) fn code_page(
    state: &crate::state::AppState,
    token: &str,
    next: &str,
    proof: &str,
    alert: Option<String>,
) -> Response {
    let body = format!(
        "<form method=\"post\" action=\"/login/code\" class=\"col\">{}{}{}\
         <details><summary>Use a recovery code</summary>{}</details>\
         <button type=\"submit\" class=\"btn primary block\">Verify</button></form>",
        hidden("csrf_token", token),
        hidden("next", next),
        field(
            "Code",
            "code",
            "text",
            "",
            "inputmode=\"numeric\" autocomplete=\"one-time-code\" autofocus"
        ),
        field("Recovery code", "recovery", "text", "", "autocomplete=\"off\""),
    );
    let secure = if super::pages::secure(state) { "; Secure" } else { "" };
    let cookie = format!(
        "{PROOF_COOKIE}={proof}; Path=/login; HttpOnly; SameSite=Strict; Max-Age=300{secure}"
    );
    let status = if alert.is_some() { StatusCode::UNAUTHORIZED } else { StatusCode::OK };
    let mut r = page_response(status, app_shell::bare("Two factor", body, alert));
    if let Ok(v) = axum::http::HeaderValue::from_str(&cookie) {
        r.headers_mut().append(axum::http::header::SET_COOKIE, v);
    }
    r
}

#[derive(Deserialize)]
struct CodeForm {
    #[serde(default)]
    code: String,
    #[serde(default)]
    recovery: String,
    #[serde(default)]
    next: String,
    #[serde(default)]
    csrf_token: Option<String>,
}

async fn code_submit(
    State(s): State<PageState>,
    connect: Option<axum::Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Form(f): Form<CodeForm>,
) -> Response {
    use super::engine::CodeOutcome;
    use super::layer::cookie_values;
    use super::pages::{CSRF_COOKIE, LOCKED_TEXT, plausible, pre_session, pre_token_ok, redirect};
    if !pre_token_ok(&headers, f.csrf_token.as_deref()) {
        return crate::token_screen::forbidden_csrf();
    }
    let Some(acc) = Accounts::for_state(&s.app) else { return not_found() };
    let addr = client_addr(connect.map(|e| e.0), &headers);
    let csrf = cookie_values(&headers, CSRF_COOKIE).into_iter().find(|c| plausible(c));
    let proof = cookie_values(&headers, PROOF_COOKIE).into_iter().next();
    let (Some(csrf), Some(proof)) = (csrf, proof) else { return redirect("/login", &[]) };
    let presented = cookie_values(&headers, super::session::COOKIE).into_iter().next();
    let (token, _) = pre_session(&s.app, &headers);
    let next = super::url::safe_next(&f.next).unwrap_or_default();
    let spent = format!("{PROOF_COOKIE}=; Path=/login; HttpOnly; SameSite=Strict; Max-Age=0");
    match acc.verify_code(&proof, &csrf, &f.code, &f.recovery, presented.as_deref(), &addr).await {
        Ok(CodeOutcome::Ok(signed)) => {
            let to = if signed.must_change {
                "/app/account".to_string()
            } else if next.is_empty() {
                "/app/home".to_string()
            } else {
                next
            };
            redirect(&to, &[super::pages::session_cookie(&s.app, &signed.session_id), spent])
        }
        Ok(CodeOutcome::NoProof) => redirect("/login", &[spent]),
        Ok(CodeOutcome::Wrong) => {
            code_page(&s.app, &token, &next, &proof, Some(app_shell::alert(WRONG_CODE_TEXT)))
        }
        Ok(CodeOutcome::Locked(n)) => {
            let mut r =
                code_page(&s.app, &token, &next, &proof, Some(app_shell::alert(LOCKED_TEXT)));
            *r.status_mut() = StatusCode::TOO_MANY_REQUESTS;
            retry_after(r, n)
        }
        Err(e) => internal(&e),
    }
}

#[derive(Deserialize)]
struct MfaForm {
    #[serde(default)]
    current_password: String,
    #[serde(default)]
    code: String,
    #[serde(default)]
    csrf_token: Option<String>,
}

const CONFIRM_FORM: &str = "/app/account/mfa/confirm";

fn confirm_form(token: &str) -> String {
    format!(
        "<form method=\"post\" action=\"{CONFIRM_FORM}\">{}{}\
         <button type=\"submit\" class=\"btn primary\">Confirm</button></form>",
        hidden("csrf_token", token),
        field(
            "Code",
            "code",
            "text",
            "",
            "autocomplete=\"one-time-code\" inputmode=\"numeric\" required"
        ),
    )
}

fn card(inner: &str) -> String {
    format!(
        "<div class=\"card\"><div class=\"card-b col\"><h2>Two factor authentication</h2>{inner}</div></div>"
    )
}

/// The section of the account page; `extra` is what an answer shows once.
pub(super) fn section(token: &str, on: bool, extra: &str) -> String {
    let pw = field(
        "Current password",
        "current_password",
        "password",
        "",
        "autocomplete=\"current-password\" required",
    );
    let body = if on {
        format!(
            "{extra}<p class=\"muted\">Two factor is on.</p>\
             <form method=\"post\" action=\"/app/account/mfa/disable\">{}{pw}{}\
             <button type=\"submit\" class=\"btn\">Disable</button></form>",
            hidden("csrf_token", token),
            field(
                "Code or recovery code",
                "code",
                "text",
                "",
                "autocomplete=\"one-time-code\" required"
            ),
        )
    } else if !extra.is_empty() {
        extra.to_string()
    } else {
        format!(
            "<form method=\"post\" action=\"/app/account/mfa/start\">{}{pw}\
             <button type=\"submit\" class=\"btn primary\">Set up</button></form>",
            hidden("csrf_token", token),
        )
    };
    card(&body)
}

fn groups(secret: &str) -> String {
    secret
        .as_bytes()
        .chunks(4)
        .map(|c| String::from_utf8_lossy(c).into_owned())
        .collect::<Vec<_>>()
        .join(" ")
}

struct Ctx {
    user: SessionUser,
    acc: Accounts,
    addr: String,
}

async fn gate(
    s: &PageState,
    connect: Option<axum::Extension<ConnectInfo<SocketAddr>>>,
    headers: &HeaderMap,
    token: Option<&str>,
) -> Result<Ctx, Box<Response>> {
    let (user, source) = local_session(s, headers).await?;
    if let Some(refusal) = check_csrf(&s.csrf, source, &user.email, token) {
        return Err(Box::new(refusal));
    }
    let Some(acc) = Accounts::for_state(&s.app) else { return Err(Box::new(not_found())) };
    let addr = client_addr(connect.map(|e| e.0), headers);
    Ok(Ctx { user, acc, addr })
}

/// The account page again with a status, an alert and what is shown once.
async fn render(
    s: &PageState,
    c: &Ctx,
    status: StatusCode,
    alert: String,
    extra: &str,
) -> Response {
    let viewer = Viewer::load(&s.app, &c.user.email).await;
    let token = s.csrf.issue(&c.user.email);
    let on = c.acc.mfa_on(&c.user.email).await;
    let alert = if alert.is_empty() { None } else { Some(alert) };
    let html =
        account_html(&viewer, &token, alert, c.user.must_change, &section(&token, on, extra));
    page_response(status, html)
}

async fn start(
    State(s): State<PageState>,
    connect: Option<axum::Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Form(f): Form<MfaForm>,
) -> Response {
    let c = match gate(&s, connect, &headers, f.csrf_token.as_deref()).await {
        Ok(c) => c,
        Err(r) => return *r,
    };
    let bad = |t: &str| app_shell::alert(t);
    match c.acc.mfa_start(&c.user, &f.current_password, &c.addr).await {
        Ok(MfaStartOutcome::Started { secret, qr, .. }) => {
            let token = s.csrf.issue(&c.user.email);
            let shown = groups(&secret);
            let extra = format!(
                "<img alt=\"QR code\" src=\"data:image/png;base64,{qr}\">\
                 <p>Secret</p><code data-secret=\"{}\">{}</code>{}",
                escape_html(&shown),
                escape_html(&shown),
                confirm_form(&s.csrf.issue(&c.user.email)),
            );
            let viewer = Viewer::load(&s.app, &c.user.email).await;
            let html = account_html(
                &viewer,
                &token,
                None,
                c.user.must_change,
                &section(&token, false, &extra),
            );
            page_response(StatusCode::OK, html)
        }
        Ok(MfaStartOutcome::AlreadyOn) => {
            render(&s, &c, StatusCode::CONFLICT, bad("Two factor is already on."), "").await
        }
        Ok(MfaStartOutcome::WrongPassword) => {
            render(&s, &c, StatusCode::FORBIDDEN, bad(CURRENT_TEXT), "").await
        }
        Ok(MfaStartOutcome::NoKey) => {
            render(&s, &c, StatusCode::CONFLICT, bad("Two factor needs a key file."), "").await
        }
        Ok(MfaStartOutcome::Locked(n)) => retry_after(
            render(&s, &c, StatusCode::TOO_MANY_REQUESTS, bad(LOCKED_TEXT), "").await,
            n,
        ),
        Err(e) => internal(&e),
    }
}

async fn confirm(
    State(s): State<PageState>,
    connect: Option<axum::Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Form(f): Form<MfaForm>,
) -> Response {
    let c = match gate(&s, connect, &headers, f.csrf_token.as_deref()).await {
        Ok(c) => c,
        Err(r) => return *r,
    };
    let bad = |t: &str| app_shell::alert(t);
    match c.acc.mfa_confirm(&c.user, &f.code, &c.addr).await {
        Ok(MfaConfirmOutcome::On { codes }) => {
            let list: String = codes
                .iter()
                .map(|k| format!("<li><code data-recovery>{}</code></li>", escape_html(k)))
                .collect();
            let extra =
                format!("<p>Two factor is on. Recovery codes (shown once):</p><ul>{list}</ul>");
            render(&s, &c, StatusCode::OK, String::new(), &extra).await
        }
        Ok(MfaConfirmOutcome::NoPending) => {
            render(&s, &c, StatusCode::CONFLICT, bad("No setup in progress."), "").await
        }
        Ok(MfaConfirmOutcome::WrongCode) => {
            // The Confirm form again, never the secret.
            let token = s.csrf.issue(&c.user.email);
            let viewer = Viewer::load(&s.app, &c.user.email).await;
            let html = account_html(
                &viewer,
                &token,
                Some(bad(BAD_CODE_TEXT)),
                c.user.must_change,
                &section(&token, false, &confirm_form(&s.csrf.issue(&c.user.email))),
            );
            page_response(StatusCode::BAD_REQUEST, html)
        }
        Ok(MfaConfirmOutcome::Locked(n)) => retry_after(
            render(&s, &c, StatusCode::TOO_MANY_REQUESTS, bad(LOCKED_TEXT), "").await,
            n,
        ),
        Err(e) => internal(&e),
    }
}

async fn disable(
    State(s): State<PageState>,
    connect: Option<axum::Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Form(f): Form<MfaForm>,
) -> Response {
    let c = match gate(&s, connect, &headers, f.csrf_token.as_deref()).await {
        Ok(c) => c,
        Err(r) => return *r,
    };
    let bad = |t: &str| app_shell::alert(t);
    match c.acc.mfa_disable(&c.user, &f.current_password, &f.code, &c.addr).await {
        Ok(MfaDisableOutcome::Off) => {
            render(&s, &c, StatusCode::OK, app_shell::notice("Two factor is off."), "").await
        }
        Ok(MfaDisableOutcome::NotOn) => {
            render(&s, &c, StatusCode::CONFLICT, bad("Two factor is off."), "").await
        }
        Ok(MfaDisableOutcome::Required) => {
            render(&s, &c, StatusCode::CONFLICT, bad("Two factor is required."), "").await
        }
        Ok(MfaDisableOutcome::WrongPassword) => {
            render(&s, &c, StatusCode::FORBIDDEN, bad(CURRENT_TEXT), "").await
        }
        Ok(MfaDisableOutcome::WrongCode) => {
            render(&s, &c, StatusCode::FORBIDDEN, bad(BAD_CODE_TEXT), "").await
        }
        Ok(MfaDisableOutcome::Locked(n)) => retry_after(
            render(&s, &c, StatusCode::TOO_MANY_REQUESTS, bad(LOCKED_TEXT), "").await,
            n,
        ),
        Err(e) => internal(&e),
    }
}
