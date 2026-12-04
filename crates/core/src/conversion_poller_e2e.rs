//! SPEC-0127 FR-3 to FR-7 tests: the doco converter end to end on the SPEC-0100
//! `Env` (real tools, a real volume) against the stand-in doco service, with the
//! poller driven one cycle at a time. No test sleeps for the poller; a cycle is a
//! call. `cargo test -p fsa-core --lib -- e2e_0127_` runs the whole spec.

use crate::conversion_poller::Poller;
use crate::docs::doco_testkit::FakeDoco;
use crate::search::derived_e2e::{ALICE, Env, Options, PROJ, args, tool_json};
use crate::settings::conversion_jobs::ConversionJob;
use crate::settings::{ConverterInput, Registry};
use base64::Engine as _;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::Arc;

pub(crate) struct D {
    pub env: Env,
    pub fake: FakeDoco,
    pub converter_id: String,
    pub poller: Poller,
}

pub(crate) fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

impl D {
    pub async fn new() -> D {
        Self::with(json!({})).await
    }

    pub async fn with(extra: Value) -> D {
        Self::build(extra, Options { search: false, ..Options::default() }).await
    }

    pub async fn build(extra: Value, opts: Options) -> D {
        let env = Env::new(opts).await;
        env.state.admin.set_master_key(Some([7u8; 32]));
        let fake = FakeDoco::start().await;
        let mut body = json!({"name": "Doco", "form": "doco", "url": fake.base});
        for (k, v) in extra.as_object().unwrap() {
            body[k] = v.clone();
        }
        let field = |k: &str| body.get(k).cloned();
        let input = ConverterInput {
            name: field("name"),
            form: field("form"),
            url: field("url"),
            auth_header: field("auth_header"),
            secret: field("secret"),
            mode: field("mode"),
            poll_interval_seconds: field("poll_interval_seconds"),
            max_poll_errors: field("max_poll_errors"),
            timeout_seconds: field("timeout_seconds"),
            max_input_bytes: field("max_input_bytes"),
            ..Default::default()
        };
        let reg = Registry::of(env.state.admin.as_ref(), 0).unwrap();
        let made = reg.create_converter(ALICE, input).await.unwrap();
        reg.set_default_converter(ALICE, &made.converter_id).await.unwrap();
        let poller = Poller::new(&env.state);
        D { env, fake, converter_id: made.converter_id, poller }
    }

    pub fn store(&self) -> crate::settings::SettingsStore {
        self.env.state.admin.settings().unwrap()
    }

    /// `fs.write_bytes` with the documentation flag.
    pub async fn put(&self, path: &str, text: &str, flag: bool) -> Result<Value, String> {
        let b64 = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
        let a = args(json!({"mount_id": PROJ, "path": path, "base64": b64, "overwrite": true,
            "trigger_documentation_service": flag}));
        tool_json(self.env.server(ALICE).fs_write_bytes(a).await)
    }

    pub async fn documentize(&self, path: &str) -> Result<Value, String> {
        let a = args(json!({"mount_id": PROJ, "path": path, "overwrite": true}));
        tool_json(self.env.server(ALICE).fs_documentize(a).await)
    }

    pub async fn cycle(&self) -> crate::conversion_poller::Cycle {
        self.poller.cycle(&self.env.state, true).await.unwrap()
    }

    pub async fn rows(&self) -> Vec<ConversionJob> {
        let mut all = self.store().conversion_status(PROJ, &[]).await.unwrap();
        all.sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.job_id.cmp(&b.job_id)));
        all
    }

    pub async fn row(&self, path: &str) -> ConversionJob {
        self.store().conversion_status(PROJ, &[path.to_string()]).await.unwrap().remove(0)
    }

    pub async fn text(&self, path: &str) -> Option<String> {
        let c = self.env.state.stores.client(PROJ).await.unwrap();
        c.read_bytes(path).await.ok().map(|b| String::from_utf8(b).unwrap())
    }

    /// Marks the one job of the fake Completed and runs a cycle.
    pub async fn complete(&self, n: usize) {
        let id = self.fake.ids()[n].clone();
        self.fake.set_state(&id, "Completed", None);
        self.cycle().await;
    }
}

#[tokio::test]
async fn e2e_0127_070_an_upload_with_the_flag_is_accepted_and_tracked_not_converted() {
    let d = D::new().await;
    let out = d.put("/a.pdf", "one", true).await.unwrap();
    let doc = &out["documentation"];
    assert_eq!(doc["status"], "converting", "{out}");
    let job_id = doc["job_id"].as_str().unwrap();
    assert!(job_id.starts_with("cj-"));
    assert_eq!(doc["service_job_id"], d.fake.ids()[0]);
    assert!(d.text("/a.md").await.is_none());
    let row = d.row("/a.pdf").await;
    assert_eq!((row.job_id.as_str(), row.state.as_str()), (job_id, "pending"));
    assert_eq!(row.source_sha256, sha(b"one"));
    assert_eq!(row.converter_id, d.converter_id);
    assert_eq!(d.fake.count("POST /jobs"), 1);
    assert_eq!(d.fake.inner().waits, vec![None]);
}

