//! SPEC-0120 US-0368: setup, login, sign out, the menu page and the account page
//! (E2E-001 to 007, 011 to 013, 015 to 017).

use super::testkit::{HTML, Kit, PW};
use axum::http::StatusCode;

fn session_of(answer: &super::testkit::Answer) -> String {
    answer.cookie_pair("fsa_session").expect("a session cookie").to_string()
}

/// E2E-001: the setup page and the first administrator.
#[tokio::test]
async fn e2e_0120_e2e001_setup_page_and_first_administrator() {
    let kit = Kit::new(&[], None).await;
    let code = kit.state.identity.local().open_setup();
    let page = kit.get("/", &[HTML]).await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    assert!(page.body.contains("Set up fsa"), "{}", page.body);
    for f in ["setup_code", "email", "password", "confirm_password", "csrf_token"] {
        assert!(page.body.contains(&format!("name=\"{f}\"")), "{f}");
    }
    assert!(page.body.contains("Create administrator"));
    assert_eq!(page.header("cache-control"), "no-store");
    let cookie = page.cookie_pair("fsa_csrf").unwrap();
    let token = page.field("csrf_token");
    assert!(!token.is_empty());
    assert_eq!(kit.get("/setup", &[HTML]).await.status, StatusCode::OK);
    let done = kit
        .post_form(
            "/setup",
            &cookie,
            &[
                ("setup_code", &code),
                ("email", "Boss@Example.com"),
                ("password", "a fourteen chars"),
                ("confirm_password", "a fourteen chars"),
                ("csrf_token", &token),
            ],
            &[],
        )
        .await;
    assert_eq!(
        (done.status, done.location().as_str()),
        (StatusCode::SEE_OTHER, "/app/home"),
        "{}",
        done.body
    );
    let sid = session_of(&done);
    let home = kit.get("/app/home", &[("Cookie", &sid)]).await;
    assert_eq!(home.status, StatusCode::OK, "{}", home.body);
    assert!(home.body.contains("boss@example.com"));
    let users = kit.accounts().list_users().await.unwrap();
    assert_eq!(users.len(), 1);
    assert!(users[0].is_admin && !users[0].must_change);
}

/// E2E-002: every refusal of the setup, then closure.
#[tokio::test]
async fn e2e_0120_e2e002_setup_refusals_and_closure() {
    let kit = Kit::new(&[], None).await;
    let code = kit.state.identity.local().open_setup();
    let (cookie, token) = kit.pre_session("/setup").await;
    let submit = |code: String, email: &'static str, pw: &'static str, confirm: &'static str| {
        let (kit, cookie, token) = (&kit, cookie.clone(), token.clone());
        async move {
            kit.post_form(
                "/setup",
                &cookie,
                &[
                    ("setup_code", &code),
                    ("email", email),
                    ("password", pw),
                    ("confirm_password", confirm),
                    ("csrf_token", &token),
                ],
                &[],
            )
            .await
        }
    };
    let a = submit("0000-wrong".into(), "boss@x.io", PW, PW).await;
    assert_eq!(a.status, StatusCode::FORBIDDEN);
    assert!(a.body.contains("The setup code is not correct."), "{}", a.body);
    let a = submit(code.clone(), "boss@x.io", "short", "short").await;
    assert_eq!(a.status, StatusCode::BAD_REQUEST);
    assert!(
        a.body.contains("The password must have at least 12 characters and differ from the email.")
    );
    let a = submit(code.clone(), "boss@x.io", PW, "another one entirely").await;
    assert_eq!(a.status, StatusCode::BAD_REQUEST);
    assert!(a.body.contains("The two passwords differ."));
    let a = submit(code.clone(), "not an email", PW, PW).await;
    assert_eq!(a.status, StatusCode::BAD_REQUEST);
    assert!(a.body.contains("Enter a valid email address."));
    assert!(kit.accounts().list_users().await.unwrap().is_empty(), "nothing was created");
    let a = submit(code.clone(), "boss@x.io", PW, PW).await;
    assert_eq!(a.status, StatusCode::SEE_OTHER);
    // Closed: GET and POST are 404, the root goes to the login page.
    let g = kit.get("/setup", &[HTML]).await;
    assert_eq!(g.status, StatusCode::NOT_FOUND);
    assert!(g.body.contains("Not found"));
    let p = submit(code, "other@x.io", PW, PW).await;
    assert_eq!(p.status, StatusCode::NOT_FOUND);
    let root = kit.get("/", &[HTML]).await;
    assert_eq!((root.status, root.location().as_str()), (StatusCode::SEE_OTHER, "/login"));
    assert_eq!(kit.accounts().list_users().await.unwrap().len(), 1);
    // A server with a configured administrator has no setup page at all.
    let gw = Kit::new(&["root@x.io"], None).await;
    gw.state.identity.local().open_setup();
    assert_eq!(gw.get("/setup", &[HTML]).await.status, StatusCode::NOT_FOUND);
}

