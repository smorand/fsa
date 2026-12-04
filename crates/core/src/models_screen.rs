//! `/app/models*`: the models screen for platform administrators (SPEC-0102
//! US-0289, DEC-006, DEC-014).
//!
//! It shows the providers, the models under them, the server defaults and the
//! latest changes, and has one form per registry operation. Every action calls
//! the typed functions of `tools::models`, the ones the `admin.*` tools call,
//! so the admin check and every rule stay in one place: this module adds the
//! HTML and nothing else.
//!
//! Identity and anti forgery are the token screen's own: the same
//! [`resolve_person`] (header, bearer, read only `mcpfs_token` cookie), the same
//! single use [`CsrfStore`] token (one instance per router), required only when
//! the cookie authenticated the request.
//!
//! No secret is ever rendered: the answers carry `has_secret` only, secret
//! inputs are password fields without a value, and an empty secret on an edit
//! keeps the stored one (the registry's rule for an absent secret).

use crate::app_shell::{self, Page, Screen as Nav, Viewer};
use crate::errors::{Result, ToolError};
use crate::settings::{ModelInput, ModelUpdate, ProviderUpdate, SecretText};
use crate::state::AppState;
use crate::token_screen::{CsrfStore, check_csrf, escape_html, resolve_person};
use crate::tools::models;
use axum::extract::{Form, Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;

/// How many changes the page lists, newest first.
const CHANGES_SHOWN: usize = 100;

/// The models screen router, always mounted. Owns its own [`CsrfStore`].
pub fn router(state: Arc<AppState>) -> Router {
    let screen = Screen { app: state, csrf: Arc::new(CsrfStore::default()) };
    Router::new()
        .route("/app/models", get(show))
        .route("/app/change-logs", get(show_changes))
        .route("/app/models/{group}/{action}", post(act))
        .with_state(screen)
}

#[derive(Clone)]
struct Screen {
    app: Arc<AppState>,
    csrf: Arc<CsrfStore>,
}

/// The form fields by name: the names of the tool inputs plus `csrf_token`.
type Fields = HashMap<String, String>;

/// The tab an action returns to: the one its form lives in.
fn tab_of(group: &str, action: &str) -> &'static str {
    match (group, action) {
        ("default", "clear") => "defaults",
        ("profile", _) => "profiles",
        _ => "providers",
    }
}

async fn show_changes(State(s): State<Screen>, headers: HeaderMap) -> Response {
    let (person, _) = match resolve_person(&s.app.identity, &headers) {
        Ok(p) => p,
        Err(e) => return unauthorized(&e),
    };
    match models::list_setting_changes(&s.app, &person, "").await {
        Ok(changes) => {
            let rows: Vec<Value> = changes["changes"].as_array().cloned().unwrap_or_default();
            let viewer = Viewer::load(&s.app, &person).await;
            html(StatusCode::OK, changes_page(&viewer, &rows))
        }
        Err(e) => refused_page(&s.app, &person, &e).await,
    }
}

async fn show(
    State(s): State<Screen>,
    headers: HeaderMap,
    axum::extract::Query(q): axum::extract::Query<HashMap<String, String>>,
) -> Response {
    let (person, _) = match resolve_person(&s.app.identity, &headers) {
        Ok(p) => p,
        Err(e) => return unauthorized(&e),
    };
    let tab = match q.get("tab").map(String::as_str) {
        Some("providers") => "providers",
        Some("profiles") => "profiles",
        _ => "defaults",
    };
    render(&s, &person, StatusCode::OK, None, tab).await
}

