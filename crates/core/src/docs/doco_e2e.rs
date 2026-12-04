//! SPEC-0127 FR-2 tests of the doco client against the stand-in service.
//! `cargo test -p fsa-core --lib -- e2e_0127_` runs the whole spec.

use super::doco::{
    DocoClient, DocoError, Enqueued, JobState, conversion_from_json, conversion_to_json,
};
use super::doco_testkit::FakeDoco;
use crate::config::Secret;
use std::collections::HashSet;
use std::time::Duration;

fn client(fake: &FakeDoco, header: &str, token: &str, max: u64) -> DocoClient {
    DocoClient::new(&fake.base, header, Secret::new(token), max, Duration::from_secs(10)).unwrap()
}

fn plain(fake: &FakeDoco) -> DocoClient {
    client(fake, "Authorization", "", 1 << 20)
}

async fn submit(c: &DocoClient, name: &str) -> String {
    c.enqueue(b"%PDF-1.4", name, None).await.unwrap().report().id.clone()
}

#[tokio::test]
async fn e2e_0127_001_enqueue_without_wait_is_accepted_with_a_job_report() {
    let fake = FakeDoco::start().await;
    let out = plain(&fake).enqueue(b"%PDF", "a.pdf", None).await.unwrap();
    let Enqueued::Accepted(r) = out else { panic!("202 expected") };
    assert_eq!(r.state, JobState::Queued);
    assert_eq!(fake.inner().waits, vec![None]);
}

#[tokio::test]
async fn e2e_0127_002_enqueue_with_wait_sends_the_wait_part_and_a_200_is_a_report_not_markdown() {
    let fake = FakeDoco::start().await;
    fake.inner().finish_on_wait = true;
    let out = plain(&fake).enqueue(b"%PDF", "a.pdf", Some(30)).await.unwrap();
    let Enqueued::Finished(r) = out else { panic!("200 expected") };
    assert_eq!(r.state, JobState::Completed);
    assert_eq!(fake.inner().waits, vec![Some("30".to_string())]);
}

#[tokio::test]
async fn e2e_0127_003_the_wait_is_clamped_to_one_to_sixty_seconds() {
    let fake = FakeDoco::start().await;
    let c = plain(&fake);
    c.enqueue(b"x", "a.pdf", Some(0)).await.unwrap();
    c.enqueue(b"x", "a.pdf", Some(500)).await.unwrap();
    assert_eq!(fake.inner().waits, vec![Some("1".into()), Some("60".into())]);
}

#[tokio::test]
async fn e2e_0127_004_the_token_travels_in_the_configured_header_on_every_request() {
    let fake = FakeDoco::start().await;
    fake.inner().require_token = Some(("x-doco-key".into(), "s3cret".into()));
    let c = client(&fake, "X-Doco-Key", "s3cret", 1 << 20);
    let id = submit(&c, "a.pdf").await;
    c.list_page(None).await.unwrap();
    c.status(&id).await.unwrap();
    let seen = fake.inner().tokens_seen.clone();
    assert_eq!(seen.len(), 3);
    assert!(seen.iter().all(|t| t.as_deref() == Some("s3cret")));
}

#[tokio::test]
async fn e2e_0127_005_no_token_means_no_auth_header() {
    let fake = FakeDoco::start().await;
    submit(&plain(&fake), "a.pdf").await;
    assert_eq!(fake.inner().tokens_seen, vec![None]);
}

#[tokio::test]
async fn e2e_0127_006_an_error_body_that_echoes_the_token_is_redacted() {
    let fake = FakeDoco::start().await;
    fake.inner().post_status = Some((400, "bad key s3cret-token here".into()));
    let e = client(&fake, "Authorization", "s3cret-token", 1 << 20)
        .enqueue(b"x", "a.pdf", None)
        .await
        .unwrap_err();
    let text = e.to_string();
    assert!(text.contains("HTTP 400") && !text.contains("s3cret-token"), "{text}");
}

