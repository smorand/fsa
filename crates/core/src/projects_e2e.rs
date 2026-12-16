//! Tests for SPEC-0123 (BL-0186): home page, navigation and projects.

use crate::config::{AuthConfig, ServerConfig};
use crate::errors::code;
use crate::keys;
use crate::state::AppState;
use crate::tools::admin;
use axum::Router;
use serde_json::json;
use std::sync::Arc;

async fn test_app(admins: &[&str]) -> (Router, Arc<AppState>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (_, public) = keys::write_keypair(root.join("keys")).unwrap();
    let mut c = ServerConfig::default();
    c.auth.jwt.public_key_path = public.display().to_string();
    c.infra.meta.dir = root.join("volumes").display().to_string();
    c.infra.blob.dir = root.join("blobs").display().to_string();
    c.infra.admin.path = root.join("admin.db").display().to_string();
    c.auth.admins = admins.iter().map(|a| a.to_string()).collect();
    let (app, state) = crate::app::build_with_state(c).await.unwrap();
    (app, state, dir)
}

#[test]
fn e2e_0123_ut001_allow_project_creation_default_and_serde() {
    assert!(AuthConfig::default().allow_project_creation);
    let parsed: AuthConfig = serde_json::from_value(json!({})).unwrap();
    assert!(parsed.allow_project_creation);
    let off: AuthConfig = serde_json::from_value(json!({"allow_project_creation": false})).unwrap();
    assert!(!off.allow_project_creation);
}

#[tokio::test]
async fn e2e_0123_it001_create_own_project_and_live_setting_toggle() {
    let (_app, state, _dir) = test_app(&["root@x.io"]).await;
    assert!(state.allow_project_creation().await);

    // Non admin creates a project and becomes its owner, volume provisioned.
    let p = admin::create_own_project(&state, "ann@x.io", "my-proj", None).await.unwrap();
    assert_eq!(p.id, "my-proj");
    assert_eq!(p.owner, "ann@x.io");
    assert!(state.authorize("my-proj", "ann@x.io").await.is_ok());

    // Duplicate and invalid ids refused.
    assert_eq!(
        admin::create_own_project(&state, "ann@x.io", "my-proj", None).await.unwrap_err().code,
        code::PROJECT_EXISTS
    );
    assert!(admin::create_own_project(&state, "ann@x.io", "../bad", None).await.is_err());

    // Admin disables self service creation live in DB.
    crate::tools::settings::set_setting(
        &state,
        "root@x.io",
        "auth",
        json!({"allow_project_creation": false}),
    )
    .await
    .unwrap();
    assert!(!state.allow_project_creation().await);
    assert_eq!(
        admin::create_own_project(&state, "ann@x.io", "second", None).await.unwrap_err().code,
        code::FORBIDDEN
    );
    // Platform admin can still create projects.
    let p_adm = admin::create_own_project(&state, "root@x.io", "adm-proj", None).await.unwrap();
    assert_eq!(p_adm.owner, "root@x.io");
}

#[tokio::test]
async fn e2e_0123_it002_transfer_ownership_and_owner_protection() {
    let (_app, state, _dir) = test_app(&["root@x.io"]).await;
    admin::create_own_project(&state, "ann@x.io", "team", None).await.unwrap();
    admin::add_member_for(&state, "ann@x.io", "team", "bob@x.io").await.unwrap();

    // Removing the owner is refused before transfer.
    assert!(admin::remove_member_for(&state, "ann@x.io", "team", "ann@x.io").await.is_err());
    // Plain member cannot add/remove/transfer.
    assert_eq!(
        admin::add_member_for(&state, "bob@x.io", "team", "carol@x.io").await.unwrap_err().code,
        code::FORBIDDEN
    );
    assert_eq!(
        admin::transfer_owner_for(&state, "bob@x.io", "team", "bob@x.io").await.unwrap_err().code,
        code::FORBIDDEN
    );

    // Owner transfers to bob: bob becomes owner, ann becomes plain member.
    let transferred =
        admin::transfer_owner_for(&state, "ann@x.io", "team", "bob@x.io").await.unwrap();
    assert_eq!(transferred.owner, "bob@x.io");
    let members = state.admin.list_members("team").await.unwrap();
    let ann_role = members.iter().find(|m| m.person == "ann@x.io").unwrap().role.as_str();
    let bob_role = members.iter().find(|m| m.person == "bob@x.io").unwrap().role.as_str();
    assert_eq!((ann_role, bob_role), ("member", "owner"));

    // Ann can no longer manage members; bob can now remove ann.
    assert_eq!(
        admin::add_member_for(&state, "ann@x.io", "team", "dan@x.io").await.unwrap_err().code,
        code::FORBIDDEN
    );
    admin::remove_member_for(&state, "bob@x.io", "team", "ann@x.io").await.unwrap();
    assert!(state.authorize("team", "ann@x.io").await.is_err());
}

