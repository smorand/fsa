//! SPEC-0137 R1: the `drive` settings section.

use super::e2e::{Fx, Via};
use serde_json::{Value, json};

const ALICE: &str = "admin@example.com";
const BOB: &str = "bob@example.com";
const CLIENT: &str = "1234-abc.apps.googleusercontent.com";
const SECRET: &str = "GOCSPX-drive-secret-wxyz";
const URI: &str = "/api/admin/settings/drive";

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
async fn e2e_0137_r1_001_the_defaults_are_read() {
    let fx = Fx::new().await;
    let out = get(&fx).await;
    assert_eq!(
        out["value"],
        json!({"enabled": false, "client_id": "", "interval_hours": 0, "max_file_mb": 100})
    );
    assert_eq!(out["secrets"]["client_secret"]["has_value"], false);
}

#[tokio::test]
async fn e2e_0137_r1_002_a_change_is_stored_and_applies_at_the_next_start() {
    let fx = Fx::new().await;
    let (st, out) = put(&fx, full()).await;
    assert_eq!(st, 200, "{out}");
    assert_eq!(out["restart_required"], true);
    assert_eq!(out["secrets"]["client_secret"], json!({"has_value": true, "last4": "wxyz"}));
    assert_eq!(get(&fx).await, out);
    assert!(!fx.state.config.drive.enabled, "the running server is not changed");
}

#[tokio::test]
async fn e2e_0137_r1_003_out_of_range_numbers_are_refused() {
    let fx = Fx::new().await;
    for (key, bad) in [
        ("interval_hours", -1),
        ("interval_hours", 8761),
        ("max_file_mb", 0),
        ("max_file_mb", 2049),
        ("max_file_mb", -5),
    ] {
        let (st, out) = put(&fx, json!({ key: bad })).await;
        assert_eq!(st, 400, "{key}={bad}: {out}");
        assert!(out.to_string().contains(&format!("drive.{key}")), "{out}");
    }
    assert_eq!(get(&fx).await["source"], "default");
}

#[tokio::test]
async fn e2e_0137_r1_004_enabled_without_a_client_is_refused() {
    let fx = Fx::new().await;
    for missing in ["client_id", "client_secret"] {
        let mut patch = full();
        patch[missing] = json!("  ");
        let (st, out) = put(&fx, patch).await;
        assert_eq!(st, 400, "{missing}: {out}");
        assert!(out.to_string().contains(&format!("drive.{missing}")), "{out}");
    }
    assert_eq!(get(&fx).await["source"], "default");
    fx.assert_nowhere(SECRET).await;
}

#[tokio::test]
async fn e2e_0137_r1_005_only_a_platform_admin_and_the_screen_wants_its_token() {
    let fx = Fx::new().await;
    let (st, _) = fx.rest(BOB, "GET", URI, None).await;
    assert_eq!(st, 403);
    let (st, _) = fx.rest(BOB, "PUT", URI, Some(json!({"value": full()}))).await;
    assert_eq!(st, 403);
    let router = crate::settings_screen::router(fx.state.clone());
    let form =
        [("section", "drive"), ("value", "{\"interval_hours\": 3}"), ("csrf_token", "forged")];
    let (st, _) =
        fx.page(&router, Via::Cookie(ALICE), "POST", "/app/settings/set", Some(&form)).await;
    assert_eq!(st, 403);
    assert_eq!(get(&fx).await["source"], "default");
}

#[tokio::test]
async fn e2e_0137_r1_006_the_secret_appears_nowhere() {
    let fx = Fx::new().await;
    assert_eq!(put(&fx, full()).await.0, 200);
    assert_eq!(put(&fx, json!({"max_file_mb": 0, "client_secret": SECRET})).await.0, 400);
    let router = crate::settings_screen::router(fx.state.clone());
    let (st, html) = fx.page(&router, Via::Cookie(ALICE), "GET", "/app/settings", None).await;
    assert_eq!(st, 200);
    assert!(html.contains("data-section=\"drive\""), "the screen shows the section");
    fx.assert_nowhere(SECRET).await;
    let debug = format!(
        "{:?}",
        crate::settings::server_settings::with_section(&fx.state.config, "drive", full()).unwrap()
    );
    assert!(!debug.contains(SECRET), "{debug}");
}

#[tokio::test]
async fn e2e_0137_r1_007_the_bounds_themselves_are_accepted() {
    let fx = Fx::new().await;
    for (hours, mb) in [(0, 1), (8760, 2048)] {
        let (st, out) = put(&fx, json!({"interval_hours": hours, "max_file_mb": mb})).await;
        assert_eq!(st, 200, "{out}");
        assert_eq!(out["value"]["interval_hours"], hours);
        assert_eq!(out["value"]["max_file_mb"], mb);
    }
}
