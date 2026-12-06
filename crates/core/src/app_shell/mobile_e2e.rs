//! SPEC-0134 FR-9: the mobile contract that can be read without a browser. The measuring itself
//! (no horizontal scroll at 360, 390 and 768 px) is `scripts/mobile_check.py`, `make test-mobile`.

use super::testkit::{Kit, run};
use axum::http::StatusCode;
use regex::Regex;
use std::collections::BTreeSet;

const ADMIN: &str = "root@t.c";
const CSS: &str = include_str!("../../web/assets/css/fsa.css");
const EXPLORER: &str = include_str!("../../web/assets/js/explorer.js");
const TIPS: &str = include_str!("../../web/assets/js/tips.js");

const SCREENS: &[&str] = &[
    "/app/home",
    "/app/projects/p1",
    "/app/users",
    "/app/models",
    "/app/converters",
    "/app/settings",
    "/app/change-logs",
    "/app/file-metadata?mount_id=p1&path=%2Fa.txt",
    "/app/trash?mount_id=p1",
    "/app/deleted-projects",
];

/// The text of the `@media` block that opens with `head` (braces balanced), without the head.
fn media_block(css: &str, head: &str) -> String {
    let start = css.find(head).unwrap_or_else(|| panic!("fsa.css has no {head}"));
    let mut depth = 0;
    let mut out = String::new();
    for c in css[start + head.len()..].chars() {
        match c {
            '{' => depth += 1,
            '}' if depth == 0 => break,
            '}' => depth -= 1,
            _ => {}
        }
        out.push(c);
    }
    out
}

#[test]
fn e2e_0134_001_every_page_has_the_viewport_meta_and_never_blocks_zoom() {
    run(async {
        let k = Kit::new(ADMIN, true).await;
        k.project("p1", ADMIN, &[]).await;
        for url in SCREENS {
            let a = k.get(url, Some(ADMIN), true).await;
            // A file page needs a file; the others must be served.
            if a.status == StatusCode::NOT_FOUND && url.contains("file-metadata") {
                continue;
            }
            assert_eq!(a.status, StatusCode::OK, "{url}");
            assert!(
                a.body.contains("name=\"viewport\" content=\"width=device-width,initial-scale=1\""),
                "{url}: viewport meta"
            );
            assert!(!a.body.contains("user-scalable"), "{url}: zoom must stay possible");
            assert!(!a.body.contains("maximum-scale"), "{url}: zoom must stay possible");
        }
        let login = k.get("/login", None, true).await;
        assert!(login.body.contains("name=\"viewport\""), "login viewport");
    });
}

#[test]
fn e2e_0134_002_breakpoints_live_in_fsa_css_and_design_files_are_untouched() {
    assert!(CSS.contains("@media(max-width:900px)"), "tablet breakpoint");
    assert!(CSS.contains("@media(max-width:600px)"), "phone breakpoint");
    assert!(!CSS.contains("max-width:600px)and"), "plain breakpoints");
    // app.css, tokens.css and app.js stay byte identical to the design: the manifest check of
    // SPEC-0118 (assets_e2e) is the guard, here only that we did not leave our rules in them.
    for f in [
        include_str!("../../web/assets/css/app.css"),
        include_str!("../../web/assets/css/tokens.css"),
        include_str!("../../web/assets/js/app.js"),
    ] {
        assert!(!f.contains("SPEC-0134"), "a design file carries our rules");
    }
}

#[test]
fn e2e_0134_003_pages_carry_no_inline_script_and_no_inline_style() {
    run(async {
        let k = Kit::new(ADMIN, true).await;
        k.project("p1", ADMIN, &[]).await;
        let script = Regex::new(r"<script\b[^>]*>").unwrap();
        let whole = Regex::new(r"(?s)<script\b.*?</script>").unwrap();
        for url in SCREENS.iter().chain(&["/login"]) {
            let who = if *url == "/login" { None } else { Some(ADMIN) };
            let a = k.get(url, who, true).await;
            for m in script.find_iter(&a.body) {
                assert!(m.as_str().contains(" src="), "{url}: inline script {}", m.as_str());
            }
            let body = whole.replace_all(&a.body, "");
            assert!(!body.contains("<style"), "{url}: style element");
            assert!(!body.contains(" style=\""), "{url}: style attribute");
        }
    });
}

