//! `/app/drive` and `/api/drive` (SPEC-0137 R6): connect a Google account, link a Drive folder to
//! a project, sync it. A thin layer over `drive::service`, with the session cookie and CSRF
//! convention of the other screens: a cookie request needs the single use `csrf_token` (forms) or
//! a same origin `Origin` header (JSON), a bearer or token request is exempt.

use crate::app_shell::{self, Page, Screen, Viewer};
use crate::drive::service;
use crate::errors::{Result, ToolError};
use crate::state::AppState;
use crate::token_screen::{CsrfStore, IdentitySource, check_csrf, escape_html, resolve_person};
use axum::extract::{Form, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

#[derive(Clone)]
struct S {
    app: Arc<AppState>,
    csrf: Arc<CsrfStore>,
}

pub fn router(state: Arc<AppState>) -> Router {
    let s = S { app: state, csrf: Arc::new(CsrfStore::default()) };
    Router::new()
        .route("/app/drive", get(show))
        .route("/app/drive/connect", get(connect))
        .route("/app/drive/callback", get(callback))
        .route("/app/drive/disconnect", post(form_disconnect))
        .route("/app/drive/link", post(form_link))
        .route("/app/drive/sync", post(form_sync))
        .route("/app/drive/unlink", post(form_unlink))
        .route("/api/drive", get(api_status))
        .route("/api/drive/account", delete(api_disconnect))
        .route("/api/drive/links/{project}", axum::routing::put(api_link).delete(api_unlink))
        .route("/api/drive/links/{project}/sync", post(api_sync))
        .with_state(s)
}

/// `<public_base_url>/app/drive/callback`, or the request host when it names this machine.
fn redirect_uri(app: &AppState, headers: &HeaderMap) -> Option<String> {
    let base = app.config.server.public_base_url.trim().trim_end_matches('/');
    if !base.is_empty() {
        return Some(format!("{base}/app/drive/callback"));
    }
    let host = headers.get(header::HOST)?.to_str().ok()?.trim().to_ascii_lowercase();
    let name = host.rsplit_once(':').map_or(host.as_str(), |(n, _)| n);
    matches!(name, "localhost" | "127.0.0.1" | "[::1]")
        .then(|| format!("http://{host}/app/drive/callback"))
}

/// A cookie request with a JSON body must come from this site.
pub(crate) fn same_origin(headers: &HeaderMap) -> bool {
    let origin = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()).unwrap_or_default();
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or_default();
    origin.split_once("://").is_some_and(|(_, h)| h == host)
}

pub(crate) fn json_error(e: &ToolError) -> Response {
    let status = StatusCode::from_u16(e.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, Json(json!({"error": e.code, "detail": e.message}))).into_response()
}

pub(crate) fn see_other(to: &str) -> Response {
    (StatusCode::SEE_OTHER, [(header::LOCATION, to.to_string())]).into_response()
}

/// The facts both the page and `GET /api/drive` show.
pub(crate) async fn status(
    app: &AppState,
    person: &str,
    redirect: Option<String>,
) -> Result<Value> {
    let store = service::store(app)?;
    let account = store.account(person).await?;
    let mut links = Vec::new();
    for p in app.admin.list_projects_for(person).await? {
        if p.owner != person {
            continue;
        }
        let link = store.link(&p.id).await?;
        links.push(json!({
            "project_id": p.id,
            "link": link.map(|l| json!({
                "folder_id": l.folder_id, "folder_name": l.folder_name, "target_dir": l.target_dir,
                "state": l.state, "last_at": l.last_at, "last_status": l.last_status,
                "last_summary": l.last_summary.and_then(|s| serde_json::from_str::<Value>(&s).ok()),
                "last_error": l.last_error, "running": service::is_busy(app, &p.id),
            })),
        }));
    }
    Ok(json!({
        "enabled": app.config.drive.enabled,
        "connected": account.is_some(),
        "email": account.map(|a| a.email),
        "redirect_uri": redirect,
        "projects": links,
    }))
}

// ---- JSON ---------------------------------------------------------------------------------

