//! A stand in for Google on the loopback interface (SPEC-0137 DEC-003): the OAuth token and
//! userinfo endpoints and the read calls of Drive v3, with switches to make it misbehave.

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Form, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

pub(crate) const GOOD_CODE: &str = "good-code";
pub(crate) const REFRESH: &str = "rt-secret-refresh-token-1234";
pub(crate) const CLIENT_SECRET: &str = "fake-client-secret-abcd";
pub(crate) const FOLDER: &str = "application/vnd.google-apps.folder";
pub(crate) const DOC: &str = "application/vnd.google-apps.document";

#[derive(Clone)]
pub(crate) struct F {
    pub id: String,
    pub name: String,
    pub mime: String,
    pub parent: String,
    pub content: Vec<u8>,
    pub trashed: bool,
    pub version: u64,
}

pub(crate) struct G {
    pub files: Vec<F>,
    pub email: String,
    pub revoked: HashSet<String>,
    pub no_refresh: bool,
    pub page_size: usize,
    /// The next this many Drive calls answer `fail_status`.
    pub fail_next: u32,
    pub fail_status: u16,
    pub calls: Vec<String>,
    /// Access tokens Google would accept; empty means every `at-` token (the sync tests).
    pub valid: HashSet<String>,
    pub issued: u32,
    /// Uploads answer `storageQuotaExceeded`.
    pub full: bool,
    pub next_id: u32,
}

pub(crate) struct FakeGoogle {
    pub base: String,
    pub g: Arc<Mutex<G>>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for FakeGoogle {
    fn drop(&mut self) {
        self.server.abort();
    }
}

type S = Arc<Mutex<G>>;

fn digest(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))[..32].to_string()
}

fn meta(f: &F) -> Value {
    let mut v = json!({"id": f.id, "name": f.name, "mimeType": f.mime,
        "version": f.version.to_string(), "modifiedTime": "2026-01-01T00:00:00.000Z"});
    if f.mime != FOLDER && !f.mime.starts_with("application/vnd.google-apps.") {
        v["size"] = json!(f.content.len().to_string());
        v["md5Checksum"] = json!(digest(&f.content));
    }
    v
}

fn denied(g: &G, headers: &HeaderMap) -> bool {
    let Some(token) = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
    else {
        return true;
    };
    !token.starts_with("at-") || (!g.valid.is_empty() && !g.valid.contains(token))
}

/// The call is logged, then refused when a failure was asked for.
fn gate(g: &mut G, headers: &HeaderMap, call: String) -> Option<Response> {
    g.calls.push(call);
    if denied(g, headers) {
        return Some(StatusCode::UNAUTHORIZED.into_response());
    }
    if g.fail_next > 0 {
        g.fail_next -= 1;
        return Some(StatusCode::from_u16(g.fail_status).unwrap().into_response());
    }
    None
}

async fn token(State(s): State<S>, Form(f): Form<HashMap<String, String>>) -> Response {
    let mut g = s.lock().unwrap();
    g.calls.push(format!("token:{}", f.get("grant_type").cloned().unwrap_or_default()));
    if f.get("client_secret").map(String::as_str) != Some(CLIENT_SECRET) {
        return (StatusCode::UNAUTHORIZED, Json(json!({"error": "invalid_client"})))
            .into_response();
    }
    let bad = || (StatusCode::BAD_REQUEST, Json(json!({"error": "invalid_grant"}))).into_response();
    match f.get("grant_type").map(String::as_str) {
        Some("authorization_code") if f.get("code").map(String::as_str) == Some(GOOD_CODE) => {
            g.valid.insert("at-first".into());
            let mut v = json!({"access_token": "at-first", "expires_in": 3600});
            if !g.no_refresh {
                v["refresh_token"] = json!(REFRESH);
            }
            Json(v).into_response()
        }
        Some("refresh_token") => {
            let t = f.get("refresh_token").cloned().unwrap_or_default();
            if t != REFRESH || g.revoked.contains(&t) {
                return bad();
            }
            g.issued += 1;
            let token = format!("at-refreshed-{}", g.issued);
            g.valid.insert(token.clone());
            Json(json!({"access_token": token, "expires_in": 3600})).into_response()
        }
        _ => bad(),
    }
}

