//! `/app/settings`: the server settings screen for platform administrators
//! (SPEC-0114, upgraded with typed forms, `(i)` helpers, section reset and first run guide
//! in SPEC-0125).
//!
//! Every action calls the typed functions of `tools::settings`, the ones the `admin.*` tools
//! call, so the admin check and every rule stay in one place. No secret is rendered or
//! prefilled.

use crate::app_shell::{self, Page, Screen as Nav, Viewer};
use crate::config::ServerConfig;
use crate::errors::ToolError;
use crate::settings::field_meta::{self, FieldKind, FieldSpec};
use crate::settings::probe;
use crate::settings::server_settings::section_json;
use crate::state::AppState;
use crate::token_screen::{CsrfStore, check_csrf, escape_html, resolve_person};
use crate::tools::settings;
use axum::extract::{Form, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;

/// How many changes the page lists, newest first.
const CHANGES_SHOWN: usize = 20;

/// The settings screen router, always mounted. Owns its own [`CsrfStore`].
pub fn router(state: Arc<AppState>) -> Router {
    let screen = Screen { app: state, csrf: Arc::new(CsrfStore::default()) };
    Router::new()
        .route("/app/settings", get(show))
        .route("/app/settings/set", post(set))
        .route("/app/settings/reset", post(reset))
        .route("/app/settings/test", post(test_section))
        .route("/app/settings/backup/run", post(back_up_now))
        .with_state(screen)
}

#[derive(Clone)]
struct Screen {
    app: Arc<AppState>,
    csrf: Arc<CsrfStore>,
}

type Fields = HashMap<String, String>;

struct GuideState {
    has_models: bool,
    has_default_embed: bool,
    has_default_rerank: bool,
    /// The three server default models (text, image, reranker) as `admin.get_default_models` says.
    defaults: Option<Value>,
    has_converters: bool,
    search_enabled: bool,
    require_mfa: bool,
    allow_project_creation: bool,
}

/// What a refused change carried: the typed fields (as the patch they make) or the raw JSON text.
enum Typed {
    Form(Value),
    Patch(String),
}

/// `patch` laid over `base`, object by object, so a window reopened after a refusal shows what
/// was typed and the stored value everywhere else.
fn overlay(base: &Value, patch: &Value) -> Value {
    match (base, patch) {
        (Value::Object(b), Value::Object(p)) => {
            let mut out = b.clone();
            for (k, v) in p {
                let merged = out.get(k).map(|old| overlay(old, v)).unwrap_or_else(|| v.clone());
                out.insert(k.clone(), merged);
            }
            Value::Object(out)
        }
        (_, p) => p.clone(),
    }
}

async fn show(State(s): State<Screen>, headers: HeaderMap) -> Response {
    let (person, _) = match resolve_person(&s.app.identity, &headers) {
        Ok(p) => p,
        Err(e) => return unauthorized(&e),
    };
    render(&s, &person, StatusCode::OK, None, None, None).await
}

async fn set(
    State(s): State<Screen>,
    headers: HeaderMap,
    Form(mut fields): Form<Fields>,
) -> Response {
    let (person, source) = match resolve_person(&s.app.identity, &headers) {
        Ok(p) => p,
        Err(e) => return unauthorized(&e),
    };
    if let Err(e) = s.app.require_admin(&person) {
        return refused_page(&s.app, &person, &e).await;
    }
    let token = fields.remove("csrf_token");
    if let Some(refusal) = check_csrf(&s.csrf, source, &person, token.as_deref()) {
        return refusal;
    }
    let section = fields.get("section").map(|v| v.trim().to_string()).unwrap_or_default();
    let has_typed =
        fields.keys().any(|k| k.starts_with("f.") || k.starts_with("s.") || k.starts_with("c."));
    let patch_res = if has_typed || !fields.contains_key("value") {
        let current = settings::get_setting(&s.app, &person, &section)
            .await
            .map(|v| v["value"].clone())
            .unwrap_or(Value::Null);
        if current.is_object() {
            field_meta::build_diff_patch_from_form(&section, &fields, &current)
        } else {
            field_meta::build_patch_from_form(&section, &fields)
        }
    } else {
        let raw = fields.get("value").map(|v| v.trim().to_string()).unwrap_or_default();
        serde_json::from_str::<Value>(if raw.is_empty() { "{}" } else { &raw })
            .map_err(|_| ToolError::invalid_argument("the value must be a JSON object"))
    };
    // What the person typed comes back in the window when the change is refused.
    let typed = match (&patch_res, has_typed) {
        (Ok(value), true) => Typed::Form(value.clone()),
        // A field that is not even readable (a letter in a number): the window opens again with
        // the stored values and the reason.
        (Err(_), true) => Typed::Form(Value::Object(Default::default())),
        (_, false) => Typed::Patch(fields.get("value").cloned().unwrap_or_default()),
    };
    let done = match patch_res {
        Ok(value) => settings::set_setting(&s.app, &person, &section, value).await,
        Err(e) => Err(e),
    };
    match done {
        Ok(_) => (StatusCode::SEE_OTHER, [(header::LOCATION, "/app/settings")]).into_response(),
        Err(e) => {
            render(
                &s,
                &person,
                status_of(&e),
                Some(app_shell::alert(&e.to_string())),
                Some(&section),
                Some(&typed),
            )
            .await
        }
    }
}

async fn reset(
    State(s): State<Screen>,
    headers: HeaderMap,
    Form(mut fields): Form<Fields>,
) -> Response {
    let (person, source) = match resolve_person(&s.app.identity, &headers) {
        Ok(p) => p,
        Err(e) => return unauthorized(&e),
    };
    if let Err(e) = s.app.require_admin(&person) {
        return refused_page(&s.app, &person, &e).await;
    }
    let token = fields.remove("csrf_token");
    if let Some(refusal) = check_csrf(&s.csrf, source, &person, token.as_deref()) {
        return refusal;
    }
    let section = fields.get("section").map(|v| v.trim().to_string()).unwrap_or_default();
    match settings::reset_setting(&s.app, &person, &section).await {
        Ok(_) => (StatusCode::SEE_OTHER, [(header::LOCATION, "/app/settings")]).into_response(),
        Err(e) => {
            render(
                &s,
                &person,
                status_of(&e),
                Some(app_shell::alert(&e.to_string())),
                Some(&section),
                None,
            )
            .await
        }
    }
}

async fn test_section(
    State(s): State<Screen>,
    headers: HeaderMap,
    Form(mut fields): Form<Fields>,
) -> Response {
    let (person, source) = match resolve_person(&s.app.identity, &headers) {
        Ok(p) => p,
        Err(e) => return unauthorized(&e),
    };
    if let Err(e) = s.app.require_admin(&person) {
        return refused_page(&s.app, &person, &e).await;
    }
    let token = fields.remove("csrf_token");
    if let Some(refusal) = check_csrf(&s.csrf, source, &person, token.as_deref()) {
        return refusal;
    }
    let section = fields.get("section").map(|v| v.trim().to_string()).unwrap_or_default();
    match probe::probe_setting(&s.app, &person, &section).await {
        Ok(res) => {
            let banner = if res.ok {
                app_shell::notice(&res.message)
            } else {
                app_shell::alert(&res.message)
            };
            let st = if res.ok { StatusCode::OK } else { StatusCode::BAD_GATEWAY };
            render(&s, &person, st, Some(banner), Some(&section), None).await
        }
        Err(e) => {
            render(
                &s,
                &person,
                status_of(&e),
                Some(app_shell::alert(&e.to_string())),
                Some(&section),
                None,
            )
            .await
        }
    }
}

async fn back_up_now(
    State(s): State<Screen>,
    headers: HeaderMap,
    Form(fields): Form<Fields>,
) -> Response {
    let (person, source) = match resolve_person(&s.app.identity, &headers) {
        Ok(p) => p,
        Err(e) => return unauthorized(&e),
    };
    if let Err(e) = s.app.require_admin(&person) {
        return refused_page(&s.app, &person, &e).await;
    }
    let token = fields.get("csrf_token").map(String::as_str);
    if let Some(refusal) = check_csrf(&s.csrf, source, &person, token) {
        return refusal;
    }
    match settings::run_backup(&s.app, &person).await {
        Ok(_) => (StatusCode::SEE_OTHER, [(header::LOCATION, "/app/settings")]).into_response(),
        Err(e) => {
            let banner = Some(app_shell::alert(&e.to_string()));
            render(&s, &person, status_of(&e), banner, Some("backup"), None).await
        }
    }
}

/// The button and the last runs, shown under the backup settings.
fn render_backup(csrf: &str, runs: &Value) -> String {
    let mut rows = String::new();
    for run in runs.as_array().map(Vec::as_slice).unwrap_or_default() {
        rows.push_str(&format!(
            "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>\n",
            text(run, "started_at"),
            text(run, "ended_at"),
            text(run, "trigger"),
            text(run, "state"),
            run["size"],
            run["rows"],
            run["files_sent"],
            text(run, "error"),
        ));
    }
    let trigger = app_shell::modal_trigger(
        "backup-run",
        "Back up now",
        "btn sm",
        "Start a backup in the background with the settings in use",
    );
    let modal = app_shell::modal_box(
        "backup-run",
        "Back up now",
        &format!(
            "<form method=\"post\" action=\"/app/settings/backup/run\">{csrf}\
             <p class=\"muted\">Start a backup in the background with the settings in use. It sends the database and the files to the backup store.</p>\
             <div class=\"modal-f\"><button type=\"button\" class=\"btn\" data-close>Cancel</button>\
             <button type=\"submit\" class=\"btn primary\" data-tip=\"Start the backup now\">Back up now</button></div></form>"
        ),
    );
    format!(
        "<div class=\"card\"><div class=\"card-h\"><h2>Last backups</h2></div><div class=\"card-b col\">\
         {trigger}{modal}</div>\
         <div class=\"table-wrap\"><table><thead><tr><th>Start</th><th>End</th><th>Trigger</th><th>State</th><th>Size in bytes</th><th>Table rows</th><th>Files sent</th><th>Error</th></tr></thead>\
         <tbody>\n{rows}</tbody></table></div></div>\n"
    )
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

async fn refused_page(app: &AppState, person: &str, e: &ToolError) -> Response {
    let viewer = Viewer::load(app, person).await;
    app_shell::refusal(&viewer, Nav::Settings, status_of(e), &e.to_string())
}

async fn load_guide(app: &AppState, person: &str) -> GuideState {
    let has_models = crate::tools::models::list_models(app, person, "", "", "")
        .await
        .ok()
        .and_then(|v| v["models"].as_array().map(|a| !a.is_empty()))
        .unwrap_or(false);
    let defaults = crate::tools::models::get_default_models(app, person).await.ok();
    let has_default_embed =
        defaults.as_ref().is_some_and(|d| d.get("text_embedding").is_some_and(|v| !v.is_null()));
    let has_default_rerank =
        defaults.as_ref().is_some_and(|d| d.get("reranker").is_some_and(|v| !v.is_null()));
    let has_converters = crate::tools::converters::list_converters(app, person, None)
        .await
        .ok()
        .and_then(|v| v["converters"].as_array().map(|a| !a.is_empty()))
        .unwrap_or(false);
    GuideState {
        has_models,
        has_default_embed,
        has_default_rerank,
        defaults,
        has_converters,
        search_enabled: app.config.search.enabled,
        require_mfa: app.identity.local().require_mfa(),
        allow_project_creation: app.allow_project_creation().await,
    }
}

/// The default models of the server, read only: they are chosen in Models, not here (SPEC-0140).
fn render_models_card(defaults: Option<&Value>) -> String {
    let row = |label: &str, kind: &str, absent: &str| {
        let model = defaults.and_then(|d| d.get(kind)).filter(|v| !v.is_null());
        let what = match model {
            Some(m) => format!(
                "<strong>{}</strong> <span class=\"muted\">{} · {} dimensions</span>",
                escape_html(m["name"].as_str().unwrap_or("")),
                escape_html(m["provider"].as_str().unwrap_or("")),
                m["dimension"].as_i64().map_or_else(|| "?".to_string(), |d| d.to_string())
            ),
            None => format!("<span class=\"muted\">{}</span>", escape_html(absent)),
        };
        format!("<tr><td>{}</td><td>{what}</td></tr>", escape_html(label))
    };
    format!(
        "<div class=\"card\"><div class=\"card-h row\"><h2>Models used by search</h2>\
         <a class=\"btn sm\" href=\"/app/models\" data-tip=\"Create models and choose the default of each kind\">Open Models</a></div>\
         <div class=\"card-b col\"><p class=\"muted\">The models are chosen in Models, not here. A project can override them in its indexing profile.</p>\
         <div class=\"table-wrap\"><table><tbody>{}{}{}</tbody></table></div></div></div>",
        row("Text embedding", "text_embedding", "No default model: vector search needs one"),
        row(
            "Image embedding",
            "image_embedding",
            "No default model: images are not vectorized unless a project names one"
        ),
        row("Reranker", "reranker", "No default model: results are not reranked"),
    )
}

async fn render(
    s: &Screen,
    person: &str,
    status: StatusCode,
    banner: Option<String>,
    active_section: Option<&str>,
    typed: Option<&Typed>,
) -> Response {
    let app = &s.app;
    let read = async {
        let list = settings::list_settings(app, person).await?;
        let mut sections = Vec::new();
        for e in list["settings"].as_array().cloned().unwrap_or_default() {
            let name = e["section"].as_str().unwrap_or_default().to_string();
            let mut section = settings::get_setting(app, person, &name).await?;
            if name == "backup"
                && let Ok(status) = settings::backup_status(app, person).await
            {
                section["runs"] = status["runs"].clone();
            }
            sections.push(section);
        }
        let changes = settings::recent_changes(app, person, CHANGES_SHOWN).await?;
        let guide = load_guide(app, person).await;
        Ok::<_, ToolError>((sections, changes, guide))
    };
    match read.await {
        Ok((sections, changes, guide)) => {
            let token = s.csrf.issue(person);
            let viewer = Viewer::load(app, person).await;
            html(
                status,
                page(&viewer, &token, banner, active_section, typed, &sections, &changes, &guide),
            )
        }
        Err(e) => refused_page(app, person, &e).await,
    }
}

fn text(v: &Value, key: &str) -> String {
    escape_html(v[key].as_str().unwrap_or_default())
}

/// One line of the read only view of a section: the label and the value as stored.
fn summary_row(
    spec: &FieldSpec,
    sec_value: &Value,
    secrets: Option<&serde_json::Map<String, Value>>,
) -> String {
    let cur = field_meta::get_path(sec_value, spec.path);
    let shown = match spec.kind {
        FieldKind::Secret => secrets
            .and_then(|m| m.get(spec.path))
            .filter(|s| s["has_value"].as_bool() == Some(true))
            .map(|s| format!("set, ends with {}", s["last4"].as_str().unwrap_or("")))
            .unwrap_or_else(|| "not set".to_string()),
        FieldKind::Bool => {
            if cur.and_then(Value::as_bool) == Some(true) { "Enabled" } else { "Disabled" }
                .to_string()
        }
        FieldKind::PemList => {
            format!("{} key(s)", cur.and_then(Value::as_array).map_or(0, Vec::len))
        }
        FieldKind::FreeMap => {
            format!("{} entr(ies)", cur.and_then(Value::as_object).map_or(0, |m| m.len()))
        }
        _ => fmt_default(cur),
    };
    let unit = spec.unit.map(|u| format!(" {u}")).unwrap_or_default();
    format!(
        "<tr><th scope=\"row\">{}</th><td>{}{}</td></tr>",
        escape_html(spec.label),
        escape_html(&shown),
        escape_html(&unit),
    )
}

/// The refusal shown inside the window that was in use, nothing in the other one.
fn retry_alert(retry: bool, typed: Option<&Typed>, banner: &Option<String>, patch: bool) -> String {
    let this =
        matches!((typed, patch), (Some(Typed::Patch(_)), true) | (Some(Typed::Form(_)), false));
    if retry && this { banner.clone().unwrap_or_default() } else { String::new() }
}

/// The same window, already open: the overlay that `app.js` opens on a click, opened at load.
fn open_now(modal: String) -> String {
    modal.replacen("class=\"overlay\"", "class=\"overlay open\"", 1)
}

fn fmt_default(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => "empty".to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::String(s)) if s.is_empty() => "empty".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) if a.is_empty() => "empty list".to_string(),
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "),
        Some(Value::Object(m)) if m.is_empty() => "{}".to_string(),
        Some(other) => other.to_string(),
    }
}

