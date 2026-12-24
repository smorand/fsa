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
        ("model", _) | ("default", _) => "models",
        _ => "providers",
    }
}

async fn show_changes(State(s): State<Screen>, headers: HeaderMap) -> Response {
    let (person, _) = match resolve_person(&s.app.identity, &headers) {
        Ok(p) => p,
        Err(e) => return unauthorized(&e),
    };
    match s.app.require_admin(&person) {
        Ok(()) => {
            let viewer = Viewer::load(&s.app, &person).await;
            html(StatusCode::OK, changes_page(&viewer))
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
        Some("models") => "models",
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
    models::create_provider_input(
        app,
        person,
        crate::settings::ProviderInput {
            name: field(f, "name"),
            endpoint: field(f, "endpoint"),
            auth_scheme: f
                .get("auth_scheme")
                .map_or_else(|| "none".to_string(), |v| v.trim().to_string()),
            secret: SecretText::new(f.get("secret").cloned().unwrap_or_default()),
            oauth_token_url: given(f, "oauth_token_url"),
            oauth_client_id: given(f, "oauth_client_id"),
            oauth_scope: given(f, "oauth_scope"),
            oauth_resource: given(f, "oauth_resource"),
        },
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
        oauth_token_url: f.get("oauth_token_url").cloned(),
        oauth_client_id: f.get("oauth_client_id").cloned(),
        oauth_scope: f.get("oauth_scope").cloned(),
        oauth_resource: f.get("oauth_resource").cloned(),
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
        Ok::<_, ToolError>((providers, models_, defaults))
    };
    match read.await {
        Ok((providers, models_, defaults)) => {
            // Issued once the page is about to render, so a refused read never
            // leaves a token behind.
            let token = s.csrf.issue(person);
            let viewer = Viewer::load(app, person).await;
            let body = page(&viewer, &token, banner, tab, &providers, &models_, &defaults);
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

/// An icon button posting a small form (test, make default); `title` is its tooltip.
fn icon_post(action: &str, csrf: &str, fields: &str, icon_name: &str, title: &str) -> String {
    format!(
        "<form method=\"post\" action=\"{action}\" class=\"inline\">{csrf}{fields}\
         <button type=\"submit\" class=\"btn icon sm ghost\" data-tip=\"{title}\" aria-label=\"{title}\">{}</button></form>",
        app_shell::icon(icon_name)
    )
}

fn hidden_input(name: &str, value: &str) -> String {
    format!("<input type=\"hidden\" name=\"{name}\" value=\"{}\">", escape_html(value))
}

/// A labelled form row of a modal.
fn labelled(label: &str, control: &str) -> String {
    format!("<div class=\"field\"><label>{}</label>{control}</div>", escape_html(label))
}

fn kind_options(selected: &str) -> String {
    ["text_embedding", "image_embedding", "reranker", "chat"]
        .iter()
        .map(|k| format!("<option{}>{k}</option>", if *k == selected { " selected" } else { "" }))
        .collect()
}

fn provider_form(csrf: &str, p: Option<&Value>) -> String {
    let (action, id_field, name, endpoint, scheme, submit) = match p {
        Some(p) => (
            "/app/models/provider/update",
            hidden_input("provider_id", &text(p, "provider_id")),
            text(p, "name"),
            text(p, "endpoint"),
            text(p, "auth_scheme"),
            "Save provider",
        ),
        None => (
            "/app/models/provider/create",
            String::new(),
            String::new(),
            String::new(),
            "none".to_string(),
            "Create provider",
        ),
    };
    let scheme_opts: String = ["none", "bearer"]
        .iter()
        .map(|o| format!("<option{}>{o}</option>", if *o == scheme { " selected" } else { "" }))
        .collect();
    let clear = if p.is_some() {
        "<label class=\"check\"><input type=\"checkbox\" name=\"clear_secret\" value=\"true\"> Clear the stored secret</label>"
    } else {
        ""
    };
    let (oauth_token_url, oauth_client_id, oauth_scope, oauth_resource) = match p {
        Some(p) => (
            text(p, "oauth_token_url"),
            text(p, "oauth_client_id"),
            text(p, "oauth_scope"),
            text(p, "oauth_resource"),
        ),
        None => (String::new(), String::new(), String::new(), String::new()),
    };
    format!(
        "<form method=\"post\" action=\"{action}\" class=\"col\">{csrf}{id_field}{}{}{}{}{clear}{}{}{}{}\
         <div><button type=\"submit\" class=\"btn primary\">{submit}</button></div></form>",
        labelled(
            "Name",
            &format!("<input class=\"input\" name=\"name\" value=\"{name}\" required>")
        ),
        labelled(
            "Endpoint URL (the OpenAI compatible base, for example http://127.0.0.1:9087/v1)",
            &format!("<input class=\"input\" name=\"endpoint\" value=\"{endpoint}\" required>")
        ),
        labelled(
            "Authentication",
            &format!("<select class=\"select\" name=\"auth_scheme\">{scheme_opts}</select>")
        ),
        labelled(
            "Secret (static bearer or OAuth2 client_secret; write only, left empty keeps the stored one)",
            "<input class=\"input\" name=\"secret\" type=\"password\" autocomplete=\"new-password\">"
        ),
        labelled(
            "OAuth2 token URL (optional, for client_credentials; requires bearer + secret)",
            &format!(
                "<input class=\"input\" name=\"oauth_token_url\" value=\"{oauth_token_url}\" placeholder=\"https://auth.example.com/auth/v1/oidc/token\">"
            )
        ),
        labelled(
            "OAuth2 client id (optional)",
            &format!(
                "<input class=\"input\" name=\"oauth_client_id\" value=\"{oauth_client_id}\" placeholder=\"fsa-embed\">"
            )
        ),
        labelled(
            "OAuth2 scope (optional)",
            &format!(
                "<input class=\"input\" name=\"oauth_scope\" value=\"{oauth_scope}\" placeholder=\"inference:embed\">"
            )
        ),
        labelled(
            "OAuth2 resource (optional)",
            &format!(
                "<input class=\"input\" name=\"oauth_resource\" value=\"{oauth_resource}\" placeholder=\"https://inference.example.com\">"
            )
        ),
    )
}

fn model_form(csrf: &str, providers: &[Value], m: Option<&Value>) -> String {
    match m {
        Some(m) => format!(
            "<form method=\"post\" action=\"/app/models/model/update\" class=\"col\">{csrf}{}{}{}\
             <p class=\"muted\">Kind {} and dimension {} are facts of the model. A new name is measured again.</p>\
             <div><button type=\"submit\" class=\"btn primary\" data-tip=\"Save the changes of this model\">Save model</button></div></form>",
            hidden_input("model_id", &text(m, "model_id")),
            labelled(
                "Name",
                &format!(
                    "<input class=\"input\" name=\"name\" value=\"{}\" required>",
                    text(m, "name")
                )
            ),
            labelled(
                "Max input tokens (0 removes the limit)",
                &format!(
                    "<input class=\"input\" name=\"max_input_tokens\" value=\"{}\">",
                    number_text(m, "max_input_tokens")
                )
            ),
            text(m, "kind"),
            number_text(m, "dimension"),
        ),
        None => {
            let prov: String = providers
                .iter()
                .map(|p| {
                    format!(
                        "<option value=\"{}\">{}</option>",
                        text(p, "provider_id"),
                        text(p, "name")
                    )
                })
                .collect();
            format!(
                "<form method=\"post\" action=\"/app/models/model/create\" class=\"col\">{csrf}{}{}{}{}\
                 <p class=\"muted\">The dimension of an embedding model is measured on the provider when you add it.</p>\
                 <div><button type=\"submit\" class=\"btn primary\" data-tip=\"Register this model; it can then be chosen by projects\">Add model</button></div></form>",
                labelled(
                    "Provider",
                    &format!("<select class=\"select\" name=\"provider_id\">{prov}</select>")
                ),
                labelled(
                    "Model name (as the provider knows it)",
                    "<input class=\"input\" name=\"name\" required>"
                ),
                labelled(
                    "Type",
                    &format!(
                        "<select class=\"select\" name=\"kind\">{}</select>",
                        kind_options("text_embedding")
                    )
                ),
                labelled(
                    "Max input tokens (optional)",
                    "<input class=\"input\" name=\"max_input_tokens\">"
                ),
            )
        }
    }
}

fn page(
    viewer: &Viewer,
    token: &str,
    banner: Option<String>,
    tab: &str,
    providers: &[Value],
    models_: &[Value],
    defaults: &Value,
) -> String {
    let csrf =
        format!("<input type=\"hidden\" name=\"csrf_token\" value=\"{}\">", escape_html(token));
    let on = |t: &str| if tab == t { " active" } else { "" };
    let mut out = format!(
        "<div class=\"tabs\" data-tabs=\"mt\">\
         <button type=\"button\" class=\"tab{}\" data-tab=\"mt-defaults\">Defaults</button>\
         <button type=\"button\" class=\"tab{}\" data-tab=\"mt-providers\">Providers</button>\
         <button type=\"button\" class=\"tab{}\" data-tab=\"mt-models\">Models</button></div>\
         <div id=\"mt\">",
        on("defaults"),
        on("providers"),
        on("models"),
    );
    let mut n = 0usize;

    // Defaults: what each kind uses when a project does not choose.
    out.push_str(&format!(
        "<section class=\"panel{}\" id=\"mt-defaults\"><div class=\"card\"><div class=\"card-h row\"><div class=\"row\"><h2>Defaults</h2>{}</div></div>\
         <div class=\"table-wrap\"><table><thead><tr><th>Used for</th><th>Default model</th><th></th></tr></thead><tbody>\n",
        on("defaults"),
        app_shell::tip(
            "The model each task uses unless a project names its own in its indexing profile. Set a default from the Models tab (star). A text embedding or image embedding default is used at its own measured dimension; changing it means projects already indexed must recalculate."
        )
    ));
    for (kind, what) in [
        ("text_embedding", "Search by text (embeddings)"),
        ("image_embedding", "Search by image (embeddings)"),
        ("reranker", "Reranking of search results"),
    ] {
        let d = &defaults[kind];
        let who = if d.is_null() {
            "<span class=\"muted\">none</span>".to_string()
        } else {
            format!("<strong>{}</strong>", text(d, "name"))
        };
        n += 1;
        let clear = if d.is_null() {
            String::new()
        } else {
            app_shell::confirm_icon(
                &format!("m-default-{n}"),
                "x",
                "Clear this default",
                "Clear this default?",
                &format!("The {kind} default is removed."),
                "/app/models/default/clear",
                &format!("{csrf}<input type=\"hidden\" name=\"kind\" value=\"{kind}\">"),
            )
        };
        out.push_str(&format!(
            "<tr data-default=\"{kind}\"><td>{what}<br><span class=\"muted\">{kind}</span></td><td>{who}</td><td class=\"actions\">{clear}</td></tr>\n"
        ));
    }
    out.push_str("</tbody></table></div></div></section>\n");

    // Providers: where models are served.
    let new_provider = app_shell::modal_trigger(
        "m-new-provider",
        &format!("{} New provider", app_shell::icon("plus")),
        "btn primary",
        "Add a provider",
    );
    out.push_str(&format!(
        "<section class=\"panel{}\" id=\"mt-providers\"><div class=\"card\"><div class=\"card-h row\"><div class=\"row\"><h2>Providers</h2>{}</div>{new_provider}</div>",
        on("providers"),
        app_shell::tip("A provider is one OpenAI compatible endpoint (a local inference server or a cloud API) with its optional secret. Add the provider first, then its models in the Models tab."),
    ));
    if providers.is_empty() {
        out.push_str(&app_shell::empty_state(
            "cpu",
            "No provider yet",
            "Add a provider, then register its models.",
        ));
    } else {
        out.push_str("<div class=\"table-wrap\"><table><thead><tr><th>Name</th><th>Endpoint</th><th>Authentication</th><th>Models</th><th></th></tr></thead><tbody>\n");
        for p in providers {
            let id = text(p, "provider_id");
            let count = models_.iter().filter(|m| m["provider_id"] == p["provider_id"]).count();
            let secret = if p["has_secret"].as_bool() == Some(true) {
                "<span class=\"badge success\">Secret stored</span>"
            } else {
                "<span class=\"badge\">No secret</span>"
            };
            n += 1;
            let edit = app_shell::modal_trigger(
                &format!("m-provider-edit-{n}"),
                &app_shell::icon("edit"),
                "btn icon sm ghost",
                "Edit this provider",
            );
            let edit_box = app_shell::modal_box(
                &format!("m-provider-edit-{n}"),
                "Edit provider",
                &provider_form(&csrf, Some(p)),
            );
            let del = app_shell::confirm_icon(
                &format!("m-provider-{n}"),
                "trash",
                "Delete this provider",
                "Delete this provider?",
                &format!("The provider {} is deleted.", p["name"].as_str().unwrap_or_default()),
                "/app/models/provider/delete",
                &format!("{csrf}{}", hidden_input("provider_id", &id)),
            );
            out.push_str(&format!(
                "<tr data-provider=\"{id}\"><td><strong>{}</strong></td><td><code>{}</code></td><td>{} {secret}</td><td>{count}</td>\
                 <td class=\"actions\"><div class=\"row\">{edit}{del}</div>{edit_box}</td></tr>\n",
                text(p, "name"),
                text(p, "endpoint"),
                text(p, "auth_scheme"),
            ));
        }
        out.push_str("</tbody></table></div>");
    }
    out.push_str(&format!(
        "</div>{}</section>\n",
        app_shell::modal_box("m-new-provider", "New provider", &provider_form(&csrf, None))
    ));

    // Models: what a provider serves, by type.
    let new_model = if providers.is_empty() {
        String::new()
    } else {
        app_shell::modal_trigger(
            "m-new-model",
            &format!("{} New model", app_shell::icon("plus")),
            "btn primary",
            "Register a model of a provider",
        )
    };
    out.push_str(&format!(
        "<section class=\"panel{}\" id=\"mt-models\"><div class=\"card\"><div class=\"card-h row\"><div class=\"row\"><h2>Models</h2>{}</div>{new_model}</div>",
        on("models"),
        app_shell::tip("A model is registered under a provider with its type: text embedding (search by text), image embedding (search by image), reranker or chat. The star makes it the server default of its type; the play button sends it a real request."),
    ));
    if models_.is_empty() {
        let hint = if providers.is_empty() {
            "Add a provider first, in the Providers tab."
        } else {
            "Register the models your providers serve."
        };
        out.push_str(&app_shell::empty_state("cpu", "No model yet", hint));
    } else {
        out.push_str("<div class=\"table-wrap\"><table><thead><tr><th>Model</th><th>Type</th><th>Provider</th><th>Dimension</th><th>Max tokens</th><th></th></tr></thead><tbody>\n");
        for m in models_ {
            let mid = text(m, "model_id");
            let kind = text(m, "kind");
            let provider = providers
                .iter()
                .find(|p| p["provider_id"] == m["provider_id"])
                .map(|p| text(p, "name"))
                .unwrap_or_default();
            let default_badge = if m["is_default"].as_bool() == Some(true) {
                " <span class=\"badge success\">default</span>"
            } else {
                ""
            };
            n += 1;
            let test = icon_post(
                "/app/models/model/test",
                &csrf,
                &hidden_input("model_id", &mid),
                "play",
                "Test this model with a real request",
            );
            let star = if m["is_default"].as_bool() != Some(true)
                && matches!(kind.as_str(), "text_embedding" | "image_embedding" | "reranker")
            {
                icon_post(
                    "/app/models/default/set",
                    &csrf,
                    &format!("{}{}", hidden_input("kind", &kind), hidden_input("model_id", &mid)),
                    "star",
                    "Make it the server default of its type",
                )
            } else {
                String::new()
            };
            let edit = app_shell::modal_trigger(
                &format!("m-model-edit-{n}"),
                &app_shell::icon("edit"),
                "btn icon sm ghost",
                "Edit this model",
            );
            let edit_box = app_shell::modal_box(
                &format!("m-model-edit-{n}"),
                "Edit model",
                &model_form(&csrf, providers, Some(m)),
            );
            let del = app_shell::confirm_icon(
                &format!("m-model-{n}"),
                "trash",
                "Delete this model",
                "Delete this model?",
                &format!("The model {} is deleted.", m["name"].as_str().unwrap_or_default()),
                "/app/models/model/delete",
                &format!("{csrf}{}", hidden_input("model_id", &mid)),
            );
            out.push_str(&format!(
                "<tr data-model=\"{mid}\"><td><strong>{}</strong>{default_badge}</td><td><span class=\"badge\">{kind}</span></td><td>{provider}</td><td>{}</td><td>{}</td>\
                 <td class=\"actions\"><div class=\"row\">{test}{star}{edit}{del}</div>{edit_box}</td></tr>\n",
                text(m, "name"),
                number_text(m, "dimension"),
                number_text(m, "max_input_tokens"),
            ));
        }
        out.push_str("</tbody></table></div>");
    }
    out.push_str("</div>");
    if !providers.is_empty() {
        out.push_str(&app_shell::modal_box(
            "m-new-model",
            "New model",
            &model_form(&csrf, providers, None),
        ));
    }
    out.push_str("</section></div>\n");
    app_shell::page(viewer, Page { screen: Nav::Models, title: "Models", body: out, alert: banner })
}

/// The change log (SPEC-0133 FR-5): the shell of the screen. The rows come from
/// `GET /api/admin/activity` through `changelogs.js`, so a filter reloads the table
/// without a page post; the page itself holds no data and no inline script or style.
fn changes_page(viewer: &Viewer) -> String {
    let multi = |id: &str, label: &str| {
        format!(
            "<div class=\"field\"><label for=\"{id}\">{label}</label>\
             <select id=\"{id}\" class=\"select\" name=\"{id}\" multiple size=\"5\"></select></div>"
        )
    };
    let regex_tip = app_shell::tip(
        "A regular expression tested against project:path, for example ^docs:/reports/.*\\.pdf$. \
         Case insensitive unless the box is ticked. At most 200 characters.",
    );
    let form = format!(
        "<form id=\"cl-form\" autocomplete=\"off\">\
         <div class=\"row\"><div class=\"field\"><label for=\"cl-from\">From</label>\
         <input id=\"cl-from\" class=\"input\" type=\"date\" name=\"from\"></div>\
         <div class=\"field\"><label for=\"cl-to\">To</label>\
         <input id=\"cl-to\" class=\"input\" type=\"date\" name=\"to\"></div></div>\
         {}{}{}\
         <div class=\"field\"><label for=\"cl-target\">Target {regex_tip}</label>\
         <input id=\"cl-target\" class=\"input\" type=\"text\" name=\"target\" maxlength=\"200\">\
         <label class=\"check\"><input id=\"cl-case\" type=\"checkbox\" name=\"case\" value=\"1\"> Case sensitive</label></div>\
         <div class=\"field\"><label for=\"cl-kind\">Type</label>\
         <select id=\"cl-kind\" class=\"select\" name=\"kind\"><option value=\"all\">All</option>\
         <option value=\"file\">File activity</option><option value=\"setting\">Setting changes</option></select></div>\
         <div class=\"row\"><button type=\"submit\" class=\"btn primary\">Apply</button>\
         <button type=\"button\" id=\"cl-reset\" class=\"btn\">Reset</button></div></form>",
        multi("cl-person", "Users"),
        multi("cl-op", "Actions"),
        multi("cl-project", "Projects"),
    );
    let mut out = format!(
        "<div class=\"card\"><div class=\"card-h row\"><h2>Change logs</h2>{}</div>\
         <div class=\"card-b\" id=\"cl-root\" data-endpoint=\"/api/admin/activity\" data-facets=\"/api/admin/activity/facets\">\
         <div id=\"cl-chips\" class=\"row\"></div>\
         <div class=\"table-wrap\"><table id=\"cl-table\"><thead><tr><th>When</th><th>Who</th><th>Action</th>\
         <th>Project</th><th>Target</th><th>Details</th><th>Type</th></tr></thead><tbody id=\"cl-body\"></tbody></table></div>\
         <div id=\"cl-empty\" hidden>{}</div>\
         <p id=\"cl-trunc\" class=\"muted\" hidden>Only part of the history was scanned for this pattern. Load more to continue.</p>\
         <button type=\"button\" id=\"cl-more\" class=\"btn\" hidden>Load more</button></div></div>\n",
        app_shell::modal_trigger(
            "m-search-logs",
            "Search",
            "btn primary",
            "Filter the log by date, user, action, project and target"
        ),
        app_shell::empty_state("clock", "No entry", "No activity matches these filters."),
    );
    out.push_str(&app_shell::modal_box("m-search-logs", "Search the change logs", &form));
    out.push_str("<script src=\"/app/assets/js/changelogs.js\" defer></script>");
    app_shell::page(
        viewer,
        Page { screen: Nav::ChangeLogs, title: "Change logs", body: out, alert: None },
    )
}
