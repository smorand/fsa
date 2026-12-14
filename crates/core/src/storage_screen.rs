//! `/app/storage` and `/api/storage/backends` (SPEC-0138 R6): the storage backends and who may
//! use them. Platform admin only, over `tools::backends`, with the session cookie and CSRF
//! convention of the other screens.

use crate::app_shell::{self, Page, Screen, Viewer};
use crate::drive_screen::{json_error, same_origin, see_other};
use crate::errors::{Result, ToolError};
use crate::state::AppState;
use crate::token_screen::{CsrfStore, IdentitySource, check_csrf, escape_html, resolve_person};
use crate::tools::backends as ops;
use axum::extract::{Form, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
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
        .route("/app/storage", get(show))
        .route("/app/storage/create", post(form_create))
        .route("/app/storage/update", post(form_update))
        .route("/app/storage/delete", post(form_delete))
        .route("/app/storage/access", post(form_access))
        .route("/app/storage/reconnect", post(form_reconnect))
        .route("/app/storage/gdrive/callback", get(gdrive_callback))
        .route("/api/storage/backends", get(api_list).post(api_create))
        .route("/api/storage/backends/{backend}", put(api_update).delete(api_delete))
        .route("/api/storage/backends/{backend}/access", put(api_access))
        .with_state(s)
}

// ---- JSON ---------------------------------------------------------------------------------

#[allow(clippy::result_large_err)]
fn api_person(s: &S, headers: &HeaderMap, mutating: bool) -> std::result::Result<String, Response> {
    let (person, source) = resolve_person(&s.app.identity, headers).map_err(|e| json_error(&e))?;
    if mutating && source == IdentitySource::Cookie && !same_origin(headers) {
        return Err(json_error(&ToolError::forbidden("a cookie request must come from this site")));
    }
    Ok(person)
}

async fn answer(r: Result<Value>) -> Response {
    match r {
        Ok(v) => Json(v).into_response(),
        Err(e) => json_error(&e),
    }
}

async fn api_list(State(s): State<S>, headers: HeaderMap) -> Response {
    match api_person(&s, &headers, false) {
        Ok(p) => answer(ops::list_backends(&s.app, &p).await).await,
        Err(r) => r,
    }
}

#[derive(Deserialize)]
struct Body {
    #[serde(default)]
    name: String,
    #[serde(default)]
    kind: String,
    #[serde(flatten)]
    settings: serde_json::Map<String, Value>,
    #[serde(default)]
    access: Vec<String>,
}

async fn api_create(State(s): State<S>, headers: HeaderMap, Json(b): Json<Body>) -> Response {
    let p = match api_person(&s, &headers, true) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let settings = Value::Object(b.settings);
    answer(ops::create_backend(&s.app, &p, &b.name, &b.kind, &settings, &b.access).await).await
}

async fn api_update(
    State(s): State<S>,
    headers: HeaderMap,
    Path(backend): Path<String>,
    Json(b): Json<Body>,
) -> Response {
    let p = match api_person(&s, &headers, true) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let name = Some(b.name.as_str()).filter(|n| !n.trim().is_empty());
    answer(ops::update_backend(&s.app, &p, &backend, name, &Value::Object(b.settings)).await).await
}

async fn api_delete(
    State(s): State<S>,
    headers: HeaderMap,
    Path(backend): Path<String>,
) -> Response {
    match api_person(&s, &headers, true) {
        Ok(p) => answer(ops::delete_backend(&s.app, &p, &backend).await).await,
        Err(r) => r,
    }
}

#[derive(Deserialize)]
struct AccessBody {
    #[serde(default)]
    access: Vec<String>,
}

async fn api_access(
    State(s): State<S>,
    headers: HeaderMap,
    Path(backend): Path<String>,
    Json(b): Json<AccessBody>,
) -> Response {
    match api_person(&s, &headers, true) {
        Ok(p) => answer(ops::set_backend_access(&s.app, &p, &backend, &b.access).await).await,
        Err(r) => r,
    }
}

// ---- Screen -------------------------------------------------------------------------------

async fn show(State(s): State<S>, headers: HeaderMap) -> Response {
    let (person, _) = match resolve_person(&s.app.identity, &headers) {
        Ok(p) => p,
        Err(e) => return json_error(&e),
    };
    if !s.app.is_admin(&person) {
        let e = ToolError::forbidden("only a platform administrator manages storage");
        return app_shell::refuse(&s.app, &person, &headers, Screen::Storage, &e).await;
    }
    match ops::list_backends(&s.app, &person).await {
        Ok(v) => {
            let csrf = s.csrf.issue(&person);
            let viewer = Viewer::load(&s.app, &person).await;
            app_shell::html(StatusCode::OK, render(&viewer, &v, &csrf, None))
        }
        Err(e) => app_shell::refuse(&s.app, &person, &headers, Screen::Storage, &e).await,
    }
}