#[tokio::test]
async fn e2e_0127_071_documentize_answers_a_tracked_job() {
    let d = D::new().await;
    d.put("/a.pdf", "one", false).await.unwrap();
    let out = d.documentize("/a.pdf").await.unwrap();
    assert_eq!(out["status"], "converting");
    assert_eq!(out["path"], "/a.pdf");
    assert!(out.get("md_path").is_none());
    assert_eq!(d.rows().await.len(), 1);
}

#[tokio::test]
async fn e2e_0127_072_a_completed_job_writes_the_companion_once_through_the_engine() {
    let d = D::new().await;
    d.put("/a.pdf", "one", true).await.unwrap();
    assert_eq!(d.cycle().await.pending, 1);
    assert!(d.text("/a.md").await.is_none());
    d.complete(0).await;
    assert!(d.text("/a.md").await.unwrap().starts_with("# Converted a.pdf"));
    let row = d.row("/a.pdf").await;
    assert_eq!(row.state, "done");
    assert!(!row.has_result && row.finished_at.is_some());
    assert_eq!(d.fake.count("GET /jobs/job0001/result"), 1);
    // The origin is recorded as for any conversion.
    let c = d.env.state.stores.client(PROJ).await.unwrap();
    let origin = c.trash.as_ref().unwrap().companion_origin("/a.md").await.unwrap().unwrap();
    assert_eq!((origin.source_path.as_str(), origin.source_sha), ("/a.pdf", sha(b"one")));
    // Nothing is left to poll.
    let before = d.fake.count("");
    assert_eq!(d.cycle().await.pending, 0);
    assert_eq!(d.fake.count(""), before);
}

#[tokio::test]
async fn e2e_0127_073_the_images_of_the_result_are_kept_as_artifacts() {
    let d = D::new().await;
    d.put("/a.pdf", "one", true).await.unwrap();
    d.complete(0).await;
    let out = tool_json(
        d.env.server(ALICE).fs_list_images(args(json!({"mount_id": PROJ, "path": "/a.pdf"}))).await,
    )
    .unwrap();
    assert_eq!(out["images"].as_array().unwrap().len(), 1, "{out}");
}

#[tokio::test]
async fn e2e_0127_074_a_partial_job_is_written_like_a_completed_one() {
    let d = D::new().await;
    d.put("/a.pdf", "one", true).await.unwrap();
    let id = d.fake.ids()[0].clone();
    d.fake.set_state(&id, "Partial", None);
    d.cycle().await;
    assert_eq!(d.row("/a.pdf").await.state, "done");
    assert!(d.text("/a.md").await.is_some());
}

#[tokio::test]
async fn e2e_0127_075_a_running_or_preview_job_stays_pending_and_its_state_is_noted() {
    let d = D::new().await;
    d.put("/a.pdf", "one", true).await.unwrap();
    let id = d.fake.ids()[0].clone();
    for state in ["Running", "Preview ready"] {
        d.fake.set_state(&id, state, None);
        d.cycle().await;
        let row = d.row("/a.pdf").await;
        assert_eq!((row.state.as_str(), row.doco_state.as_deref()), ("pending", Some(state)));
    }
    assert_eq!(d.fake.count("GET /jobs/job0001/result"), 0);
}

#[tokio::test]
async fn e2e_0127_076_a_failed_or_cancelled_job_fails_the_row_with_the_reason() {
    let d = D::new().await;
    d.put("/a.pdf", "one", true).await.unwrap();
    d.put("/b.pdf", "two", true).await.unwrap();
    let ids = d.fake.ids();
    d.fake.set_state(&ids[0], "Failed", Some("corrupt pdf"));
    d.fake.set_state(&ids[1], "Cancelled", None);
    d.cycle().await;
    // The list holds no reason: the poller asked for the job itself.
    assert_eq!(d.fake.count("GET /jobs/job0001"), 1);
    let a = d.row("/a.pdf").await;
    assert_eq!((a.state.as_str(), a.error.as_deref()), ("failed", Some("corrupt pdf")));
    let b = d.row("/b.pdf").await;
    assert_eq!((b.state.as_str(), b.error.as_deref()), ("failed", Some("Cancelled")));
    assert!(d.text("/a.md").await.is_none());
    assert_eq!(d.fake.count("GET /jobs/job0001/result"), 0);
}

