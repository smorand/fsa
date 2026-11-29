//! SPEC-0121 US-0372: enroll and disable on the account page (E2E-001, 002, 005, 010).

use super::mfa;
use super::testkit::{HTML, Kit, PW};
use axum::http::StatusCode;

pub(super) async fn keyed_kit() -> (Kit, String) {
    let kit = Kit::new(&[], None).await;
    kit.state.admin.set_master_key(Some([7u8; 32]));
    let sid = Kit::cookie(&kit.signed_in("ann@x.io", false).await);
    (kit, sid)
}

async fn token(kit: &Kit, sid: &str) -> String {
    kit.get("/app/account", &[("Cookie", sid), HTML]).await.field_last("csrf_token")
}

fn secret_of(body: &str) -> String {
    let after = body.split("data-secret=\"").nth(1).expect("a secret on the page");
    after.split('"').next().unwrap().replace(' ', "")
}

/// E2E-001 and 002: start, confirm, recovery codes once, the secret never again.
#[tokio::test]
async fn e2e_0121_e2e001_enroll_and_secret_once() {
    let (kit, sid) = keyed_kit().await;
    let t = token(&kit, &sid).await;
    let page = kit.get("/app/account", &[("Cookie", &sid), HTML]).await;
    assert!(page.body.contains("Two factor authentication") && page.body.contains("Set up"));
    let start = kit
        .post_form(
            "/app/account/mfa/start",
            &sid,
            &[("current_password", PW), ("csrf_token", &t)],
            &[],
        )
        .await;
    assert_eq!(start.status, StatusCode::OK, "{}", start.body);
    assert_eq!(start.header("cache-control"), "no-store");
    assert!(start.body.contains("data:image/png;base64,"));
    let secret = secret_of(&start.body);
    assert_eq!(secret.len(), 32);
    // A reload shows no secret.
    let again = kit.get("/app/account", &[("Cookie", &sid), HTML]).await;
    assert!(!again.body.contains(&secret) && !again.body.contains("data-secret"));
    let t2 = start.field_last("csrf_token");
    let bad = kit
        .post_form(
            "/app/account/mfa/confirm",
            &sid,
            &[("code", "000000"), ("csrf_token", &t2)],
            &[],
        )
        .await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST, "{}", bad.body);
    assert!(bad.body.contains("The code is not correct.") && !bad.body.contains(&secret));
    let t3 = bad.field_last("csrf_token");
    let code = mfa::code_at(&secret, kit.state.identity.local().now() as u64).unwrap();
    let ok = kit
        .post_form("/app/account/mfa/confirm", &sid, &[("code", &code), ("csrf_token", &t3)], &[])
        .await;
    assert_eq!(ok.status, StatusCode::OK, "{}", ok.body);
    assert!(ok.body.contains("Two factor is on. Recovery codes (shown once):"));
    assert_eq!(ok.body.matches("data-recovery").count(), 10);
    assert!(!ok.body.contains(&secret));
    let after = kit.get("/app/account", &[("Cookie", &sid), HTML]).await;
    assert!(!after.body.contains("data-recovery") && !after.body.contains(&secret));
    assert!(after.body.contains("Disable"));
}

