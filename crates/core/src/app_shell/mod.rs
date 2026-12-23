//! The shared page shell of the browser screens and the design assets (SPEC-0118).
//!
//! Every screen builds its document through [`page`] (head, sidebar, top bar, page head) and
//! its parts through [`alert`], [`empty_state`] and [`confirm`]; no screen writes a
//! `<!doctype>` of its own. The look comes from the files of `app-design` embedded in the
//! binary ([`assets`]); a page carries no inline style or script. Only the look lives here:
//! routes, identity, anti forgery and authorization stay in the screens.

pub mod assets;

use crate::errors::ToolError;
use crate::state::AppState;
use crate::token_screen::escape_html;
use axum::Json;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::json;

/// The seven screens, in the order the sidebar lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    Tokens,
    Trash,
    DeletedProjects,
    FileMetadata,
    Models,
    Converters,
    Settings,
    /// The record of platform setting changes, just after Settings.
    ChangeLogs,
    /// The menu page after sign in (SPEC-0120), listed in its own block of the sidebar.
    Home,
    /// The own password page.
    Account,
    /// Personal access tokens screen (SPEC-0122).
    AccessTokens,
    /// The users administration screen.
    Users,
    /// The Google Drive screen (SPEC-0137), opened from the person menu.
    Drive,
    /// The SharePoint screen (SPEC-0144), opened from the person menu.
    Sharepoint,
    /// The storage backends screen (SPEC-0138), platform admin.
    Storage,
}

impl Screen {
    /// The Administration block of the sidebar, in the order it is shown.
    const ALL: [Screen; 7] = [
        Screen::Users,
        Screen::DeletedProjects,
        Screen::Storage,
        Screen::Models,
        Screen::Converters,
        Screen::Settings,
        Screen::ChangeLogs,
    ];

    /// The route, with no query: what the sidebar link points at.
    pub fn href(self) -> &'static str {
        match self {
            Screen::Tokens => "/app/tokens",
            Screen::Trash => "/app/trash",
            Screen::DeletedProjects => "/app/deleted-projects",
            Screen::FileMetadata => "/app/file-metadata",
            Screen::Models => "/app/models",
            Screen::Converters => "/app/converters",
            Screen::Settings => "/app/settings",
            Screen::ChangeLogs => "/app/change-logs",
            Screen::Home => "/app/home",
            Screen::Account => "/app/account",
            Screen::AccessTokens => "/app/access-tokens",
            Screen::Users => "/app/users",
            Screen::Drive => "/app/drive",
            Screen::Sharepoint => "/app/sharepoint",
            Screen::Storage => "/app/storage",
        }
    }

    /// The name the screen is shown under (a card of the menu page, the sidebar).
    pub fn title(self) -> &'static str {
        self.label()
    }

    /// The icon of the screen, by name.
    pub fn icon_name(self) -> &'static str {
        self.icon()
    }

    fn label(self) -> &'static str {
        match self {
            Screen::Tokens => "Git tokens",
            Screen::Trash => "Trash",
            Screen::DeletedProjects => "Deleted projects",
            Screen::FileMetadata => "File metadata",
            Screen::Models => "Models",
            Screen::Converters => "Document converters",
            Screen::Settings => "Settings",
            Screen::ChangeLogs => "Change logs",
            Screen::Home => "Projects",
            Screen::Account => "Account",
            Screen::AccessTokens => "Access tokens",
            Screen::Users => "Users",
            Screen::Drive => "Google Drive",
            Screen::Sharepoint => "SharePoint",
            Screen::Storage => "Storage",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Screen::Tokens => "key",
            Screen::Trash => "trash",
            Screen::DeletedProjects => "folder",
            Screen::FileMetadata => "file",
            Screen::Models => "cpu",
            Screen::Converters => "layers",
            Screen::Settings => "settings",
            Screen::ChangeLogs => "clock",
            Screen::Home => "home",
            Screen::Account => "key",
            Screen::AccessTokens => "key",
            Screen::Users => "users",
            Screen::Drive => "cloud",
            Screen::Sharepoint => "cloud",
            Screen::Storage => "cloud",
        }
    }
}

/// What the sidebar needs to know about the person: computed once from the server state,
/// never from the request, so a person never sees a link to a screen she cannot open.
#[derive(Clone, Debug)]
pub struct Viewer {
    person: String,
    is_admin: bool,
    git: bool,
    drive: bool,
    sharepoint: bool,
    member: bool,
    /// The one token of the sign out button, set only when the person has a local account
    /// (SPEC-0120 FR-MOD-003).
    sign_out: Option<String>,
}

