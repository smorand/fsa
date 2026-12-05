//! SPEC-0133 REST and screen tests: `GET /api/admin/activity[/facets]`, the
//! `/app/change-logs` page and the served `changelogs.js`.

use super::e2e::{ALICE, BOB, Fx, Via};
use crate::activity::ActivityRow;
use axum::http::StatusCode;
use serde_json::Value;
use tower::ServiceExt;

fn row(at: &str, person: &str, project: &str, op: &str, path: &str) -> ActivityRow {
    ActivityRow {
        id: format!("act-{}", uuid::Uuid::new_v4().simple()),
        at: at.into(),
        person: person.into(),
        project: project.into(),
        op: op.into(),
        path: path.into(),
        detail: String::new(),
    }
}

async fn seeded() -> Fx {
    let fx = Fx::new().await;
    fx.local("Local GPU").await;
    let store = fx.state.admin.activity().expect("the admin store keeps the log");
    store
        .insert_batch(&[
            row("2025-03-01T10:00:00.000Z", BOB, "docs", "write", "/a.txt"),
            row("2025-03-02T10:00:00.000Z", ALICE, "docs", "delete", "/b.txt"),
            row("2025-03-03T10:00:00.000Z", BOB, "ops", "move", "/c (1).txt"),
        ])
        .await
        .unwrap();
    fx
}

fn paths(v: &Value) -> Vec<String> {
    v["entries"].as_array().unwrap().iter().map(|e| e["path"].as_str().unwrap().into()).collect()
}

#[tokio::test]
async fn e2e_0133_rest_lists_filters_and_merges_for_an_admin() {
    let fx = seeded().await;
    let (s, v) = fx.rest(ALICE, "GET", "/api/admin/activity?kind=file", None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(paths(&v), ["/c (1).txt", "/b.txt", "/a.txt"]);
    assert_eq!(v["truncated"], false);
    let (_, v) = fx.rest(ALICE, "GET", "/api/admin/activity", None).await;
    let sources: Vec<&str> =
        v["entries"].as_array().unwrap().iter().map(|e| e["source"].as_str().unwrap()).collect();
    assert!(sources.contains(&"setting") && sources.contains(&"file"), "{v}");
    let (_, v) = fx
        .rest(
            ALICE,
            "GET",
            &format!("/api/admin/activity?kind=file&person={BOB}&person={ALICE}&op=write&op=move"),
            None,
        )
        .await;
    assert_eq!(paths(&v), ["/c (1).txt", "/a.txt"]);
    let (_, v) =
        fx.rest(ALICE, "GET", "/api/admin/activity?kind=file&target=%5Edocs%3A", None).await;
    assert_eq!(paths(&v), ["/b.txt", "/a.txt"]);
    let (_, v) =
        fx.rest(ALICE, "GET", "/api/admin/activity?kind=file&target=%5C(1%5C)", None).await;
    assert_eq!(paths(&v), ["/c (1).txt"]);
    // Pagination: two pages of one row, the marker continues.
    let (_, p1) = fx.rest(ALICE, "GET", "/api/admin/activity?kind=file&page_size=1", None).await;
    let marker = p1["marker"].as_str().unwrap().replace('+', "%2B").replace('|', "%7C");
    let (_, p2) = fx
        .rest(
            ALICE,
            "GET",
            &format!("/api/admin/activity?kind=file&page_size=1&marker={marker}"),
            None,
        )
        .await;
    assert_eq!(
        (paths(&p1), paths(&p2)),
        (vec!["/c (1).txt".to_string()], vec!["/b.txt".to_string()])
    );
}

#[tokio::test]
async fn e2e_0133_rest_refuses_bad_filters_with_400_and_members_with_403() {
    let fx = seeded().await;
    for uri in [
        "/api/admin/activity?from=2025-03-05&to=2025-03-01",
        "/api/admin/activity?target=(unclosed",
        "/api/admin/activity?from=yesterday",
        "/api/admin/activity?page_size=500",
        "/api/admin/activity?marker=nonsense",
    ] {
        let (s, v) = fx.rest(ALICE, "GET", uri, None).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{uri}: {v}");
    }
    let long = "a".repeat(201);
    let (s, _) = fx.rest(ALICE, "GET", &format!("/api/admin/activity?target={long}"), None).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, v) = fx.rest(ALICE, "GET", "/api/admin/activity?target=(unclosed", None).await;
    assert!(v.to_string().contains("invalid target pattern"), "{s} {v}");
    for uri in ["/api/admin/activity", "/api/admin/activity/facets"] {
        let (s, _) = fx.rest(BOB, "GET", uri, None).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{uri}");
    }
}