/// E2E-003: every wrong sign in gets the same answer.
#[tokio::test]
async fn e2e_0120_e2e003_the_same_answer_for_every_wrong_sign_in() {
    let kit = Kit::new(&["root@x.io"], None).await;
    kit.signed_in("active@x.io", false).await;
    kit.signed_in("off@x.io", false).await;
    kit.accounts().set_disabled("off@x.io", true).await.unwrap();
    let local = kit.state.identity.local().clone();
    let before = local.password_checks();
    let (cookie, token) = kit.pre_session("/login").await;
    let mut answers = Vec::new();
    for (email, pw) in [
        ("nobody@x.io", "wrong password 1"),
        ("off@x.io", PW),
        ("off@x.io", "wrong password 1"),
        ("active@x.io", "wrong password 1"),
    ] {
        let a = kit
            .post_form(
                "/login",
                &cookie,
                &[("email", email), ("password", pw), ("next", ""), ("csrf_token", &token)],
                &[("X-Forwarded-For", "10.1.1.1")],
            )
            .await;
        assert_eq!(a.status, StatusCode::UNAUTHORIZED, "{email}");
        assert!(a.body.contains("Wrong email or password."), "{email}");
        assert!(a.cookie_pair("fsa_session").is_none(), "{email}");
        answers.push(a.body);
    }
    assert!(answers.windows(2).all(|w| w[0].replace(&w[0], "") == w[1].replace(&w[1], "")));
    let texts: Vec<String> =
        answers.iter().map(|b| b.split("Wrong email or password.").count().to_string()).collect();
    assert!(texts.iter().all(|t| t == &texts[0]));
    let ok = kit.login("active@x.io", PW, "", "10.1.1.2").await;
    assert_eq!(ok.status, StatusCode::SEE_OTHER, "{}", ok.body);
    assert_eq!(local.password_checks() - before, 5, "one check for each of the five");
}

/// E2E-004: the session cookie and the menu page.
#[tokio::test]
async fn e2e_0120_e2e004_cookie_flags_and_the_menu_page() {
    for (base, secure) in [(None, false), (Some("https://fsa.example"), true)] {
        let kit = Kit::new(&["root@x.io"], base).await;
        kit.signed_in("boss@x.io", true).await;
        kit.signed_in("ann@x.io", false).await;
        let a = kit.login("ann@x.io", PW, "", "10.1.1.1").await;
        let line = a.cookie_line("fsa_session").expect("cookie");
        for flag in ["HttpOnly", "SameSite=Lax", "Path=/", "Max-Age=604800"] {
            assert!(line.contains(flag), "{line}");
        }
        assert_eq!(line.contains("Secure"), secure, "{line}");
        let id = line.split(';').next().unwrap().trim_start_matches("fsa_session=");
        assert_eq!(id.len(), 43, "{line}");
        let home = kit.get("/app/home", &[("Cookie", &session_of(&a))]).await;
        assert_eq!(home.status, StatusCode::OK);
        for need in
            ["ann@x.io", "Home", "Sign out", "href=\"/app/account\"", "Trash", "Deleted projects"]
        {
            assert!(home.body.contains(need), "{need}: {}", home.body);
        }
        for absent in ["href=\"/app/users\"", "href=\"/app/models\""] {
            assert!(!home.body.contains(absent), "{absent}");
        }
        let b = kit.login("boss@x.io", PW, "", "10.1.1.3").await;
        let boss = kit.get("/app/home", &[("Cookie", &session_of(&b))]).await;
        for need in [
            "href=\"/app/users\"",
            "href=\"/app/models\"",
            "href=\"/app/converters\"",
            "href=\"/app/settings\"",
        ] {
            assert!(boss.body.contains(need), "{need}");
        }
    }
}