#[tokio::test]
async fn e2e_0127_077_one_list_walk_serves_every_tracked_job() {
    let d = D::new().await;
    for i in 0..3 {
        d.put(&format!("/f{i}.pdf"), &format!("t{i}"), true).await.unwrap();
    }
    d.cycle().await;
    assert_eq!(d.fake.count("GET /jobs marker"), 1);
    assert_eq!(d.fake.count("GET /jobs/job"), 0);
}

#[tokio::test]
async fn e2e_0127_078_a_job_the_walk_misses_is_read_by_one_status_call() {
    let d = D::new().await;
    d.put("/a.pdf", "one", true).await.unwrap();
    let id = d.fake.ids()[0].clone();
    d.fake.inner().hide_from_list.push(id.clone());
    d.fake.set_state(&id, "Completed", None);
    d.cycle().await;
    // The status, the result and the one artifact file; the list was walked once.
    assert_eq!(d.fake.count(&format!("GET /jobs/{id}")), 3);
    assert_eq!(d.fake.count(&format!("GET /jobs/{id}/result")), 1);
    assert_eq!(d.row("/a.pdf").await.state, "done");
}

#[tokio::test]
async fn e2e_0127_079_a_job_doco_no_longer_knows_fails_as_not_found() {
    let d = D::new().await;
    d.put("/a.pdf", "one", true).await.unwrap();
    let id = d.fake.ids()[0].clone();
    d.fake.inner().hide_from_list.push(id.clone());
    d.fake.inner().jobs.clear();
    d.cycle().await;
    let row = d.row("/a.pdf").await;
    assert_eq!((row.state.as_str(), row.error.as_deref()), ("failed", Some("job not found")));
}

#[tokio::test]
async fn e2e_0127_080_poll_errors_fail_the_row_only_above_the_limit_and_a_good_poll_resets() {
    let d = D::with(json!({"max_poll_errors": 3})).await;
    d.put("/a.pdf", "one", true).await.unwrap();
    d.fake.inner().fail_all = Some(503);
    for expected in [1, 2] {
        d.cycle().await;
        let row = d.row("/a.pdf").await;
        assert_eq!((row.state.as_str(), row.errors), ("pending", expected));
    }
    d.fake.inner().fail_all = None;
    d.cycle().await;
    assert_eq!(d.row("/a.pdf").await.errors, 0);
    d.fake.inner().fail_all = Some(503);
    for _ in 0..3 {
        d.cycle().await;
    }
    let row = d.row("/a.pdf").await;
    assert_eq!(row.state, "failed");
    assert!(row.error.unwrap().contains("unreachable after 3 polls"));
}

#[tokio::test]
async fn e2e_0127_081_an_unreachable_service_counts_errors_without_leaking_the_token() {
    let d = D::with(json!({"max_poll_errors": 2, "secret": "tok-XYZ"})).await;
    d.put("/a.pdf", "one", true).await.unwrap();
    d.fake.stop();
    // The port is closed once the server task is gone.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    d.cycle().await;
    d.cycle().await;
    let row = d.row("/a.pdf").await;
    assert_eq!(row.state, "failed");
    let text = row.error.unwrap();
    assert!(text.contains("connection refused") && !text.contains("tok-XYZ"), "{text}");
}

#[tokio::test]
async fn e2e_0127_082_a_purged_result_410_fails_the_row_with_the_reason() {
    let d = D::new().await;
    d.put("/a.pdf", "one", true).await.unwrap();
    let id = d.fake.ids()[0].clone();
    d.fake.with_job(&id, |j| j.result_status = Some(410));
    d.complete(0).await;
    let row = d.row("/a.pdf").await;
    assert_eq!(row.state, "failed");
    assert_eq!(row.error.as_deref(), Some("the result was purged by the service"));
    assert_eq!(d.fake.count("GET /jobs/job0001/result"), 1);
}

#[tokio::test]
async fn e2e_0127_083_a_result_404_fails_the_row_as_not_found() {
    let d = D::new().await;
    d.put("/a.pdf", "one", true).await.unwrap();
    let id = d.fake.ids()[0].clone();
    d.fake.with_job(&id, |j| j.result_status = Some(404));
    d.complete(0).await;
    let row = d.row("/a.pdf").await;
    assert_eq!((row.state.as_str(), row.error.as_deref()), ("failed", Some("job not found")));
}

#[tokio::test]
async fn e2e_0127_084_a_source_changed_before_the_result_supersedes_without_fetching_it() {
    let d = D::new().await;
    d.put("/a.pdf", "one", true).await.unwrap();
    d.put("/a.pdf", "two", false).await.unwrap();
    d.complete(0).await;
    let row = d.row("/a.pdf").await;
    assert_eq!(row.state, "superseded");
    assert_eq!(d.fake.count("GET /jobs/job0001/result"), 0);
    assert!(d.text("/a.md").await.is_none());
}

