//! The Microsoft side: the OAuth code flow and the read calls of Microsoft Graph. Every call has a
//! timeout and follows no redirect on its own; a rate limit or a server error is retried three
//! times; nothing an answer holds is ever logged. A pre authorized download address is fetched
//! WITHOUT the access token, and a next page address is followed only on the Graph host.

use crate::config::SharepointConfig;
use base64::Engine;
use serde::Deserialize;
use serde_json::Value;
use std::time::Duration;

/// What the person is asked to allow: read the files and sites she can read, stay signed in, and
/// give her address.
pub(crate) const SCOPE: &str = "offline_access Files.Read.All Sites.Read.All User.Read";
const ATTEMPTS: u32 = 3;
const BACKOFF_MS: u64 = 200;
/// Largest JSON answer read.
const MAX_JSON: usize = 8 * 1024 * 1024;
/// The hosts a SharePoint address may name.
const HOST_SUFFIXES: [&str; 4] =
    [".sharepoint.com", ".sharepoint.us", ".sharepoint.cn", ".sharepoint.de"];

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    /// The refresh token is revoked, expired or unknown to Microsoft.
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
                "Microsoft refused the stored token; connect SharePoint again".into()
            }
            Failure::NotFound => {
                "the SharePoint folder was not found or this account cannot read it".into()
            }
            Failure::TooBig => "a file is above the size limit".into(),
            Failure::Other(m) => m.clone(),
        }
    }
}

/// One file or folder of a folder listing. `id` is unique inside its drive.
#[derive(Debug, Clone, Default)]
pub(crate) struct Entry {
    pub id: String,
    pub name: String,
    pub is_folder: bool,
    pub size: Option<u64>,
    /// What tells two states of a file apart: a content hash when Microsoft has one.
    pub version: String,
}

impl Entry {
    fn of(v: &Value) -> Option<Entry> {
        let text = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
        let hashes = &v["file"]["hashes"];
        let version = ["sha1Hash", "quickXorHash", "sha256Hash"]
            .iter()
            .find_map(|k| hashes[*k].as_str())
            .map(str::to_string)
            .or_else(|| text("cTag"))
            .or_else(|| text("eTag"))
            .unwrap_or_default();
        Some(Entry {
            id: text("id")?,
            name: text("name").unwrap_or_default(),
            is_folder: v.get("folder").is_some(),
            size: v.get("size").and_then(Value::as_u64),
            version,
        })
    }

    pub(crate) fn key(&self) -> String {
        self.version.clone()
    }
}

pub(crate) struct Tokens {
    pub access: String,
    pub refresh: Option<String>,
}

/// The Microsoft addresses, or the stand in of a test.
pub(crate) struct Endpoints {
    pub auth: String,
    pub token: String,
    pub api: String,
}

impl Endpoints {
    pub(crate) fn of(cfg: &SharepointConfig) -> Self {
        let tenant = cfg.tenant_or_default();
        if cfg.test_base.is_empty() {
            Self {
                auth: format!("https://login.microsoftonline.com/{tenant}/oauth2/v2.0/authorize"),
                token: format!("https://login.microsoftonline.com/{tenant}/oauth2/v2.0/token"),
                api: "https://graph.microsoft.com/v1.0".into(),
            }
        } else {
            let b = cfg.test_base.trim_end_matches('/');
            Self {
                auth: format!("{b}/{tenant}/oauth2/v2.0/authorize"),
                token: format!("{b}/{tenant}/oauth2/v2.0/token"),
                api: format!("{b}/v1.0"),
            }
        }
    }
}

pub(crate) struct Microsoft {
    http: reqwest::Client,
    client_id: String,
    client_secret: String,
    auth: String,
    token: String,
    api: String,
}

/// A folder of a drive, the way the link stores it: `<drive id>|<item id>`.
pub(crate) fn pack(drive: &str, item: &str) -> String {
    format!("{drive}|{item}")
}

pub(crate) fn unpack(folder: &str) -> Option<(&str, &str)> {
    folder.split_once('|').filter(|(d, i)| !d.is_empty() && !i.is_empty())
}