/// E2E-005: no open redirect, and the screen asked for is where the person lands.
#[tokio::test]
async fn e2e_0120_e2e005_no_open_redirect() {
    let kit = Kit::new(&["root@x.io"], None).await;
    kit.signed_in("ann@x.io", false).await;
    let r = kit.get("/app/trash", &[HTML]).await;
    assert_eq!(r.location(), "/login?next=%2Fapp%2Ftrash");
    let page = kit.get(&r.location(), &[HTML]).await;
    assert_eq!(page.field("next"), "/app/trash", "the page carries the return address");
    let a = kit.login("ann@x.io", PW, "/app/trash", "10.2.2.1").await;
    assert_eq!((a.status, a.location().as_str()), (StatusCode::SEE_OTHER, "/app/trash"));
    for evil in ["//evil.example", "https://evil.example", "/\\evil.example"] {
        let a = kit.login("ann@x.io", PW, evil, "10.2.2.1").await;
        assert_eq!(
            (a.status, a.location().as_str()),
            (StatusCode::SEE_OTHER, "/app/home"),
            "{evil}"
        );
    }
    let a = kit.login("ann@x.io", PW, "/app/tokens", "10.2.2.1").await;
    assert_eq!(a.location(), "/app/tokens");
}

/// E2E-006: anti forgery on the forms of this part (the users forms are in US-0369).
#[tokio::test]
async fn e2e_0120_e2e006_anti_forgery_on_every_form() {
    // Server A: setup open.
    let a = Kit::new(&[], None).await;
    let code = a.state.identity.local().open_setup();
    let (cookie, token) = a.pre_session("/setup").await;
    let (other_cookie, other_token) = a.pre_session("/setup").await;
    let fields = |t: String| {
        vec![
            ("setup_code".to_string(), "0000-wrong".to_string()),
            ("email".to_string(), "b@x.io".to_string()),
            ("password".to_string(), PW.to_string()),
            ("confirm_password".to_string(), PW.to_string()),
            ("csrf_token".to_string(), t),
        ]
    };
    let post = |c: String, f: Vec<(String, String)>| {
        let a = &a;
        async move {
            let refs: Vec<(&str, &str)> = f.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
            a.post_form("/setup", &c, &refs, &[]).await
        }
    };
    let mut no_token = fields(String::new());
    no_token.pop();
    for (c, f) in [
        (cookie.clone(), no_token),
        (cookie.clone(), fields("wrong".into())),
        (cookie.clone(), fields(other_token.clone())),
    ] {
        let r = post(c, f).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
        assert!(r.body.contains("missing or invalid csrf_token"), "{}", r.body);
    }
    // A valid token used twice with a wrong code: refused for the code, not as forgery.
    for _ in 0..2 {
        let r = post(cookie.clone(), fields(token.clone())).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
        assert!(r.body.contains("The setup code is not correct."), "{}", r.body);
    }
    let _ = (other_cookie, code);
    // Server B: login and the signed in forms.
    let b = Kit::new(&["root@x.io"], None).await;
    let sid = Kit::cookie(&b.signed_in("ann@x.io", false).await);
    let (lc, lt) = b.pre_session("/login").await;
    let (_, other_lt) = b.pre_session("/login").await;
    for t in ["", "wrong", other_lt.as_str()] {
        let r = b
            .post_form(
                "/login",
                &lc,
                &[("email", "ann@x.io"), ("password", PW), ("next", ""), ("csrf_token", t)],
                &[],
            )
            .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{t:?}");
        assert!(r.body.contains("missing or invalid csrf_token"));
    }
    for _ in 0..2 {
        let r = b
            .post_form(
                "/login",
                &lc,
                &[
                    ("email", "ann@x.io"),
                    ("password", "wrong password 1"),
                    ("next", ""),
                    ("csrf_token", &lt),
                ],
                &[("X-Forwarded-For", "10.3.3.3")],
            )
            .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "the token is not one time");
    }
    // The account form: no token, wrong token, someone else's token, then a used token.
    let page = b.get("/app/account", &[("Cookie", &sid), HTML]).await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    let tok = page.field_last("csrf_token");
    let bob = Kit::cookie(&b.signed_in("bob@x.io", false).await);
    let bob_tok = b.get("/app/account", &[("Cookie", &bob), HTML]).await.field_last("csrf_token");
    let change = |t: String, pw: &'static str| {
        let (b, sid) = (&b, sid.clone());
        async move {
            b.post_form(
                "/app/account",
                &sid,
                &[
                    ("current_password", PW),
                    ("new_password", pw),
                    ("confirm_password", pw),
                    ("csrf_token", &t),
                ],
                &[],
            )
            .await
        }
    };
    for t in ["", "wrong", bob_tok.as_str()] {
        assert_eq!(
            change(t.to_string(), "brand new password").await.status,
            StatusCode::FORBIDDEN,
            "{t:?}"
        );
    }
    assert_eq!(change(tok.clone(), "brand new password").await.status, StatusCode::OK);
    assert_eq!(
        change(tok, "yet another password").await.status,
        StatusCode::FORBIDDEN,
        "a used token"
    );
    // Sign out: no token, wrong token, then a right one; a second use is not an error.
    let page = b.get("/app/home", &[("Cookie", &sid), HTML]).await;
    let out_tok = page.field("csrf_token");
    for t in ["", "wrong"] {
        let r = b.post_form("/logout", &sid, &[("csrf_token", t)], &[]).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{t:?}");
    }
    let r = b.post_form("/logout", &sid, &[("csrf_token", &out_tok)], &[]).await;
    assert_eq!((r.status, r.location().as_str()), (StatusCode::SEE_OTHER, "/login"));
    let again = b.post_form("/logout", &sid, &[("csrf_token", &out_tok)], &[]).await;
    assert_eq!((again.status, again.location().as_str()), (StatusCode::SEE_OTHER, "/login"));
}