#[tokio::test]
async fn e2e_0133_facets_list_persons_ops_and_projects() {
    let fx = seeded().await;
    let (s, v) = fx.rest(ALICE, "GET", "/api/admin/activity/facets", None).await;
    assert_eq!(s, StatusCode::OK);
    assert!(v["persons"].as_array().unwrap().iter().any(|p| p == BOB));
    assert!(v["ops"].as_array().unwrap().iter().any(|p| p == "move"));
    assert!(v["ops"].as_array().unwrap().iter().any(|p| p == "create_provider"));
    assert_eq!(v["projects"], serde_json::json!(["docs", "ops"]));
}

#[tokio::test]
async fn e2e_0133_the_screen_is_admin_only_and_script_free() {
    let fx = seeded().await;
    let router = fx.screen();
    let (s, html) = fx.page(&router, Via::Cookie(BOB), "GET", "/app/change-logs", None).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{html}");
    let (s, html) = fx.page(&router, Via::Cookie(ALICE), "GET", "/app/change-logs", None).await;
    assert_eq!(s, StatusCode::OK);
    for needle in [
        "id=\"cl-root\"",
        "id=\"cl-person\"",
        "id=\"cl-op\"",
        "id=\"cl-project\"",
        "id=\"cl-target\"",
        "id=\"cl-case\"",
        "id=\"cl-kind\"",
        "id=\"cl-from\"",
        "id=\"cl-to\"",
        "id=\"cl-reset\"",
        "id=\"cl-more\"",
        "data-endpoint=\"/api/admin/activity\"",
        "data-facets=\"/api/admin/activity/facets\"",
        "<th>When</th>",
        "<th>Who</th>",
        "<th>Action</th>",
        "<th>Project</th>",
        "<th>Target</th>",
        "<th>Details</th>",
        "<th>Type</th>",
        "/app/assets/js/changelogs.js",
        "data-tip=",
    ] {
        assert!(html.contains(needle), "missing {needle}");
    }
    assert!(!html.contains(" title=\""), "tooltips are data-tip, never title");
    assert!(!html.contains(" style=\""), "no inline style");
    let inline = html
        .split("<script")
        .skip(1)
        .any(|s| !s.trim_start().starts_with("src=") && !s.contains(" src="));
    assert!(!inline, "no inline script");
}

#[tokio::test]
async fn e2e_0133_changelogs_js_is_served_and_safe() {
    let res = crate::app_shell::assets::router()
        .oneshot(
            axum::http::Request::get("/app/assets/js/changelogs.js")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body = String::from_utf8(
        axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap().to_vec(),
    )
    .unwrap();
    assert!(body.contains("/api/admin/activity") || body.contains("data-endpoint"));
    assert!(body.contains("URLSearchParams") && body.contains("marker"));
    assert!(body.contains("cl-more") && body.contains("cl-reset") && body.contains("cl-chips"));
    assert!(
        !body.contains("innerHTML") && !body.contains("eval(") && !body.contains("document.write")
    );
    assert!(
        !body.contains(".title =") && !body.contains("setAttribute(\"title\""),
        "tooltips are data-tip"
    );
}