// The error is the response to send as it is; boxing it would only add a hop.
#[allow(clippy::result_large_err)]
async fn api_person(
    s: &S,
    headers: &HeaderMap,
    mutating: bool,
) -> std::result::Result<String, Response> {
    let (person, source) = resolve_person(&s.app.identity, headers).map_err(|e| json_error(&e))?;
    if mutating && source == IdentitySource::Cookie && !same_origin(headers) {
        return Err(json_error(&ToolError::forbidden("a cookie request must come from this site")));
    }
    Ok(person)
}

async fn api_status(State(s): State<S>, headers: HeaderMap) -> Response {
    let person = match api_person(&s, &headers, false).await {
        Ok(p) => p,
        Err(r) => return r,
    };
    match status(&s.app, &person, redirect_uri(&s.app, &headers)).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => json_error(&e),
    }
}

async fn api_disconnect(State(s): State<S>, headers: HeaderMap) -> Response {
    let person = match api_person(&s, &headers, true).await {
        Ok(p) => p,
        Err(r) => return r,
    };
    match service::disconnect(&s.app, &person).await {
        Ok(removed) => Json(json!({"disconnected": removed})).into_response(),
        Err(e) => json_error(&e),
    }
}

#[derive(Deserialize)]
struct LinkBody {
    folder: String,
    #[serde(default)]
    target_dir: String,
}

async fn api_link(
    State(s): State<S>,
    headers: HeaderMap,
    Path(project): Path<String>,
    Json(b): Json<LinkBody>,
) -> Response {
    let person = match api_person(&s, &headers, true).await {
        Ok(p) => p,
        Err(r) => return r,
    };
    match service::link(&s.app, &person, &project, &b.folder, &b.target_dir).await {
        Ok(l) => Json(json!({"project_id": l.project_id, "folder_name": l.folder_name, "target_dir": l.target_dir, "state": l.state})).into_response(),
        Err(e) => json_error(&e),
    }
}

async fn api_unlink(
    State(s): State<S>,
    headers: HeaderMap,
    Path(project): Path<String>,
) -> Response {
    let person = match api_person(&s, &headers, true).await {
        Ok(p) => p,
        Err(r) => return r,
    };
    match service::unlink(&s.app, &person, &project).await {
        Ok(gone) => Json(json!({"unlinked": gone})).into_response(),
        Err(e) => json_error(&e),
    }
}

async fn api_sync(State(s): State<S>, headers: HeaderMap, Path(project): Path<String>) -> Response {
    let person = match api_person(&s, &headers, true).await {
        Ok(p) => p,
        Err(r) => return r,
    };
    match service::start_sync(&s.app, &person, &project).await {
        Ok(l) => (StatusCode::ACCEPTED, Json(json!({"project_id": l.project_id, "running": true})))
            .into_response(),
        Err(e) => json_error(&e),
    }
}

// ---- Screen -------------------------------------------------------------------------------

async fn show(State(s): State<S>, headers: HeaderMap) -> Response {
    let (person, _) = match resolve_person(&s.app.identity, &headers) {
        Ok(p) => p,
        Err(e) => return json_error(&e),
    };
    match status(&s.app, &person, redirect_uri(&s.app, &headers)).await {
        Ok(v) => {
            let csrf = s.csrf.issue(&person);
            let viewer = Viewer::load(&s.app, &person).await;
            app_shell::html(StatusCode::OK, render(&viewer, &v, &csrf, None))
        }
        Err(e) => app_shell::refuse(&s.app, &person, &headers, Screen::Drive, &e).await,
    }
}

async fn connect(State(s): State<S>, headers: HeaderMap) -> Response {
    let (person, _) = match resolve_person(&s.app.identity, &headers) {
        Ok(p) => p,
        Err(e) => return json_error(&e),
    };
    let Some(uri) = redirect_uri(&s.app, &headers) else {
        let e = ToolError::invalid_argument(
            "set server.public_base_url so Google knows where to return",
        );
        return app_shell::refuse(&s.app, &person, &headers, Screen::Drive, &e).await;
    };
    match service::begin_connect(&s.app, &person, &uri, false) {
        Ok(url) => see_other(&url),
        Err(e) => app_shell::refuse(&s.app, &person, &headers, Screen::Drive, &e).await,
    }
}

