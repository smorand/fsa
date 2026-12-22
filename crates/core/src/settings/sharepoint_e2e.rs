//! SPEC-0144 R1: the `sharepoint` settings section.

use super::e2e::{Fx, Via};
use serde_json::{Value, json};

const ALICE: &str = "admin@example.com";
const BOB: &str = "bob@example.com";
const CLIENT: &str = "11111111-2222-3333-4444-555555555555";
const SECRET: &str = "ms~secret-value-for-the-app-wxyz";
const URI: &str = "/api/admin/settings/sharepoint";

fn full() -> Value {
    json!({"enabled": true, "client_id": CLIENT, "client_secret": SECRET})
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
    assert_eq!(out["secrets"]["client_secret"]["has_value"], false);
}

#[tokio::test]
async fn e2e_0144_r1_002_a_change_is_stored_and_applies_at_the_next_start() {
    let fx = Fx::new().await;
    let (st, out) = put(&fx, full()).await;
    assert_eq!(st, 200, "{out}");
    assert_eq!(out["restart_required"], true);
    assert_eq!(out["secrets"]["client_secret"], json!({"has_value": true, "last4": "wxyz"}));
    assert_eq!(get(&fx).await, out);
    assert!(!fx.state.config.sharepoint.enabled, "the running server is not changed");
}

#[tokio::test]
async fn e2e_0144_r1_003_enabled_without_a_client_is_refused_in_its_own_words() {
    let fx = Fx::new().await;
    for missing in ["client_id", "client_secret"] {
        let mut patch = full();
        patch[missing] = json!("  ");
        let (st, out) = put(&fx, patch).await;
        assert_eq!(st, 400, "{missing}: {out}");
        assert!(out.to_string().contains(&format!("sharepoint.{missing}")), "{out}");
    }
    assert_eq!(get(&fx).await["source"], "default");
    fx.assert_nowhere(SECRET).await;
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
async fn e2e_0144_r1_006_the_secret_appears_nowhere_and_the_screen_has_the_section() {
    let fx = Fx::new().await;
    assert_eq!(put(&fx, full()).await.0, 200);
    assert_eq!(put(&fx, json!({"max_file_mb": 0, "client_secret": SECRET})).await.0, 400);
    let router = crate::settings_screen::router(fx.state.clone());
    let (st, html) = fx.page(&router, Via::Cookie(ALICE), "GET", "/app/settings", None).await;
    assert_eq!(st, 200);
    assert!(html.contains("data-section=\"sharepoint\""), "the screen shows the section");
    assert!(html.contains("Microsoft SharePoint") && html.contains("f.tenant"));
    assert!(html.contains("set, ends with wxyz"));
    fx.assert_nowhere(SECRET).await;
    let debug = format!(
        "{:?}",
        crate::settings::server_settings::with_section(&fx.state.config, "sharepoint", full())
            .unwrap()
    );
    assert!(!debug.contains(SECRET), "{debug}");
}
