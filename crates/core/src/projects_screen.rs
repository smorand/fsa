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

    if can_create {
        body.push_str(&format!(
            "<div class=\"card\"><div class=\"card-h\"><h2>Create a project</h2></div><div class=\"card-b\">\
             <form method=\"post\" action=\"/app/projects/create\" class=\"row\">{}\
             <input class=\"input\" type=\"text\" name=\"project_id\" required maxlength=\"64\" \
             placeholder=\"project-slug (lowercase letters, digits, hyphens)\">\
             <button type=\"submit\" class=\"btn primary\">Create project</button></form>\
             </div></div>",
            hidden("csrf_token", &csrf)
        ));
    }

    let heading = if admin_scope { "All projects" } else { "Your projects" };
    if live.is_empty() {
        let hint = if can_create {
            "Create your first project above, or ask a project owner to add you."
        } else {
            "You are not a member of any project yet."
        };
        body.push_str(&format!(
            "<div class=\"card\"><div class=\"card-h\"><h2>{heading}</h2></div><div class=\"card-b\">{}</div></div>",
            app_shell::empty_state("folder", "No projects yet", hint)
        ));
    } else {
        let mut rows = String::new();
        for p in &live {
            let used = usage_for(&s.app, &p.id).await;
            let quota_str = p.quota_bytes.map(fmt_bytes).unwrap_or_else(|| "Unlimited".to_string());
            let role = if p.owner == norm {
                "owner"
            } else if admin_scope {
                "admin view"
            } else {
                "member"
            };
            let href = format!("/app/projects/{}", escape_html(&p.id));
            rows.push_str(&format!(
                "<tr><td><a href=\"{href}\"><strong>{}</strong></a></td>\
                 <td><span class=\"badge\">{role}</span></td>\
                 <td>{} / {}</td>\
                 <td>{}</td>\
                 <td><a class=\"btn sm\" href=\"{href}\">Open</a></td></tr>",
                escape_html(&p.id),
                escape_html(&fmt_bytes(used)),
                escape_html(&quota_str),
                escape_html(&p.created_at),
            ));
        }
        body.push_str(&format!(
            "<div class=\"card\"><div class=\"card-h\"><h2>{heading}</h2></div><div class=\"card-b\">\
             <div class=\"table-wrap\"><table><thead><tr>\
             <th>Project</th><th>Role</th><th>Storage / Quota</th><th>Created</th><th>Action</th>\
             </tr></thead><tbody>{rows}</tbody></table></div></div></div>"
        ));
    }

    // Quick navigation cards (keeps every screen reachable from Home, role filtered).
    let mut cards: String = viewer
        .screens()
        .into_iter()
        .map(|sc| {
            format!(
                "<a class=\"card\" href=\"{}\"><div class=\"card-b row\">{}<b>{}</b></div></a>",
                sc.href(),
                app_shell::icon(sc.icon_name()),
                sc.title()
            )
        })
        .collect();
    cards.push_str(&format!(
        "<a class=\"card\" href=\"/app/account\"><div class=\"card-b row\">{}<b>Account</b></div></a>",
        app_shell::icon("key")
    ));
    cards.push_str(&format!(
        "<a class=\"card\" href=\"/app/access-tokens\"><div class=\"card-b row\">{}<b>Access tokens</b></div></a>",
        app_shell::icon("key")
    ));
    if is_admin {
        cards.push_str(&format!(
            "<a class=\"card\" href=\"/app/users\"><div class=\"card-b row\">{}<b>Users</b></div></a>",
            app_shell::icon("users")
        ));
    }
    body.push_str(&format!("<div class=\"grid cols-3\">{cards}</div>"));

    let html = app_shell::page(&viewer, Page { screen: Screen::Home, title: "Home", body, alert });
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
    match admin::create_own_project(&s.app, &person, id).await {
        Ok(p) => redirect(&format!("/app/projects/{}", p.id)),
        Err(e) => {
            let st = StatusCode::from_u16(e.http_status()).unwrap_or(StatusCode::BAD_REQUEST);
            render_home(&s, &person, st, Some(app_shell::alert(&e.message)), false).await
        }
    }
}

