//! A stand in for Microsoft on the loopback interface (SPEC-0144): the token endpoint and the
//! few Graph calls the client makes, with switches to make it misbehave.

use axum::Json;
use axum::extract::{Form, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use base64::Engine;
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

pub(crate) const REFRESH: &str = "rt-secret-refresh-token-1234";
pub(crate) const DEVICE_CODE: &str = "dev-code-1";
pub(crate) const USER_CODE: &str = "ABCD-EFGH";
pub(crate) const DRIVE: &str = "b!drive1";

#[derive(Clone)]
pub(crate) struct Node {
    pub id: String,
    pub name: String,
    pub is_folder: bool,
    pub parent: String,
    pub content: Vec<u8>,
    /// Changes when the content changes; the content hash is what the sync compares.
    pub hashed: bool,
}

pub(crate) struct M {
    pub nodes: Vec<Node>,
    /// The address a person pastes, to the item it names.
    pub shares: HashMap<String, String>,
    pub email: String,
    pub mail_missing: bool,
    pub revoked: HashSet<String>,
    pub no_refresh: bool,
    /// The next this many polls of the device code answer `authorization_pending`.
    pub pending_polls: u32,
    /// The person refuses the sign in.
    pub denied: bool,
    /// The device code request itself is refused (a tenant that blocks the client).
    pub device_refused: bool,
    pub device_expires_in: u64,
    pub no_id_token: bool,
    pub client_ids: Vec<String>,
    pub page_size: usize,
    /// The next this many Graph calls answer `fail_status`.
    pub fail_next: u32,
    pub fail_status: u16,
    pub calls: Vec<String>,
    pub valid: HashSet<String>,
    pub issued: u32,
    /// The next page address points at another host.
    pub evil_next: bool,
    /// Whether a download address was fetched with an `Authorization` header.
    pub token_sent_to_download: bool,
    pub scopes: Vec<String>,
}

pub(crate) struct FakeMicrosoft {
    pub base: String,
    pub m: Arc<Mutex<M>>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for FakeMicrosoft {
    fn drop(&mut self) {
        self.server.abort();
    }
}

type S = (Arc<Mutex<M>>, String);

fn sha1(data: &[u8]) -> String {
    hex::encode(Sha1::digest(data)).to_uppercase()
}

fn meta(n: &Node) -> Value {
    let mut v = json!({"id": n.id, "name": n.name, "parentReference": {"driveId": DRIVE}});
    if n.is_folder {
        v["folder"] = json!({"childCount": 0});
    } else {
        v["size"] = json!(n.content.len());
        v["eTag"] = json!(format!("\"{{{}}},{}\"", n.id, n.content.len()));
        v["file"] =
            if n.hashed { json!({"hashes": {"sha1Hash": sha1(&n.content)}}) } else { json!({}) };
        v["cTag"] = json!(format!("c:{}:{}", n.id, sha1(&n.content)));
    }
    v
}

fn denied(m: &M, headers: &HeaderMap) -> bool {
    let Some(token) = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
    else {
        return true;
    };
    !token.starts_with("at-") || (!m.valid.is_empty() && !m.valid.contains(token))
}

fn gate(m: &mut M, headers: &HeaderMap, call: String) -> Option<Response> {
    m.calls.push(call);
    if denied(m, headers) {
        return Some(StatusCode::UNAUTHORIZED.into_response());
    }
    if m.fail_next > 0 {
        m.fail_next -= 1;
        return Some(StatusCode::from_u16(m.fail_status).unwrap().into_response());
    }
    None
}

async fn token(State((s, _)): State<S>, Form(f): Form<HashMap<String, String>>) -> Response {
    let mut m = s.lock().unwrap();
    m.calls.push(format!("token:{}", f.get("grant_type").cloned().unwrap_or_default()));
    if let Some(scope) = f.get("scope") {
        m.scopes.push(scope.clone());
    }
    if let Some(id) = f.get("client_id") {
        m.client_ids.push(id.clone());
    }
    let bad = || (StatusCode::BAD_REQUEST, Json(json!({"error": "invalid_grant"}))).into_response();
    match f.get("grant_type").map(String::as_str) {
        Some("urn:ietf:params:oauth:grant-type:device_code") => {
            if f.get("device_code").map(String::as_str) != Some(DEVICE_CODE) {
                return bad();
            }
            if m.denied {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": "authorization_declined",
                                "error_description": "The user declined.\r\nTrace id: x"})),
                )
                    .into_response();
            }
            if m.pending_polls > 0 {
                m.pending_polls -= 1;
                return (StatusCode::BAD_REQUEST, Json(json!({"error": "authorization_pending"})))
                    .into_response();
            }
            m.valid.insert("at-first".into());
            let mut v = json!({"access_token": "at-first", "expires_in": 3600});
            if !m.no_refresh {
                v["refresh_token"] = json!(REFRESH);
            }
            if !m.no_id_token {
                let claims = json!({"preferred_username": m.email});
                let b64 = |b: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b);
                v["id_token"] = json!(format!(
                    "{}.{}.sig",
                    b64(b"{\"alg\":\"none\"}"),
                    b64(claims.to_string().as_bytes())
                ));
            }
            Json(v).into_response()
        }
        Some("refresh_token") => {
            let t = f.get("refresh_token").cloned().unwrap_or_default();
            if t != REFRESH || m.revoked.contains(&t) {
                return bad();
            }
            m.issued += 1;
            let token = format!("at-refreshed-{}", m.issued);
            m.valid.insert(token.clone());
            Json(json!({"access_token": token, "expires_in": 3600})).into_response()
        }
        _ => bad(),
    }
}

