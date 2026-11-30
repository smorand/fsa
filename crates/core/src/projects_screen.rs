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
