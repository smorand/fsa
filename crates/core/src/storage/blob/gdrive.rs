//! A blob store over Google Drive (SPEC-0139): one folder per project under a root folder, one
//! file per key. Scope `drive.file`, so Drive only shows what fsa made. Every call is retried on a
//! rate limit or a server error, and an expired access token is refreshed once.

use crate::config::DriveConfig;
use crate::drive::google::Endpoints;
use crate::errors::{Result, ToolError};
use crate::storage::traits::{BlobBackend, BlobEntry};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

const FOLDER: &str = "application/vnd.google-apps.folder";
const ATTEMPTS: u32 = 3;
const BACKOFF_MS: u64 = 200;
/// Access tokens last an hour; refresh a little before.
const TOKEN_LIFE: Duration = Duration::from_secs(50 * 60);
pub(crate) const REVOKED: &str =
    "Google Drive refused the stored token; connect Google Drive again";

pub struct GdriveBlobStore {
    http: reqwest::Client,
    ep: Endpoints,
    client_id: String,
    client_secret: String,
    refresh_token: String,
    root_id: String,
    folder_name: String,
    folder_id: Mutex<Option<String>>,
    access: Mutex<Option<(String, Instant)>>,
}

fn q(text: &str) -> String {
    text.replace('\\', "\\\\").replace('\'', "\\'")
}

fn modified_of(v: &Value) -> f64 {
    v["modifiedTime"]
        .as_str()
        .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
        .map_or(0.0, |d| d.timestamp_millis() as f64 / 1000.0)
}