#[derive(Deserialize, Default)]
struct F {
    #[serde(default)]
    backend: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    dir: String,
    #[serde(default)]
    endpoint: String,
    #[serde(default)]
    region: String,
    #[serde(default)]
    bucket_prefix: String,
    #[serde(default)]
    access_key: String,
    #[serde(default)]
    secret_key: String,
    #[serde(default)]
    access: String,
    #[serde(default)]
    csrf_token: Option<String>,
}

impl F {
    fn settings(&self) -> Value {
        ops::settings_of(&[
            ("dir", &self.dir),
            ("endpoint", &self.endpoint),
            ("region", &self.region),
            ("bucket_prefix", &self.bucket_prefix),
            ("access_key", &self.access_key),
            ("secret_key", &self.secret_key),
        ])
    }
}

#[allow(clippy::result_large_err)]
fn guard(s: &S, headers: &HeaderMap, token: Option<&str>) -> std::result::Result<String, Response> {
    let (person, source) = resolve_person(&s.app.identity, headers).map_err(|e| json_error(&e))?;
    match check_csrf(&s.csrf, source, &person, token) {
        Some(r) => Err(r),
        None => Ok(person),
    }
}

async fn done(s: &S, person: &str, headers: &HeaderMap, r: Result<Value>) -> Response {
    match r {
        Ok(_) => see_other("/app/storage"),
        Err(e) => app_shell::refuse(&s.app, person, headers, Screen::Storage, &e).await,
    }
}

/// `<public_base_url>/app/storage/gdrive/callback`, or the request host when it names this machine.
fn redirect_uri(app: &AppState, headers: &HeaderMap) -> Option<String> {
    let base = app.config.server.public_base_url.trim().trim_end_matches('/');
    if !base.is_empty() {
        return Some(format!("{base}/app/storage/gdrive/callback"));
    }
    let host = headers.get(axum::http::header::HOST)?.to_str().ok()?.trim().to_ascii_lowercase();
    let name = host.rsplit_once(':').map_or(host.as_str(), |(n, _)| n);
    matches!(name, "localhost" | "127.0.0.1" | "[::1]")
        .then(|| format!("http://{host}/app/storage/gdrive/callback"))
}

