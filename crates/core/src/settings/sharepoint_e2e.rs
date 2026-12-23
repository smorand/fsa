//! SPEC-0144 R1: the `sharepoint` settings section.

use super::e2e::{Fx, Via};
use serde_json::{Value, json};

const ALICE: &str = "admin@example.com";
const BOB: &str = "bob@example.com";
const CLIENT: &str = "11111111-2222-3333-4444-555555555555";
const URI: &str = "/api/admin/settings/sharepoint";

fn full() -> Value {
    json!({"enabled": true, "client_id": CLIENT, "tenant": "contoso.onmicrosoft.com"})
}

async fn put(fx: &Fx, patch: Value) -> (u16, Value) {
    let (st, body) = fx.rest(ALICE, "PUT", URI, Some(json!({"value": patch}))).await;
    (st.as_u16(), body)
}

async fn get(fx: &Fx) -> Value {
    let (st, body) = fx.rest(ALICE, "GET", URI, None).await;
    assert_eq!(st, 200, "{body}");
    body
}

#[tokio::test]
async fn e2e_0144_r1_001_the_defaults_are_read_and_the_section_is_listed() {
    let fx = Fx::new().await;
    assert!(crate::settings::server_settings::SECTIONS.contains(&"sharepoint"));
    let out = get(&fx).await;
    assert_eq!(
        out["value"],
        json!({"enabled": false, "client_id": "", "tenant": "", "max_file_mb": 100})
    );
    assert_eq!(out["secrets"], json!({}), "a public client has no secret");
}

#[tokio::test]
async fn e2e_0144_r1_002_a_change_is_stored_and_applies_at_once() {
    let fx = Fx::new().await;
    let (st, out) = put(&fx, full()).await;
    assert_eq!(st, 200, "{out}");
    assert_eq!(out["restart_required"], false, "no restart for SharePoint");
    assert_eq!(out["secrets"], json!({}));
    assert_eq!(get(&fx).await, out);
    assert!(!fx.state.config.sharepoint.enabled, "the file configuration is not changed");
    assert!(fx.state.sharepoint_config().await.enabled, "the stored section is in force now");
}

#[tokio::test]
async fn e2e_0144_r1_003_enabling_needs_nothing_else_and_a_client_secret_is_unknown() {
    let fx = Fx::new().await;
    let (st, out) = put(&fx, json!({"enabled": true})).await;
    assert_eq!(st, 200, "the Office client is used when none is set: {out}");
    let (st, out) = put(&fx, json!({"client_secret": "x"})).await;
    assert_eq!(st, 400, "no secret key exists: {out}");
    let (st, out) = put(&fx, json!({"client_id": "has spaces"})).await;
    assert_eq!(st, 400);
    assert!(out.to_string().contains("sharepoint.client_id"), "{out}");
}

#[tokio::test]
async fn e2e_0144_r1_004_a_wrong_tenant_or_size_is_refused_and_the_bounds_are_accepted() {
    let fx = Fx::new().await;
    for (patch, key) in [
        (json!({"tenant": "a b"}), "tenant"),
        (json!({"tenant": "evil/../x"}), "tenant"),
        (json!({"max_file_mb": 0}), "max_file_mb"),
        (json!({"max_file_mb": 2049}), "max_file_mb"),
    ] {
        let (st, out) = put(&fx, patch.clone()).await;
        assert_eq!(st, 400, "{patch}: {out}");
        assert!(out.to_string().contains(&format!("sharepoint.{key}")), "{out}");
    }
    for ok in [
        json!({"tenant": "common"}),
        json!({"tenant": "contoso.onmicrosoft.com"}),
        json!({"max_file_mb": 2048}),
    ] {
        let (st, out) = put(&fx, ok.clone()).await;
        assert_eq!(st, 200, "{ok}: {out}");
    }
}

#[tokio::test]
async fn e2e_0144_r1_005_only_a_platform_admin_and_the_screen_wants_its_token() {
    let fx = Fx::new().await;
    assert_eq!(fx.rest(BOB, "GET", URI, None).await.0, 403);
    assert_eq!(fx.rest(BOB, "PUT", URI, Some(json!({"value": full()}))).await.0, 403);
    let router = crate::settings_screen::router(fx.state.clone());
    let form =
        [("section", "sharepoint"), ("value", "{\"tenant\": \"x\"}"), ("csrf_token", "forged")];
    let (st, _) =
        fx.page(&router, Via::Cookie(ALICE), "POST", "/app/settings/set", Some(&form)).await;
    assert_eq!(st, 403);
    assert_eq!(get(&fx).await["source"], "default");
}

#[tokio::test]
async fn e2e_0144_r1_006_the_screen_has_the_section_and_no_secret_field() {
    let fx = Fx::new().await;
    assert_eq!(put(&fx, full()).await.0, 200);
    assert_eq!(put(&fx, json!({"max_file_mb": 0})).await.0, 400);
    let router = crate::settings_screen::router(fx.state.clone());
    let (st, html) = fx.page(&router, Via::Cookie(ALICE), "GET", "/app/settings", None).await;
    assert_eq!(st, 200);
    assert!(html.contains("data-section=\"sharepoint\""), "the screen shows the section");
    assert!(html.contains("Microsoft SharePoint") && html.contains("f.tenant"));
    let panel = &html[html.find("data-section=\"sharepoint\"").unwrap()..];
    assert!(!panel.contains("client_secret") && !panel.contains("Client secret"));
    assert!(html.contains("d3590ed6-52b3-4102-aeff-aad2292ab01c"), "the helper names the default");
}

#[tokio::test]
async fn e2e_0144_r1_007_the_menu_and_the_screen_follow_the_change_with_no_restart() {
    let fx = Fx::new().await;
    let router = crate::settings_screen::router(fx.state.clone());
    let (_, before) = fx.page(&router, Via::Cookie(ALICE), "GET", "/app/settings", None).await;
    assert!(!before.contains("href=\"/app/sharepoint\""), "no menu entry while it is off");
    assert_eq!(put(&fx, json!({"enabled": true})).await.0, 200);
    let (_, after) = fx.page(&router, Via::Cookie(ALICE), "GET", "/app/settings", None).await;
    assert!(after.contains("href=\"/app/sharepoint\""), "the menu entry appeared");
    assert!(after.contains("it applies at once") && !after.contains("badge warning\">restart"));
    assert_eq!(put(&fx, json!({"enabled": false})).await.0, 200);
    let (_, off) = fx.page(&router, Via::Cookie(ALICE), "GET", "/app/settings", None).await;
    assert!(!off.contains("href=\"/app/sharepoint\""), "and it went away again");
}

#[tokio::test]
async fn e2e_0144_r1_008_other_sections_still_ask_for_a_restart() {
    let fx = Fx::new().await;
    let (st, out) = fx
        .rest(
            ALICE,
            "PUT",
            "/api/admin/settings/safety",
            Some(json!({"value": {"max_read_lines": 77}})),
        )
        .await;
    assert_eq!(st.as_u16(), 200, "{out}");
    assert_eq!(out["restart_required"], true);
}
