//! SPEC-0137 R7: the `admin.drive_*` tools and a connection that starts from a tool.

use super::fake::GOOD_CODE;
use super::harness::{Dk, OWNER};
use crate::tools::drive as tools;
use axum::http::{StatusCode, header};
use serde_json::Value;

fn with_base(dk_base: &str) -> impl FnOnce(&mut crate::config::ServerConfig) + '_ {
    move |c| c.server.public_base_url = dk_base.to_string()
}

#[tokio::test]
async fn e2e_0137_r7_001_a_tool_connect_returns_a_google_url_and_needs_a_public_base_url() {
    let dk = Dk::new().await;
    let e = tools::drive_connect(&dk.state, OWNER).await.unwrap_err();
    assert!(e.message.contains("public_base_url"), "{}", e.message);
    let dk = Dk::with(with_base("https://fsa.example.org/")).await;
    let out = tools::drive_connect(&dk.state, OWNER).await.unwrap();
    assert_eq!(out["redirect_uri"], "https://fsa.example.org/app/drive/callback");
    assert!(out["url"].as_str().unwrap().contains("state="));
    assert_eq!(out["expires_in_seconds"], 600);
}

#[tokio::test]
async fn e2e_0137_r7_002_the_browser_can_finish_a_tool_connection_with_no_session() {
    let dk = Dk::with(with_base("https://fsa.example.org")).await;
    let out = tools::drive_connect(&dk.state, OWNER).await.unwrap();
    let st = Dk::state_of(out["url"].as_str().unwrap());
    let uri = format!("/app/drive/callback?code={GOOD_CODE}&state={st}");
    let req = axum::http::Request::builder().uri(uri).body(axum::body::Body::empty()).unwrap();
    let resp = tower::ServiceExt::oneshot(dk.router.clone(), req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "a page, not a redirect to a login");
    assert_eq!(dk.store().account(OWNER).await.unwrap().unwrap().email, "alice@gmail.com");
    let status = tools::drive_status(&dk.state, OWNER).await.unwrap();
    assert_eq!(status["connected"], true);
}

#[tokio::test]
async fn e2e_0137_r7_003_a_state_begun_in_the_browser_still_needs_that_browsers_session() {
    let dk = Dk::new().await;
    let url =
        super::service::begin_connect(&dk.state, OWNER, super::harness::REDIRECT, false).unwrap();
    let uri = format!("/app/drive/callback?code={GOOD_CODE}&state={}", Dk::state_of(&url));
    let req = axum::http::Request::builder()
        .uri(uri)
        .header(header::HOST, "localhost:5002")
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = tower::ServiceExt::oneshot(dk.router.clone(), req).await.unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "a forwarded link cannot connect someone else"
    );
    assert!(dk.store().account(OWNER).await.unwrap().is_none());
}

#[tokio::test]
async fn e2e_0137_r7_004_the_tools_link_sync_and_unlink() {
    let dk = Dk::new().await;
    dk.google.file("f-tool-00001", "t.txt", "root-folder-id", b"tool");
    dk.connect(OWNER).await;
    let linked = tools::drive_link(&dk.state, OWNER, "proj", "root-folder-id", "").await.unwrap();
    assert_eq!(linked["folder_name"], "Shared");
    assert_eq!(tools::drive_sync(&dk.state, OWNER, "proj").await.unwrap()["running"], true);
    let mut status = Value::Null;
    for _ in 0..100 {
        status = tools::drive_status(&dk.state, OWNER).await.unwrap();
        if status["projects"][0]["link"]["last_status"] == "ok" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(status["projects"][0]["link"]["last_summary"]["added"], 1, "{status}");
    assert_eq!(dk.read("/drive/t.txt").await.unwrap(), b"tool");
    assert_eq!(tools::drive_unlink(&dk.state, OWNER, "proj").await.unwrap()["unlinked"], true);
    assert_eq!(tools::drive_disconnect(&dk.state, OWNER).await.unwrap()["disconnected"], true);
}

#[tokio::test]
async fn e2e_0137_r7_005_the_tools_refuse_a_disabled_drive_and_a_stranger() {
    let off = Dk::with(|c| c.drive.enabled = false).await;
    for e in [
        tools::drive_status(&off.state, OWNER).await.unwrap_err(),
        tools::drive_unlink(&off.state, OWNER, "proj").await.unwrap_err(),
        tools::drive_link(&off.state, OWNER, "proj", "x", "").await.unwrap_err(),
    ] {
        assert_eq!(e.code, "ERR_NOT_SUPPORTED");
    }
    let dk = Dk::new().await;
    dk.connect("bob@example.com").await;
    let e = tools::drive_link(&dk.state, "bob@example.com", "proj", "root-folder-id", "")
        .await
        .unwrap_err();
    assert_eq!(e.code, "ERR_FORBIDDEN");
    let e = tools::drive_sync(&dk.state, "bob@example.com", "proj").await.unwrap_err();
    assert_eq!(e.code, "ERR_FORBIDDEN");
}

#[tokio::test]
async fn e2e_0137_r7_006_the_six_tools_are_served_over_mcp_with_their_contract() {
    let mut reg = crate::tools::registry_support::ToolRegistry::new();
    crate::tools::admin::register(&mut reg);
    for name in ["status", "connect", "disconnect", "link", "unlink", "sync"] {
        let n = format!("admin.drive_{name}");
        assert!(reg.names().contains(&n.as_str()), "{n}");
    }
}