fn render_field(
    spec: &FieldSpec,
    sec_value: &Value,
    secrets: Option<&serde_json::Map<String, Value>>,
    defaults: &Value,
) -> String {
    let id = format!("cfg-{}-{}", spec.section, spec.path.replace('.', "-"));
    let unit = spec.unit.map(|u| format!(" ({u})")).unwrap_or_default();
    let cur = field_meta::get_path(sec_value, spec.path);
    let def_val = field_meta::get_path(defaults, spec.path);
    let def_text =
        if spec.kind == FieldKind::Secret { "unset".to_string() } else { fmt_default(def_val) };
    let helper = app_shell::tip(&format!("{} Setting: {}.", spec.helper, spec.path));
    let label_html = format!(
        "<div class=\"label-row\"><label for=\"{id}\"><strong>{}</strong>{unit}</label>{helper}</div>",
        escape_html(spec.label),
    );
    let control = match spec.kind {
        FieldKind::Bool => {
            let checked = cur.and_then(Value::as_bool) == Some(true);
            let chk = if checked { " checked" } else { "" };
            format!(
                "<label class=\"check\"><input id=\"{id}\" type=\"checkbox\" name=\"f.{}\" value=\"1\"{chk}> Enabled</label>",
                escape_html(spec.path),
            )
        }
        FieldKind::Int | FieldKind::OptInt => {
            let val = cur.and_then(Value::as_i64).map(|n| n.to_string()).unwrap_or_default();
            format!(
                "<input id=\"{id}\" class=\"input\" type=\"number\" name=\"f.{}\" value=\"{}\">",
                escape_html(spec.path),
                escape_html(&val),
            )
        }
        FieldKind::Choice(opts) => {
            let cur_str = cur.and_then(Value::as_str).unwrap_or("");
            let mut opt_html = String::new();
            for o in opts {
                let sel = if *o == cur_str { " selected" } else { "" };
                opt_html.push_str(&format!(
                    "<option value=\"{}\"{sel}>{}</option>",
                    escape_html(o),
                    escape_html(o)
                ));
            }
            format!(
                "<select id=\"{id}\" class=\"select\" name=\"f.{}\">{opt_html}</select>",
                escape_html(spec.path),
            )
        }
        FieldKind::Text | FieldKind::OptText => {
            let val = cur.and_then(Value::as_str).unwrap_or("");
            format!(
                "<input id=\"{id}\" class=\"input\" type=\"text\" name=\"f.{}\" value=\"{}\">",
                escape_html(spec.path),
                escape_html(val),
            )
        }
        FieldKind::TextList => {
            let lines: Vec<&str> = cur
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            format!(
                "<textarea id=\"{id}\" class=\"textarea\" name=\"f.{}\" rows=\"3\" placeholder=\"One entry per line\">{}</textarea>",
                escape_html(spec.path),
                escape_html(&lines.join("\n")),
            )
        }
        FieldKind::PemList => {
            let blocks: Vec<&str> = cur
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            format!(
                "<textarea id=\"{id}\" class=\"textarea\" name=\"f.{}\" rows=\"5\" placeholder=\"Paste PEM public key blocks separated by a blank line\">{}</textarea>",
                escape_html(spec.path),
                escape_html(&blocks.join("\n\n")),
            )
        }
        FieldKind::FreeMap => {
            let pretty = cur
                .and_then(|v| serde_json::to_string_pretty(v).ok())
                .unwrap_or_else(|| "{}".to_string());
            format!(
                "<textarea id=\"{id}\" class=\"textarea\" name=\"f.{}\" rows=\"5\">{}</textarea>",
                escape_html(spec.path),
                escape_html(&pretty),
            )
        }
        FieldKind::Secret => {
            let state_text = secrets
                .and_then(|m| m.get(spec.path))
                .map(|s| {
                    if s["has_value"].as_bool() == Some(true) {
                        format!("set, ends with {}", escape_html(s["last4"].as_str().unwrap_or("")))
                    } else {
                        "not set".to_string()
                    }
                })
                .unwrap_or_else(|| "not set".to_string());
            format!(
                "<p class=\"muted\">Secret {}: {state_text}</p>\
                 <input id=\"{id}\" class=\"input\" type=\"password\" name=\"s.{}\" autocomplete=\"new-password\" placeholder=\"Leave blank to keep current secret\">\
                 <label class=\"check\"><input type=\"checkbox\" name=\"c.{}\" value=\"1\"> Clear stored secret</label>",
                escape_html(spec.path),
                escape_html(spec.path),
                escape_html(spec.path),
            )
        }
    };
    // A field that matters for one value of a choice follows that choice (choice-fields.js).
    let (when, hidden) = match field_meta::visible_when(spec) {
        Some((choice, values)) => {
            let current = field_meta::get_path(sec_value, choice).and_then(Value::as_str);
            let shown = current.is_some_and(|c| values.contains(&c));
            (
                format!(
                    " data-when-field=\"f.{}\" data-when-values=\"{}\"",
                    escape_html(choice),
                    escape_html(&values.join(","))
                ),
                if shown { "" } else { " hidden" },
            )
        }
        None => (String::new(), ""),
    };
    format!(
        "<div class=\"field\"{when}{hidden}>{label_html}{control}<span class=\"muted\">Default: {}</span></div>\n",
        escape_html(&def_text),
    )
}