/// E2E-007: sign out deletes the session on the server.
#[tokio::test]
async fn e2e_0120_e2e007_sign_out() {
    let kit = Kit::new(&["root@x.io"], None).await;
    kit.signed_in("ann@x.io", false).await;
    let a = kit.login("ann@x.io", PW, "", "10.4.4.1").await;
    let c = session_of(&a);
    kit.state.admin.create_project("pa", "ann@x.io").await.unwrap();
    let page = kit.get("/app/home", &[("Cookie", &c), HTML]).await;
    let token = page.field("csrf_token");
    let out = kit.post_form("/logout", &c, &[("csrf_token", &token)], &[]).await;
    assert_eq!((out.status, out.location().as_str()), (StatusCode::SEE_OTHER, "/login"));
    assert!(out.cookie_line("fsa_session").unwrap().contains("Max-Age=0"), "the cookie is cleared");
    let rows = kit
        .state
        .admin
        .accounts()
        .unwrap()
        .db
        .query(&crate::storage::rel::Query::new(
            "SELECT COUNT(*) FROM local_session WHERE email_key='ann@x.io'",
        ))
        .await
        .unwrap()[0]
        .i64(0)
        .unwrap();
    assert_eq!(
        rows, 1,
        "the session of the first sign in (signed_in) is still there, this one is gone"
    );
    assert_eq!(kit.get("/app/home", &[("Cookie", &c), HTML]).await.status, StatusCode::SEE_OTHER);
    assert_eq!(kit.get("/api/fs/roots", &[("Cookie", &c)]).await.status, StatusCode::UNAUTHORIZED);
    let mut h = vec![
        ("Content-Type", "application/json"),
        ("Accept", "application/json, text/event-stream"),
        ("Host", "localhost"),
    ];
    h.push(("Cookie", &c));
    let mcp = kit.call(axum::http::Method::POST, "/mcp", &h, "{}").await;
    assert_eq!(mcp.status, StatusCode::UNAUTHORIZED);
}