/// E2E-010: every form needs its token; check order of the start.
#[tokio::test]
async fn e2e_0121_e2e010_forms_need_a_token() {
    let (kit, sid) = keyed_kit().await;
    for (path, f) in [
        ("/app/account/mfa/start", vec![("current_password", PW)]),
        ("/app/account/mfa/confirm", vec![("code", "123456")]),
        ("/app/account/mfa/disable", vec![("current_password", PW), ("code", "123456")]),
    ] {
        for t in ["", "wrong"] {
            let mut fields = f.clone();
            fields.push(("csrf_token", t));
            let r = kit.post_form(path, &sid, &fields, &[]).await;
            assert_eq!(r.status, StatusCode::FORBIDDEN, "{path} {t:?}");
        }
    }
    let t = token(&kit, &sid).await;
    let r = kit
        .post_form(
            "/app/account/mfa/start",
            &sid,
            &[("current_password", "nope"), ("csrf_token", &t)],
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert!(r.body.contains("The current password is not correct."));
}

/// IT-009 and E2E-005: disable over the page.
#[tokio::test]
async fn e2e_0121_e2e005_disable() {
    let (kit, sid) = keyed_kit().await;
    let t = token(&kit, &sid).await;
    let start = kit
        .post_form(
            "/app/account/mfa/start",
            &sid,
            &[("current_password", PW), ("csrf_token", &t)],
            &[],
        )
        .await;
    let secret = secret_of(&start.body);
    let now = kit.state.identity.local().now() as u64;
    let c1 = mfa::code_at(&secret, now).unwrap();
    let ok = kit
        .post_form(
            "/app/account/mfa/confirm",
            &sid,
            &[("code", &c1), ("csrf_token", &start.field_last("csrf_token"))],
            &[],
        )
        .await;
    assert_eq!(ok.status, StatusCode::OK);
    // Start again while on: 409.
    let t = token(&kit, &sid).await;
    let r = kit
        .post_form(
            "/app/account/mfa/start",
            &sid,
            &[("current_password", PW), ("csrf_token", &t)],
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert!(r.body.contains("Two factor is already on."));
    // Wrong password, wrong code, then right.
    let mut t = token(&kit, &sid).await;
    let r = kit
        .post_form(
            "/app/account/mfa/disable",
            &sid,
            &[("current_password", "nope"), ("code", &c1), ("csrf_token", &t)],
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert!(r.body.contains("The current password is not correct."));
    t = r.field_last("csrf_token");
    let r = kit
        .post_form(
            "/app/account/mfa/disable",
            &sid,
            &[("current_password", PW), ("code", "000000"), ("csrf_token", &t)],
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert!(r.body.contains("The code is not correct."));
    t = r.field_last("csrf_token");
    kit.state.identity.local().advance(30);
    let c2 = mfa::code_at(&secret, kit.state.identity.local().now() as u64).unwrap();
    let r = kit
        .post_form(
            "/app/account/mfa/disable",
            &sid,
            &[("current_password", PW), ("code", &c2), ("csrf_token", &t)],
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body.contains("Two factor is off.") && r.body.contains("Set up"));
    // Off now: disable answers 409.
    let t = token(&kit, &sid).await;
    let r = kit
        .post_form(
            "/app/account/mfa/disable",
            &sid,
            &[("current_password", PW), ("code", &c2), ("csrf_token", &t)],
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
}

/// FR-NEW-001: no key, no setup.
#[tokio::test]
async fn e2e_0121_e2e001b_no_key() {
    let kit = Kit::new(&[], None).await;
    // The booted kit may hold a key already: this case is the server without one.
    kit.state.admin.set_master_key(None);
    let sid = Kit::cookie(&kit.signed_in("ann@x.io", false).await);
    let t = token(&kit, &sid).await;
    let r = kit
        .post_form(
            "/app/account/mfa/start",
            &sid,
            &[("current_password", PW), ("csrf_token", &t)],
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert!(r.body.contains("Two factor needs a key file."));
}

/// Review fix: the confirm form has its own token, and five wrong codes lock with a 429.
#[tokio::test]
async fn e2e_0121_e2e001c_own_token_and_lock() {
    let (kit, sid) = keyed_kit().await;
    let t = token(&kit, &sid).await;
    let start = kit
        .post_form(
            "/app/account/mfa/start",
            &sid,
            &[("current_password", PW), ("csrf_token", &t)],
            &[],
        )
        .await;
    assert_eq!(start.status, StatusCode::OK);
    let confirm_token = start.field_last("csrf_token");
    assert_ne!(confirm_token, start.field("csrf_token"));
    let mut t = confirm_token;
    for _ in 0..5 {
        let r = kit
            .post_form(
                "/app/account/mfa/confirm",
                &sid,
                &[("code", "000000"), ("csrf_token", &t)],
                &[],
            )
            .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST);
        t = r.field_last("csrf_token");
    }
    let r = kit
        .post_form("/app/account/mfa/confirm", &sid, &[("code", "000000"), ("csrf_token", &t)], &[])
        .await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(!r.header("retry-after").is_empty());
}

pub(super) async fn enroll(kit: &Kit, sid: &str) -> String {
    let t = token(kit, sid).await;
    let start = kit
        .post_form(
            "/app/account/mfa/start",
            sid,
            &[("current_password", PW), ("csrf_token", &t)],
            &[],
        )
        .await;
    let secret = secret_of(&start.body);
    let code = mfa::code_at(&secret, kit.state.identity.local().now() as u64).unwrap();
    let ok = kit
        .post_form(
            "/app/account/mfa/confirm",
            sid,
            &[("code", &code), ("csrf_token", &start.field_last("csrf_token"))],
            &[],
        )
        .await;
    assert_eq!(ok.status, StatusCode::OK, "{}", ok.body);
    secret
}

/// Review fix: other sessions end at confirm, the current one stays.
#[tokio::test]
async fn e2e_0121_e2e001d_other_sessions_end() {
    let (kit, sid) = keyed_kit().await;
    let other = kit.login("ann@x.io", PW, "", "10.0.0.9").await;
    let other = other.cookie_pair("fsa_session").expect("a session");
    assert_eq!(kit.get("/app/account", &[("Cookie", &other), HTML]).await.status, StatusCode::OK);
    enroll(&kit, &sid).await;
    assert_ne!(kit.get("/app/account", &[("Cookie", &other), HTML]).await.status, StatusCode::OK);
    assert_eq!(kit.get("/app/account", &[("Cookie", &sid), HTML]).await.status, StatusCode::OK);
}

/// Review fix: disable while required answers 409 through the page.
#[tokio::test]
async fn e2e_0121_e2e005b_disable_while_required() {
    let (kit, sid) = keyed_kit().await;
    enroll(&kit, &sid).await;
    kit.state.identity.local().set_require_mfa(true);
    let t = token(&kit, &sid).await;
    let r = kit
        .post_form(
            "/app/account/mfa/disable",
            &sid,
            &[("current_password", PW), ("code", "000000"), ("csrf_token", &t)],
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert!(r.body.contains("Two factor is required."));
}
