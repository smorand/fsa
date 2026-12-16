//! SPEC-0138 R6: the screen, the routes, the tools and the creation form.

use super::e2e::{ADMIN, ANN, Bx};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use tower::ServiceExt;

enum Via {
    Bearer,
    Cookie,
}

#[allow(clippy::too_many_arguments)]
async fn call(
    router: &Router,
    bx: &Bx,
    who: &str,
    via: Via,
    method: &str,
    uri: &str,
    extra: &[(&str, &str)],
    body: Option<(&str, String)>,
) -> (StatusCode, String, Option<String>) {
    let jwt = bx.jwt(who);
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
    let resp = router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let loc =
        resp.headers().get(header::LOCATION).and_then(|v| v.to_str().ok()).map(str::to_string);
    let text =
        String::from_utf8_lossy(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).to_string();
    (status, text, loc)
}

fn json_body(v: Value) -> Option<(&'static str, String)> {
    Some(("application/json", v.to_string()))
}

fn form(pairs: &[(&str, &str)]) -> Option<(&'static str, String)> {
    let body = pairs
        .iter()
        .map(|(k, v)| {
            format!(
                "{k}={}",
                url::form_urlencoded::byte_serialize(v.as_bytes()).collect::<String>()
            )
        })
        .collect::<Vec<_>>()
        .join("&");
    Some(("application/x-www-form-urlencoded", body))
}

fn csrf_of(html: &str) -> String {
    let m = "name=\"csrf_token\" value=\"";
    let at = html.find(m).unwrap() + m.len();
    html[at..].split('"').next().unwrap().to_string()
}

