//! An S3 endpoint on the loopback interface, enough for the calls of the real
//! client (SPEC-0136 DEC-012): put, get, head, delete and list with a prefix.

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

#[derive(Default)]
pub(crate) struct Objects {
    /// `bucket/key` to bytes.
    pub stored: Mutex<BTreeMap<String, Vec<u8>>>,
    /// Every accepted PUT, in order.
    pub puts: Mutex<Vec<String>>,
    /// A PUT whose `bucket/key` holds this text is refused.
    pub refuse_put: Mutex<Option<String>>,
}

pub(crate) struct FakeS3 {
    pub endpoint: String,
    pub objects: Arc<Objects>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for FakeS3 {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl FakeS3 {
    pub async fn start() -> Self {
        let objects = Arc::new(Objects::default());
        let app = axum::Router::new()
            .fallback(handle)
            .layer(DefaultBodyLimit::disable())
            .with_state(objects.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { endpoint, objects, server }
    }

    /// The keys of `bucket`, sorted.
    pub fn keys(&self, bucket: &str) -> Vec<String> {
        let lead = format!("{bucket}/");
        let stored = self.objects.stored.lock().unwrap();
        stored.keys().filter_map(|k| k.strip_prefix(&lead).map(str::to_string)).collect()
    }

    pub fn get(&self, bucket: &str, key: &str) -> Option<Vec<u8>> {
        self.objects.stored.lock().unwrap().get(&format!("{bucket}/{key}")).cloned()
    }

    pub fn insert(&self, bucket: &str, key: &str, data: &[u8]) {
        self.objects.stored.lock().unwrap().insert(format!("{bucket}/{key}"), data.to_vec());
    }
}

fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let escaped = (bytes[i] == b'%')
            .then(|| text.get(i + 1..i + 3))
            .flatten()
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match escaped {
            Some(b) => {
                out.push(b);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

async fn handle(
    State(objects): State<Arc<Objects>>,
    method: Method,
    uri: Uri,
    body: Bytes,
) -> Response {
    let path = decode(uri.path().trim_start_matches('/'));
    let query = uri.query().unwrap_or_default();
    if method == Method::GET && query.contains("list-type=2") {
        let prefix = query
            .split('&')
            .find_map(|p| p.strip_prefix("prefix="))
            .map(decode)
            .unwrap_or_default();
        let lead = format!("{}/", path.trim_end_matches('/'));
        let mut xml = String::from("<ListBucketResult><IsTruncated>false</IsTruncated>");
        for (name, data) in objects.stored.lock().unwrap().iter() {
            let Some(key) = name.strip_prefix(&lead).filter(|k| k.starts_with(&prefix)) else {
                continue;
            };
            let key = key.replace('&', "&amp;").replace('<', "&lt;");
            xml.push_str(&format!(
                "<Contents><Key>{key}</Key><Size>{}</Size>\
                 <LastModified>2026-01-01T00:00:00.000Z</LastModified></Contents>",
                data.len()
            ));
        }
        xml.push_str("</ListBucketResult>");
        return ([("content-type", "application/xml")], xml).into_response();
    }
    match method {
        // Creating a bucket stores nothing: a real store does not list the bucket as an object.
        Method::PUT if !path.contains('/') || path.ends_with('/') => StatusCode::OK.into_response(),
        Method::PUT => {
            let refused = objects.refuse_put.lock().unwrap().clone();
            if refused.is_some_and(|r| path.contains(&r)) {
                return StatusCode::FORBIDDEN.into_response();
            }
            objects.puts.lock().unwrap().push(path.clone());
            objects.stored.lock().unwrap().insert(path, body.to_vec());
            StatusCode::OK.into_response()
        }
        Method::GET | Method::HEAD => match objects.stored.lock().unwrap().get(&path) {
            Some(data) => data.clone().into_response(),
            None => StatusCode::NOT_FOUND.into_response(),
        },
        Method::DELETE => {
            objects.stored.lock().unwrap().remove(&path);
            StatusCode::NO_CONTENT.into_response()
        }
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}
