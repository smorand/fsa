//! A stand-in for the doco job service, for the tests of SPEC-0127: the routes
//! the client uses, an in memory job table the test drives, and a log of every
//! request so a test can count the calls (`/result` exactly once per job).

use axum::Router;
use axum::extract::{Multipart, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub(crate) struct FakeJob {
    pub id: String,
    pub state: String,
    pub reason: Option<String>,
    pub submitted_at: String,
    pub name: String,
    pub markdown: String,
    pub files: BTreeMap<String, Vec<u8>>,
    pub manifest: Value,
    /// What `/result` answers instead of 200 (410 after a purge).
    pub result_status: Option<u16>,
}

#[derive(Default)]
pub(crate) struct Inner {
    pub jobs: Vec<FakeJob>,
    pub log: Vec<String>,
    pub tokens_seen: Vec<Option<String>>,
    pub next: u32,
    /// A `POST /jobs` with a `wait` answers 200 and a Completed job at once.
    pub finish_on_wait: bool,
    /// Every request answers this status (a service in trouble).
    pub fail_all: Option<u16>,
    /// The list answers this status only.
    pub fail_list: Option<u16>,
    /// A job reported by the list is hidden from it (to force the single GET).
    pub hide_from_list: Vec<String>,
    /// `page_size` the last list call asked for.
    pub page_sizes: Vec<usize>,
    pub require_token: Option<(String, String)>,
    /// The body of a `POST /jobs` is answered with this status instead.
    pub post_status: Option<(u16, String)>,
    /// The last `wait` form value of a post.
    pub waits: Vec<Option<String>>,
    pub post_bodies: Vec<usize>,
}

pub(crate) struct FakeDoco {
    pub base: String,
    pub inner: Arc<Mutex<Inner>>,
    task: tokio::task::JoinHandle<()>,
}

type Shared = Arc<Mutex<Inner>>;

impl FakeDoco {
    pub async fn start() -> Self {
        let inner: Shared = Arc::default();
        let app = Router::new()
            .route("/api/v1/jobs", post(post_job).get(list_jobs))
            .route("/api/v1/jobs/{id}", get(get_job))
            .route("/api/v1/jobs/{id}/result", get(get_result))
            .route("/api/v1/jobs/{id}/files/{*path}", get(get_file))
            .with_state(inner.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self { base: format!("http://127.0.0.1:{port}/api/v1"), inner, task }
    }

    /// The address of a service that is not there: a closed port.
    pub async fn dead_base() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        drop(listener);
        format!("http://127.0.0.1:{port}/api/v1")
    }

    pub fn stop(&self) {
        self.task.abort();
    }

    pub fn set_state(&self, id: &str, state: &str, reason: Option<&str>) {
        let mut g = self.inner.lock().unwrap();
        let job = g.jobs.iter_mut().find(|j| j.id == id).expect("a known job");
        job.state = state.to_string();
        job.reason = reason.map(str::to_string);
    }

    pub fn with_job(&self, id: &str, f: impl FnOnce(&mut FakeJob)) {
        let mut g = self.inner.lock().unwrap();
        f(g.jobs.iter_mut().find(|j| j.id == id).expect("a known job"));
    }

    pub fn ids(&self) -> Vec<String> {
        self.inner.lock().unwrap().jobs.iter().map(|j| j.id.clone()).collect()
    }

    /// The number of requests whose log line starts with `prefix`.
    pub fn count(&self, prefix: &str) -> usize {
        self.inner.lock().unwrap().log.iter().filter(|l| l.starts_with(prefix)).count()
    }

    pub fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap()
    }
}

impl Drop for FakeDoco {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn guard(g: &mut Inner, headers: &HeaderMap, line: String) -> Option<Response> {
    g.log.push(line);
    let seen = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
    g.tokens_seen.push(seen("authorization").or_else(|| seen("x-doco-key")));
    if let Some((header, token)) = g.require_token.clone()
        && seen(&header).as_deref() != Some(token.as_str())
    {
        return Some((StatusCode::UNAUTHORIZED, "token required").into_response());
    }
    g.fail_all.map(|s| {
        (StatusCode::from_u16(s).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), "service trouble")
            .into_response()
    })
}

/// A list entry, which like the real service holds no failure reason.
fn report(j: &FakeJob) -> Value {
    json!({"id": j.id, "state": j.state, "status": "x",
        "result_available": j.state == "Completed" || j.state == "Partial",
        "input": {"name": j.name, "size": 1}, "submitted_at": j.submitted_at,
        "started_at": null, "finished_at": null})
}

/// The answer of `GET /jobs/{id}`, which adds the reason.
fn detail(j: &FakeJob) -> Value {
    let mut v = report(j);
    v["failure_reason"] = json!(j.reason);
    v
}