async fn devicecode(State((s, _)): State<S>, Form(f): Form<HashMap<String, String>>) -> Response {
    let mut m = s.lock().unwrap();
    m.calls.push("devicecode".into());
    if let Some(id) = f.get("client_id") {
        m.client_ids.push(id.clone());
    }
    if let Some(scope) = f.get("scope") {
        m.scopes.push(scope.clone());
    }
    if m.device_refused {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "unauthorized_client",
                        "error_description": "AADSTS7000112: application is disabled.\r\nTrace id: x"})),
        )
            .into_response();
    }
    Json(json!({"device_code": DEVICE_CODE, "user_code": USER_CODE,
                "verification_uri": "https://microsoft.com/devicelogin",
                "expires_in": m.device_expires_in, "interval": 0}))
    .into_response()
}

async fn me(State((s, _)): State<S>, headers: HeaderMap) -> Response {
    let mut m = s.lock().unwrap();
    if let Some(r) = gate(&mut m, &headers, "me".into()) {
        return r;
    }
    if m.mail_missing {
        return Json(json!({"mail": null, "userPrincipalName": m.email})).into_response();
    }
    Json(json!({"mail": m.email, "userPrincipalName": "upn@example.com"})).into_response()
}

async fn share(State((s, _)): State<S>, headers: HeaderMap, Path(share): Path<String>) -> Response {
    let mut m = s.lock().unwrap();
    if let Some(r) = gate(&mut m, &headers, "share".into()) {
        return r;
    }
    let Some(encoded) = share.strip_prefix("u!") else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Ok(raw) = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(encoded) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let address = String::from_utf8_lossy(&raw).to_string();
    match m.shares.get(&address).and_then(|id| m.nodes.iter().find(|n| &n.id == id)) {
        Some(n) => Json(meta(n)).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn item(
    State((s, _)): State<S>,
    headers: HeaderMap,
    Path((_drive, id)): Path<(String, String)>,
) -> Response {
    let mut m = s.lock().unwrap();
    if let Some(r) = gate(&mut m, &headers, format!("meta:{id}")) {
        return r;
    }
    match m.nodes.iter().find(|n| n.id == id) {
        Some(n) => Json(meta(n)).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn children(
    State((s, base)): State<S>,
    headers: HeaderMap,
    Path((drive, id)): Path<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let mut m = s.lock().unwrap();
    if let Some(r) = gate(&mut m, &headers, format!("children:{id}")) {
        return r;
    }
    let all: Vec<Value> = m.nodes.iter().filter(|n| n.parent == id).map(meta).collect();
    let skip: usize = q.get("$skiptoken").and_then(|v| v.parse().ok()).unwrap_or(0);
    let size = if m.page_size == 0 { all.len().max(1) } else { m.page_size };
    let page: Vec<Value> = all.iter().skip(skip).take(size).cloned().collect();
    let mut v = json!({"value": page});
    if skip + size < all.len() {
        let host = if m.evil_next { "http://evil.example".to_string() } else { base };
        v["@odata.nextLink"] = json!(format!(
            "{host}/v1.0/drives/{drive}/items/{id}/children?$skiptoken={}",
            skip + size
        ));
    }
    Json(v).into_response()
}

async fn content(
    State((s, base)): State<S>,
    headers: HeaderMap,
    Path((_drive, id)): Path<(String, String)>,
) -> Response {
    let mut m = s.lock().unwrap();
    if let Some(r) = gate(&mut m, &headers, format!("download:{id}")) {
        return r;
    }
    match m.nodes.iter().find(|n| n.id == id && !n.is_folder) {
        Some(_) => {
            (StatusCode::FOUND, [(header::LOCATION, format!("{base}/dl/{id}"))]).into_response()
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// The pre authorized address: it must never see the access token.
async fn pre_authorized(
    State((s, _)): State<S>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let mut m = s.lock().unwrap();
    m.calls.push(format!("predownload:{id}"));
    if headers.contains_key("authorization") {
        m.token_sent_to_download = true;
    }
    match m.nodes.iter().find(|n| n.id == id) {
        Some(n) => n.content.clone().into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

impl FakeMicrosoft {
    pub(crate) async fn start() -> Self {
        let m = Arc::new(Mutex::new(M {
            nodes: vec![Node {
                id: "root-item".into(),
                name: "Team folder".into(),
                is_folder: true,
                parent: String::new(),
                content: Vec::new(),
                hashed: true,
            }],
            shares: HashMap::new(),
            email: "Alice@Example.com".into(),
            mail_missing: false,
            revoked: HashSet::new(),
            no_refresh: false,
            pending_polls: 0,
            denied: false,
            device_refused: false,
            device_expires_in: 900,
            no_id_token: false,
            client_ids: Vec::new(),
            page_size: 0,
            fail_next: 0,
            fail_status: 503,
            calls: Vec::new(),
            valid: HashSet::new(),
            issued: 0,
            evil_next: false,
            token_sent_to_download: false,
            scopes: Vec::new(),
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = axum::Router::new()
            .route("/{tenant}/oauth2/v2.0/devicecode", post(devicecode))
            .route("/{tenant}/oauth2/v2.0/token", post(token))
            .route("/v1.0/me", get(me))
            .route("/v1.0/shares/{share}/driveItem", get(share))
            .route("/v1.0/drives/{drive}/items/{id}", get(item))
            .route("/v1.0/drives/{drive}/items/{id}/children", get(children))
            .route("/v1.0/drives/{drive}/items/{id}/content", get(content))
            .route("/dl/{id}", get(pre_authorized))
            .with_state((m.clone(), base.clone()));
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.ok();
        });
        Self { base, m, server }
    }

    /// Adds a file under `parent`.
    pub(crate) fn file(&self, id: &str, name: &str, parent: &str, content: &[u8]) {
        self.m.lock().unwrap().nodes.push(Node {
            id: id.into(),
            name: name.into(),
            is_folder: false,
            parent: parent.into(),
            content: content.to_vec(),
            hashed: true,
        });
    }

    pub(crate) fn folder(&self, id: &str, name: &str, parent: &str) {
        self.m.lock().unwrap().nodes.push(Node {
            id: id.into(),
            name: name.into(),
            is_folder: true,
            parent: parent.into(),
            content: Vec::new(),
            hashed: true,
        });
    }

    pub(crate) fn set_content(&self, id: &str, content: &[u8]) {
        let mut m = self.m.lock().unwrap();
        m.nodes.iter_mut().find(|n| n.id == id).unwrap().content = content.to_vec();
    }

    pub(crate) fn remove(&self, id: &str) {
        self.m.lock().unwrap().nodes.retain(|n| n.id != id);
    }

    /// An address a person may paste for the item `id`.
    pub(crate) fn share(&self, address: &str, id: &str) {
        self.m.lock().unwrap().shares.insert(address.into(), id.into());
    }

    /// How many calls began with `prefix`.
    pub(crate) fn count(&self, prefix: &str) -> usize {
        self.m.lock().unwrap().calls.iter().filter(|c| c.starts_with(prefix)).count()
    }
}
