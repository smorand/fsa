//! SPEC-0131: one tooltip everywhere. FR-5 checks: no `title` on a button or link, every icon
//! only control has `data-tip`, and the served scripts keep the contract of the bubble.

use super::testkit::{Kit, run};
use axum::http::StatusCode;
use regex::Regex;

const ADMIN: &str = "root@t.c";

/// Every `<button ...>` and `<a ...>` opening tag of a page.
fn controls(html: &str) -> Vec<String> {
    Regex::new(r"<(?:button|a)\b[^>]*>")
        .unwrap()
        .find_iter(html)
        .map(|m| m.as_str().to_string())
        .collect()
}

fn check_page(url: &str, html: &str) {
    let icon = Regex::new(r#"class="[^"]*\bicon\b"#).unwrap();
    for tag in controls(html) {
        assert!(!tag.contains(" title=\""), "{url}: native title on {tag}");
        if icon.is_match(&tag) {
            assert!(
                tag.contains("data-tip=\""),
                "{url}: icon only control without data-tip: {tag}"
            );
            assert!(
                tag.contains("aria-label=\""),
                "{url}: icon only control without aria-label: {tag}"
            );
        }
    }
}

#[test]
fn e2e_0131_001_no_screen_serves_a_title_on_a_control_and_icons_carry_a_tip() {
    run(async {
        let k = Kit::new(ADMIN, true).await;
        k.project("p1", ADMIN, &["bob@t.c"]).await;
        k.post("/app/users/create", ADMIN, false, "email=bob@t.c", true).await;
        let mut seen = Vec::new();
        for url in [
            "/app/home",
            "/app/projects",
            "/app/projects/p1",
            "/app/users",
            "/app/models",
            "/app/converters",
            "/app/settings",
            "/app/change-logs",
            "/app/file-metadata?mount_id=p1&path=%2Fa.txt",
            "/app/trash?mount_id=p1",
            "/app/tokens",
            "/app/deleted-projects",
        ] {
            let a = k.get(url, Some(ADMIN), true).await;
            if a.status != StatusCode::OK {
                continue;
            }
            check_page(url, &a.body);
            seen.push(url);
        }
        for must in
            ["/app/projects/p1", "/app/users", "/app/models", "/app/converters", "/app/settings"]
        {
            assert!(seen.contains(&must), "{must} was not served, seen {seen:?}");
        }
    });
}

#[test]
fn e2e_0131_002_users_row_actions_and_new_buttons_explain_themselves() {
    run(async {
        let k = Kit::new(ADMIN, false).await;
        let made = k.post("/app/users/create", ADMIN, false, "email=bob@t.c", true).await;
        let _ = made;
        let a = k.get("/app/users", Some(ADMIN), true).await;
        assert_eq!(a.status, StatusCode::OK);
        for label in ["Disable", "Make administrator", "Reset password", "Reset two factor"] {
            let needle = format!(">{label}</button>");
            if let Some(i) = a.body.find(&needle) {
                let tag_start = a.body[..i].rfind("<button").unwrap();
                assert!(a.body[tag_start..i].contains("data-tip=\""), "{label} lacks a tip");
            }
        }
        assert!(a.body.contains(">Reset password</button>"), "a user row is rendered");
    });
}

#[test]
fn e2e_0131_003_tips_script_contract() {
    run(async {
        let k = Kit::new(ADMIN, false).await;
        let a = k.get("/app/assets/js/tips.js", None, false).await;
        assert_eq!(a.status, StatusCode::OK);
        let js = a.body;
        assert!(js.contains("DELAY_MS = 1000"), "one delay constant");
        assert!(js.contains("MutationObserver"), "observer");
        assert!(
            js.contains("attributeFilter") && js.contains("\"title\""),
            "title attribute watched"
        );
        assert!(js.contains("childList") && js.contains("subtree"));
        assert!(js.contains("textContent") && !js.contains("innerHTML"));
        assert!(js.contains("removeAttribute(\"title\")"), "native tooltip removed");
        assert!(js.contains("Escape") && js.contains("mousedown") || js.contains("click"));
    });
}

#[test]
fn e2e_0131_004_explorer_script_emits_data_tip_not_title() {
    let js = include_str!("../../web/assets/js/explorer.js");
    let bad = Regex::new(r#"title=\\""#).unwrap();
    for m in bad.find_iter(js) {
        let line = js[..m.start()].lines().last().unwrap_or("");
        assert!(line.contains("iframe"), "explorer.js still emits title: {line}");
    }
    assert!(js.contains("data-tip=\\\""));
}