async fn post_job(
    State(s): State<Shared>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Response {
    let mut name = String::new();
    let mut wait = None;
    let mut size = 0;
    while let Ok(Some(field)) = multipart.next_field().await {
        match field.name().unwrap_or_default() {
            "file" => {
                name = field.file_name().unwrap_or_default().to_string();
                size = field.bytes().await.map(|b| b.len()).unwrap_or(0);
            }
            "wait" => wait = field.text().await.ok(),
            _ => {}
        }
    }
    let mut g = s.lock().unwrap();
    if let Some(r) = guard(&mut g, &headers, "POST /jobs".into()) {
        return r;
    }
    g.waits.push(wait.clone());
    g.post_bodies.push(size);
    if let Some((status, body)) = g.post_status.clone() {
        return (StatusCode::from_u16(status).unwrap(), body).into_response();
    }
    g.next += 1;
    let id = format!("job{:04}", g.next);
    let finished = wait.is_some() && g.finish_on_wait;
    let job = FakeJob {
        id: id.clone(),
        state: if finished { "Completed" } else { "Queued" }.into(),
        reason: None,
        submitted_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        name: name.clone(),
        markdown: format!("# Converted {name}\n\n![fig](images/p1.png)\n"),
        files: [("images/p1.png".to_string(), b"PNG".to_vec())].into_iter().collect(),
        manifest: json!({"doco_version": "test", "counts": {"images": 1}}),
        result_status: None,
    };
    let body = report(&job);
    g.jobs.push(job);
    (if finished { StatusCode::OK } else { StatusCode::ACCEPTED }, axum::Json(body)).into_response()
}

async fn list_jobs(
    State(s): State<Shared>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let mut g = s.lock().unwrap();
    if let Some(r) = guard(&mut g, &headers, format!("GET /jobs marker={:?}", q.get("marker"))) {
        return r;
    }
    if let Some(status) = g.fail_list {
        return (StatusCode::from_u16(status).unwrap(), "list trouble").into_response();
    }
    let size: usize = q.get("page_size").and_then(|v| v.parse().ok()).unwrap_or(20).min(100);
    g.page_sizes.push(size);
    let offset: usize = q.get("marker").and_then(|v| v.parse().ok()).unwrap_or(0);
    let newest_first: Vec<&FakeJob> =
        g.jobs.iter().rev().filter(|j| !g.hide_from_list.contains(&j.id)).collect();
    let page: Vec<Value> = newest_first.iter().skip(offset).take(size).map(|j| report(j)).collect();
    let next = (offset + size < newest_first.len()).then(|| (offset + size).to_string());
    axum::Json(json!({"jobs": page, "next_marker": next})).into_response()
}

async fn get_job(State(s): State<Shared>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let mut g = s.lock().unwrap();
    if let Some(r) = guard(&mut g, &headers, format!("GET /jobs/{id}")) {
        return r;
    }
    match g.jobs.iter().find(|j| j.id == id) {
        Some(j) => axum::Json(detail(j)).into_response(),
        None => (StatusCode::NOT_FOUND, "no such job").into_response(),
    }
}

async fn get_result(
    State(s): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let mut g = s.lock().unwrap();
    if let Some(r) = guard(&mut g, &headers, format!("GET /jobs/{id}/result")) {
        return r;
    }
    let Some(j) = g.jobs.iter().find(|j| j.id == id) else {
        return (StatusCode::NOT_FOUND, "no such job").into_response();
    };
    if let Some(status) = j.result_status {
        return (StatusCode::from_u16(status).unwrap(), "gone").into_response();
    }
    let mut files = vec![
        json!({"path": "document.md", "size": j.markdown.len()}),
        json!({"path": "document_text.md", "size": j.markdown.len()}),
        json!({"path": "manifest.json", "size": 2}),
    ];
    files.extend(j.files.iter().map(|(p, b)| json!({"path": p, "size": b.len()})));
    axum::Json(json!({"id": j.id, "state": j.state, "status": "done", "document_md": j.markdown,
        "document_text_md": j.markdown, "manifest": j.manifest, "files": files}))
    .into_response()
}

async fn get_file(
    State(s): State<Shared>,
    headers: HeaderMap,
    Path((id, path)): Path<(String, String)>,
) -> Response {
    let mut g = s.lock().unwrap();
    if let Some(r) = guard(&mut g, &headers, format!("GET /jobs/{id}/files/{path}")) {
        return r;
    }
    match g.jobs.iter().find(|j| j.id == id).and_then(|j| j.files.get(&path)) {
        Some(bytes) => bytes.clone().into_response(),
        None => (StatusCode::NOT_FOUND, "no such file").into_response(),
    }
}