impl Viewer {
    /// Read the facts of `person` from the state. A failing project lookup counts as no
    /// project: the link is left out, the page still renders.
    pub async fn load(state: &AppState, person: &str) -> Viewer {
        let member =
            state.admin.list_projects_for(person).await.map(|p| !p.is_empty()).unwrap_or(false);
        let local = match crate::accounts::engine::Accounts::for_state(state) {
            Some(a) => a.has_active_user(person).await,
            None => false,
        };
        Viewer {
            person: person.to_string(),
            is_admin: state.is_admin(person),
            git: state.config.git.enabled,
            drive: state.config.drive.enabled,
            sharepoint: state.sharepoint_config().await.enabled,
            member,
            sign_out: local.then(|| state.identity.local().logout_token(person)),
        }
    }

    /// Whether the person is a platform administrator.
    pub fn is_admin(&self) -> bool {
        self.is_admin
    }

    /// Whether the person belongs to at least one project.
    pub fn has_projects(&self) -> bool {
        self.member
    }

    /// The screens this person can open, in sidebar order.
    pub fn screens(&self) -> Vec<Screen> {
        Screen::ALL
            .into_iter()
            .filter(|s| match s {
                Screen::DeletedProjects => true,
                Screen::Users
                | Screen::Storage
                | Screen::Models
                | Screen::Converters
                | Screen::Settings
                | Screen::ChangeLogs => self.is_admin,
                // Reached from a project page or from the person menu of the top bar.
                _ => false,
            })
            .collect()
    }
}

/// One page: which screen it is, the heading, the body (already escaped HTML) and an
/// optional alert shown above it.
pub struct Page<'a> {
    pub screen: Screen,
    pub title: &'a str,
    pub body: String,
    pub alert: Option<String>,
}

/// An icon from the embedded sprite (injected by `icons.js`).
pub fn icon(name: &str) -> String {
    format!("<svg class=\"ico\" aria-hidden=\"true\"><use href=\"#i-{name}\"/></svg>")
}

/// The initials shown in the avatar: the first two letters of the name before the `@`.
fn initials(person: &str) -> String {
    let name = person.split('@').next().unwrap_or(person);
    let s: String = name.chars().filter(|c| c.is_alphanumeric()).take(2).collect();
    if s.is_empty() { "?".to_string() } else { s.to_uppercase() }
}

fn nav_link(s: Screen, current: Screen) -> String {
    let mark = if s == current { " class=\"active\" aria-current=\"page\"" } else { "" };
    format!(
        "<a href=\"{}\" data-tip=\"{}\"{mark}>{}<span class=\"t\">{}</span></a>",
        s.href(),
        s.label(),
        icon(s.icon()),
        s.label()
    )
}

/// The Administration block: Users, Deleted projects, Models, Document converters, Settings.
fn sidebar(v: &Viewer, current: Screen) -> String {
    let links: String = v.screens().into_iter().map(|s| nav_link(s, current)).collect();
    if links.is_empty() {
        return String::new();
    }
    format!("<div class=\"nav-label\">Administration</div>{links}")
}

/// The block above it: Projects, the one page every person has.
fn extra_nav(_v: &Viewer, current: Screen) -> String {
    format!("<nav class=\"nav extra-nav\">{}</nav>", nav_link(Screen::Home, current))
}

