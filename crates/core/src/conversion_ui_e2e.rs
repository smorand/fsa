//! SPEC-0127 FR-8 tests: the `conversion-status` REST route, `conversion.js`,
//! and the explorer and file metadata screens, on the real application router
//! (`build_with_state`), cookie sessions and all.

use crate::conversion_poller::Poller;
use crate::docs::doco_testkit::FakeDoco;
use crate::explorer_e2e::{req, setup, sign_in_cookie};
use crate::settings::{ConverterInput, Registry};
use crate::state::AppState;
use axum::Router;
use axum::http::{Method, StatusCode};
use base64::Engine as _;
use serde_json::{Value, json};
use std::sync::Arc;

const ANN: &str = "ann@x.io";
const BOB: &str = "bob@x.io";
const ADMIN: &str = "root@x.io";

struct Ui {
    app: Router,
    state: Arc<AppState>,
    fake: FakeDoco,
    ann: String,
    bob: String,
    _dir: tempfile::TempDir,
}

impl Ui {
    async fn new() -> Ui {
        let (app, state, dir) = setup(false).await;
        let ann = sign_in_cookie(&state, ANN, false).await;
        let bob = sign_in_cookie(&state, BOB, false).await;
        crate::tools::admin::create_own_project(&state, ANN, "docs", None).await.unwrap();
        crate::tools::admin::create_own_project(&state, BOB, "other", None).await.unwrap();
        let fake = FakeDoco::start().await;
        let reg = Registry::of(state.admin.as_ref(), 0).unwrap();
        let input = ConverterInput {
            name: Some(json!("Doco")),
            form: Some(json!("doco")),
            url: Some(json!(fake.base)),
            // Long enough that the application poller never races a test's own cycle.
            poll_interval_seconds: Some(json!(3600)),
            ..Default::default()
        };
        let made = reg.create_converter(ADMIN, input).await.unwrap();
        reg.set_default_converter(ADMIN, &made.converter_id).await.unwrap();
        Ui { app, state, fake, ann, bob, _dir: dir }
    }

    async fn put(&self, project: &str, who: &str, path: &str, text: &str) -> Value {
        let b64 = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
        let a = crate::search::derived_e2e::args(json!({"mount_id": project, "path": path,
            "base64": b64, "overwrite": true, "trigger_documentation_service": true}));
        let server = crate::mcp::server::McpServer::new(self.state.clone(), who.to_string());
        crate::search::derived_e2e::tool_json(server.fs_write_bytes(a).await).unwrap()
    }

    async fn status(&self, cookie: &str, project: &str, query: &str) -> (StatusCode, Value) {
        let uri = format!("/api/fs/{project}/conversion-status{query}");
        let (st, _, body) = req(&self.app, Method::GET, &uri, &[("Cookie", cookie)], vec![]).await;
        (st, serde_json::from_slice(&body).unwrap_or(Value::Null))
    }

    async fn cycle(&self) {
        Poller::new(&self.state).cycle(&self.state, true).await.unwrap();
    }

    async fn page(&self, uri: &str) -> (StatusCode, String) {
        let (st, _, b) = req(
            &self.app,
            Method::GET,
            uri,
            &[("Cookie", &self.ann), ("Accept", "text/html")],
            vec![],
        )
        .await;
        (st, String::from_utf8(b).unwrap())
    }
}

