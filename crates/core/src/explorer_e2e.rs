//! Tests for SPEC-0124 (BL-0187): browser file explorer, safe inline preview and REST search.

use crate::config::ServerConfig;
use crate::keys;
use crate::state::AppState;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Method, Request, StatusCode};
use std::sync::Arc;
use tower::ServiceExt;

pub(crate) async fn setup(search_enabled: bool) -> (Router, Arc<AppState>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (_, public) = keys::write_keypair(root.join("keys")).unwrap();
    let mut c = ServerConfig::default();
    c.auth.jwt.public_key_path = public.display().to_string();
    c.infra.meta.dir = root.join("volumes").display().to_string();
    c.infra.blob.dir = root.join("blobs").display().to_string();
    c.infra.admin.path = root.join("admin.db").display().to_string();
    c.auth.admins = vec!["root@x.io".into()];
    c.search.enabled = search_enabled;
    c.search.tantivy_dir = root.join("search").display().to_string();
    let (app, state) = crate::app::build_with_state(c).await.unwrap();
    (app, state, dir)
}

pub(crate) async fn sign_in_cookie(state: &AppState, email: &str, is_admin: bool) -> String {
    use crate::accounts::engine::{Accounts, ChangeRequest, LoginOutcome};
    let acc = Accounts::for_state(state).unwrap();
    let (_, otp) = acc.create_user(email, is_admin).await.unwrap();
    let LoginOutcome::Ok(s) = acc.login(email, &otp, None, "t").await.unwrap() else {
        panic!("login failed");
    };
    let me = acc.session_user(&s.session_id).await.unwrap().unwrap();
    let pw = "correct horse battery";
    acc.change_password(&ChangeRequest { user: &me, current: &otp, new: pw, confirm: pw }, "t")
        .await
        .unwrap();
    format!("fsa_session={}", s.session_id)
}

pub(crate) async fn req(
    app: &Router,
    method: Method,
    uri: &str,
    headers: &[(&str, &str)],
    body: Vec<u8>,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut b = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    let r = app.clone().oneshot(b.body(Body::from(body)).unwrap()).await.unwrap();
    let st = r.status();
    let hm = r.headers().clone();
    let bytes = to_bytes(r.into_body(), usize::MAX).await.unwrap().to_vec();
    (st, hm, bytes)
}