fn render_guide(g: &GuideState) -> String {
    let item = |ok: bool, label: &str, href: &str| {
        let badge = if ok {
            "<span class=\"badge ok\">Configured</span>"
        } else {
            "<span class=\"badge\">Recommended</span>"
        };
        format!("<li>{badge} <a href=\"{href}\">{label}</a></li>")
    };
    format!(
        "<div class=\"card\"><div class=\"card-h\"><h2>First run setup guide</h2></div>\
         <div class=\"card-b col\"><p class=\"muted\">Configure the platform from the browser without editing YAML files:</p>\
         <ul>{}{}{}{}{}</ul></div></div>\n",
        item(g.has_models, "Models registry (embedding and reranking providers)", "/app/models"),
        item(g.has_converters, "Document converters (PDF, Office to Markdown)", "/app/converters"),
        item(g.search_enabled, "Search indexing (enable in the search tab below)", "#s-search"),
        item(g.require_mfa, "Require MFA for local accounts (auth tab below)", "#s-auth"),
        item(g.allow_project_creation, "Self service project creation (auth tab below)", "#s-auth"),
    )
}

#[allow(clippy::too_many_arguments)]
fn page(
    viewer: &Viewer,
    token: &str,
    banner: Option<String>,
    active_section: Option<&str>,
    typed: Option<&Typed>,
    sections: &[Value],
    changes: &[Value],
    guide: &GuideState,
) -> String {
    let default_cfg = ServerConfig::default();
    let csrf =
        format!("<input type=\"hidden\" name=\"csrf_token\" value=\"{}\">", escape_html(token));
    let mut tabs = String::new();
    let mut panels = String::new();
    for (i, sec) in sections.iter().enumerate() {
        let name = text(sec, "section");
        let raw_name = sec["section"].as_str().unwrap_or_default();
        let meta = field_meta::section_meta(raw_name);
        let state = field_meta::section_state(
            raw_name,
            &sec["value"],
            sec["secrets"].as_object(),
            guide.has_default_embed,
            guide.has_default_rerank,
        );
        let is_active = match active_section {
            Some(sel) if !sel.is_empty() => sel == raw_name,
            _ => i == 0,
        };
        let active = if is_active { " active" } else { "" };
        let (restart_text, restart_badge) = if sec["restart_required"].as_bool() == Some(true) {
            ("restart required", "<span class=\"badge warning\">restart required</span>")
        } else {
            ("applied", "<span class=\"badge success\">applied</span>")
        };
        tabs.push_str(&format!(
            "<div class=\"tab-row\">\
             <button type=\"button\" class=\"tab{active}\" data-tab=\"s-{name}\">\
             <svg class=\"ico {state_class}\" aria-hidden=\"true\"><use href=\"#i-{ico}\"/></svg>\
             <span>{title}</span></button>{tip}</div>",
            state_class = state.icon_class(),
            ico = meta.icon,
            title = escape_html(meta.title),
            tip = app_shell::tip(&format!("{} Status: {}.", meta.summary, state.label())),
        ));
        let defaults = section_json(&default_cfg, raw_name);
        let secrets_map = sec["secrets"].as_object();
        // After a refusal the window of that section opens again with what was typed.
        let retry = is_active && active_section.is_some_and(|a| !a.is_empty());
        let shown_value = match (retry, typed) {
            (true, Some(Typed::Form(patch))) => overlay(&sec["value"], patch),
            _ => sec["value"].clone(),
        };
        let mut fields_html = String::new();
        let mut summary_rows = String::new();
        for spec in field_meta::shown_in_section(raw_name) {
            fields_html.push_str(&render_field(spec, &shown_value, secrets_map, &defaults));
            if field_meta::applies(spec, &sec["value"]) {
                summary_rows.push_str(&summary_row(spec, &sec["value"], secrets_map));
            }
        }
        let test_form = if meta.testable {
            format!(
                "<form class=\"row\" method=\"post\" action=\"/app/settings/test\">{csrf}\
                 <input type=\"hidden\" name=\"section\" value=\"{name}\">\
                 <button type=\"submit\" class=\"btn sm\" data-tip=\"Try to connect with the stored values, nothing is changed\">Test connection</button></form>\n"
            )
        } else {
            String::new()
        };
        let extra = match raw_name {
            "backup" => render_backup(&csrf, &sec["runs"]),
            "search" => render_models_card(guide.defaults.as_ref()),
            _ => String::new(),
        };
        // The SharePoint settings are read at each use; the others at the next start.
        let when = if raw_name == "sharepoint" {
            "it applies at once"
        } else {
            "it takes effect at the next start"
        };
        let edit_id = format!("edit-{raw_name}");
        let patch_id = format!("patch-{raw_name}");
        let raw_patch = match (retry, typed) {
            (true, Some(Typed::Patch(raw))) if !raw.is_empty() => raw.clone(),
            _ => "{}".to_string(),
        };
        let edit_modal = app_shell::modal_box(
            &edit_id,
            &format!("Edit {}", meta.title),
            &format!(
                "{alert}<form class=\"col\" method=\"post\" action=\"/app/settings/set\">{csrf}\
                 <input type=\"hidden\" name=\"section\" value=\"{name}\">\n\
                 {fields_html}\
                 <div class=\"modal-f\"><button type=\"button\" class=\"btn\" data-close>Cancel</button>\
                 <button type=\"submit\" class=\"btn primary\" data-tip=\"Save this section; {when}\">Save {title}</button></div></form>",
                alert = retry_alert(retry, typed, &banner, false),
                title = escape_html(meta.title),
                when = when,
            ),
        );
        let patch_modal = app_shell::modal_box(
            &patch_id,
            &format!("JSON patch of {}", meta.title),
            &format!(
                "{alert}<form class=\"col\" method=\"post\" action=\"/app/settings/set\">{csrf}\
                 <input type=\"hidden\" name=\"section\" value=\"{name}\">\
                 <div class=\"field\"><label>JSON patch</label><textarea class=\"textarea\" name=\"value\" rows=\"6\">{}</textarea></div>\
                 <div class=\"modal-f\"><button type=\"button\" class=\"btn\" data-close>Cancel</button>\
                 <button type=\"submit\" class=\"btn primary\" data-tip=\"Apply this JSON patch to the section; {when}\">Apply JSON patch</button></div></form>",
                escape_html(&raw_patch),
                alert = retry_alert(retry, typed, &banner, true),
                when = when,
            ),
        );
        // The window that was in use stays open, so the refusal is read where it was typed.
        let (edit_modal, patch_modal) = match (retry, typed) {
            (true, Some(Typed::Form(_))) => (open_now(edit_modal), patch_modal),
            (true, Some(Typed::Patch(_))) => (edit_modal, open_now(patch_modal)),
            _ => (edit_modal, patch_modal),
        };
        let reset = app_shell::confirm(
            &format!("reset-{raw_name}"),
            "Reset to default",
            &format!("Reset {}?", meta.title),
            "The stored values of this section are dropped and the defaults apply again at the next start.",
            "/app/settings/reset",
            &format!("{csrf}<input type=\"hidden\" name=\"section\" value=\"{name}\">"),
        );
        let panel = format!(
            "<section class=\"panel{active}\" id=\"s-{name}\" data-section=\"{name}\">\n\
             <div class=\"card\"><div class=\"card-h row\"><h2>{}</h2>{restart_badge}</div>\
             <div class=\"card-b col\">\n\
             <p class=\"muted\">{}</p>\n\
             <p class=\"muted\">Source: {} ({restart_text})</p>\n\
             <div class=\"table-wrap\"><table><tbody>{summary_rows}</tbody></table></div>\n\
             <div class=\"row\">{edit_trigger}{patch_trigger}{test_form}{reset}</div>\n\
             </div></div>{extra}{edit_modal}{patch_modal}</section>\n",
            escape_html(meta.title),
            escape_html(meta.summary),
            text(sec, "source"),
            edit_trigger = app_shell::modal_trigger(
                &edit_id,
                "Edit",
                "btn primary sm",
                &format!("Change the values of this section; {when}")
            ),
            patch_trigger = app_shell::modal_trigger(
                &patch_id,
                "JSON patch",
                "btn sm ghost",
                "Apply a partial JSON value to this section, for fields the form does not show"
            ),
        );
        panels.push_str(&panel);
    }
    tabs.push_str(
        "<button type=\"button\" class=\"tab\" data-tab=\"s-changes\">Latest changes</button>",
    );
    let mut rows = String::new();
    for c in changes.iter().take(CHANGES_SHOWN) {
        let fields: Vec<&str> = c["fields"]
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        rows.push_str(&format!(
            "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>\n",
            text(c, "at"),
            text(c, "person"),
            text(c, "action"),
            text(c, "target_name"),
            escape_html(&fields.join(", ")),
        ));
    }
    panels.push_str(&format!(
        "<section class=\"panel\" id=\"s-changes\"><div class=\"card\"><div class=\"card-h\"><h2>Latest changes</h2></div><div class=\"table-wrap\"><table>\n<tbody>\n{rows}</tbody>\n</table></div></div></section>\n"
    ));
    let body = format!(
        "{}<div class=\"vtabs\"><div class=\"tabs\" data-tabs=\"st\">{tabs}</div><div id=\"st\">{panels}</div></div>\n\
         <script src=\"/app/assets/js/choice-fields.js\" defer></script>\n",
        render_guide(guide),
    );
    app_shell::page(viewer, Page { screen: Nav::Settings, title: "Settings", body, alert: banner })
}