#[derive(Deserialize)]
struct Back {
    #[serde(default)]
    code: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    error: String,
}

async fn callback(State(s): State<S>, headers: HeaderMap, Query(q): Query<Back>) -> Response {
    // A connection begun from a tool may come back in a browser with no session here.
    let session = resolve_person(&s.app.identity, &headers).ok().map(|(p, _)| p);
    let result = if !q.error.is_empty() {
        Err(ToolError::invalid_argument("Google did not grant access to Drive"))
    } else {
        match redirect_uri(&s.app, &headers) {
            Some(uri) => {
                service::finish_connect(&s.app, session.as_deref(), &q.code, &q.state, &uri)
                    .await
                    .map(|_| ())
            }
            None => Err(ToolError::invalid_argument("unknown redirect address")),
        }
    };
    match (result, session) {
        (Ok(()), Some(_)) => see_other("/app/drive"),
        (Ok(()), None) => app_shell::html(
            StatusCode::OK,
            app_shell::bare(
                "Google Drive",
                "<p>Google Drive is connected. You can close this tab and go back to your tool.</p>".to_string(),
                None,
            ),
        ),
        (Err(e), Some(person)) => app_shell::refuse(&s.app, &person, &headers, Screen::Drive, &e).await,
        (Err(e), None) => json_error(&e),
    }
}

#[derive(Deserialize)]
struct Form1 {
    #[serde(default)]
    project_id: String,
    #[serde(default)]
    folder: String,
    #[serde(default)]
    target_dir: String,
    #[serde(default)]
    csrf_token: Option<String>,
}

/// Resolves the person and checks the token; `Err` is the response to return.
#[allow(clippy::result_large_err)]
fn guard(s: &S, headers: &HeaderMap, token: Option<&str>) -> std::result::Result<String, Response> {
    let (person, source) = resolve_person(&s.app.identity, headers).map_err(|e| json_error(&e))?;
    match check_csrf(&s.csrf, source, &person, token) {
        Some(r) => Err(r),
        None => Ok(person),
    }
}

async fn done(s: &S, person: &str, headers: &HeaderMap, r: Result<()>) -> Response {
    match r {
        Ok(()) => see_other("/app/drive"),
        Err(e) => app_shell::refuse(&s.app, person, headers, Screen::Drive, &e).await,
    }
}

async fn form_disconnect(State(s): State<S>, headers: HeaderMap, Form(f): Form<Form1>) -> Response {
    let person = match guard(&s, &headers, f.csrf_token.as_deref()) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let r = service::disconnect(&s.app, &person).await.map(|_| ());
    done(&s, &person, &headers, r).await
}

async fn form_link(State(s): State<S>, headers: HeaderMap, Form(f): Form<Form1>) -> Response {
    let person = match guard(&s, &headers, f.csrf_token.as_deref()) {
        Ok(p) => p,
        Err(r) => return r,
    };
    match service::link(&s.app, &person, &f.project_id, &f.folder, &f.target_dir).await {
        Ok(_) => see_other("/app/drive"),
        // A refused link reopens its window with what was typed and the reason.
        Err(e) => match status(&s.app, &person, redirect_uri(&s.app, &headers)).await {
            Ok(v) => {
                let csrf = s.csrf.issue(&person);
                let viewer = Viewer::load(&s.app, &person).await;
                let retry = LinkRetry {
                    project: &f.project_id,
                    folder: &f.folder,
                    target_dir: &f.target_dir,
                    message: e.to_string(),
                };
                let code = StatusCode::from_u16(e.http_status()).unwrap_or(StatusCode::BAD_REQUEST);
                app_shell::html(code, render(&viewer, &v, &csrf, Some(&retry)))
            }
            Err(e) => app_shell::refuse(&s.app, &person, &headers, Screen::Drive, &e).await,
        },
    }
}

/// A refused link: the project it was for, what was typed and the reason.
struct LinkRetry<'a> {
    project: &'a str,
    folder: &'a str,
    target_dir: &'a str,
    message: String,
}