async fn userinfo(State(s): State<S>, headers: HeaderMap) -> Response {
    let g = s.lock().unwrap();
    if denied(&g, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(json!({"email": g.email})).into_response()
}

/// `bytes=a-b` as an inclusive range, clamped to the content.
fn byte_range(headers: &HeaderMap, len: usize) -> Option<(usize, usize)> {
    let v = headers.get("range")?.to_str().ok()?.strip_prefix("bytes=")?;
    let (a, b) = v.split_once('-')?;
    let start: usize = a.parse().ok()?;
    let end = b.parse::<usize>().map_or(len.saturating_sub(1), |e| e.min(len.saturating_sub(1)));
    (start <= end && start < len).then_some((start, end))
}

async fn one(
    State(s): State<S>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let mut g = s.lock().unwrap();
    let media = q.get("alt").is_some_and(|a| a == "media");
    if let Some(r) =
        gate(&mut g, &headers, format!("{}:{id}", if media { "download" } else { "meta" }))
    {
        return r;
    }
    match g.files.iter().find(|f| f.id == id && !f.trashed) {
        None => StatusCode::NOT_FOUND.into_response(),
        Some(f) if media => match byte_range(&headers, f.content.len()) {
            Some((a, b)) => {
                (StatusCode::PARTIAL_CONTENT, f.content[a..=b].to_vec()).into_response()
            }
            None if headers.contains_key("range") => {
                StatusCode::RANGE_NOT_SATISFIABLE.into_response()
            }
            None => f.content.clone().into_response(),
        },
        Some(f) => Json(meta(f)).into_response(),
    }
}

async fn export(
    State(s): State<S>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let mut g = s.lock().unwrap();
    let mime = q.get("mimeType").cloned().unwrap_or_default();
    if let Some(r) = gate(&mut g, &headers, format!("export:{id}:{mime}")) {
        return r;
    }
    match g.files.iter().find(|f| f.id == id) {
        None => StatusCode::NOT_FOUND.into_response(),
        Some(f) => format!("EXPORT {} v{} {mime}", f.id, f.version).into_response(),
    }
}

/// The three conditions the clients send: `'P' in parents`, `name='X'` and `mimeType='M'`.
fn parse_q(q: &str) -> (String, Option<String>, Option<String>) {
    let quoted_after = |key: &str| {
        let at = q.find(key)? + key.len();
        let mut out = String::new();
        let mut chars = q[at..].chars();
        while let Some(c) = chars.next() {
            match c {
                '\\' => out.extend(chars.next()),
                '\'' => return Some(out),
                c => out.push(c),
            }
        }
        None
    };
    let parent = q
        .find("' in parents")
        .and_then(|end| q[..end].rfind('\'').map(|start| q[start + 1..end].to_string()))
        .unwrap_or_default();
    (parent, quoted_after("name='"), quoted_after("mimeType='"))
}

fn fresh_id(g: &mut G) -> String {
    g.next_id += 1;
    format!("gf-{:06}", g.next_id)
}

async fn create_folder(State(s): State<S>, headers: HeaderMap, body: Bytes) -> Response {
    let mut g = s.lock().unwrap();
    if let Some(r) = gate(&mut g, &headers, "create-folder".into()) {
        return r;
    }
    let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let id = fresh_id(&mut g);
    let parent = v["parents"][0].as_str().unwrap_or("root").to_string();
    g.files.push(F {
        id: id.clone(),
        name: v["name"].as_str().unwrap_or_default().into(),
        mime: v["mimeType"].as_str().unwrap_or(FOLDER).into(),
        parent,
        content: vec![],
        trashed: false,
        version: 1,
    });
    let f = g.files.last().unwrap();
    Json(meta(f)).into_response()
}

/// The two parts of a `multipart/related` upload: metadata JSON, then the bytes.
fn related_parts(headers: &HeaderMap, body: &[u8]) -> Option<(Value, Vec<u8>)> {
    let ct = headers.get("content-type")?.to_str().ok()?;
    let boundary = ct.split("boundary=").nth(1)?.trim_matches('"').to_string();
    let delim = format!("--{boundary}").into_bytes();
    let mut parts: Vec<&[u8]> = Vec::new();
    let mut from = 0;
    let mut at = Vec::new();
    while let Some(i) = body[from..].windows(delim.len()).position(|w| w == delim.as_slice()) {
        at.push(from + i);
        from += i + delim.len();
    }
    for pair in at.windows(2) {
        let seg = &body[pair[0] + delim.len()..pair[1]];
        let split = seg.windows(4).position(|w| w == b"\r\n\r\n")?;
        let data = &seg[split + 4..];
        parts.push(data.strip_suffix(b"\r\n").unwrap_or(data));
    }
    let meta: Value = serde_json::from_slice(parts.first()?).ok()?;
    Some((meta, parts.get(1)?.to_vec()))
}

async fn upload_create(State(s): State<S>, headers: HeaderMap, body: Bytes) -> Response {
    let mut g = s.lock().unwrap();
    if let Some(r) = gate(&mut g, &headers, "upload-create".into()) {
        return r;
    }
    if g.full {
        let e = json!({"error": {"errors": [{"reason": "storageQuotaExceeded"}]}});
        return (StatusCode::FORBIDDEN, Json(e)).into_response();
    }
    let Some((m, content)) = related_parts(&headers, &body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let parent = m["parents"][0].as_str().unwrap_or("root");
    if parent != "root" && !g.files.iter().any(|f| f.id == parent) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let id = fresh_id(&mut g);
    g.files.push(F {
        id,
        name: m["name"].as_str().unwrap_or_default().into(),
        mime: "application/octet-stream".into(),
        parent: m["parents"][0].as_str().unwrap_or("root").into(),
        content,
        trashed: false,
        version: 1,
    });
    Json(meta(g.files.last().unwrap())).into_response()
}

async fn upload_update(
    State(s): State<S>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let mut g = s.lock().unwrap();
    if let Some(r) = gate(&mut g, &headers, format!("upload-update:{id}")) {
        return r;
    }
    if g.full {
        let e = json!({"error": {"errors": [{"reason": "storageQuotaExceeded"}]}});
        return (StatusCode::FORBIDDEN, Json(e)).into_response();
    }
    match g.files.iter_mut().find(|f| f.id == id) {
        None => StatusCode::NOT_FOUND.into_response(),
        Some(f) => {
            f.content = body.to_vec();
            f.version += 1;
            Json(meta(f)).into_response()
        }
    }
}

async fn delete_file(State(s): State<S>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let mut g = s.lock().unwrap();
    if let Some(r) = gate(&mut g, &headers, format!("delete:{id}")) {
        return r;
    }
    let before = g.files.len();
    g.files.retain(|f| f.id != id && f.parent != id);
    if g.files.len() == before {
        StatusCode::NOT_FOUND.into_response()
    } else {
        StatusCode::NO_CONTENT.into_response()
    }
}

async fn list(
    State(s): State<S>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let mut g = s.lock().unwrap();
    let query = q.get("q").cloned().unwrap_or_default();
    let (parent, name, mime) = parse_q(&query);
    if let Some(r) = gate(&mut g, &headers, format!("list:{parent}")) {
        return r;
    }
    let mut kids: Vec<&F> = g
        .files
        .iter()
        .filter(|f| {
            f.parent == parent
                && !f.trashed
                && name.as_ref().is_none_or(|n| &f.name == n)
                && mime.as_ref().is_none_or(|m| &f.mime == m)
        })
        .collect();
    kids.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
    let start: usize = q.get("pageToken").and_then(|t| t.parse().ok()).unwrap_or(0);
    let page: Vec<Value> = kids.iter().skip(start).take(g.page_size).map(|f| meta(f)).collect();
    let mut out = json!({"files": page});
    if start + g.page_size < kids.len() {
        out["nextPageToken"] = json!((start + g.page_size).to_string());
    }
    Json(out).into_response()
}

impl FakeGoogle {
    pub async fn start() -> Self {
        let g = Arc::new(Mutex::new(G {
            files: vec![],
            email: "Alice@Gmail.com".into(),
            revoked: HashSet::new(),
            no_refresh: false,
            page_size: 2,
            fail_next: 0,
            fail_status: 429,
            calls: vec![],
            valid: HashSet::new(),
            issued: 0,
            full: false,
            next_id: 0,
        }));
        let app = axum::Router::new()
            .route("/token", post(token))
            .route("/userinfo", get(userinfo))
            .route("/drive/v3/files", get(list).post(create_folder))
            .route("/drive/v3/files/{id}", get(one).delete(delete_file))
            .route("/upload/drive/v3/files", post(upload_create))
            .route("/upload/drive/v3/files/{id}", patch(upload_update))
            .route("/drive/v3/files/{id}/export", get(export))
            .layer(axum::extract::DefaultBodyLimit::disable())
            .with_state(g.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let me = Self { base, g, server };
        me.folder("root-folder-id", "Shared", "");
        me
    }

    fn add(&self, id: &str, name: &str, mime: &str, parent: &str, content: &[u8]) {
        self.g.lock().unwrap().files.push(F {
            id: id.into(),
            name: name.into(),
            mime: mime.into(),
            parent: parent.into(),
            content: content.to_vec(),
            trashed: false,
            version: 1,
        });
    }

    pub fn folder(&self, id: &str, name: &str, parent: &str) {
        self.add(id, name, FOLDER, parent, b"");
    }

    pub fn file(&self, id: &str, name: &str, parent: &str, content: &[u8]) {
        self.add(id, name, "application/octet-stream", parent, content);
    }

    pub fn native(&self, id: &str, name: &str, parent: &str, mime: &str) {
        self.add(id, name, mime, parent, b"");
    }

    pub fn change(&self, id: &str, content: &[u8]) {
        let mut g = self.g.lock().unwrap();
        let f = g.files.iter_mut().find(|f| f.id == id).unwrap();
        f.content = content.to_vec();
        f.version += 1;
    }

    pub fn trash(&self, id: &str) {
        self.g.lock().unwrap().files.iter_mut().find(|f| f.id == id).unwrap().trashed = true;
    }

    pub fn remove(&self, id: &str) {
        self.g.lock().unwrap().files.retain(|f| f.id != id);
    }

    pub fn calls(&self, prefix: &str) -> usize {
        self.g.lock().unwrap().calls.iter().filter(|c| c.starts_with(prefix)).count()
    }
}
