//! SPEC-0127 FR-5 tests of the conversion tracker rows. Each scenario takes a
//! store, so the same checks run on SQLite and, with `MCPFS_TEST_PG_DSN`, on
//! PostgreSQL.

use super::SettingsStore;
use super::conversion_jobs::{ConversionJob, DONE, FAILED, PENDING, SUPERSEDED, now};
use crate::storage::admin::RelationalAdminStore;
use crate::storage::traits::AdminBackend;

async fn sqlite() -> SettingsStore {
    let admin = RelationalAdminStore::in_memory().await.unwrap();
    admin.settings().unwrap()
}

async fn file_store(path: &std::path::Path) -> RelationalAdminStore {
    let db = std::sync::Arc::new(crate::storage::rel::SqliteRelationalDb::open(path).unwrap());
    let admin = RelationalAdminStore::new(db);
    admin.connect().await.unwrap();
    admin
}

fn job(id: &str, project: &str, path: &str) -> ConversionJob {
    let at = now();
    ConversionJob {
        job_id: id.into(),
        project_id: project.into(),
        path: path.into(),
        source_sha256: "sha-1".into(),
        converter_id: "conv-1".into(),
        doco_job_id: format!("doco-{id}"),
        state: PENDING.into(),
        doco_state: Some("Queued".into()),
        attempts: 0,
        errors: 0,
        error: None,
        created_at: at.clone(),
        updated_at: at,
        finished_at: None,
        has_result: false,
        claimed_by: None,
        claimed_at: None,
    }
}

const FAR_PAST: &str = "2000-01-01T00:00:00Z";
const FAR_FUTURE: &str = "2999-01-01T00:00:00Z";

pub(crate) async fn insert_and_read(s: &SettingsStore) {
    s.insert_conversion_job(&job("j1", "p", "/a.pdf")).await.unwrap();
    let got = s.conversion_job("j1").await.unwrap().unwrap();
    assert_eq!(got.state, PENDING);
    assert_eq!(got.doco_job_id, "doco-j1");
    assert_eq!(got.doco_state.as_deref(), Some("Queued"));
    assert_eq!((got.attempts, got.errors), (0, 0));
    assert!(!got.has_result && got.claimed_by.is_none());
    assert!(s.conversion_job("nope").await.unwrap().is_none());
}

pub(crate) async fn a_second_submission_supersedes_the_first(s: &SettingsStore) {
    s.insert_conversion_job(&job("j1", "p", "/a.pdf")).await.unwrap();
    s.insert_conversion_job(&job("j2", "p", "/a.pdf")).await.unwrap();
    s.insert_conversion_job(&job("j3", "p", "/b.pdf")).await.unwrap();
    assert_eq!(s.conversion_job("j1").await.unwrap().unwrap().state, SUPERSEDED);
    assert_eq!(s.conversion_job("j2").await.unwrap().unwrap().state, PENDING);
    assert_eq!(s.conversion_job("j3").await.unwrap().unwrap().state, PENDING);
    assert_eq!(s.pending_conversion_count().await.unwrap(), 2);
}

pub(crate) async fn claim_is_exclusive_until_released_or_stale(s: &SettingsStore) {
    s.insert_conversion_job(&job("j1", "p", "/a.pdf")).await.unwrap();
    assert!(s.claim_conversion_job("j1", "one", FAR_PAST).await.unwrap());
    assert!(!s.claim_conversion_job("j1", "two", FAR_PAST).await.unwrap());
    // A claim older than the stale mark is taken over.
    assert!(s.claim_conversion_job("j1", "two", FAR_FUTURE).await.unwrap());
    assert_eq!(s.conversion_job("j1").await.unwrap().unwrap().claimed_by.as_deref(), Some("two"));
    s.release_conversion_job("j1").await.unwrap();
    assert!(s.claim_conversion_job("j1", "three", FAR_PAST).await.unwrap());
    assert_eq!(s.conversion_job("j1").await.unwrap().unwrap().attempts, 3);
}

pub(crate) async fn errors_count_and_a_good_poll_resets_them(s: &SettingsStore) {
    s.insert_conversion_job(&job("j1", "p", "/a.pdf")).await.unwrap();
    assert_eq!(s.note_poll_error("j1", "boom").await.unwrap(), 1);
    assert_eq!(s.note_poll_error("j1", "boom again").await.unwrap(), 2);
    assert_eq!(s.conversion_job("j1").await.unwrap().unwrap().error.as_deref(), Some("boom again"));
    s.note_doco_state("j1", "Running").await.unwrap();
    let j = s.conversion_job("j1").await.unwrap().unwrap();
    assert_eq!((j.errors, j.doco_state.as_deref()), (0, Some("Running")));
}

