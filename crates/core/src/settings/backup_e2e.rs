//! SPEC-0136 R1: the `backup` settings section.

use super::ServerSettings;
use super::e2e::{Fx, Via};
use serde_json::{Value, json};

const ALICE: &str = "admin@example.com";
const BOB: &str = "bob@example.com";
const ACCESS: &str = "AKIA-backup-access-0001";
const SECRET: &str = "backup-secret-value-cdef";
const URI: &str = "/api/admin/settings/backup";

fn full() -> Value {
    json!({"enabled": true, "endpoint": "http://minio:9000", "bucket": "saves",
           "access_key": ACCESS, "secret_key": SECRET})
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
async fn e2e_0136_r1_001_the_defaults_are_read() {
    let fx = Fx::new().await;
    let out = get(&fx).await;
    assert_eq!(
        out["value"],
        json!({"enabled": false, "interval_hours": 24, "keep": 7, "include_files": true,
               "endpoint": "", "region": "us-east-1", "bucket": "", "folder": "fsa"})
    );
    assert_eq!(out["secrets"]["access_key"]["has_value"], false);
    assert_eq!(out["secrets"]["secret_key"]["has_value"], false);
}

#[tokio::test]
async fn e2e_0136_r1_002_a_change_is_stored_and_applies_at_the_next_start() {
    let fx = Fx::new().await;
    let (st, out) = put(&fx, full()).await;
    assert_eq!(st, 200, "{out}");
    assert_eq!(out["restart_required"], true);
    assert_eq!(out["secrets"]["secret_key"], json!({"has_value": true, "last4": "cdef"}));
    assert_eq!(get(&fx).await, out);
    assert!(!fx.state.config.backup.enabled, "the running server is not changed");
    let settings = ServerSettings::of(fx.state.admin.as_ref(), fx.state.config.clone()).unwrap();
    assert_eq!(settings.get("backup").await.unwrap()["source"], "database");
}

#[tokio::test]
async fn e2e_0136_r1_003_zero_negative_and_huge_numbers_are_refused() {
    let fx = Fx::new().await;
    for (key, max) in [("interval_hours", 8760_i64), ("keep", 365)] {
        for bad in [0, -1, max + 1, i64::MAX] {
            let (st, out) = put(&fx, json!({ key: bad })).await;
            assert_eq!(st, 400, "{key}={bad}: {out}");
            assert!(out.to_string().contains(&format!("backup.{key}")), "{out}");
        }
    }
    assert_eq!(get(&fx).await["source"], "default");
}

#[tokio::test]
async fn e2e_0136_r1_004_enabled_without_a_destination_or_a_key_is_refused() {
    let fx = Fx::new().await;
    for missing in ["endpoint", "bucket", "access_key", "secret_key"] {
        let mut patch = full();
        patch[missing] = json!("  ");
        let (st, out) = put(&fx, patch).await;
        assert_eq!(st, 400, "{missing}: {out}");
        assert!(out.to_string().contains(&format!("backup.{missing}")), "{out}");
    }
    assert_eq!(get(&fx).await["source"], "default");
    fx.assert_nowhere(SECRET).await;
}

#[tokio::test]
async fn e2e_0136_r1_005_only_a_platform_admin_and_the_screen_wants_its_token() {
    let fx = Fx::new().await;
    let (st, _) = fx.rest(BOB, "GET", URI, None).await;
    assert_eq!(st, 403);
    let (st, _) = fx.rest(BOB, "PUT", URI, Some(json!({"value": full()}))).await;
    assert_eq!(st, 403);
    let router = crate::settings_screen::router(fx.state.clone());
    let form = [("section", "backup"), ("value", "{\"keep\": 3}"), ("csrf_token", "forged")];
    let uri = "/app/settings/set";
    let (st, _) = fx.page(&router, Via::Cookie(ALICE), "POST", uri, Some(&form)).await;
    assert_eq!(st, 403);
    let (st, _) = fx.page(&router, Via::Header(BOB), "POST", uri, Some(&form)).await;
    assert_eq!(st, 403);
    assert_eq!(get(&fx).await["source"], "default");
}

#[tokio::test]
async fn e2e_0136_r1_006_a_secret_appears_nowhere() {
    let fx = Fx::new().await;
    assert_eq!(put(&fx, full()).await.0, 200);
    // A refusal that follows must not echo what is stored or what was given.
    assert_eq!(put(&fx, json!({"keep": 0, "secret_key": SECRET})).await.0, 400);
    let router = crate::settings_screen::router(fx.state.clone());
    let (st, html) = fx.page(&router, Via::Cookie(ALICE), "GET", "/app/settings", None).await;
    assert_eq!(st, 200);
    assert!(html.contains("data-section=\"backup\""), "the screen shows the section");
    for needle in [ACCESS, SECRET] {
        fx.assert_nowhere(needle).await;
    }
    let debug = format!(
        "{:?}",
        crate::settings::server_settings::with_section(&fx.state.config, "backup", full()).unwrap()
    );
    assert!(!debug.contains(SECRET) && !debug.contains(ACCESS), "{debug}");
}

#[tokio::test]
async fn e2e_0136_r1_007_the_bounds_themselves_are_accepted() {
    let fx = Fx::new().await;
    for (hours, keep) in [(1, 1), (8760, 365)] {
        let (st, out) = put(&fx, json!({"interval_hours": hours, "keep": keep})).await;
        assert_eq!(st, 200, "{out}");
        assert_eq!(out["value"]["interval_hours"], hours);
        assert_eq!(out["value"]["keep"], keep);
    }
}
