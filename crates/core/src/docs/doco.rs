//! The client of the doco job service (SPEC-0127 FR-2): enqueue a document, walk
//! the job list, read one job, fetch a result.
//!
//! One `reqwest` client per converter service, no redirect (the token header
//! would follow it), every answer read through the capped reader of
//! `docs::service`. The token never reaches an error text: a transport failure is
//! classified, a body quoted in an error is redacted first.

use super::service::{Conversion, head_of, read_body_capped, redact, transport_kind};
use crate::config::Secret;
use base64::Engine as _;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

/// How much of a failing body an error quotes.
const BODY_CAP: usize = 2 * 1024;
/// Doco's page size ceiling for the job list.
pub const LIST_PAGE_SIZE: usize = 100;
/// A job is listed a little after we recorded our row, so the walk goes this
/// far past the oldest tracked submission before it gives up (clock skew).
const WALK_MARGIN_SECS: i64 = 120;
/// Room for the JSON framing around the content of a result.
const FRAMING: u64 = 64 * 1024;
/// The files every doco result carries that are not artifacts of the document.
const BUNDLE_FILES: [&str; 3] = ["document.md", "document_text.md", "manifest.json"];

/// A doco job state, as the service words it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobState {
    Queued,
    Running,
    PreviewReady,
    Completed,
    Partial,
    Failed,
    Cancelled,
    /// A state this client does not know: treated as still running.
    Other(String),
}

impl JobState {
    pub fn parse(text: &str) -> Self {
        match text {
            "Queued" => Self::Queued,
            "Running" => Self::Running,
            "Preview ready" => Self::PreviewReady,
            "Completed" => Self::Completed,
            "Partial" => Self::Partial,
            "Failed" => Self::Failed,
            "Cancelled" => Self::Cancelled,
            other => Self::Other(other.to_string()),
        }
    }

    /// The text kept in the tracker row.
    pub fn label(&self) -> String {
        match self {
            Self::Queued => "Queued".into(),
            Self::Running => "Running".into(),
            Self::PreviewReady => "Preview ready".into(),
            Self::Completed => "Completed".into(),
            Self::Partial => "Partial".into(),
            Self::Failed => "Failed".into(),
            Self::Cancelled => "Cancelled".into(),
            Self::Other(s) => s.clone(),
        }
    }

    /// Completed and Partial hold a result to fetch.
    pub fn has_result(&self) -> bool {
        matches!(self, Self::Completed | Self::Partial)
    }

    /// Failed and Cancelled end the job without a result.
    pub fn is_failure(&self) -> bool {
        matches!(self, Self::Failed | Self::Cancelled)
    }
}

/// What doco says about one job (a list entry or a status answer).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobReport {
    pub id: String,
    pub state: JobState,
    pub submitted_at: Option<String>,
    /// The reason a failed job gives, when it gives one.
    pub reason: Option<String>,
}

impl JobReport {
    fn from_json(v: &Value) -> Option<Self> {
        let id = v.get("id")?.as_str()?.to_string();
        let state = JobState::parse(v.get("state")?.as_str()?);
        let submitted_at = v.get("submitted_at").and_then(Value::as_str).map(str::to_string);
        let reason = v
            .get("failure_reason")
            .and_then(|r| r.as_str().map(str::to_string).or_else(|| nonnull_json(r)))
            .or_else(|| v.get("error").and_then(Value::as_str).map(str::to_string));
        Some(Self { id, state, submitted_at, reason })
    }
}

fn nonnull_json(v: &Value) -> Option<String> {
    if v.is_null() { None } else { Some(v.to_string()) }
}

/// How an enqueue ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Enqueued {
    /// 202: the job is queued or running.
    Accepted(JobReport),
    /// 200: the job ended inside the `wait`.
    Finished(JobReport),
}

impl Enqueued {
    pub fn report(&self) -> &JobReport {
        match self {
            Self::Accepted(r) | Self::Finished(r) => r,
        }
    }
}

/// A client failure; the variants the poller acts on differ.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocoError {
    /// 404 on a job.
    NotFound,
    /// 410: the result was purged.
    Gone,
    /// Anything else that can pass: transport, 5xx, 429, malformed answer.
    Failed(String),
    /// The answer was over the limit.
    TooLarge(u64),
}