impl GdriveBlobStore {
    pub fn new(
        cfg: &DriveConfig,
        root_id: &str,
        folder_name: String,
        refresh_token: &str,
    ) -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(120))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| ToolError::internal(format!("cannot build the Google client: {e}")))?;
        Ok(Self {
            http,
            ep: Endpoints::of(cfg),
            client_id: cfg.client_id.trim().into(),
            client_secret: cfg.client_secret.expose().into(),
            refresh_token: refresh_token.into(),
            root_id: root_id.into(),
            folder_name,
            folder_id: Mutex::new(None),
            access: Mutex::new(None),
        })
    }

    async fn token(&self, fresh: bool) -> Result<String> {
        let mut guard = self.access.lock().await;
        if !fresh
            && let Some((t, at)) = guard.as_ref()
            && at.elapsed() < TOKEN_LIFE
        {
            return Ok(t.clone());
        }
        let form = [
            ("grant_type", "refresh_token"),
            ("refresh_token", self.refresh_token.as_str()),
            ("client_id", self.client_id.as_str()),
            ("client_secret", self.client_secret.as_str()),
        ];
        let r = self.http.post(&self.ep.token).form(&form).send().await.map_err(|e| {
            ToolError::internal(format!("Google is unreachable: {}", e.without_url()))
        })?;
        let status = r.status();
        let v: Value = r.json().await.unwrap_or(Value::Null);
        if v["error"] == "invalid_grant" {
            return Err(ToolError::invalid_argument(REVOKED));
        }
        let t = v["access_token"].as_str().filter(|_| status.is_success()).ok_or_else(|| {
            ToolError::internal(format!("Google answered {} to the token request", status.as_u16()))
        })?;
        *guard = Some((t.to_string(), Instant::now()));
        Ok(t.to_string())
    }

    /// Sends what `build(token)` makes: a rate limit or a server error is retried with a growing
    /// pause, a 401 refreshes the token once.
    async fn send(
        &self,
        build: impl Fn(&str) -> reqwest::RequestBuilder,
    ) -> Result<reqwest::Response> {
        let mut refreshed = false;
        let mut last = String::new();
        for attempt in 0..ATTEMPTS + 1 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(BACKOFF_MS << (attempt - 1).min(4))).await;
            }
            let token = self.token(false).await?;
            match build(&token).send().await {
                Ok(r) if r.status().as_u16() == 401 && !refreshed => {
                    refreshed = true;
                    self.token(true).await?;
                }
                Ok(r) if r.status().as_u16() == 429 || r.status().is_server_error() => {
                    last = format!("Google answered {}", r.status().as_u16());
                }
                Ok(r) => return Ok(r),
                Err(e) => last = format!("Google is unreachable: {}", e.without_url()),
            }
        }
        Err(ToolError::internal(last))
    }

    async fn json(&self, r: reqwest::Response) -> Result<Value> {
        let status = r.status();
        let body: Value = r.json().await.unwrap_or(Value::Null);
        if status.is_success() {
            return Ok(body);
        }
        let reason = body["error"]["errors"][0]["reason"].as_str().unwrap_or_default();
        Err(match (status.as_u16(), reason) {
            (_, "storageQuotaExceeded") => {
                ToolError::invalid_argument("Google Drive storage is full")
            }
            (404, _) => ToolError::not_found("not found in Google Drive"),
            (s, _) => ToolError::internal(format!("Google answered {s}")),
        })
    }

    async fn list_q(&self, query: &str, page: Option<&str>) -> Result<Value> {
        let r = self
            .send(|t| {
                let mut req =
                    self.http.get(format!("{}/files", self.ep.api)).bearer_auth(t).query(&[
                        ("q", query),
                        ("fields", "nextPageToken,files(id,name,size,modifiedTime)"),
                        ("pageSize", "1000"),
                    ]);
                if let Some(p) = page {
                    req = req.query(&[("pageToken", p)]);
                }
                req
            })
            .await?;
        self.json(r).await
    }

    /// The project folder, created when `create` and absent.
    async fn folder(&self, create: bool) -> Result<Option<String>> {
        let mut cached = self.folder_id.lock().await;
        if let Some(id) = cached.as_ref() {
            return Ok(Some(id.clone()));
        }
        let query = format!(
            "name='{}' and '{}' in parents and mimeType='{FOLDER}' and trashed=false",
            q(&self.folder_name),
            q(&self.root_id)
        );
        let found = self.list_q(&query, None).await?;
        if let Some(id) = found["files"][0]["id"].as_str() {
            *cached = Some(id.to_string());
            return Ok(Some(id.to_string()));
        }
        if !create {
            return Ok(None);
        }
        let body = json!({"name": self.folder_name, "mimeType": FOLDER, "parents": [self.root_id]});
        let r = self
            .send(|t| self.http.post(format!("{}/files", self.ep.api)).bearer_auth(t).json(&body))
            .await?;
        let id = self.json(r).await?["id"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| ToolError::internal("Google gave no folder id"))?;
        *cached = Some(id.clone());
        Ok(Some(id))
    }

    async fn find(&self, folder: &str, key: &str) -> Result<Option<Value>> {
        let query = format!("name='{}' and '{}' in parents and trashed=false", q(key), q(folder));
        let found = self.list_q(&query, None).await?;
        let files = found["files"].as_array().cloned().unwrap_or_default();
        if files.len() > 1 {
            tracing::warn!(key, copies = files.len(), "several Drive files carry one blob name");
        }
        Ok(files.into_iter().next())
    }

    async fn upload(&self, folder: &str, key: &str, data: &[u8]) -> Result<()> {
        if let Some(existing) = self.find(folder, key).await? {
            let id = existing["id"].as_str().unwrap_or_default().to_string();
            let r = self
                .send(|t| {
                    self.http
                        .patch(format!("{}/files/{id}", self.ep.upload))
                        .bearer_auth(t)
                        .query(&[("uploadType", "media")])
                        .body(data.to_vec())
                })
                .await?;
            return self.json(r).await.map(|_| ());
        }
        let boundary = format!("fsa{}", uuid::Uuid::new_v4().simple());
        let meta = json!({"name": key, "parents": [folder]}).to_string();
        let mut body = Vec::with_capacity(data.len() + 256);
        body.extend_from_slice(
            format!("--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{meta}\r\n--{boundary}\r\nContent-Type: application/octet-stream\r\n\r\n")
                .as_bytes(),
        );
        body.extend_from_slice(data);
        body.extend_from_slice(format!("\r\n--{boundary}--").as_bytes());
        let content_type = format!("multipart/related; boundary={boundary}");
        let r = self
            .send(|t| {
                self.http
                    .post(format!("{}/files", self.ep.upload))
                    .bearer_auth(t)
                    .query(&[("uploadType", "multipart")])
                    .header("Content-Type", &content_type)
                    .body(body.clone())
            })
            .await?;
        self.json(r).await.map(|_| ())
    }
}

#[async_trait]
impl BlobBackend for GdriveBlobStore {
    async fn put(&self, key: &str, data: &[u8]) -> Result<()> {
        let folder = self.folder(true).await?.ok_or_else(|| ToolError::internal("no folder"))?;
        match self.upload(&folder, key, data).await {
            // The folder was removed behind our back: make it again once.
            Err(e) if e.code == crate::errors::code::NOT_FOUND => {
                *self.folder_id.lock().await = None;
                let folder =
                    self.folder(true).await?.ok_or_else(|| ToolError::internal("no folder"))?;
                self.upload(&folder, key, data).await
            }
            other => other,
        }
    }