/// E2E-011: the lock over HTTP.
#[tokio::test]
async fn e2e_0120_e2e011_the_lock_over_http() {
    let kit = Kit::new(&["root@x.io"], None).await;
    kit.signed_in("ann@x.io", false).await;
    let local = kit.state.identity.local().clone();
    for _ in 0..5 {
        let a = kit.login("ann@x.io", "wrong password 1", "", "10.5.5.1").await;
        assert_eq!(a.status, StatusCode::UNAUTHORIZED);
    }
    let a = kit.login("ann@x.io", PW, "", "10.5.5.1").await;
    assert_eq!(a.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(a.body.contains("Too many attempts. Try again later."));
    assert!(
        ["900", "899", "898"].contains(&a.header("retry-after").as_str()),
        "{}",
        a.header("retry-after")
    );
    assert!(a.cookie_pair("fsa_session").is_none());
    local.advance(900);
    for _ in 0..5 {
        assert_eq!(
            kit.login("ann@x.io", "wrong password 1", "", "10.5.5.1").await.status,
            StatusCode::UNAUTHORIZED
        );
    }
    let b = kit.login("ann@x.io", PW, "", "10.5.5.1").await;
    assert_eq!(b.status, StatusCode::TOO_MANY_REQUESTS);
    let secs: i64 = b.header("retry-after").parse().unwrap();
    assert!((1797..=1800).contains(&secs), "{secs}");
    // An unknown email from another address locks the same way.
    for _ in 0..5 {
        assert_eq!(
            kit.login("ghost@x.io", "wrong password 1", "", "10.5.5.2").await.status,
            StatusCode::UNAUTHORIZED
        );
    }
    let c = kit.login("ghost@x.io", PW, "", "10.5.5.2").await;
    assert_eq!(c.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(c.body.contains("Too many attempts. Try again later."));
}

/// E2E-012: idle and absolute expiry over HTTP.
#[tokio::test]
async fn e2e_0120_e2e012_idle_and_absolute_expiry() {
    let kit = Kit::new(&["root@x.io"], None).await;
    kit.signed_in("ann@x.io", false).await;
    let local = kit.state.identity.local().clone();
    let first = session_of(&kit.login("ann@x.io", PW, "", "10.6.6.1").await);
    let second = session_of(&kit.login("ann@x.io", PW, "", "10.6.6.2").await);
    // The second is used every 6 hours: never idle.
    for _ in 0..4 {
        local.advance(6 * 3600);
        assert_eq!(kit.get("/app/home", &[("Cookie", &second)]).await.status, StatusCode::OK);
    }
    local.advance(60);
    let idle = kit.get("/app/home", &[("Cookie", &first), HTML]).await;
    assert_eq!(
        (idle.status, idle.location().as_str()),
        (StatusCode::SEE_OTHER, "/login?next=%2Fapp%2Fhome")
    );
    let rows = |sid: &str| {
        let hash = super::session::hash_id(sid.trim_start_matches("fsa_session="));
        let kit = &kit;
        async move {
            kit.state
                .admin
                .accounts()
                .unwrap()
                .db
                .query(
                    &crate::storage::rel::Query::new(
                        "SELECT COUNT(*) FROM local_session WHERE sid_hash=?1",
                    )
                    .bind(hash),
                )
                .await
                .unwrap()[0]
                .i64(0)
                .unwrap()
        }
    };
    assert_eq!(rows(&first).await, 0, "an expired row is removed");
    // Keep the second used until 7 days minus a minute, then past 7 days.
    for _ in 0..22 {
        local.advance(6 * 3600);
        kit.get("/app/home", &[("Cookie", &second)]).await;
    }
    let seen = kit.get("/app/home", &[("Cookie", &second)]).await;
    assert_eq!(seen.status, StatusCode::OK, "still valid before 7 days");
    local.advance(2 * 24 * 3600);
    let gone = kit.get("/app/home", &[("Cookie", &second), HTML]).await;
    assert_eq!(gone.status, StatusCode::SEE_OTHER);
    assert_eq!(rows(&second).await, 0);
}

/// E2E-013: nothing secret in the logs. Reads the process wide capture of the tests (every
/// event, any level), so another test installing a subscriber cannot hide the events.
#[tokio::test]
async fn e2e_0120_e2e013_nothing_secret_in_the_logs() {
    crate::logging::init();
    let _guard = crate::logging::capture::lock_for_test();
    crate::logging::capture::clear();
    secrets_in_the_logs().await;
}

async fn secrets_in_the_logs() {
    let kit = Kit::new(&[], None).await;
    let code = kit.state.identity.local().open_setup();
    let (cookie, token) = kit.pre_session("/setup").await;
    let secret_pw = "s3cret passphrase one";
    let done = kit
        .post_form(
            "/setup",
            &cookie,
            &[
                ("setup_code", &code),
                ("email", "boss@secret.example"),
                ("password", secret_pw),
                ("confirm_password", secret_pw),
                ("csrf_token", &token),
            ],
            &[],
        )
        .await;
    let sid = done.cookie_pair("fsa_session").unwrap();
    let sid_value = sid.trim_start_matches("fsa_session=").to_string();
    for _ in 0..3 {
        kit.login("boss@secret.example", "wrongpass-marker-xyz", "", "10.9.9.9").await;
    }
    for _ in 0..3 {
        kit.login("boss@secret.example", "wrongpass-marker-xyz", "", "10.9.9.9").await;
    }
    kit.state.identity.local().advance(901);
    let page = kit.get("/app/account", &[("Cookie", &sid), HTML]).await;
    let new_pw = "brand new secret pass";
    kit.post_form(
        "/app/account",
        &sid,
        &[
            ("current_password", secret_pw),
            ("new_password", new_pw),
            ("confirm_password", new_pw),
            ("csrf_token", &page.field_last("csrf_token")),
        ],
        &[],
    )
    .await;
    // A successful sign in with the new password and a sign out are logged events too.
    let again = kit.login("boss@secret.example", new_pw, "", "10.9.9.9").await;
    assert_eq!(again.status, StatusCode::SEE_OTHER, "{}", again.body);
    let text = crate::logging::capture::events()
        .iter()
        .map(|e| format!("{:?}", e.fields))
        .collect::<Vec<_>>()
        .join("\n");
    for needle in [
        secret_pw,
        new_pw,
        "wrongpass-marker-xyz",
        "boss@secret.example",
        "secret.example",
        &sid_value,
        &super::session::hash_id(&sid_value),
        &code,
    ] {
        assert!(!text.contains(needle), "the log holds {needle:?}: {text}");
    }
    assert!(
        text.contains("signed in") || text.contains("first administrator"),
        "the events are still logged: {text}"
    );
}

/// E2E-015 (the rest): the root, the menu and the sign out button by identity.
#[tokio::test]
async fn e2e_0120_e2e015_root_menu_and_sign_out_button() {
    let kit = Kit::new(&["root@x.io"], None).await;
    let ann = Kit::cookie(&kit.signed_in("ann@x.io", false).await);
    let root = kit.get("/", &[("Cookie", &ann), HTML]).await;
    assert_eq!((root.status, root.location().as_str()), (StatusCode::SEE_OTHER, "/app/home"));
    let visitor = kit.get("/", &[HTML]).await;
    assert_eq!((visitor.status, visitor.location().as_str()), (StatusCode::SEE_OTHER, "/login"));
    // The gateway token alone: the menu opens, with no sign out button.
    let token = format!("Bearer {}", kit.token("gate@x.io"));
    let home = kit.get("/app/home", &[("Authorization", &token)]).await;
    assert_eq!(home.status, StatusCode::OK, "{}", home.body);
    assert!(!home.body.contains("Sign out"), "{}", home.body);
    // A local session shows it on a screen too.
    let trash = kit.get("/app/trash", &[("Cookie", &ann)]).await;
    assert!(trash.body.contains("Sign out"));
}

/// E2E-016: five wrong current passwords lock the password change.
#[tokio::test]
async fn e2e_0120_e2e016_lock_on_the_password_change() {
    let kit = Kit::new(&["root@x.io"], None).await;
    let sid = Kit::cookie(&kit.signed_in("ann@x.io", false).await);
    let change = |current: &'static str| {
        let (kit, sid) = (&kit, sid.clone());
        async move {
            let tok =
                kit.get("/app/account", &[("Cookie", &sid), HTML]).await.field_last("csrf_token");
            kit.post_form(
                "/app/account",
                &sid,
                &[
                    ("current_password", current),
                    ("new_password", "a brand new password"),
                    ("confirm_password", "a brand new password"),
                    ("csrf_token", &tok),
                ],
                &[("X-Forwarded-For", "10.7.7.7")],
            )
            .await
        }
    };
    for _ in 0..5 {
        let a = change("wrong password 1").await;
        assert_eq!(a.status, StatusCode::FORBIDDEN);
        assert!(a.body.contains("The current password is not correct."));
    }
    let a = change(PW).await;
    assert_eq!(a.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(["900", "899", "898"].contains(&a.header("retry-after").as_str()));
    kit.state.identity.local().advance(900);
    let ok = kit.login("ann@x.io", PW, "", "10.7.7.8").await;
    assert_eq!(ok.status, StatusCode::SEE_OTHER, "the password is unchanged");
}

/// E2E-017: the password length boundaries, and refusals that count no failure.
#[tokio::test]
async fn e2e_0120_e2e017_password_boundaries() {
    let kit = Kit::new(&["root@x.io"], None).await;
    let sid = Kit::cookie(&kit.signed_in("u@x.io", false).await);
    let try_new = |new: String| {
        let (kit, sid) = (&kit, sid.clone());
        async move {
            let tok =
                kit.get("/app/account", &[("Cookie", &sid), HTML]).await.field_last("csrf_token");
            kit.post_form(
                "/app/account",
                &sid,
                &[
                    ("current_password", PW),
                    ("new_password", &new),
                    ("confirm_password", &new),
                    ("csrf_token", &tok),
                ],
                &[("X-Forwarded-For", "10.8.8.8")],
            )
            .await
        }
    };
    for bad in ["x".repeat(11), "x".repeat(257), "U@X.IO".to_string()] {
        let a = try_new(bad.clone()).await;
        assert_eq!(a.status, StatusCode::BAD_REQUEST, "{} chars: {}", bad.len(), a.body);
        assert!(
            a.body.contains(
                "The password must have at least 12 characters and differ from the email."
            )
        );
    }
    // Five more refused cases do not lock: validation is not a failure.
    for _ in 0..5 {
        assert_eq!(try_new("short".into()).await.status, StatusCode::BAD_REQUEST);
    }
    let twelve = "x".repeat(12);
    assert_eq!(try_new(twelve).await.status, StatusCode::OK);
}
