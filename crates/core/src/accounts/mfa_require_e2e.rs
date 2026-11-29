//! SPEC-0121 US-0374: required protection, administrator reset, tools (FR-NEW-009, 010, 014, 016).

use super::mfa_pages_e2e::{enroll, keyed_kit};
use super::testkit::{HTML, Kit};
use axum::http::StatusCode;

/// FR-NEW-009: while required, a person without the protection opens only the account page.
#[tokio::test]
async fn e2e_0121_req001_gate_on_every_door() {
    let (kit, sid) = keyed_kit().await;
    kit.state.identity.local().set_require_mfa(true);
    let door = kit.get("/api/fs/x/ls", &[("Cookie", &sid)]).await;
    assert_eq!(door.status, StatusCode::FORBIDDEN);
    assert!(door.body.contains("enable two factor first"));
    let screen = kit.get("/app/users", &[("Cookie", &sid), HTML]).await;
    assert!(screen.status.is_redirection());
    assert_eq!(screen.location(), "/app/account");
    assert_eq!(kit.get("/app/account", &[("Cookie", &sid), HTML]).await.status, StatusCode::OK);
    enroll(&kit, &sid).await;
    let after = kit.get("/api/fs/x/ls", &[("Cookie", &sid)]).await;
    assert!(!after.body.contains("enable two factor first"));
}

/// Off by default: nothing is gated.
#[tokio::test]
async fn e2e_0121_req002_off_by_default() {
    let (kit, sid) = keyed_kit().await;
    let door = kit.get("/api/fs/x/ls", &[("Cookie", &sid)]).await;
    assert!(!door.body.contains("enable two factor first"));
}

/// FR-NEW-010 and 014: the reset ends the protection and the sessions; a bad token is refused.
#[tokio::test]
async fn e2e_0121_req003_admin_reset() {
    let (kit, ann) = keyed_kit().await;
    enroll(&kit, &ann).await;
    let adm = Kit::cookie(&kit.signed_in("root@x.io", true).await);
    let page = kit.get("/app/users", &[("Cookie", &adm), HTML]).await;
    assert!(page.body.contains("Two factor"));
    assert!(page.body.contains("On"));
    let t = page.field_last("csrf_token");
    let r = kit
        .post_form("/app/users/reset-mfa", &adm, &[("email", "ann@x.io"), ("csrf_token", &t)], &[])
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(!kit.accounts().mfa_on("ann@x.io").await);
    assert_ne!(kit.get("/app/account", &[("Cookie", &ann), HTML]).await.status, StatusCode::OK);
    let t2 = kit.get("/app/users", &[("Cookie", &adm), HTML]).await.field_last("csrf_token");
    let again = kit
        .post_form("/app/users/reset-mfa", &adm, &[("email", "ann@x.io"), ("csrf_token", &t2)], &[])
        .await;
    assert_eq!(again.status, StatusCode::OK);
    let bad = kit
        .post_form(
            "/app/users/reset-mfa",
            &adm,
            &[("email", "ann@x.io"), ("csrf_token", "no")],
            &[],
        )
        .await;
    assert_eq!(bad.status, StatusCode::FORBIDDEN);
}

/// A non administrator cannot reset.
#[tokio::test]
async fn e2e_0121_req004_non_admin_refused() {
    let (kit, ann) = keyed_kit().await;
    enroll(&kit, &ann).await;
    let t = kit.get("/app/account", &[("Cookie", &ann), HTML]).await.field_last("csrf_token");
    let r = kit
        .post_form("/app/users/reset-mfa", &ann, &[("email", "ann@x.io"), ("csrf_token", &t)], &[])
        .await;
    assert_ne!(r.status, StatusCode::OK);
    assert!(kit.accounts().mfa_on("ann@x.io").await);
}

/// FR-NEW-016: the tools refuse a non admin, a bad email and an unknown person.
#[tokio::test]
async fn e2e_0121_req005_tools() {
    use crate::tools::users;
    let (kit, _) = keyed_kit().await;
    kit.signed_in("root@x.io", true).await;
    let st = &kit.state;
    assert!(users::reset_user_mfa(st, "ann@x.io", "ann@x.io").await.is_err());
    assert!(users::reset_user_mfa(st, "root@x.io", "nope").await.is_err());
    assert!(users::reset_user_mfa(st, "root@x.io", "zed@x.io").await.is_err());
    let ok = users::reset_user_mfa(st, "root@x.io", "ann@x.io").await.unwrap();
    assert_eq!(ok["email"], "ann@x.io");
    assert!(users::get_require_mfa(st, "ann@x.io").await.is_err());
}
