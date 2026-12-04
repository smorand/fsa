//! The document service of a `doco` converter (SPEC-0127 FR-3, FR-4).
//!
//! Two modes over one [`DocoClient`]:
//!
//! * `sync`: [`DocService::convert`] enqueues with a `wait`, then keeps polling
//!   the job until it ends or the converter timeout passes. The answer to the
//!   enqueue is a job report even on 200, never the Markdown.
//! * `async`: [`DocService::submit`] enqueues, records a tracker row and returns
//!   at once; the poller (`conversion_poller`) writes the companion later.
//!   `convert` stays available (it runs the sync flow) for the callers that need
//!   the text now, such as the image search or the converter test.

use super::doco::{DocoClient, DocoError, Enqueued, JobReport};
use super::service::{Conversion, DocService, SourceRef, Submitted};
use crate::errors::{Result, ToolError};
use crate::settings::SettingsStore;
use crate::settings::conversion_jobs::{ConversionJob, now};
use async_trait::async_trait;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How the service runs a conversion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Async,
    Sync,
}

pub struct DocoDocService {
    client: Arc<DocoClient>,
    converter_id: String,
    mode: Mode,
    poll_interval: Duration,
    max_poll_errors: u32,
    timeout: Duration,
    extensions: Vec<String>,
    max_input_bytes: u64,
    jobs: Option<SettingsStore>,
}

/// What a doco service is built from; the poll values are given in the
/// converter's own units by the caller.
pub struct DocoSettings {
    pub converter_id: String,
    pub mode: Mode,
    pub poll_interval: Duration,
    pub max_poll_errors: u32,
    pub timeout: Duration,
    pub extensions: Vec<String>,
    pub max_input_bytes: u64,
}

impl DocoDocService {
    pub fn new(client: DocoClient, s: DocoSettings, jobs: Option<SettingsStore>) -> Self {
        Self {
            client: Arc::new(client),
            converter_id: s.converter_id,
            mode: s.mode,
            poll_interval: s.poll_interval,
            max_poll_errors: s.max_poll_errors,
            timeout: s.timeout,
            extensions: s.extensions,
            max_input_bytes: s.max_input_bytes,
            jobs,
        }
    }

    /// The sync flow: enqueue with a wait, then poll the one job until it ends.
    async fn run_to_end(&self, bytes: &[u8], file_name: &str) -> Result<Conversion> {
        let started = Instant::now();
        let wait = self.timeout.as_secs().clamp(1, 60);
        let enqueued = self.client.enqueue(bytes, file_name, Some(wait)).await?;
        let id = enqueued.report().id.clone();
        let mut report = match enqueued {
            Enqueued::Accepted(r) | Enqueued::Finished(r) => r,
        };
        let mut errors = 0u32;
        loop {
            if report.state.has_result() {
                return Ok(self.client.result(&id).await?);
            }
            if report.state.is_failure() {
                return Err(job_failure(&report));
            }
            let left = self.timeout.saturating_sub(started.elapsed());
            if left.is_zero() {
                return Err(ToolError::internal(format!(
                    "document service: the conversion did not end within {} seconds",
                    self.timeout.as_secs()
                )));
            }
            tokio::time::sleep(self.poll_interval.min(left)).await;
            match self.client.status(&id).await {
                Ok(r) => {
                    errors = 0;
                    report = r;
                }
                Err(DocoError::Failed(m)) => {
                    errors += 1;
                    if errors >= self.max_poll_errors {
                        return Err(ToolError::internal(format!(
                            "document service: {errors} polls in a row failed, last: {m}"
                        )));
                    }
                }
                Err(e) => return Err(e.into()),
            }
        }
    }
}

fn job_failure(r: &JobReport) -> ToolError {
    let why = r.reason.clone().unwrap_or_else(|| r.state.label());
    ToolError::internal(format!(
        "document service: the conversion {}: {why}",
        r.state.label().to_lowercase()
    ))
}

#[async_trait]
impl DocService for DocoDocService {
    #[tracing::instrument(skip(self, bytes, source), fields(doc.mode = "doco", doc.file = file_name))]
    async fn submit(
        &self,
        bytes: &[u8],
        file_name: &str,
        source: &SourceRef<'_>,
    ) -> Result<Option<Submitted>> {
        let (Mode::Async, Some(jobs)) = (self.mode, self.jobs.as_ref()) else { return Ok(None) };
        let enqueued = self.client.enqueue(bytes, file_name, None).await?;
        let report = enqueued.report();
        let at = now();
        let job_id = format!("cj-{}", &uuid::Uuid::new_v4().simple().to_string()[..16]);
        let job = ConversionJob {
            job_id: job_id.clone(),
            project_id: source.project.to_string(),
            path: source.path.to_string(),
            source_sha256: source.sha256.clone(),
            converter_id: self.converter_id.clone(),
            doco_job_id: report.id.clone(),
            state: crate::settings::conversion_jobs::PENDING.to_string(),
            doco_state: Some(report.state.label()),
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
        jobs.insert_conversion_job(&job).await?;
        crate::conversion_poller::wake();
        Ok(Some(Submitted { job_id, service_job_id: report.id.clone() }))
    }

    #[tracing::instrument(skip(self, bytes), fields(doc.mode = "doco", doc.file = file_name))]
    async fn convert(&self, bytes: &[u8], file_name: &str) -> Result<Conversion> {
        self.run_to_end(bytes, file_name).await
    }

    fn accepted_extensions(&self) -> &[String] {
        &self.extensions
    }

    fn max_input_bytes(&self) -> u64 {
        self.max_input_bytes
    }
}