async fn form_reconnect(State(s): State<S>, headers: HeaderMap, Form(f): Form<F>) -> Response {
    let p = match guard(&s, &headers, f.csrf_token.as_deref()) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let r = async {
        s.app.require_admin(&p)?;
        let store = s
            .app
            .stores
            .relational()
            .backends()
            .ok_or_else(|| ToolError::not_supported("no registry"))?;
        let row =
            store.find(&f.backend).await?.ok_or_else(|| ToolError::not_found("no such backend"))?;
        let uri = redirect_uri(&s.app, &headers)
            .ok_or_else(|| ToolError::invalid_argument("set server.public_base_url"))?;
        ops::begin_gdrive_at(&s.app, &p, &row.name, &[], Some(row.id), &uri, false)
    }
    .await;
    match r {
        Ok(url) => see_other(&url),
        Err(e) => app_shell::refuse(&s.app, &p, &headers, Screen::Storage, &e).await,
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

async fn gdrive_callback(
    State(s): State<S>,
    headers: HeaderMap,
    axum::extract::Query(q): axum::extract::Query<Back>,
) -> Response {
    let session = resolve_person(&s.app.identity, &headers).ok().map(|(p, _)| p);
    let result = if !q.error.is_empty() {
        Err(ToolError::invalid_argument("Google did not grant access to Drive"))
    } else {
        match redirect_uri(&s.app, &headers) {
            Some(uri) => ops::finish_gdrive(&s.app, session.as_deref(), &q.code, &q.state, &uri)
                .await
                .map(|_| ()),
            None => Err(ToolError::invalid_argument("unknown redirect address")),
        }
    };
    match (result, session) {
        (Ok(()), Some(_)) => see_other("/app/storage"),
        (Ok(()), None) => app_shell::html(
            StatusCode::OK,
            app_shell::bare(
                "Storage",
                "<p>The Google Drive backend is saved. You can close this tab and go back to your tool.</p>".to_string(),
                None,
            ),
        ),
        (Err(e), Some(person)) => app_shell::refuse(&s.app, &person, &headers, Screen::Storage, &e).await,
        (Err(e), None) => json_error(&e),
    }
}

async fn form_create(State(s): State<S>, headers: HeaderMap, Form(f): Form<F>) -> Response {
    let p = match guard(&s, &headers, f.csrf_token.as_deref()) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let access = ops::split_access(&f.access);
    if f.kind.eq_ignore_ascii_case("gdrive") {
        let r = async {
            s.app.require_admin(&p)?;
            let name = crate::storage::backends::build::valid_name(&f.name)?;
            let uri = redirect_uri(&s.app, &headers).ok_or_else(|| {
                ToolError::invalid_argument(
                    "set server.public_base_url so Google knows where to return",
                )
            })?;
            ops::begin_gdrive_at(&s.app, &p, &name, &access, None, &uri, false)
        }
        .await;
        return match r {
            Ok(url) => see_other(&url),
            Err(e) => app_shell::refuse(&s.app, &p, &headers, Screen::Storage, &e).await,
        };
    }
    let r = ops::create_backend(&s.app, &p, &f.name, &f.kind, &f.settings(), &access).await;
    done(&s, &p, &headers, r).await
}

async fn form_update(State(s): State<S>, headers: HeaderMap, Form(f): Form<F>) -> Response {
    let p = match guard(&s, &headers, f.csrf_token.as_deref()) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let name = Some(f.name.as_str()).filter(|n| !n.trim().is_empty());
    let r = ops::update_backend(&s.app, &p, &f.backend, name, &f.settings()).await;
    done(&s, &p, &headers, r).await
}

async fn form_delete(State(s): State<S>, headers: HeaderMap, Form(f): Form<F>) -> Response {
    let p = match guard(&s, &headers, f.csrf_token.as_deref()) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let r = ops::delete_backend(&s.app, &p, &f.backend).await;
    done(&s, &p, &headers, r).await
}

async fn form_access(State(s): State<S>, headers: HeaderMap, Form(f): Form<F>) -> Response {
    let p = match guard(&s, &headers, f.csrf_token.as_deref()) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let r = ops::set_backend_access(&s.app, &p, &f.backend, &ops::split_access(&f.access)).await;
    done(&s, &p, &headers, r).await
}

fn field(label: &str, hint: &str, control: String) -> String {
    format!(
        "<div class=\"field\"><label>{}</label>{control}<span class=\"muted\">{}</span></div>",
        escape_html(label),
        escape_html(hint)
    )
}

fn input(name: &str, placeholder: &str, kind: &str) -> String {
    format!(
        "<input class=\"input\" type=\"{kind}\" name=\"{name}\" placeholder=\"{}\" autocomplete=\"off\">",
        escape_html(placeholder)
    )
}

/// The fields of a kind, shared by the create and the edit forms.
fn settings_fields(secret_hint: &str) -> String {
    format!(
        "{}{}{}{}{}{}",
        field(
            "Local folder",
            "Local kind: the folder that holds the files of the projects.",
            input("dir", "/data/blobs", "text")
        ),
        field(
            "S3 endpoint",
            "S3 kind (MinIO included): the http or https address of the store.",
            input("endpoint", "https://s3.example.org", "text")
        ),
        field("S3 region", "S3 kind: empty means us-east-1.", input("region", "us-east-1", "text")),
        field(
            "Bucket prefix",
            "Added before the project id to name its bucket. Empty keeps the current one, or the default prefix for a new backend.",
            input("bucket_prefix", "default prefix", "text")
        ),
        field("Access key", secret_hint, input("access_key", "", "password")),
        field("Secret key", secret_hint, input("secret_key", "", "password")),
    )
}

fn render(viewer: &Viewer, v: &Value, csrf: &str, alert: Option<String>) -> String {
    let csrf = escape_html(csrf);
    let tok = format!("<input type=\"hidden\" name=\"csrf_token\" value=\"{csrf}\">");
    let mut rows = String::new();
    for b in v["backends"].as_array().into_iter().flatten() {
        let g = |k: &str| escape_html(b[k].as_str().unwrap_or(""));
        let id = g("id");
        let cfg = b["config"].as_object();
        let detail = match (b["kind"].as_str(), cfg) {
            (Some("local"), Some(c)) => {
                format!(
                    "folder {}",
                    escape_html(c.get("dir").and_then(Value::as_str).unwrap_or(""))
                )
            }
            (Some("gdrive"), Some(_)) => "Google Drive, folder fsa blobs".to_string(),
            (_, Some(c)) => format!(
                "{} ({})",
                escape_html(c.get("endpoint").and_then(Value::as_str).unwrap_or("")),
                escape_html(c.get("region").and_then(Value::as_str).unwrap_or(""))
            ),
            _ => String::new(),
        };
        let access: Vec<String> = b["access"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| a.as_str().map(escape_html))
            .collect();
        let used = b["projects"].as_i64().unwrap_or(0);
        let reconnect = if b["kind"] == "gdrive" {
            format!(
                "<form method=\"post\" action=\"/app/storage/reconnect\">{tok}<input type=\"hidden\" name=\"backend\" value=\"{id}\">\
                 <button class=\"btn sm ghost\" type=\"submit\" data-tip=\"Sign in to Google again if the token was revoked\">Reconnect</button></form>"
            )
        } else {
            String::new()
        };
        rows.push_str(&format!(
            "<tr><td><strong>{}</strong><div class=\"small\">{}</div></td><td>{}</td><td>{detail}</td><td>{used}</td>\
             <td><form method=\"post\" action=\"/app/storage/access\">{tok}<input type=\"hidden\" name=\"backend\" value=\"{id}\">\
             <textarea class=\"input\" name=\"access\" rows=\"2\" data-tip=\"Emails separated by commas, or * for everyone\">{}</textarea>\
             <button class=\"btn sm\" type=\"submit\" data-tip=\"Replace who may create projects on this backend\">Save access</button></form></td>\
             <td><details><summary class=\"btn sm ghost\" data-tip=\"Rename it or change its settings; it is tested again\">Edit</summary>\
             <form method=\"post\" action=\"/app/storage/update\">{tok}<input type=\"hidden\" name=\"backend\" value=\"{id}\">{}{}\
             <button class=\"btn sm\" type=\"submit\" data-tip=\"Save and test the backend\">Save</button></form></details>\
             {reconnect}<form method=\"post\" action=\"/app/storage/delete\">{tok}<input type=\"hidden\" name=\"backend\" value=\"{id}\">\
             <button class=\"btn sm ghost\" type=\"submit\" data-tip=\"Delete it. Refused while a project uses it\">Delete</button></form></td></tr>",
            g("name"),
            g("kind"),
            g("kind"),
            access.join(", "),
            field("Name", "Leave empty to keep it.", input("name", "", "text")),
            settings_fields("Leave empty to keep the stored value. Never shown."),
        ));
    }
    let table = if rows.is_empty() {
        app_shell::empty_state(
            "cloud",
            "No storage backend yet",
            "Create one below. Until then nobody can create a project.",
        )
    } else {
        format!(
            "<div class=\"table-wrap\"><table><thead><tr><th>Name</th><th>Kind</th><th>Where</th><th>Projects</th><th>Who may use it</th><th></th></tr></thead><tbody>{rows}</tbody></table></div>"
        )
    };
    let create = format!(
        "<div class=\"card\"><h3>New backend</h3><p class=\"small\">A backend is a place where the files of projects are kept. It is tested before it is saved. Local or S3 (MinIO is S3). Access: people emails separated by commas, or * for everyone.</p>\
         <form method=\"post\" action=\"/app/storage/create\">{tok}{}\
         <div class=\"field\"><label>Kind</label><select class=\"select\" name=\"kind\"><option value=\"local\">Local folder</option><option value=\"s3\">S3 or MinIO</option><option value=\"gdrive\">Google Drive (you will sign in to Google)</option></select></div>{}{}\
         <button class=\"btn\" type=\"submit\" data-tip=\"Test the backend, then save it\">Create backend</button></form></div>",
        field(
            "Name",
            "Shown when a project is created. Unique, case does not matter.",
            input("name", "main", "text")
        ),
        settings_fields("S3 kind: write only, stored encrypted."),
        field(
            "Who may use it",
            "People emails separated by commas, or * for everyone. Empty: only platform admins.",
            input("access", "*", "text")
        ),
    );
    let body = format!("<div class=\"card\"><h3>Storage backends</h3>{table}</div>{create}");
    app_shell::page(viewer, Page { screen: Screen::Storage, title: "Storage", body, alert })
}

#[allow(dead_code)]
fn _unused(_: serde_json::Value) -> serde_json::Value {
    json!({})
}