/// The `data-*` attributes the row actions are built from, in the order of `ROW_ACTIONS`.
fn action_attrs() -> BTreeSet<String> {
    let start = EXPLORER.find("var ROW_ACTIONS").expect("explorer.js has one ROW_ACTIONS list");
    let end = start + EXPLORER[start..].find("];").unwrap();
    Regex::new(r#"attr:\s*"(data-[a-z-]+)""#)
        .unwrap()
        .captures_iter(&EXPLORER[start..end])
        .map(|c| c[1].to_string())
        .collect()
}

#[test]
fn e2e_0134_004_sheet_and_desktop_icons_come_from_the_same_action_list() {
    let attrs = action_attrs();
    assert_eq!(attrs.len(), 8, "eight data attribute actions (Download is a link): {attrs:?}");
    // The one click handler serves both: it must know exactly these attributes.
    let sel = Regex::new(r#"closest\(\s*"(\[data-nav\][^"]*)""#).unwrap();
    let handler: BTreeSet<String> =
        sel.captures(EXPLORER).expect("the panel click handler selector")[1]
            .split(',')
            .map(|s| s.trim_matches(|c| c == '[' || c == ']').to_string())
            .filter(|s| s != "data-nav")
            .collect();
    assert_eq!(attrs, handler, "the sheet and the icons drive the handler through one list");
    // Both renderers consume ROW_ACTIONS through the one function, never their own copy.
    assert!(EXPLORER.contains("function rowActions("), "one source function");
    assert!(EXPLORER.matches("rowActions(").count() >= 3, "icons and sheet both call it");
    for label in [
        "Download",
        "Preview",
        "File metadata",
        "Recalculate search entries",
        "Convert again",
        "Rename",
        "Move",
        "Copy",
        "Delete",
    ] {
        assert!(EXPLORER.contains(&format!("\"{label}\"")), "sheet label {label}");
    }
    assert!(EXPLORER.contains("Escape"), "the sheet closes on Escape");
    assert!(!EXPLORER.contains("style="), "no inline style from the explorer");
}

#[test]
fn e2e_0134_005_sheet_is_phone_only_and_the_row_icons_hide_there() {
    let phone = media_block(CSS, "@media(max-width:600px){");
    assert!(phone.contains(".row-actions{display:none"), "icons hidden on a phone");
    assert!(phone.contains(".row-more{display:inline-"), "more button shown on a phone");
    assert!(phone.contains(".sheet"), "sheet styled on a phone");
    // Above 600 px the sheet and the more button are not shown at all.
    assert!(CSS.contains(".row-more,.sheet,.sheet-backdrop{display:none}"));
    assert!(phone.contains("100dvh"), "modals use the dynamic viewport height");
    assert!(phone.contains("font-size:16px"), "16 px inputs");
}

#[test]
fn e2e_0134_006_icon_buttons_get_a_forty_pixel_target_on_a_phone_only() {
    let phone = media_block(CSS, "@media(max-width:600px){");
    let rule = Regex::new(r"\.btn\.icon[^{]*\{[^}]*40px").unwrap();
    assert!(rule.is_match(&phone), "40 px hit area for .btn.icon on a phone");
    let outside = CSS.replace(&phone, "");
    assert!(!Regex::new(r"\.btn\.icon[^{]*\{[^}]*40px").unwrap().is_match(&outside));
}

#[test]
fn e2e_0134_007_tips_open_at_once_on_touch_and_keep_the_mouse_delay() {
    assert!(TIPS.contains("pointerType"), "touch detected by pointerType");
    assert!(TIPS.contains("\"touch\""));
    assert!(TIPS.contains("DELAY_MS = 1000"), "mouse delay unchanged");
    assert!(TIPS.contains("pointerdown"));
    assert!(!TIPS.contains("innerHTML"), "bubble text stays textContent");
}

#[test]
fn e2e_0134_008_tab_bars_scroll_inside_their_bar_and_cards_wrap() {
    let tablet = media_block(CSS, "@media(max-width:900px){");
    assert!(
        tablet.contains(".tabs{overflow-x:auto")
            || tablet.contains(".table-wrap,.tabs{overflow-x:auto")
    );
    assert!(tablet.contains(".card-h{flex-wrap:wrap"));
    assert!(tablet.contains(".tip::after{display:none"), "the design label never widens the page");
    assert!(CSS.contains("min-width:0"));
}
