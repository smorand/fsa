//! The background poller of the conversions a doco converter runs on its own
//! time (SPEC-0127 FR-6).
//!
//! One task per server. It sleeps while no `conversion_job` row is pending and
//! wakes when [`wake`] is called by a submission. Each cycle groups the pending
//! rows by converter, does ONE list walk per converter for every tracked id, and
//! acts on the state doco reports:
//!
//! * Completed or Partial: claim the row (so two servers never both fetch), call
//!   `/result` exactly once, keep the answer in the row, write the companion
//!   through the same engine as `fs.documentize`. A failed write is retried from
//!   the kept answer, never with a second `/result`.
//! * Failed or Cancelled: the row fails with doco's reason.
//! * A poll that fails counts one error on the row; above the converter limit of
//!   consecutive errors the row fails.
//!
//! The source is checked before the result is fetched and again by the engine
//! when it writes: a changed or deleted source supersedes the row, and a manual
//! companion is never overwritten.

use crate::core::fs_ops::{Rebuilt, rebuild_companion};
use crate::docs::doco::{
    DocoClient, DocoError, JobReport, conversion_from_json, conversion_to_json,
};
use crate::docs::service::{Conversion, DocService, resolve_extensions};
use crate::errors::Result;
use crate::search::derived::JobCause;
use crate::settings::conversion_jobs::{ConversionJob, DONE, FAILED, SUPERSEDED};
use crate::settings::converter::{Converter, FORM_DOCO};
use crate::settings::{SecretText, SettingsStore};
use crate::state::AppState;
use async_trait::async_trait;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

/// A claim older than this belongs to a server that died.
const CLAIM_STALE_SECS: i64 = 600;
/// Writes of one kept result before the row fails.
const MAX_WRITE_ATTEMPTS: i64 = 10;
/// Idle check for rows another server may have added.
const IDLE_RECHECK: Duration = Duration::from_secs(60);
/// Rows that ended longer ago than this are dropped.
const KEEP_FINISHED_DAYS: i64 = 30;

fn bell() -> &'static Arc<Notify> {
    static BELL: OnceLock<Arc<Notify>> = OnceLock::new();
    BELL.get_or_init(|| Arc::new(Notify::new()))
}

/// Tells the poller a row was added. A process wide bell: a wake meant for
/// another server of the same process (tests) only costs an empty cycle.
pub fn wake() {
    bell().notify_one();
}

/// The poller of one server.
pub struct Poller {
    state: Weak<AppState>,
    owner: String,
    last_poll: tokio::sync::Mutex<HashMap<String, Instant>>,
}

/// What a cycle saw, for the loop and the tests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Cycle {
    /// Rows still pending after the cycle.
    pub pending: usize,
    /// The shortest poll interval among the pending rows' converters.
    pub next_in: Option<Duration>,
}

/// Starts the loop for `state`. Called by `app.rs` once the state exists.
pub fn spawn(state: &Arc<AppState>) {
    let poller = Arc::new(Poller::new(state));
    tokio::spawn(async move { poller.run().await });
}