impl Microsoft {
    pub(crate) fn new(cfg: &SharepointConfig) -> Result<Self, Failure> {
        let Endpoints { auth, token, api } = Endpoints::of(cfg);
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| Failure::Other(format!("cannot build the Microsoft client: {e}")))?;
        Ok(Self {
            http,
            client_id: cfg.client_id.trim().to_string(),
            client_secret: cfg.client_secret.expose().to_string(),
            auth,
            token,
            api,
        })
    }

    pub(crate) fn authorize_url(&self, redirect_uri: &str, state: &str) -> String {
        let mut url = url::Url::parse(&self.auth).expect("a constant or loopback URL");
        url.query_pairs_mut()
            .append_pair("client_id", &self.client_id)
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("response_type", "code")
            .append_pair("response_mode", "query")
            .append_pair("scope", SCOPE)
            .append_pair("prompt", "select_account")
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
                    last = format!("Microsoft answered {}", r.status().as_u16());
                }
                Ok(r) => return Ok(r),
                Err(e) => last = format!("Microsoft is unreachable: {}", e.without_url()),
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
        } else if matches!(status.as_u16(), 401 | 403 | 404) {
            Err(if status.as_u16() == 401 { Failure::Revoked } else { Failure::NotFound })
        } else {
            Err(Failure::Other(format!("Microsoft answered {}", status.as_u16())))
        }
    }

    pub(crate) async fn exchange(&self, code: &str, redirect_uri: &str) -> Result<Tokens, Failure> {
        let form = [
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("client_id", self.client_id.as_str()),
            ("client_secret", self.client_secret.as_str()),
            ("scope", SCOPE),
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
            ("scope", SCOPE),
        ];
        let v = Self::json(self.send(|| self.http.post(&self.token).form(&form)).await?).await?;
        v["access_token"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| Failure::Other("no access token".into()))
    }

    /// The address of the person: her mail, else her user name.
    pub(crate) async fn email(&self, access: &str) -> Result<String, Failure> {
        let url = format!("{}/me", self.api);
        let r = self
            .send(|| {
                self.http
                    .get(&url)
                    .bearer_auth(access)
                    .query(&[("$select", "mail,userPrincipalName")])
            })
            .await?;
        let v = Self::json(r).await?;
        v["mail"]
            .as_str()
            .or_else(|| v["userPrincipalName"].as_str())
            .map(|e| e.to_ascii_lowercase())
            .ok_or_else(|| Failure::Other("Microsoft gave no address".into()))
    }

    /// The folder a SharePoint address points at: its packed identifier and its name.
    pub(crate) async fn resolve(
        &self,
        access: &str,
        address: &str,
    ) -> Result<(String, Entry), Failure> {
        let share = format!(
            "u!{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(address.as_bytes())
        );
        let url = format!("{}/shares/{share}/driveItem", self.api);
        let r = self
            .send(|| {
                self.http
                    .get(&url)
                    .bearer_auth(access)
                    .query(&[("$select", "id,name,size,folder,file,eTag,cTag,parentReference")])
            })
            .await?;
        let v = Self::json(r).await?;
        let drive = v["parentReference"]["driveId"]
            .as_str()
            .ok_or_else(|| Failure::Other("unreadable answer".into()))?;
        let entry = Entry::of(&v).ok_or_else(|| Failure::Other("unreadable answer".into()))?;
        Ok((pack(drive, &entry.id), entry))
    }

    pub(crate) async fn entry(&self, access: &str, folder: &str) -> Result<Entry, Failure> {
        let (drive, item) = unpack(folder).ok_or(Failure::NotFound)?;
        let url = format!("{}/drives/{drive}/items/{item}", self.api);
        let r = self
            .send(|| {
                self.http
                    .get(&url)
                    .bearer_auth(access)
                    .query(&[("$select", "id,name,size,folder,file,eTag,cTag")])
            })
            .await?;
        Entry::of(&Self::json(r).await?).ok_or_else(|| Failure::Other("unreadable answer".into()))
    }

    /// One page of the children of a folder. `page` is the address Microsoft gave for the next
    /// page; it is followed only when it stays on the Graph host, so the token never leaves.
    pub(crate) async fn children(
        &self,
        access: &str,
        folder: &str,
        page: Option<&str>,
    ) -> Result<(Vec<Entry>, Option<String>), Failure> {
        let url = match page {
            Some(next) => {
                let same_host = |a: &str, b: &str| {
                    let host = |u: &str| {
                        url::Url::parse(u).ok().and_then(|u| u.host_str().map(str::to_string))
                    };
                    host(a).is_some() && host(a) == host(b)
                };
                if !same_host(next, &self.api) {
                    return Err(Failure::Other("an unexpected next page address".into()));
                }
                next.to_string()
            }
            None => {
                let (drive, item) = unpack(folder).ok_or(Failure::NotFound)?;
                format!("{}/drives/{drive}/items/{item}/children", self.api)
            }
        };
        let r = self
            .send(|| {
                let req = self.http.get(&url).bearer_auth(access);
                if page.is_some() {
                    req
                } else {
                    req.query(&[("$select", "id,name,size,folder,file,eTag,cTag"), ("$top", "200")])
                }
            })
            .await?;
        let v = Self::json(r).await?;
        let files = v["value"].as_array().map(|a| a.iter().filter_map(Entry::of).collect());
        Ok((files.unwrap_or_default(), v["@odata.nextLink"].as_str().map(str::to_string)))
    }

    /// The bytes of a file. Graph answers a redirect to a pre authorized address, which is fetched
    /// without the token.
    pub(crate) async fn download(
        &self,
        access: &str,
        folder: &str,
        id: &str,
        cap: usize,
    ) -> Result<Vec<u8>, Failure> {
        let (drive, _) = unpack(folder).ok_or(Failure::NotFound)?;
        let url = format!("{}/drives/{drive}/items/{id}/content", self.api);
        let r = self.send(|| self.http.get(&url).bearer_auth(access)).await?;
        let r = if r.status().is_redirection() {
            let target = r
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|l| url::Url::parse(l).ok())
                .filter(|u| u.scheme() == "https" || u.scheme() == "http")
                .ok_or_else(|| Failure::Other("an unreadable download address".into()))?;
            self.send(|| self.http.get(target.clone())).await?
        } else {
            r
        };
        let status = r.status();
        if status.is_success() {
            return Self::read(r, cap).await;
        }
        Err(if matches!(status.as_u16(), 403 | 404) {
            Failure::NotFound
        } else {
            Failure::Other(format!("Microsoft answered {}", status.as_u16()))
        })
    }
}

/// `Some(address)` when `input` is an `https` address on a SharePoint host, else `None`: the
/// address is sent to Microsoft as it is, so only the host and the scheme are judged here.
pub(crate) fn sharepoint_address(input: &str) -> Option<String> {
    let url = url::Url::parse(input.trim()).ok()?;
    let host = url.host_str()?.to_ascii_lowercase();
    let on_sharepoint = HOST_SUFFIXES.iter().any(|s| host.ends_with(s) && host.len() > s.len());
    (url.scheme() == "https" && on_sharepoint && url.username().is_empty()).then(|| url.to_string())
}
