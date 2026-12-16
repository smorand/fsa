//! Home dashboard (`/app/home`) and project detail screen (`/app/projects/{mount_id}`, SPEC-0123).
//!
//! Every mutation delegates to `tools::admin` and `quota`; no duplicated SQL lives here.

use crate::accounts::password::normalize_email;
use crate::app_shell::{self, Page, Screen, Viewer};
use crate::errors::{ToolError, code};
use crate::state::AppState;
use crate::token_screen::{CsrfStore, check_csrf, escape_html, resolve_person};
use crate::tools::admin;
use axum::extract::{Form, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

#[derive(Clone)]
struct ScreenState {
    app: Arc<AppState>,
    csrf: Arc<CsrfStore>,
}

pub fn router(state: Arc<AppState>) -> Router {
    let s = ScreenState { app: state, csrf: Arc::new(CsrfStore::default()) };
    Router::new()
        .route("/app/home", get(home_page))
        .route("/app/home/open", get(open_project))
        .route("/app/projects/create", post(create_project))
        .route("/app/projects/{mount_id}", get(project_page))
        .route("/app/projects/{mount_id}/members/add", post(add_member))
        .route("/app/projects/{mount_id}/members/remove", post(remove_member))
        .route("/app/projects/{mount_id}/transfer", post(transfer_owner))
        .route("/app/projects/{mount_id}/quota", post(set_quota))
        .route("/app/projects/{mount_id}/delete", post(delete_project))
        .route("/app/projects/{mount_id}/settings/index-mode", post(set_index_mode))
        .route("/app/projects/{mount_id}/settings/recalculate", post(recalculate_vectors))
        .route("/app/projects/{mount_id}/settings/profile", post(set_profile))
        .route("/app/projects/{mount_id}/settings/converter", post(set_converter))
        .route("/app/projects/{mount_id}/settings/purge", post(set_purge))
        .with_state(s)
}

#[derive(Deserialize, Default)]
struct HomeQuery {
    #[serde(default)]
    scope: Option<String>,
}

#[derive(Deserialize)]
struct CreateProjectForm {
    #[serde(default)]
    project_id: String,
    /// Storage backend name or id (SPEC-0138); empty when the person may use only one.
    #[serde(default)]
    backend: String,
    /// Search and indexing mode: none, bm25, rag or both.
    #[serde(default)]
    index_mode: String,
    #[serde(default)]
    chunk_strategy: String,
    #[serde(default)]
    text_model_id: String,
    #[serde(default)]
    image_model_id: String,
    #[serde(default)]
    converter_id: String,
    #[serde(default)]
    quota_mb: String,
    #[serde(default)]
    autopurge_enabled: Option<String>,
    #[serde(default)]
    file_retention_days: String,
    #[serde(default)]
    project_retention_days: String,
    #[serde(default)]
    csrf_token: Option<String>,
}

#[derive(Deserialize)]
struct MemberForm {
    #[serde(default)]
    person: String,
    #[serde(default)]
    csrf_token: Option<String>,
}

#[derive(Deserialize)]
struct TransferForm {
    #[serde(default)]
    new_owner: String,
    #[serde(default)]
    csrf_token: Option<String>,
}

#[derive(Deserialize)]
struct QuotaForm {
    #[serde(default)]
    quota_mb: String,
    #[serde(default)]
    csrf_token: Option<String>,
}

#[derive(Deserialize)]
struct DeleteProjectForm {
    /// The project id typed again: deleting a project and all its files is confirmed by name.
    #[serde(default)]
    confirm_name: String,
    #[serde(default)]
    csrf_token: Option<String>,
}

#[derive(Deserialize)]
struct IndexModeForm {
    #[serde(default)]
    mode: String,
    #[serde(default)]
    csrf_token: Option<String>,
}

#[derive(Deserialize)]
struct ProfileForm {
    #[serde(default)]
    chunk_strategy: String,
    #[serde(default)]
    text_model_id: String,
    #[serde(default)]
    image_model_id: String,
    #[serde(default)]
    csrf_token: Option<String>,
}

#[derive(Deserialize)]
struct ProjectConverterForm {
    #[serde(default)]
    converter_id: String,
    #[serde(default)]
    csrf_token: Option<String>,
}

#[derive(Deserialize)]
struct PurgeForm {
    #[serde(default)]
    autopurge_enabled: Option<String>,
    #[serde(default)]
    use_internal_purge: Option<String>,
    #[serde(default)]
    file_retention_days: String,
    #[serde(default)]
    project_retention_days: String,
    #[serde(default)]
    csrf_token: Option<String>,
}

fn hidden(name: &str, value: &str) -> String {
    format!("<input type=\"hidden\" name=\"{name}\" value=\"{}\">", escape_html(value))
}

fn page_response(status: StatusCode, html: String) -> Response {
    let mut r = app_shell::html(status, html);
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

fn redirect(to: &str) -> Response {
    (StatusCode::SEE_OTHER, [(header::LOCATION, to.to_string())]).into_response()
}

fn unauthenticated(err: &ToolError) -> Response {
    (StatusCode::UNAUTHORIZED, Json(json!({"error": err.code, "detail": err.message})))
        .into_response()
}

fn fmt_bytes(bytes: i64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes.max(0) as f64;
    if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.2} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

async fn usage_for(state: &AppState, project_id: &str) -> i64 {
    match state.stores.client(project_id).await {
        Ok(client) => crate::quota::used_bytes(&client).await.unwrap_or(0),
        Err(_) => 0,
    }
}

/// The deletion of a project and all its files: a modal that asks for the project name.
fn delete_modal_form(project: &str, csrf: &str) -> String {
    let p = escape_html(project);
    let id = format!("del-{p}");
    format!(
        "<form method=\"post\" action=\"/app/projects/{p}/delete\" class=\"col\">{}\
         <p>This deletes the project <strong>{p}</strong> and <strong>all its files</strong>. \
         Deleted projects can be restored for a while from Deleted projects.</p>\
         <div class=\"field\"><label for=\"{id}-name\">Type <code>{p}</code> to confirm</label>\
         <input id=\"{id}-name\" class=\"input\" name=\"confirm_name\" autocomplete=\"off\" required></div>\
         <div class=\"row\"><button type=\"submit\" class=\"btn danger\">Delete the project and its files</button>\
         <button type=\"button\" class=\"btn\" data-close>Cancel</button></div></form>",
        hidden("csrf_token", csrf)
    )
}

fn delete_modal(id: &str, project: &str, csrf: &str) -> String {
    format!(
        "{}{}",
        app_shell::modal_trigger(
            id,
            &format!("{} Delete project", app_shell::icon("trash")),
            "btn danger",
            "Delete the project and all its files"
        ),
        app_shell::modal_box(id, "Delete project", &delete_modal_form(project, csrf))
    )
}

/// The project dropdown: nothing to pick when the list is empty; choosing a project opens it.
fn project_picker(
    live: &[crate::storage::traits::Project],
    current: &str,
    norm: &str,
    admin_scope: bool,
    can_create: bool,
) -> String {
    if live.is_empty() {
        return if can_create {
            "<p class=\"muted\">No project yet. Create one above.</p>".to_string()
        } else {
            "<p class=\"muted\">You are not a member of any project yet.</p>".to_string()
        };
    }
    let mut opts = String::new();
    if current.is_empty() {
        opts.push_str("<option value=\"\" selected disabled>Choose a project</option>");
    }
    for p in live {
        let role = if p.owner == norm {
            "owner"
        } else if admin_scope {
            "admin view"
        } else {
            "member"
        };
        let sel = if p.id == current { " selected" } else { "" };
        opts.push_str(&format!(
            "<option value=\"{}\"{sel}>{} ({role})</option>",
            escape_html(&p.id),
            escape_html(&p.id)
        ));
    }
    format!(
        "<form method=\"get\" action=\"/app/home/open\" class=\"row\">\
         <label for=\"project-pick\">Project</label>\
         <select id=\"project-pick\" class=\"select\" name=\"project\" data-autosubmit>{opts}</select>\
         <button type=\"submit\" class=\"btn sm\">Open</button></form>"
    )
}

async fn open_project(
    State(s): State<ScreenState>,
    headers: HeaderMap,
    Query(q): Query<OpenQuery>,
) -> Response {
    if let Err(e) = resolve_person(&s.app.identity, &headers) {
        return unauthenticated(&e);
    }
    let id = q.project.trim();
    if crate::storage::admin::validate_project_id(id).is_ok() {
        redirect(&format!("/app/projects/{id}"))
    } else {
        redirect("/app/home")
    }
}

#[derive(Deserialize, Default)]
struct OpenQuery {
    #[serde(default)]
    project: String,
}

/// The options of a `<select>`: `(value, label)` pairs after the empty choice.
fn select_options(empty_label: &str, items: &[(String, String)]) -> String {
    let mut out = format!("<option value=\"\" selected>{}</option>", escape_html(empty_label));
    for (v, l) in items {
        out.push_str(&format!("<option value=\"{}\">{}</option>", escape_html(v), escape_html(l)));
    }
    out
}

fn labelled(label: &str, hint: &str, control: &str) -> String {
    format!(
        "<div class=\"field\"><label>{}</label>{control}<span class=\"muted\">{}</span></div>",
        escape_html(label),
        escape_html(hint)
    )
}

/// The New project form: one tab per family of settings, each with its default value.
async fn new_project_form(app: &AppState, person: &str, is_admin: bool, csrf: &str) -> String {
    let mut text_models = Vec::new();
    let mut image_models = Vec::new();
    if let Ok(reg) =
        crate::settings::Registry::of(app.admin.as_ref(), app.config.search.embedding.dimensions)
    {
        if let Ok(page) = reg.list_models("", "text_embedding", "").await {
            text_models = page.items.into_iter().map(|m| (m.model_id, m.name)).collect();
        }
        if let Ok(page) = reg.list_models("", "image_embedding", "").await {
            image_models = page.items.into_iter().map(|m| (m.model_id, m.name)).collect();
        }
    }
    let converters: Vec<(String, String)> = if is_admin {
        crate::tools::converters::list_converters(app, person, None)
            .await
            .ok()
            .and_then(|v| v["converters"].as_array().cloned())
            .unwrap_or_default()
            .iter()
            .map(|c| {
                (
                    c["converter_id"].as_str().unwrap_or_default().to_string(),
                    c["name"].as_str().unwrap_or_default().to_string(),
                )
            })
            .collect()
    } else {
        Vec::new()
    };
    let search_on = app.config.search.enabled;
    let default_mode = match app.config.search.default_index_mode.as_str() {
        "" => "none",
        m => m,
    };
    let mode = if search_on {
        labelled(
            "Search and indexing",
            "none: files are not indexed. bm25: keyword search. rag: vector search (needs an embedding model). both: keyword and vector.",
            &format!(
                "<select class=\"select\" name=\"index_mode\">{}</select>",
                ["none", "bm25", "rag", "both"]
                    .iter()
                    .map(|m| {
                        let sel = if *m == default_mode { " selected" } else { "" };
                        let tag = if *m == default_mode { " (default)" } else { "" };
                        format!("<option value=\"{m}\"{sel}>{m}{tag}</option>")
                    })
                    .collect::<String>()
            ),
        )
    } else {
        "<p class=\"muted\">Search is switched off for the whole server. A platform administrator can enable it in Settings, Search and Indexing.</p>".to_string()
    };
    let converter = if is_admin {
        labelled(
            "Document converter",
            "Turns PDF, Word and PowerPoint files into Markdown. Default: the platform default converter.",
            &format!(
                "<select class=\"select\" name=\"converter_id\">{}</select>",
                select_options("Platform default", &converters)
            ),
        )
    } else {
        "<p class=\"muted\">The project uses the platform default converter. A platform administrator can give it its own.</p>".to_string()
    };
    let backends: Vec<(String, String)> = crate::tools::backends::list_backends(app, person)
        .await
        .ok()
        .and_then(|v| v["backends"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .map(|b| {
            (
                b["id"].as_str().unwrap_or_default().to_string(),
                format!(
                    "{} ({})",
                    b["name"].as_str().unwrap_or_default(),
                    b["kind"].as_str().unwrap_or_default()
                ),
            )
        })
        .collect();
    let backend = if backends.is_empty() {
        "<p class=\"muted\">No storage backend is available to you. A platform administrator creates one in Storage and gives you access.</p>".to_string()
    } else {
        let only = backends.len() == 1;
        let options: String = backends
            .iter()
            .map(|(id, label)| {
                let sel = if only { " selected" } else { "" };
                format!(
                    "<option value=\"{}\"{sel}>{}</option>",
                    escape_html(id),
                    escape_html(label)
                )
            })
            .collect();
        let blank = if only {
            ""
        } else {
            "<option value=\"\" selected disabled>Choose a backend</option>"
        };
        labelled(
            "Storage",
            "Where the files of the project are kept. It cannot be changed later.",
            &format!(
                "<select class=\"select\" name=\"backend\" required>{blank}{options}</select>"
            ),
        )
    };
    let general = format!(
        "{}{backend}",
        labelled(
            "Project name",
            "Lowercase letters, digits and hyphens. It cannot be changed later.",
            "<input class=\"input\" type=\"text\" name=\"project_id\" required maxlength=\"64\" placeholder=\"medical-1\">",
        )
    );
    let indexing = format!(
        "{}{}{}",
        labelled(
            "Chunking",
            "How documents are cut for search. Default: the platform setting.",
            "<select class=\"select\" name=\"chunk_strategy\"><option value=\"\" selected>Platform default</option>\
                 <option value=\"fixed\">Fixed token window</option><option value=\"structural\">Structural (headings and sections)</option></select>",
        ),
        labelled(
            "Text embedding model",
            "Used by rag and both. Default: the default text embedding model of Models.",
            &format!(
                "<select class=\"select\" name=\"text_model_id\">{}</select>",
                select_options("Platform default", &text_models)
            ),
        ),
        labelled(
            "Image embedding model",
            "Optional: indexes the images found in documents.",
            &format!(
                "<select class=\"select\" name=\"image_model_id\">{}</select>",
                select_options("None", &image_models)
            ),
        ),
    );
    let retention = format!(
        "{}{}{}{}",
        labelled(
            "Storage quota (MiB)",
            "Empty means unlimited.",
            "<input class=\"input\" type=\"number\" min=\"1\" name=\"quota_mb\">",
        ),
        "<label class=\"check\"><input type=\"checkbox\" name=\"autopurge_enabled\" value=\"1\"> Purge old files automatically (off by default)</label>",
        labelled(
            "Keep deleted files for (days)",
            "Files in the trash older than this are removed.",
            "<input class=\"input\" type=\"number\" min=\"1\" name=\"file_retention_days\">",
        ),
        labelled(
            "Keep a deleted project for (days)",
            "A deleted project can be restored during this time.",
            "<input class=\"input\" type=\"number\" min=\"1\" name=\"project_retention_days\">",
        ),
    );
    format!(
        "<form method=\"post\" action=\"/app/projects/create\" class=\"col\">{csrf_input}\
         <div class=\"tabs\" data-tabs=\"np\">\
         <button type=\"button\" class=\"tab active\" data-tab=\"np-general\">General</button>\
         <button type=\"button\" class=\"tab\" data-tab=\"np-search\">Search</button>\
         <button type=\"button\" class=\"tab\" data-tab=\"np-indexing\">Indexing</button>\
         <button type=\"button\" class=\"tab\" data-tab=\"np-converter\">Converter</button>\
         <button type=\"button\" class=\"tab\" data-tab=\"np-retention\">Quota and purge</button></div>\
         <div id=\"np\">\
         <section class=\"panel active\" id=\"np-general\">{general}</section>\
         <section class=\"panel\" id=\"np-search\">{mode}</section>\
         <section class=\"panel\" id=\"np-indexing\">{indexing}</section>\
         <section class=\"panel\" id=\"np-converter\">{converter}</section>\
         <section class=\"panel\" id=\"np-retention\">{retention}</section></div>\
         <div><button type=\"submit\" class=\"btn primary\" data-tip=\"Create the project with these settings\">Create project</button></div></form>",
        csrf_input = hidden("csrf_token", csrf),
    )
}

async fn render_home(
    s: &ScreenState,
    person: &str,
    status: StatusCode,
    alert: Option<String>,
    show_all: bool,
) -> Response {
    let viewer = Viewer::load(&s.app, person).await;
    let is_admin = viewer.is_admin();
    let admin_scope = is_admin && show_all;
    let can_create = is_admin || s.app.allow_project_creation().await;
    let norm = normalize_email(person);

    let deleted: std::collections::HashSet<String> = s
        .app
        .admin
        .list_soft_deleted_projects()
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|(id, _)| id)
        .collect();

    let projects = if admin_scope {
        s.app.admin.list_all_projects().await.unwrap_or_default()
    } else {
        s.app.admin.list_projects_for(person).await.unwrap_or_default()
    };
    let live: Vec<_> = projects.into_iter().filter(|p| !deleted.contains(&p.id)).collect();
    let csrf = s.csrf.issue(person);

    let mut body = format!("<p class=\"muted\">Signed in as {}</p>", escape_html(person));

    if is_admin {
        let mine_cls = if !admin_scope { "btn sm primary" } else { "btn sm" };
        let all_cls = if admin_scope { "btn sm primary" } else { "btn sm" };
        body.push_str(&format!(
            "<div class=\"row\"><a class=\"{mine_cls}\" href=\"/app/home\">My projects</a>\
             <a class=\"{all_cls}\" href=\"/app/home?scope=all\">All projects (Admin)</a></div>"
        ));
    }

    let heading = if admin_scope { "All projects" } else { "Your projects" };
    let new_button = if can_create {
        format!(
            "{}{}",
            app_shell::modal_trigger(
                "m-new-project",
                &format!("{} New project", app_shell::icon("plus")),
                "btn primary",
                "Create a project"
            ),
            app_shell::modal_box(
                "m-new-project",
                "New project",
                &new_project_form(&s.app, person, is_admin, &csrf).await
            )
        )
    } else {
        String::new()
    };

    let list = if live.is_empty() {
        let hint = if can_create {
            "Create your first project with the New project button."
        } else {
            "You are not a member of any project yet."
        };
        app_shell::empty_state("folder", "No project yet", hint)
    } else {
        let trash_dir = s.app.safety.config().trash_dir.clone();
        let mut rows = String::new();
        let mut boxes = String::new();
        for p in &live {
            let (files, bytes) = match s.app.stores.client(&p.id).await {
                Ok(c) => crate::quota::disk_usage(&c, 1, &trash_dir)
                    .await
                    .map(|u| (u.file_count, u.used_bytes))
                    .unwrap_or((0, 0)),
                Err(_) => (0, 0),
            };
            let members = s.app.admin.list_members(&p.id).await.map(|m| m.len()).unwrap_or(0);
            let id = escape_html(&p.id);
            let can_delete = is_admin || p.owner == norm;
            let del_id = format!("m-del-{}", p.id);
            let delete = if can_delete {
                boxes.push_str(&app_shell::modal_box(
                    &del_id,
                    "Delete project",
                    &delete_modal_form(&p.id, &csrf),
                ));
                app_shell::modal_trigger(
                    &del_id,
                    &app_shell::icon("trash"),
                    "btn icon sm danger",
                    "Delete the project and all its files",
                )
            } else {
                String::new()
            };
            rows.push_str(&format!(
                "<tr><td><a href=\"/app/projects/{id}\"><strong>{id}</strong></a></td>\
                 <td>{}</td><td>{members}</td><td>{files}</td><td>{}</td>\
                 <td><div class=\"row\">\
                 <a class=\"btn icon sm ghost\" href=\"/app/projects/{id}\" data-tip=\"Open the project\" aria-label=\"Open the project\">{}</a>\
                 <a class=\"btn icon sm ghost\" href=\"/app/trash?mount_id={id}\" data-tip=\"Open the trash of the project\" aria-label=\"Trash of the project\">{}</a>\
                 {delete}</div></td></tr>",
                escape_html(&p.owner),
                escape_html(&fmt_bytes(bytes)),
                app_shell::icon("arrow-right"),
                app_shell::icon("folder"),
            ));
        }
        format!(
            "<div class=\"table-wrap\"><table><thead><tr><th>Project</th><th>Owner</th><th>Members</th>\
             <th>Files</th><th>Size</th><th>Actions</th></tr></thead><tbody>{rows}</tbody></table></div>{boxes}"
        )
    };
    body.push_str(&format!(
        "<div class=\"card\"><div class=\"card-h row\"><h2>{heading}</h2>{new_button}</div>\
         <div class=\"card-b\">{list}</div></div>"
    ));
    body.push_str("<script src=\"/app/assets/js/projects.js\" defer></script>");

    let html =
        app_shell::page(&viewer, Page { screen: Screen::Home, title: "Projects", body, alert });
    page_response(status, html)
}

async fn home_page(
    State(s): State<ScreenState>,
    headers: HeaderMap,
    Query(q): Query<HomeQuery>,
) -> Response {
    let (person, _) = match resolve_person(&s.app.identity, &headers) {
        Ok(p) => p,
        Err(e) => return unauthenticated(&e),
    };
    let show_all = q.scope.as_deref() == Some("all");
    render_home(&s, &person, StatusCode::OK, None, show_all).await
}

async fn create_project(
    State(s): State<ScreenState>,
    headers: HeaderMap,
    Form(f): Form<CreateProjectForm>,
) -> Response {
    let (person, source) = match resolve_person(&s.app.identity, &headers) {
        Ok(p) => p,
        Err(e) => return unauthenticated(&e),
    };
    if let Some(resp) = check_csrf(&s.csrf, source, &person, f.csrf_token.as_deref()) {
        return resp;
    }
    let id = f.project_id.trim();
    match admin::create_own_project(&s.app, &person, id, Some(f.backend.as_str())).await {
        Ok(p) => {
            let warnings = apply_creation_options(&s.app, &person, &p.id, &f).await;
            if warnings.is_empty() {
                redirect(&format!("/app/projects/{}", p.id))
            } else {
                let list = warnings.join(" ");
                render_project_tab(
                    &s,
                    &person,
                    &p.id,
                    StatusCode::OK,
                    Some(app_shell::alert(&format!(
                        "The project was created, but some options were not applied: {list}"
                    ))),
                    "settings",
                )
                .await
            }
        }
        Err(e) => {
            let st = StatusCode::from_u16(e.http_status()).unwrap_or(StatusCode::BAD_REQUEST);
            render_home(&s, &person, st, Some(app_shell::alert(&e.message)), false).await
        }
    }
}

/// The settings chosen in the New project form, applied one by one to the project just
/// created. A refusal never undoes the creation: it comes back as a sentence.
async fn apply_creation_options(
    app: &AppState,
    person: &str,
    id: &str,
    f: &CreateProjectForm,
) -> Vec<String> {
    let mut warnings = Vec::new();
    let mut note = |what: &str, e: ToolError| warnings.push(format!("{what}: {}.", e.message));
    let blank = |v: &str| v.trim().is_empty();
    if !blank(&f.quota_mb) {
        match f.quota_mb.trim().parse::<u32>() {
            Ok(n) if n > 0 => {
                if let Err(e) = admin::set_quota_for(app, person, id, Some(n)).await {
                    note("quota", e);
                }
            }
            _ => note("quota", ToolError::invalid_argument("must be a positive whole number")),
        }
    }
    let mode = f.index_mode.trim();
    if !mode.is_empty()
        && mode != "none"
        && let Err(e) = admin::set_index_mode_for(app, person, id, mode).await
    {
        note("search mode", e);
    }
    if !blank(&f.chunk_strategy) || !blank(&f.text_model_id) || !blank(&f.image_model_id) {
        let some = |v: &str| (!v.trim().is_empty()).then(|| serde_json::json!(v.trim()));
        if let Err(e) = crate::tools::profile::set_indexing_profile(
            app,
            person,
            id,
            some(&f.chunk_strategy),
            None,
            some(&f.text_model_id),
            some(&f.image_model_id),
        )
        .await
        {
            note("indexing profile", e);
        }
    }
    if !blank(&f.converter_id)
        && let Err(e) =
            crate::tools::converters::set_project_converter(app, person, id, f.converter_id.trim())
                .await
    {
        note("document converter", e);
    }
    let purge_on = f.autopurge_enabled.as_deref().is_some_and(|v| matches!(v, "1" | "true" | "on"));
    if purge_on || !blank(&f.file_retention_days) || !blank(&f.project_retention_days) {
        let days = |v: &str| v.trim().parse::<i64>().ok();
        if let Err(e) = admin::set_purge_config_for(
            app,
            person,
            id,
            purge_on,
            purge_on,
            days(&f.file_retention_days),
            days(&f.project_retention_days),
        )
        .await
        {
            note("auto purge", e);
        }
    }
    warnings
}

async fn render_project(
    s: &ScreenState,
    person: &str,
    mount_id: &str,
    status: StatusCode,
    alert: Option<String>,
) -> Response {
    render_project_tab(s, person, mount_id, status, alert, "files").await
}

async fn render_project_tab(
    s: &ScreenState,
    person: &str,
    mount_id: &str,
    status: StatusCode,
    alert: Option<String>,
    active_tab: &str,
) -> Response {
    let viewer = Viewer::load(&s.app, person).await;
    let is_admin = viewer.is_admin();
    let Some(project) = (match s.app.admin.get_project(mount_id).await {
        Ok(p) => p,
        Err(e) => {
            let st =
                StatusCode::from_u16(e.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            return page_response(
                st,
                app_shell::page(
                    &viewer,
                    Page {
                        screen: Screen::Home,
                        title: "Project",
                        body: String::new(),
                        alert: Some(app_shell::alert(&e.message)),
                    },
                ),
            );
        }
    }) else {
        return page_response(
            StatusCode::NOT_FOUND,
            app_shell::page(
                &viewer,
                Page {
                    screen: Screen::Home,
                    title: "Project not found",
                    body: app_shell::empty_state(
                        "folder",
                        "Project not found",
                        "This project does not exist.",
                    ),
                    alert,
                },
            ),
        );
    };

    let is_member = s.app.admin.is_member(mount_id, person).await.unwrap_or(false);
    if !is_member && !is_admin {
        return page_response(
            StatusCode::FORBIDDEN,
            app_shell::page(
                &viewer,
                Page {
                    screen: Screen::Home,
                    title: "Access denied",
                    body: app_shell::empty_state(
                        "key",
                        "Access denied",
                        "You are not a member of this project.",
                    ),
                    alert: Some(app_shell::alert("You are not a member of this project.")),
                },
            ),
        );
    }

    let norm = normalize_email(person);
    let is_owner = project.owner == norm;
    let can_manage = is_owner || is_admin;
    let is_soft_deleted = s
        .app
        .admin
        .list_soft_deleted_projects()
        .await
        .unwrap_or_default()
        .iter()
        .any(|(id, _)| id == mount_id);
    let used = usage_for(&s.app, mount_id).await;
    let quota_str = project.quota_bytes.map(fmt_bytes).unwrap_or_else(|| "Unlimited".to_string());
    let members = s.app.admin.list_members(mount_id).await.unwrap_or_default();
    let csrf = s.csrf.issue(person);
    let mid_esc = escape_html(mount_id);

    let mut body = String::new();

    // The settings cards are built first: the indexing profile belongs to the overview.
    let (settings_card, profile_card) = if can_manage {
        render_project_settings(&s.app, person, mount_id, &project, &csrf, is_admin).await
    } else {
        (String::new(), String::new())
    };

    // Overview card
    body.push_str(&format!(
        "<div class=\"card\"><div class=\"card-h\"><h2>Project overview</h2></div><div class=\"card-b col\">\
         <p><strong>Owner:</strong> {} &middot; <strong>Storage:</strong> {} / {} &middot; <strong>Created:</strong> {}</p>\
         </div></div>",
        escape_html(&project.owner),
        escape_html(&fmt_bytes(used)),
        escape_html(&quota_str),
        escape_html(&project.created_at),
    ));

    body.push_str(&profile_card);
    let overview = std::mem::take(&mut body);

    // Files section (mounted for live projects and members; soft deleted shows restore notice)
    if is_soft_deleted {
        body.push_str(
            "<div class=\"card\"><div class=\"card-h\"><h2>Files</h2></div><div class=\"card-b col\">\
             <p class=\"muted\">This project is soft deleted. Restore it from <a href=\"/app/deleted-projects\">Deleted projects</a> before browsing files.</p>\
             </div></div>",
        );
    } else if is_member {
        let search_on = s.app.config.search.enabled;
        let search_opt =
            if search_on { "<option value=\"search\">Indexed search</option>" } else { "" };
        body.push_str(&format!(
            "<div class=\"card\" id=\"files-panel\" data-mount=\"{mid_esc}\" data-search-enabled=\"{search_on}\">\
             <div class=\"card-h row\"><h2>Files</h2>\
             <a id=\"exp-zip-link\" class=\"btn sm\" data-tip=\"Download the root folder and everything in it as one zip file\" href=\"/api/fs/{mid_esc}/download-zip?path=%2F\">Download folder (.zip)</a>\
             </div><div class=\"card-b col\">\
             <div id=\"exp-alert\"></div>\
             <div id=\"exp-breadcrumb\" class=\"row\"></div>\
             <div id=\"exp-drop-zone\" class=\"card\"><div class=\"card-b col\">\
             <label for=\"exp-upload-input\">Upload files (drag and drop or pick multiple, max 128 MiB per request)</label>\
             <input id=\"exp-upload-input\" class=\"input\" type=\"file\" multiple>\
             </div></div>\
             <div class=\"row\">\
             <button type=\"button\" id=\"exp-mkdir-btn\" class=\"btn sm\" data-tip=\"Create a folder in the folder shown above; a slash in the name makes sub folders\">New folder</button>\
             <form id=\"exp-search-form\" class=\"row\">\
             <select id=\"exp-search-mode\" class=\"select\">\
             <option value=\"glob\">File name (glob)</option>\
             <option value=\"grep\">Content (grep)</option>\
             {search_opt}</select>\
             <input id=\"exp-search-query\" class=\"input\" type=\"text\" placeholder=\"Search this project\" required>\
             <button type=\"submit\" class=\"btn sm\" data-tip=\"Search this project with the chosen mode\">Search</button></form>\
             </div>\
             <div id=\"exp-search-results\"></div>\
             <div id=\"exp-bulk\" class=\"row bulk-bar\" hidden>\
             <strong id=\"exp-bulk-count\" aria-live=\"polite\">0 selected</strong>\
             <button type=\"button\" class=\"btn sm ghost\" data-bulk=\"clear\" data-tip=\"Untick every item\">Clear</button>\
             <button type=\"button\" class=\"btn sm danger\" data-bulk=\"delete\" data-tip=\"Move the selected items to the trash\">Delete</button>\
             <button type=\"button\" class=\"btn sm\" data-bulk=\"info\" data-tip=\"Count the files, the size and the state of the metadata of the selection\">Info</button>\
             <button type=\"button\" class=\"btn sm\" data-bulk=\"download\" data-tip=\"Download the selected items together as one zip file\">Download all</button>\
             <button type=\"button\" class=\"btn sm\" data-bulk=\"move\" data-tip=\"Move the selected items to another folder\">Move</button>\
             <button type=\"button\" class=\"btn sm\" data-bulk=\"reconvert\" data-tip=\"Convert the selected documents to Markdown again\">Reconvert</button>\
             <button type=\"button\" class=\"btn sm\" data-bulk=\"reindex\" data-tip=\"Rebuild the search entries of the selected files now\">Recalculate search</button>\
             </div>\
             <div class=\"table-wrap\"><table><thead><tr>\
             <th class=\"sel-col\"><input type=\"checkbox\" id=\"exp-select-all\" aria-label=\"Select all the items shown\" data-tip=\"Select every item shown in this folder\"></th>\
             <th>Name</th><th>Size</th><th class=\"mtime-col\">Modified</th><th>Actions</th>\
             </tr></thead><tbody id=\"exp-tbody\"></tbody></table></div>\
             </div></div>\
             <script src=\"/app/assets/js/conversion.js\" defer></script>\
             <script src=\"/app/assets/js/explorer.js\" defer></script>\
             <script src=\"/app/assets/js/folderpicker.js\" defer></script>"
        ));
    } else {
        body.push_str(
            "<div class=\"card\"><div class=\"card-h\"><h2>Files</h2></div><div class=\"card-b col\">\
             <p class=\"muted\">Platform administrator view: you can manage members, quota and deletion without access to project files. Add yourself as a member to browse files.</p>\
             </div></div>",
        );
    }

    let files = std::mem::take(&mut body);

    // Members table
    let mut member_rows = String::new();
    for m in &members {
        let remove_cell = if can_manage && m.role != "owner" {
            format!(
                "<form method=\"post\" action=\"/app/projects/{mid_esc}/members/remove\" class=\"inline\">{}{}\
                 <button type=\"submit\" class=\"btn sm danger\" data-tip=\"Remove this person from the project; the files stay\">Remove</button></form>",
                hidden("csrf_token", &csrf),
                hidden("person", &m.person)
            )
        } else {
            String::new()
        };
        member_rows.push_str(&format!(
            "<tr><td>{}</td><td><span class=\"badge\">{}</span></td><td>{}</td><td>{remove_cell}</td></tr>",
            escape_html(&m.person),
            escape_html(&m.role),
            escape_html(&m.added_by),
        ));
    }
    let mut members_card = format!(
        "<div class=\"card\"><div class=\"card-h\"><h2>Members ({})</h2></div><div class=\"card-b col\">\
         <div class=\"table-wrap\"><table><thead><tr>\
         <th>Person</th><th>Role</th><th>Added by</th><th>Action</th>\
         </tr></thead><tbody>{member_rows}</tbody></table></div>",
        members.len()
    );
    if can_manage {
        members_card.push_str(&format!(
            "<form method=\"post\" action=\"/app/projects/{mid_esc}/members/add\" class=\"row\">{}\
             <input class=\"input\" type=\"email\" name=\"person\" required placeholder=\"member@example.com\">\
             <button type=\"submit\" class=\"btn primary\" data-tip=\"Give this person access to the files of the project\">Add member</button></form>\
             <form method=\"post\" action=\"/app/projects/{mid_esc}/transfer\" class=\"row\">{}\
             <input class=\"input\" type=\"email\" name=\"new_owner\" required placeholder=\"new-owner@example.com\">\
             <button type=\"submit\" class=\"btn\" data-tip=\"Make this person the owner; you stay a member\">Transfer ownership</button></form>",
            hidden("csrf_token", &csrf),
            hidden("csrf_token", &csrf),
        ));
    }
    members_card.push_str("</div></div>");
    body.push_str(&members_card);

    let members_html = std::mem::take(&mut body);

    // Project settings card (search & indexing, profile, document converter, auto purge)
    body.push_str(&settings_card);

    let settings_html = std::mem::take(&mut body);

    // Owner/admin management card (quota & delete)
    if can_manage {
        let current_mb =
            project.quota_bytes.map(|b| (b / (1024 * 1024)).to_string()).unwrap_or_default();
        let delete_confirm = delete_modal("delete-project-modal", mount_id, &csrf);
        body.push_str(&format!(
            "<div class=\"card\"><div class=\"card-h\"><h2>Quota and deletion</h2></div><div class=\"card-b col\">\
             <form method=\"post\" action=\"/app/projects/{mid_esc}/quota\" class=\"row\">{}\
             <label for=\"quota-mb\">Quota (MiB, empty for unlimited)</label>\
             <input id=\"quota-mb\" class=\"input\" type=\"number\" name=\"quota_mb\" min=\"1\" value=\"{}\">\
             <button type=\"submit\" class=\"btn\" data-tip=\"Save the storage limit of this project\">Save quota</button></form>\
             <div>{delete_confirm}</div></div></div>",
            hidden("csrf_token", &csrf),
            escape_html(&current_mb),
        ));
    }

    let quota_html = std::mem::take(&mut body);

    let mut tab_defs: Vec<(&str, &str, String)> = vec![("files", "Files", files)];
    tab_defs.push(("members", "Members", members_html));
    if can_manage {
        tab_defs.push(("settings", "Settings", settings_html));
        tab_defs.push(("quota", "Quota and deletion", quota_html));
    }
    tab_defs.push(("overview", "Overview", overview));
    let mut tabs = String::new();
    let mut panels = String::new();
    for (id, label, html) in &tab_defs {
        let on = if *id == active_tab { " active" } else { "" };
        tabs.push_str(&format!(
            "<button type=\"button\" class=\"tab{on}\" data-tab=\"pt-{id}\">{label}</button>"
        ));
        panels.push_str(&format!("<section class=\"panel{on}\" id=\"pt-{id}\">{html}</section>"));
    }
    let links = format!(
        "<div class=\"row\"><a class=\"btn sm\" data-tip=\"Open the trash of this project\" href=\"/app/trash?mount_id={mid_esc}\">Trash</a>\
</div>"
    );
    let all = if is_admin {
        s.app.admin.list_all_projects().await.unwrap_or_default()
    } else {
        s.app.admin.list_projects_for(person).await.unwrap_or_default()
    };
    let deleted_ids: std::collections::HashSet<String> = s
        .app
        .admin
        .list_soft_deleted_projects()
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    let live: Vec<_> = all.into_iter().filter(|p| !deleted_ids.contains(&p.id)).collect();
    let picker = project_picker(&live, mount_id, &norm, is_admin, false);
    let body = format!(
        "{picker}{links}<div class=\"tabs\" data-tabs=\"pt\">{tabs}</div><div id=\"pt\">{panels}</div>\
         <script src=\"/app/assets/js/projects.js\" defer></script>"
    );

    let title = format!("Project: {mount_id}");
    let html = app_shell::page(&viewer, Page { screen: Screen::Home, title: &title, body, alert });
    page_response(status, html)
}

async fn project_page(
    State(s): State<ScreenState>,
    Path(mount_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let (person, _) = match resolve_person(&s.app.identity, &headers) {
        Ok(p) => p,
        Err(e) => return unauthenticated(&e),
    };
    render_project(&s, &person, &mount_id, StatusCode::OK, None).await
}

async fn add_member(
    State(s): State<ScreenState>,
    Path(mount_id): Path<String>,
    headers: HeaderMap,
    Form(f): Form<MemberForm>,
) -> Response {
    let (person, source) = match resolve_person(&s.app.identity, &headers) {
        Ok(p) => p,
        Err(e) => return unauthenticated(&e),
    };
    if let Some(resp) = check_csrf(&s.csrf, source, &person, f.csrf_token.as_deref()) {
        return resp;
    }
    match admin::add_member_for(&s.app, &person, &mount_id, &f.person).await {
        Ok(m) => {
            render_project_tab(
                &s,
                &person,
                &mount_id,
                StatusCode::OK,
                Some(app_shell::alert(&format!("Added {} to {}.", m.person, mount_id))),
                "members",
            )
            .await
        }
        Err(e) => {
            let st = StatusCode::from_u16(e.http_status()).unwrap_or(StatusCode::BAD_REQUEST);
            render_project_tab(
                &s,
                &person,
                &mount_id,
                st,
                Some(app_shell::alert(&e.message)),
                "members",
            )
            .await
        }
    }
}

async fn remove_member(
    State(s): State<ScreenState>,
    Path(mount_id): Path<String>,
    headers: HeaderMap,
    Form(f): Form<MemberForm>,
) -> Response {
    let (person, source) = match resolve_person(&s.app.identity, &headers) {
        Ok(p) => p,
        Err(e) => return unauthenticated(&e),
    };
    if let Some(resp) = check_csrf(&s.csrf, source, &person, f.csrf_token.as_deref()) {
        return resp;
    }
    match admin::remove_member_for(&s.app, &person, &mount_id, &f.person).await {
        Ok(()) => {
            render_project_tab(
                &s,
                &person,
                &mount_id,
                StatusCode::OK,
                Some(app_shell::alert(&format!("Removed {} from {}.", f.person.trim(), mount_id))),
                "members",
            )
            .await
        }
        Err(e) => {
            let st = StatusCode::from_u16(e.http_status()).unwrap_or(StatusCode::BAD_REQUEST);
            render_project_tab(
                &s,
                &person,
                &mount_id,
                st,
                Some(app_shell::alert(&e.message)),
                "members",
            )
            .await
        }
    }
}

async fn transfer_owner(
    State(s): State<ScreenState>,
    Path(mount_id): Path<String>,
    headers: HeaderMap,
    Form(f): Form<TransferForm>,
) -> Response {
    let (person, source) = match resolve_person(&s.app.identity, &headers) {
        Ok(p) => p,
        Err(e) => return unauthenticated(&e),
    };
    if let Some(resp) = check_csrf(&s.csrf, source, &person, f.csrf_token.as_deref()) {
        return resp;
    }
    match admin::transfer_owner_for(&s.app, &person, &mount_id, &f.new_owner).await {
        Ok(p) => {
            render_project_tab(
                &s,
                &person,
                &mount_id,
                StatusCode::OK,
                Some(app_shell::alert(&format!("Ownership transferred to {}.", p.owner))),
                "members",
            )
            .await
        }
        Err(e) => {
            let st = StatusCode::from_u16(e.http_status()).unwrap_or(StatusCode::BAD_REQUEST);
            render_project_tab(
                &s,
                &person,
                &mount_id,
                st,
                Some(app_shell::alert(&e.message)),
                "members",
            )
            .await
        }
    }
}

async fn set_quota(
    State(s): State<ScreenState>,
    Path(mount_id): Path<String>,
    headers: HeaderMap,
    Form(f): Form<QuotaForm>,
) -> Response {
    let (person, source) = match resolve_person(&s.app.identity, &headers) {
        Ok(p) => p,
        Err(e) => return unauthenticated(&e),
    };
    if let Some(resp) = check_csrf(&s.csrf, source, &person, f.csrf_token.as_deref()) {
        return resp;
    }
    let raw = f.quota_mb.trim();
    let max_mb = if raw.is_empty() {
        None
    } else {
        match raw.parse::<u32>() {
            Ok(n) if n > 0 => Some(n),
            _ => {
                return render_project_tab(
                    &s,
                    &person,
                    &mount_id,
                    StatusCode::BAD_REQUEST,
                    Some(app_shell::alert(
                        "Quota must be a positive whole number of MiB, or empty for unlimited.",
                    )),
                    "quota",
                )
                .await;
            }
        }
    };
    match admin::set_quota_for(&s.app, &person, &mount_id, max_mb).await {
        Ok(_) => {
            render_project_tab(
                &s,
                &person,
                &mount_id,
                StatusCode::OK,
                Some(app_shell::alert("Project quota saved.")),
                "quota",
            )
            .await
        }
        Err(e) => {
            let st = StatusCode::from_u16(e.http_status()).unwrap_or(StatusCode::BAD_REQUEST);
            render_project_tab(
                &s,
                &person,
                &mount_id,
                st,
                Some(app_shell::alert(&e.message)),
                "quota",
            )
            .await
        }
    }
}

async fn delete_project(
    State(s): State<ScreenState>,
    Path(mount_id): Path<String>,
    headers: HeaderMap,
    Form(f): Form<DeleteProjectForm>,
) -> Response {
    let (person, source) = match resolve_person(&s.app.identity, &headers) {
        Ok(p) => p,
        Err(e) => return unauthenticated(&e),
    };
    if let Some(resp) = check_csrf(&s.csrf, source, &person, f.csrf_token.as_deref()) {
        return resp;
    }
    if f.confirm_name.trim() != mount_id {
        return render_project_tab(
            &s,
            &person,
            &mount_id,
            StatusCode::BAD_REQUEST,
            Some(app_shell::alert("Type the project name to confirm the deletion.")),
            "quota",
        )
        .await;
    }
    match admin::delete_project_for(&s.app, &person, &mount_id).await {
        Ok(()) => redirect("/app/home"),
        Err(e) if e.code == code::FORBIDDEN => {
            render_project(
                &s,
                &person,
                &mount_id,
                StatusCode::FORBIDDEN,
                Some(app_shell::alert(&e.message)),
            )
            .await
        }
        Err(e) => {
            let st = StatusCode::from_u16(e.http_status()).unwrap_or(StatusCode::BAD_REQUEST);
            render_project(&s, &person, &mount_id, st, Some(app_shell::alert(&e.message))).await
        }
    }
}

async fn render_project_settings(
    app: &AppState,
    person: &str,
    mount_id: &str,
    project: &crate::storage::traits::Project,
    csrf: &str,
    is_admin: bool,
) -> (String, String) {
    let mid_esc = escape_html(mount_id);
    let search_enabled = app.config.search.enabled;
    let cur_mode = project.index_mode.to_string();
    let mut mode_opts = String::new();
    for (val, label) in [
        ("none", "none (indexing off)"),
        ("bm25", "bm25 (keyword search)"),
        ("rag", "rag (vector embeddings)"),
        ("both", "both (hybrid keyword + vectors)"),
    ] {
        let sel = if val == cur_mode { " selected" } else { "" };
        mode_opts.push_str(&format!("<option value=\"{val}\"{sel}>{label}</option>"));
    }

    let search_hint = if search_enabled {
        let recalc = if project.index_mode.needs_embedding() {
            format!(
                "<form method=\"post\" action=\"/app/projects/{mid_esc}/settings/recalculate\" class=\"inline\">{}\
                 <button type=\"submit\" class=\"btn sm\" data-tip=\"Rebuild every vector of the project with its current models\">Recalculate vectors</button></form>",
                hidden("csrf_token", csrf)
            )
        } else {
            String::new()
        };
        format!(
            "<form method=\"post\" action=\"/app/projects/{mid_esc}/settings/index-mode\" class=\"row\">{}\
             <label for=\"idx-mode\">Search &amp; indexing mode</label>\
             <select id=\"idx-mode\" class=\"select\" name=\"mode\">{mode_opts}</select>\
             <button type=\"submit\" class=\"btn primary\" data-tip=\"Save how this project is indexed for search\">Save search mode</button></form>{recalc}",
            hidden("csrf_token", csrf),
        )
    } else {
        "<p class=\"muted\">Search is currently disabled platform wide. Ask a platform administrator to enable <strong>Search &amp; Indexing</strong> in <a href=\"/app/settings\">Settings</a> and restart FSA.</p>".to_string()
    };

    let profile = crate::tools::profile::get_indexing_profile(app, person, mount_id).await.ok();
    let cur_strat = profile
        .as_ref()
        .and_then(|v| v.pointer("/chunking/strategy"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let cur_text_model = profile
        .as_ref()
        .and_then(|v| v.pointer("/text_model/model_id"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let cur_img_model = profile
        .as_ref()
        .and_then(|v| v.pointer("/image_model/model_id"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");

    let mut text_models = Vec::new();
    let mut img_models = Vec::new();
    if let Ok(reg) =
        crate::settings::Registry::of(app.admin.as_ref(), app.config.search.embedding.dimensions)
    {
        if let Ok(page) = reg.list_models("", "text_embedding", "").await {
            text_models = page.items;
        }
        if let Ok(page) = reg.list_models("", "image_embedding", "").await {
            img_models = page.items;
        }
    }
    let mut strat_opts = format!(
        "<option value=\"\"{}>Platform default</option>",
        if cur_strat.is_empty() { " selected" } else { "" }
    );
    for (v, l) in
        [("fixed", "Fixed token window"), ("structural", "Structural (headings & sections)")]
    {
        let sel = if cur_strat == v { " selected" } else { "" };
        strat_opts.push_str(&format!("<option value=\"{v}\"{sel}>{l}</option>"));
    }
    let mut text_opts = format!(
        "<option value=\"\"{}>Platform default</option>",
        if cur_text_model.is_empty() { " selected" } else { "" }
    );
    for m in &text_models {
        let sel = if cur_text_model == m.model_id { " selected" } else { "" };
        text_opts.push_str(&format!(
            "<option value=\"{}\"{sel}>{}</option>",
            escape_html(&m.model_id),
            escape_html(&m.name)
        ));
    }
    let mut img_opts = format!(
        "<option value=\"\"{}>None</option>",
        if cur_img_model.is_empty() { " selected" } else { "" }
    );
    for m in &img_models {
        let sel = if cur_img_model == m.model_id { " selected" } else { "" };
        img_opts.push_str(&format!(
            "<option value=\"{}\"{sel}>{}</option>",
            escape_html(&m.model_id),
            escape_html(&m.name)
        ));
    }
    let recalc_html = recalc_card(app, person, mount_id).await;
    let profile_html = format!(
        "<form method=\"post\" action=\"/app/projects/{mid_esc}/settings/profile\" class=\"col\">{}\
         <div class=\"row\">\
         <div class=\"field\"><label for=\"prof-strat\">Chunking strategy</label>\
         <select id=\"prof-strat\" class=\"select\" name=\"chunk_strategy\">{strat_opts}</select></div>\
         <div class=\"field\"><label for=\"prof-text\">Text embedding model</label>\
         <select id=\"prof-text\" class=\"select\" name=\"text_model_id\">{text_opts}</select></div>\
         <div class=\"field\"><label for=\"prof-img\">Image embedding model</label>\
         <select id=\"prof-img\" class=\"select\" name=\"image_model_id\">{img_opts}</select></div>\
         </div>\
         <div><button type=\"submit\" class=\"btn\" data-tip=\"Save the chunking and the models used to index this project\">Save indexing profile</button></div></form>{recalc_html}",
        hidden("csrf_token", csrf)
    );

    let conv_html = if is_admin {
        let cur_conv = crate::tools::converters::get_project_converter(app, person, mount_id)
            .await
            .ok()
            .and_then(|v| {
                v.pointer("/converter/converter_id")
                    .and_then(serde_json::Value::as_str)
                    .map(String::from)
            })
            .unwrap_or_default();
        let all_convs = crate::tools::converters::list_converters(app, person, None)
            .await
            .ok()
            .and_then(|v| v["converters"].as_array().cloned())
            .unwrap_or_default();
        let mut opts = format!(
            "<option value=\"\"{}>Platform default</option>",
            if cur_conv.is_empty() { " selected" } else { "" }
        );
        for c in &all_convs {
            let cid = c["converter_id"].as_str().unwrap_or_default();
            let cname = c["name"].as_str().unwrap_or_default();
            let sel = if cid == cur_conv { " selected" } else { "" };
            opts.push_str(&format!(
                "<option value=\"{}\"{sel}>{}</option>",
                escape_html(cid),
                escape_html(cname)
            ));
        }
        format!(
            "<form method=\"post\" action=\"/app/projects/{mid_esc}/settings/converter\" class=\"row\">{}\
             <label for=\"proj-conv\">Document converter</label>\
             <select id=\"proj-conv\" class=\"select\" name=\"converter_id\">{opts}</select>\
             <button type=\"submit\" class=\"btn\" data-tip=\"Save the document converter of this project\">Save converter</button></form>",
            hidden("csrf_token", csrf)
        )
    } else {
        String::new()
    };

    let purge = app.admin.get_purge_config(mount_id).await.unwrap_or_default();
    let ap_chk = if purge.autopurge_enabled { " checked" } else { "" };
    let ip_chk = if purge.use_internal_purge { " checked" } else { "" };
    let file_days = purge.file_retention_days.map(|d| d.to_string()).unwrap_or_default();
    let proj_days = purge.project_retention_days.map(|d| d.to_string()).unwrap_or_default();
    let purge_html = format!(
        "<form method=\"post\" action=\"/app/projects/{mid_esc}/settings/purge\" class=\"col\">{}\
         <div class=\"row\">\
         <label class=\"check\"><input type=\"checkbox\" name=\"autopurge_enabled\" value=\"1\"{ap_chk}> Enable auto purge</label>\
         <label class=\"check\"><input type=\"checkbox\" name=\"use_internal_purge\" value=\"1\"{ip_chk}> Run inside background sweep</label>\
         </div>\
         <div class=\"row\">\
         <div class=\"field\"><label for=\"purge-file-days\">File retention (days, optional)</label>\
         <input id=\"purge-file-days\" class=\"input\" type=\"number\" min=\"1\" name=\"file_retention_days\" value=\"{}\"></div>\
         <div class=\"field\"><label for=\"purge-proj-days\">Project retention (days, optional)</label>\
         <input id=\"purge-proj-days\" class=\"input\" type=\"number\" min=\"1\" name=\"project_retention_days\" value=\"{}\"></div>\
         </div>\
         <div><button type=\"submit\" class=\"btn\" data-tip=\"Save when old files and trash are removed automatically\">Save auto purge</button></div></form>",
        hidden("csrf_token", csrf),
        escape_html(&file_days),
        escape_html(&proj_days),
    );

    (
        format!(
            "<div class=\"card\"><div class=\"card-h\"><h2>Project settings</h2></div>\
             <div class=\"card-b col\">{search_hint}{conv_html}{purge_html}</div></div>"
        ),
        format!(
            "<div class=\"card\"><div class=\"card-h row\"><h2>Indexing profile</h2>{}</div>\
             <div class=\"card-b col\">{profile_html}</div></div>",
            app_shell::tip(
                "Chunking and embedding models this project is indexed with. Empty fields follow the server defaults set in Models. Changing a model marks the vectors out of date until they are recalculated."
            )
        ),
    )
}

async fn set_index_mode(
    State(s): State<ScreenState>,
    Path(mount_id): Path<String>,
    headers: HeaderMap,
    Form(f): Form<IndexModeForm>,
) -> Response {
    let (person, source) = match resolve_person(&s.app.identity, &headers) {
        Ok(p) => p,
        Err(e) => return unauthenticated(&e),
    };
    if let Some(resp) = check_csrf(&s.csrf, source, &person, f.csrf_token.as_deref()) {
        return resp;
    }
    match admin::set_index_mode_for(&s.app, &person, &mount_id, f.mode.trim()).await {
        Ok(v) => {
            let reindex = v["reindex_started"].as_bool() == Some(true);
            let msg = if reindex {
                format!("Search mode saved ({}); reindexing started.", f.mode.trim())
            } else {
                format!("Search mode saved ({}).", f.mode.trim())
            };
            render_project_tab(
                &s,
                &person,
                &mount_id,
                StatusCode::OK,
                Some(app_shell::notice(&msg)),
                "settings",
            )
            .await
        }
        Err(e) => {
            let st = StatusCode::from_u16(e.http_status()).unwrap_or(StatusCode::BAD_REQUEST);
            render_project_tab(
                &s,
                &person,
                &mount_id,
                st,
                Some(app_shell::alert(&e.message)),
                "settings",
            )
            .await
        }
    }
}

async fn recalculate_vectors(
    State(s): State<ScreenState>,
    Path(mount_id): Path<String>,
    headers: HeaderMap,
    Form(f): Form<DeleteProjectForm>,
) -> Response {
    let (person, source) = match resolve_person(&s.app.identity, &headers) {
        Ok(p) => p,
        Err(e) => return unauthenticated(&e),
    };
    if let Some(resp) = check_csrf(&s.csrf, source, &person, f.csrf_token.as_deref()) {
        return resp;
    }
    match crate::tools::recalc::recalculate_start(&s.app, &person, &mount_id, "").await {
        Ok(_) => {
            render_project_tab(
                &s,
                &person,
                &mount_id,
                StatusCode::OK,
                Some(app_shell::notice("Vector recalculation started for this project.")),
                "settings",
            )
            .await
        }
        Err(e) => {
            let st = StatusCode::from_u16(e.http_status()).unwrap_or(StatusCode::BAD_REQUEST);
            render_project_tab(
                &s,
                &person,
                &mount_id,
                st,
                Some(app_shell::alert(&e.message)),
                "settings",
            )
            .await
        }
    }
}

/// The vectors of a project and the button that rebuilds them: after a change of model they are
/// out of date, and nothing rebuilds them by itself (SPEC-0140 R5).
async fn recalc_card(app: &AppState, person: &str, mount_id: &str) -> String {
    let Ok(status) = crate::tools::recalc::recalculate_status(app, person, mount_id).await else {
        return String::new();
    };
    let stale = status["vectors_out_of_date"] == true;
    let job = status["job"].as_object();
    let running =
        job.and_then(|j| j.get("state")).and_then(serde_json::Value::as_str) == Some("running");
    let last = match job {
        Some(j) => {
            let state = j.get("state").and_then(serde_json::Value::as_str).unwrap_or("");
            let progress = j.get("progress").and_then(|p| {
                Some(format!("{} of {}", p.get("done")?.as_i64()?, p.get("total")?.as_i64()?))
            });
            let reason = j.get("reason").and_then(serde_json::Value::as_str).unwrap_or("");
            format!(
                "<p class=\"small\">Last recalculation: <strong>{}</strong>{}{}</p>",
                escape_html(state),
                progress.map(|p| format!(" ({})", escape_html(&p))).unwrap_or_default(),
                if reason.is_empty() {
                    String::new()
                } else {
                    format!(", {}", escape_html(reason))
                }
            )
        }
        None => String::new(),
    };
    let lead = if stale {
        "<p class=\"muted\">The vectors of this project are out of date: a model changed since they were made. Search by meaning uses the old ones until they are rebuilt.</p>"
    } else {
        "<p class=\"muted\">The vectors are up to date. Rebuild them to apply a new model to the files already indexed.</p>"
    };
    let button = if running {
        "<p class=\"small\">A recalculation is running. Reload the page to follow it.</p>"
            .to_string()
    } else {
        "<p class=\"small\">The Recalculate vectors button is next to the search mode, in the project settings.</p>".to_string()
    };
    format!("<div class=\"col\"><h3>Vectors</h3>{lead}{last}{button}</div>")
}

async fn set_profile(
    State(s): State<ScreenState>,
    Path(mount_id): Path<String>,
    headers: HeaderMap,
    Form(f): Form<ProfileForm>,
) -> Response {
    let (person, source) = match resolve_person(&s.app.identity, &headers) {
        Ok(p) => p,
        Err(e) => return unauthenticated(&e),
    };
    if let Some(resp) = check_csrf(&s.csrf, source, &person, f.csrf_token.as_deref()) {
        return resp;
    }
    let to_val = |raw: &str| {
        let t = raw.trim();
        if t.is_empty() {
            Some(serde_json::Value::Null)
        } else {
            Some(serde_json::Value::String(t.to_string()))
        }
    };
    match crate::tools::profile::set_indexing_profile(
        &s.app,
        &person,
        &mount_id,
        to_val(&f.chunk_strategy),
        None,
        to_val(&f.text_model_id),
        to_val(&f.image_model_id),
    )
    .await
    {
        Ok(_) => {
            render_project_tab(
                &s,
                &person,
                &mount_id,
                StatusCode::OK,
                Some(app_shell::notice("Indexing profile saved.")),
                "overview",
            )
            .await
        }
        Err(e) => {
            let st = StatusCode::from_u16(e.http_status()).unwrap_or(StatusCode::BAD_REQUEST);
            render_project_tab(
                &s,
                &person,
                &mount_id,
                st,
                Some(app_shell::alert(&e.message)),
                "overview",
            )
            .await
        }
    }
}

async fn set_converter(
    State(s): State<ScreenState>,
    Path(mount_id): Path<String>,
    headers: HeaderMap,
    Form(f): Form<ProjectConverterForm>,
) -> Response {
    let (person, source) = match resolve_person(&s.app.identity, &headers) {
        Ok(p) => p,
        Err(e) => return unauthenticated(&e),
    };
    if let Some(resp) = check_csrf(&s.csrf, source, &person, f.csrf_token.as_deref()) {
        return resp;
    }
    let cid = f.converter_id.trim();
    let res = if cid.is_empty() {
        crate::tools::converters::clear_project_converter(&s.app, &person, &mount_id).await
    } else {
        crate::tools::converters::set_project_converter(&s.app, &person, &mount_id, cid).await
    };
    match res {
        Ok(_) => {
            render_project_tab(
                &s,
                &person,
                &mount_id,
                StatusCode::OK,
                Some(app_shell::notice("Project document converter saved.")),
                "settings",
            )
            .await
        }
        Err(e) => {
            let st = StatusCode::from_u16(e.http_status()).unwrap_or(StatusCode::BAD_REQUEST);
            render_project_tab(
                &s,
                &person,
                &mount_id,
                st,
                Some(app_shell::alert(&e.message)),
                "settings",
            )
            .await
        }
    }
}

async fn set_purge(
    State(s): State<ScreenState>,
    Path(mount_id): Path<String>,
    headers: HeaderMap,
    Form(f): Form<PurgeForm>,
) -> Response {
    let (person, source) = match resolve_person(&s.app.identity, &headers) {
        Ok(p) => p,
        Err(e) => return unauthenticated(&e),
    };
    if let Some(resp) = check_csrf(&s.csrf, source, &person, f.csrf_token.as_deref()) {
        return resp;
    }
    let parse_opt = |raw: &str, label: &str| -> std::result::Result<Option<i64>, String> {
        let t = raw.trim();
        if t.is_empty() {
            Ok(None)
        } else {
            t.parse::<i64>()
                .map(Some)
                .map_err(|_| format!("{label} must be a positive whole number of days."))
        }
    };
    let file_days = match parse_opt(&f.file_retention_days, "File retention") {
        Ok(v) => v,
        Err(m) => {
            return render_project_tab(
                &s,
                &person,
                &mount_id,
                StatusCode::BAD_REQUEST,
                Some(app_shell::alert(&m)),
                "settings",
            )
            .await;
        }
    };
    let proj_days = match parse_opt(&f.project_retention_days, "Project retention") {
        Ok(v) => v,
        Err(m) => {
            return render_project_tab(
                &s,
                &person,
                &mount_id,
                StatusCode::BAD_REQUEST,
                Some(app_shell::alert(&m)),
                "settings",
            )
            .await;
        }
    };
    let enabled = f.autopurge_enabled.as_deref().is_some_and(|v| matches!(v, "1" | "true" | "on"));
    let internal =
        f.use_internal_purge.as_deref().is_some_and(|v| matches!(v, "1" | "true" | "on"));
    match admin::set_purge_config_for(
        &s.app, &person, &mount_id, enabled, internal, file_days, proj_days,
    )
    .await
    {
        Ok(_) => {
            render_project_tab(
                &s,
                &person,
                &mount_id,
                StatusCode::OK,
                Some(app_shell::notice("Auto purge settings saved.")),
                "settings",
            )
            .await
        }
        Err(e) => {
            let st = StatusCode::from_u16(e.http_status()).unwrap_or(StatusCode::BAD_REQUEST);
            render_project_tab(
                &s,
                &person,
                &mount_id,
                st,
                Some(app_shell::alert(&e.message)),
                "settings",
            )
            .await
        }
    }
}