impl Poller {
    pub fn new(state: &Arc<AppState>) -> Self {
        Self {
            state: Arc::downgrade(state),
            owner: format!("poller-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]),
            last_poll: tokio::sync::Mutex::new(HashMap::new()),
        }
    }

    async fn run(&self) {
        loop {
            let Some(state) = self.state.upgrade() else { return };
            let sleep = match self.cycle(&state, false).await {
                Ok(c) if c.pending > 0 => c.next_in.unwrap_or(Duration::from_secs(5)),
                Ok(_) => {
                    self.purge_old(&state).await;
                    IDLE_RECHECK
                }
                Err(e) => {
                    tracing::warn!(error = %e, "conversion poller cycle failed");
                    Duration::from_secs(5)
                }
            };
            drop(state);
            tokio::select! {
                () = tokio::time::sleep(sleep) => {}
                () = bell().notified() => {}
            }
        }
    }

    async fn purge_old(&self, state: &Arc<AppState>) {
        let Some(store) = state.admin.settings() else { return };
        let before = (chrono::Utc::now() - chrono::Duration::days(KEEP_FINISHED_DAYS))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        if let Err(e) = store.purge_conversion_jobs(&before).await {
            tracing::warn!(error = %e, "conversion job purge failed");
        }
    }

    /// One pass over every pending row. `force` ignores each converter's
    /// interval (the tests and the first pass after a wake).
    pub async fn cycle(&self, state: &Arc<AppState>, force: bool) -> Result<Cycle> {
        let Some(store) = state.admin.settings() else { return Ok(Cycle::default()) };
        let rows = store.pending_conversion_jobs().await?;
        let mut by_converter: HashMap<String, Vec<ConversionJob>> = HashMap::new();
        for row in rows {
            by_converter.entry(row.converter_id.clone()).or_default().push(row);
        }
        let mut next_in: Option<Duration> = None;
        for (converter_id, rows) in by_converter {
            let found = crate::settings::converters::converter_with_secret(
                state.admin.as_ref(),
                &converter_id,
            )
            .await?;
            let Some((converter, secret)) = found.filter(|(c, _)| c.form == FORM_DOCO) else {
                for row in rows {
                    finish(&store, &row, FAILED, Some("converter removed")).await?;
                }
                continue;
            };
            let interval = Duration::from_secs(
                u64::try_from(converter.poll_interval_seconds.unwrap_or(5)).unwrap_or(5),
            );
            let due = {
                let last = self.last_poll.lock().await;
                last.get(&converter_id).is_none_or(|t| t.elapsed() >= interval)
            };
            if due || force {
                self.last_poll.lock().await.insert(converter_id.clone(), Instant::now());
                self.poll_converter(state, &store, &converter, secret.as_ref(), rows).await?;
            }
            next_in = Some(next_in.map_or(interval, |n| n.min(interval)));
        }
        let pending = store.pending_conversion_count().await?;
        Ok(Cycle { pending: usize::try_from(pending).unwrap_or(0), next_in })
    }

    async fn poll_converter(
        &self,
        state: &Arc<AppState>,
        store: &SettingsStore,
        converter: &Converter,
        secret: Option<&SecretText>,
        rows: Vec<ConversionJob>,
    ) -> Result<()> {
        let max_errors = converter.max_poll_errors.unwrap_or(20);
        let client = match crate::docs::resolve::doco_client(converter, secret) {
            Ok(c) => c,
            Err(e) => {
                for row in &rows {
                    self.poll_failed(store, row, &e.message, max_errors).await?;
                }
                return Ok(());
            }
        };
        // A row that already holds its result only waits for a write.
        let (waiting, tracked): (Vec<_>, Vec<_>) = rows.into_iter().partition(|r| r.has_result);
        for row in waiting {
            self.settle(state, store, &client, converter, &row, true).await?;
        }
        if tracked.is_empty() {
            return Ok(());
        }
        let ids: HashSet<String> = tracked.iter().map(|r| r.doco_job_id.clone()).collect();
        let oldest = tracked.iter().map(|r| r.created_at.as_str()).min();
        let mut found = match client.walk(&ids, oldest).await {
            Ok(f) => f,
            Err(e) => {
                let text = redacted(&e, secret);
                for row in &tracked {
                    self.poll_failed(store, row, &text, max_errors).await?;
                }
                return Ok(());
            }
        };
        for row in tracked {
            let report = match found.remove(&row.doco_job_id) {
                Some(r) => Ok(r),
                // Not on the walked pages: ask for the one job (FR-2).
                None => client.status(&row.doco_job_id).await,
            };
            match report {
                Ok(report) => {
                    self.act_on(state, store, &client, converter, &row, report).await?;
                }
                Err(e) => self.poll_failed(store, &row, &redacted(&e, secret), max_errors).await?,
            }
        }
        Ok(())
    }

    async fn poll_failed(
        &self,
        store: &SettingsStore,
        row: &ConversionJob,
        text: &str,
        max_errors: i64,
    ) -> Result<()> {
        let errors = store.note_poll_error(&row.job_id, text).await?;
        if errors >= max_errors {
            let why = format!("document service unreachable after {errors} polls: {text}");
            finish(store, row, FAILED, Some(&why)).await?;
        }
        Ok(())
    }

    async fn act_on(
        &self,
        state: &Arc<AppState>,
        store: &SettingsStore,
        client: &DocoClient,
        converter: &Converter,
        row: &ConversionJob,
        report: JobReport,
    ) -> Result<()> {
        store.note_doco_state(&row.job_id, &report.state.label()).await?;
        if report.state.is_failure() {
            // A list entry carries no reason: the one job is asked for it.
            let reason = match &report.reason {
                Some(r) => Some(r.clone()),
                None => client.status(&row.doco_job_id).await.ok().and_then(|r| r.reason),
            };
            let why = reason.unwrap_or_else(|| report.state.label());
            finish(store, row, FAILED, Some(&why)).await?;
        } else if report.state.has_result() {
            self.settle(state, store, client, converter, row, false).await?;
        }
        Ok(())
    }

    /// Claim, fetch the result once (unless kept already), write the companion.
    async fn settle(
        &self,
        state: &Arc<AppState>,
        store: &SettingsStore,
        client: &DocoClient,
        converter: &Converter,
        row: &ConversionJob,
        has_result: bool,
    ) -> Result<()> {
        let stale = (chrono::Utc::now() - chrono::Duration::seconds(CLAIM_STALE_SECS))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        if !store.claim_conversion_job(&row.job_id, &self.owner, &stale).await? {
            return Ok(());
        }
        let outcome = self.settle_claimed(state, store, client, converter, row, has_result).await;
        // A claim still held here means the work did not end the row.
        if let Err(e) = &outcome {
            tracing::warn!(job = %row.job_id, error = %e, "conversion settle failed");
        }
        store.release_conversion_job(&row.job_id).await?;
        outcome
    }

    async fn settle_claimed(
        &self,
        state: &Arc<AppState>,
        store: &SettingsStore,
        client: &DocoClient,
        converter: &Converter,
        row: &ConversionJob,
        has_result: bool,
    ) -> Result<()> {
        // The claim may have been taken after another server ended the row.
        let Some(fresh) = store.conversion_job(&row.job_id).await? else { return Ok(()) };
        if fresh.state != crate::settings::conversion_jobs::PENDING {
            return Ok(());
        }
        let Some(volume) = open_volume(state, &row.project_id).await else {
            finish(store, row, SUPERSEDED, Some("project removed")).await?;
            return Ok(());
        };
        if !source_is_current(&volume, row).await {
            finish(store, row, SUPERSEDED, Some("the source changed or was deleted")).await?;
            return Ok(());
        }
        let kept = if has_result || fresh.has_result {
            store.conversion_result(&row.job_id).await?
        } else {
            None
        };
        let conversion = match kept.as_deref().and_then(conversion_from_json) {
            Some(c) => c,
            None => match client.result(&row.doco_job_id).await {
                Ok(c) => {
                    store.store_conversion_result(&row.job_id, &conversion_to_json(&c)).await?;
                    c
                }
                Err(e @ (DocoError::NotFound | DocoError::Gone)) => {
                    finish(store, row, FAILED, Some(&e.to_string())).await?;
                    return Ok(());
                }
                Err(DocoError::TooLarge(cap)) => {
                    let why = DocoError::TooLarge(cap).to_string();
                    finish(store, row, FAILED, Some(&why)).await?;
                    return Ok(());
                }
                Err(e) => {
                    // The poll that found the job done reset the error run, so a result
                    // that keeps failing is bounded by the claims instead.
                    let max = converter.max_poll_errors.unwrap_or(20);
                    if row.attempts + 1 >= max {
                        let why = format!("the result could not be fetched: {e}");
                        finish(store, row, FAILED, Some(&why)).await?;
                        return Ok(());
                    }
                    return self.poll_failed(store, row, &e.to_string(), max).await;
                }
            },
        };
        self.write(state, store, &volume, converter, row, conversion).await
    }

    async fn write(
        &self,
        state: &Arc<AppState>,
        store: &SettingsStore,
        volume: &Arc<crate::storage::volume::VolumeClient>,
        converter: &Converter,
        row: &ConversionJob,
        conversion: Conversion,
    ) -> Result<()> {
        let ready = ReadyService {
            conversion,
            extensions: resolve_extensions(&converter.extensions),
            max_input_bytes: u64::try_from(converter.max_input_bytes).unwrap_or(0),
        };
        let landed = rebuild_companion(
            volume,
            &state.safety,
            Some(&ready),
            &row.project_id,
            &row.path,
            JobCause::Manual,
            &|| true,
        )
        .await;
        match landed {
            Ok(Rebuilt::Done { md_path }) => {
                crate::search::indexer::index_companion(state, &row.project_id, &md_path, volume)
                    .await;
                finish(store, row, DONE, None).await?;
            }
            Ok(Rebuilt::Superseded) => {
                finish(store, row, SUPERSEDED, Some("the source changed or was deleted")).await?;
            }
            Ok(Rebuilt::Unchanged | Rebuilt::Deferred) => finish(store, row, DONE, None).await?,
            Err(e) if e.code == "ERR_NO_CLOBBER" || e.code == "ERR_NOT_SUPPORTED" => {
                finish(store, row, FAILED, Some(&e.message)).await?;
            }
            Err(e) => {
                // A change that landed meanwhile supersedes; anything else is a
                // write that may pass, retried from the kept result.
                if !source_is_current(volume, row).await {
                    finish(store, row, SUPERSEDED, Some("the source changed or was deleted"))
                        .await?;
                } else if row.attempts + 1 >= MAX_WRITE_ATTEMPTS {
                    let why = format!("the companion could not be written: {}", e.message);
                    finish(store, row, FAILED, Some(&why)).await?;
                } else {
                    store.note_poll_error(&row.job_id, &e.message).await?;
                }
            }
        }
        Ok(())
    }
}

/// The error of a client failure with the token removed (it never holds one,
/// the client words its errors without it; this is the second guard).
fn redacted(e: &DocoError, secret: Option<&SecretText>) -> String {
    let text = e.to_string();
    match secret {
        Some(s) => crate::docs::service::redact(&text, s.expose()),
        None => text,
    }
}

async fn finish(
    store: &SettingsStore,
    row: &ConversionJob,
    state: &str,
    error: Option<&str>,
) -> Result<()> {
    store.finish_conversion_job(&row.job_id, state, error).await?;
    Ok(())
}

/// The volume of `project`, `None` when the project no longer exists.
async fn open_volume(
    state: &Arc<AppState>,
    project: &str,
) -> Option<Arc<crate::storage::volume::VolumeClient>> {
    match state.admin.get_project(project).await {
        Ok(Some(_)) => state.stores.client(project).await.ok(),
        _ => None,
    }
}

/// The file still holds the bytes the job was submitted for.
async fn source_is_current(
    volume: &crate::storage::volume::VolumeClient,
    row: &ConversionJob,
) -> bool {
    match volume.meta.get(&row.path).await {
        Ok(Some(node)) if node.is_file() => node.sha256.unwrap_or_default() == row.source_sha256,
        _ => false,
    }
}

/// A service that already holds its answer: it lets the one engine write a
/// conversion the poller fetched, so the origin, the artifacts and the no
/// clobber rules are the ones of every other conversion.
struct ReadyService {
    conversion: Conversion,
    extensions: Vec<String>,
    max_input_bytes: u64,
}

#[async_trait]
impl DocService for ReadyService {
    async fn convert(&self, _bytes: &[u8], _file_name: &str) -> Result<Conversion> {
        Ok(self.conversion.clone())
    }

