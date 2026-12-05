//! Personal access tokens browser screen (`/app/access-tokens`, SPEC-0122 FR-NEW-010).

use super::engine::Accounts;
use super::pages::{PageState, hidden, internal, not_found, page_response, unauthenticated};
use super::pat::{CreatedPat, DEFAULT_DAYS, PatView};
use crate::app_shell::{self, Page, Screen, Viewer};
use crate::errors::code;
use crate::token_screen::{check_csrf, escape_html, resolve_person};
use axum::extract::{Form, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;

pub(super) fn router(_s: PageState) -> Router<PageState> {
    Router::new()
        .route("/app/access-tokens", get(pat_page))
        .route("/app/access-tokens/create", post(create))
        .route("/app/access-tokens/revoke", post(revoke))
}

#[derive(Deserialize, Default)]
struct PatQuery {
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    owner: Option<String>,
}

#[derive(Deserialize)]
struct CreateForm {
    #[serde(default)]
    name: String,
    #[serde(default)]
    days: Option<String>,
    #[serde(default)]
    expires_date: Option<String>,
    #[serde(default)]
    csrf_token: Option<String>,
}

#[derive(Deserialize)]
struct RevokeForm {
    #[serde(default)]
    token_id: String,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    owner: Option<String>,
    #[serde(default)]
    csrf_token: Option<String>,
}

fn fmt_ts(ts: i64) -> String {
    chrono::DateTime::from_timestamp(ts, 0)
        .map(|d| d.format("%Y-%m-%d %H:%M UTC").to_string())
        .unwrap_or_else(|| ts.to_string())
}

fn parse_expiry(
    days_raw: Option<&str>,
    date_raw: Option<&str>,
) -> std::result::Result<(Option<i64>, Option<i64>), &'static str> {
    if let Some(d) = date_raw.map(str::trim).filter(|s| !s.is_empty()) {
        let naive = chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d")
            .map_err(|_| "Custom expiry date must be YYYY-MM-DD.")?;
        let dt = naive.and_hms_opt(23, 59, 59).ok_or("Invalid expiry date.")?.and_utc();
        return Ok((None, Some(dt.timestamp())));
    }
    if let Some(ds) = days_raw.map(str::trim).filter(|s| !s.is_empty()) {
        let n: i64 = ds.parse().map_err(|_| "Expiry days must be a whole number.")?;
        return Ok((Some(n), None));
    }
    Ok((Some(DEFAULT_DAYS), None))
}

fn render_table(
    tokens: &[PatView],
    csrf: &str,
    show_owner: bool,
    scope: Option<&str>,
    owner_filter: Option<&str>,
    now: i64,
) -> String {
    if tokens.is_empty() {
        return app_shell::empty_state(
            "key",
            "No personal access tokens yet",
            "Create a token above to use with MCP, the REST API or Git.",
        );
    }
    let scope_input = scope.map(|s| hidden("scope", s)).unwrap_or_default();
    let owner_input = owner_filter.map(|o| hidden("owner", o)).unwrap_or_default();
    let mut rows = String::new();
    for t in tokens {
        let state = if t.revoked_at.is_some() {
            "<span class=\"badge\">Revoked</span>"
        } else if t.expires_at <= now {
            "<span class=\"badge warn\">Expired</span>"
        } else {
            "<span class=\"badge ok\">Active</span>"
        };
        let action = if t.revoked_at.is_none() {
            format!(
                "<form method=\"post\" action=\"/app/access-tokens/revoke\" class=\"inline\">{}{}{}{}\
                 <button type=\"submit\" class=\"btn sm danger\" data-tip=\"Revoke this token now; calls that use it fail\">Revoke</button></form>",
                hidden("csrf_token", csrf),
                hidden("token_id", &t.token_id),
                scope_input,
                owner_input,
            )
        } else {
            "<span class=\"muted\">Revoked</span>".to_string()
        };
        let last_used = t.last_used_at.map(fmt_ts).unwrap_or_else(|| "Never".to_string());
        let owner_cell = if show_owner {
            format!("<td>{}</td>", escape_html(&t.owner_email))
        } else {
            String::new()
        };
        rows.push_str(&format!(
            "<tr>{owner_cell}<td><strong>{}</strong></td><td><code>{}</code></td>\
             <td>{}</td><td>{}</td><td>{}</td><td>{state}</td><td>{action}</td></tr>",
            escape_html(&t.name),
            escape_html(&t.prefix),
            escape_html(&fmt_ts(t.created_at)),
            escape_html(&last_used),
            escape_html(&fmt_ts(t.expires_at)),
        ));
    }
    let owner_head = if show_owner { "<th>Owner</th>" } else { "" };
    format!(
        "<div class=\"table-wrap\"><table><thead><tr>\
         {owner_head}<th>Name</th><th>Prefix</th><th>Created</th><th>Last used</th>\
         <th>Expires</th><th>Status</th><th>Action</th></tr></thead><tbody>{rows}</tbody></table></div>"
    )
}