impl std::fmt::Display for DocoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("job not found"),
            Self::Gone => f.write_str("the result was purged by the service"),
            Self::Failed(m) => f.write_str(m),
            Self::TooLarge(cap) => write!(
                f,
                "document service output is over the doc_service.max_input_bytes limit of {cap}"
            ),
        }
    }
}

impl std::error::Error for DocoError {}

impl From<DocoError> for crate::errors::ToolError {
    fn from(e: DocoError) -> Self {
        crate::errors::ToolError::internal(format!("document service: {e}"))
    }
}

type Outcome<T> = std::result::Result<T, DocoError>;

/// The connection to one doco instance.
pub struct DocoClient {
    http: reqwest::Client,
    base: String,
    auth_header: String,
    token: Secret,
    oauth: Option<scm_auth::TokenProvider<crate::accounts::oidc::transport::FsaHttpTransport>>,
    max_bytes: u64,
}

impl DocoClient {
    /// `base` is the address ending in `/api/v1`; `request_timeout` bounds one
    /// request, not a job.
    pub fn new(
        base: &str,
        auth_header: &str,
        token: Secret,
        max_bytes: u64,
        request_timeout: Duration,
    ) -> crate::errors::Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(request_timeout)
            .user_agent(super::service::USER_AGENT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| {
                crate::errors::ToolError::internal(format!(
                    "document service http client error: {e}"
                ))
            })?;
        Ok(Self {
            http,
            base: base.trim().trim_end_matches('/').to_string(),
            auth_header: auth_header.trim().to_string(),
            token,
            oauth: None,
            max_bytes,
        })
    }

    /// Attaches an OAuth 2.0 `client_credentials` [`scm_auth::TokenProvider`].
    /// When set, every request carries `Authorization: Bearer <jwt>` and retries
    /// once on HTTP 401 after `force_refresh` (SPEC-0146 FR-5).
    #[must_use]
    pub fn with_oauth(
        mut self,
        provider: scm_auth::TokenProvider<crate::accounts::oidc::transport::FsaHttpTransport>,
    ) -> Self {
        self.oauth = Some(provider);
        self
    }

    fn url(&self, tail: &str) -> String {
        format!("{}{tail}", self.base)
    }

    /// The token goes verbatim in the configured header, absent when there is none.
    fn with_auth(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if self.token.is_empty() || self.auth_header.is_empty() {
            request
        } else {
            request.header(self.auth_header.as_str(), self.token.expose())
        }
    }

    async fn exec_once(
        &self,
        request: reqwest::RequestBuilder,
        cap: u64,
    ) -> Outcome<(u16, Vec<u8>)> {
        let mut response = request.send().await.map_err(|e| {
            DocoError::Failed(format!("document service request failed: {}", transport_kind(&e)))
        })?;
        let status = response.status().as_u16();
        let mut peak = 0;
        let (body, over) = read_body_capped(&mut response, cap, &mut peak).await;
        drop(response);
        if over {
            return Err(DocoError::TooLarge(self.max_bytes));
        }
        Ok((status, body))
    }

    /// Sends and reads the whole answer under `cap`; retries once on HTTP 401
    /// after `force_refresh` when OAuth 2.0 `client_credentials` is active.
    async fn send_with<F>(
        &self,
        mut make_req: F,
        cap: u64,
    ) -> Outcome<(u16, Vec<u8>, Option<String>)>
    where
        F: FnMut() -> reqwest::RequestBuilder,
    {
        if let Some(provider) = &self.oauth {
            let tok = provider.token().await.map_err(|e| {
                DocoError::Failed(format!("document service oauth2 token failed: {e}"))
            })?;
            let req = make_req().header("Authorization", format!("Bearer {}", tok.expose()));
            let (status, body) = self.exec_once(req, cap).await?;
            if status == 401 {
                let fresh = provider.force_refresh(tok.expose()).await.map_err(|e| {
                    DocoError::Failed(format!("document service oauth2 refresh failed: {e}"))
                })?;
                let retry_req =
                    make_req().header("Authorization", format!("Bearer {}", fresh.expose()));
                let (retry_status, retry_body) = self.exec_once(retry_req, cap).await?;
                return Ok((retry_status, retry_body, Some(fresh.expose().to_string())));
            }
            return Ok((status, body, Some(tok.expose().to_string())));
        }
        let (status, body) = self.exec_once(self.with_auth(make_req()), cap).await?;
        Ok((status, body, None))
    }

    fn quote(&self, status: u16, body: &[u8], bearer: Option<&str>) -> DocoError {
        let text = String::from_utf8_lossy(body);
        let mut safe = redact(&text, self.token.expose());
        if let Some(b) = bearer {
            safe = redact(&safe, b);
        }
        let safe = head_of(&safe, BODY_CAP);
        DocoError::Failed(format!("document service returned HTTP {status}: {safe}"))
    }

    /// `POST /jobs`; `wait` is the optional 1 to 60 second hold of the call.
    pub async fn enqueue(
        &self,
        bytes: &[u8],
        file_name: &str,
        wait: Option<u64>,
    ) -> Outcome<Enqueued> {
        let mime = crate::docs::mime::guess(file_name).unwrap_or("application/octet-stream");
        // Validate content type once before entering the retryable builder closure.
        reqwest::multipart::Part::bytes(Vec::new())
            .mime_str(mime)
            .map_err(|_| DocoError::Failed("document service: invalid content type".into()))?;
        let url = self.url("/jobs");
        let (status, body, bearer) = self
            .send_with(
                || {
                    let part = reqwest::multipart::Part::bytes(bytes.to_vec())
                        .file_name(file_name.to_string())
                        .mime_str(mime)
                        .expect("validated mime");
                    let mut form = reqwest::multipart::Form::new();
                    if let Some(w) = wait {
                        form = form.text("wait", w.clamp(1, 60).to_string());
                    }
                    form = form.part("file", part);
                    self.http.post(&url).multipart(form)
                },
                FRAMING,
            )
            .await?;
        if status != 200 && status != 202 {
            return Err(self.quote(status, &body, bearer.as_deref()));
        }
        let report = serde_json::from_slice::<Value>(&body)
            .ok()
            .and_then(|v| JobReport::from_json(&v))
            .ok_or_else(|| DocoError::Failed("document service answered no job report".into()))?;
        // 200 is a job report like 202, never the Markdown (FR-3).
        Ok(if status == 200 { Enqueued::Finished(report) } else { Enqueued::Accepted(report) })
    }

    /// One page of `GET /jobs`, newest first, and the marker of the next.
    pub async fn list_page(
        &self,
        marker: Option<&str>,
    ) -> Outcome<(Vec<JobReport>, Option<String>)> {
        let mut query = vec![("page_size", LIST_PAGE_SIZE.to_string())];
        if let Some(m) = marker {
            query.push(("marker", m.to_string()));
        }
        let cap = self.max_bytes + FRAMING;
        let url = self.url("/jobs");
        let (status, body, bearer) =
            self.send_with(|| self.http.get(&url).query(&query), cap).await?;
        if status != 200 {
            return Err(self.quote(status, &body, bearer.as_deref()));
        }
        let malformed =
            || DocoError::Failed("document service answered a malformed job list".into());
        let v: Value = serde_json::from_slice(&body).map_err(|_| malformed())?;
        let jobs = v.get("jobs").and_then(Value::as_array).ok_or_else(malformed)?;
        let jobs = jobs.iter().filter_map(JobReport::from_json).collect();
        let next = v.get("next_marker").and_then(Value::as_str).map(str::to_string);
        Ok((jobs, next))
    }

    /// One list walk for every tracked id (FR-2): newest first, stops when each
    /// id was found or the page reached jobs older than the oldest tracked
    /// submission. An id missing from the answer is simply absent from the map.
    pub async fn walk(
        &self,
        tracked: &HashSet<String>,
        oldest_tracked: Option<&str>,
    ) -> Outcome<HashMap<String, JobReport>> {
        let bound = oldest_tracked
            .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
            .map(|t| t.timestamp() - WALK_MARGIN_SECS);
        let mut found = HashMap::new();
        let mut marker: Option<String> = None;
        loop {
            let (jobs, next) = self.list_page(marker.as_deref()).await?;
            let mut older = false;
            for job in jobs {
                let submitted = job
                    .submitted_at
                    .as_deref()
                    .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
                    .map(|t| t.timestamp());
                if let (Some(b), Some(s)) = (bound, submitted)
                    && s < b
                {
                    older = true;
                }
                if tracked.contains(&job.id) {
                    found.insert(job.id.clone(), job);
                }
            }
            if found.len() >= tracked.len() || older {
                return Ok(found);
            }
            match next {
                Some(m) => marker = Some(m),
                None => return Ok(found),
            }
        }
    }

    /// `GET /jobs/{id}`. A 404 is a job that does not exist: the report is a
    /// Failed one with the reason "job not found" (FR-2).
    pub async fn status(&self, id: &str) -> Outcome<JobReport> {
        let cap = self.max_bytes + FRAMING;
        let url = self.url(&format!("/jobs/{id}"));
        let (status, body, bearer) = self.send_with(|| self.http.get(&url), cap).await?;
        if status == 404 {
            return Ok(JobReport {
                id: id.to_string(),
                state: JobState::Failed,
                submitted_at: None,
                reason: Some("job not found".into()),
            });
        }
        if status != 200 {
            return Err(self.quote(status, &body, bearer.as_deref()));
        }
        serde_json::from_slice::<Value>(&body)
            .ok()
            .and_then(|v| JobReport::from_json(&v))
            .ok_or_else(|| DocoError::Failed("document service answered no job report".into()))
    }

    /// `GET /jobs/{id}/result`, then every file of the job that is not the
    /// bundle itself. This counts a retrieval at the service, so the poller
    /// calls it once per job.
    pub async fn result(&self, id: &str) -> Outcome<Conversion> {
        let cap = self.max_bytes.saturating_add(FRAMING);
        let url = self.url(&format!("/jobs/{id}/result"));
        let (status, body, bearer) = self.send_with(|| self.http.get(&url), cap).await?;
        match status {
            200 => {}
            404 => return Err(DocoError::NotFound),
            410 => return Err(DocoError::Gone),
            s => return Err(self.quote(s, &body, bearer.as_deref())),
        }
        let malformed = || DocoError::Failed("document service answered a malformed result".into());
        let v: Value = serde_json::from_slice(&body).map_err(|_| malformed())?;
        let markdown = v.get("document_md").and_then(Value::as_str).ok_or_else(malformed)?;
        if markdown.len() as u64 > self.max_bytes {
            return Err(DocoError::TooLarge(self.max_bytes));
        }
        let markdown = markdown.to_string();
        let manifest = v.get("manifest").filter(|m| !m.is_null()).cloned();
        let paths: Vec<String> = v
            .get("files")
            .and_then(Value::as_array)
            .map(|l| {
                l.iter()
                    .filter_map(|f| f.get("path").and_then(Value::as_str))
                    .filter(|p| !BUNDLE_FILES.contains(p))
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let mut files = BTreeMap::new();
        let mut held = markdown.len() as u64;
        for path in paths {
            let bytes = self.file(id, &path, self.max_bytes.saturating_sub(held)).await?;
            held += bytes.len() as u64;
            files.insert(path, bytes);
        }
        Ok(Conversion { markdown, files, manifest })
    }

    /// One file of a finished job, under what is left of the limit.
    async fn file(&self, id: &str, path: &str, cap: u64) -> Outcome<Vec<u8>> {
        let encoded: Vec<String> = path.split('/').map(encode_segment).collect();
        let url = self.url(&format!("/jobs/{id}/files/{}", encoded.join("/")));
        let (status, body, bearer) = self.send_with(|| self.http.get(&url), cap).await?;
        match status {
            200 => Ok(body),
            404 => Err(DocoError::NotFound),
            410 => Err(DocoError::Gone),
            s => Err(self.quote(s, &body, bearer.as_deref())),
        }
    }
}

/// Percent encodes one path segment.
fn encode_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// A [`Conversion`] as the JSON text a tracker row keeps until the companion is
/// written; the files are base64 so the text stays valid JSON.
pub fn conversion_to_json(c: &Conversion) -> String {
    let b64 = base64::engine::general_purpose::STANDARD;
    let files: serde_json::Map<String, Value> =
        c.files.iter().map(|(k, v)| (k.clone(), Value::String(b64.encode(v)))).collect();
    serde_json::json!({"markdown": c.markdown, "manifest": c.manifest, "files": files}).to_string()
}

/// The inverse of [`conversion_to_json`]; `None` for a text that is not one.
pub fn conversion_from_json(text: &str) -> Option<Conversion> {
    let v: Value = serde_json::from_str(text).ok()?;
    let markdown = v.get("markdown")?.as_str()?.to_string();
    let manifest = v.get("manifest").filter(|m| !m.is_null()).cloned();
    let mut files = BTreeMap::new();
    for (k, val) in v.get("files")?.as_object()? {
        let bytes = base64::engine::general_purpose::STANDARD.decode(val.as_str()?).ok()?;
        files.insert(k.clone(), bytes);
    }
    Some(Conversion { markdown, files, manifest })
}
