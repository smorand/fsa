//! SPEC-0121 US-0373: sign in with a code (IT-002, 003, 004, 006, 008, 010, E2E-003, 004).

use super::engine::{Accounts, MfaConfirmOutcome, MfaStartOutcome};
use super::mfa;
use super::testkit::{HTML, Kit, PW};
use axum::http::StatusCode;

const ADDR: &str = "10.0.0.1";

/// A kit with `ann@x.io` enrolled: the secret and the recovery codes.
async fn enrolled() -> (Kit, String, Vec<String>) {
    let kit = Kit::new(&[], None).await;
    kit.state.admin.set_master_key(Some([7u8; 32]));
    let sid = kit.signed_in("ann@x.io", false).await;
    let acc = Accounts::for_state(&kit.state).unwrap();
    let me = acc.session_user(&sid).await.unwrap().unwrap();
    let MfaStartOutcome::Started { secret, .. } = acc.mfa_start(&me, PW, ADDR).await.unwrap()
    else {
        panic!("start refused")
    };
    let code = mfa::code_at(&secret, kit.state.identity.local().now() as u64).unwrap();
    let MfaConfirmOutcome::On { codes } = acc.mfa_confirm(&me, &code, ADDR).await.unwrap() else {
        panic!("confirm refused")
    };
    (kit, secret, codes)
}

/// Password step: the code page answer, with the cookie header to post the code with.
async fn password_step(kit: &Kit, addr: &str) -> (super::testkit::Answer, String, String) {
    let (csrf, token) = kit.pre_session("/login").await;
    let a = kit
        .post_form(
            "/login",
            &csrf,
            &[("email", "ann@x.io"), ("password", PW), ("next", ""), ("csrf_token", &token)],
            &[("X-Forwarded-For", addr)],
        )
        .await;
    let cookie = match a.cookie_pair("fsa_mfa") {
        Some(p) => format!("{csrf}; {p}"),
        None => csrf,
    };
    let t = a.field("csrf_token");
    (a, cookie, t)
}

async fn send_code(
    kit: &Kit,
    cookie: &str,
    t: &str,
    code: &str,
    rec: &str,
) -> super::testkit::Answer {
    kit.post_form(
        "/login/code",
        cookie,
        &[("code", code), ("recovery", rec), ("next", ""), ("csrf_token", t)],
        &[("X-Forwarded-For", ADDR)],
    )
    .await
}

/// E2E-003 and IT-002: the password opens no session, the code does, a wrong code does not.
#[tokio::test]
async fn e2e_0121_e2e003_sign_in_with_code() {
    let (kit, secret, _) = enrolled().await;
    kit.state.identity.local().advance(30);
    let (a, cookie, t) = password_step(&kit, ADDR).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.body);
    assert_eq!(a.header("cache-control"), "no-store");
    assert!(a.body.contains("/login/code") && a.cookie_pair("fsa_session").is_none());
    let bad = send_code(&kit, &cookie, &t, "000000", "").await;
    assert_eq!(bad.status, StatusCode::UNAUTHORIZED);
    assert!(bad.body.contains("Wrong code.") && bad.cookie_pair("fsa_session").is_none());
    let code = mfa::code_at(&secret, kit.state.identity.local().now() as u64).unwrap();
    let ok = send_code(&kit, &cookie, &t, &code, "").await;
    assert_eq!(ok.status, StatusCode::SEE_OTHER, "{}", ok.body);
    let sid = ok.cookie_pair("fsa_session").expect("a session");
    let home = kit.get("/app/home", &[("Cookie", &sid), HTML]).await;
    assert_eq!(home.status, StatusCode::OK);
    // The proof is used up.
    let again = send_code(&kit, &cookie, &t, &code, "").await;
    assert_eq!(again.status, StatusCode::SEE_OTHER);
    assert_eq!(again.header("location"), "/login");
}

/// IT-003 and E2E-004: a code already used is refused, also in a new sign in.
#[tokio::test]
async fn e2e_0121_e2e004_replay_refused() {
    let (kit, secret, _) = enrolled().await;
    kit.state.identity.local().advance(30);
    let code = mfa::code_at(&secret, kit.state.identity.local().now() as u64).unwrap();
    let (_, c1, t1) = password_step(&kit, ADDR).await;
    assert_eq!(send_code(&kit, &c1, &t1, &code, "").await.status, StatusCode::SEE_OTHER);
    let (_, c2, t2) = password_step(&kit, ADDR).await;
    let r = send_code(&kit, &c2, &t2, &code, "").await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert!(r.cookie_pair("fsa_session").is_none());
}