#[tokio::test]
async fn e2e_0124_it001_preview_allows_raster_and_pdf_sandboxed_and_forces_download_for_svg_html() {
    let (app, state, _dir) = setup(false).await;
    let ann = sign_in_cookie(&state, "ann@x.io", false).await;
    let bob = sign_in_cookie(&state, "bob@x.io", false).await;
    crate::tools::admin::create_own_project(&state, "ann@x.io", "docs", None).await.unwrap();
    let vol = state.stores.client("docs").await.unwrap();
    vol.write_bytes_atomic("/pic.png", &[0x89, b'P', b'N', b'G']).await.unwrap();
    vol.write_bytes_atomic("/paper.pdf", b"%PDF-1.4\n").await.unwrap();
    vol.write_bytes_atomic("/evil.svg", b"<svg onload=alert(1)></svg>").await.unwrap();
    vol.write_bytes_atomic("/evil.html", b"<script>alert(1)</script>").await.unwrap();

    // PNG served inline with CSP sandbox and nosniff.
    let (st, hm, bytes) =
        req(&app, Method::GET, "/api/fs/docs/preview?path=/pic.png", &[("Cookie", &ann)], vec![])
            .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(bytes, &[0x89, b'P', b'N', b'G']);
    assert_eq!(hm.get("content-type").unwrap().to_str().unwrap(), "image/png");
    assert_eq!(hm.get("content-security-policy").unwrap().to_str().unwrap(), "sandbox");
    assert_eq!(hm.get("x-content-type-options").unwrap().to_str().unwrap(), "nosniff");
    assert!(hm.get("content-disposition").unwrap().to_str().unwrap().starts_with("inline"));

    // PDF served inline with CSP sandbox.
    let (st, hm, _) =
        req(&app, Method::GET, "/api/fs/docs/preview?path=/paper.pdf", &[("Cookie", &ann)], vec![])
            .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(hm.get("content-type").unwrap().to_str().unwrap(), "application/pdf");
    assert_eq!(hm.get("content-security-policy").unwrap().to_str().unwrap(), "sandbox");

    // SVG and HTML MUST NOT be served inline as executable MIME types.
    for active in ["/evil.svg", "/evil.html"] {
        let (st, hm, _) = req(
            &app,
            Method::GET,
            &format!("/api/fs/docs/preview?path={active}"),
            &[("Cookie", &ann)],
            vec![],
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let ct = hm.get("content-type").unwrap().to_str().unwrap();
        assert_eq!(ct, "application/octet-stream", "{active} got {ct}");
        let disp = hm.get("content-disposition").unwrap().to_str().unwrap();
        assert!(disp.starts_with("attachment"), "{active} got {disp}");
    }

    // Non member refused 403.
    let (st, _, _) =
        req(&app, Method::GET, "/api/fs/docs/preview?path=/pic.png", &[("Cookie", &bob)], vec![])
            .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn e2e_0124_it002_search_route_disabled_and_authorized() {
    let (app, state, _dir) = setup(false).await;
    let ann = sign_in_cookie(&state, "ann@x.io", false).await;
    let bob = sign_in_cookie(&state, "bob@x.io", false).await;
    crate::tools::admin::create_own_project(&state, "ann@x.io", "docs", None).await.unwrap();

    // Non member gets 403.
    let (st, _, _) =
        req(&app, Method::GET, "/api/fs/docs/search?query=hello", &[("Cookie", &bob)], vec![])
            .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Member when search is disabled gets 501 (ERR_NOT_SUPPORTED).
    let (st, _, body) =
        req(&app, Method::GET, "/api/fs/docs/search?query=hello", &[("Cookie", &ann)], vec![])
            .await;
    assert_eq!(st, StatusCode::NOT_IMPLEMENTED, "{}", String::from_utf8_lossy(&body));
}

#[tokio::test]
async fn e2e_0124_e2e001_explorer_asset_served_and_zero_external_urls() {
    let (app, _state, _dir) = setup(false).await;
    let (st, hm, bytes) = req(&app, Method::GET, "/app/assets/js/explorer.js", &[], vec![]).await;
    assert_eq!(st, StatusCode::OK);
    assert!(hm.get("content-type").unwrap().to_str().unwrap().starts_with("text/javascript"));
    let js = String::from_utf8(bytes).unwrap();
    assert!(!js.contains("http://") && !js.contains("https://"), "no external CDN URLs allowed");
    for needle in [
        "/api/fs/",
        "\"upload\"",
        "\"download\"",
        "\"download-zip\"",
        "\"preview\"",
        // SPEC-0132: "mkdir" moved to folderpicker.js with the new folder modal.
        "exp-mkdir-btn",
        "\"move\"",
        "\"copy\"",
        "\"delete\"",
        "\"glob\"",
        "\"grep\"",
        "/app/file-metadata",
        "escapeHtml",
        "encodeURIComponent",
    ] {
        assert!(js.contains(needle), "explorer.js missing {needle}");
    }
}

#[tokio::test]
async fn e2e_0124_e2e002_project_page_mounts_explorer_for_members_only() {
    let (app, state, _dir) = setup(false).await;
    let ann = sign_in_cookie(&state, "ann@x.io", false).await;
    let adm = sign_in_cookie(&state, "adm@x.io", true).await;
    crate::tools::admin::create_own_project(&state, "ann@x.io", "work", None).await.unwrap();

    let (st, _, bytes) = req(
        &app,
        Method::GET,
        "/app/projects/work",
        &[("Cookie", &ann), ("Accept", "text/html")],
        vec![],
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let html = String::from_utf8(bytes).unwrap();
    assert!(html.contains("/app/assets/js/explorer.js"));
    assert!(html.contains("data-mount=\"work\""));
    assert!(html.contains("data-search-enabled=\"false\""));
    assert!(html.contains("128 MiB"));
    assert!(!html.contains("style="), "no inline style= allowed");

    let (st, _, bytes) = req(
        &app,
        Method::GET,
        "/app/projects/work",
        &[("Cookie", &adm), ("Accept", "text/html")],
        vec![],
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let adm_html = String::from_utf8(bytes).unwrap();
    assert!(!adm_html.contains("/app/assets/js/explorer.js"));
}

#[tokio::test]
async fn e2e_0124_e2e003_full_explorer_flow_over_api_fs_with_session_cookie() {
    let (app, state, _dir) = setup(false).await;
    let ann = sign_in_cookie(&state, "ann@x.io", false).await;
    crate::tools::admin::create_own_project(&state, "ann@x.io", "work", None).await.unwrap();

    let json_h = [("Cookie", ann.as_str()), ("Content-Type", "application/json")];

    let (st, _, _) =
        req(&app, Method::POST, "/api/fs/work/mkdir", &json_h, br#"{"path":"/notes"}"#.to_vec())
            .await;
    assert_eq!(st, StatusCode::OK);

    let boundary = "----fsaexp123";
    let mp_body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"directory\"\r\n\r\n/notes\r\n\
         --{boundary}\r\nContent-Disposition: form-data; name=\"files\"; filename=\"hello.md\"\r\n\
         Content-Type: text/markdown\r\n\r\n# Hello\n<script>alert(1)</script>\r\n\
         --{boundary}\r\nContent-Disposition: form-data; name=\"files\"; filename=\"a.txt\"\r\n\
         Content-Type: text/plain\r\n\r\nfindme line\r\n\
         --{boundary}--\r\n"
    );
    let ct = format!("multipart/form-data; boundary={boundary}");
    let (st, _, b) = req(
        &app,
        Method::POST,
        "/api/fs/work/upload",
        &[("Cookie", &ann), ("Content-Type", &ct)],
        mp_body.into_bytes(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{}", String::from_utf8_lossy(&b));

    let (st, _, b) =
        req(&app, Method::GET, "/api/fs/work/list?path=/notes", &[("Cookie", &ann)], vec![]).await;
    assert_eq!(st, StatusCode::OK);
    let list_s = String::from_utf8(b).unwrap();
    assert!(list_s.contains("hello.md") && list_s.contains("a.txt"), "{list_s}");

    let (st, _, _) = req(
        &app,
        Method::POST,
        "/api/fs/work/copy",
        &json_h,
        br#"{"source":"/notes/a.txt","destination":"/notes/b.txt"}"#.to_vec(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _, _) = req(
        &app,
        Method::POST,
        "/api/fs/work/move",
        &json_h,
        br#"{"source":"/notes/b.txt","destination":"/notes/renamed.txt"}"#.to_vec(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _, b) =
        req(&app, Method::GET, "/api/fs/work/glob?pattern=*.md", &[("Cookie", &ann)], vec![]).await;
    assert_eq!(st, StatusCode::OK);
    assert!(String::from_utf8(b).unwrap().contains("hello.md"));

    let (st, _, b) =
        req(&app, Method::GET, "/api/fs/work/grep?pattern=findme", &[("Cookie", &ann)], vec![])
            .await;
    assert_eq!(st, StatusCode::OK);
    assert!(String::from_utf8(b).unwrap().contains("renamed.txt"));

    let (st, _, b) = req(
        &app,
        Method::GET,
        "/api/fs/work/download-zip?path=/notes",
        &[("Cookie", &ann)],
        vec![],
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(b.starts_with(b"PK"), "zip magic bytes expected");

    let (st, _, _) = req(
        &app,
        Method::POST,
        "/api/fs/work/delete",
        &json_h,
        br#"{"path":"/notes/renamed.txt"}"#.to_vec(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _, b) = req(
        &app,
        Method::GET,
        "/app/trash?mount_id=work",
        &[("Cookie", &ann), ("Accept", "text/html")],
        vec![],
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(String::from_utf8(b).unwrap().contains("renamed.txt"));
}

#[tokio::test]
async fn e2e_0129_e2e003_row_icons_recalculate_through_one_rest_route() {
    use axum::http::{Method, StatusCode};
    let (app, state, _dir) = setup(false).await;
    let ann = sign_in_cookie(&state, "ann@x.io", false).await;
    let bob = sign_in_cookie(&state, "bob@x.io", false).await;
    crate::tools::admin::create_own_project(&state, "ann@x.io", "docs", None).await.unwrap();
    let url = "/api/fs/docs/recalculate?path=/a.txt&kind=conversion";
    // A non member is refused; a member asking for a file that is not there gets a plain refusal.
    let (st, _, _) = req(&app, Method::POST, url, &[("Cookie", &bob)], vec![]).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _, body) = req(&app, Method::POST, url, &[("Cookie", &ann)], vec![]).await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{}", String::from_utf8_lossy(&body));
    let (st, _, _) = req(
        &app,
        Method::POST,
        "/api/fs/docs/recalculate?path=/a.txt&kind=magic",
        &[("Cookie", &ann)],
        vec![],
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    // The script offers the icons.
    let (_, _, js) = req(&app, Method::GET, "/app/assets/js/explorer.js", &[], vec![]).await;
    let js = String::from_utf8(js).unwrap();
    assert!(js.contains("data-recalc-index") && js.contains("data-recalc-conv"));
    // SPEC-0130 FR-8: nothing is folded any more, the Preview of a convertible document
    // shows its metadata text.
    assert!(!js.contains("exp-show-companions") && !js.contains("companions[pvPath]"));
    assert!(js.contains("document-view") && js.contains("showConvertedOrPreview"));
}