    fn accepted_extensions(&self) -> &[String] {
        &self.extensions
    }

    fn max_input_bytes(&self) -> u64 {
        self.max_input_bytes
    }
}

/// The answer of `GET /api/fs/{mount}/conversion-status` (SPEC-0127 FR-8): one
/// entry per file with a tracked conversion, `converting`, `done` or `failed`
/// with the reason. With no path, every file that is converting or ended in the
/// last day. A conversion superseded by a change of its source is not an answer
/// the user can act on: the file shows what its newer conversion says, or nothing.
pub async fn status_report(
    state: &AppState,
    project: &str,
    paths: &[String],
) -> Result<serde_json::Value> {
    let Some(store) = state.admin.settings() else { return Ok(serde_json::json!({"files": []})) };
    let rows = store.conversion_status(project, paths).await?;
    let files: Vec<serde_json::Value> = rows
        .into_iter()
        .filter(|j| j.state != SUPERSEDED)
        .map(|j| {
            let status = match j.state.as_str() {
                DONE => "done",
                FAILED => "failed",
                _ => "converting",
            };
            serde_json::json!({
                "path": j.path,
                "status": status,
                "job_id": j.job_id,
                "service_state": j.doco_state,
                "error": if status == "failed" { j.error } else { None },
                "updated_at": j.updated_at,
            })
        })
        .collect();
    Ok(serde_json::json!({"files": files}))
}
