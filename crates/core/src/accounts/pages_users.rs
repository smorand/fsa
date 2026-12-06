//! The users screen of the administrators (SPEC-0120 FR-NEW-014 to 018).
//!
//! Check order of every POST, the first failure is the only one reported: anti forgery token,
//! caller is a platform administrator, then the engine (email, existence, last administrator).

use super::engine::{Accounts, UserView};
use super::pages::{
    PageState, hidden, internal, not_found, page_response, redirect, unauthenticated,
};
use crate::app_shell::{self, Page, Screen, Viewer};
use crate::errors::{ToolError, code};
use crate::token_screen::{check_csrf, escape_html, resolve_person};
use axum::extract::{Form, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;

const ONLY_ADMIN: &str = "only a platform administrator can manage users";

pub(super) fn router(_s: PageState) -> Router<PageState> {
    Router::new()
        .route("/app/users", get(users_page))
        .route("/app/users/create", post(create))
        .route("/app/users/disable", post(|s, h, f| change(s, h, f, Action::Disable)))
        .route("/app/users/enable", post(|s, h, f| change(s, h, f, Action::Enable)))
        .route("/app/users/make-admin", post(|s, h, f| change(s, h, f, Action::MakeAdmin)))
        .route("/app/users/remove-admin", post(|s, h, f| change(s, h, f, Action::RemoveAdmin)))
        .route("/app/users/reset", post(reset))
        .route("/app/users/reset-mfa", post(reset_mfa))
}

#[derive(Clone, Copy)]
enum Action {
    Disable,
    Enable,
    MakeAdmin,
    RemoveAdmin,
}

#[derive(Deserialize)]
struct UsersForm {
    #[serde(default)]
    email: String,
    #[serde(default)]
    is_admin: Option<String>,
    #[serde(default)]
    csrf_token: Option<String>,
}

fn row_form(action: &str, label: &str, tip: &str, email: &str, token: &str) -> String {
    format!(
        "<form method=\"post\" action=\"/app/users/{action}\" style=\"display:inline\">{}{}\
         <button type=\"submit\" class=\"btn\" {}>{label}</button></form> ",
        hidden("csrf_token", token),
        hidden("email", email),
        app_shell::data_tip(tip)
    )
}

fn users_html(viewer: &Viewer, users: &[UserView], token: &str, alert: Option<String>) -> String {
    let mut rows = String::new();
    for u in users {
        let mut buttons = if u.disabled {
            row_form("enable", "Enable", "Let this user sign in again", &u.email, token)
        } else {
            row_form(
                "disable",
                "Disable",
                "Block this user from signing in; the data is kept",
                &u.email,
                token,
            )
        };
        buttons.push_str(&if u.is_admin {
            row_form(
                "remove-admin",
                "Remove administrator",
                "Take the platform administrator role away from this user",
                &u.email,
                token,
            )
        } else {
            row_form(
                "make-admin",
                "Make administrator",
                "Give this user the platform administrator role",
                &u.email,
                token,
            )
        });
        buttons.push_str(&row_form(
            "reset",
            "Reset password",
            "Set a new one time password, shown once; the user must change it",
            &u.email,
            token,
        ));
        buttons.push_str(&row_form(
            "reset-mfa",
            "Reset two factor",
            "Remove the two factor setup so the user can enroll again",
            &u.email,
            token,
        ));
        rows.push_str(&format!(
            "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{buttons}</td></tr>",
            escape_html(&u.email),
            if u.is_admin { "Administrator" } else { "User" },
            if u.disabled { "Disabled" } else { "Active" },
            if u.must_change { "Yes" } else { "No" },
            if u.mfa { "On" } else { "Off" },
            escape_html(u.created_at.get(..10).unwrap_or(&u.created_at)),
        ));
    }
    let form = format!(
        "<form method=\"post\" action=\"/app/users/create\" class=\"col\">{}\
         <div class=\"field\"><label for=\"email\">Email</label>\
         <input class=\"input\" id=\"email\" name=\"email\" type=\"text\" required>\
         <span class=\"muted\">The sign in name. A one time password is shown once after creation.</span></div>\
         <label class=\"check\"><input type=\"checkbox\" name=\"is_admin\"> Administrator</label>\
         <div><button type=\"submit\" class=\"btn primary\" {}>Create user</button></div></form>",
        hidden("csrf_token", token),
        app_shell::data_tip("Create the account; a one time password is shown once"),
    );
    let body = format!(
        "<div class=\"card\"><div class=\"card-h row\"><h2>Users</h2>{}</div>\
         <div class=\"card-b\"><div class=\"table-wrap\"><table class=\"table\"><thead><tr><th>Email</th><th>Role</th>\
         <th>State</th><th>Password change pending</th><th>Two factor</th><th>Created</th><th></th></tr></thead>\
         <tbody>{rows}</tbody></table></div></div></div>{}",
        app_shell::modal_trigger(
            "m-new-user",
            &format!("{} New user", app_shell::icon("user-plus")),
            "btn primary",
            "Create a user"
        ),
        app_shell::modal_box("m-new-user", "New user", &form),
    );
    app_shell::page(viewer, Page { screen: Screen::Users, title: "Users", body, alert })
}

/// The refusal of a caller who is not an administrator: a page for a browser, JSON otherwise.
async fn forbidden(s: &PageState, person: &str, headers: &HeaderMap) -> Response {
    if app_shell::wants_html(headers) {
        let v = Viewer::load(&s.app, person).await;
        let page = Page {
            screen: Screen::Users,
            title: "Users",
            body: String::new(),
            alert: Some(app_shell::alert(ONLY_ADMIN)),
        };
        return page_response(StatusCode::FORBIDDEN, app_shell::page(&v, page));
    }
    (StatusCode::FORBIDDEN, Json(json!({"error": code::FORBIDDEN, "detail": ONLY_ADMIN})))
        .into_response()
}

/// A failed action, shown with the status of its requirement.
async fn refused(s: &PageState, person: &str, e: &ToolError) -> Response {
    let status = if e.code == code::INVALID_ARGUMENT {
        StatusCode::BAD_REQUEST
    } else if e.code == code::NOT_FOUND {
        StatusCode::NOT_FOUND
    } else if e.code == code::NO_CLOBBER {
        StatusCode::CONFLICT
    } else {
        return internal(e);
    };
    show(s, person, status, Some(app_shell::alert(&e.message))).await
}

async fn show(s: &PageState, person: &str, status: StatusCode, alert: Option<String>) -> Response {
    let Some(acc) = Accounts::for_state(&s.app) else { return not_found() };
    let users = match acc.list_users().await {
        Ok(u) => u,
        Err(e) => return internal(&e),
    };
    let v = Viewer::load(&s.app, person).await;
    let token = s.csrf.issue(person);
    page_response(status, users_html(&v, &users, &token, alert))
}

async fn users_page(State(s): State<PageState>, headers: HeaderMap) -> Response {
    let (person, _) = match resolve_person(&s.app.identity, &headers) {
        Ok(p) => p,
        Err(e) => return unauthenticated(&e),
    };
    if !s.app.is_admin(&person) {
        return forbidden(&s, &person, &headers).await;
    }
    show(&s, &person, StatusCode::OK, None).await
}

/// Checks 1 and 2: the person, after the token and the administrator test.
// The refusal is a ready response, returned at once by the caller and never stored.
#[allow(clippy::result_large_err)]
async fn gate(
    s: &PageState,
    headers: &HeaderMap,
    f: &UsersForm,
) -> Result<(String, Accounts), Response> {
    let (person, source) =
        resolve_person(&s.app.identity, headers).map_err(|e| unauthenticated(&e))?;
    if let Some(r) = check_csrf(&s.csrf, source, &person, f.csrf_token.as_deref()) {
        return Err(r);
    }
    if !s.app.is_admin(&person) {
        return Err(forbidden(s, &person, headers).await);
    }
    let acc = Accounts::for_state(&s.app).ok_or_else(not_found)?;
    Ok((person, acc))
}

async fn create(
    State(s): State<PageState>,
    headers: HeaderMap,
    Form(f): Form<UsersForm>,
) -> Response {
    let (person, acc) = match gate(&s, &headers, &f).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    match acc.create_user(&f.email, f.is_admin.is_some()).await {
        Ok((_, otp)) => {
            let text = format!("User created. One time password (shown once): {otp}");
            show(&s, &person, StatusCode::OK, Some(app_shell::notice(&text))).await
        }
        Err(e) => refused(&s, &person, &e).await,
    }
}

async fn reset(
    State(s): State<PageState>,
    headers: HeaderMap,
    Form(f): Form<UsersForm>,
) -> Response {
    let (person, acc) = match gate(&s, &headers, &f).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    match acc.reset_password(&f.email).await {
        Ok((_, otp)) => {
            let text = format!("Password reset. One time password (shown once): {otp}");
            show(&s, &person, StatusCode::OK, Some(app_shell::notice(&text))).await
        }
        Err(e) => refused(&s, &person, &e).await,
    }
}

async fn reset_mfa(
    State(s): State<PageState>,
    headers: HeaderMap,
    Form(f): Form<UsersForm>,
) -> Response {
    let (person, acc) = match gate(&s, &headers, &f).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    match acc.reset_mfa(&f.email).await {
        Ok(_) => {
            show(&s, &person, StatusCode::OK, Some(app_shell::notice("Two factor reset."))).await
        }
        Err(e) => refused(&s, &person, &e).await,
    }
}

async fn change(
    State(s): State<PageState>,
    headers: HeaderMap,
    Form(f): Form<UsersForm>,
    action: Action,
) -> Response {
    let (person, acc) = match gate(&s, &headers, &f).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    let out = match action {
        Action::Disable => acc.set_disabled(&f.email, true).await,
        Action::Enable => acc.set_disabled(&f.email, false).await,
        Action::MakeAdmin => acc.set_admin(&f.email, true).await,
        Action::RemoveAdmin => acc.set_admin(&f.email, false).await,
    };
    match out {
        Ok(_) => redirect("/app/users", &[]),
        Err(e) => refused(&s, &person, &e).await,
    }
}
