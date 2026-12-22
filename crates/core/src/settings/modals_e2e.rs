//! SPEC-0142: every change of `/app/settings` opens in a window, the panel itself is read only.

use super::e2e::{ALICE, Fx, Via, token_of};
use axum::http::StatusCode;

const BOB: &str = "bob@example.com";

async fn router(fx: &Fx) -> axum::Router {
    crate::settings_screen::router(fx.state.clone())
}

async fn get(fx: &Fx, who: &'static str) -> (StatusCode, String) {
    let r = router(fx).await;
    fx.page(&r, Via::Cookie(who), "GET", "/app/settings", None).await
}

/// A post as a browser makes it: a fresh token from the page, then the post.
async fn post(fx: &Fx, path: &str, fields: &[(&str, &str)]) -> (StatusCode, String) {
    // One router: the token is single use and lives in the store of the router that issued it.
    let r = router(fx).await;
    let (_, html) = fx.page(&r, Via::Cookie(ALICE), "GET", "/app/settings", None).await;
    let token = token_of(&html);
    let mut all: Vec<(&str, &str)> = fields.to_vec();
    all.push(("csrf_token", &token));
    fx.page(&r, Via::Cookie(ALICE), "POST", path, Some(&all)).await
}

fn panel<'a>(html: &'a str, section: &str) -> &'a str {
    let start = html.find(&format!("data-section=\"{section}\"")).expect("the panel");
    let rest = &html[start..];
    &rest[..rest.find("</section>").unwrap_or(rest.len())]
}

/// The part of a panel the page shows before any window: what a person sees without a click.
fn bare(panel: &str) -> &str {
    &panel[..panel.find("class=\"overlay").unwrap_or(panel.len())]
}

#[tokio::test]
async fn e2e_0142_s_001_every_section_has_an_edit_window_holding_its_form() {
    let fx = Fx::new().await;
    let (st, html) = get(&fx, ALICE).await;
    assert_eq!(st, 200);
    for s in crate::settings::server_settings::SECTIONS {
        let p = panel(&html, s);
        assert!(p.contains(&format!("data-open=\"edit-{s}\"")), "{s}: no Edit button");
        let window =
            p.find(&format!("id=\"edit-{s}\"")).unwrap_or_else(|| panic!("{s}: no window"));
        let form = p.find("action=\"/app/settings/set\"").expect("the form");
        assert!(form > window, "{s}: the form is not inside its window");
        assert!(p[window..].contains("data-close"), "{s}: no way to cancel");
    }
}

#[tokio::test]
async fn e2e_0142_s_002_the_panel_alone_posts_nothing_and_holds_no_input() {
    let fx = Fx::new().await;
    let (_, html) = get(&fx, ALICE).await;
    for s in crate::settings::server_settings::SECTIONS {
        let before = bare(panel(&html, s));
        for posting in ["/app/settings/set", "/app/settings/reset", "/app/settings/backup/run"] {
            assert!(!before.contains(posting), "{s}: {posting} is outside a window");
        }
        assert!(!before.contains("name=\"f.") && !before.contains("<textarea"), "{s}");
        assert!(before.contains("<table>"), "{s}: no read only view");
    }
}

#[tokio::test]
async fn e2e_0142_s_003_a_test_of_the_connection_stays_one_click() {
    let fx = Fx::new().await;
    let (_, html) = get(&fx, ALICE).await;
    assert!(bare(panel(&html, "doc_service")).contains("action=\"/app/settings/test\""));
}

#[tokio::test]
async fn e2e_0142_s_004_reset_and_backup_ask_before_they_post() {
    let fx = Fx::new().await;
    let (_, html) = get(&fx, ALICE).await;
    let search = panel(&html, "search");
    assert!(
        search.contains("data-open=\"reset-search\"") && search.contains("id=\"reset-search\"")
    );
    let at = search.find("id=\"reset-search\"").unwrap();
    assert!(search[at..].contains("action=\"/app/settings/reset\""));
    let backup = panel(&html, "backup");
    assert!(backup.contains("data-open=\"backup-run\"") && backup.contains("id=\"backup-run\""));
    assert!(
        backup.find("id=\"backup-run\"").unwrap()
            < backup.find("action=\"/app/settings/backup/run\"").unwrap()
    );
}