#[tokio::test]
async fn e2e_0127_085_a_source_deleted_before_the_result_supersedes() {
    let d = D::new().await;
    d.put("/a.pdf", "one", true).await.unwrap();
    let del = args(json!({"mount_id": PROJ, "path": "/a.pdf"}));
    tool_json(d.env.server(ALICE).fs_delete(del).await).unwrap();
    d.complete(0).await;
    assert_eq!(d.row("/a.pdf").await.state, "superseded");
    assert_eq!(d.fake.count("GET /jobs/job0001/result"), 0);
}

#[tokio::test]
async fn e2e_0127_086_a_newer_submission_of_the_file_supersedes_the_older_row() {
    let d = D::new().await;
    let first = d.put("/a.pdf", "one", true).await.unwrap();
    d.put("/a.pdf", "two", true).await.unwrap();
    let first = first["documentation"]["job_id"].as_str().unwrap().to_string();
    assert_eq!(d.store().conversion_job(&first).await.unwrap().unwrap().state, "superseded");
    assert_eq!(d.row("/a.pdf").await.state, "pending");
    d.fake.set_state("job0001", "Completed", None);
    d.fake.set_state("job0002", "Completed", None);
    d.cycle().await;
    assert_eq!(d.fake.count("GET /jobs/job0001/result"), 0);
    assert_eq!(d.fake.count("GET /jobs/job0002/result"), 1);
    assert!(d.text("/a.md").await.unwrap().contains("Converted a.pdf"));
}

#[tokio::test]
async fn e2e_0127_087_a_manual_companion_is_never_overwritten() {
    let d = D::new().await;
    d.put("/a.pdf", "one", true).await.unwrap();
    // The administrator writes the companion by hand while doco works.
    d.put("/a.md", "my own notes", false).await.unwrap();
    d.complete(0).await;
    let row = d.row("/a.pdf").await;
    assert_eq!(row.state, "failed");
    assert!(row.error.unwrap().contains("was not made by conversion"));
    assert_eq!(d.text("/a.md").await.as_deref(), Some("my own notes"));
}

#[tokio::test]
async fn e2e_0127_088_a_companion_a_conversion_made_is_replaced_by_the_new_result() {
    let d = D::new().await;
    d.put("/a.pdf", "one", true).await.unwrap();
    d.complete(0).await;
    let first = d.text("/a.md").await.unwrap();
    d.put("/a.pdf", "two", true).await.unwrap();
    d.fake.with_job("job0002", |j| j.markdown = "# Second\n".into());
    d.complete(1).await;
    assert_ne!(d.text("/a.md").await.unwrap(), first);
    assert_eq!(d.text("/a.md").await.as_deref(), Some("# Second\n"));
    assert_eq!(d.row("/a.pdf").await.state, "done");
}

#[tokio::test]
async fn e2e_0127_089_a_failed_write_is_retried_from_the_kept_result_without_a_second_call() {
    let d = D::new().await;
    d.put("/a.pdf", "one", true).await.unwrap();
    // A project quota too small for the companion makes the write fail.
    d.env.state.admin.set_quota(PROJ, Some(1)).await.unwrap();
    d.complete(0).await;
    let row = d.row("/a.pdf").await;
    assert_eq!(row.state, "pending", "{row:?}");
    assert!(row.has_result && row.errors >= 1);
    assert_eq!(d.fake.count("GET /jobs/job0001/result"), 1);
    d.env.state.admin.set_quota(PROJ, None).await.unwrap();
    d.cycle().await;
    assert_eq!(d.row("/a.pdf").await.state, "done");
    assert!(d.text("/a.md").await.is_some());
    assert_eq!(d.fake.count("GET /jobs/job0001/result"), 1, "exactly one result call");
}

#[tokio::test]
async fn e2e_0127_090_two_servers_never_both_fetch_the_result() {
    let d = D::new().await;
    d.put("/a.pdf", "one", true).await.unwrap();
    d.fake.set_state("job0001", "Completed", None);
    let other = Arc::new(Poller::new(&d.env.state));
    let (a, b) = tokio::join!(d.poller.cycle(&d.env.state, true), other.cycle(&d.env.state, true));
    a.unwrap();
    b.unwrap();
    assert_eq!(d.fake.count("GET /jobs/job0001/result"), 1);
    assert_eq!(d.row("/a.pdf").await.state, "done");
}