#[tokio::test]
async fn e2e_0127_007_a_transport_failure_names_its_kind_and_never_the_token() {
    let base = FakeDoco::dead_base().await;
    let c = DocoClient::new(
        &base,
        "Authorization",
        Secret::new("tok-77"),
        1 << 20,
        Duration::from_secs(5),
    )
    .unwrap();
    let e = c.enqueue(b"x", "a.pdf", None).await.unwrap_err().to_string();
    assert!(e.contains("connection refused") && !e.contains("tok-77"), "{e}");
}

#[tokio::test]
async fn e2e_0127_008_the_list_asks_for_the_largest_page_and_returns_the_next_marker() {
    let fake = FakeDoco::start().await;
    let c = plain(&fake);
    for i in 0..3 {
        submit(&c, &format!("f{i}.pdf")).await;
    }
    let (jobs, next) = c.list_page(None).await.unwrap();
    assert_eq!(jobs.len(), 3);
    assert_eq!(next, None);
    assert_eq!(fake.inner().page_sizes, vec![100]);
    // Newest first.
    assert_eq!(jobs[0].id, "job0003");
}

#[tokio::test]
async fn e2e_0127_009_a_walk_that_finds_every_tracked_id_on_page_one_asks_once() {
    let fake = FakeDoco::start().await;
    let c = plain(&fake);
    let ids: HashSet<String> = [submit(&c, "a.pdf").await, submit(&c, "b.pdf").await].into();
    let found = c.walk(&ids, None).await.unwrap();
    assert_eq!(found.len(), 2);
    assert_eq!(fake.count("GET /jobs marker"), 1);
}

#[tokio::test]
async fn e2e_0127_010_a_walk_follows_the_marker_until_the_oldest_tracked_id_is_found() {
    let fake = FakeDoco::start().await;
    let c = plain(&fake);
    let oldest = submit(&c, "old.pdf").await;
    for i in 0..130 {
        submit(&c, &format!("n{i}.pdf")).await;
    }
    let found = c.walk(&[oldest.clone()].into(), None).await.unwrap();
    assert!(found.contains_key(&oldest));
    assert_eq!(fake.count("GET /jobs marker"), 2);
}

#[tokio::test]
async fn e2e_0127_011_a_walk_stops_at_jobs_older_than_the_oldest_tracked_submission() {
    let fake = FakeDoco::start().await;
    let c = plain(&fake);
    for i in 0..130 {
        submit(&c, &format!("n{i}.pdf")).await;
    }
    // Every job of the fake is "now": a tracked id that does not exist and a
    // bound far in the future makes page one already older than the bound.
    let future = (chrono::Utc::now() + chrono::Duration::hours(2)).to_rfc3339();
    let found = c.walk(&["ghost".to_string()].into(), Some(&future)).await.unwrap();
    assert!(found.is_empty());
    assert_eq!(fake.count("GET /jobs marker"), 1);
}

#[tokio::test]
async fn e2e_0127_012_a_walk_ends_at_the_last_page_and_leaves_an_unknown_id_out() {
    let fake = FakeDoco::start().await;
    let c = plain(&fake);
    let id = submit(&c, "a.pdf").await;
    let found = c.walk(&[id.clone(), "ghost".to_string()].into(), None).await.unwrap();
    assert_eq!(found.keys().collect::<Vec<_>>(), vec![&id]);
}

#[tokio::test]
async fn e2e_0127_013_a_status_404_is_a_failed_job_not_found() {
    let fake = FakeDoco::start().await;
    let r = plain(&fake).status("nope").await.unwrap();
    assert_eq!(r.state, JobState::Failed);
    assert_eq!(r.reason.as_deref(), Some("job not found"));
}