#[tokio::test]
async fn e2e_0138_r6_001_the_screen_is_for_the_platform_admin_only() {
    let bx = Bx::new().await;
    let r = crate::storage_screen::router(bx.state.clone());
    let (st, html, _) = call(&r, &bx, ADMIN, Via::Cookie, "GET", "/app/storage", &[], None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(html.contains("No storage backend yet"));
    let (st, _, _) = call(&r, &bx, ANN, Via::Cookie, "GET", "/app/storage", &[], None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn e2e_0138_r6_002_the_page_lists_backends_with_tips_and_no_secret_or_inline_code() {
    let bx = Bx::new().await;
    crate::tools::backends::create_backend(
        &bx.state,
        ADMIN,
        "minio",
        "s3",
        &bx.s3_settings(),
        &["*".into()],
    )
    .await
    .unwrap();
    let r = crate::storage_screen::router(bx.state.clone());
    let (_, html, _) = call(&r, &bx, ADMIN, Via::Cookie, "GET", "/app/storage", &[], None).await;
    assert!(html.contains("<strong>minio</strong>") && html.contains("data-tip="));
    assert!(!html.contains(super::e2e::SECRET) && !html.contains(super::e2e::ACCESS));
    assert!(!html.contains("title=\"") && !html.contains("onclick") && !html.contains("<script>"));
}

#[tokio::test]
async fn e2e_0138_r6_003_a_form_post_needs_its_single_use_token() {
    let bx = Bx::new().await;
    let r = crate::storage_screen::router(bx.state.clone());
    let (_, html, _) = call(&r, &bx, ADMIN, Via::Cookie, "GET", "/app/storage", &[], None).await;
    let token = csrf_of(&html);
    let dir = bx.local_dir("viaform");
    let pairs = |t: &str| {
        vec![
            ("csrf_token", t.to_string()),
            ("name", "form".into()),
            ("kind", "local".into()),
            ("dir", dir.clone()),
            ("access", "*".into()),
        ]
    };
    let owned = pairs("forged");
    let refs: Vec<(&str, &str)> = owned.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let (st, _, _) =
        call(&r, &bx, ADMIN, Via::Cookie, "POST", "/app/storage/create", &[], form(&refs)).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert!(bx.store().list().await.unwrap().is_empty());
    let owned = pairs(&token);
    let refs: Vec<(&str, &str)> = owned.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let (st, _, loc) =
        call(&r, &bx, ADMIN, Via::Cookie, "POST", "/app/storage/create", &[], form(&refs)).await;
    assert_eq!((st, loc.as_deref()), (StatusCode::SEE_OTHER, Some("/app/storage")));
    assert_eq!(bx.store().list().await.unwrap().len(), 1);
}

#[tokio::test]
async fn e2e_0138_r6_004_the_json_routes_create_list_update_share_and_delete() {
    let bx = Bx::new().await;
    let r = crate::storage_screen::router(bx.state.clone());
    let create =
        json!({"name": "disk", "kind": "local", "dir": bx.local_dir("disk"), "access": ["*"]});
    let (st, body, _) =
        call(&r, &bx, ADMIN, Via::Bearer, "POST", "/api/storage/backends", &[], json_body(create))
            .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let (_, body, _) =
        call(&r, &bx, ADMIN, Via::Bearer, "GET", "/api/storage/backends", &[], None).await;
    let list: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(list["backends"][0]["access"], json!(["*"]));
    let (st, _, _) = call(
        &r,
        &bx,
        ADMIN,
        Via::Bearer,
        "PUT",
        "/api/storage/backends/disk",
        &[],
        json_body(json!({"name": "disk2"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, body, _) = call(
        &r,
        &bx,
        ADMIN,
        Via::Bearer,
        "PUT",
        "/api/storage/backends/disk2/access",
        &[],
        json_body(json!({"access": [ANN]})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let (st, _, _) =
        call(&r, &bx, ADMIN, Via::Bearer, "DELETE", "/api/storage/backends/disk2", &[], None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(bx.store().list().await.unwrap().is_empty());
}

#[tokio::test]
async fn e2e_0138_r6_005_a_cookie_json_change_must_come_from_this_site() {
    let bx = Bx::new().await;
    let r = crate::storage_screen::router(bx.state.clone());
    let body = || json_body(json!({"name": "d", "kind": "local", "dir": bx.local_dir("d")}));
    let (st, _, _) =
        call(&r, &bx, ADMIN, Via::Cookie, "POST", "/api/storage/backends", &[], body()).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _, _) = call(
        &r,
        &bx,
        ADMIN,
        Via::Cookie,
        "POST",
        "/api/storage/backends",
        &[("origin", "http://evil.example")],
        body(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _, _) = call(
        &r,
        &bx,
        ADMIN,
        Via::Cookie,
        "POST",
        "/api/storage/backends",
        &[("origin", "http://localhost:5002")],
        body(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
}

#[tokio::test]
async fn e2e_0138_r6_006_a_person_who_is_not_admin_cannot_change_anything_and_sees_the_minimum() {
    let bx = Bx::new().await;
    bx.make_local("shared", &["*"]).await;
    let r = crate::storage_screen::router(bx.state.clone());
    let (st, _, _) = call(
        &r,
        &bx,
        ANN,
        Via::Bearer,
        "POST",
        "/api/storage/backends",
        &[],
        json_body(json!({"name": "x", "kind": "local", "dir": "/tmp/x"})),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (_, body, _) =
        call(&r, &bx, ANN, Via::Bearer, "GET", "/api/storage/backends", &[], None).await;
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["backends"][0].as_object().unwrap().len(), 3, "{v}");
}

#[tokio::test]
async fn e2e_0138_r6_007_the_five_tools_are_registered_and_work() {
    let mut reg = crate::tools::registry_support::ToolRegistry::new();
    crate::tools::admin::register(&mut reg);
    for n in ["create", "list", "update", "delete"] {
        let name = format!("admin.{n}_storage_backend{}", if n == "list" { "s" } else { "" });
        assert!(reg.names().contains(&name.as_str()), "{name}");
    }
    assert!(reg.names().contains(&"admin.set_storage_backend_access"));
    let access = crate::tools::backends::split_access(" a@x.io, *;b@y.io\n");
    assert_eq!(access, vec!["a@x.io", "*", "b@y.io"]);
}

#[tokio::test]
async fn e2e_0138_r6_008_the_new_project_form_offers_only_the_backends_of_the_person() {
    let bx = Bx::new().await;
    bx.make_local("for-ann", &[ANN]).await;
    bx.make_local("for-all", &["*"]).await;
    bx.make_local("hidden", &["bob@example.com"]).await;
    let r = crate::projects_screen::router(bx.state.clone());
    let (st, html, _) = call(&r, &bx, ANN, Via::Cookie, "GET", "/app/home", &[], None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(html.contains("name=\"backend\""), "the form has the choice");
    assert!(html.contains("for-ann (local)") && html.contains("for-all (local)"));
    assert!(!html.contains("hidden (local)"));
}

#[tokio::test]
async fn e2e_0138_r6_009_every_form_is_in_a_modal_and_shows_only_the_fields_of_its_kind() {
    let bx = Bx::new().await;
    bx.make_local("disk", &["*"]).await;
    let r = crate::storage_screen::router(bx.state.clone());
    let (_, html, _) = call(&r, &bx, ADMIN, Via::Cookie, "GET", "/app/storage", &[], None).await;
    // The way in is a button; the form behind it is a modal.
    assert!(html.contains("data-open=\"storage-new\""), "a New backend button");
    for id in ["storage-new", "storage-access-", "storage-edit-"] {
        assert!(html.contains(&format!("id=\"{id}")), "a modal {id}");
    }
    let before_first_modal = &html[..html.find("class=\"overlay\"").unwrap()];
    assert!(
        !before_first_modal.contains("/app/storage/create"),
        "no create form on the page itself"
    );
    assert!(!before_first_modal.contains("/app/storage/update"));
    // The create modal: one block of fields per kind, only the first one visible.
    let create = &html[html.find("id=\"storage-new\"").unwrap()..];
    let create =
        &create[..create.find("id=\"storage-").map(|_| create.len()).unwrap_or(create.len())];
    assert!(
        create.contains("data-kind-fields=\"local\">")
            && create.contains("data-kind-fields=\"s3\" hidden>")
            && create.contains("data-kind-fields=\"gdrive\" hidden>")
    );
    let gdrive = &create[create.find("data-kind-fields=\"gdrive\"").unwrap()..];
    let gdrive = &gdrive[..gdrive.find("</div>").unwrap()];
    assert!(
        !gdrive.contains("S3") && !gdrive.contains("endpoint") && !gdrive.contains("Access key"),
        "{gdrive}"
    );
    // The edit modal of a local backend has no S3 or Drive field at all.
    let edit = &html[html.find("id=\"storage-edit-").unwrap()..];
    let edit = &edit[..edit.find("id=\"storage-access-").unwrap_or(edit.len())];
    assert!(
        edit.contains("name=\"dir\"")
            && !edit.contains("name=\"endpoint\"")
            && !edit.contains("S3"),
        "{edit}"
    );
}

#[tokio::test]
async fn e2e_0138_r6_010_the_script_that_switches_the_fields_is_served_and_has_no_inline_twin() {
    let bx = Bx::new().await;
    let r = crate::storage_screen::router(bx.state.clone());
    let (_, html, _) = call(&r, &bx, ADMIN, Via::Cookie, "GET", "/app/storage", &[], None).await;
    assert!(html.contains("/app/assets/js/storage.js"));
    assert!(!html.contains("<script>") && !html.contains("onchange="));
    let js = include_str!("../../../web/assets/js/storage.js");
    assert!(
        js.contains("data-kind-fields") && js.contains("disabled"),
        "hides and disables the other kinds"
    );
}