#[tokio::test]
async fn e2e_0127_091_a_row_claimed_by_a_live_server_is_left_alone() {
    let d = D::new().await;
    d.put("/a.pdf", "one", true).await.unwrap();
    let job = d.row("/a.pdf").await;
    let past = "2000-01-01T00:00:00Z";
    assert!(d.store().claim_conversion_job(&job.job_id, "another-server", past).await.unwrap());
    d.complete(0).await;
    assert_eq!(d.fake.count("GET /jobs/job0001/result"), 0);
    assert_eq!(d.row("/a.pdf").await.state, "pending");
}

#[tokio::test]
async fn e2e_0127_092_a_deleted_converter_fails_its_rows_as_removed() {
    let d = D::new().await;
    d.put("/a.pdf", "one", true).await.unwrap();
    let reg = Registry::of(d.env.state.admin.as_ref(), 0).unwrap();
    reg.clear_default_converter(ALICE).await.unwrap();
    reg.delete_converter(ALICE, &d.converter_id).await.unwrap();
    d.cycle().await;
    let row = d.row("/a.pdf").await;
    assert_eq!((row.state.as_str(), row.error.as_deref()), ("failed", Some("converter removed")));
}

#[tokio::test]
async fn e2e_0127_093_a_converter_whose_kind_changed_fails_its_rows_as_removed() {
    let d = D::new().await;
    d.put("/a.pdf", "one", true).await.unwrap();
    let q =
        crate::storage::rel::Query::new("UPDATE converter SET form='http' WHERE converter_id=?1")
            .bind(&d.converter_id);
    d.env.state.admin.settings().unwrap().raw_execute(&q).await.unwrap();
    d.cycle().await;
    assert_eq!(d.row("/a.pdf").await.error.as_deref(), Some("converter removed"));
}

#[tokio::test]
async fn e2e_0127_094_the_poller_does_nothing_while_no_row_is_pending() {
    let d = D::new().await;
    let c = d.cycle().await;
    assert_eq!((c.pending, d.fake.count("")), (0, 0));
    d.put("/a.pdf", "one", false).await.unwrap();
    d.cycle().await;
    assert_eq!(d.fake.count(""), 0);
}

#[tokio::test]
async fn e2e_0127_095_a_fresh_poller_resumes_the_rows_a_restart_left() {
    let d = D::new().await;
    d.put("/a.pdf", "one", true).await.unwrap();
    d.fake.set_state("job0001", "Completed", None);
    // The server restarts: a new poller over the same rows.
    let reborn = Poller::new(&d.env.state);
    reborn.cycle(&d.env.state, true).await.unwrap();
    assert_eq!(d.row("/a.pdf").await.state, "done");
}

#[tokio::test]
async fn e2e_0127_096_the_token_header_goes_on_every_call_of_the_poller() {
    let d = D::with(json!({"auth_header": "X-Doco-Key", "secret": "tok-9"})).await;
    d.fake.inner().require_token = Some(("x-doco-key".into(), "tok-9".into()));
    d.put("/a.pdf", "one", true).await.unwrap();
    d.complete(0).await;
    assert_eq!(d.row("/a.pdf").await.state, "done");
    let seen = d.fake.inner().tokens_seen.clone();
    assert!(seen.len() >= 4 && seen.iter().all(|t| t.as_deref() == Some("tok-9")));
}

#[tokio::test]
async fn e2e_0127_097_an_oversized_result_fails_the_row_with_the_limit() {
    let d = D::with(json!({"max_input_bytes": 4096})).await;
    d.put("/a.pdf", "one", true).await.unwrap();
    d.fake.with_job("job0001", |j| j.markdown = "x".repeat(100_000));
    d.complete(0).await;
    let row = d.row("/a.pdf").await;
    assert_eq!(row.state, "failed");
    assert!(row.error.unwrap().contains("limit of 4096"));
}

#[tokio::test]
async fn e2e_0127_098_a_project_removed_meanwhile_supersedes_the_row() {
    let d = D::new().await;
    d.put("/a.pdf", "one", true).await.unwrap();
    d.env.state.admin.delete_project(PROJ).await.unwrap();
    d.complete(0).await;
    assert_eq!(d.row_any().await.state, "superseded");
}

impl D {
    async fn row_any(&self) -> ConversionJob {
        self.store().conversion_job(&self.rows_all().await[0].job_id).await.unwrap().unwrap()
    }

    async fn rows_all(&self) -> Vec<ConversionJob> {
        self.store().conversion_status(PROJ, &["/a.pdf".into()]).await.unwrap()
    }
}

// ── the sync mode and the unchanged forms ───────────────────────────────────