fn entry(v: &Value, path: &str) -> Value {
    v["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["path"] == path)
        .cloned()
        .unwrap_or(Value::Null)
}

#[tokio::test]
async fn e2e_0127_120_a_pending_conversion_reads_converting() {
    let ui = Ui::new().await;
    ui.put("docs", ANN, "/a.pdf", "one").await;
    let (st, v) = ui.status(&ui.ann, "docs", "?path=/a.pdf").await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let e = entry(&v, "/a.pdf");
    assert_eq!(e["status"], "converting", "{v}");
    assert!(e["job_id"].as_str().unwrap().starts_with("cj-"));
    assert_eq!(e["error"], Value::Null);
}

#[tokio::test]
async fn e2e_0127_121_a_finished_conversion_reads_done() {
    let ui = Ui::new().await;
    ui.put("docs", ANN, "/a.pdf", "one").await;
    ui.fake.set_state("job0001", "Completed", None);
    ui.cycle().await;
    let (_, v) = ui.status(&ui.ann, "docs", "?path=/a.pdf").await;
    assert_eq!(entry(&v, "/a.pdf")["status"], "done", "{v}");
}

#[tokio::test]
async fn e2e_0127_122_a_failed_conversion_reads_failed_with_its_reason() {
    let ui = Ui::new().await;
    ui.put("docs", ANN, "/a.pdf", "one").await;
    ui.fake.set_state("job0001", "Failed", Some("corrupt pdf"));
    ui.cycle().await;
    let (_, v) = ui.status(&ui.ann, "docs", "?path=/a.pdf").await;
    let e = entry(&v, "/a.pdf");
    assert_eq!((e["status"].as_str(), e["error"].as_str()), (Some("failed"), Some("corrupt pdf")));
}

#[tokio::test]
async fn e2e_0127_123_a_caller_who_is_not_a_member_is_refused() {
    let ui = Ui::new().await;
    ui.put("docs", ANN, "/a.pdf", "one").await;
    let (st, v) = ui.status(&ui.bob, "docs", "?path=/a.pdf").await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{v}");
    assert!(!v.to_string().contains("a.pdf") && !v.to_string().contains("cj-"));
    let (st, _, _) = req(&ui.app, Method::GET, "/api/fs/docs/conversion-status", &[], vec![]).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn e2e_0127_124_the_answer_is_scoped_to_the_project() {
    let ui = Ui::new().await;
    ui.put("docs", ANN, "/a.pdf", "one").await;
    ui.put("other", BOB, "/a.pdf", "two").await;
    let (_, mine) = ui.status(&ui.ann, "docs", "").await;
    assert_eq!(mine["files"].as_array().unwrap().len(), 1, "{mine}");
    let (_, theirs) = ui.status(&ui.bob, "other", "?path=/a.pdf").await;
    assert_ne!(entry(&mine, "/a.pdf")["job_id"], entry(&theirs, "/a.pdf")["job_id"]);
}

#[tokio::test]
async fn e2e_0127_125_a_list_of_paths_narrows_the_answer_and_none_gives_every_active_file() {
    let ui = Ui::new().await;
    for p in ["/a.pdf", "/b.pdf", "/c.pdf"] {
        ui.put("docs", ANN, p, p).await;
    }
    let (_, two) = ui.status(&ui.ann, "docs", "?path=/a.pdf&path=/c.pdf").await;
    assert_eq!(two["files"].as_array().unwrap().len(), 2, "{two}");
    let (_, all) = ui.status(&ui.ann, "docs", "").await;
    assert_eq!(all["files"].as_array().unwrap().len(), 3);
    let (_, none) = ui.status(&ui.ann, "docs", "?path=/zzz.pdf").await;
    assert!(none["files"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn e2e_0127_126_a_superseded_conversion_is_not_reported() {
    let ui = Ui::new().await;
    ui.put("docs", ANN, "/a.pdf", "one").await;
    ui.put("docs", ANN, "/a.pdf", "two").await;
    let (_, v) = ui.status(&ui.ann, "docs", "?path=/a.pdf").await;
    assert_eq!(v["files"].as_array().unwrap().len(), 1);
    assert_eq!(entry(&v, "/a.pdf")["status"], "converting");
    let store = ui.state.admin.settings().unwrap();
    store.supersede_conversion_jobs("docs", "/a.pdf").await.unwrap();
    let (_, v) = ui.status(&ui.ann, "docs", "?path=/a.pdf").await;
    assert!(v["files"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn e2e_0127_127_the_route_is_documented_in_the_openapi_spec() {
    let ui = Ui::new().await;
    let (st, _, body) = req(&ui.app, Method::GET, "/api/swagger.json", &[], vec![]).await;
    assert_eq!(st, StatusCode::OK);
    let spec: Value = serde_json::from_slice(&body).unwrap();
    let op = &spec["paths"]["/api/fs/{mount_id}/conversion-status"]["get"];
    assert!(op.is_object(), "{spec}");
    assert!(op["parameters"].to_string().contains("\"path\""));
}

#[tokio::test]
async fn e2e_0127_128_the_application_poller_finishes_a_job_by_itself() {
    // A converter with a 1 second interval and the real loop, no manual cycle.
    let (app, state, _dir) = setup(false).await;
    let _ = app;
    let ann = sign_in_cookie(&state, ANN, false).await;
    let _ = ann;
    crate::tools::admin::create_own_project(&state, ANN, "docs", None).await.unwrap();
    let fake = FakeDoco::start().await;
    let reg = Registry::of(state.admin.as_ref(), 0).unwrap();
    let input = ConverterInput {
        name: Some(json!("Doco")),
        form: Some(json!("doco")),
        url: Some(json!(fake.base)),
        poll_interval_seconds: Some(json!(1)),
        ..Default::default()
    };
    let made = reg.create_converter(ADMIN, input).await.unwrap();
    reg.set_default_converter(ADMIN, &made.converter_id).await.unwrap();
    let b64 = base64::engine::general_purpose::STANDARD.encode(b"one");
    let a = crate::search::derived_e2e::args(json!({"mount_id": "docs", "path": "/a.pdf",
        "base64": b64, "overwrite": true, "trigger_documentation_service": true}));
    let server = crate::mcp::server::McpServer::new(state.clone(), ANN.to_string());
    crate::search::derived_e2e::tool_json(server.fs_write_bytes(a).await).unwrap();
    fake.set_state("job0001", "Completed", None);
    let vol = state.stores.client("docs").await.unwrap();
    for _ in 0..100 {
        if crate::core::fs_ops::converted_text(&vol, "/a.pdf").await.unwrap().is_some() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("the poller of the application never stored the conversion");
}

// ── the browser side ────────────────────────────────────────────────────────

#[tokio::test]
async fn e2e_0127_130_conversion_js_is_served_and_has_no_inline_code() {
    let ui = Ui::new().await;
    let (st, hm, body) =
        req(&ui.app, Method::GET, "/app/assets/js/conversion.js", &[], vec![]).await;
    assert_eq!(st, StatusCode::OK);
    assert!(hm["content-type"].to_str().unwrap().starts_with("text/javascript"));
    let js = String::from_utf8(body).unwrap();
    for needle in
        ["conversion-status", "3000", "visibilityState", "data-conv-path", "visibilitychange"]
    {
        assert!(js.contains(needle), "conversion.js lacks {needle}");
    }
    assert!(
        !js.contains("eval(") && !js.contains("innerHTML"),
        "conversion.js must not build HTML"
    );
}

#[tokio::test]
async fn e2e_0127_131_the_explorer_loads_conversion_js_and_marks_rows() {
    let ui = Ui::new().await;
    let (st, html) = ui.page("/app/projects/docs").await;
    assert_eq!(st, StatusCode::OK);
    let conv = html.find("/app/assets/js/conversion.js").expect("conversion.js is linked");
    let exp = html.find("/app/assets/js/explorer.js").expect("explorer.js is linked");
    assert!(conv < exp, "conversion.js loads first");
    assert!(!html.contains("style="), "no inline style");
    assert!(!html.contains("<script>"), "no inline script");
    let (_, _, js) = req(&ui.app, Method::GET, "/app/assets/js/explorer.js", &[], vec![]).await;
    let js = String::from_utf8(js).unwrap();
    assert!(js.contains("data-conv-path") && js.contains("FsaConversion.scan"));
}

#[tokio::test]
async fn e2e_0127_132_the_metadata_page_states_the_conversion_and_links_the_script() {
    let ui = Ui::new().await;
    ui.put("docs", ANN, "/a.pdf", "one").await;
    let (st, html) = ui.page("/app/file-metadata?mount_id=docs&path=/a.pdf").await;
    assert_eq!(st, StatusCode::OK, "{html}");
    assert!(html.contains("data-section=\"conversion\"") && html.contains("Converting..."));
    assert!(
        html.contains("data-conv-mount=\"docs\"") && html.contains("data-conv-path=\"/a.pdf\"")
    );
    assert!(html.contains("/app/assets/js/conversion.js"));
    assert!(!html.contains("<script>"), "no inline script");
    assert!(!html.contains(" style="), "no inline style");
}

#[tokio::test]
async fn e2e_0127_133_the_metadata_page_shows_a_failure_reason_escaped() {
    let ui = Ui::new().await;
    ui.put("docs", ANN, "/a.pdf", "one").await;
    ui.fake.set_state("job0001", "Failed", Some("<script>alert(1)</script>"));
    ui.cycle().await;
    let (_, html) = ui.page("/app/file-metadata?mount_id=docs&path=/a.pdf").await;
    assert!(html.contains("Conversion failed: &lt;script&gt;alert(1)&lt;/script&gt;"), "{html}");
    assert!(!html.contains("<script>alert"));
}

#[tokio::test]
async fn e2e_0127_134_a_file_with_no_tracked_conversion_shows_no_conversion_block() {
    let ui = Ui::new().await;
    let (_, _, _) = req(&ui.app, Method::GET, "/health", &[], vec![]).await;
    let b64 = base64::engine::general_purpose::STANDARD.encode(b"x");
    let a = crate::search::derived_e2e::args(json!({"mount_id": "docs", "path": "/n.pdf",
        "base64": b64, "overwrite": true}));
    let server = crate::mcp::server::McpServer::new(ui.state.clone(), ANN.to_string());
    crate::search::derived_e2e::tool_json(server.fs_write_bytes(a).await).unwrap();
    let (st, html) = ui.page("/app/file-metadata?mount_id=docs&path=/n.pdf").await;
    assert_eq!(st, StatusCode::OK, "{html}");
    assert!(!html.contains("data-section=\"conversion\""));
}

#[tokio::test]
async fn e2e_0127_135_an_upload_with_the_flag_answers_a_tracked_job_per_file() {
    let ui = Ui::new().await;
    let boundary = "XB0127";
    let body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"trigger_documentation_service\"\r\n\r\ntrue\r\n\
         --{boundary}\r\nContent-Disposition: form-data; name=\"files\"; filename=\"a.pdf\"\r\n\r\nalpha\r\n\
         --{boundary}\r\nContent-Disposition: form-data; name=\"files\"; filename=\"b.pdf\"\r\n\r\nbeta\r\n\
         --{boundary}--\r\n"
    );
    let ct = format!("multipart/form-data; boundary={boundary}");
    let (st, _, out) = req(
        &ui.app,
        Method::POST,
        "/api/fs/docs/upload",
        &[("Cookie", &ui.ann), ("Content-Type", &ct)],
        body.into_bytes(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{}", String::from_utf8_lossy(&out));
    let v: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(v["count"], 2);
    let docs = v["documentation"].as_array().unwrap();
    assert!(docs.iter().all(|d| d["status"] == "converting"), "{v}");
    assert_eq!(ui.fake.ids().len(), 2);
    let (_, all) = ui.status(&ui.ann, "docs", "").await;
    assert_eq!(all["files"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn e2e_0132_008_a_convertible_file_is_up_to_date_only_once_converted() {
    let ui = Ui::new().await;
    ui.put("docs", ANN, "/a.pdf", "one").await;
    let vol = ui.state.stores.client("docs").await.unwrap();
    vol.write_bytes_atomic("/n.txt", b"plain").await.unwrap();
    let uri = "/api/fs/docs/selection-info?path=/a.pdf&path=/n.txt";
    let (st, v) = get_json(&ui, uri).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    // The text file needs no conversion; the pdf has none yet.
    assert_eq!((v["files"].as_u64(), v["up_to_date"].as_u64()), (Some(2), Some(1)), "{v}");
}

async fn get_json(ui: &Ui, uri: &str) -> (StatusCode, Value) {
    let (st, _, b) = req(&ui.app, Method::GET, uri, &[("Cookie", &ui.ann)], vec![]).await;
    (st, serde_json::from_slice(&b).unwrap_or(Value::Null))
}
