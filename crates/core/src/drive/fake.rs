//! A stand in for Google on the loopback interface (SPEC-0137 DEC-003): the OAuth token and
//! userinfo endpoints and the read calls of Drive v3, with switches to make it misbehave.

use axum::Json;
use axum::extract::{Form, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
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
    let mut v =
        json!({"id": f.id, "name": f.name, "mimeType": f.mime, "version": f.version.to_string()});
    if f.mime != FOLDER && !f.mime.starts_with("application/vnd.google-apps.") {
        v["size"] = json!(f.content.len().to_string());
        v["md5Checksum"] = json!(digest(&f.content));
    }
    v
}

fn denied(headers: &HeaderMap) -> bool {
    !headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("Bearer at-"))
}

/// The call is logged, then refused when a failure was asked for.
fn gate(g: &mut G, headers: &HeaderMap, call: String) -> Option<Response> {
    g.calls.push(call);
    if denied(headers) {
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
            Json(json!({"access_token": "at-refreshed", "expires_in": 3600})).into_response()
        }
        _ => bad(),
    }
}

async fn userinfo(State(s): State<S>, headers: HeaderMap) -> Response {
    let g = s.lock().unwrap();
    if denied(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(json!({"email": g.email})).into_response()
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
        Some(f) if media => f.content.clone().into_response(),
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

async fn list(
    State(s): State<S>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let mut g = s.lock().unwrap();
    let query = q.get("q").cloned().unwrap_or_default();
    let parent = query.split('\'').nth(1).unwrap_or_default().to_string();
    if let Some(r) = gate(&mut g, &headers, format!("list:{parent}")) {
        return r;
    }
    let mut kids: Vec<&F> = g.files.iter().filter(|f| f.parent == parent && !f.trashed).collect();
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
        }));
        let app = axum::Router::new()
            .route("/token", post(token))
            .route("/userinfo", get(userinfo))
            .route("/drive/v3/files", get(list))
            .route("/drive/v3/files/{id}", get(one))
            .route("/drive/v3/files/{id}/export", get(export))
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