#[tokio::test]
async fn e2e_0127_014_a_status_5xx_is_an_error_not_a_verdict() {
    let fake = FakeDoco::start().await;
    let c = plain(&fake);
    let id = submit(&c, "a.pdf").await;
    fake.inner().fail_all = Some(503);
    let e = c.status(&id).await.unwrap_err();
    assert!(matches!(e, DocoError::Failed(m) if m.contains("HTTP 503")));
}

#[tokio::test]
async fn e2e_0127_015_a_result_carries_markdown_manifest_and_the_artifact_files_only() {
    let fake = FakeDoco::start().await;
    let c = plain(&fake);
    let id = submit(&c, "a.pdf").await;
    fake.set_state(&id, "Completed", None);
    let conv = c.result(&id).await.unwrap();
    assert!(conv.markdown.starts_with("# Converted a.pdf"));
    assert_eq!(conv.files.keys().collect::<Vec<_>>(), vec!["images/p1.png"]);
    assert_eq!(conv.files["images/p1.png"], b"PNG");
    assert_eq!(conv.manifest.unwrap()["counts"]["images"], 1);
    assert_eq!(fake.count("GET /jobs/job0001/result"), 1);
}

#[tokio::test]
async fn e2e_0127_016_a_file_name_with_a_space_is_percent_encoded() {
    let fake = FakeDoco::start().await;
    let c = plain(&fake);
    let id = submit(&c, "a.pdf").await;
    fake.with_job(&id, |j| {
        j.files.insert("images/a b.png".into(), b"X".to_vec());
    });
    let conv = c.result(&id).await.unwrap();
    assert_eq!(conv.files["images/a b.png"], b"X");
}

#[tokio::test]
async fn e2e_0127_017_a_410_result_is_gone_and_a_404_is_not_found() {
    let fake = FakeDoco::start().await;
    let c = plain(&fake);
    let id = submit(&c, "a.pdf").await;
    fake.with_job(&id, |j| j.result_status = Some(410));
    assert_eq!(c.result(&id).await.unwrap_err(), DocoError::Gone);
    assert_eq!(c.result("ghost").await.unwrap_err(), DocoError::NotFound);
}

#[tokio::test]
async fn e2e_0127_018_a_result_over_the_limit_is_refused_with_the_limit_in_the_text() {
    let fake = FakeDoco::start().await;
    let c = client(&fake, "Authorization", "", 10);
    let id = submit(&c, "a.pdf").await;
    fake.with_job(&id, |j| j.markdown = "x".repeat(500));
    let e = c.result(&id).await.unwrap_err();
    assert_eq!(e, DocoError::TooLarge(10));
    assert!(e.to_string().contains("limit of 10"));
}

#[tokio::test]
async fn e2e_0127_019_the_artifact_files_count_against_the_same_limit() {
    let fake = FakeDoco::start().await;
    let c = client(&fake, "Authorization", "", 40);
    let id = submit(&c, "a.pdf").await;
    fake.with_job(&id, |j| {
        j.markdown = "# t\n".into();
        j.files.insert("images/p1.png".into(), vec![0u8; 500]);
    });
    assert_eq!(c.result(&id).await.unwrap_err(), DocoError::TooLarge(40));
}

#[test]
fn e2e_0127_020_a_conversion_round_trips_through_the_text_a_row_keeps() {
    let c = crate::docs::service::Conversion {
        markdown: "# t".into(),
        files: [("images/a.png".to_string(), vec![0u8, 255, 7])].into_iter().collect(),
        manifest: Some(serde_json::json!({"k": 1})),
    };
    assert_eq!(conversion_from_json(&conversion_to_json(&c)), Some(c));
    assert_eq!(conversion_from_json("not json"), None);
}

#[test]
fn e2e_0127_021_job_states_parse_and_classify() {
    assert_eq!(JobState::parse("Preview ready"), JobState::PreviewReady);
    assert!(JobState::parse("Partial").has_result());
    assert!(JobState::parse("Cancelled").is_failure());
    assert!(!JobState::parse("Mystery").has_result());
    assert_eq!(JobState::parse("Mystery").label(), "Mystery");
}