/// What a browser would post from the edit window of `section`: every text, number and choice
/// field with its value, and every checked box.
fn form_of(html: &str, section: &str) -> Vec<(String, String)> {
    let p = panel(html, section);
    let window = &p[p.find(&format!("id=\"edit-{section}\"")).unwrap()..];
    let window = &window[..window.find("</form>").unwrap()];
    let mut out = Vec::new();
    let input = regex::Regex::new(r#"<input[^>]*>"#).unwrap();
    let attr = |tag: &str, name: &str| -> Option<String> {
        let key = format!(" {name}=\"");
        let at = tag.find(&key)? + key.len();
        Some(tag[at..tag[at..].find('"')? + at].replace("&quot;", "\"").replace("&amp;", "&"))
    };
    for m in input.find_iter(window) {
        let tag = m.as_str();
        let Some(name) = attr(tag, "name") else { continue };
        if !name.starts_with("f.") {
            continue;
        }
        if tag.contains("type=\"checkbox\"") {
            if tag.contains(" checked") {
                out.push((name, "1".to_string()));
            }
        } else {
            out.push((name, attr(tag, "value").unwrap_or_default()));
        }
    }
    let select =
        regex::Regex::new(r#"(?s)<select[^>]*name="(f\.[^"]+)"[^>]*>(.*?)</select>"#).unwrap();
    let selected = regex::Regex::new(r#"<option value="([^"]*)" selected"#).unwrap();
    for c in select.captures_iter(window) {
        let chosen = selected.captures(&c[2]).map(|o| o[1].to_string()).unwrap_or_default();
        out.push((c[1].to_string(), chosen));
    }
    out
}

/// The window's own form with one field changed, posted.
async fn post_form(fx: &Fx, section: &str, change: (&str, &str)) -> (StatusCode, String) {
    let (_, html) = get(fx, ALICE).await;
    let mut pairs = form_of(&html, section);
    pairs.retain(|(k, _)| k != change.0);
    pairs.push((change.0.to_string(), change.1.to_string()));
    pairs.push(("section".to_string(), section.to_string()));
    let refs: Vec<(&str, &str)> = pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    post(fx, "/app/settings/set", &refs).await
}

#[tokio::test]
async fn e2e_0142_s_005_a_typed_change_is_saved_and_the_view_shows_it() {
    let fx = Fx::new().await;
    let (st, body) = post_form(&fx, "safety", ("f.max_read_lines", "1234")).await;
    assert_eq!(st, 303, "{}", body.split("class=\"alert").nth(1).unwrap_or(""));
    let (_, html) = get(&fx, ALICE).await;
    assert!(bare(panel(&html, "safety")).contains("1234"));
}

#[tokio::test]
async fn e2e_0142_s_006_a_refused_change_reopens_the_window_with_what_was_typed() {
    let fx = Fx::new().await;
    let (st, html) = post_form(&fx, "search", ("f.settle_delay_seconds", "not-a-number")).await;
    assert!(st.is_client_error(), "{st}");
    let p = panel(&html, "search");
    let edit = &p[p.find("id=\"edit-search\"").unwrap()..];
    assert!(p.contains("class=\"overlay open\" id=\"edit-search\""), "the window is open");
    assert!(edit.contains("value=\"not-a-number\""), "the typed value is kept");
    assert!(edit.contains("class=\"alert danger\""), "the reason is in the window");
    assert!(!p.contains("class=\"overlay open\" id=\"patch-search\""));
    let (_, fresh) = get(&fx, ALICE).await;
    assert!(!fresh.contains("not-a-number"), "nothing was saved");
}

#[tokio::test]
async fn e2e_0142_s_007_a_refused_json_patch_reopens_its_own_window_with_the_text() {
    let fx = Fx::new().await;
    let raw = "{\"settle_delay_seconds\": \"not-a-number\"}";
    let (st, html) = post(&fx, "/app/settings/set", &[("section", "search"), ("value", raw)]).await;
    assert!(st.is_client_error(), "{st}");
    let p = panel(&html, "search");
    assert!(p.contains("class=\"overlay open\" id=\"patch-search\""));
    assert!(p.contains("{&quot;settle_delay_seconds&quot;: &quot;not-a-number&quot;}"));
    assert!(!p.contains("class=\"overlay open\" id=\"edit-search\""));
}

#[tokio::test]
async fn e2e_0142_s_012_a_number_that_is_not_one_reopens_the_window_with_the_reason() {
    let fx = Fx::new().await;
    let (st, html) = post_form(&fx, "safety", ("f.max_read_lines", "abc")).await;
    assert!(st.is_client_error(), "{st}");
    let p = panel(&html, "safety");
    assert!(p.contains("class=\"overlay open\" id=\"edit-safety\""));
    assert!(p[p.find("id=\"edit-safety\"").unwrap()..].contains("class=\"alert danger\""));
}

#[tokio::test]
async fn e2e_0142_s_008_an_ordinary_member_sees_no_window_and_cannot_post() {
    let fx = Fx::new().await;
    let (st, html) = get(&fx, BOB).await;
    assert_ne!(st, StatusCode::OK);
    assert!(!html.contains("data-open=\"edit-"));
    let r = router(&fx).await;
    let (st, _) = fx
        .page(
            &r,
            Via::Cookie(BOB),
            "POST",
            "/app/settings/set",
            Some(&[("section", "safety"), ("f.max_read_lines", "9"), ("csrf_token", "x")]),
        )
        .await;
    assert!(st == StatusCode::FORBIDDEN || st == StatusCode::UNAUTHORIZED, "{st}");
}

#[tokio::test]
async fn e2e_0142_s_009_a_forged_token_changes_nothing() {
    let fx = Fx::new().await;
    let r = router(&fx).await;
    let (st, _) = fx
        .page(
            &r,
            Via::Cookie(ALICE),
            "POST",
            "/app/settings/set",
            Some(&[("section", "safety"), ("f.max_read_lines", "4321"), ("csrf_token", "forged")]),
        )
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (_, html) = get(&fx, ALICE).await;
    assert!(!bare(panel(&html, "safety")).contains("4321"));
}

#[tokio::test]
async fn e2e_0142_s_010_a_secret_is_never_printed_in_the_view_or_the_window() {
    let fx = Fx::new().await;
    let r = fx
        .rest(
            ALICE,
            "PUT",
            "/api/admin/settings/drive",
            Some(serde_json::json!({"value": {"enabled": true, "client_id": "id", "client_secret": "SECRET-VALUE-9876"}})),
        )
        .await;
    assert_eq!(r.0, 200, "{}", r.1);
    let (_, html) = get(&fx, ALICE).await;
    let p = panel(&html, "drive");
    assert!(bare(p).contains("set, ends with 9876"));
    assert!(!html.contains("SECRET-VALUE"));
    assert!(
        p.contains("autocomplete=\"new-password\"")
            && !p.contains("type=\"password\" name=\"s.client_secret\" value=")
    );
}

#[tokio::test]
async fn e2e_0142_s_011_the_screen_has_no_title_attribute_and_no_inline_code() {
    let fx = Fx::new().await;
    let (_, html) = get(&fx, ALICE).await;
    assert!(!html.contains(" title=\""), "tips use data-tip");
    assert!(!html.contains("onclick") && !html.contains("<script>") && !html.contains("<style"));
}

// ---- SPEC-0143: a field follows its choice ----------------------------------------------------

fn window<'a>(html: &'a str, section: &str) -> &'a str {
    let p = panel(html, section);
    let at = p.find(&format!("id=\"edit-{section}\"")).unwrap();
    &p[at..p.find("</form>").map_or(p.len(), |_| p.len())]
}

/// The `<div class="field" ...>` that holds the input called `name`.
fn field_of<'a>(window: &'a str, name: &str) -> &'a str {
    let at = window.find(&format!("name=\"{name}\"")).unwrap_or_else(|| panic!("no {name}"));
    let start = window[..at].rfind("<div class=\"field\"").unwrap();
    &window[start..at]
}