#[tokio::test]
async fn e2e_0127_100_a_sync_converter_writes_the_companion_in_the_call() {
    let d = D::with(json!({"mode": "sync"})).await;
    d.fake.inner().finish_on_wait = true;
    d.put("/a.pdf", "one", false).await.unwrap();
    let out = d.documentize("/a.pdf").await.unwrap();
    assert_eq!(out["md_path"], "/a.md", "{out}");
    assert!(d.text("/a.md").await.unwrap().starts_with("# Converted a.pdf"));
    assert!(d.rows().await.is_empty());
    assert_eq!(d.fake.inner().waits, vec![Some("60".to_string())]);
    assert_eq!(d.fake.count("GET /jobs/job0001/result"), 1);
}

#[tokio::test]
async fn e2e_0127_101_the_flag_of_an_upload_converts_in_the_call_with_a_sync_converter() {
    let d = D::with(json!({"mode": "sync"})).await;
    d.fake.inner().finish_on_wait = true;
    let out = d.put("/a.pdf", "one", true).await.unwrap();
    assert_eq!(out["documentation"]["md_path"], "/a.md", "{out}");
    assert!(out["documentation"].get("status").is_none());
}

#[tokio::test]
async fn e2e_0127_102_a_sync_conversion_that_fails_reports_the_reason_in_the_call() {
    let d = D::with(json!({"mode": "sync"})).await;
    d.put("/a.pdf", "one", false).await.unwrap();
    let fake_inner = d.fake.inner.clone();
    let waiter = tokio::spawn({
        let fake_inner = fake_inner.clone();
        async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                let mut g = fake_inner.lock().unwrap();
                if let Some(j) = g.jobs.first_mut() {
                    j.state = "Failed".into();
                    j.reason = Some("corrupt pdf".into());
                    return;
                }
            }
        }
    });
    let e = d.documentize("/a.pdf").await.unwrap_err();
    waiter.await.unwrap();
    assert!(e.contains("corrupt pdf") && e.contains("failed"), "{e}");
    assert!(d.text("/a.md").await.is_none());
}

// ── the rebuild paths follow the deferral ───────────────────────────────────

async fn until<F, Fut>(what: &str, f: F)
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..200 {
        if f().await {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for: {what}");
}

#[tokio::test]
async fn e2e_0127_105_recalculate_conversion_hands_the_document_to_doco() {
    let d = D::build(json!({}), Options { search: true, delay: 0, ..Options::default() }).await;
    d.put("/a.pdf", "one", false).await.unwrap();
    d.documentize("/a.pdf").await.unwrap();
    d.complete(0).await;
    assert_eq!(d.row("/a.pdf").await.state, "done");
    let a = args(json!({"mount_id": PROJ, "path": "/a.pdf", "kind": "conversion"}));
    tool_json(d.env.server(ALICE).fs_recalculate(a).await).unwrap();
    // A manual recalculation converts even an unchanged source: a new row.
    until("a second conversion row", || async { d.fake.ids().len() == 2 }).await;
    let rows = d.store().pending_conversion_jobs().await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].doco_job_id, d.fake.ids()[1]);
}

#[tokio::test]
async fn e2e_0127_106_a_changed_converted_source_is_resubmitted_by_the_scheduler() {
    let d = D::build(json!({}), Options { search: true, delay: 0, ..Options::default() }).await;
    d.put("/a.pdf", "one", false).await.unwrap();
    d.documentize("/a.pdf").await.unwrap();
    d.complete(0).await;
    d.put("/a.pdf", "two", false).await.unwrap();
    until("the rebuild submission", || async { d.fake.ids().len() == 2 }).await;
    until("the new row", || async {
        d.store()
            .pending_conversion_jobs()
            .await
            .unwrap()
            .iter()
            .any(|r| r.source_sha256 == sha(b"two"))
    })
    .await;
    d.complete(1).await;
    assert_eq!(d.row("/a.pdf").await.state, "done");
    assert_eq!(d.fake.count("GET /jobs/job0002/result"), 1);
}

#[tokio::test]
async fn e2e_0127_107_an_ineligible_extension_is_refused_before_any_doco_call() {
    let d = D::new().await;
    d.put("/notes.txt", "hello", false).await.unwrap();
    let e = d.documentize("/notes.txt").await.unwrap_err();
    assert!(e.contains("cannot be documented"), "{e}");
    assert_eq!(d.fake.count(""), 0);
}

#[tokio::test]
async fn e2e_0127_108_a_document_over_the_converter_limit_is_refused_before_any_doco_call() {
    let d = D::with(json!({"max_input_bytes": 4})).await;
    d.put("/a.pdf", "much more than four bytes", false).await.unwrap();
    let e = d.documentize("/a.pdf").await.unwrap_err();
    assert!(e.contains("max_input_bytes limit of 4"), "{e}");
    assert_eq!(d.fake.count(""), 0);
}

