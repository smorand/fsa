//! SPEC-0137 R6: the `/app/drive` screen and the `/api/drive` routes.

use super::harness::{Dk, OWNER};
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use tower::ServiceExt;

enum Via {
    Bearer,
    Cookie,
}

async fn call(
    dk: &Dk,
    who: &str,
    via: Via,
    method: &str,
    uri: &str,
    extra: &[(&str, &str)],
    body: Option<(&str, String)>,
) -> (StatusCode, String, Option<String>) {
    let router = dk.router.clone();
    let jwt = dk.jwt(who);
    let mut req = Request::builder().method(method).uri(uri).header(header::HOST, "localhost:5002");
    req = match via {
        Via::Bearer => req.header(header::AUTHORIZATION, format!("Bearer {jwt}")),
        Via::Cookie => req.header(header::COOKIE, format!("mcpfs_token={jwt}")),
    };
    for (k, v) in extra {
        req = req.header(*k, *v);
    }
    let req = match body {
        Some((ct, b)) => req.header(header::CONTENT_TYPE, ct).body(Body::from(b)).unwrap(),
        None => req.body(Body::empty()).unwrap(),
    };
    let resp = router.oneshot(req).await.unwrap();
    let status = resp.status();
    let location =
        resp.headers().get(header::LOCATION).and_then(|v| v.to_str().ok()).map(str::to_string);
    let text =
        String::from_utf8_lossy(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).to_string();
    (status, text, location)
}

fn form(pairs: &[(&str, &str)]) -> Option<(&'static str, String)> {
    let body =
        pairs.iter().map(|(k, v)| format!("{k}={}", urlencoding(v))).collect::<Vec<_>>().join("&");
    Some(("application/x-www-form-urlencoded", body))
}

