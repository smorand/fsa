//! SPEC-0144 R5: the `/app/sharepoint` screen.

use super::harness::{FOLDER_URL, OWNER, Sk};
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use tower::ServiceExt;

enum Via {
    Cookie,
}

async fn call(
    sk: &Sk,
    who: &str,
    via: Via,
    method: &str,
    uri: &str,
    extra: &[(&str, &str)],
    body: Option<(&str, String)>,
) -> (StatusCode, String, Option<String>) {
    let router = sk.router.clone();
    let jwt = sk.jwt(who);
    let mut req = Request::builder().method(method).uri(uri).header(header::HOST, "localhost:5002");
    req = match via {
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

/// The page of the owner and the token its forms carry.
async fn page(sk: &Sk) -> (String, String) {
    let (st, html, _) = call(sk, OWNER, Via::Cookie, "GET", "/app/sharepoint", &[], None).await;
    assert_eq!(st, StatusCode::OK);
    let token = csrf_of(&html);
    (html, token)
}

fn in_window(html: &str, id: &str, action: &str) -> bool {
    match (html.find(&format!("id=\"{id}\"")), html.find(&format!("action=\"{action}\""))) {
        (Some(w), Some(f)) => w < f,
        _ => false,
    }
}

#[tokio::test]
async fn e2e_0144_r5_001_a_disabled_sharepoint_says_so_and_offers_nothing() {
    let sk = Sk::with(|c| c.sharepoint.enabled = false).await;
    let (st, html, _) = call(&sk, OWNER, Via::Cookie, "GET", "/app/sharepoint", &[], None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(html.contains("SharePoint is not enabled"));
    assert!(!html.contains("Link a folder") && !html.contains("/app/sharepoint/connect"));
}

#[tokio::test]
async fn e2e_0144_r5_002_a_visitor_who_is_not_connected_is_offered_the_connection_only() {
    let sk = Sk::new().await;
    let (st, html, _) = call(&sk, OWNER, Via::Cookie, "GET", "/app/sharepoint", &[], None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        html.contains("action=\"/app/sharepoint/connect\"") && html.contains("Connect SharePoint")
    );
    assert!(html.contains("Connect your Microsoft account to link a folder."));
    assert!(!html.contains("sharepoint-link-proj"));
}

#[tokio::test]
async fn e2e_0144_r5_003_linking_and_disconnecting_open_in_windows_and_the_rest_is_direct() {
    let sk = Sk::new().await;
    sk.connect(OWNER).await;
    let (html, _) = page(&sk).await;
    assert!(html.contains("Connected as <strong>alice@example.com</strong>"));
    assert!(html.contains("<td>proj</td>") && !html.contains("<td>other</td>"));
    assert!(!html.contains("Redirect URL"), "no redirect address with the device code flow");
    assert!(in_window(&html, "sharepoint-link-proj", "/app/sharepoint/link"));
    assert!(in_window(&html, "sharepoint-disconnect", "/app/sharepoint/disconnect"));
    assert!(!html.contains("class=\"overlay open\""), "nothing open on a plain visit");
    assert!(!html.contains(" title=\""), "tips use data-tip");
    assert!(!html.contains("onclick") && !html.contains("<script>") && !html.contains("<style"));
    assert!(!html.contains(super::fake::REFRESH));
}

#[tokio::test]
async fn e2e_0144_r5_004_connecting_shows_the_code_to_type_then_the_account() {
    let sk = Sk::new().await;
    sk.ms.m.lock().unwrap().pending_polls = 1_000_000;
    let (_, html, _) = call(&sk, OWNER, Via::Cookie, "GET", "/app/sharepoint", &[], None).await;
    let token = csrf_of(&html);
    let fields = [("csrf_token", token.as_str())];
    let (st, _, loc) =
        call(&sk, OWNER, Via::Cookie, "POST", "/app/sharepoint/connect", &[], form(&fields)).await;
    assert_eq!((st, loc.as_deref()), (StatusCode::SEE_OTHER, Some("/app/sharepoint")));
    let (_, html, _) = call(&sk, OWNER, Via::Cookie, "GET", "/app/sharepoint", &[], None).await;
    assert!(html.contains("ABCD-EFGH"), "the code to type");
    assert!(html.contains("https://microsoft.com/devicelogin"));
    assert!(html.contains("check again"));
    assert!(!html.contains("/app/sharepoint/callback") && !html.contains("client_secret"));
    sk.ms.m.lock().unwrap().pending_polls = 0;
    sk.wait_for_account(OWNER).await;
    let (_, html, _) = call(&sk, OWNER, Via::Cookie, "GET", "/app/sharepoint", &[], None).await;
    assert!(html.contains("Connected as <strong>alice@example.com</strong>"));
    assert!(!html.contains("ABCD-EFGH"), "the code is gone once used");
}

#[tokio::test]
async fn e2e_0144_r5_009_a_refused_sign_in_is_shown_with_the_button_again() {
    let sk = Sk::new().await;
    sk.ms.m.lock().unwrap().denied = true;
    let (_, html, _) = call(&sk, OWNER, Via::Cookie, "GET", "/app/sharepoint", &[], None).await;
    let token = csrf_of(&html);
    let fields = [("csrf_token", token.as_str())];
    call(&sk, OWNER, Via::Cookie, "POST", "/app/sharepoint/connect", &[], form(&fields)).await;
    for _ in 0..100 {
        let (_, html, _) = call(&sk, OWNER, Via::Cookie, "GET", "/app/sharepoint", &[], None).await;
        if html.contains("authorization_declined") {
            assert!(html.contains("class=\"alert danger\"") && html.contains("Connect SharePoint"));
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("the refusal never showed");
}

#[tokio::test]
async fn e2e_0144_r5_010_the_connect_route_is_a_post_with_its_token_only() {
    let sk = Sk::new().await;
    let (st, _, _) =
        call(&sk, OWNER, Via::Cookie, "GET", "/app/sharepoint/connect", &[], None).await;
    assert_eq!(st, StatusCode::METHOD_NOT_ALLOWED);
    let forged = [("csrf_token", "forged")];
    let (st, _, _) =
        call(&sk, OWNER, Via::Cookie, "POST", "/app/sharepoint/connect", &[], form(&forged)).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(sk.ms.count("devicecode"), 0);
}

#[tokio::test]
async fn e2e_0144_r5_005_a_form_post_needs_its_single_use_token() {
    let sk = Sk::new().await;
    sk.connect(OWNER).await;
    let (_, token) = page(&sk).await;
    let fields = |t: &str| {
        vec![
            ("csrf_token", t.to_string()),
            ("project_id", "proj".to_string()),
            ("folder", FOLDER_URL.to_string()),
        ]
    };
    let owned = fields("forged");
    let refs: Vec<(&str, &str)> = owned.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let (st, _, _) =
        call(&sk, OWNER, Via::Cookie, "POST", "/app/sharepoint/link", &[], form(&refs)).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert!(sk.store().link("proj").await.unwrap().is_none());
    let owned = fields(&token);
    let refs: Vec<(&str, &str)> = owned.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let (st, _, loc) =
        call(&sk, OWNER, Via::Cookie, "POST", "/app/sharepoint/link", &[], form(&refs)).await;
    assert_eq!((st, loc.as_deref()), (StatusCode::SEE_OTHER, Some("/app/sharepoint")));
    assert!(sk.store().link("proj").await.unwrap().is_some());
    let (st, _, _) =
        call(&sk, OWNER, Via::Cookie, "POST", "/app/sharepoint/link", &[], form(&refs)).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "the token is single use");
}

#[tokio::test]
async fn e2e_0144_r5_006_a_refused_link_reopens_its_window_with_what_was_typed() {
    let sk = Sk::new().await;
    sk.connect(OWNER).await;
    let (_, token) = page(&sk).await;
    let fields = [
        ("csrf_token", token.as_str()),
        ("project_id", "proj"),
        ("folder", "https://example.com/not-sharepoint"),
        ("target_dir", "/typed"),
    ];
    let (st, html, _) =
        call(&sk, OWNER, Via::Cookie, "POST", "/app/sharepoint/link", &[], form(&fields)).await;
    assert!(st.is_client_error(), "{st}");
    assert!(html.contains("class=\"overlay open\" id=\"sharepoint-link-proj\""), "{html}");
    assert!(html.contains("value=\"https://example.com/not-sharepoint\""));
    assert!(html.contains("value=\"/typed\""));
    assert!(html.contains("class=\"alert danger\""), "the reason is in the window");
    assert!(sk.store().link("proj").await.unwrap().is_none());
}

#[tokio::test]
async fn e2e_0144_r5_007_a_linked_folder_syncs_in_one_click_and_unlinks_after_asking() {
    let sk = Sk::new().await;
    sk.ms.file("a", "a.txt", "root-item", b"AAA");
    sk.linked().await;
    let (html, token) = page(&sk).await;
    let sync = html.find("action=\"/app/sharepoint/sync\"").expect("Sync now");
    let last_window = html[..sync].rfind("class=\"overlay").unwrap();
    assert!(html[last_window..sync].contains("modal-f"), "Sync now stays direct");
    assert!(in_window(&html, "sharepoint-unlink-proj", "/app/sharepoint/unlink"));
    let fields = [("csrf_token", token.as_str()), ("project_id", "proj")];
    let (st, _, _) =
        call(&sk, OWNER, Via::Cookie, "POST", "/app/sharepoint/sync", &[], form(&fields)).await;
    assert_eq!(st, StatusCode::SEE_OTHER);
    for _ in 0..100 {
        if sk.read("/sharepoint/a.txt").await.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(sk.read("/sharepoint/a.txt").await.unwrap(), b"AAA");
}

#[tokio::test]
async fn e2e_0144_r5_008_a_member_who_is_not_the_owner_cannot_link_through_the_form() {
    let sk = Sk::new().await;
    sk.connect(OWNER).await;
    let (_, token) = page(&sk).await;
    let fields = [("csrf_token", token.as_str()), ("project_id", "proj"), ("folder", FOLDER_URL)];
    let (st, _, _) = call(
        &sk,
        "bob@example.com",
        Via::Cookie,
        "POST",
        "/app/sharepoint/link",
        &[],
        form(&fields),
    )
    .await;
    assert_ne!(st, StatusCode::SEE_OTHER);
    assert!(sk.store().link("proj").await.unwrap().is_none());
}