#[tokio::test]
async fn e2e_0123_it003_admin_manages_project_without_file_access() {
    let (_app, state, _dir) = test_app(&["root@x.io"]).await;
    admin::create_own_project(&state, "ann@x.io", "secret", None).await.unwrap();

    // Platform admin is not a member: file access is still refused.
    assert_eq!(state.authorize("secret", "root@x.io").await.unwrap_err().code, code::FORBIDDEN);
    // Platform admin can still set quota and add members.
    admin::set_quota_for(&state, "root@x.io", "secret", Some(25)).await.unwrap();
    admin::add_member_for(&state, "root@x.io", "secret", "bob@x.io").await.unwrap();
    let p = state.admin.get_project("secret").await.unwrap().unwrap();
    assert_eq!(p.quota_bytes, Some(25 * 1024 * 1024));
    assert_eq!(state.authorize("secret", "root@x.io").await.unwrap_err().code, code::FORBIDDEN);
}

const HTML: (&str, &str) = ("Accept", "text/html");
const FORM: (&str, &str) = ("Content-Type", "application/x-www-form-urlencoded");

async fn send_req(
    app: &Router,
    method: axum::http::Method,
    uri: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (axum::http::StatusCode, axum::http::HeaderMap, String) {
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use tower::ServiceExt;

    let mut b = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    let r = app.clone().oneshot(b.body(Body::from(body.to_string())).unwrap()).await.unwrap();
    let st = r.status();
    let hm = r.headers().clone();
    let bytes = to_bytes(r.into_body(), usize::MAX).await.unwrap();
    (st, hm, String::from_utf8_lossy(&bytes).into_owned())
}

fn field_last(body: &str, name: &str) -> String {
    let needle = format!("name=\"{name}\" value=\"");
    body.rsplit(&needle)
        .next()
        .filter(|_| body.contains(&needle))
        .and_then(|s| s.split('"').next())
        .unwrap_or_default()
        .to_string()
}

async fn sign_in_cookie(state: &AppState, email: &str, is_admin: bool) -> String {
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

#[tokio::test]
async fn e2e_0123_e2e001_home_lists_projects_and_role_filtered_nav() {
    use axum::http::{Method, StatusCode};

    let (app, state, _dir) = test_app(&["root@x.io"]).await;
    let ann = sign_in_cookie(&state, "ann@x.io", false).await;

    // Empty home page for non admin: shows creation form, NO admin links.
    let (st, _, body) =
        send_req(&app, Method::GET, "/app/home", &[("Cookie", &ann), HTML], "").await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body.contains("/app/projects/create"), "creation form expected");
    for admin_href in ["/app/users", "/app/settings", "/app/models", "/app/converters"] {
        assert!(!body.contains(admin_href), "non admin must not see {admin_href}");
    }
    let csrf = field_last(&body, "csrf_token");
    assert!(!csrf.is_empty());

    // Missing CSRF -> 403.
    let (st, _, _) = send_req(
        &app,
        Method::POST,
        "/app/projects/create",
        &[("Cookie", &ann), FORM],
        "project_id=alpha",
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Create project -> 303 to /app/projects/alpha.
    let (st, hm, body) = send_req(
        &app,
        Method::POST,
        "/app/projects/create",
        &[("Cookie", &ann), FORM, HTML],
        &format!("project_id=alpha&csrf_token={csrf}"),
    )
    .await;
    assert_eq!(st, StatusCode::SEE_OTHER, "{body}");
    assert_eq!(hm.get("location").unwrap().to_str().unwrap(), "/app/projects/alpha");

    // Home now lists alpha with owner badge and link.
    let (st, _, body) =
        send_req(&app, Method::GET, "/app/home", &[("Cookie", &ann), HTML], "").await;
    assert_eq!(st, StatusCode::OK);
    // The list: name, owner, members, files, size and the actions.
    assert!(body.contains("href=\"/app/projects/alpha\""), "{body}");
    assert!(body.contains("ann@x.io"));
    assert!(body.contains("/app/trash?mount_id=alpha"), "trash shortcut");
    assert!(
        body.contains("m-del-alpha") && body.contains("name=\"confirm_name\""),
        "typed deletion"
    );
    assert!(
        body.contains("id=\"m-new-project\"") && body.contains("data-tab=\"np-search\""),
        "new project modal"
    );
    // Choosing it opens the project, files tab first, then the other tabs.
    let (st, hm, _) =
        send_req(&app, Method::GET, "/app/home/open?project=alpha", &[("Cookie", &ann)], "").await;
    assert_eq!(st, StatusCode::SEE_OTHER);
    assert_eq!(hm.get("location").unwrap().to_str().unwrap(), "/app/projects/alpha");
    let (_, _, page) =
        send_req(&app, Method::GET, "/app/projects/alpha", &[("Cookie", &ann), HTML], "").await;
    for t in [
        "data-tab=\"pt-files\"",
        "data-tab=\"pt-members\"",
        "data-tab=\"pt-overview\"",
        "data-tab=\"pt-settings\"",
        "data-tab=\"pt-quota\"",
    ] {
        assert!(page.contains(t), "{t}");
    }
    let (_, _, bad) =
        send_req(&app, Method::GET, "/app/home/open?project=../x", &[("Cookie", &ann)], "").await;
    assert!(!bad.contains("../x"));
}

#[tokio::test]
async fn e2e_0123_e2e002_project_page_members_transfer_quota_and_delete() {
    use axum::http::{Method, StatusCode};

    let (app, state, _dir) = test_app(&["root@x.io"]).await;
    let ann = sign_in_cookie(&state, "ann@x.io", false).await;
    let bob = sign_in_cookie(&state, "bob@x.io", false).await;
    admin::create_own_project(&state, "ann@x.io", "alpha", None).await.unwrap();

    // Non member bob gets 403.
    let (st, _, _) =
        send_req(&app, Method::GET, "/app/projects/alpha", &[("Cookie", &bob), HTML], "").await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Owner ann views project page, adds bob.
    let (st, _, body) =
        send_req(&app, Method::GET, "/app/projects/alpha", &[("Cookie", &ann), HTML], "").await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body.contains("/app/trash?mount_id=alpha"));
    let csrf = field_last(&body, "csrf_token");
    let (st, _, body) = send_req(
        &app,
        Method::POST,
        "/app/projects/alpha/members/add",
        &[("Cookie", &ann), FORM, HTML],
        &format!("person=bob%40x.io&csrf_token={csrf}"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body.contains("bob@x.io"));

    // Member bob can view, cannot add another member.
    let (st, _, bob_body) =
        send_req(&app, Method::GET, "/app/projects/alpha", &[("Cookie", &bob), HTML], "").await;
    assert_eq!(st, StatusCode::OK, "{bob_body}");
    let (st, _, _) = send_req(
        &app,
        Method::POST,
        "/app/projects/alpha/members/add",
        &[("Cookie", &bob), FORM, HTML],
        &format!("person=carol%40x.io&csrf_token={}", field_last(&bob_body, "csrf_token")),
    )
    .await;
    assert!(st == StatusCode::FORBIDDEN || st == StatusCode::BAD_REQUEST);

    // Owner sets quota to 50 MiB, then transfers ownership to bob.
    let csrf = field_last(&body, "csrf_token");
    let (st, _, body) = send_req(
        &app,
        Method::POST,
        "/app/projects/alpha/quota",
        &[("Cookie", &ann), FORM, HTML],
        &format!("quota_mb=50&csrf_token={csrf}"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(state.admin.get_quota("alpha").await.unwrap(), Some(50 * 1024 * 1024));

    let csrf = field_last(&body, "csrf_token");
    let (st, _, body) = send_req(
        &app,
        Method::POST,
        "/app/projects/alpha/transfer",
        &[("Cookie", &ann), FORM, HTML],
        &format!("new_owner=bob%40x.io&csrf_token={csrf}"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(state.admin.get_project("alpha").await.unwrap().unwrap().owner, "bob@x.io");

    // New owner bob deletes the project.
    let (st, _, bob_body) =
        send_req(&app, Method::GET, "/app/projects/alpha", &[("Cookie", &bob), HTML], "").await;
    assert_eq!(st, StatusCode::OK);
    let bob_csrf = field_last(&bob_body, "csrf_token");
    let (st, hm, body) = send_req(
        &app,
        Method::POST,
        "/app/projects/alpha/delete",
        &[("Cookie", &bob), FORM, HTML],
        &format!("confirm_name=alpha&csrf_token={bob_csrf}"),
    )
    .await;
    assert_eq!(st, StatusCode::SEE_OTHER, "{body}");
    assert_eq!(hm.get("location").unwrap().to_str().unwrap(), "/app/home");
    assert!(state.admin.get_project("alpha").await.unwrap().is_none());
}

#[tokio::test]
async fn e2e_0123_e2e003_allow_project_creation_toggle_and_admin_scope() {
    use axum::http::{Method, StatusCode};

    let (app, state, _dir) = test_app(&["root@x.io"]).await;
    let ann = sign_in_cookie(&state, "ann@x.io", false).await;
    let adm = sign_in_cookie(&state, "adm@x.io", true).await;
    admin::create_own_project(&state, "ann@x.io", "ann-proj", None).await.unwrap();

    // Admin sees ann-proj in scope=all and can open its project page, but /api/fs refuses file read.
    let (st, _, body) =
        send_req(&app, Method::GET, "/app/home?scope=all", &[("Cookie", &adm), HTML], "").await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body.contains("ann-proj"));
    let (st, _, proj_body) =
        send_req(&app, Method::GET, "/app/projects/ann-proj", &[("Cookie", &adm), HTML], "").await;
    assert_eq!(st, StatusCode::OK, "{proj_body}");
    let (st, _, _) =
        send_req(&app, Method::GET, "/api/fs/ann-proj/list?path=/", &[("Cookie", &adm)], "").await;
    assert_eq!(st, StatusCode::FORBIDDEN, "platform admin non member must not read project files");

    // Disable allow_project_creation -> form hidden and POST refused with 403.
    crate::tools::settings::set_setting(
        &state,
        "root@x.io",
        "auth",
        json!({"allow_project_creation": false}),
    )
    .await
    .unwrap();
    let (st, _, body) =
        send_req(&app, Method::GET, "/app/home", &[("Cookie", &ann), HTML], "").await;
    assert_eq!(st, StatusCode::OK);
    assert!(!body.contains("/app/projects/create"));
    let csrf = field_last(&body, "csrf_token");
    let (st, _, _) = send_req(
        &app,
        Method::POST,
        "/app/projects/create",
        &[("Cookie", &ann), FORM, HTML],
        &format!("project_id=blocked&csrf_token={csrf}"),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn e2e_0123_e2e004_soft_deleted_project_page_shows_restore_notice() {
    use axum::http::{Method, StatusCode};

    let (app, state, _dir) = test_app(&["root@x.io"]).await;
    let ann = sign_in_cookie(&state, "ann@x.io", false).await;
    admin::create_own_project(&state, "ann@x.io", "oldproj", None).await.unwrap();
    state.admin.soft_delete_project("oldproj").await.unwrap();

    let (st, _, body) =
        send_req(&app, Method::GET, "/app/projects/oldproj", &[("Cookie", &ann), HTML], "").await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body.contains("/app/deleted-projects"));
    assert!(
        !body.contains("/app/assets/js/explorer.js"),
        "explorer must not mount for soft deleted project"
    );
}

#[tokio::test]
async fn e2e_0123_e2e005_project_settings_search_mode_profile_and_purge() {
    use axum::http::{Method, StatusCode};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (_, public) = keys::write_keypair(root.join("keys")).unwrap();
    let mut c = ServerConfig::default();
    c.auth.jwt.public_key_path = public.display().to_string();
    c.infra.meta.dir = root.join("volumes").display().to_string();
    c.infra.blob.dir = root.join("blobs").display().to_string();
    c.infra.admin.path = root.join("admin.db").display().to_string();
    c.auth.admins = vec!["root@x.io".into()];
    c.search.enabled = true;
    c.search.tantivy_dir = root.join("search").display().to_string();
    let (app, state) = crate::app::build_with_state(c).await.unwrap();

    let ann = sign_in_cookie(&state, "ann@x.io", false).await;
    admin::create_own_project(&state, "ann@x.io", "medical-1", None).await.unwrap();

    let (st, _, body) =
        send_req(&app, Method::GET, "/app/projects/medical-1", &[("Cookie", &ann), HTML], "").await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body.contains("Project settings"));
    assert!(body.contains("/app/projects/medical-1/settings/index-mode"));

    let csrf = field_last(&body, "csrf_token");
    let (st, _, body) = send_req(
        &app,
        Method::POST,
        "/app/projects/medical-1/settings/index-mode",
        &[("Cookie", &ann), FORM, HTML],
        &format!("mode=bm25&csrf_token={csrf}"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(state.admin.get_index_mode("medical-1").await.unwrap().to_string(), "bm25");

    let csrf = field_last(&body, "csrf_token");
    let (st, _, body) = send_req(
        &app,
        Method::POST,
        "/app/projects/medical-1/settings/profile",
        &[("Cookie", &ann), FORM, HTML],
        &format!("chunk_strategy=structural&text_model_id=&image_model_id=&csrf_token={csrf}"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");

    let csrf = field_last(&body, "csrf_token");
    let (st, _, body) = send_req(
        &app,
        Method::POST,
        "/app/projects/medical-1/settings/purge",
        &[("Cookie", &ann), FORM, HTML],
        &format!(
            "autopurge_enabled=1&use_internal_purge=1&file_retention_days=30&project_retention_days=90&csrf_token={csrf}"
        ),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let purge = state.admin.get_purge_config("medical-1").await.unwrap();
    assert!(purge.autopurge_enabled);
    assert_eq!(purge.file_retention_days, Some(30));
    assert_eq!(purge.project_retention_days, Some(90));
}

// ── SPEC-0126: the reserved trash, the project list and the New project modal ──────────────

#[tokio::test]
async fn e2e_0126_e2e001_the_trash_folder_is_reserved_and_has_its_own_calls() {
    use axum::http::{Method, StatusCode};
    const JSON_H: (&str, &str) = ("Content-Type", "application/json");

    let (app, state, _dir) = test_app(&["root@x.io"]).await;
    let ann = sign_in_cookie(&state, "ann@x.io", false).await;
    admin::create_own_project(&state, "ann@x.io", "docs", None).await.unwrap();
    let vol = state.stores.client("docs").await.unwrap();
    vol.write_bytes_atomic("/keep.txt", b"kept").await.unwrap();
    vol.write_bytes_atomic("/gone.txt", b"gone").await.unwrap();

    // A delete goes to the trash.
    let (st, _, b) = send_req(
        &app,
        Method::POST,
        "/api/fs/docs/delete",
        &[("Cookie", &ann), JSON_H],
        r#"{"path":"/gone.txt"}"#,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{b}");

    // The folder is not listed: not in the root listing, not in the tree, not in the zip.
    let (_, _, list) =
        send_req(&app, Method::GET, "/api/fs/docs/list?path=/", &[("Cookie", &ann)], "").await;
    assert!(list.contains("keep.txt") && !list.contains(".mcp_trash"), "{list}");
    let (_, _, tree) =
        send_req(&app, Method::GET, "/api/fs/docs/tree?path=/", &[("Cookie", &ann)], "").await;
    assert!(!tree.contains(".mcp_trash"), "{tree}");
    let (st, _, zip) =
        send_req(&app, Method::GET, "/api/fs/docs/download-zip?path=/", &[("Cookie", &ann)], "")
            .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!zip.contains("gone.txt"), "the trash is not in the zip");

    // No path reaches it: read, list, stat, move.
    for uri in [
        "/api/fs/docs/list?path=/.mcp_trash",
        "/api/fs/docs/exists?path=/.mcp_trash",
        "/api/fs/docs/read?path=/.mcp_trash/x",
    ] {
        let (st, _, body) = send_req(&app, Method::GET, uri, &[("Cookie", &ann)], "").await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{uri}: {body}");
        assert!(body.contains("reserved for the trash"), "{body}");
    }

    // Its own calls: list, restore.
    let (st, _, tl) =
        send_req(&app, Method::GET, "/api/fs/docs/trash-list", &[("Cookie", &ann)], "").await;
    assert_eq!(st, StatusCode::OK, "{tl}");
    let v: serde_json::Value = serde_json::from_str(&tl).unwrap();
    let trash_path = v["entries"][0]["trash_path"].as_str().unwrap().to_string();
    assert_eq!(v["entries"][0]["original_path"], "/gone.txt");

    // Deleting for good needs allow_hard_delete, off by default.
    let (st, _, body) = send_req(
        &app,
        Method::POST,
        "/api/fs/docs/trash-delete",
        &[("Cookie", &ann), JSON_H],
        &format!(r#"{{"trash_path":"{trash_path}"}}"#),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_IMPLEMENTED, "{body}");

    let (st, _, body) = send_req(
        &app,
        Method::POST,
        "/api/fs/docs/trash-restore",
        &[("Cookie", &ann), JSON_H],
        &format!(r#"{{"trash_path":"{trash_path}"}}"#),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let (_, _, list) =
        send_req(&app, Method::GET, "/api/fs/docs/list?path=/", &[("Cookie", &ann)], "").await;
    assert!(list.contains("gone.txt"), "restored: {list}");

    // A non member cannot use the trash calls.
    let bob = sign_in_cookie(&state, "bob@x.io", false).await;
    let (st, _, _) =
        send_req(&app, Method::GET, "/api/fs/docs/trash-list", &[("Cookie", &bob)], "").await;
    assert_eq!(st, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn e2e_0126_e2e002_new_project_modal_options_and_typed_deletion() {
    use axum::http::{Method, StatusCode};

    let (app, state, _dir) = test_app(&["root@x.io"]).await;
    let ann = sign_in_cookie(&state, "ann@x.io", false).await;
    let (_, _, home) =
        send_req(&app, Method::GET, "/app/home", &[("Cookie", &ann), HTML], "").await;
    // The form has one tab per family, each with its default, and no admin only converter.
    for t in ["np-general", "np-search", "np-indexing", "np-converter", "np-retention"] {
        assert!(home.contains(&format!("data-tab=\"{t}\"")), "{t}");
    }
    assert!(home.contains("name=\"quota_mb\"") && home.contains("Platform default"));
    assert!(!home.contains("name=\"converter_id\""), "a converter is chosen by an administrator");
    let csrf = field_last(&home, "csrf_token");

    // Created with a quota and an auto purge from the form; search is off, so the mode is
    // reported without undoing the creation.
    let (st, _, body) = send_req(
        &app,
        Method::POST,
        "/app/projects/create",
        &[("Cookie", &ann), FORM, HTML],
        &format!(
            "project_id=lab&index_mode=bm25&quota_mb=5&autopurge_enabled=1&file_retention_days=7&csrf_token={csrf}"
        ),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body.contains("The project was created") && body.contains("search mode"), "{body}");
    assert_eq!(state.admin.get_quota("lab").await.unwrap(), Some(5 * 1024 * 1024));
    let purge = state.admin.get_purge_config("lab").await.unwrap();
    assert!(purge.autopurge_enabled && purge.file_retention_days == Some(7));

    // The deletion asks for the project name.
    let csrf = field_last(&body, "csrf_token");
    let (st, _, body) = send_req(
        &app,
        Method::POST,
        "/app/projects/lab/delete",
        &[("Cookie", &ann), FORM, HTML],
        &format!("confirm_name=other&csrf_token={csrf}"),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert!(state.admin.get_project("lab").await.unwrap().is_some());
    let csrf = field_last(&body, "csrf_token");
    let (st, _, _) = send_req(
        &app,
        Method::POST,
        "/app/projects/lab/delete",
        &[("Cookie", &ann), FORM, HTML],
        &format!("confirm_name=lab&csrf_token={csrf}"),
    )
    .await;
    assert_eq!(st, StatusCode::SEE_OTHER);
}

#[tokio::test]
async fn e2e_0128_e2e001_new_project_form_preselects_the_default_index_mode() {
    use axum::http::Method;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (_, public) = keys::write_keypair(root.join("keys")).unwrap();
    let mut c = ServerConfig::default();
    c.auth.jwt.public_key_path = public.display().to_string();
    c.infra.meta.dir = root.join("volumes").display().to_string();
    c.infra.blob.dir = root.join("blobs").display().to_string();
    c.infra.admin.path = root.join("admin.db").display().to_string();
    c.auth.admins = vec!["root@x.io".into()];
    c.search.enabled = true;
    c.search.default_index_mode = "both".into();
    c.search.tantivy_dir = root.join("search").display().to_string();
    let (app, state) = crate::app::build_with_state(c).await.unwrap();
    let ann = sign_in_cookie(&state, "ann@x.io", false).await;
    let (_, _, home) =
        send_req(&app, Method::GET, "/app/home", &[("Cookie", &ann), HTML], "").await;
    assert!(home.contains("<option value=\"both\" selected>both (default)</option>"), "{home}");
    assert!(!home.contains("<option value=\"none\" selected>"));

    let mut bad = crate::config::ServerConfig::default();
    bad.search.default_index_mode = "hybrid".into();
    assert!(bad.check().unwrap_err().message.contains("default_index_mode"));
}

#[tokio::test]
async fn e2e_0128_e2e005_the_indexing_profile_is_on_the_overview_tab() {
    use axum::http::Method;
    let (app, state, _dir) = test_app(&["root@x.io"]).await;
    let ann = sign_in_cookie(&state, "ann@x.io", false).await;
    admin::create_own_project(&state, "ann@x.io", "doc-1", None).await.unwrap();
    let (_, _, body) =
        send_req(&app, Method::GET, "/app/projects/doc-1", &[("Cookie", &ann), HTML], "").await;
    let ov = body.find("id=\"pt-overview\"").expect("overview panel");
    let st = body.find("id=\"pt-settings\"").expect("settings panel");
    let profile = body.find("/app/projects/doc-1/settings/profile").expect("profile form");
    let (lo, hi) = if ov < st { (ov, st) } else { (ov, body.len()) };
    assert!(lo < profile && profile < hi, "the profile form sits in the overview panel");
    let settings_part = if st > ov { &body[st..] } else { &body[st..ov] };
    assert!(!settings_part.contains("settings/profile"), "and not in the settings panel");
}

/// SPEC-0140 R5: the project page says whether the vectors are current, where the button is, and
/// what the last recalculation did.
#[tokio::test]
async fn e2e_0140_r5_001_the_project_page_states_the_vectors_and_where_to_rebuild_them() {
    use axum::http::{Method, StatusCode};
    let (app, state, _dir) = test_app(&["root@x.io"]).await;
    let ann = sign_in_cookie(&state, "ann@x.io", false).await;
    admin::create_own_project(&state, "ann@x.io", "alpha", None).await.unwrap();
    let (st, _, body) =
        send_req(&app, Method::GET, "/app/projects/alpha", &[("Cookie", &ann), HTML], "").await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body.contains("<h3>Vectors</h3>") && body.contains("up to date"), "the card");
    assert!(body.contains("Recalculate vectors button is next to the search mode"), "{body}");
    assert!(!body.contains("<script>") && !body.contains("title=\""));
}
