//! SPEC-0136 R4: the manual run and the state of the runs.

use super::e2e::{Bk, SECRET, at};
use super::service;
use crate::storage::rel::{Query, RelationalDb};
use axum::body::{Body, to_bytes};
use axum::http::Request;
use serde_json::Value;
use tower::ServiceExt;

const ADMIN: &str = "admin@example.com";
const MEMBER: &str = "bob@example.com";
const RUN: &str = "/api/admin/backup/run";
const STATUS: &str = "/api/admin/backup/status";
const BUTTON: &str = "/app/settings/backup/run";

fn jwt(bk: &Bk, who: &str) -> String {
    crate::keys::mint_token_from_file(
        bk.dir.path().join("keys").join(crate::keys::PRIVATE_KEY_FILE),
        who,
        crate::keys::DEFAULT_ISSUER,
        crate::keys::DEFAULT_CLAIM,
        3600,
    )
    .unwrap()
}

async fn send(router: axum::Router, request: Request<Body>) -> (u16, String) {
    let res = router.oneshot(request).await.unwrap();
    let status = res.status().as_u16();
    let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn rest(bk: &Bk, who: &str, method: &str, uri: &str) -> (u16, Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("Authorization", format!("Bearer {}", jwt(bk, who)))
        .body(Body::empty())
        .unwrap();
    let (status, text) = send(crate::api::router(bk.state.clone()), request).await;
    assert!(!text.contains(SECRET), "{text}");
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

/// A browser: the identity is a cookie, so a form needs its token.
async fn browser(
    router: &axum::Router,
    bk: &Bk,
    who: &str,
    method: &str,
    uri: &str,
    body: &str,
) -> (u16, String) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("Cookie", format!("mcpfs_token={}", jwt(bk, who)))
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(Body::from(body.to_string()))
        .unwrap();
    let (status, text) = send(router.clone(), request).await;
    assert!(!text.contains(SECRET));
    (status, text)
}

fn token_of(html: &str) -> String {
    let mark = "name=\"csrf_token\" value=\"";
    let rest = &html[html.find(mark).expect("a token in the page") + mark.len()..];
    rest[..rest.find('"').unwrap()].to_string()
}

/// Waits for the background run to leave `running`.
async fn finished(bk: &Bk) -> service::Run {
    for _ in 0..500 {
        if let Some(run) = bk.runs().await.into_iter().next()
            && run.state != "running"
        {
            return run;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("the backup did not end");
}

/// (person, detail) of the activity rows of the backups.
async fn activity(bk: &Bk) -> Vec<(String, String)> {
    let query = Query::new("SELECT person, detail FROM activity_log WHERE op=?1 ORDER BY at")
        .bind("backup.run");
    let rows = bk.admin_db().query(&query).await.unwrap();
    rows.iter().map(|r| (r.text(0).unwrap(), r.text(1).unwrap())).collect()
}

#[tokio::test]
async fn e2e_0136_r4_001_a_run_starts_in_the_background_and_the_status_shows_it() {
    let bk = Bk::new().await;
    let (status, started) = rest(&bk, ADMIN, "POST", RUN).await;
    assert_eq!(status, 202, "{started}");
    assert_eq!((&started["state"], &started["trigger"]), (&"running".into(), &"manual".into()));
    finished(&bk).await;
    let (status, out) = rest(&bk, ADMIN, "GET", STATUS).await;
    assert_eq!(status, 200);
    let run = &out["runs"][0];
    assert_eq!(run["run_id"], started["run_id"]);
    assert_eq!(run["state"], "success", "{run}");
    assert!(run["started_at"].is_string() && run["ended_at"].is_string());
    assert!(run["size"].as_i64().unwrap() > 0 && run["rows"].as_i64().unwrap() > 0);
    assert_eq!(run["files_sent"], 1);
    assert!(run["error"].is_null());
    assert_eq!(activity(&bk).await, vec![(ADMIN.to_string(), "success".to_string())]);
}

#[tokio::test]
async fn e2e_0136_r4_002_the_button_starts_a_backup_and_the_screen_shows_it() {
    let bk = Bk::new().await;
    let router = crate::settings_screen::router(bk.state.clone());
    let (status, page) = browser(&router, &bk, ADMIN, "GET", "/app/settings", "").await;
    assert_eq!(status, 200);
    assert!(page.contains("Back up now") && page.contains(BUTTON), "{page}");
    let token = token_of(&page);
    let form = format!("csrf_token={token}");
    let (status, body) = browser(&router, &bk, ADMIN, "POST", BUTTON, &form).await;
    assert_eq!(status, 303, "{body}");
    let run = finished(&bk).await;
    assert_eq!(run.trigger, "manual");
    let (_, page) = browser(&router, &bk, ADMIN, "GET", "/app/settings", "").await;
    for want in ["Last backups", run.started_at.as_str(), "manual", "success"] {
        assert!(page.contains(want), "{want}");
    }
}

#[tokio::test]
async fn e2e_0136_r4_003_only_a_platform_admin_and_the_button_wants_its_token() {
    let bk = Bk::new().await;
    assert_eq!(rest(&bk, MEMBER, "POST", RUN).await.0, 403);
    assert_eq!(rest(&bk, MEMBER, "GET", STATUS).await.0, 403);
    let router = crate::settings_screen::router(bk.state.clone());
    assert_eq!(browser(&router, &bk, MEMBER, "POST", BUTTON, "").await.0, 403);
    for form in ["", "csrf_token=forged"] {
        let (status, body) = browser(&router, &bk, ADMIN, "POST", BUTTON, form).await;
        assert_eq!(status, 403);
        assert!(body.contains("csrf_token"), "{body}");
    }
    assert!(bk.runs().await.is_empty());
}

#[tokio::test]
async fn e2e_0136_r4_004_a_second_backup_is_refused_while_one_runs() {
    let bk = Bk::new().await;
    let claim = service::Claim::take(&bk.state).unwrap();
    let (status, out) = rest(&bk, ADMIN, "POST", RUN).await;
    assert_eq!(status, 409, "{out}");
    assert!(out.to_string().contains("already running"));
    assert!(!service::tick(&bk.state, at(1, 0)).await.unwrap());
    assert!(bk.runs().await.is_empty());
    drop(claim);
    assert_eq!(rest(&bk, ADMIN, "POST", RUN).await.0, 202);
    finished(&bk).await;
}

#[tokio::test]
async fn e2e_0136_r4_005_a_run_left_running_is_shown_as_failed() {
    let bk = Bk::new().await;
    let insert = Query::new(
        "INSERT INTO backup_run (run_id, trigger_kind, state, started_at, size, row_count, \
         files_sent) VALUES (?1, 'schedule', 'running', ?2, 0, 0, 0)",
    )
    .bind("bkp-left")
    .bind("2026-03-01T00:00:00.000Z");
    bk.admin_db().execute(&insert).await.unwrap();
    let runs = bk.state.admin.backup_runs().unwrap();
    assert_eq!(runs.fail_interrupted().await.unwrap(), 1);
    assert_eq!(runs.fail_interrupted().await.unwrap(), 0);
    let (_, out) = rest(&bk, ADMIN, "GET", STATUS).await;
    assert_eq!(out["runs"][0]["state"], "failed");
    assert!(out["runs"][0]["error"].as_str().unwrap().starts_with("interrupted"));
    assert_eq!(activity(&bk).await.len(), 1);
}

#[tokio::test]
async fn e2e_0136_r4_006_a_failure_is_recorded_and_an_unset_destination_is_refused() {
    let bk = Bk::new().await;
    *bk.s3.objects.refuse_put.lock().unwrap() = Some("snapshots".into());
    assert!(service::tick(&bk.state, at(1, 0)).await.unwrap());
    let (_, out) = rest(&bk, ADMIN, "GET", STATUS).await;
    assert_eq!(out["runs"][0]["state"], "failed");
    assert!(out["runs"][0]["error"].is_string());
    let rows = activity(&bk).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, "system:backup");
    assert!(rows[0].1.starts_with("failed: ") && !rows[0].1.contains(SECRET), "{rows:?}");

    let unset = Bk::with(|c| c.backup.bucket = String::new()).await;
    let (status, out) = rest(&unset, ADMIN, "POST", RUN).await;
    assert_eq!(status, 400, "{out}");
    assert!(unset.runs().await.is_empty());
}
