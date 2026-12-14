//! Tests for SPEC-0132: `selection-info`, the `mkdir` refusals the new folder modal relies on,
//! and the served scripts of the explorer (selection, bulk bar, folder picker, modals).

use crate::explorer_e2e::{req, setup, sign_in_cookie};
use crate::storage::traits::IndexMode;
use axum::Router;
use axum::http::{Method, StatusCode};
use serde_json::{Value, json};

async fn get(app: &Router, cookie: &str, uri: &str) -> (StatusCode, Value) {
    let (st, _, b) = req(app, Method::GET, uri, &[("Cookie", cookie)], vec![]).await;
    (st, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

async fn post(app: &Router, cookie: &str, uri: &str, body: Value) -> (StatusCode, Value) {
    let h = [("Cookie", cookie), ("Content-Type", "application/json")];
    let (st, _, b) = req(app, Method::POST, uri, &h, body.to_string().into_bytes()).await;
    (st, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

struct Env {
    app: Router,
    state: std::sync::Arc<crate::state::AppState>,
    ann: String,
    bob: String,
    _dir: tempfile::TempDir,
}

async fn env(search: bool) -> Env {
    let (app, state, dir) = setup(search).await;
    let ann = sign_in_cookie(&state, "ann@x.io", false).await;
    let bob = sign_in_cookie(&state, "bob@x.io", false).await;
    crate::tools::admin::create_own_project(&state, "ann@x.io", "docs", None).await.unwrap();
    Env { app, state, ann, bob, _dir: dir }
}

impl Env {
    async fn put(&self, path: &str, data: &[u8]) {
        let vol = self.state.stores.client("docs").await.unwrap();
        vol.write_bytes_atomic(path, data).await.unwrap();
    }

    async fn info(&self, query: &str) -> (StatusCode, Value) {
        get(&self.app, &self.ann, &format!("/api/fs/docs/selection-info?{query}")).await
    }
}

#[tokio::test]
async fn e2e_0132_001_counts_expand_folders_dedupe_and_report_missing() {
    let e = env(false).await;
    e.put("/a.txt", b"12345").await;
    e.put("/dir/b.txt", b"123").await;
    e.put("/dir/sub/c.txt", b"12").await;
    // A file, a folder holding two files, the same file again through the folder, a ghost.
    let (st, v) = e.info("path=/a.txt&path=/dir&path=/dir/b.txt&path=/ghost.txt").await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["files"], 3, "{v}");
    assert_eq!(v["folders"], 1);
    assert_eq!(v["bytes"], 10);
    assert_eq!(v["missing"], 1);
    // No converter and no index: every file needs no conversion, none is searchable.
    assert_eq!(v["up_to_date"], 3);
    assert_eq!(v["searchable"], 0);
}

#[tokio::test]
async fn e2e_0132_002_the_trash_is_never_counted() {
    let e = env(false).await;
    e.put("/keep.txt", b"abc").await;
    e.put("/gone.txt", b"abcdef").await;
    let (st, _) = post(&e.app, &e.ann, "/api/fs/docs/delete", json!({"path": "/gone.txt"})).await;
    assert_eq!(st, StatusCode::OK);
    let (st, v) = e.info("path=/").await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!((v["files"].as_u64(), v["bytes"].as_u64()), (Some(1), Some(3)), "{v}");
    // The trash folder itself cannot be named.
    let trash = e.state.safety.trash_root();
    let (st, _) = e.info(&format!("path={trash}")).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn e2e_0132_003_only_members_read_and_the_limit_is_500_paths() {
    let e = env(false).await;
    e.put("/a.txt", b"x").await;
    let (st, _) = get(&e.app, &e.bob, "/api/fs/docs/selection-info?path=/a.txt").await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _, _) =
        req(&e.app, Method::GET, "/api/fs/docs/selection-info?path=/a.txt", &[], vec![]).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    let many = |n: usize| (0..n).map(|i| format!("path=/f{i}.txt")).collect::<Vec<_>>().join("&");
    let (st, v) = e.info(&many(500)).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["missing"], 500);
    let (st, v) = e.info(&many(501)).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
    assert!(v["detail"].as_str().unwrap().contains("at most 500"), "{v}");
    let (st, v) = e.info("").await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
}

#[tokio::test]
async fn e2e_0132_004_searchable_needs_an_active_mode_and_a_readable_text() {
    let e = env(true).await;
    e.put("/t.txt", b"some text").await;
    e.put("/bin.dat", &[0xff, 0xfe, 0x00, 0x80]).await;
    let (_, v) = e.info("path=/t.txt&path=/bin.dat").await;
    assert_eq!(v["searchable"], 0, "mode none: {v}");
    e.state.admin.set_index_mode("docs", IndexMode::Both).await.unwrap();
    let (_, v) = e.info("path=/t.txt&path=/bin.dat").await;
    assert_eq!(v["files"], 2);
    assert_eq!(v["searchable"], 1, "{v}");
}

#[tokio::test]
async fn e2e_0132_005_mkdir_creates_every_level_and_accepts_an_existing_folder() {
    let e = env(false).await;
    let body = json!({"path": "/a/b/c", "parents": true, "exist_ok": true});
    for _ in 0..2 {
        let (st, v) = post(&e.app, &e.ann, "/api/fs/docs/mkdir", body.clone()).await;
        assert_eq!(st, StatusCode::OK, "{v}");
    }
    for p in ["/a", "/a/b", "/a/b/c"] {
        let (_, v) = get(&e.app, &e.ann, &format!("/api/fs/docs/exists?path={p}")).await;
        assert_eq!(v["kind"], "dir", "{p}: {v}");
    }
}

#[tokio::test]
async fn e2e_0132_006_mkdir_refuses_bad_names_and_creates_nothing() {
    let e = env(false).await;
    e.put("/f.txt", b"x").await;
    let long = "x".repeat(256);
    let cases: Vec<(String, &str)> = vec![
        ("/ok/../esc".into(), "dot segments"),
        ("/ok/./x".into(), "dot segments"),
        ("/ok//x".into(), "empty part"),
        (format!("/ok/{long}"), "255"),
        ("/ok/ba\u{7}d".into(), "control"),
        ("/ok/new/dir/ba\td".into(), "control"),
        ("/f.txt/sub/deep".into(), "not a directory"),
    ];
    for (path, why) in cases {
        let (st, v) = post(&e.app, &e.ann, "/api/fs/docs/mkdir", json!({"path": path})).await;
        assert!(st.is_client_error(), "{path} was accepted: {st} {v}");
        assert!(v["detail"].as_str().unwrap_or("").contains(why), "{path}: {v}");
    }
    // Atomic: no level of a refused name was created, on the way or before the bad part.
    for p in ["/ok", "/f.txt/sub", "/ok/new"] {
        let (_, v) = get(&e.app, &e.ann, &format!("/api/fs/docs/exists?path={p}")).await;
        assert_eq!(v["exists"], false, "{p} was created: {v}");
    }
    // A name of exactly 255 characters is fine.
    let ok = "y".repeat(255);
    let (st, v) =
        post(&e.app, &e.ann, "/api/fs/docs/mkdir", json!({"path": format!("/{ok}")})).await;
    assert_eq!(st, StatusCode::OK, "{v}");
}

#[tokio::test]
async fn e2e_0132_007_openapi_lists_selection_info() {
    let e = env(false).await;
    let (st, spec) = get(&e.app, &e.ann, "/api/swagger.json").await;
    assert_eq!(st, StatusCode::OK);
    assert!(spec["paths"]["/api/fs/{mount_id}/selection-info"]["get"].is_object(), "{spec}");
}

async fn script(app: &Router, name: &str) -> String {
    let (st, hm, b) = req(app, Method::GET, &format!("/app/assets/js/{name}"), &[], vec![]).await;
    assert_eq!(st, StatusCode::OK, "{name}");
    assert!(hm.get("content-type").unwrap().to_str().unwrap().starts_with("text/javascript"));
    String::from_utf8(b).unwrap()
}

#[tokio::test]
async fn e2e_0132_008_explorer_script_has_the_selection_column_and_the_bulk_actions() {
    let e = env(false).await;
    let js = script(&e.app, "explorer.js").await;
    for needle in [
        "data-select=",
        "exp-select-all",
        "indeterminate",
        "exp-bulk",
        "data-bulk",
        "selection-info",
        "\"export-zip\"",
        "\"delete\"",
        "\"recalculate\"",
        "kind=\" + kind",
        "search_index",
        "\"conversion\"",
        " requested",
        " skipped",
        " failed: ",
        "FsaDialogs",
        "pickFolder",
        "newFolder",
        "exp-mkdir-btn",
    ] {
        assert!(js.contains(needle), "explorer.js missing {needle}");
    }
    // Rename is a name, the only prompt left; the inline new folder form is gone.
    assert_eq!(js.matches("window.prompt").count(), 1, "move and copy must not prompt");
    assert!(js.contains("window.prompt(\"New name:\""));
    assert!(!js.contains("exp-mkdir-form") && !js.contains("Move to destination path"));
}

#[tokio::test]
async fn e2e_0132_009_folder_picker_script_covers_the_tree_the_keyboard_and_the_new_folder_modal() {
    let e = env(false).await;
    let js = script(&e.app, "folderpicker.js").await;
    for needle in [
        "window.FsaDialogs",
        "role=\\\"tree\\\"",
        "role=\\\"treeitem\\\"",
        "aria-expanded",
        "aria-disabled",
        "\"tree\"",
        "\"list\"",
        "\"mkdir\"",
        "parents: true",
        "exist_ok: true",
        "ArrowDown",
        "ArrowUp",
        "ArrowLeft",
        "ArrowRight",
        "\"Enter\"",
        "\"Escape\"",
        "New folder",
        "validateFolderName",
        "two slashes in a row",
        "control characters",
        "isBlocked",
        "data-tip",
    ] {
        assert!(js.contains(needle), "folderpicker.js missing {needle}");
    }
    assert!(!js.contains("window.prompt") && !js.contains("title=\\\""));
    assert!(!js.contains("http://") && !js.contains("https://"));
}

#[tokio::test]
async fn e2e_0132_010_the_page_has_the_bulk_bar_the_select_all_box_and_no_inline_code() {
    let e = env(false).await;
    let (st, _, b) = req(
        &e.app,
        Method::GET,
        "/app/projects/docs",
        &[("Cookie", &e.ann), ("Accept", "text/html")],
        vec![],
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let html = String::from_utf8(b).unwrap();
    for needle in
        ["id=\"exp-bulk\"", "id=\"exp-select-all\"", "id=\"exp-mkdir-btn\"", "folderpicker.js"]
    {
        assert!(html.contains(needle), "page missing {needle}");
    }
    assert!(!html.contains("exp-mkdir-form") && !html.contains("title=\""));
    assert!(!html.contains("style="), "no inline style");
    for action in ["delete", "info", "download", "move", "reconvert", "reindex", "clear"] {
        assert!(html.contains(&format!("data-bulk=\"{action}\"")), "bulk action {action}");
    }
    let css = {
        let (_, _, b) = req(&e.app, Method::GET, "/app/assets/css/fsa.css", &[], vec![]).await;
        String::from_utf8(b).unwrap()
    };
    assert!(css.contains(".bulk-bar") && css.contains(".pk-item") && css.contains(".sel-col"));
}