#[tokio::test]
async fn e2e_0127_109_a_service_that_refuses_the_enqueue_reports_and_tracks_nothing() {
    let d = D::new().await;
    d.put("/a.pdf", "one", false).await.unwrap();
    d.fake.inner().post_status = Some((503, "busy".into()));
    let e = d.documentize("/a.pdf").await.unwrap_err();
    assert!(e.contains("HTTP 503"), "{e}");
    assert!(d.rows().await.is_empty());
}

#[tokio::test]
async fn e2e_0127_110_an_upload_whose_enqueue_fails_keeps_the_source_and_reports_the_error() {
    let d = D::new().await;
    d.fake.inner().post_status = Some((503, "busy".into()));
    let out = d.put("/a.pdf", "one", true).await.unwrap();
    assert_eq!(out["documentation"]["error"]["code"], "ERR_INTERNAL_ERROR");
    assert!(d.text("/a.pdf").await.is_some());
    assert!(d.rows().await.is_empty());
}

// ── PostgreSQL (MCPFS_TEST_PG_DSN) ──────────────────────────────────────────

#[cfg(feature = "postgres")]
fn pg_wanted() -> bool {
    std::env::var("MCPFS_TEST_PG_DSN").is_ok_and(|v| !v.trim().is_empty())
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn e2e_0127_150_pg_a_doco_converter_keeps_its_fields_on_postgresql() {
    if !pg_wanted() {
        return;
    }
    let opts = Options { search: false, pg: true, ..Options::default() };
    let d =
        D::build(json!({"mode": "sync", "poll_interval_seconds": 7, "max_poll_errors": 4}), opts)
            .await;
    let reg = Registry::of(d.env.state.admin.as_ref(), 0).unwrap();
    let page = reg.list_converters(&None).await.unwrap();
    let c = &page.items[0];
    assert_eq!(
        (c.mode.as_deref(), c.poll_interval_seconds, c.max_poll_errors),
        (Some("sync"), Some(7), Some(4))
    );
    let upd = ConverterInput { mode: Some(json!("async")), ..Default::default() };
    let u = reg.update_converter(ALICE, &c.converter_id, upd).await.unwrap();
    assert_eq!(u.mode.as_deref(), Some("async"));
    d.env.drop_schema().await;
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn e2e_0127_151_pg_the_poller_writes_the_companion_once_on_postgresql() {
    if !pg_wanted() {
        return;
    }
    let opts = Options { search: false, pg: true, ..Options::default() };
    let d = D::build(json!({}), opts).await;
    d.put("/a.pdf", "one", true).await.unwrap();
    assert_eq!(d.row("/a.pdf").await.state, "pending");
    let (a, b) = {
        let other = Poller::new(&d.env.state);
        d.fake.set_state("job0001", "Completed", None);
        tokio::join!(d.poller.cycle(&d.env.state, true), other.cycle(&d.env.state, true))
    };
    a.unwrap();
    b.unwrap();
    assert_eq!(d.row("/a.pdf").await.state, "done");
    assert_eq!(d.fake.count("GET /jobs/job0001/result"), 1);
    assert!(d.text("/a.md").await.is_some());
    let mid = d.fake.ids().len();
    assert_eq!(mid, 1);
    d.env.drop_schema().await;
}

// ── live tests against a real doco (FSA_TEST_DOCO_URL) ──────────────────────
//
// `FSA_TEST_DOCO_URL=http://127.0.0.1:5003/api/v1 cargo test -p fsa-core --lib -- e2e_0127_16`
// They return at once when the variable is not set. A doco that misbehaves is
// reported, never worked around, and doco itself is never changed.

fn live_url() -> Option<String> {
    std::env::var("FSA_TEST_DOCO_URL").ok().filter(|v| !v.trim().is_empty())
}

/// A one page PDF with the text "Hello doco", xref offsets computed.
fn tiny_pdf() -> Vec<u8> {
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Contents 4 0 R \
         /Resources << /Font << /F1 5 0 R >> >> >>"
            .to_string(),
        {
            let stream = "BT /F1 24 Tf 20 100 Td (Hello doco) Tj ET";
            format!("<< /Length {} >>\nstream\n{stream}\nendstream", stream.len())
        },
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.extend(format!("{} 0 obj\n{body}\nendobj\n", i + 1).bytes());
    }
    let xref = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).bytes());
    for o in offsets {
        out.extend(format!("{o:010} 00000 n \n").bytes());
    }
    out.extend(
        format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1)
            .bytes(),
    );
    out
}

impl D {
    async fn live(url: String, extra: Value) -> D {
        let mut extra = extra;
        extra["url"] = json!(url);
        D::build(extra, Options { search: false, ..Options::default() }).await
    }