async fn form_sync(State(s): State<S>, headers: HeaderMap, Form(f): Form<Form1>) -> Response {
    let person = match guard(&s, &headers, f.csrf_token.as_deref()) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let r = service::start_sync(&s.app, &person, &f.project_id).await.map(|_| ());
    done(&s, &person, &headers, r).await
}

async fn form_unlink(State(s): State<S>, headers: HeaderMap, Form(f): Form<Form1>) -> Response {
    let person = match guard(&s, &headers, f.csrf_token.as_deref()) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let r = service::unlink(&s.app, &person, &f.project_id).await.map(|_| ());
    done(&s, &person, &headers, r).await
}

/// The "Link a folder" button of a project and its window; the window is already open, with what
/// was typed and the reason, when a link of this project was just refused.
fn link_window(id: &str, csrf: &str, retry: Option<&LinkRetry>) -> String {
    let wid = format!("drive-link-{id}");
    let mine = retry.filter(|r| escape_html(r.project) == id);
    let (folder, target, alert) = match mine {
        Some(r) => (escape_html(r.folder), escape_html(r.target_dir), app_shell::alert(&r.message)),
        None => (String::new(), String::new(), String::new()),
    };
    let body = format!(
        "{alert}<form method=\"post\" action=\"/app/drive/link\">\
         <input type=\"hidden\" name=\"csrf_token\" value=\"{csrf}\"><input type=\"hidden\" name=\"project_id\" value=\"{id}\">\
         <div class=\"field\"><label for=\"{wid}-folder\">Drive folder URL</label>\
         <input id=\"{wid}-folder\" class=\"input\" name=\"folder\" value=\"{folder}\" required placeholder=\"https://drive.google.com/drive/folders/...\" data-tip=\"The address of the folder in Google Drive\"></div>\
         <div class=\"field\"><label for=\"{wid}-target\">Folder of the project</label>\
         <input id=\"{wid}-target\" class=\"input\" name=\"target_dir\" value=\"{target}\" placeholder=\"/drive\" data-tip=\"Folder of the project that receives the copy, /drive by default\"></div>\
         <div class=\"modal-f\"><button type=\"button\" class=\"btn\" data-close>Cancel</button>\
         <button class=\"btn primary\" type=\"submit\" data-tip=\"Check the folder and link it to this project\">Link</button></div></form>"
    );
    let modal = app_shell::modal_box(&wid, &format!("Link a Drive folder to {id}"), &body);
    let modal = if mine.is_some() {
        modal.replacen("class=\"overlay\"", "class=\"overlay open\"", 1)
    } else {
        modal
    };
    format!(
        "{}{modal}",
        app_shell::modal_trigger(
            &wid,
            "Link a folder",
            "btn sm",
            "Choose the Drive folder this project copies from"
        )
    )
}

fn summary_text(v: &Value) -> String {
    let n = |k: &str| v[k].as_u64().unwrap_or(0);
    let mut out = format!(
        "{} added, {} updated, {} unchanged, {} gone from Drive, {} skipped",
        n("added"),
        n("updated"),
        n("unchanged"),
        n("absent"),
        n("skipped_too_big") + n("skipped_unsupported")
    );
    if let Some(stop) = v["stopped"].as_str() {
        out.push_str(&format!(", stopped: {stop}"));
    }
    out
}