#[allow(clippy::too_many_arguments)]
async fn render_page(
    s: &PageState,
    person: &str,
    status: StatusCode,
    alert: Option<String>,
    created: Option<&CreatedPat>,
    show_all: bool,
    owner_filter: Option<&str>,
) -> Response {
    let Some(acc) = Accounts::for_state(&s.app) else { return not_found() };
    let viewer = Viewer::load(&s.app, person).await;
    let is_admin = viewer.is_admin();
    let admin_scope = is_admin && show_all;
    let tokens = match if admin_scope {
        acc.list_pats(owner_filter).await
    } else {
        acc.list_pats(Some(person)).await
    } {
        Ok(list) => list,
        Err(e) => return internal(&e),
    };
    let csrf = s.csrf.issue(person);
    let now = s.app.identity.local().now();

    let mut body = String::new();
    if let Some(c) = created {
        body.push_str(&format!(
            "<div class=\"card\"><div class=\"card-h\"><h2>New token created: {}</h2></div>\
             <div class=\"card-b col\">\
             <p>Copy this token now. For your security it will never be shown again.</p>\
             <pre class=\"code\"><code>{}</code></pre>\
             <p class=\"muted\">Use as <code>Authorization: Bearer &lt;token&gt;</code> on MCP, REST and Git, or as password with Git HTTP Basic auth.</p>\
             </div></div>",
            escape_html(&c.view.name),
            escape_html(&c.token),
        ));
    }

    body.push_str(&format!(
        "<div class=\"card\"><div class=\"card-h\"><h2>Create a personal access token</h2></div>\
         <div class=\"card-b col\">\
         <form method=\"post\" action=\"/app/access-tokens/create\" class=\"col\">{}\
         <div class=\"field\"><label for=\"pat-name\">Name</label>\
         <input id=\"pat-name\" class=\"input\" name=\"name\" type=\"text\" maxlength=\"100\" required placeholder=\"e.g. Claude CLI or CI script\"></div>\
         <div class=\"row\">\
         <div class=\"field\"><label for=\"pat-days\">Lifetime</label>\
         <select id=\"pat-days\" class=\"select\" name=\"days\">\
         <option value=\"30\">30 days</option>\
         <option value=\"90\" selected>90 days (default)</option>\
         <option value=\"365\">365 days (maximum)</option>\
         </select></div>\
         <div class=\"field\"><label for=\"pat-date\">Or custom expiry date (optional)</label>\
         <input id=\"pat-date\" class=\"input\" name=\"expires_date\" type=\"date\"></div>\
         </div>\
         <div><button type=\"submit\" class=\"btn primary\" data-tip=\"Create the token; its value is shown once\">Create token</button></div>\
         </form></div></div>",
        hidden("csrf_token", &csrf),
    ));

    if is_admin {
        let own_cls = if !admin_scope { "btn sm primary" } else { "btn sm" };
        let all_cls = if admin_scope { "btn sm primary" } else { "btn sm" };
        let filter_val = owner_filter.unwrap_or_default();
        let filter_form = if admin_scope {
            format!(
                "<form method=\"get\" action=\"/app/access-tokens\" class=\"row\">\
                 <input type=\"hidden\" name=\"scope\" value=\"all\">\
                 <input class=\"input\" type=\"text\" name=\"owner\" value=\"{}\" placeholder=\"Filter by owner email\">\
                 <button type=\"submit\" class=\"btn sm\" data-tip=\"Show only the tokens of this owner\">Filter</button></form>",
                escape_html(filter_val)
            )
        } else {
            String::new()
        };
        body.push_str(&format!(
            "<div class=\"row\"><a class=\"{own_cls}\" href=\"/app/access-tokens\">My tokens</a>\
             <a class=\"{all_cls}\" href=\"/app/access-tokens?scope=all\">All users' tokens</a>\
             {filter_form}</div>"
        ));
    }

    let heading = if admin_scope { "All users' tokens" } else { "Your tokens" };
    body.push_str(&format!(
        "<div class=\"card\"><div class=\"card-h\"><h2>{heading}</h2></div><div class=\"card-b col\">{}</div></div>",
        render_table(&tokens, &csrf, admin_scope, admin_scope.then_some("all"), owner_filter, now),
    ));

    let html = app_shell::page(
        &viewer,
        Page { screen: Screen::AccessTokens, title: "Personal access tokens", body, alert },
    );
    page_response(status, html)
}

