//! The Google side: the OAuth code flow and the read calls of the Drive API v3. Every call has a
//! timeout and no redirect; a rate limit or a server error is retried three times; nothing an
//! answer holds is ever logged.

use crate::config::DriveConfig;
use serde::Deserialize;
use serde_json::Value;
use std::time::Duration;

pub(crate) const SCOPE: &str = "https://www.googleapis.com/auth/drive.readonly openid email";
/// What a storage backend asks for: only the files fsa itself creates (SPEC-0139).
pub(crate) const STORAGE_SCOPE: &str = "https://www.googleapis.com/auth/drive.file";
pub(crate) const FOLDER: &str = "application/vnd.google-apps.folder";
const ATTEMPTS: u32 = 3;
const BACKOFF_MS: u64 = 200;
/// Largest JSON answer read.
const MAX_JSON: usize = 8 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    /// The refresh token is revoked, expired or unknown to Google.
    Revoked,
    /// The folder or file does not exist or is not readable with this account.
    NotFound,
    /// A file is above the size limit.
    TooBig,
    Other(String),
}

impl Failure {
    pub(crate) fn text(&self) -> String {
        match self {
            Failure::Revoked => {
                "Google refused the stored token; connect Google Drive again".into()
            }
            Failure::NotFound => {
                "the Drive folder was not found or this account cannot read it".into()
            }
            Failure::TooBig => "the file is above the size limit".into(),
            Failure::Other(m) => m.clone(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Entry {
    pub id: String,
    pub name: String,
    pub mime: String,
    pub size: Option<u64>,
    pub md5: Option<String>,
    pub version: String,
}

impl Entry {
    fn of(v: &Value) -> Option<Entry> {
        let text = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
        Some(Entry {
            id: text("id")?,
            name: text("name").unwrap_or_default(),
            mime: text("mimeType").unwrap_or_default(),
            size: text("size").and_then(|s| s.parse().ok()),
            md5: text("md5Checksum"),
            version: text("version").unwrap_or_default(),
        })
    }

    /// What tells two states of a file apart: the content hash when Drive has one.
    pub(crate) fn key(&self) -> String {
        self.md5.clone().unwrap_or_else(|| format!("v{}", self.version))
    }
}

pub(crate) struct Tokens {
    pub access: String,
    pub refresh: Option<String>,
}

/// The five Google addresses, or the stand in of a test.
pub(crate) struct Endpoints {
    pub auth: String,
    pub token: String,
    pub userinfo: String,
    pub api: String,
    pub upload: String,
}

impl Endpoints {
    pub(crate) fn of(cfg: &DriveConfig) -> Self {
        if cfg.test_base.is_empty() {
            Self {
                auth: "https://accounts.google.com/o/oauth2/v2/auth".into(),
                token: "https://oauth2.googleapis.com/token".into(),
                userinfo: "https://openidconnect.googleapis.com/v1/userinfo".into(),
                api: "https://www.googleapis.com/drive/v3".into(),
                upload: "https://www.googleapis.com/upload/drive/v3".into(),
            }
        } else {
            let b = cfg.test_base.trim_end_matches('/');
            Self {
                auth: format!("{b}/auth"),
                token: format!("{b}/token"),
                userinfo: format!("{b}/userinfo"),
                api: format!("{b}/drive/v3"),
                upload: format!("{b}/upload/drive/v3"),
            }
        }
    }
}

pub(crate) struct Google {
    http: reqwest::Client,
    client_id: String,
    client_secret: String,
    auth: String,
    token: String,
    userinfo: String,
    api: String,
}

impl Google {
    pub(crate) fn new(cfg: &DriveConfig) -> Result<Self, Failure> {
        let Endpoints { auth, token, userinfo, api, .. } = Endpoints::of(cfg);
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| Failure::Other(format!("cannot build the Google client: {e}")))?;
        Ok(Self {
            http,
            client_id: cfg.client_id.trim().to_string(),
            client_secret: cfg.client_secret.expose().to_string(),
            auth,
            token,
            userinfo,
            api,
        })
    }

    pub(crate) fn authorize_url(&self, redirect_uri: &str, state: &str) -> String {
        self.authorize_url_scope(redirect_uri, state, SCOPE)
    }

    pub(crate) fn authorize_url_scope(
        &self,
        redirect_uri: &str,
        state: &str,
        scope: &str,
    ) -> String {
        let mut url = url::Url::parse(&self.auth).expect("a constant or loopback URL");
        url.query_pairs_mut()
            .append_pair("client_id", &self.client_id)
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("response_type", "code")
            .append_pair("scope", scope)
            .append_pair("access_type", "offline")
            .append_pair("prompt", "consent")
            .append_pair("state", state);
        url.to_string()
    }

    /// Sends a request, retrying a rate limit or a server error with a growing pause.
    async fn send(
        &self,
        build: impl Fn() -> reqwest::RequestBuilder,
    ) -> Result<reqwest::Response, Failure> {
        let mut last = String::new();
        for attempt in 0..ATTEMPTS {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(BACKOFF_MS << (attempt - 1))).await;
            }
            match build().send().await {
                Ok(r) if r.status().as_u16() == 429 || r.status().is_server_error() => {
                    last = format!("Google answered {}", r.status().as_u16());
                }
                Ok(r) => return Ok(r),
                Err(e) => last = format!("Google is unreachable: {}", e.without_url()),
            }
        }
        Err(Failure::Other(last))
    }

    async fn read(mut r: reqwest::Response, cap: usize) -> Result<Vec<u8>, Failure> {
        if r.content_length().is_some_and(|n| n > cap as u64) {
            return Err(Failure::TooBig);
        }
        let mut buf = Vec::new();
        while let Some(chunk) = r
            .chunk()
            .await
            .map_err(|e| Failure::Other(format!("read failed: {}", e.without_url())))?
        {
            if buf.len() + chunk.len() > cap {
                return Err(Failure::TooBig);
            }
            buf.extend_from_slice(&chunk);
        }
        Ok(buf)
    }

    async fn json(r: reqwest::Response) -> Result<Value, Failure> {
        let status = r.status();
        let body = Self::read(r, MAX_JSON).await?;
        let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        if status.is_success() {
            Ok(v)
        } else if v["error"] == "invalid_grant" {
            Err(Failure::Revoked)
        } else if matches!(status.as_u16(), 403 | 404) {
            Err(Failure::NotFound)
        } else {
            Err(Failure::Other(format!("Google answered {}", status.as_u16())))
        }
    }

    pub(crate) async fn exchange(&self, code: &str, redirect_uri: &str) -> Result<Tokens, Failure> {
        let form = [
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("client_id", self.client_id.as_str()),
            ("client_secret", self.client_secret.as_str()),
        ];
        let v = Self::json(self.send(|| self.http.post(&self.token).form(&form)).await?).await?;
        #[derive(Deserialize)]
        struct T {
            access_token: Option<String>,
            refresh_token: Option<String>,
        }
        let t: T =
            serde_json::from_value(v).map_err(|_| Failure::Other("unreadable answer".into()))?;
        let access = t.access_token.ok_or_else(|| Failure::Other("no access token".into()))?;
        Ok(Tokens { access, refresh: t.refresh_token })
    }

    pub(crate) async fn refresh(&self, refresh_token: &str) -> Result<String, Failure> {
        let form = [
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", self.client_id.as_str()),
            ("client_secret", self.client_secret.as_str()),
        ];
        let v = Self::json(self.send(|| self.http.post(&self.token).form(&form)).await?).await?;
        v["access_token"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| Failure::Other("no access token".into()))
    }

    pub(crate) async fn email(&self, access: &str) -> Result<String, Failure> {
        let v = Self::json(self.send(|| self.http.get(&self.userinfo).bearer_auth(access)).await?)
            .await?;
        v["email"]
            .as_str()
            .map(|e| e.to_ascii_lowercase())
            .ok_or_else(|| Failure::Other("Google gave no email".into()))
    }

    /// A folder named `name` under `parent`, made with the caller's token.
    pub(crate) async fn create_folder(
        &self,
        access: &str,
        name: &str,
        parent: &str,
    ) -> Result<String, Failure> {
        let url = format!("{}/files", self.api);
        let body = serde_json::json!({"name": name, "mimeType": FOLDER, "parents": [parent]});
        let r = self.send(|| self.http.post(&url).bearer_auth(access).json(&body)).await?;
        Self::json(r).await?["id"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| Failure::Other("Google gave no folder id".into()))
    }

    /// Best effort removal, for what a failed connection left behind.
    pub(crate) async fn delete(&self, access: &str, id: &str) {
        let url = format!("{}/files/{id}", self.api);
        let _ = self.send(|| self.http.delete(&url).bearer_auth(access)).await;
    }

    pub(crate) async fn entry(&self, access: &str, id: &str) -> Result<Entry, Failure> {
        let url = format!("{}/files/{id}", self.api);
        let fields = "id,name,mimeType,size,md5Checksum,version";
        let r = self
            .send(|| self.http.get(&url).bearer_auth(access).query(&[("fields", fields)]))
            .await?;
        Entry::of(&Self::json(r).await?).ok_or_else(|| Failure::Other("unreadable answer".into()))
    }

    /// One page of the children of a folder, trashed ones left out.
    pub(crate) async fn children(
        &self,
        access: &str,
        folder: &str,
        page: Option<&str>,
    ) -> Result<(Vec<Entry>, Option<String>), Failure> {
        let url = format!("{}/files", self.api);
        let q = format!("'{}' in parents and trashed=false", folder.replace('\'', ""));
        let fields = "nextPageToken,files(id,name,mimeType,size,md5Checksum,version)";
        let r = self
            .send(|| {
                let mut req = self.http.get(&url).bearer_auth(access).query(&[
                    ("q", q.as_str()),
                    ("fields", fields),
                    ("pageSize", "1000"),
                ]);
                if let Some(p) = page {
                    req = req.query(&[("pageToken", p)]);
                }
                req
            })
            .await?;
        let v = Self::json(r).await?;
        let files = v["files"].as_array().map(|a| a.iter().filter_map(Entry::of).collect());
        Ok((files.unwrap_or_default(), v["nextPageToken"].as_str().map(str::to_string)))
    }

    pub(crate) async fn download(
        &self,
        access: &str,
        id: &str,
        cap: usize,
    ) -> Result<Vec<u8>, Failure> {
        let url = format!("{}/files/{id}", self.api);
        let r = self
            .send(|| self.http.get(&url).bearer_auth(access).query(&[("alt", "media")]))
            .await?;
        Self::body(r, cap).await
    }

    pub(crate) async fn export(
        &self,
        access: &str,
        id: &str,
        mime: &str,
        cap: usize,
    ) -> Result<Vec<u8>, Failure> {
        let url = format!("{}/files/{id}/export", self.api);
        let r = self
            .send(|| self.http.get(&url).bearer_auth(access).query(&[("mimeType", mime)]))
            .await?;
        Self::body(r, cap).await
    }

    async fn body(r: reqwest::Response, cap: usize) -> Result<Vec<u8>, Failure> {
        let status = r.status();
        if status.is_success() {
            return Self::read(r, cap).await;
        }
        Err(if matches!(status.as_u16(), 403 | 404) {
            Failure::NotFound
        } else {
            Failure::Other(format!("Google answered {}", status.as_u16()))
        })
    }
}

/// The identifier in a folder URL (`/folders/ID`, `?id=ID`) or a bare identifier.
pub(crate) fn folder_id(input: &str) -> Option<String> {
    let input = input.trim();
    let valid = |s: &str| {
        s.len() >= 10
            && s.len() <= 128
            && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    };
    if !input.contains('/') && !input.contains(':') {
        return valid(input).then(|| input.to_string());
    }
    let url = url::Url::parse(input).ok()?;
    if url.scheme() != "https" || url.host_str() != Some("drive.google.com") {
        return None;
    }
    let from_path = url.path_segments()?.collect::<Vec<_>>();
    if let Some(i) = from_path.iter().position(|s| *s == "folders") {
        return from_path.get(i + 1).filter(|s| valid(s)).map(|s| s.to_string());
    }
    url.query_pairs().find(|(k, _)| k == "id").map(|(_, v)| v.to_string()).filter(|v| valid(v))
}