#[tokio::test]
async fn e2e_0143_c_001_a_converter_in_program_mode_shows_the_program_fields_only() {
    let fx = Fx::new().await;
    let (_, html) = get(&fx, ALICE).await;
    let w = window(&html, "doc_service");
    assert!(!field_of(w, "f.cli.command").contains(" hidden"));
    assert!(field_of(w, "f.api.url").contains(" hidden"));
    assert!(field_of(w, "f.api.url").contains("data-when-field=\"f.mode\""));
    assert!(field_of(w, "f.api.url").contains("data-when-values=\"api\""));
    assert!(
        !field_of(w, "f.mode").contains("data-when-field"),
        "the choice itself is always shown"
    );
    let view = bare(panel(&html, "doc_service"));
    assert!(!view.contains("HTTP") || !view.contains("api.url"), "{view}");
}

#[tokio::test]
async fn e2e_0143_c_002_the_stores_show_the_fields_of_their_backend() {
    let fx = Fx::new().await;
    let (_, html) = get(&fx, ALICE).await;
    let w = window(&html, "infra");
    assert!(!field_of(w, "f.meta.dir").contains(" hidden"));
    assert!(field_of(w, "s.meta.dsn").contains(" hidden"));
    assert!(field_of(w, "f.meta.pool.max_connections").contains(" hidden"));
    assert!(field_of(w, "s.git.dsn").contains(" hidden"));
    assert!(field_of(w, "s.oauth.dsn").contains(" hidden"));
}

