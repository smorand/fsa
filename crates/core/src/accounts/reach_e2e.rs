//! SPEC-0120 US-0367: a session reaches every door, the token wins, a disabled person is
//! refused at once (E2E-008, E2E-018 and the redirect and lock out parts of E2E-015).

use super::testkit::{HTML, Kit, PW};
use axum::http::{Method, StatusCode};

const FORM: (&str, &str) = ("Content-Type", "application/x-www-form-urlencoded");

const INIT: &str = r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"0.1"}}}"#;
const MCP_HEADERS: [(&str, &str); 3] = [
    ("Content-Type", "application/json"),
    ("Accept", "application/json, text/event-stream"),
    ("Host", "localhost"),
];

/// What `/api/fs/roots` lists for the caller: the mounts the person belongs to.
async fn roots(kit: &Kit, headers: &[(&str, &str)]) -> (StatusCode, String) {
    let a = kit.get("/api/fs/roots", headers).await;
    (a.status, a.body)
}

/// E2E-008: one session on every door; a token wins; a cross origin write is refused.
#[tokio::test]
async fn e2e_0120_e2e008_one_session_every_door_the_token_wins() {
    let kit = Kit::new(&["root@x.io"], None).await;
    let ann = Kit::cookie(&kit.signed_in("ann@x.io", false).await);
    kit.state.admin.create_project("pa", "ann@x.io").await.unwrap();
    kit.state.admin.create_project("pb", "bob@x.io").await.unwrap();
    let bob_token = format!("Bearer {}", kit.token("bob@x.io"));

    // The screen, /api/fs and /mcp treat the cookie as ann.
    let screen = kit.get("/app/trash", &[("Cookie", &ann), HTML]).await;
    assert_eq!(screen.status, StatusCode::OK, "{}", screen.body);
    assert!(screen.body.contains("ann@x.io"), "the page shows the person");
    let (st, body) = roots(&kit, &[("Cookie", &ann)]).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body.contains("pa") && !body.contains("pb"), "{body}");
    let mut h = MCP_HEADERS.to_vec();
    h.push(("Cookie", &ann));
    let init = kit.call(Method::POST, "/mcp", &h, INIT).await;
    assert_eq!(init.status, StatusCode::OK, "{}", init.body);

    // The token and the cookie together: bob.
    let (st, body) = roots(&kit, &[("Cookie", &ann), ("Authorization", &bob_token)]).await;
    assert_eq!(st, StatusCode::OK);
    assert!(body.contains("pb") && !body.contains("pa"), "{body}");
    // The token alone behaves as before.
    let (st, body) = roots(&kit, &[("Authorization", &bob_token)]).await;
    assert_eq!(st, StatusCode::OK);
    assert!(body.contains("pb"), "{body}");
    // No identity: as before.
    assert_eq!(roots(&kit, &[]).await.0, StatusCode::UNAUTHORIZED);

    // A write with the cookie from another origin is refused as if the cookie were absent.
    let mkdir = |origin: Option<&'static str>| {
        let mut h = vec![("Content-Type", "application/json"), ("Cookie", ann.as_str())];
        if let Some(o) = origin {
            h.push(("Origin", o));
        }
        let kit = &kit;
        async move { kit.call(Method::POST, "/api/fs/pa/mkdir", &h, r#"{"path":"/d"}"#).await }
    };
    assert_eq!(mkdir(Some("https://evil.example")).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(mkdir(Some("null")).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(mkdir(None).await.status, StatusCode::OK, "no Origin is not judged");
    let host = "localhost";
    let same = kit
        .call(
            Method::POST,
            "/api/fs/pa/mkdir",
            &[
                ("Content-Type", "application/json"),
                ("Cookie", &ann),
                ("Host", host),
                ("Origin", "http://LOCALHOST"),
            ],
            r#"{"path":"/e"}"#,
        )
        .await;
    assert_eq!(same.status, StatusCode::OK, "the same authority, any letter case: {}", same.body);
    let evil_html = kit
        .call(
            Method::POST,
            "/app/trash/restore",
            &[("Cookie", &ann), ("Origin", "https://evil.example"), FORM, HTML],
            "mount_id=pa&trash_path=x",
        )
        .await;
    assert_eq!(
        (evil_html.status, evil_html.location().as_str()),
        (StatusCode::SEE_OTHER, "/login")
    );
}

/// E2E-018: a bad token beats the cookie, a gateway admin keeps its rights, a disabled person
/// is refused on every door at once.
#[tokio::test]
async fn e2e_0120_e2e018_token_against_cookie_and_disabled_people() {
    let kit = Kit::new(&["bob@x.io"], None).await;
    let acc = kit.accounts();
    let ann = Kit::cookie(&kit.signed_in("ann@x.io", false).await);
    let dan_sid = kit.signed_in("dan@x.io", false).await;
    let dan = Kit::cookie(&dan_sid);
    kit.state.admin.create_project("pa", "ann@x.io").await.unwrap();
    // A token that fails verification (another key) is refused as before, the cookie is not used.
    let other = Kit::new(&[], None).await;
    let bad = format!("Bearer {}", other.token("ann@x.io"));
    let a = kit.get("/api/fs/roots", &[("Authorization", &bad), ("Cookie", &ann)]).await;
    assert_eq!(a.status, StatusCode::UNAUTHORIZED, "{}", a.body);
    // bob is in auth.admins and is also a disabled local user: the gateway token keeps his rights.
    acc.create_user("bob@x.io", false).await.unwrap();
    acc.set_disabled("bob@x.io", true).await.unwrap();
    let bob = format!("Bearer {}", kit.token("bob@x.io"));
    assert_eq!(kit.get("/app/models", &[("Authorization", &bob)]).await.status, StatusCode::OK);
    // dan is refused on the three doors with the answer of a missing identity, from the next request.
    assert_eq!(kit.get("/api/fs/roots", &[("Cookie", &dan)]).await.status, StatusCode::OK);
    acc.set_disabled("dan@x.io", true).await.unwrap();
    let mut h = MCP_HEADERS.to_vec();
    h.push(("Cookie", &dan));
    assert_eq!(kit.call(Method::POST, "/mcp", &h, INIT).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        kit.get("/api/fs/roots", &[("Cookie", &dan)]).await.status,
        StatusCode::UNAUTHORIZED
    );
    let screen = kit.get("/app/trash", &[("Cookie", &dan), HTML]).await;
    assert_eq!(
        (screen.status, screen.location().as_str()),
        (StatusCode::SEE_OTHER, "/login?next=%2Fapp%2Ftrash")
    );
    // An unknown cookie is the same as none.
    let ghost = kit.get("/app/trash", &[("Cookie", "fsa_session=nope"), HTML]).await;
    assert_eq!(ghost.status, StatusCode::SEE_OTHER);
}

/// A local administrator is a platform administrator at once, and stops being one at once.
#[tokio::test]
async fn e2e_0120_e2e018b_local_administrators_are_platform_administrators() {
    let kit = Kit::new(&["root@x.io"], None).await;
    let boss = Kit::cookie(&kit.signed_in("boss@x.io", true).await);
    let ann = Kit::cookie(&kit.signed_in("ann@x.io", false).await);
    assert_eq!(kit.get("/app/models", &[("Cookie", &boss)]).await.status, StatusCode::OK);
    assert_eq!(kit.get("/app/models", &[("Cookie", &ann)]).await.status, StatusCode::FORBIDDEN);
    let acc = kit.accounts();
    acc.set_admin("ann@x.io", true).await.unwrap();
    assert_eq!(kit.get("/app/models", &[("Cookie", &ann)]).await.status, StatusCode::OK);
    acc.set_admin("ann@x.io", false).await.unwrap();
    assert_eq!(kit.get("/app/models", &[("Cookie", &ann)]).await.status, StatusCode::FORBIDDEN);
}

/// The redirects and the lock out of a one time password (FR-MOD-001, FR-NEW-013), with no
/// session: the old answers; with a browser: a redirect to the login page.
#[tokio::test]
async fn e2e_0120_e2e015_redirects_and_the_one_time_password_lock_out() {
    let kit = Kit::new(&["root@x.io"], None).await;
    // A visitor.
    let html = kit.get("/app/trash?x=1", &[HTML]).await;
    assert_eq!(
        (html.status, html.location().as_str()),
        (StatusCode::SEE_OTHER, "/login?next=%2Fapp%2Ftrash%3Fx%3D1")
    );
    let json = kit.get("/app/trash", &[("Accept", "application/json")]).await;
    assert_eq!(json.status, StatusCode::UNAUTHORIZED, "the old JSON answer");
    assert!(json.body.contains("ERR_UNAUTHENTICATED"), "{}", json.body);
    let post = kit
        .call(Method::POST, "/app/trash/restore", &[FORM, HTML], "mount_id=pa&trash_path=x")
        .await;
    assert_eq!((post.status, post.location().as_str()), (StatusCode::SEE_OTHER, "/login"));
    for uri in ["/api/fs/roots", "/git/x/info/refs"] {
        let st = kit.get(uri, &[HTML]).await.status;
        assert_ne!(st, StatusCode::SEE_OTHER, "{uri} is not a screen");
    }
    assert_eq!(kit.get("/api/fs/roots", &[]).await.status, StatusCode::UNAUTHORIZED);
    // The design assets and the health check need no identity.
    assert_eq!(kit.get("/health", &[]).await.status, StatusCode::OK);
    assert_eq!(kit.get("/app/assets/css/app.css", &[]).await.status, StatusCode::OK);

    // A person who has only the one time password.
    let acc = kit.accounts();
    let (_, otp) = acc.create_user("new@x.io", false).await.unwrap();
    let super::engine::LoginOutcome::Ok(s) = acc.login("new@x.io", &otp, None, "t").await.unwrap()
    else {
        panic!()
    };
    let c = Kit::cookie(&s.session_id);
    let screen = kit.get("/app/trash", &[("Cookie", &c), HTML]).await;
    assert_eq!(
        (screen.status, screen.location().as_str()),
        (StatusCode::SEE_OTHER, "/app/account")
    );
    let screen_json = kit.get("/app/trash", &[("Cookie", &c)]).await;
    assert_eq!(screen_json.status, StatusCode::SEE_OTHER, "every /app/ path redirects");
    let api = kit.get("/api/fs/roots", &[("Cookie", &c)]).await;
    assert_eq!(api.status, StatusCode::FORBIDDEN);
    assert!(
        api.body.contains("ERR_FORBIDDEN") && api.body.contains("change your password first"),
        "{}",
        api.body
    );
    assert_eq!(kit.get("/health", &[("Cookie", &c)]).await.status, StatusCode::OK);
    assert_eq!(kit.get("/app/assets/css/app.css", &[("Cookie", &c)]).await.status, StatusCode::OK);
    let _ = PW;
}

/// The header the layer hands the person in cannot be set by a client (design section 8).
#[tokio::test]
async fn e2e_0120_e2e008b_a_client_cannot_set_the_person_header() {
    let kit = Kit::new(&["root@x.io"], None).await;
    kit.state.admin.create_project("pa", "ann@x.io").await.unwrap();
    for uri in ["/api/fs/roots", "/app/trash"] {
        let a = kit.get(uri, &[("x-fsa-local-person", "ann@x.io")]).await;
        assert_eq!(a.status, StatusCode::UNAUTHORIZED, "{uri}: {}", a.body);
    }
    // With a real session of someone else, the forged value does not replace the session person.
    let bob = Kit::cookie(&kit.signed_in("bob@x.io", false).await);
    let a = kit.get("/api/fs/roots", &[("Cookie", &bob), ("x-fsa-local-person", "ann@x.io")]).await;
    assert!(!a.body.contains("pa"), "{}", a.body);
}

/// Review findings: the Origin rule compares scheme, host and port, refuses userinfo, a second
/// header and a value that is not text; the lock out of a one time password cannot be walked
/// around with odd paths; a later `fsa_session` cookie is tried when the first is dead.
#[tokio::test]
async fn e2e_0120_e2e008c_origin_rule_and_path_tricks() {
    let kit = Kit::new(&["root@x.io"], Some("https://fsa.example")).await;
    kit.state.admin.create_project("pa", "ann@x.io").await.unwrap();
    let ann_sid = kit.signed_in("ann@x.io", false).await;
    let ann = Kit::cookie(&ann_sid);
    let write = |origin: &'static str| {
        let (kit, ann) = (&kit, ann.clone());
        async move {
            kit.call(
                Method::POST,
                "/api/fs/pa/mkdir",
                &[("Content-Type", "application/json"), ("Cookie", &ann), ("Origin", origin)],
                r#"{"path":"/d"}"#,
            )
            .await
            .status
        }
    };
    assert_eq!(write("https://fsa.example").await, StatusCode::OK);
    assert_eq!(write("https://FSA.example:443").await, StatusCode::OK, "default port, any case");
    for bad in [
        "http://fsa.example",
        "https://fsa.example:80",
        "https://fsa.example:8443",
        "https://user@fsa.example",
        "https://fsa.example.evil.example",
        "fsa.example",
        "",
    ] {
        assert_eq!(write(bad).await, StatusCode::UNAUTHORIZED, "{bad:?}");
    }
    // Two Origin headers and a value that is not text fail closed.
    let two = axum::http::Request::builder()
        .method("POST")
        .uri("/api/fs/pa/mkdir")
        .header("Content-Type", "application/json")
        .header("Cookie", &ann)
        .header("Origin", "https://fsa.example")
        .header("Origin", "https://evil.example")
        .body(axum::body::Body::from(r#"{"path":"/x"}"#))
        .unwrap();
    assert_eq!(kit.send(two).await.status, StatusCode::UNAUTHORIZED);
    let raw = axum::http::Request::builder()
        .method("POST")
        .uri("/api/fs/pa/mkdir")
        .header("Content-Type", "application/json")
        .header("Cookie", &ann)
        .header("Origin", axum::http::HeaderValue::from_bytes(&[0xff, 0xfe]).unwrap())
        .body(axum::body::Body::from(r#"{"path":"/y"}"#))
        .unwrap();
    assert_eq!(kit.send(raw).await.status, StatusCode::UNAUTHORIZED);
    // A planted dead cookie in front of the real one does not lock the person out.
    let both = format!("fsa_session=planted; {ann}");
    assert_eq!(kit.get("/api/fs/roots", &[("Cookie", &both)]).await.status, StatusCode::OK);

    // A one time password cannot walk around the lock out with odd paths.
    let acc = kit.accounts();
    let (_, otp) = acc.create_user("new@x.io", false).await.unwrap();
    let super::engine::LoginOutcome::Ok(s) = acc.login("new@x.io", &otp, None, "t").await.unwrap()
    else {
        panic!()
    };
    let c = Kit::cookie(&s.session_id);
    for uri in [
        "/app/%61ccount/../trash",
        "/app/account/../trash",
        "//app/trash",
        "/app/trash/",
        "/api/fs/roots",
    ] {
        let a = kit.get(uri, &[("Cookie", &c)]).await;
        assert!(
            a.status == StatusCode::SEE_OTHER
                || a.status == StatusCode::FORBIDDEN
                || a.status == StatusCode::NOT_FOUND,
            "{uri}: {} {}",
            a.status,
            a.body
        );
        assert!(
            !a.body.contains("\"pa\"") && !a.body.contains(">pa<"),
            "{uri} leaked a project: {}",
            a.body
        );
    }
}