async fn render_project(
    s: &ScreenState,
    person: &str,
    mount_id: &str,
    status: StatusCode,
    alert: Option<String>,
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

    let mut body = format!(
        "<div class=\"row\">\
         <a class=\"btn sm\" href=\"/app/home\">Back to projects</a>\
         <a class=\"btn sm\" href=\"/app/trash?mount_id={mid_esc}\">Trash</a>\
         <a class=\"btn sm\" href=\"/app/file-metadata?mount_id={mid_esc}\">File metadata</a>\
         </div>"
    );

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
             <a id=\"exp-zip-link\" class=\"btn sm\" href=\"/api/fs/{mid_esc}/download-zip?path=%2F\">Download folder (.zip)</a>\
             </div><div class=\"card-b col\">\
             <div id=\"exp-alert\"></div>\
             <div id=\"exp-breadcrumb\" class=\"row\"></div>\
             <div id=\"exp-drop-zone\" class=\"card\"><div class=\"card-b col\">\
             <label for=\"exp-upload-input\">Upload files (drag and drop or pick multiple, max 128 MiB per request)</label>\
             <input id=\"exp-upload-input\" class=\"input\" type=\"file\" multiple>\
             </div></div>\
             <div class=\"row\">\
             <form id=\"exp-mkdir-form\" class=\"row\">\
             <input id=\"exp-mkdir-name\" class=\"input\" type=\"text\" placeholder=\"New folder name\" required>\
             <button type=\"submit\" class=\"btn sm\">Create folder</button></form>\
             <form id=\"exp-search-form\" class=\"row\">\
             <select id=\"exp-search-mode\" class=\"select\">\
             <option value=\"glob\">File name (glob)</option>\
             <option value=\"grep\">Content (grep)</option>\
             {search_opt}</select>\
             <input id=\"exp-search-query\" class=\"input\" type=\"text\" placeholder=\"Search this project\" required>\
             <button type=\"submit\" class=\"btn sm\">Search</button></form>\
             </div>\
             <div id=\"exp-search-results\"></div>\
             <div class=\"table-wrap\"><table><thead><tr>\
             <th>Name</th><th>Size</th><th>Modified</th><th>Actions</th>\
             </tr></thead><tbody id=\"exp-tbody\"></tbody></table></div>\
             <div id=\"exp-preview\" class=\"col\"></div>\
             </div></div>\
             <script src=\"/app/assets/js/explorer.js\" defer></script>"
        ));
    } else {
        body.push_str(
            "<div class=\"card\"><div class=\"card-h\"><h2>Files</h2></div><div class=\"card-b col\">\
             <p class=\"muted\">Platform administrator view: you can manage members, quota and deletion without access to project files. Add yourself as a member to browse files.</p>\
             </div></div>",
        );
    }

    // Members table
    let mut member_rows = String::new();
    for m in &members {
        let remove_cell = if can_manage && m.role != "owner" {
            format!(
                "<form method=\"post\" action=\"/app/projects/{mid_esc}/members/remove\" class=\"inline\">{}{}\
                 <button type=\"submit\" class=\"btn sm danger\">Remove</button></form>",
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
             <button type=\"submit\" class=\"btn primary\">Add member</button></form>\
             <form method=\"post\" action=\"/app/projects/{mid_esc}/transfer\" class=\"row\">{}\
             <input class=\"input\" type=\"email\" name=\"new_owner\" required placeholder=\"new-owner@example.com\">\
             <button type=\"submit\" class=\"btn\">Transfer ownership</button></form>",
            hidden("csrf_token", &csrf),
            hidden("csrf_token", &csrf),
        ));
    }
    members_card.push_str("</div></div>");
    body.push_str(&members_card);

    // Project settings card (search & indexing, profile, document converter, auto purge)
    if can_manage {
        body.push_str(
            &render_project_settings(&s.app, person, mount_id, &project, &csrf, is_admin).await,
        );
    }

    // Owner/admin management card (quota & delete)
    if can_manage {
        let current_mb =
            project.quota_bytes.map(|b| (b / (1024 * 1024)).to_string()).unwrap_or_default();
        let delete_confirm = app_shell::confirm(
            "delete-project-modal",
            "Delete project",
            "Delete this project?",
            "All files and metadata in this project will be removed.",
            &format!("/app/projects/{mid_esc}/delete"),
            &hidden("csrf_token", &csrf),
        );
        body.push_str(&format!(
            "<div class=\"card\"><div class=\"card-h\"><h2>Quota and deletion</h2></div><div class=\"card-b col\">\
             <form method=\"post\" action=\"/app/projects/{mid_esc}/quota\" class=\"row\">{}\
             <label for=\"quota-mb\">Quota (MiB, empty for unlimited)</label>\
             <input id=\"quota-mb\" class=\"input\" type=\"number\" name=\"quota_mb\" min=\"1\" value=\"{}\">\
             <button type=\"submit\" class=\"btn\">Save quota</button></form>\
             <div>{delete_confirm}</div></div></div>",
            hidden("csrf_token", &csrf),
            escape_html(&current_mb),
        ));
    }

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
            render_project(
                &s,
                &person,
                &mount_id,
                StatusCode::OK,
                Some(app_shell::alert(&format!("Added {} to {}.", m.person, mount_id))),
            )
            .await
        }
        Err(e) => {
            let st = StatusCode::from_u16(e.http_status()).unwrap_or(StatusCode::BAD_REQUEST);
            render_project(&s, &person, &mount_id, st, Some(app_shell::alert(&e.message))).await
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
            render_project(
                &s,
                &person,
                &mount_id,
                StatusCode::OK,
                Some(app_shell::alert(&format!("Removed {} from {}.", f.person.trim(), mount_id))),
            )
            .await
        }
        Err(e) => {
            let st = StatusCode::from_u16(e.http_status()).unwrap_or(StatusCode::BAD_REQUEST);
            render_project(&s, &person, &mount_id, st, Some(app_shell::alert(&e.message))).await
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
            render_project(
                &s,
                &person,
                &mount_id,
                StatusCode::OK,
                Some(app_shell::alert(&format!("Ownership transferred to {}.", p.owner))),
            )
            .await
        }
        Err(e) => {
            let st = StatusCode::from_u16(e.http_status()).unwrap_or(StatusCode::BAD_REQUEST);
            render_project(&s, &person, &mount_id, st, Some(app_shell::alert(&e.message))).await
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
                return render_project(
                    &s,
                    &person,
                    &mount_id,
                    StatusCode::BAD_REQUEST,
                    Some(app_shell::alert(
                        "Quota must be a positive whole number of MiB, or empty for unlimited.",
                    )),
                )
                .await;
            }
        }
    };
    match admin::set_quota_for(&s.app, &person, &mount_id, max_mb).await {
        Ok(_) => {
            render_project(
                &s,
                &person,
                &mount_id,
                StatusCode::OK,
                Some(app_shell::alert("Project quota saved.")),
            )
            .await
        }
        Err(e) => {
            let st = StatusCode::from_u16(e.http_status()).unwrap_or(StatusCode::BAD_REQUEST);
            render_project(&s, &person, &mount_id, st, Some(app_shell::alert(&e.message))).await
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
) -> String {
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
                 <button type=\"submit\" class=\"btn sm\">Recalculate vectors</button></form>",
                hidden("csrf_token", csrf)
            )
        } else {
            String::new()
        };
        format!(
            "<form method=\"post\" action=\"/app/projects/{mid_esc}/settings/index-mode\" class=\"row\">{}\
             <label for=\"idx-mode\">Search &amp; indexing mode</label>\
             <select id=\"idx-mode\" class=\"select\" name=\"mode\">{mode_opts}</select>\
             <button type=\"submit\" class=\"btn primary\">Save search mode</button></form>{recalc}",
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
         <div><button type=\"submit\" class=\"btn\">Save indexing profile</button></div></form>",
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
             <button type=\"submit\" class=\"btn\">Save converter</button></form>",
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
         <div><button type=\"submit\" class=\"btn\">Save auto purge</button></div></form>",
        hidden("csrf_token", csrf),
        escape_html(&file_days),
        escape_html(&proj_days),
    );

    format!(
        "<div class=\"card\"><div class=\"card-h\"><h2>Project settings</h2></div>\
         <div class=\"card-b col\">{search_hint}{profile_html}{conv_html}{purge_html}</div></div>"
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
            render_project(&s, &person, &mount_id, StatusCode::OK, Some(app_shell::notice(&msg)))
                .await
        }
        Err(e) => {
            let st = StatusCode::from_u16(e.http_status()).unwrap_or(StatusCode::BAD_REQUEST);
            render_project(&s, &person, &mount_id, st, Some(app_shell::alert(&e.message))).await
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
            render_project(
                &s,
                &person,
                &mount_id,
                StatusCode::OK,
                Some(app_shell::notice("Vector recalculation started for this project.")),
            )
            .await
        }
        Err(e) => {
            let st = StatusCode::from_u16(e.http_status()).unwrap_or(StatusCode::BAD_REQUEST);
            render_project(&s, &person, &mount_id, st, Some(app_shell::alert(&e.message))).await
        }
    }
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
            render_project(
                &s,
                &person,
                &mount_id,
                StatusCode::OK,
                Some(app_shell::notice("Indexing profile saved.")),
            )
            .await
        }
        Err(e) => {
            let st = StatusCode::from_u16(e.http_status()).unwrap_or(StatusCode::BAD_REQUEST);
            render_project(&s, &person, &mount_id, st, Some(app_shell::alert(&e.message))).await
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
            render_project(
                &s,
                &person,
                &mount_id,
                StatusCode::OK,
                Some(app_shell::notice("Project document converter saved.")),
            )
            .await
        }
        Err(e) => {
            let st = StatusCode::from_u16(e.http_status()).unwrap_or(StatusCode::BAD_REQUEST);
            render_project(&s, &person, &mount_id, st, Some(app_shell::alert(&e.message))).await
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
            return render_project(
                &s,
                &person,
                &mount_id,
                StatusCode::BAD_REQUEST,
                Some(app_shell::alert(&m)),
            )
            .await;
        }
    };
    let proj_days = match parse_opt(&f.project_retention_days, "Project retention") {
        Ok(v) => v,
        Err(m) => {
            return render_project(
                &s,
                &person,
                &mount_id,
                StatusCode::BAD_REQUEST,
                Some(app_shell::alert(&m)),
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
            render_project(
                &s,
                &person,
                &mount_id,
                StatusCode::OK,
                Some(app_shell::notice("Auto purge settings saved.")),
            )
            .await
        }
        Err(e) => {
            let st = StatusCode::from_u16(e.http_status()).unwrap_or(StatusCode::BAD_REQUEST);
            render_project(&s, &person, &mount_id, st, Some(app_shell::alert(&e.message))).await
        }
    }
}