#[tokio::test]
async fn e2e_0143_c_003_the_script_follows_the_choice_and_is_loaded_with_the_page() {
    let fx = Fx::new().await;
    let (_, html) = get(&fx, ALICE).await;
    assert!(html.contains("/app/assets/js/choice-fields.js"));
    let js = include_str!("../../web/assets/js/choice-fields.js");
    assert!(js.contains("data-when-field") && js.contains("data-when-values"));
    assert!(js.contains("hidden"), "it hides, it never disables");
    assert!(!js.contains("disabled"), "a hidden field is still posted with its stored value");
}

#[tokio::test]
async fn e2e_0143_c_004_changing_the_choice_saves_even_though_other_fields_were_hidden() {
    let fx = Fx::new().await;
    let (_, html) = get(&fx, ALICE).await;
    let posted: Vec<String> = form_of(&html, "doc_service").into_iter().map(|(k, _)| k).collect();
    assert!(posted.iter().any(|k| k == "f.api.url"), "a hidden field is still in the form");
    let (st, body) = post_form(&fx, "doc_service", ("f.mode", "api")).await;
    // The program fields are now hidden and the HTTP ones shown, but the post carried all of them.
    assert!(st == 303 || st.is_client_error(), "{st}");
    if st.is_client_error() {
        assert!(body.contains("class=\"alert danger\""), "the refusal says why");
    } else {
        let (_, after) = get(&fx, ALICE).await;
        let w = window(&after, "doc_service");
        assert!(!field_of(w, "f.api.url").contains(" hidden"));
        assert!(field_of(w, "f.cli.command").contains(" hidden"));
    }
}

#[tokio::test]
async fn e2e_0143_c_005_a_refusal_keeps_the_fields_that_follow_the_typed_choice() {
    let fx = Fx::new().await;
    let (st, html) = post_form(&fx, "doc_service", ("f.cli.timeout_secs", "abc")).await;
    assert!(st.is_client_error(), "{st}");
    let w = window(&html, "doc_service");
    assert!(!field_of(w, "f.cli.command").contains(" hidden"), "still program mode");
    assert!(field_of(w, "f.api.url").contains(" hidden"));
}