async fn act(
    State(s): State<Screen>,
    Path((group, action)): Path<(String, String)>,
    headers: HeaderMap,
    Form(mut fields): Form<Fields>,
) -> Response {
    let (person, source) = match resolve_person(&s.app.identity, &headers) {
        Ok(p) => p,
        Err(e) => return unauthorized(&e),
    };
    // Identity, then the admin refusal, then the one time token: a non admin
    // cookie post is told it is not an admin, not that its token is wrong.
    if let Err(e) = s.app.require_admin(&person) {
        return refused_page(&s.app, &person, &e).await;
    }
    let token = fields.remove("csrf_token");
    if let Some(refusal) = check_csrf(&s.csrf, source, &person, token.as_deref()) {
        return refusal;
    }
    let done = match (group.as_str(), action.as_str()) {
        ("provider", "create") => provider_create(&s.app, &person, &fields).await,
        ("provider", "update") => provider_update(&s.app, &person, &fields).await,
        ("provider", "delete") => {
            models::delete_provider(&s.app, &person, &field(&fields, "provider_id")).await
        }
        ("model", "create") => model_create(&s.app, &person, &fields).await,
        ("model", "update") => model_update(&s.app, &person, &fields).await,
        ("model", "delete") => {
            models::delete_model(&s.app, &person, &field(&fields, "model_id")).await
        }
        ("model", "test") => {
            return match crate::settings::probe::probe_model(
                &s.app,
                &person,
                &field(&fields, "model_id"),
            )
            .await
            {
                Ok(res) => {
                    let banner = if res.ok {
                        app_shell::notice(&res.message)
                    } else {
                        app_shell::alert(&res.message)
                    };
                    let st = if res.ok { StatusCode::OK } else { StatusCode::BAD_GATEWAY };
                    render(&s, &person, st, Some(banner), tab_of(&group, &action)).await
                }
                Err(e) => {
                    render(
                        &s,
                        &person,
                        status_of(&e),
                        Some(app_shell::alert(&e.to_string())),
                        tab_of(&group, &action),
                    )
                    .await
                }
            };
        }
        ("default", "set") => {
            models::set_default_model(
                &s.app,
                &person,
                &field(&fields, "kind"),
                &field(&fields, "model_id"),
            )
            .await
        }
        ("default", "clear") => {
            models::clear_default_model(&s.app, &person, &field(&fields, "kind")).await
        }
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    match done {
        Ok(_) => {
            let to = format!("/app/models?tab={}", tab_of(&group, &action));
            (StatusCode::SEE_OTHER, [(header::LOCATION, to)]).into_response()
        }
        Err(e) => {
            render(
                &s,
                &person,
                status_of(&e),
                Some(app_shell::alert(&e.to_string())),
                tab_of(&group, &action),
            )
            .await
        }
    }
}

fn field(f: &Fields, name: &str) -> String {
    f.get(name).map(|v| v.trim().to_string()).unwrap_or_default()
}

/// A field left empty is a field not given: the registry keeps its value.
fn given(f: &Fields, name: &str) -> Option<String> {
    Some(field(f, name)).filter(|v| !v.is_empty())
}

/// An optional whole number; text that is not one is the refusal of the
/// contract, worded from the field name only.
fn number(f: &Fields, name: &str) -> Result<Option<i64>> {
    match given(f, name) {
        None => Ok(None),
        Some(v) => v
            .parse::<i64>()
            .map(Some)
            .map_err(|_| ToolError::invalid_argument(format!("{name} must be a whole number"))),
    }
}

async fn provider_create(app: &AppState, person: &str, f: &Fields) -> Result<Value> {
    models::create_provider(
        app,
        person,
        field(f, "name"),
        field(f, "endpoint"),
        // Only an absent field defaults to none; the form always sends one.
        f.get("auth_scheme").map_or_else(|| "none".to_string(), |v| v.trim().to_string()),
        SecretText::new(f.get("secret").cloned().unwrap_or_default()),
    )
    .await
}

async fn provider_update(app: &AppState, person: &str, f: &Fields) -> Result<Value> {
    let update = ProviderUpdate {
        name: given(f, "name"),
        endpoint: given(f, "endpoint"),
        auth_scheme: given(f, "auth_scheme"),
        // Empty keeps the stored secret, so only a typed value is a new one.
        secret: f.get("secret").filter(|v| !v.is_empty()).cloned().map(SecretText::new),
        clear_secret: f.get("clear_secret").is_some_and(|v| !v.is_empty() && v != "false"),
    };
    models::update_provider(app, person, &field(f, "provider_id"), update).await
}

async fn model_create(app: &AppState, person: &str, f: &Fields) -> Result<Value> {
    let input = ModelInput {
        provider_id: field(f, "provider_id"),
        name: field(f, "name"),
        kind: field(f, "kind"),
        dimension: number(f, "dimension")?,
        max_input_tokens: number(f, "max_input_tokens")?,
    };
    models::create_model(app, person, input).await
}

async fn model_update(app: &AppState, person: &str, f: &Fields) -> Result<Value> {
    let update = ModelUpdate {
        name: given(f, "name"),
        dimension: number(f, "dimension")?,
        max_input_tokens: number(f, "max_input_tokens")?,
    };
    models::update_model(app, person, &field(f, "model_id"), update).await
}

fn status_of(e: &ToolError) -> StatusCode {
    StatusCode::from_u16(e.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
}

fn unauthorized(e: &ToolError) -> Response {
    (StatusCode::UNAUTHORIZED, Json(json!({"error": e.code, "detail": e.message}))).into_response()
}

fn html(status: StatusCode, body: String) -> Response {
    (status, [(header::CONTENT_TYPE, "text/html; charset=utf-8")], body).into_response()
}

/// Every provider and every model: the tools answer 100 at a time. Two plain
/// loops, because a closure taking the marker is not provably `Send`.
async fn registry_rows(app: &AppState, person: &str) -> Result<(Vec<Value>, Vec<Value>)> {
    let (mut providers, mut models_) = (Vec::new(), Vec::new());
    let mut marker = String::new();
    loop {
        let answer = models::list_providers(app, person, &marker).await?;
        providers.extend(answer["providers"].as_array().cloned().unwrap_or_default());
        match answer["marker"].as_str() {
            Some(m) => marker = m.to_string(),
            None => break,
        }
    }
    marker.clear();
    loop {
        let answer = models::list_models(app, person, "", "", &marker).await?;
        models_.extend(answer["models"].as_array().cloned().unwrap_or_default());
        match answer["marker"].as_str() {
            Some(m) => marker = m.to_string(),
            None => break,
        }
    }
    Ok((providers, models_))
}

/// The page, or the refusal of the registry when the caller may not read it.
/// `refused` is the text of the action that failed, shown above the forms.
async fn render(
    s: &Screen,
    person: &str,
    status: StatusCode,
    banner: Option<String>,
    tab: &str,
) -> Response {
    let app = &s.app;
    let read = async {
        let (providers, models_) = registry_rows(app, person).await?;
        let defaults = models::get_default_models(app, person).await?;
        let profiles = crate::tools::profile::list_profiles(app, person).await?;
        Ok::<_, ToolError>((providers, models_, defaults, profiles))
    };
    match read.await {
        Ok((providers, models_, defaults, profiles)) => {
            // Issued once the page is about to render, so a refused read never
            // leaves a token behind.
            let token = s.csrf.issue(person);
            let viewer = Viewer::load(app, person).await;
            let body =
                page(&viewer, &token, banner, tab, &providers, &models_, &defaults, &profiles);
            html(status, body)
        }
        Err(e) => refused_page(app, person, &e).await,
    }
}

/// A refusal of the registry: the shell with the alert, the status of the error, the text
/// the bare error page held.
async fn refused_page(app: &AppState, person: &str, e: &ToolError) -> Response {
    let viewer = Viewer::load(app, person).await;
    app_shell::refusal(&viewer, Nav::Models, status_of(e), &e.to_string())
}

fn text(v: &Value, key: &str) -> String {
    escape_html(v[key].as_str().unwrap_or_default())
}

fn number_text(v: &Value, key: &str) -> String {
    v[key].as_i64().map(|n| n.to_string()).unwrap_or_default()
}

/// One project's indexing profile (SPEC-0107), every value escaped. Read only:
/// the tools change it.
fn profile_section(p: &Value) -> String {
    let model = |m: &Value| {
        if m.is_null() {
            "none".to_string()
        } else {
            format!("{} ({})", text(m, "name"), text(m, "source"))
        }
    };
    let chunking = &p["chunking"];
    let strategy = match chunking["strategy"].as_str() {
        Some(s) => format!("{} ({})", escape_html(s), text(chunking, "source")),
        None => format!("none ({})", text(chunking, "source")),
    };
    let stale = match p["vectors_out_of_date_since"].as_str() {
        Some(t) if p["vectors_out_of_date"].as_bool() == Some(true) => {
            format!("vectors out of date since {}", escape_html(t))
        }
        _ => "vectors current".to_string(),
    };
    format!(
        "<section data-project=\"{id}\">\n<h3>{id}</h3>\n<p>Chunk strategy: {strategy}</p>\n\
         <p>Text model: {}</p>\n<p>Image model: {}</p>\n<p>{stale}</p>\n</section>\n",
        model(&p["text_model"]),
        model(&p["image_model"]),
        id = text(p, "project_id"),
    )
}

#[allow(clippy::too_many_arguments)]
fn page(
    viewer: &Viewer,
    token: &str,
    banner: Option<String>,
    tab: &str,
    providers: &[Value],
    models_: &[Value],
    defaults: &Value,
    profiles: &[Value],
) -> String {
    let csrf =
        format!("<input type=\"hidden\" name=\"csrf_token\" value=\"{}\">", escape_html(token));
    let on = |t: &str| if tab == t { " active" } else { "" };
    let mut out = format!(
        "<div class=\"tabs\" data-tabs=\"mt\">\
         <button type=\"button\" class=\"tab{}\" data-tab=\"mt-defaults\">Defaults</button>\
         <button type=\"button\" class=\"tab{}\" data-tab=\"mt-providers\">Providers</button>\
         <button type=\"button\" class=\"tab{}\" data-tab=\"mt-profiles\">Project profiles</button></div>\
         <div id=\"mt\"><section class=\"panel{}\" id=\"mt-defaults\">\n",
        on("defaults"),
        on("providers"),
        on("profiles"),
        on("defaults"),
    );
    let mut n = 0usize;
    // Defaults.
    out.push_str(&format!(
        "<div class=\"card\"><div class=\"card-h row\"><h2>Defaults</h2>{}</div>\
         <div class=\"table-wrap\"><table><tbody>\n",
        app_shell::tip(
            "Platform default text embedding and reranker models used by search and indexing unless a project sets its own indexing profile. Changing dimensions requires recalculating vectors."
        )
    ));
    for kind in ["text_embedding", "reranker"] {
        let d = &defaults[kind];
        let who = if d.is_null() { "none".to_string() } else { text(d, "name") };
        n += 1;
        let clear = app_shell::confirm(
            &format!("m-default-{n}"),
            "Clear",
            "Clear this default?",
            &format!("The {kind} default is removed."),
            "/app/models/default/clear",
            &format!("{csrf}<input type=\"hidden\" name=\"kind\" value=\"{kind}\">"),
        );
        out.push_str(&format!(
            "<tr data-default=\"{kind}\"><td>{kind}: {who}</td><td>{clear}</td></tr>\n"
        ));
    }
    out.push_str(&format!(
        "</tbody></table></div></div>\n</section><section class=\"panel{}\" id=\"mt-providers\">\n",
        on("providers")
    ));
    if providers.is_empty() {
        out.push_str(&app_shell::empty_state(
            "cpu",
            "No provider",
            "Create a provider below to register models.",
        ));
    }
    for p in providers {
        let id = text(p, "provider_id");
        let secret =
            if p["has_secret"].as_bool() == Some(true) { "Secret stored" } else { "No secret" };
        out.push_str(&format!(
            "<section class=\"card\" data-provider=\"{id}\">\n<div class=\"card-h\"><h3>{}</h3></div><div class=\"card-b col\">\n<p class=\"muted\">{} ({}) {secret}</p>\n",
            text(p, "name"),
            text(p, "endpoint"),
            text(p, "auth_scheme"),
        ));
        out.push_str(&format!(
            "<form class=\"row\" method=\"post\" action=\"/app/models/provider/update\">{csrf}<input type=\"hidden\" name=\"provider_id\" value=\"{id}\">\
             <input class=\"input\" name=\"name\" value=\"{}\"><input class=\"input\" name=\"endpoint\" value=\"{}\"><input class=\"input\" name=\"auth_scheme\" value=\"{}\">\
             <input class=\"input\" name=\"secret\" type=\"password\" autocomplete=\"new-password\"><label class=\"check\"><input type=\"checkbox\" name=\"clear_secret\" value=\"true\">Clear secret</label>\
             <button type=\"submit\" class=\"btn\">Save</button></form>\n",
            text(p, "name"),
            text(p, "endpoint"),
            text(p, "auth_scheme"),
        ));
        n += 1;
        out.push_str("<div class=\"row\">");
        out.push_str(&app_shell::confirm(
            &format!("m-provider-{n}"),
            "Delete provider",
            "Delete this provider?",
            &format!("The provider {} is deleted.", p["name"].as_str().unwrap_or_default()),
            "/app/models/provider/delete",
            &format!("{csrf}<input type=\"hidden\" name=\"provider_id\" value=\"{id}\">"),
        ));
        out.push_str("</div><ul>\n");
        for m in models_.iter().filter(|m| m["provider_id"] == p["provider_id"]) {
            let mid = text(m, "model_id");
            let kind = text(m, "kind");
            let star = if m["is_default"].as_bool() == Some(true) { " (default)" } else { "" };
            out.push_str(&format!(
                "<li data-model=\"{mid}\"><span class=\"badge\">{kind}</span> {} dimension {} max tokens {}{star}\n",
                text(m, "name"),
                number_text(m, "dimension"),
                number_text(m, "max_input_tokens"),
            ));
            out.push_str(&format!(
                "<form class=\"row\" method=\"post\" action=\"/app/models/model/update\">{csrf}<input type=\"hidden\" name=\"model_id\" value=\"{mid}\">\
                 <input class=\"input\" name=\"name\" value=\"{}\"><input class=\"input\" name=\"dimension\" value=\"{}\"><input class=\"input\" name=\"max_input_tokens\" value=\"{}\"><button type=\"submit\" class=\"btn\">Save</button></form>\n",
                text(m, "name"),
                number_text(m, "dimension"),
                number_text(m, "max_input_tokens"),
            ));
            n += 1;
            out.push_str("<span class=\"row\">");
            out.push_str(&app_shell::confirm(
                &format!("m-model-{n}"),
                "Delete model",
                "Delete this model?",
                &format!("The model {} is deleted.", m["name"].as_str().unwrap_or_default()),
                "/app/models/model/delete",
                &format!("{csrf}<input type=\"hidden\" name=\"model_id\" value=\"{mid}\">"),
            ));
            out.push_str("</span>");
            out.push_str(&format!(
                "<form method=\"post\" action=\"/app/models/model/test\" class=\"inline\">{csrf}<input type=\"hidden\" name=\"model_id\" value=\"{mid}\"><button type=\"submit\" class=\"btn sm\">Test</button></form>\n"
            ));
            if matches!(m["kind"].as_str(), Some("text_embedding" | "reranker")) {
                out.push_str(&format!(
                    "<form method=\"post\" action=\"/app/models/default/set\">{csrf}<input type=\"hidden\" name=\"kind\" value=\"{kind}\"><input type=\"hidden\" name=\"model_id\" value=\"{mid}\"><button type=\"submit\" class=\"btn sm\">Make default</button></form>\n"
                ));
            }
            out.push_str("</li>\n");
        }
        out.push_str(&format!(
            "</ul>\n<form class=\"row\" method=\"post\" action=\"/app/models/model/create\">{csrf}<input type=\"hidden\" name=\"provider_id\" value=\"{id}\">\
             <input class=\"input\" name=\"name\" placeholder=\"Model name\"><select class=\"select\" name=\"kind\"><option>text_embedding</option><option>image_embedding</option><option>reranker</option><option>ocr</option><option>chat</option></select>\
             <input class=\"input\" name=\"dimension\" placeholder=\"Dimension (measured)\" hidden><input class=\"input\" name=\"max_input_tokens\" placeholder=\"Max input tokens\"><button type=\"submit\" class=\"btn primary\">Add model</button></form>\n</div></section>\n"
        ));
    }
    out.push_str(&format!(
        "<div class=\"card\"><div class=\"card-h\"><h2>New provider</h2></div><div class=\"card-b\"><form class=\"row\" method=\"post\" action=\"/app/models/provider/create\">{csrf}\
         <input class=\"input\" name=\"name\" placeholder=\"Name\"><input class=\"input\" name=\"endpoint\" placeholder=\"Endpoint URL\"><select class=\"select\" name=\"auth_scheme\"><option>none</option><option>bearer</option></select>\
         <input class=\"input\" name=\"secret\" type=\"password\" autocomplete=\"new-password\" placeholder=\"Secret\"><button type=\"submit\" class=\"btn primary\">Create provider</button></form></div></div>\n"
    ));
    out.push_str(&format!(
        "</section><section class=\"panel{}\" id=\"mt-profiles\">\n<div class=\"card\"><div class=\"card-h\"><h2>Project profiles</h2></div><div class=\"card-b col\">\n",
        on("profiles")
    ));
    for p in profiles {
        out.push_str(&profile_section(p));
    }
    out.push_str("</div></div>\n</section></div>\n");
    app_shell::page(viewer, Page { screen: Nav::Models, title: "Models", body: out, alert: banner })
}

/// The change log: who changed which platform setting and when, newest first.
fn changes_page(viewer: &Viewer, changes: &[Value]) -> String {
    let mut out = String::from(
        "<div class=\"card\"><div class=\"table-wrap\"><table>\n<thead><tr><th>When</th><th>Who</th><th>Action</th><th>Target</th><th>Fields</th></tr></thead><tbody>\n",
    );
    for c in changes.iter().take(CHANGES_SHOWN) {
        let fields: Vec<&str> = c["fields"]
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        out.push_str(&format!(
            "<tr><td>{}</td><td>{}</td><td>{}</td><td>{} {}</td><td>{}</td></tr>\n",
            text(c, "at"),
            text(c, "person"),
            text(c, "action"),
            text(c, "target_kind"),
            text(c, "target_name"),
            escape_html(&fields.join(", ")),
        ));
    }
    out.push_str("</tbody>\n</table></div></div>\n");
    if changes.is_empty() {
        out = app_shell::empty_state("clock", "No change yet", "Platform changes appear here.");
    }
    app_shell::page(
        viewer,
        Page { screen: Nav::ChangeLogs, title: "Change logs", body: out, alert: None },
    )
}