fn render(viewer: &Viewer, v: &Value, csrf: &str, retry: Option<&LinkRetry>) -> String {
    let csrf = escape_html(csrf);
    let body = if v["enabled"] != true {
        app_shell::empty_state(
            "cloud",
            "Google Drive is not enabled",
            "A platform administrator enables it in Settings, section Google Drive.",
        )
    } else {
        let mut body = String::new();
        let connected = v["connected"] == true;
        let account = if connected {
            format!(
                "<p>Connected as <strong>{}</strong>. The token is stored encrypted and is used only to read Drive.</p>\
                 {}",
                escape_html(v["email"].as_str().unwrap_or("")),
                app_shell::confirm(
                    "drive-disconnect",
                    "Disconnect",
                    "Disconnect Google Drive?",
                    "The stored token is deleted. Linked folders stop syncing until you connect again. Files already copied stay in the projects.",
                    "/app/drive/disconnect",
                    &format!("<input type=\"hidden\" name=\"csrf_token\" value=\"{csrf}\">"),
                )
            )
        } else {
            "<p>Not connected. Connect your Google account so fsa can read the Drive folders you link. fsa never writes to Drive.</p>\
             <a class=\"btn\" href=\"/app/drive/connect\" data-tip=\"Sign in to Google and allow read only access to your Drive\">Connect Google Drive</a>"
                .to_string()
        };
        body.push_str(&format!("<div class=\"card\"><h3>Google account</h3>{account}</div>"));
        let mut rows = String::new();
        for p in v["projects"].as_array().into_iter().flatten() {
            let id = escape_html(p["project_id"].as_str().unwrap_or(""));
            let cell = match p["link"].as_object() {
                Some(l) => {
                    let get = |k: &str| escape_html(l.get(k).and_then(Value::as_str).unwrap_or(""));
                    let state = get("state");
                    let last = match l.get("last_summary").filter(|s| s.is_object()) {
                        Some(sum) => format!(
                            "{} at {}: {}",
                            get("last_status"),
                            get("last_at"),
                            escape_html(&summary_text(sum))
                        ),
                        None => "never synced".to_string(),
                    };
                    let err = match l.get("last_error").and_then(Value::as_str) {
                        Some(e) => format!("<div class=\"small\">{}</div>", escape_html(e)),
                        None => String::new(),
                    };
                    let running = if l.get("running") == Some(&Value::Bool(true)) {
                        " (syncing)"
                    } else {
                        ""
                    };
                    format!(
                        "<strong>{}</strong> into <code>{}</code> [{state}{running}]<div class=\"small\">{last}</div>{err}\
                         <form method=\"post\" action=\"/app/drive/sync\" class=\"inline\"><input type=\"hidden\" name=\"csrf_token\" value=\"{csrf}\"><input type=\"hidden\" name=\"project_id\" value=\"{id}\">\
                         <button class=\"btn sm\" type=\"submit\" data-tip=\"Copy new and changed files from Drive now\">Sync now</button></form> \
                         {}",
                        get("folder_name"),
                        get("target_dir"),
                        app_shell::confirm(
                            &format!("drive-unlink-{id}"),
                            "Unlink",
                            "Unlink this folder?",
                            "Syncing stops. The files already copied stay in the project.",
                            "/app/drive/unlink",
                            &format!(
                                "<input type=\"hidden\" name=\"csrf_token\" value=\"{csrf}\"><input type=\"hidden\" name=\"project_id\" value=\"{id}\">"
                            ),
                        ),
                    )
                }
                None if connected => link_window(&id, &csrf, retry),
                None => "Connect your Google account to link a folder.".to_string(),
            };
            rows.push_str(&format!("<tr><td>{id}</td><td>{cell}</td></tr>"));
        }
        let table = if rows.is_empty() {
            app_shell::empty_state(
                "folder",
                "No project of yours",
                "Only the owner of a project can link a folder.",
            )
        } else {
            format!(
                "<div class=\"table-wrap\"><table><thead><tr><th>Project</th><th>Drive folder</th></tr></thead><tbody>{rows}</tbody></table></div>"
            )
        };
        body.push_str(&format!(
            "<div class=\"card\"><h3>Linked folders</h3>\
             <p class=\"small\">One way copy from Drive to the project. A file changed in Drive replaces its copy, so edits made to a copy inside the project are lost. A file that leaves Drive stays in the project. Google Docs, Sheets and Slides arrive as docx, xlsx and pptx.</p>{table}</div>"
        ));
        if let Some(uri) = v["redirect_uri"].as_str().filter(|_| viewer.is_admin()) {
            body.push_str(&format!(
                "<div class=\"card\"><h3>For the administrator</h3><p class=\"small\">Redirect URL to register in the Google Cloud OAuth client: <code>{}</code></p></div>",
                escape_html(uri)
            ));
        }
        body
    };
    app_shell::page(
        viewer,
        Page { screen: Screen::Drive, title: "Google Drive", body, alert: None },
    )
}