    async fn get(&self, key: &str, offset: u64, length: Option<u64>) -> Result<Vec<u8>> {
        let Some(folder) = self.folder(false).await? else {
            return Err(ToolError::not_found(format!("blob '{key}' not found")));
        };
        let Some(file) = self.find(&folder, key).await? else {
            return Err(ToolError::not_found(format!("blob '{key}' not found")));
        };
        let id = file["id"].as_str().unwrap_or_default().to_string();
        let range = match (offset, length) {
            (0, None) => None,
            (o, None) => Some(format!("bytes={o}-")),
            (_, Some(0)) => return Ok(Vec::new()),
            (o, Some(l)) => Some(format!("bytes={o}-{}", o + l - 1)),
        };
        let r = self
            .send(|t| {
                let mut req = self
                    .http
                    .get(format!("{}/files/{id}", self.ep.api))
                    .bearer_auth(t)
                    .query(&[("alt", "media")]);
                if let Some(r) = &range {
                    req = req.header("Range", r);
                }
                req
            })
            .await?;
        let status = r.status();
        if status.as_u16() == 416 {
            return Ok(Vec::new());
        }
        if !status.is_success() {
            return Err(if status.as_u16() == 404 {
                ToolError::not_found(format!("blob '{key}' not found"))
            } else {
                ToolError::internal(format!("Google answered {}", status.as_u16()))
            });
        }
        r.bytes()
            .await
            .map(|b| b.to_vec())
            .map_err(|e| ToolError::internal(format!("read failed: {}", e.without_url())))
    }

    async fn exists(&self, key: &str) -> Result<bool> {
        let Some(folder) = self.folder(false).await? else { return Ok(false) };
        Ok(self.find(&folder, key).await?.is_some())
    }

    async fn delete(&self, key: &str) -> Result<()> {
        let Some(folder) = self.folder(false).await? else { return Ok(()) };
        let Some(file) = self.find(&folder, key).await? else { return Ok(()) };
        let id = file["id"].as_str().unwrap_or_default().to_string();
        let r = self
            .send(|t| self.http.delete(format!("{}/files/{id}", self.ep.api)).bearer_auth(t))
            .await?;
        if r.status().is_success() || r.status().as_u16() == 404 {
            return Ok(());
        }
        Err(ToolError::internal(format!("Google answered {}", r.status().as_u16())))
    }

    async fn ensure_bucket(&self) -> Result<()> {
        self.folder(true).await.map(|_| ())
    }

    async fn remove_bucket(&self) -> Result<()> {
        let Some(id) = self.folder(false).await? else { return Ok(()) };
        let r = self
            .send(|t| self.http.delete(format!("{}/files/{id}", self.ep.api)).bearer_auth(t))
            .await?;
        *self.folder_id.lock().await = None;
        if r.status().is_success() || r.status().as_u16() == 404 {
            return Ok(());
        }
        Err(ToolError::internal(format!("Google answered {}", r.status().as_u16())))
    }

    async fn list(&self) -> Result<Vec<BlobEntry>> {
        let Some(folder) = self.folder(false).await? else { return Ok(Vec::new()) };
        let query = format!("'{}' in parents and trashed=false", q(&folder));
        let mut out = Vec::new();
        let mut page: Option<String> = None;
        loop {
            let v = self.list_q(&query, page.as_deref()).await?;
            for f in v["files"].as_array().into_iter().flatten() {
                out.push(BlobEntry {
                    key: f["name"].as_str().unwrap_or_default().to_string(),
                    size: f["size"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0),
                    modified: modified_of(f),
                    shard: None,
                });
            }
            match v["nextPageToken"].as_str() {
                Some(t) => page = Some(t.to_string()),
                None => return Ok(out),
            }
        }
    }

    async fn modified(&self, entry: &BlobEntry) -> Result<f64> {
        let folder = self
            .folder(false)
            .await?
            .ok_or_else(|| ToolError::not_found("the project folder is gone"))?;
        let f = self
            .find(&folder, &entry.key)
            .await?
            .ok_or_else(|| ToolError::not_found(format!("blob '{}' not found", entry.key)))?;
        Ok(modified_of(&f))
    }
}