async fn pat_page(
    State(s): State<PageState>,
    headers: HeaderMap,
    Query(q): Query<PatQuery>,
) -> Response {
    let (person, _) = match resolve_person(&s.app.identity, &headers) {
        Ok(p) => p,
        Err(e) => return unauthenticated(&e),
    };
    let show_all = q.scope.as_deref() == Some("all");
    let owner = q.owner.as_deref().map(str::trim).filter(|s| !s.is_empty());
    render_page(&s, &person, StatusCode::OK, None, None, show_all, owner).await
}

async fn create(
    State(s): State<PageState>,
    headers: HeaderMap,
    Form(f): Form<CreateForm>,
) -> Response {
    let (person, source) = match resolve_person(&s.app.identity, &headers) {
        Ok(p) => p,
        Err(e) => return unauthenticated(&e),
    };
    if let Some(resp) = check_csrf(&s.csrf, source, &person, f.csrf_token.as_deref()) {
        return resp;
    }
    let Some(acc) = Accounts::for_state(&s.app) else { return not_found() };
    let (days, expires_at) = match parse_expiry(f.days.as_deref(), f.expires_date.as_deref()) {
        Ok(v) => v,
        Err(msg) => {
            return render_page(
                &s,
                &person,
                StatusCode::BAD_REQUEST,
                Some(app_shell::alert(msg)),
                None,
                false,
                None,
            )
            .await;
        }
    };
    match acc.create_pat(&person, &f.name, days, expires_at).await {
        Ok(created) => {
            render_page(
                &s,
                &person,
                StatusCode::OK,
                Some(app_shell::alert("Personal access token created.")),
                Some(&created),
                false,
                None,
            )
            .await
        }
        Err(e) => {
            let status = StatusCode::from_u16(e.http_status()).unwrap_or(StatusCode::BAD_REQUEST);
            render_page(&s, &person, status, Some(app_shell::alert(&e.message)), None, false, None)
                .await
        }
    }
}

async fn revoke(
    State(s): State<PageState>,
    headers: HeaderMap,
    Form(f): Form<RevokeForm>,
) -> Response {
    let (person, source) = match resolve_person(&s.app.identity, &headers) {
        Ok(p) => p,
        Err(e) => return unauthenticated(&e),
    };
    if let Some(resp) = check_csrf(&s.csrf, source, &person, f.csrf_token.as_deref()) {
        return resp;
    }
    let Some(acc) = Accounts::for_state(&s.app) else { return not_found() };
    let is_admin = s.app.is_admin(&person);
    let restriction = (!is_admin).then_some(person.as_str());
    let show_all = is_admin && f.scope.as_deref() == Some("all");
    let owner = f.owner.as_deref().map(str::trim).filter(|s| !s.is_empty());
    match acc.revoke_pat(&f.token_id, restriction).await {
        Ok(_) => {
            render_page(
                &s,
                &person,
                StatusCode::OK,
                Some(app_shell::alert("Personal access token revoked.")),
                None,
                show_all,
                owner,
            )
            .await
        }
        Err(e) if e.code == code::FORBIDDEN => {
            if !app_shell::wants_html(&headers) {
                return (
                    StatusCode::FORBIDDEN,
                    Json(json!({"error": e.code, "detail": e.message})),
                )
                    .into_response();
            }
            render_page(
                &s,
                &person,
                StatusCode::FORBIDDEN,
                Some(app_shell::alert(&e.message)),
                None,
                show_all,
                owner,
            )
            .await
        }
        Err(e) => {
            let status = StatusCode::from_u16(e.http_status()).unwrap_or(StatusCode::BAD_REQUEST);
            render_page(
                &s,
                &person,
                status,
                Some(app_shell::alert(&e.message)),
                None,
                show_all,
                owner,
            )
            .await
        }
    }
}