/// The person menu of the top bar: access tokens, change password, MFA, log out. The first
/// three open in a modal (`usermenu.js`) and are plain links without script.
fn person_menu(v: &Viewer) -> String {
    let who = escape_html(&v.person);
    let init = escape_html(&initials(&v.person));
    let mut items = String::new();
    let item = |href: &str, ico: &str, label: &str, pick: &str| {
        let tip = match label {
            "Access tokens" => "Create and revoke the tokens that call the API and the MCP server",
            "Git tokens" => "Store the tokens used to push and pull on git hosts",
            "Change password" => "Choose a new password for your account",
            _ => "Set up a second factor for your sign in",
        };
        format!(
            "<a href=\"{href}\" data-modal=\"{label}\" data-pick=\"{pick}\" role=\"menuitem\" {}>{}<span>{label}</span></a>",
            data_tip(tip),
            icon(ico)
        )
    };
    items.push_str(&item("/app/access-tokens", "key", "Access tokens", ""));
    if v.git {
        items.push_str(&item("/app/tokens", "git-branch", "Git tokens", ""));
    }
    if v.drive {
        items.push_str(&format!(
            "<a href=\"/app/drive\" role=\"menuitem\" {}>{}<span>Google Drive</span></a>",
            data_tip("Connect your Google account and link Drive folders to your projects"),
            icon("cloud")
        ));
    }
    if v.sharepoint {
        items.push_str(&format!(
            "<a href=\"/app/sharepoint\" role=\"menuitem\" {}>{}<span>SharePoint</span></a>",
            data_tip("Connect your Microsoft account and link SharePoint folders to your projects"),
            icon("cloud")
        ));
    }
    if v.sign_out.is_some() {
        items.push_str(&item("/app/account", "lock", "Change password", "account-password"));
        items.push_str(&item("/app/account", "shield-check", "Add MFA", "account-mfa"));
    }
    if let Some(token) = &v.sign_out {
        items.push_str(&format!(
            "<div class=\"sep\"></div><form method=\"post\" action=\"/logout\">\
             <input type=\"hidden\" name=\"csrf_token\" value=\"{}\">\
             <button type=\"submit\" class=\"danger\" role=\"menuitem\" {}>{}<span>Log out</span></button></form>",
            escape_html(token),
            data_tip("Sign out of this session"),
            icon("logout")
        ));
    }
    format!(
        "<div class=\"dd\"><button type=\"button\" class=\"btn ghost\" data-dd aria-haspopup=\"menu\" data-tip=\"Your account: tokens, password, two factor, sign out\">\
         <span class=\"avatar sm\">{init}</span><span class=\"small\">{who}</span>{}</button>\
         <div class=\"menu right\" role=\"menu\">{items}</div></div>\
         <div class=\"overlay\" id=\"user-modal\"><div class=\"modal lg\">\
         <div class=\"modal-h\"><h3 id=\"user-modal-title\"></h3>\
         <button type=\"button\" class=\"btn icon sm ghost\" data-close aria-label=\"Close\" data-tip=\"Close this window\">{}</button></div>\
         <div class=\"modal-b\" id=\"user-modal-body\"></div></div></div>",
        icon("chevron-down"),
        icon("x")
    )
}