fn urlencoding(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

fn csrf_of(html: &str) -> String {
    let at =
        html.find("name=\"csrf_token\" value=\"").unwrap() + "name=\"csrf_token\" value=\"".len();
    html[at..].split('"').next().unwrap().to_string()
}

#[tokio::test]
async fn e2e_0137_r6_001_a_disabled_drive_says_so_and_offers_nothing() {
    let dk = Dk::with(|c| c.drive.enabled = false).await;
    let (st, html, _) = call(&dk, OWNER, Via::Cookie, "GET", "/app/drive", &[], None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(html.contains("Google Drive is not enabled"));
    assert!(!html.contains("/app/drive/connect"));
    let (st, _, _) = call(&dk, OWNER, Via::Cookie, "GET", "/app/drive/connect", &[], None).await;
    assert_ne!(st, StatusCode::SEE_OTHER, "no redirect to Google");
    let (st, body, _) = call(
        &dk,
        OWNER,
        Via::Bearer,
        "PUT",
        "/api/drive/links/proj",
        &[],
        Some(("application/json", json!({"folder": "x"}).to_string())),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_IMPLEMENTED, "{body}");
}

#[tokio::test]
async fn e2e_0137_r6_002_the_page_shows_my_projects_with_tips_and_no_inline_code() {
    let dk = Dk::new().await;
    dk.connect(OWNER).await;
    let (st, html, _) = call(&dk, OWNER, Via::Cookie, "GET", "/app/drive", &[], None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(html.contains("Connected as <strong>alice@gmail.com</strong>"));
    assert!(
        html.contains("<td>proj</td>") && !html.contains("<td>other</td>"),
        "only projects I own"
    );
    assert!(html.contains("name=\"folder\"") && html.contains("data-tip="));
    assert!(!html.contains("title=\""), "tips use data-tip");
    assert!(!html.contains("onclick") && !html.contains("<script>"), "no inline code");
    assert!(!html.contains(super::fake::REFRESH));
}

#[tokio::test]
async fn e2e_0137_r6_003_the_browser_round_trip_connects_the_account() {
    let dk = Dk::new().await;
    let (st, _, loc) = call(&dk, OWNER, Via::Cookie, "GET", "/app/drive/connect", &[], None).await;
    assert_eq!(st, StatusCode::SEE_OTHER);
    let loc = loc.unwrap();
    assert!(loc.starts_with(&dk.google.base), "{loc}");
    assert!(
        loc.contains("redirect_uri=http%3A%2F%2Flocalhost%3A5002%2Fapp%2Fdrive%2Fcallback"),
        "{loc}"
    );
    let uri = format!("/app/drive/callback?code=good-code&state={}", Dk::state_of(&loc));
    let (st, _, loc) = call(&dk, OWNER, Via::Cookie, "GET", &uri, &[], None).await;
    assert_eq!((st, loc.as_deref()), (StatusCode::SEE_OTHER, Some("/app/drive")));
    assert!(dk.store().account(OWNER).await.unwrap().is_some());
    let denied =
        call(&dk, OWNER, Via::Cookie, "GET", "/app/drive/callback?error=access_denied", &[], None)
            .await;
    assert_ne!(denied.0, StatusCode::SEE_OTHER);
}

#[tokio::test]
async fn e2e_0137_r6_004_a_form_post_needs_its_single_use_token() {
    let dk = Dk::new().await;
    dk.connect(OWNER).await;
    let (_, html, _) = call(&dk, OWNER, Via::Cookie, "GET", "/app/drive", &[], None).await;
    let token = csrf_of(&html);
    let pairs = |t: &str| {
        vec![
            ("csrf_token", t.to_string()),
            ("project_id", "proj".to_string()),
            ("folder", "root-folder-id".to_string()),
        ]
    };
    let owned = pairs("forged");
    let refs: Vec<(&str, &str)> = owned.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let (st, _, _) =
        call(&dk, OWNER, Via::Cookie, "POST", "/app/drive/link", &[], form(&refs)).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert!(dk.store().link("proj").await.unwrap().is_none());
    let owned = pairs(&token);
    let refs: Vec<(&str, &str)> = owned.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let (st, _, loc) =
        call(&dk, OWNER, Via::Cookie, "POST", "/app/drive/link", &[], form(&refs)).await;
    assert_eq!((st, loc.as_deref()), (StatusCode::SEE_OTHER, Some("/app/drive")));
    assert!(dk.store().link("proj").await.unwrap().is_some());
    let (st, _, _) =
        call(&dk, OWNER, Via::Cookie, "POST", "/app/drive/link", &[], form(&refs)).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "the token is single use");
    let (_, html, _) = call(&dk, OWNER, Via::Cookie, "GET", "/app/drive", &[], None).await;
    assert!(html.contains("<strong>Shared</strong> into <code>/drive</code>"));
}

#[tokio::test]
async fn e2e_0137_r6_005_the_json_routes_link_sync_and_unlink() {
    let dk = Dk::new().await;
    dk.google.file("f-json-00001", "j.txt", "root-folder-id", b"json");
    dk.connect(OWNER).await;
    let put = |b: Value| Some(("application/json", b.to_string()));
    let (st, body, _) = call(
        &dk,
        OWNER,
        Via::Bearer,
        "PUT",
        "/api/drive/links/proj",
        &[],
        put(json!({"folder": "root-folder-id"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let (st, body, _) =
        call(&dk, OWNER, Via::Bearer, "POST", "/api/drive/links/proj/sync", &[], None).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{body}");
    let mut done = Value::Null;
    for _ in 0..100 {
        let (_, body, _) = call(&dk, OWNER, Via::Bearer, "GET", "/api/drive", &[], None).await;
        let v: Value = serde_json::from_str(&body).unwrap();
        if v["projects"][0]["link"]["last_status"] == "ok" {
            done = v;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(done["projects"][0]["link"]["last_summary"]["added"], 1, "{done}");
    assert_eq!(dk.read("/drive/j.txt").await.unwrap(), b"json");
    let (st, _, _) =
        call(&dk, OWNER, Via::Bearer, "DELETE", "/api/drive/links/proj", &[], None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(dk.store().link("proj").await.unwrap().is_none());
    let (st, _, _) = call(&dk, OWNER, Via::Bearer, "DELETE", "/api/drive/account", &[], None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(dk.store().account(OWNER).await.unwrap().is_none());
}

#[tokio::test]
async fn e2e_0137_r6_006_a_cookie_json_call_must_come_from_this_site_and_others_are_refused() {
    let dk = Dk::new().await;
    dk.connect(OWNER).await;
    let body = || Some(("application/json", json!({"folder": "root-folder-id"}).to_string()));
    let (st, _, _) =
        call(&dk, OWNER, Via::Cookie, "PUT", "/api/drive/links/proj", &[], body()).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "no Origin");
    let (st, _, _) = call(
        &dk,
        OWNER,
        Via::Cookie,
        "PUT",
        "/api/drive/links/proj",
        &[("origin", "http://evil.example")],
        body(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "foreign Origin");
    let (st, _, _) = call(
        &dk,
        OWNER,
        Via::Cookie,
        "PUT",
        "/api/drive/links/proj",
        &[("origin", "http://localhost:5002")],
        body(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _, _) =
        call(&dk, "bob@example.com", Via::Bearer, "PUT", "/api/drive/links/proj", &[], body())
            .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "not the owner");
    let (st, _, _) = call(&dk, OWNER, Via::Cookie, "GET", "/api/drive", &[], None).await;
    assert_eq!(st, StatusCode::OK, "reading needs no Origin");
}

#[tokio::test]
async fn e2e_0137_r6_007_the_person_menu_lists_drive_only_when_enabled() {
    for enabled in [true, false] {
        let dk = Dk::with(|c| c.drive.enabled = enabled).await;
        let router = crate::deleted_projects_screen::router(dk.state.clone());
        let req = Request::builder()
            .uri("/app/deleted-projects")
            .header(header::AUTHORIZATION, format!("Bearer {}", dk.jwt(OWNER)))
            .body(Body::empty())
            .unwrap();
        let html = String::from_utf8_lossy(
            &to_bytes(router.oneshot(req).await.unwrap().into_body(), usize::MAX).await.unwrap(),
        )
        .to_string();
        assert_eq!(html.contains("href=\"/app/drive\""), enabled, "enabled={enabled}");
    }
}

// ---- SPEC-0142: the actions open in windows -----------------------------------------------

/// The page of the owner and the token its forms carry.
async fn drive_page(dk: &Dk) -> (String, String) {
    let (st, html, _) = call(dk, OWNER, Via::Cookie, "GET", "/app/drive", &[], None).await;
    assert_eq!(st, StatusCode::OK);
    let token = csrf_of(&html);
    (html, token)
}

/// Whether the form posting to `action` sits inside the window `id`.
fn in_window(html: &str, id: &str, action: &str) -> bool {
    match (html.find(&format!("id=\"{id}\"")), html.find(&format!("action=\"{action}\""))) {
        (Some(w), Some(f)) => w < f,
        _ => false,
    }
}

#[tokio::test]
async fn e2e_0142_d_001_linking_and_disconnecting_open_in_windows() {
    let dk = Dk::new().await;
    dk.connect(OWNER).await;
    let (html, _) = drive_page(&dk).await;
    assert!(html.contains("data-open=\"drive-link-proj\""));
    assert!(in_window(&html, "drive-link-proj", "/app/drive/link"));
    assert!(html.contains("data-open=\"drive-disconnect\""));
    assert!(in_window(&html, "drive-disconnect", "/app/drive/disconnect"));
    assert!(html.matches("data-close").count() >= 2, "each window can be cancelled");
    let before_windows = &html[..html.find("class=\"overlay").unwrap()];
    assert!(!before_windows.contains("action=\"/app/drive/link\""));
    assert!(!before_windows.contains("action=\"/app/drive/disconnect\""));
    assert!(!html.contains("class=\"overlay open\""), "no window is open on a plain visit");
}

#[tokio::test]
async fn e2e_0142_d_002_a_linked_folder_syncs_in_one_click_and_unlinks_after_asking() {
    let dk = Dk::new().await;
    dk.connect(OWNER).await;
    let (_, token) = drive_page(&dk).await;
    let owned =
        [("csrf_token", token.as_str()), ("project_id", "proj"), ("folder", "root-folder-id")];
    let (st, _, _) =
        call(&dk, OWNER, Via::Cookie, "POST", "/app/drive/link", &[], form(&owned)).await;
    assert_eq!(st, StatusCode::SEE_OTHER);
    let (html, _) = drive_page(&dk).await;
    // The last window opened before the Sync form is complete (it has its button row): the form
    // is not inside it.
    let sync = html.find("action=\"/app/drive/sync\"").expect("Sync now");
    let last_window = html[..sync].rfind("class=\"overlay").unwrap();
    assert!(html[last_window..sync].contains("modal-f"), "Sync now stays direct");
    assert!(html.contains("data-open=\"drive-unlink-proj\""));
    assert!(in_window(&html, "drive-unlink-proj", "/app/drive/unlink"));
    let unlink = html.find("action=\"/app/drive/unlink\"").unwrap();
    assert!(html[..unlink].rfind("id=\"drive-unlink-proj\"").is_some(), "only inside its window");
}

#[tokio::test]
async fn e2e_0142_d_003_a_refused_link_reopens_its_window_with_what_was_typed() {
    let dk = Dk::new().await;
    dk.connect(OWNER).await;
    let (_, token) = drive_page(&dk).await;
    let fields = [
        ("csrf_token", token.as_str()),
        ("project_id", "proj"),
        ("folder", "https://example.com/not-a-drive-folder"),
        ("target_dir", "/typed"),
    ];
    let (st, html, _) =
        call(&dk, OWNER, Via::Cookie, "POST", "/app/drive/link", &[], form(&fields)).await;
    assert!(st.is_client_error(), "{st}");
    assert!(html.contains("class=\"overlay open\" id=\"drive-link-proj\""), "{html}");
    assert!(html.contains("value=\"https://example.com/not-a-drive-folder\""));
    assert!(html.contains("value=\"/typed\""));
    assert!(html.contains("class=\"alert danger\""), "the reason is in the window");
    assert!(dk.store().link("proj").await.unwrap().is_none(), "nothing was linked");
}

#[tokio::test]
async fn e2e_0142_d_004_a_disconnect_post_still_needs_its_token_and_changes_nothing_without_it() {
    let dk = Dk::new().await;
    dk.connect(OWNER).await;
    let fields = [("csrf_token", "forged")];
    let (st, _, _) =
        call(&dk, OWNER, Via::Cookie, "POST", "/app/drive/disconnect", &[], form(&fields)).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert!(dk.store().account(OWNER).await.unwrap().is_some());
}

#[tokio::test]
async fn e2e_0142_d_005_the_windows_carry_tips_and_no_title_or_inline_code() {
    let dk = Dk::new().await;
    dk.connect(OWNER).await;
    let (html, _) = drive_page(&dk).await;
    assert!(!html.contains(" title=\""));
    assert!(!html.contains("onclick") && !html.contains("<script>") && !html.contains("<style"));
    assert!(html.contains("data-tip=\"Choose the Drive folder this project copies from\""));
}

#[tokio::test]
async fn e2e_0142_d_006_without_a_connection_there_is_no_link_window() {
    let dk = Dk::new().await;
    let (st, html, _) = call(&dk, OWNER, Via::Cookie, "GET", "/app/drive", &[], None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(!html.contains("drive-link-proj") && !html.contains("drive-disconnect"));
    assert!(html.contains("Connect your Google account to link a folder."));
}