pub(crate) async fn a_row_ends_once_and_its_result_goes_with_it(s: &SettingsStore) {
    s.insert_conversion_job(&job("j1", "p", "/a.pdf")).await.unwrap();
    s.store_conversion_result("j1", "{\"markdown\":\"x\"}").await.unwrap();
    assert!(s.conversion_job("j1").await.unwrap().unwrap().has_result);
    assert_eq!(s.conversion_result("j1").await.unwrap().as_deref(), Some("{\"markdown\":\"x\"}"));
    assert!(s.finish_conversion_job("j1", DONE, None).await.unwrap());
    assert!(!s.finish_conversion_job("j1", FAILED, Some("late")).await.unwrap());
    let j = s.conversion_job("j1").await.unwrap().unwrap();
    assert_eq!((j.state.as_str(), j.error, j.has_result), (DONE, None, false));
    assert!(j.finished_at.is_some());
    assert_eq!(s.conversion_result("j1").await.unwrap(), None);
    assert_eq!(s.pending_conversion_count().await.unwrap(), 0);
}

pub(crate) async fn status_is_the_newest_row_per_path_and_project_scoped(s: &SettingsStore) {
    let mut old = job("j1", "p", "/a.pdf");
    old.created_at = "2026-01-01T00:00:00Z".into();
    s.insert_conversion_job(&old).await.unwrap();
    s.finish_conversion_job("j1", FAILED, Some("first")).await.unwrap();
    s.insert_conversion_job(&job("j2", "p", "/a.pdf")).await.unwrap();
    s.insert_conversion_job(&job("j3", "q", "/a.pdf")).await.unwrap();
    s.insert_conversion_job(&job("j4", "p", "/b.pdf")).await.unwrap();
    let one = s.conversion_status("p", &["/a.pdf".into()]).await.unwrap();
    assert_eq!(one.iter().map(|j| j.job_id.as_str()).collect::<Vec<_>>(), vec!["j2"]);
    let two = s.conversion_status("p", &["/a.pdf".into(), "/b.pdf".into(), "/c.pdf".into()]).await;
    assert_eq!(two.unwrap().len(), 2);
    let all = s.conversion_status("p", &[]).await.unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(s.conversion_status("q", &[]).await.unwrap()[0].job_id, "j3");
}

pub(crate) async fn supersede_and_purge(s: &SettingsStore) {
    s.insert_conversion_job(&job("j1", "p", "/a.pdf")).await.unwrap();
    assert_eq!(s.supersede_conversion_jobs("p", "/a.pdf").await.unwrap(), 1);
    assert_eq!(s.supersede_conversion_jobs("p", "/a.pdf").await.unwrap(), 0);
    assert_eq!(s.conversion_job("j1").await.unwrap().unwrap().state, SUPERSEDED);
    assert_eq!(s.purge_conversion_jobs(FAR_PAST).await.unwrap(), 0);
    assert_eq!(s.purge_conversion_jobs(FAR_FUTURE).await.unwrap(), 1);
    assert!(s.conversion_job("j1").await.unwrap().is_none());
}

pub(crate) async fn pending_rows_come_oldest_first(s: &SettingsStore) {
    let mut a = job("ja", "p", "/a.pdf");
    a.created_at = "2026-02-01T00:00:00Z".into();
    let mut b = job("jb", "p", "/b.pdf");
    b.created_at = "2026-01-01T00:00:00Z".into();
    s.insert_conversion_job(&a).await.unwrap();
    s.insert_conversion_job(&b).await.unwrap();
    let ids: Vec<String> =
        s.pending_conversion_jobs().await.unwrap().into_iter().map(|j| j.job_id).collect();
    assert_eq!(ids, vec!["jb", "ja"]);
}

#[tokio::test]
async fn e2e_0127_030_a_row_is_stored_and_read_back() {
    insert_and_read(&sqlite().await).await;
}

#[tokio::test]
async fn e2e_0127_031_a_newer_submission_of_the_same_file_supersedes_the_older() {
    a_second_submission_supersedes_the_first(&sqlite().await).await;
}

#[tokio::test]
async fn e2e_0127_032_a_claim_is_exclusive_until_released_or_stale() {
    claim_is_exclusive_until_released_or_stale(&sqlite().await).await;
}

#[tokio::test]
async fn e2e_0127_033_poll_errors_count_and_a_good_poll_resets_them() {
    errors_count_and_a_good_poll_resets_them(&sqlite().await).await;
}

#[tokio::test]
async fn e2e_0127_034_a_row_ends_once_and_its_kept_result_goes_with_it() {
    a_row_ends_once_and_its_result_goes_with_it(&sqlite().await).await;
}

#[tokio::test]
async fn e2e_0127_035_status_is_the_newest_row_per_path_scoped_to_the_project() {
    status_is_the_newest_row_per_path_and_project_scoped(&sqlite().await).await;
}

#[tokio::test]
async fn e2e_0127_036_supersede_and_purge_drop_the_right_rows() {
    supersede_and_purge(&sqlite().await).await;
}

#[tokio::test]
async fn e2e_0127_037_pending_rows_are_listed_oldest_first() {
    pending_rows_come_oldest_first(&sqlite().await).await;
}

#[tokio::test]
async fn e2e_0127_038_rows_survive_a_reopen_of_the_database_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("admin.db");
    {
        let admin = file_store(&path).await;
        admin.settings().unwrap().insert_conversion_job(&job("j1", "p", "/a.pdf")).await.unwrap();
    }
    let admin = file_store(&path).await;
    let s = admin.settings().unwrap();
    assert_eq!(s.conversion_job("j1").await.unwrap().unwrap().state, PENDING);
}