/// IT-004: a recovery code works once.
#[tokio::test]
async fn e2e_0121_it004_recovery_single_use() {
    let (kit, _, codes) = enrolled().await;
    let (_, c1, t1) = password_step(&kit, ADDR).await;
    let ok = send_code(&kit, &c1, &t1, "", &codes[0]).await;
    assert_eq!(ok.status, StatusCode::SEE_OTHER, "{}", ok.body);
    let (_, c2, t2) = password_step(&kit, ADDR).await;
    let r = send_code(&kit, &c2, &t2, "", &codes[0]).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert_eq!(send_code(&kit, &c2, &t2, "", &codes[1]).await.status, StatusCode::SEE_OTHER);
}

/// IT-006: the proof is for the browser that gave the password and lasts 5 minutes inclusive.
#[tokio::test]
async fn e2e_0121_it006_proof_binding_and_time() {
    let (kit, secret, _) = enrolled().await;
    kit.state.identity.local().advance(30);
    let (a, cookie, t) = password_step(&kit, ADDR).await;
    let code = mfa::code_at(&secret, kit.state.identity.local().now() as u64).unwrap();
    // Another browser: its own anti forgery cookie with the stolen proof cookie.
    let (other_csrf, other_t) = kit.pre_session("/login").await;
    let stolen = format!("{other_csrf}; {}", a.cookie_pair("fsa_mfa").unwrap());
    let r = send_code(&kit, &stolen, &other_t, &code, "").await;
    assert_eq!((r.status, r.header("location")), (StatusCode::SEE_OTHER, "/login".to_string()));
    kit.state.identity.local().advance(300);
    let code = mfa::code_at(&secret, kit.state.identity.local().now() as u64).unwrap();
    let ok = send_code(&kit, &cookie, &t, &code, "").await;
    assert_eq!(ok.status, StatusCode::SEE_OTHER);
    assert!(ok.cookie_pair("fsa_session").is_some());
    let (_, c, t) = password_step(&kit, ADDR).await;
    kit.state.identity.local().advance(301);
    let code = mfa::code_at(&secret, kit.state.identity.local().now() as u64).unwrap();
    let late = send_code(&kit, &c, &t, &code, "").await;
    assert_eq!(late.header("location"), "/login");
}

/// IT-008: wrong codes share the person's and the address's counters; the lock answers 429.
#[tokio::test]
async fn e2e_0121_it008_wrong_codes_lock() {
    let (kit, _, _) = enrolled().await;
    let (_, cookie, t) = password_step(&kit, ADDR).await;
    for _ in 0..5 {
        assert_eq!(
            send_code(&kit, &cookie, &t, "000000", "").await.status,
            StatusCode::UNAUTHORIZED
        );
    }
    let locked = send_code(&kit, &cookie, &t, "000000", "").await;
    assert_eq!(locked.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(!locked.header("retry-after").is_empty());
}

/// IT-010: a sign in with a code clears the email counter only.
#[tokio::test]
async fn e2e_0121_it010_counters() {
    let (kit, secret, _) = enrolled().await;
    kit.state.identity.local().advance(30);
    for _ in 0..2 {
        kit.login("ann@x.io", "wrong password 1", "", ADDR).await;
    }
    let (_, cookie, t) = password_step(&kit, ADDR).await;
    for _ in 0..2 {
        send_code(&kit, &cookie, &t, "000000", "").await;
    }
    let code = mfa::code_at(&secret, kit.state.identity.local().now() as u64).unwrap();
    assert_eq!(send_code(&kit, &cookie, &t, &code, "").await.status, StatusCode::SEE_OTHER);
    // The email counter is clear again: four fresh failures from another address do not lock.
    for _ in 0..4 {
        let a = kit.login("ann@x.io", "wrong password 1", "", "10.0.0.9").await;
        assert_eq!(a.status, StatusCode::UNAUTHORIZED);
    }
}

/// An unknown email never reaches the code step.
#[tokio::test]
async fn e2e_0121_it002_unknown_email_no_code_step() {
    let (kit, _, _) = enrolled().await;
    let (csrf, token) = kit.pre_session("/login").await;
    let a = kit
        .post_form(
            "/login",
            &csrf,
            &[("email", "nobody@x.io"), ("password", PW), ("next", ""), ("csrf_token", &token)],
            &[("X-Forwarded-For", ADDR)],
        )
        .await;
    assert_eq!(a.status, StatusCode::UNAUTHORIZED);
    assert!(a.cookie_pair("fsa_mfa").is_none() && !a.body.contains("/login/code"));
}