    async fn put_bytes(&self, path: &str, bytes: &[u8], flag: bool) -> Value {
        let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
        let a = args(json!({"mount_id": PROJ, "path": path, "base64": b64, "overwrite": true,
            "trigger_documentation_service": flag}));
        tool_json(self.env.server(ALICE).fs_write_bytes(a).await).unwrap()
    }

    /// Runs poller cycles until the row of `path` leaves `pending`, at most 120 s.
    async fn until_settled(&self, path: &str) -> ConversionJob {
        for _ in 0..240 {
            self.cycle().await;
            let row = self.row(path).await;
            if row.state != "pending" {
                return row;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        panic!("the live conversion of {path} never ended: {:?}", self.row(path).await);
    }
}

#[tokio::test]
async fn e2e_0127_160_live_an_async_pdf_is_converted_and_its_companion_written() {
    let Some(url) = live_url() else { return };
    let d = D::live(url, json!({})).await;
    let out = d.put_bytes("/hello.pdf", &tiny_pdf(), true).await;
    assert_eq!(out["documentation"]["status"], "converting", "{out}");
    let row = d.until_settled("/hello.pdf").await;
    assert_eq!(row.state, "done", "{row:?}");
    let md = d.text("/hello.md").await.expect("the companion");
    assert!(md.to_lowercase().contains("hello doco"), "{md}");
}

#[tokio::test]
async fn e2e_0127_161_live_a_sync_pdf_is_converted_in_the_call() {
    let Some(url) = live_url() else { return };
    let d = D::live(url, json!({"mode": "sync", "poll_interval_seconds": 1})).await;
    d.put_bytes("/hello.pdf", &tiny_pdf(), false).await;
    let out = d.documentize("/hello.pdf").await.unwrap();
    assert_eq!(out["md_path"], "/hello.md", "{out}");
    assert!(d.text("/hello.md").await.unwrap().to_lowercase().contains("hello doco"));
    assert!(d.rows().await.is_empty());
}

#[tokio::test]
async fn e2e_0127_162_live_a_corrupt_pdf_ends_failed_with_a_reason() {
    let Some(url) = live_url() else { return };
    let d = D::live(url, json!({})).await;
    // A real header, so doco accepts the job (a file that is no PDF at all is a 400).
    d.put_bytes("/broken.pdf", b"%PDF-1.4\n garbage, no objects, no xref\n", true).await;
    let row = d.until_settled("/broken.pdf").await;
    assert_eq!(row.state, "failed", "{row:?}");
    assert!(!row.error.clone().unwrap_or_default().is_empty(), "{row:?}");
    assert!(d.text("/broken.md").await.is_none());
}

#[tokio::test]
async fn e2e_0127_163_an_unreachable_port_refuses_the_enqueue_and_fails_a_tracked_row() {
    let dead = FakeDoco::dead_base().await;
    let d = D::live(dead.clone(), json!({"max_poll_errors": 2})).await;
    d.put("/a.pdf", "one", false).await.unwrap();
    let e = d.documentize("/a.pdf").await.unwrap_err();
    assert!(e.contains("connection refused"), "{e}");
    // A row tracked while the service was up, then lost: two failed polls end it.
    let store = d.store();
    let at = crate::settings::conversion_jobs::now();
    let job = ConversionJob {
        job_id: "cj-lost".into(),
        project_id: PROJ.into(),
        path: "/a.pdf".into(),
        source_sha256: sha(b"one"),
        converter_id: d.converter_id.clone(),
        doco_job_id: "gone".into(),
        state: "pending".into(),
        doco_state: None,
        attempts: 0,
        errors: 0,
        error: None,
        created_at: at.clone(),
        updated_at: at,
        finished_at: None,
        has_result: false,
        claimed_by: None,
        claimed_at: None,
    };
    store.insert_conversion_job(&job).await.unwrap();
    d.cycle().await;
    d.cycle().await;
    let row = d.row("/a.pdf").await;
    assert_eq!(row.state, "failed");
    assert!(row.error.unwrap().contains("connection refused"));
}

#[tokio::test]
async fn e2e_0127_111_a_result_that_keeps_failing_ends_the_row_after_the_poll_error_limit() {
    let d = D::with(json!({"max_poll_errors": 3})).await;
    d.put("/a.pdf", "one", true).await.unwrap();
    d.fake.with_job("job0001", |j| j.result_status = Some(500));
    d.fake.set_state("job0001", "Completed", None);
    for _ in 0..2 {
        d.cycle().await;
        assert_eq!(d.row("/a.pdf").await.state, "pending");
    }
    d.cycle().await;
    let row = d.row("/a.pdf").await;
    assert_eq!(row.state, "failed");
    assert!(row.error.unwrap().contains("could not be fetched"));
}