/// Adds the server version to every script and style link, so a browser never keeps a script
/// of the previous version (assets are cached for an hour): an upgrade changes every address.
fn versioned(html: String) -> String {
    const ROOT: &str = "/app/assets/";
    let mut out = String::with_capacity(html.len() + 256);
    let mut rest = html.as_str();
    while let Some(at) = rest.find(ROOT) {
        let end = rest[at..].find('"').map_or(rest.len(), |e| at + e);
        out.push_str(&rest[..end]);
        let link = &rest[at..end];
        if (link.ends_with(".js") || link.ends_with(".css")) && !link.contains('?') {
            out.push_str("?v=");
            out.push_str(env!("CARGO_PKG_VERSION"));
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// A page with no sidebar, for the pages a visitor sees (setup, login): the same head, the
/// design's centred card.
pub fn bare(title: &str, body: String, alert: Option<String>) -> String {
    versioned(bare_raw(title, body, alert))
}

fn bare_raw(title: &str, body: String, alert: Option<String>) -> String {
    let title = escape_html(title);
    let alert = alert.unwrap_or_default();
    format!(
        "<!doctype html>\n<html lang=\"en\">\n<head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>{title} · FSA</title>\
         <link rel=\"stylesheet\" href=\"/app/assets/css/tokens.css\">\
         <link rel=\"stylesheet\" href=\"/app/assets/css/app.css\">\
         <link rel=\"stylesheet\" href=\"/app/assets/css/fsa.css\">\
         <script src=\"/app/assets/js/app.js\"></script>\
         <noscript><link rel=\"stylesheet\" href=\"/app/assets/css/nojs.css\"></noscript></head>\n<body>\n\
         <div class=\"auth-center\"><div class=\"card\"><div class=\"col\">\
         <a class=\"brand\" href=\"/\"><span data-logo></span><span class=\"t\">FSA</span></a>\
         <h1>{title}</h1>\n{alert}{body}</div></div></div>\n\
         <script src=\"/app/assets/js/icons-data.js\"></script>\
         <script src=\"/app/assets/js/icons.js\"></script>\
         <script src=\"/app/assets/js/usermenu.js\" defer></script>\
         <script src=\"/app/assets/js/tips.js\" defer></script></body>\n</html>\n"
    )
}

/// An informational alert (a success or a notice); `message` is escaped here.
pub fn notice(message: &str) -> String {
    format!(
        "<div class=\"alert success\" role=\"status\">{}<div>{}</div></div>\n",
        icon("check-circle"),
        escape_html(message)
    )
}

/// The whole document of a screen.
pub fn page(v: &Viewer, p: Page<'_>) -> String {
    versioned(page_raw(v, p))
}

fn page_raw(v: &Viewer, p: Page<'_>) -> String {
    let title = escape_html(p.title);
    let alert = p.alert.unwrap_or_default();
    format!(
        "<!doctype html>\n<html lang=\"en\">\n<head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>{title} · FSA</title>\
         <link rel=\"stylesheet\" href=\"/app/assets/css/tokens.css\">\
         <link rel=\"stylesheet\" href=\"/app/assets/css/app.css\">\
         <link rel=\"stylesheet\" href=\"/app/assets/css/fsa.css\">\
         <script src=\"/app/assets/js/app.js\"></script>\
         <noscript><link rel=\"stylesheet\" href=\"/app/assets/css/nojs.css\"></noscript></head>\n<body>\n\
         <div class=\"shell\"><div class=\"side-backdrop\" data-sidebar-toggle></div>\
         <aside class=\"sidebar\"><div class=\"side-head\">\
         <a class=\"brand\" href=\"/app/home\"><span data-logo></span><span class=\"t\">FSA</span></a>\
         <button type=\"button\" class=\"side-toggle\" data-sidebar-toggle \
         aria-label=\"Collapse or expand the menu\" data-tip=\"Collapse or expand the menu\">{open}{rail}</button></div>\
         {extra}<nav class=\"nav\">{nav}</nav></aside>\n\
         <div class=\"main\"><header class=\"topbar\">\
         <button type=\"button\" class=\"btn icon ghost only-mobile\" data-sidebar-toggle aria-label=\"Open the menu\" data-tip=\"Open the menu\">{menu}</button>\
         <div class=\"grow\"></div>\
         {person}</header>\n\
         <main class=\"content\"><div class=\"page-head\"><div><h1>{title}</h1></div></div>\n\
         {alert}{body}</main></div></div>\n\
         <script src=\"/app/assets/js/icons-data.js\"></script>\
         <script src=\"/app/assets/js/icons.js\"></script>\
         <script src=\"/app/assets/js/usermenu.js\" defer></script>\
         <script src=\"/app/assets/js/tips.js\" defer></script></body>\n</html>\n",
        open = "<svg class=\"ico if-open\" aria-hidden=\"true\"><use href=\"#i-panel-left-close\"/></svg>",
        rail = "<svg class=\"ico if-rail\" aria-hidden=\"true\"><use href=\"#i-panel-left-open\"/></svg>",
        menu = icon("menu"),
        nav = sidebar(v, p.screen),
        extra = extra_nav(v, p.screen),
        person = person_menu(v),
        body = p.body,
    )
}

/// A page answer with a status.
pub fn html(status: StatusCode, body: String) -> Response {
    (status, [(header::CONTENT_TYPE, "text/html; charset=utf-8")], body).into_response()
}

/// Wraps `html` (already built, safe) in a span that shows `text` as the one white bubble.
pub fn tipped(text: &str, html: &str) -> String {
    let t = escape_html(text);
    format!("<span data-tip=\"{t}\">{html}</span>")
}

/// The attributes of a control that explains itself: `data-tip` and, as the accessible name,
/// `aria-label`. Never `title`: `tips.js` would convert it, the server does not rely on that.
pub fn tip_attrs(text: &str) -> String {
    let t = escape_html(text);
    format!("data-tip=\"{t}\" aria-label=\"{t}\"")
}

/// Only `data-tip`, for a control whose visible text is already its accessible name.
pub fn data_tip(text: &str) -> String {
    format!("data-tip=\"{}\"", escape_html(text))
}

/// An information icon: after a second of hover (or focus) a bubble shows `text` (`tips.js`).
pub fn tip(text: &str) -> String {
    let t = escape_html(text);
    format!(
        "<span class=\"tip\" tabindex=\"0\" role=\"img\" data-tip=\"{t}\" aria-label=\"{t}\">{}</span>",
        icon("info")
    )
}

/// A button that opens the modal `id` (see [`modal_box`]). `label` is HTML built by the caller,
/// `tip` the tooltip shown after a second of hover and the accessible name.
pub fn modal_trigger(id: &str, label: &str, class: &str, tip: &str) -> String {
    let id = escape_html(id);
    let tip = escape_html(tip);
    format!(
        "<button type=\"button\" class=\"{class}\" data-open=\"{id}\" data-tip=\"{tip}\" aria-label=\"{tip}\">{label}</button>"
    )
}

/// A modal with a title bar and a close button; `body` is HTML built by the caller.
pub fn modal_box(id: &str, title: &str, body: &str) -> String {
    format!(
        "<div class=\"overlay\" id=\"{}\"><div class=\"modal lg\">\
         <div class=\"modal-h\"><h3>{}</h3>\
         <button type=\"button\" class=\"btn icon sm ghost\" data-close aria-label=\"Close\" data-tip=\"Close this window\">{}</button></div>\
         <div class=\"modal-b\">{body}</div></div></div>",
        escape_html(id),
        escape_html(title),
        icon("x"),
    )
}

/// A danger alert; `message` is escaped here.
pub fn alert(message: &str) -> String {
    format!(
        "<div class=\"alert danger\" role=\"alert\">{}<div>{}</div></div>\n",
        icon("alert"),
        escape_html(message)
    )
}

/// The design empty state: an icon, a title and a hint (both escaped).
pub fn empty_state(icon_name: &str, title: &str, hint: &str) -> String {
    format!(
        "<div class=\"empty\">{}<h3>{}</h3><p>{}</p></div>\n",
        icon(icon_name),
        escape_html(title),
        escape_html(hint)
    )
}

/// A confirmation before a risky post: a `type="button"` trigger and a modal that holds the
/// original form. `fields` is the hidden inputs of the form (already escaped, the one time
/// `csrf_token` among them), so the confirm button posts exactly what the plain form posted.
/// Without script the trigger does nothing: the actions that go through here need script.
pub fn confirm(
    id: &str,
    trigger: &str,
    heading: &str,
    text: &str,
    action: &str,
    fields: &str,
) -> String {
    let id = escape_html(id);
    format!(
        "<button type=\"button\" class=\"btn sm danger\" data-open=\"{id}\">{trigger}</button>\
         <div class=\"overlay\" id=\"{id}\"><div class=\"modal\">\
         <form method=\"post\" action=\"{action}\"><div class=\"modal-b\"><h2>{heading}</h2>\
         <p class=\"muted\">{text}</p>{fields}</div>\
         <div class=\"modal-f\"><button type=\"button\" class=\"btn\" data-close>Cancel</button>\
         <button type=\"submit\" class=\"btn danger\">{trigger}</button></div></form></div></div>",
        trigger = escape_html(trigger),
        heading = escape_html(heading),
        text = escape_html(text),
    )
}

/// Like [`confirm`], but the trigger is an icon button (`title` names it for the mouse and for
/// screen readers) and the confirming button says `verb`: a table row keeps its width.
pub fn confirm_icon(
    id: &str,
    icon_name: &str,
    title: &str,
    heading: &str,
    text: &str,
    action: &str,
    fields: &str,
) -> String {
    let id = escape_html(id);
    let title = escape_html(title);
    format!(
        "<button type=\"button\" class=\"btn icon sm ghost danger\" data-open=\"{id}\" data-tip=\"{title}\" aria-label=\"{title}\">{}</button>\
         <div class=\"overlay\" id=\"{id}\"><div class=\"modal\">\
         <form method=\"post\" action=\"{action}\"><div class=\"modal-b\"><h2>{heading}</h2>\
         <p class=\"muted\">{text}</p>{fields}</div>\
         <div class=\"modal-f\"><button type=\"button\" class=\"btn\" data-close>Cancel</button>\
         <button type=\"submit\" class=\"btn danger\">Delete</button></div></form></div></div>",
        icon(icon_name),
        heading = escape_html(heading),
        text = escape_html(text),
    )
}

/// Whether the caller is a browser asking for a page (`Accept` names `text/html`).
pub fn wants_html(headers: &HeaderMap) -> bool {
    headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|a| a.to_ascii_lowercase().contains("text/html"))
}

/// A refusal for a browser: the shell with the alert, same status, same message. Callers
/// keep answering JSON to a client that did not ask for HTML.
pub fn refusal(v: &Viewer, screen: Screen, status: StatusCode, message: &str) -> Response {
    let title = screen.label();
    html(status, page(v, Page { screen, title, body: String::new(), alert: Some(alert(message)) }))
}

/// The answer to a refused call: the JSON every client got before this shell existed
/// (`{"error", "detail"}` with the error's status), or, for a browser that asked for HTML,
/// the shell with an alert carrying the same status and the same message.
pub async fn refuse(
    state: &AppState,
    person: &str,
    headers: &HeaderMap,
    screen: Screen,
    err: &ToolError,
) -> Response {
    let status =
        StatusCode::from_u16(err.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    if !wants_html(headers) {
        return (status, Json(json!({"error": err.code, "detail": err.message}))).into_response();
    }
    refusal(&Viewer::load(state, person).await, screen, status, &err.message)
}

#[cfg(test)]
mod assets_e2e;
#[cfg(test)]
mod mobile_e2e;
#[cfg(test)]
mod screens_e2e;
#[cfg(test)]
mod shell_e2e;
#[cfg(test)]
mod testkit;
#[cfg(test)]
mod tips_e2e;
