//! SPEC-0120 US-0369: the users screen (E2E-009 creation part, E2E-010, E2E-019).

use super::testkit::{Answer, HTML, Kit};
use axum::http::StatusCode;

const ONLY_ADMIN: &str = "only a platform administrator can manage users";

/// A fresh one time anti forgery token from the users screen.
async fn token(kit: &Kit, sid: &str) -> String {
    let page = kit.get("/app/users", &[HTML, ("Cookie", &Kit::cookie(sid))]).await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    page.field_last("csrf_token")
}

async fn act(kit: &Kit, sid: &str, action: &str, email: &str, admin: bool) -> Answer {
    let t = token(kit, sid).await;
    let mut fields = vec![("email", email), ("csrf_token", t.as_str())];
    if admin {
        fields.push(("is_admin", "on"));
    }
    kit.post_form(&format!("/app/users/{action}"), &Kit::cookie(sid), &fields, &[HTML]).await
}

fn otp_of(a: &Answer, prefix: &str) -> String {
    let rest = a.body.split(prefix).nth(1).expect("the one time password text");
    rest.chars().take_while(|c| c.is_ascii_alphanumeric()).collect()
}

#[tokio::test]
async fn e2e_0120_users_screen_lists_and_creates() {
    let kit = Kit::new(&[], None).await;
    let sid = kit.signed_in("a@x.io", true).await;
    let page = kit.get("/app/users", &[HTML, ("Cookie", &Kit::cookie(&sid))]).await;
    assert_eq!(page.status, StatusCode::OK);
    for t in ["Users", "Create user", "Administrator", "Password change pending", "a@x.io"] {
        assert!(page.body.contains(t), "{t}");
    }
    assert!(!page.body.contains("argon2"));
    let made = act(&kit, &sid, "create", "New@X.io", false).await;
    assert_eq!(made.status, StatusCode::OK, "{}", made.body);
    assert_eq!(made.header("cache-control"), "no-store");
    let otp = otp_of(&made, "User created. One time password (shown once): ");
    assert_eq!(otp.len(), 20, "{}", made.body);
    let again = kit.get("/app/users", &[HTML, ("Cookie", &Kit::cookie(&sid))]).await;
    assert!(!again.body.contains(&otp));
    assert!(again.body.contains("new@x.io"));
    let login = kit.login("new@x.io", &otp, "", "10.0.0.1").await;
    assert_eq!(login.status, StatusCode::SEE_OTHER, "{}", login.body);
}

#[tokio::test]
async fn e2e_0120_users_refusals_in_order() {
    let kit = Kit::new(&[], None).await;
    let a = kit.signed_in("a@x.io", true).await;
    let u = kit.signed_in("u@x.io", false).await;
    let plain = kit.get("/app/users", &[HTML, ("Cookie", &Kit::cookie(&u))]).await;
    assert_eq!(plain.status, StatusCode::FORBIDDEN);
    assert!(plain.body.contains(ONLY_ADMIN));
    let bad = kit
        .post_form(
            "/app/users/create",
            &Kit::cookie(&a),
            &[("email", "x@x.io"), ("csrf_token", "nope")],
            &[HTML],
        )
        .await;
    assert_eq!(bad.status, StatusCode::FORBIDDEN);
    assert!(bad.body.contains("missing or invalid csrf_token"));
    let invalid = act(&kit, &a, "create", "a b", false).await;
    assert_eq!(invalid.status, StatusCode::BAD_REQUEST);
    assert!(invalid.body.contains("Enter a valid email address."));
    let dup = act(&kit, &a, "create", "U@X.IO", false).await;
    assert_eq!(dup.status, StatusCode::CONFLICT);
    assert!(dup.body.contains("A user with this email already exists."));
    let none = act(&kit, &a, "disable", "zz@x.io", false).await;
    assert_eq!(none.status, StatusCode::NOT_FOUND);
    assert!(none.body.contains("No such user."));
    let last = act(&kit, &a, "disable", "a@x.io", false).await;
    assert_eq!(last.status, StatusCode::CONFLICT);
    assert!(last.body.contains("The last active administrator cannot be disabled or demoted."));
    let last = act(&kit, &a, "remove-admin", "a@x.io", false).await;
    assert_eq!(last.status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn e2e_0120_users_disable_enable_promote_reset() {
    let kit = Kit::new(&[], None).await;
    let a = kit.signed_in("a@x.io", true).await;
    let u = kit.signed_in("u@x.io", false).await;
    for _ in 0..2 {
        let r = act(&kit, &a, "disable", "u@x.io", false).await;
        assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
        assert_eq!(r.location(), "/app/users");
    }
    let gone = kit.get("/app/home", &[HTML, ("Cookie", &Kit::cookie(&u))]).await;
    assert_ne!(gone.status, StatusCode::OK);
    let r = act(&kit, &a, "enable", "u@x.io", false).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    let r = act(&kit, &a, "make-admin", "u@x.io", false).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert!(kit.state.is_admin("u@x.io"));
    let r = act(&kit, &a, "remove-admin", "u@x.io", false).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert!(!kit.state.is_admin("u@x.io"));
    let reset = act(&kit, &a, "reset", "u@x.io", false).await;
    assert_eq!(reset.status, StatusCode::OK, "{}", reset.body);
    assert_eq!(reset.header("cache-control"), "no-store");
    let otp = otp_of(&reset, "Password reset. One time password (shown once): ");
    assert_eq!(otp.len(), 20);
    let login = kit.login("u@x.io", &otp, "", "10.0.0.2").await;
    assert_eq!(login.status, StatusCode::SEE_OTHER);
    let unknown = act(&kit, &a, "reset", "zz@x.io", false).await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn e2e_0120_users_reset_keeps_disabled_and_ends_own_session() {
    let kit = Kit::new(&[], None).await;
    let a = kit.signed_in("a@x.io", true).await;
    let _ = kit.signed_in("d@x.io", false).await;
    act(&kit, &a, "disable", "d@x.io", false).await;
    let r = act(&kit, &a, "reset", "d@x.io", false).await;
    assert_eq!(r.status, StatusCode::OK);
    let list = kit.accounts().list_users().await.unwrap();
    assert!(list.iter().find(|u| u.email == "d@x.io").unwrap().disabled);
    let own = act(&kit, &a, "reset", "a@x.io", false).await;
    assert_eq!(own.status, StatusCode::OK);
    let after = kit.get("/app/users", &[HTML, ("Cookie", &Kit::cookie(&a))]).await;
    assert_ne!(after.status, StatusCode::OK);
    let otp = otp_of(&own, "Password reset. One time password (shown once): ");
    assert_eq!(kit.login("a@x.io", &otp, "", "10.0.0.3").await.status, StatusCode::SEE_OTHER);
}
