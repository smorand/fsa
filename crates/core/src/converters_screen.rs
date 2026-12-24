//! `/app/converters*`: the converters screen for platform administrators
//! (SPEC-0106 US-0320, DEC-013, DEC-015, DEC-020).
//!
//! It shows the converters, the platform default, the projects that have a
//! converter and the latest converter changes, with one form per operation.
//! Every action calls the typed functions of `tools::converters`, the ones the
//! `admin.*` tools call, so the admin check and every rule stay in one place:
//! this module adds the HTML and the translation of form text to tool input.
//!
//! Same structure as the models screen: identity, then the administrator
//! check, then the one time token, with its own [`CsrfStore`]. No secret is
//! rendered: the answers carry `has_secret` only, the secret input has no
//! value, and an empty secret on an edit keeps the stored one.

use crate::app_shell::{self, Page, Screen as Nav, Viewer};
use crate::errors::{Result, ToolError};
use crate::settings::ConverterInput;
use crate::state::AppState;
use crate::token_screen::{CsrfStore, check_csrf, escape_html, resolve_person};
use crate::tools::converters;
use axum::extract::{Form, Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;

/// How many changes the page lists, newest first.
const CHANGES_SHOWN: usize = 20;

/// The converters screen router, always mounted. Owns its own [`CsrfStore`].
pub fn router(state: Arc<AppState>) -> Router {
    let screen = Screen { app: state, csrf: Arc::new(CsrfStore::default()) };
    Router::new()
        .route("/app/converters", get(show))
        .route("/app/converters/{group}/{action}", post(act))
        .with_state(screen)
}

#[derive(Clone)]
struct Screen {
    app: Arc<AppState>,
    csrf: Arc<CsrfStore>,
}

/// The form fields by name: the names of the tool inputs plus `csrf_token`.
type Fields = HashMap<String, String>;

async fn show(State(s): State<Screen>, headers: HeaderMap) -> Response {
    let (person, _) = match resolve_person(&s.app.identity, &headers) {
        Ok(p) => p,
        Err(e) => return unauthorized(&e),
    };
    render(&s, &person, StatusCode::OK, None).await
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
    let app = &s.app;
    let done = match (group.as_str(), action.as_str()) {
        ("converter", "create") => converters::create_converter(app, &person, input(&fields)).await,
        ("converter", "update") => {
            converters::update_converter(
                app,
                &person,
                &field(&fields, "converter_id"),
                input(&fields),
            )
            .await
        }
        ("converter", "delete") => {
            converters::delete_converter(app, &person, &field(&fields, "converter_id")).await
        }
        ("converter", "test") => {
            return match crate::settings::probe::probe_converter(
                app,
                &person,
                &field(&fields, "converter_id"),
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
                    render(&s, &person, st, Some(banner)).await
                }
                Err(e) => {
                    render(&s, &person, status_of(&e), Some(app_shell::alert(&e.to_string()))).await
                }
            };
        }
        ("default", "set") => {
            converters::set_default_converter(app, &person, &field(&fields, "converter_id")).await
        }
        ("default", "clear") => converters::clear_default_converter(app, &person).await,
        ("project", "set") => {
            converters::set_project_converter(
                app,
                &person,
                &field(&fields, "project_id"),
                &field(&fields, "converter_id"),
            )
            .await
        }
        ("project", "clear") => {
            converters::clear_project_converter(app, &person, &field(&fields, "project_id")).await
        }
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    match done {
        Ok(_) => (StatusCode::SEE_OTHER, [(header::LOCATION, "/app/converters")]).into_response(),
        Err(e) => render(&s, &person, status_of(&e), Some(app_shell::alert(&e.to_string()))).await,
    }
}

fn field(f: &Fields, name: &str) -> String {
    f.get(name).map(|v| v.trim().to_string()).unwrap_or_default()
}

/// A text field as the tool input: absent or empty is not given, anything
/// else goes untrimmed so the rule module words its own refusal (a name of
/// spaces is "must be 1 to 64 characters", not "missing").
fn text_input(f: &Fields, name: &str) -> Option<Value> {
    f.get(name).filter(|v| !v.is_empty()).map(|v| json!(v))
}

/// A list typed in a text area: one item per line, blank lines dropped.
fn lines(text: &str) -> Vec<String> {
    text.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect()
}

/// Extensions typed with commas, spaces or both.
fn extensions(text: &str) -> Vec<String> {
    text.split(|c: char| c == ',' || c.is_whitespace())
        .filter(|e| !e.is_empty())
        .map(String::from)
        .collect()
}

/// A whole number when the text is one, else the text, so the rule module
/// words the refusal.
fn number_input(f: &Fields, name: &str) -> Option<Value> {
    let v = field(f, name);
    if v.is_empty() {
        return None;
    }
    Some(v.parse::<i64>().map_or_else(|_| json!(v), |n| json!(n)))
}

/// The tool input of a create or an update form. `response_field` and
/// `extensions` are sent whenever the form carries them, even empty, so an
/// edit can blank them (the registry keeps only a field not given). The
/// secret is sent only when typed; `clear_secret` is the box ticked.
fn input(f: &Fields) -> ConverterInput {
    let command = f.get("command").map(|c| json!(lines(c))).filter(|c| c != &json!([]));
    ConverterInput {
        name: text_input(f, "name"),
        form: text_input(f, "form"),
        command,
        url: text_input(f, "url"),
        auth_header: text_input(f, "auth_header"),
        secret: text_input(f, "secret"),
        file_field: text_input(f, "file_field"),
        response_field: f.get("response_field").map(|v| json!(v.trim())),
        extensions: f.get("extensions").map(|v| json!(extensions(v))),
        max_input_bytes: number_input(f, "max_input_bytes"),
        timeout_seconds: number_input(f, "timeout_seconds"),
        mode: text_input(f, "mode"),
        poll_interval_seconds: number_input(f, "poll_interval_seconds"),
        max_poll_errors: number_input(f, "max_poll_errors"),
        oauth_token_url: f.get("oauth_token_url").map(|v| json!(v.trim())),
        oauth_client_id: f.get("oauth_client_id").map(|v| json!(v.trim())),
        oauth_scope: f.get("oauth_scope").map(|v| json!(v.trim())),
        oauth_resource: f.get("oauth_resource").map(|v| json!(v.trim())),
        converter_id: None,
        clear_secret: f
            .get("clear_secret")
            .filter(|v| !v.is_empty() && *v != "false")
            .map(|_| json!(true)),
    }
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

/// Everything the page shows.
struct Rows {
    converters: Vec<Value>,
    default: Value,
    /// `(project_id, converter)` for each project that has a converter.
    projects: Vec<(String, Value)>,
    changes: Vec<crate::settings::Change>,
}

/// Every converter (the tool answers 100 at a time, so one loop), the default, the projects with a converter (one
/// read per project) and the latest converter changes. The administrator
/// check is the first call's.
async fn read_rows(app: &AppState, person: &str) -> Result<Rows> {
    let mut converters_ = Vec::new();
    let mut marker: Option<Value> = None;
    loop {
        let answer = converters::list_converters(app, person, marker.take()).await?;
        converters_.extend(answer["converters"].as_array().cloned().unwrap_or_default());
        match answer["marker"].as_str() {
            Some(m) => marker = Some(json!(m)),
            None => break,
        }
    }
    let default = converters::get_default_converter(app, person).await?["converter"].clone();
    let mut projects = Vec::new();
    for p in app.admin.list_all_projects().await? {
        let c = converters::get_project_converter(app, person, &p.id).await;
        // A project removed for good between the two reads is not worth a refusal.
        if let Ok(v) = c
            && !v["converter"].is_null()
        {
            projects.push((p.id, v["converter"].clone()));
        }
    }
    let changes = converters::list_converter_changes(app, person, CHANGES_SHOWN).await?;
    Ok(Rows { converters: converters_, default, projects, changes })
}

/// The page, or the refusal of the registry when the caller may not read it.
/// `refused` is the text of the action that failed, shown above the forms.
async fn render(s: &Screen, person: &str, status: StatusCode, banner: Option<String>) -> Response {
    match read_rows(&s.app, person).await {
        Ok(rows) => {
            // Issued once the page is about to render, so a refused read never
            // leaves a token behind.
            let token = s.csrf.issue(person);
            let viewer = Viewer::load(&s.app, person).await;
            html(status, page(&viewer, &token, banner, &rows))
        }
        Err(e) => refused_page(&s.app, person, &e).await,
    }
}

/// A refusal of the registry: the shell with the alert, the status of the error, the text
/// the bare error page held.
async fn refused_page(app: &AppState, person: &str, e: &ToolError) -> Response {
    let viewer = Viewer::load(app, person).await;
    app_shell::refusal(&viewer, Nav::Converters, status_of(e), &e.to_string())
}

fn text(v: &Value, key: &str) -> String {
    escape_html(v[key].as_str().unwrap_or_default())
}

/// The strings of a JSON list, for a text field.
fn list_of(v: &Value, key: &str) -> Vec<String> {
    v[key]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect())
        .unwrap_or_default()
}

fn page(viewer: &Viewer, token: &str, banner: Option<String>, rows: &Rows) -> String {
    let csrf =
        format!("<input type=\"hidden\" name=\"csrf_token\" value=\"{}\">", escape_html(token));
    let mut out = String::from(
        "<div class=\"card\"><div class=\"card-b\"><p class=\"muted\">\
         A document converter turns a binary file (PDF, Word, PowerPoint, audio, video) into Markdown \
         with its images, OCR text, tables and headings, so it can be read and searched. \
         A converter is either a <strong>program</strong> run on this machine (such as <code>doc-convert</code>) \
         or an <strong>HTTP service</strong>. The <strong>default</strong> converter is used by every project \
         that does not choose its own, in its Settings tab or when it is created.\
         </p></div></div>\n",
    );
    let default_id = rows.default["converter_id"].as_str().unwrap_or_default().to_string();
    let who = if rows.default.is_null() { "none".to_string() } else { text(&rows.default, "name") };
    out.push_str(&format!(
        "<div class=\"card\"><div class=\"card-h\"><h2>Default converter</h2></div><div class=\"card-b row\">\
         <span data-default=\"converter\">{who}</span>{}</div></div>\n",
        app_shell::confirm(
            "m-default-clear",
            "Clear",
            "Clear this default?",
            "The default converter is removed.",
            "/app/converters/default/clear",
            &csrf
        )
    ));

    // The list: one line per converter, the actions as icons with a tooltip.
    let mut boxes = String::new();
    let mut table = String::new();
    for c in &rows.converters {
        let id = text(c, "converter_id");
        let doco = c["form"] == "doco";
        let http = c["form"] == "http" || doco;
        let kind = if doco {
            format!("Doco service ({})", c["mode"].as_str().unwrap_or("async"))
        } else if http {
            "HTTP service".to_string()
        } else {
            "Program".to_string()
        };
        let target = if http {
            text(c, "url")
        } else {
            escape_html(&list_of(c, "command").first().cloned().unwrap_or_default())
        };
        let secret = if http {
            if c["has_secret"].as_bool() == Some(true) { " Secret stored" } else { " No secret" }
        } else {
            ""
        };
        let is_default = c["converter_id"].as_str() == Some(default_id.as_str());
        let default_cell = if is_default {
            "<span class=\"badge success\">default</span>".to_string()
        } else {
            format!(
                "<form method=\"post\" action=\"/app/converters/default/set\" class=\"inline\">{csrf}\
                 <input type=\"hidden\" name=\"converter_id\" value=\"{id}\">\
                 <button type=\"submit\" class=\"btn sm\" data-tip=\"Use this converter for every project without its own\">Make default</button></form>"
            )
        };
        let edit_id = format!("m-edit-{id}");
        let test_form = format!(
            "<form method=\"post\" action=\"/app/converters/converter/test\" class=\"inline\">{csrf}\
             <input type=\"hidden\" name=\"converter_id\" value=\"{id}\">\
             <button type=\"submit\" class=\"btn icon sm ghost\" data-tip=\"Test this converter with a real request\" aria-label=\"Test this converter\">{}</button></form>",
            app_shell::icon("play")
        );
        let edit_button = app_shell::modal_trigger(
            &edit_id,
            &app_shell::icon("edit"),
            "btn icon sm ghost",
            "Edit this converter",
        );
        let delete_button = app_shell::confirm(
            &format!("m-converter-{id}"),
            "Delete",
            "Delete this converter?",
            &format!("The converter {} is deleted.", c["name"].as_str().unwrap_or_default()),
            "/app/converters/converter/delete",
            &format!("{csrf}<input type=\"hidden\" name=\"converter_id\" value=\"{id}\">"),
        );
        table.push_str(&format!(
            "<tr data-converter=\"{id}\"><td><strong>{}</strong></td><td>{kind}</td>\
             <td><code>{target}</code><span class=\"muted\">{secret}</span></td>\
             <td>{}</td><td>{default_cell}</td><td><div class=\"row\">{test_form}{edit_button}{delete_button}</div></td></tr>\n",
            text(c, "name"),
            escape_html(&list_of(c, "extensions").join(", ")),
        ));
        boxes.push_str(&app_shell::modal_box(
            &edit_id,
            &format!("Edit {}", c["name"].as_str().unwrap_or_default()),
            &edit_form(&csrf, c),
        ));
    }
    let list = if rows.converters.is_empty() {
        app_shell::empty_state(
            "layers",
            "No converter yet",
            "Add one with the button above, then make it the default.",
        )
    } else {
        format!(
            "<div class=\"table-wrap\"><table><thead><tr><th>Name</th><th>Type</th><th>Command or URL</th>\
             <th>Extensions</th><th>Default</th><th>Actions</th></tr></thead><tbody>{table}</tbody></table></div>"
        )
    };
    out.push_str(&format!(
        "<div class=\"card\"><div class=\"card-h row\"><div class=\"row\"><h2>Converters</h2>{tip}</div>{trigger}</div>\
         <div class=\"card-b\">{list}</div></div>\n{boxes}{modal}",
        tip = app_shell::tip(
            "One line per converter. The play button tests it, the pencil edits it, Make default sets the converter every project uses unless it has its own. A program needs {document} in its command; an HTTP service receives the file by POST and its secret is stored encrypted; a doco service takes the file as a job and the companion is written when the job ends."
        ),
        trigger = app_shell::modal_trigger(
            "m-new-converter",
            &format!("{} New converter", app_shell::icon("plus")),
            "btn primary",
            "Add a document converter"
        ),
        modal = app_shell::modal_box("m-new-converter", "New converter", &new_form(&csrf)),
    ));

    // The projects that have their own converter.
    out.push_str("<div class=\"card\"><div class=\"card-h\"><h2>Projects with their own converter</h2></div><div class=\"card-b col\"><ul>\n");
    for (id, c) in &rows.projects {
        let pid = escape_html(id);
        out.push_str(&format!(
            "<li data-project=\"{pid}\">{pid}: {}\n{}</li>\n",
            text(c, "name"),
            app_shell::confirm(
                &format!("m-project-{pid}"),
                "Clear",
                "Clear this project converter?",
                &format!("The converter of project {id} is removed."),
                "/app/converters/project/clear",
                &format!("{csrf}<input type=\"hidden\" name=\"project_id\" value=\"{pid}\">"),
            ),
        ));
    }
    out.push_str(&format!(
        "</ul>\n<form method=\"post\" action=\"/app/converters/project/set\" class=\"row\">{csrf}\
         <input class=\"input\" name=\"project_id\" placeholder=\"project id\"><select class=\"select\" name=\"converter_id\">"
    ));
    for c in &rows.converters {
        out.push_str(&format!(
            "<option value=\"{}\">{}</option>",
            text(c, "converter_id"),
            text(c, "name")
        ));
    }
    out.push_str(
        "</select><button type=\"submit\" class=\"btn\" data-tip=\"Use this converter for the chosen project\">Set project converter</button></form></div></div>\n",
    );
    out.push_str("<div class=\"card\"><div class=\"card-h\"><h2>Latest changes</h2></div><div class=\"table-wrap\"><table>\n<tbody>\n");
    for c in &rows.changes {
        out.push_str(&format!(
            "<tr><td>{}</td><td>{}</td><td>{}</td><td>{} {}</td><td>{}</td></tr>\n",
            escape_html(&c.at),
            escape_html(&c.person),
            escape_html(&c.action),
            escape_html(&c.target_kind),
            escape_html(&c.target_name),
            escape_html(&c.fields.join(", ")),
        ));
    }
    out.push_str("</tbody>\n</table></div></div>\n");
    app_shell::page(
        viewer,
        Page { screen: Nav::Converters, title: "Document converters", body: out, alert: banner },
    )
}

/// A labelled field of the converter forms.
fn lab(label: &str, hint: &str, control: &str) -> String {
    format!(
        "<div class=\"field\"><label>{}</label>{control}<span class=\"muted\">{}</span></div>",
        escape_html(label),
        escape_html(hint)
    )
}

/// The fields the two kinds share.
fn common_fields(ext: &str, max: &str, timeout: &str) -> String {
    format!(
        "{}{}{}",
        lab(
            "File extensions",
            "Only these file types are converted, separated by commas (empty: the converter decides).",
            &format!(
                "<input class=\"input\" name=\"extensions\" value=\"{}\" placeholder=\"pdf, docx, pptx\">",
                escape_html(ext)
            ),
        ),
        lab(
            "Size limit (bytes)",
            "Largest file sent and largest answer accepted.",
            &format!(
                "<input class=\"input\" name=\"max_input_bytes\" value=\"{}\" placeholder=\"536870912\">",
                escape_html(max)
            ),
        ),
        lab(
            "Timeout (seconds)",
            "A conversion running longer is stopped.",
            &format!(
                "<input class=\"input\" name=\"timeout_seconds\" value=\"{}\" placeholder=\"900\">",
                escape_html(timeout)
            ),
        ),
    )
}

fn program_fields(name: &str, command: &str) -> String {
    format!(
        "{}{}",
        lab(
            "Name",
            "How the converter is called in lists.",
            &format!(
                "<input class=\"input\" name=\"name\" value=\"{}\" required placeholder=\"Docling local\">",
                escape_html(name)
            ),
        ),
        lab(
            "Command, one word per line",
            "Use {document} for the file and, if the program writes files, {outdir} for the output folder.",
            &format!(
                "<textarea class=\"textarea\" name=\"command\" rows=\"5\" placeholder=\"doc-convert\n--quiet\n-o\n{{outdir}}\n{{document}}\">{}</textarea>",
                escape_html(command)
            ),
        ),
    )
}

fn http_fields(
    name: &str,
    url: &str,
    header: &str,
    file_field: &str,
    response_field: &str,
    edit: bool,
) -> String {
    format!(
        "{}{}{}{}{}{}",
        lab(
            "Name",
            "How the converter is called in lists.",
            &format!(
                "<input class=\"input\" name=\"name\" value=\"{}\" required placeholder=\"Docling service\">",
                escape_html(name)
            ),
        ),
        lab(
            "URL",
            "The service that receives the file (POST, multipart). Redirects are never followed.",
            &format!(
                "<input class=\"input\" name=\"url\" value=\"{}\" placeholder=\"https://convert.example.com/v1/convert\">",
                escape_html(url)
            ),
        ),
        lab(
            "Authentication header",
            "Header that carries the secret, usually Authorization.",
            &format!(
                "<input class=\"input\" name=\"auth_header\" value=\"{}\" placeholder=\"Authorization\">",
                escape_html(header)
            ),
        ),
        lab(
            "Secret",
            "Stored encrypted and never shown again. Leave empty to keep the stored one.",
            "<input class=\"input\" name=\"secret\" type=\"password\" autocomplete=\"new-password\">",
        ) + &if edit {
            "<label class=\"check\"><input type=\"checkbox\" name=\"clear_secret\"> Clear the stored secret</label>".to_string()
        } else {
            String::new()
        },
        lab(
            "Name of the file field",
            "Form field that carries the file (default file).",
            &format!(
                "<input class=\"input\" name=\"file_field\" value=\"{}\" placeholder=\"file\">",
                escape_html(file_field)
            ),
        ),
        lab(
            "JSON field with the Markdown",
            "Only when the service answers JSON that is not the standard bundle.",
            &format!(
                "<input class=\"input\" name=\"response_field\" value=\"{}\">",
                escape_html(response_field)
            ),
        ),
    )
}

/// The doco fields: the address and secret of an http service, the mode,
/// polling, and optional OAuth 2.0 `client_credentials` (SPEC-0127, SPEC-0146).
#[allow(clippy::too_many_arguments)]
fn doco_fields(
    name: &str,
    url: &str,
    header: &str,
    mode: &str,
    poll: &str,
    errors: &str,
    oauth_token_url: &str,
    oauth_client_id: &str,
    oauth_scope: &str,
    oauth_resource: &str,
    create: bool,
) -> String {
    let sel = |m: &str| if mode == m { " selected" } else { "" };
    let clear = if create {
        String::new()
    } else {
        "<label class=\"check\"><input type=\"checkbox\" name=\"clear_secret\"> Clear the stored secret</label>".to_string()
    };
    format!(
        "{}{}{}{}{}{}{}{}{}{}{}",
        lab(
            "Name",
            "How the converter is called in lists.",
            &format!(
                "<input class=\"input\" name=\"name\" value=\"{}\" required placeholder=\"Doco\">",
                escape_html(name)
            ),
        ),
        lab(
            "URL",
            "The doco address ending in /api/v1. Redirects are never followed.",
            &format!(
                "<input class=\"input\" name=\"url\" value=\"{}\" placeholder=\"http://127.0.0.1:5003/api/v1\">",
                escape_html(url)
            ),
        ),
        lab(
            "Authentication header",
            "Header that carries the static token, usually Authorization. Ignored when OAuth2 client_credentials is set.",
            &format!(
                "<input class=\"input\" name=\"auth_header\" value=\"{}\" placeholder=\"Authorization\">",
                escape_html(header)
            ),
        ),
        lab(
            "Token / OAuth2 client secret",
            "Static header value or OAuth2 client_secret, stored encrypted and never shown again. Leave empty to keep the stored one.",
            "<input class=\"input\" name=\"secret\" type=\"password\" autocomplete=\"new-password\">",
        ) + &clear,
        lab(
            "Mode",
            "Async: the document is handed over and its companion is written when doco ends. Sync: the call waits for doco.",
            &format!(
                "<select class=\"select\" name=\"mode\"><option value=\"async\"{}>Async</option>\
                 <option value=\"sync\"{}>Sync</option></select>",
                sel("async"),
                sel("sync")
            ),
        ),
        lab(
            "Poll interval (seconds)",
            "Time between two questions to doco about its jobs. Default 5.",
            &format!(
                "<input class=\"input\" name=\"poll_interval_seconds\" value=\"{}\" placeholder=\"5\">",
                escape_html(poll)
            ),
        ),
        lab(
            "Failed polls before a job fails",
            "Consecutive polls that fail before a tracked job is marked failed. Default 20.",
            &format!(
                "<input class=\"input\" name=\"max_poll_errors\" value=\"{}\" placeholder=\"20\">",
                escape_html(errors)
            ),
        ),
        lab(
            "OAuth2 token URL (optional)",
            "OAuth2 token endpoint for client_credentials. Requires OAuth2 client id and secret.",
            &format!(
                "<input class=\"input\" name=\"oauth_token_url\" value=\"{}\" placeholder=\"https://auth.example.com/auth/v1/oidc/token\">",
                escape_html(oauth_token_url)
            ),
        ),
        lab(
            "OAuth2 client id (optional)",
            "OAuth2 client identifier sent to the token endpoint.",
            &format!(
                "<input class=\"input\" name=\"oauth_client_id\" value=\"{}\" placeholder=\"fsa-doco\">",
                escape_html(oauth_client_id)
            ),
        ),
        lab(
            "OAuth2 scope (optional)",
            "Optional space separated scopes requested for doco tokens.",
            &format!(
                "<input class=\"input\" name=\"oauth_scope\" value=\"{}\" placeholder=\"doco:convert\">",
                escape_html(oauth_scope)
            ),
        ),
        lab(
            "OAuth2 resource (optional)",
            "Optional RFC 8707 resource / audience indicator for doco tokens.",
            &format!(
                "<input class=\"input\" name=\"oauth_resource\" value=\"{}\" placeholder=\"https://doco.example.com\">",
                escape_html(oauth_resource)
            ),
        ),
    )
}

/// The new converter form: one tab per kind, each its own form.
fn new_form(csrf: &str) -> String {
    format!(
        "<div class=\"tabs\" data-tabs=\"nc\">\
         <button type=\"button\" class=\"tab active\" data-tab=\"nc-program\">Program</button>\
         <button type=\"button\" class=\"tab\" data-tab=\"nc-http\">HTTP service</button>\
         <button type=\"button\" class=\"tab\" data-tab=\"nc-doco\">Doco service</button></div>\
         <div id=\"nc\">\
         <section class=\"panel active\" id=\"nc-program\"><form class=\"col\" method=\"post\" action=\"/app/converters/converter/create\">{csrf}\
         <input type=\"hidden\" name=\"form\" value=\"program\">{}{}\
         <div><button type=\"submit\" class=\"btn primary\" data-tip=\"Register this converter; it can then be chosen as default or per project\">Create converter</button></div></form></section>\
         <section class=\"panel\" id=\"nc-http\"><form class=\"col\" method=\"post\" action=\"/app/converters/converter/create\">{csrf}\
         <input type=\"hidden\" name=\"form\" value=\"http\">{}{}\
         <div><button type=\"submit\" class=\"btn primary\" data-tip=\"Register this converter; it can then be chosen as default or per project\">Create converter</button></div></form></section>\
         <section class=\"panel\" id=\"nc-doco\"><form class=\"col\" method=\"post\" action=\"/app/converters/converter/create\">{csrf}\
         <input type=\"hidden\" name=\"form\" value=\"doco\">{}{}\
         <div><button type=\"submit\" class=\"btn primary\" data-tip=\"Register this converter; it can then be chosen as default or per project\">Create converter</button></div></form></section></div>",
        program_fields("", ""),
        common_fields("", "", ""),
        http_fields("", "", "", "", "", false),
        common_fields("", "", ""),
        doco_fields("", "", "", "async", "", "", "", "", "", "", true),
        common_fields("", "", ""),
    )
}

/// The edit form of one converter: the fields of its own kind.
fn edit_form(csrf: &str, c: &Value) -> String {
    let id = text(c, "converter_id");
    let http = c["form"] == "http";
    let kind_fields = if c["form"] == "doco" {
        doco_fields(
            c["name"].as_str().unwrap_or_default(),
            c["url"].as_str().unwrap_or_default(),
            c["auth_header"].as_str().unwrap_or_default(),
            c["mode"].as_str().unwrap_or("async"),
            &c["poll_interval_seconds"].as_i64().map(|n| n.to_string()).unwrap_or_default(),
            &c["max_poll_errors"].as_i64().map(|n| n.to_string()).unwrap_or_default(),
            c["oauth_token_url"].as_str().unwrap_or_default(),
            c["oauth_client_id"].as_str().unwrap_or_default(),
            c["oauth_scope"].as_str().unwrap_or_default(),
            c["oauth_resource"].as_str().unwrap_or_default(),
            false,
        )
    } else if http {
        http_fields(
            c["name"].as_str().unwrap_or_default(),
            c["url"].as_str().unwrap_or_default(),
            c["auth_header"].as_str().unwrap_or_default(),
            c["file_field"].as_str().unwrap_or_default(),
            c["response_field"].as_str().unwrap_or_default(),
            true,
        )
    } else {
        program_fields(c["name"].as_str().unwrap_or_default(), &list_of(c, "command").join("\n"))
    };
    format!(
        "<form class=\"col\" method=\"post\" action=\"/app/converters/converter/update\">{csrf}\
         <input type=\"hidden\" name=\"converter_id\" value=\"{id}\">{kind_fields}{}\
         <div><button type=\"submit\" class=\"btn primary\" data-tip=\"Save the changes of this converter\">Save</button></div></form>",
        common_fields(
            &list_of(c, "extensions").join(", "),
            &c["max_input_bytes"].to_string(),
            &c["timeout_seconds"].to_string(),
        ),
    )
}
