//! End to end tests for generic OAuth 2.1 / OIDC authentication, RFC 9728
//! metadata, browser PKCE SSO, `POST /api/access-tokens`, and outbound
//! `client_credentials` (`DocoClient` and `search::embedding`) against an in
//! process `scm_auth::testutil::FakeIdp` (SPEC-0146, zero external network).

use super::engine::Accounts;
use super::session::COOKIE;
use super::testkit::{Answer, Kit};
use crate::accounts::oidc::STATE_COOKIE;
use crate::config::Secret;
use crate::settings::{
    ConverterInput, ModelInput, ProviderInput, Registry, SecretText,
    converter::{FORM_DOCO, FORM_HTTP, FORM_PROGRAM},
};
use axum::Router;
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::routing::{get, post};
use scm_auth::testutil::{FakeClient, FakeIdp, FakeUser, SigningAlg};
use scm_auth::{JwksCache, JwtVerifier, JwtVerifierConfig, OidcMetadata};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::net::TcpListener;

const HOST: (&str, &str) = ("Host", "localhost:5002");
const AUD: &str = "https://fsa.test";
const WEB_CLIENT_ID: &str = "fsa-web";
const WEB_CLIENT_SECRET: &str = "fsa-web-secret-xyz";
const PUBLIC_BASE: &str = "https://fsa.test";

fn now_unix() -> i64 {
    chrono::Utc::now().timestamp()
}

fn query_map(url_str: &str) -> HashMap<String, String> {
    url::Url::parse(url_str)
        .unwrap_or_else(|e| panic!("bad url {url_str}: {e}"))
        .query_pairs()
        .into_owned()
        .collect()
}

async fn stand_with_idp(idp: &FakeIdp, f: impl FnOnce(&mut crate::config::ServerConfig)) -> Kit {
    Kit::with_config(&[], |c| {
        c.server.public_base_url = PUBLIC_BASE.into();
        c.auth.oidc.enabled = true;
        c.auth.oidc.issuer_url = idp.issuer().to_string();
        c.auth.oidc.audience = AUD.into();
        c.auth.oidc.client_id = WEB_CLIENT_ID.into();
        c.auth.oidc.client_secret = Secret::new(WEB_CLIENT_SECRET);
        f(c);
    })
    .await
}

async fn mint_user_access_token(
    idp: &FakeIdp,
    alg: SigningAlg,
    email: &str,
    aud: &str,
    scope: &str,
    exp_offset: i64,
    email_verified: Option<bool>,
) -> String {
    let now = now_unix();
    let mut claims = json!({
        "iss": idp.issuer(),
        "sub": format!("sub-{email}"),
        "aud": aud,
        "email": email,
        "preferred_username": email.split('@').next().unwrap_or(email),
        "scope": scope,
        "iat": now,
        "exp": now + exp_offset,
    });
    if let Some(ev) = email_verified {
        claims["email_verified"] = json!(ev);
    }
    idp.mint_jwt(alg, claims).await
}

async fn mcp_call(kit: &Kit, bearer: Option<&str>, session: Option<&str>, payload: &str) -> Answer {
    let mut hdrs = vec![
        ("Host", "fsa.test".to_string()),
        ("Accept", "application/json, text/event-stream".to_string()),
        ("Content-Type", "application/json".to_string()),
    ];
    if let Some(t) = bearer {
        hdrs.push(("Authorization", format!("Bearer {t}")));
    }
    if let Some(s) = session {
        hdrs.push(("Mcp-Session-Id", s.to_string()));
    }
    let refs: Vec<(&str, &str)> = hdrs.iter().map(|(k, v)| (*k, v.as_str())).collect();
    kit.call(Method::POST, "/mcp", &refs, payload).await
}

async fn mcp_init(kit: &Kit, bearer: &str) -> String {
    let init = r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"0.1"}}}"#;
    let r = mcp_call(kit, Some(bearer), None, init).await;
    assert_eq!(r.status, StatusCode::OK, "initialize failed: {}", r.body);
    let sid = r
        .headers
        .get("mcp-session-id")
        .expect("Mcp-Session-Id header")
        .to_str()
        .unwrap()
        .to_string();
    let r2 = mcp_call(
        kit,
        Some(bearer),
        Some(&sid),
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
    )
    .await;
    assert_eq!(r2.status, StatusCode::ACCEPTED);
    sid
}

fn sse_json(body: &str) -> Value {
    body.lines()
        .filter_map(|l| l.strip_prefix("data:"))
        .filter_map(|p| serde_json::from_str::<Value>(p.trim()).ok())
        .next_back()
        .unwrap_or_else(|| panic!("no JSON frame in SSE body: {body}"))
}

// ── 1. RFC 9728 Protected Resource Metadata & WWW-Authenticate ───────────────

#[tokio::test]
async fn e2e_0146_001_rfc9728_metadata_and_www_authenticate_challenge() {
    let idp = FakeIdp::start().await;

    // Disabled -> 404 on well-known, no WWW-Authenticate on 401.
    let off = Kit::with_config(&[], |_| {}).await;
    let r = off.get("/.well-known/oauth-protected-resource", &[HOST]).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = off.get("/api/fs/roots", &[HOST]).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert!(r.header("www-authenticate").is_empty());

    // Enabled -> 200 on both root and /mcp well-known paths, 401 carries WWW-Authenticate.
    let kit = stand_with_idp(&idp, |c| {
        c.auth.oidc.required_scopes = vec!["fsa:read".into()];
    })
    .await;

    for path in
        ["/.well-known/oauth-protected-resource", "/.well-known/oauth-protected-resource/mcp"]
    {
        let r = kit.get(path, &[("Host", "fsa.test")]).await;
        assert_eq!(r.status, StatusCode::OK, "{path}: {}", r.body);
        assert_eq!(r.header("cache-control"), "public, max-age=300");
        let doc: Value = serde_json::from_str(&r.body).unwrap();
        assert_eq!(doc["resource"], "https://fsa.test/mcp");
        assert_eq!(doc["authorization_servers"], json!([idp.issuer()]));
        assert_eq!(doc["bearer_methods_supported"], json!(["header"]));
        let scopes = doc["scopes_supported"].as_array().unwrap();
        for s in ["openid", "email", "fsa:read", "fsa:write", "fsa:admin"] {
            assert!(scopes.iter().any(|v| v == s), "missing scope {s} in {doc}");
        }
    }

    // 401 without token on /mcp and /api/fs/roots carries resource_metadata + scope.
    let r_mcp =
        mcp_call(&kit, None, None, r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#).await;
    assert_eq!(r_mcp.status, StatusCode::UNAUTHORIZED);
    let www = r_mcp.header("www-authenticate");
    assert!(
        www.contains(
            r#"resource_metadata="https://fsa.test/.well-known/oauth-protected-resource""#
        ),
        "{www}"
    );
    assert!(www.contains(r#"scope="fsa:read""#), "{www}");
    assert!(!www.contains("invalid_token"), "no token presented: {www}");

    let r_rest = kit.get("/api/fs/roots", &[("Host", "fsa.test")]).await;
    assert_eq!(r_rest.status, StatusCode::UNAUTHORIZED);
    let www_rest = r_rest.header("www-authenticate");
    assert!(
        www_rest.contains(
            r#"resource_metadata="https://fsa.test/.well-known/oauth-protected-resource""#
        ),
        "{www_rest}"
    );

    // 401 with invalid token includes error="invalid_token".
    let r_bad = mcp_call(
        &kit,
        Some("eyJhbGciOiJFZERTQSIsImtpZCI6ImJhZCJ9.eyJzdWIiOiJ4In0.bad"),
        None,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
    )
    .await;
    assert_eq!(r_bad.status, StatusCode::UNAUTHORIZED);
    let www_bad = r_bad.header("www-authenticate");
    assert!(www_bad.contains(r#"error="invalid_token""#), "{www_bad}");
}

// ── 2. Inbound EdDSA & RS256 Bearer JWTs on /mcp and /api/fs with ACLs ───────

#[tokio::test]
async fn e2e_0146_010_eddsa_and_rs256_bearer_on_mcp_and_rest_with_project_acl() {
    let idp = FakeIdp::start().await;
    let kit = stand_with_idp(&idp, |_| {}).await;

    // Seed two projects owned by Alice and Bob respectively.
    kit.state.admin.create_project("alice-proj", "alice@example.com").await.unwrap();
    kit.state.admin.create_project("bob-proj", "bob@example.com").await.unwrap();
    let alice_vol = kit.state.stores.client("alice-proj").await.unwrap();
    alice_vol.write_text_atomic("/hello.txt", "from alice").await.unwrap();
    let bob_vol = kit.state.stores.client("bob-proj").await.unwrap();
    bob_vol.write_text_atomic("/secret.txt", "bob only").await.unwrap();

    // EdDSA token for Alice -> sees alice-proj only on REST and MCP, refused on bob-proj.
    let alice_tok = mint_user_access_token(
        &idp,
        SigningAlg::EdDsa,
        "Alice@Example.com",
        AUD,
        "openid email",
        300,
        Some(true),
    )
    .await;
    let r = kit
        .get(
            "/api/fs/roots",
            &[("Host", "fsa.test"), ("Authorization", &format!("Bearer {alice_tok}"))],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let roots: Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(roots["person"], "alice@example.com");
    assert_eq!(roots["roots"].as_array().unwrap().len(), 1);
    assert_eq!(roots["roots"][0]["mount_id"], "alice-proj");

    let sid = mcp_init(&kit, &alice_tok).await;
    let list_res = mcp_call(
        &kit,
        Some(&alice_tok),
        Some(&sid),
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"admin.list_projects","arguments":{}}}"#,
    )
    .await;
    assert_eq!(list_res.status, StatusCode::OK);
    let list_json = sse_json(&list_res.body);
    let list_text = list_json["result"]["content"][0]["text"].as_str().unwrap();
    assert!(list_text.contains("alice-proj") && !list_text.contains("bob-proj"), "{list_text}");

    let read_own = mcp_call(
        &kit,
        Some(&alice_tok),
        Some(&sid),
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"fs.read","arguments":{"mount_id":"alice-proj","path":"/hello.txt"}}}"#,
    )
    .await;
    assert_eq!(read_own.status, StatusCode::OK);
    assert!(read_own.body.contains("from alice"), "{}", read_own.body);

    let read_bob = mcp_call(
        &kit,
        Some(&alice_tok),
        Some(&sid),
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"fs.read","arguments":{"mount_id":"bob-proj","path":"/secret.txt"}}}"#,
    )
    .await;
    assert_eq!(read_bob.status, StatusCode::OK);
    let read_bob_json = sse_json(&read_bob.body);
    assert_eq!(read_bob_json["result"]["isError"], true, "{read_bob_json}");
    assert!(!read_bob.body.contains("bob only"));

    // RS256 token for Bob -> sees bob-proj only on REST and MCP.
    let bob_tok = mint_user_access_token(
        &idp,
        SigningAlg::Rs256,
        "bob@example.com",
        AUD,
        "openid email",
        300,
        Some(true),
    )
    .await;
    let r = kit
        .get(
            "/api/fs/roots",
            &[("Host", "fsa.test"), ("Authorization", &format!("Bearer {bob_tok}"))],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let roots: Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(roots["person"], "bob@example.com");
    assert_eq!(roots["roots"].as_array().unwrap().len(), 1);
    assert_eq!(roots["roots"][0]["mount_id"], "bob-proj");
}

// ── 3. Negative Bearer Cases (wrong aud, expired, missing scope, disabled) ───

#[tokio::test]
async fn e2e_0146_011_negative_bearer_cases_and_existing_auth_preserved() {
    let idp = FakeIdp::start().await;
    let kit = stand_with_idp(&idp, |c| {
        c.auth.oidc.required_scopes = vec!["fsa:read".into()];
    })
    .await;

    // Wrong audience -> 401.
    let wrong_aud = mint_user_access_token(
        &idp,
        SigningAlg::EdDsa,
        "alice@example.com",
        "https://other.service",
        "openid fsa:read",
        300,
        Some(true),
    )
    .await;
    let r = kit
        .get(
            "/api/fs/roots",
            &[("Host", "fsa.test"), ("Authorization", &format!("Bearer {wrong_aud}"))],
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    // Expired beyond 30s skew -> 401.
    let expired = mint_user_access_token(
        &idp,
        SigningAlg::EdDsa,
        "alice@example.com",
        AUD,
        "openid fsa:read",
        -120,
        Some(true),
    )
    .await;
    let r = kit
        .get(
            "/api/fs/roots",
            &[("Host", "fsa.test"), ("Authorization", &format!("Bearer {expired}"))],
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    // Missing required scope -> 403 with WWW-Authenticate insufficient_scope.
    let no_scope = mint_user_access_token(
        &idp,
        SigningAlg::EdDsa,
        "alice@example.com",
        AUD,
        "openid email",
        300,
        Some(true),
    )
    .await;
    let r = kit
        .get(
            "/api/fs/roots",
            &[("Host", "fsa.test"), ("Authorization", &format!("Bearer {no_scope}"))],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    let www = r.header("www-authenticate");
    assert!(www.contains(r#"error="insufficient_scope""#), "{www}");
    assert!(www.contains(r#"scope="fsa:read""#), "{www}");

    // Unverified email -> 401.
    let unverified = mint_user_access_token(
        &idp,
        SigningAlg::EdDsa,
        "unverified@example.com",
        AUD,
        "openid fsa:read",
        300,
        Some(false),
    )
    .await;
    let r = kit
        .get(
            "/api/fs/roots",
            &[("Host", "fsa.test"), ("Authorization", &format!("Bearer {unverified}"))],
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    // Valid token first creates account, then disabling account -> 403.
    let valid = mint_user_access_token(
        &idp,
        SigningAlg::EdDsa,
        "charlie@example.com",
        AUD,
        "openid fsa:read",
        300,
        Some(true),
    )
    .await;
    let r = kit
        .get(
            "/api/fs/roots",
            &[("Host", "fsa.test"), ("Authorization", &format!("Bearer {valid}"))],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);

    let acc = Accounts::for_state(&kit.state).unwrap();
    acc.set_disabled("charlie@example.com", true).await.unwrap();
    let r = kit
        .get(
            "/api/fs/roots",
            &[("Host", "fsa.test"), ("Authorization", &format!("Bearer {valid}"))],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);

    // Existing fsa_pat_ PAT and static PEM auth.jwt still work alongside OIDC.
    let created = acc.create_pat("alice@example.com", "cli", Some(30), None).await.unwrap();
    let r = kit
        .get(
            "/api/fs/roots",
            &[("Host", "fsa.test"), ("Authorization", &format!("Bearer {}", created.token))],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);

    let static_jwt = kit.token("gateway@example.com");
    let r = kit
        .get(
            "/api/fs/roots",
            &[("Host", "fsa.test"), ("Authorization", &format!("Bearer {static_jwt}"))],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
}

#[tokio::test]
async fn e2e_0146_012_domain_and_email_allowlists() {
    let idp = FakeIdp::start().await;
    let kit = stand_with_idp(&idp, |c| {
        c.auth.oidc.allowed_domains = vec!["corp.example".into()];
        c.auth.oidc.allowed_emails = vec!["vip@partner.org".into()];
    })
    .await;

    let ok_dom = mint_user_access_token(
        &idp,
        SigningAlg::EdDsa,
        "a@corp.example",
        AUD,
        "openid",
        300,
        Some(true),
    )
    .await;
    let ok_mail = mint_user_access_token(
        &idp,
        SigningAlg::EdDsa,
        "VIP@partner.org",
        AUD,
        "openid",
        300,
        Some(true),
    )
    .await;
    let denied = mint_user_access_token(
        &idp,
        SigningAlg::EdDsa,
        "other@partner.org",
        AUD,
        "openid",
        300,
        Some(true),
    )
    .await;

    for (tok, expect) in
        [(ok_dom, StatusCode::OK), (ok_mail, StatusCode::OK), (denied, StatusCode::UNAUTHORIZED)]
    {
        let r = kit
            .get(
                "/api/fs/roots",
                &[("Host", "fsa.test"), ("Authorization", &format!("Bearer {tok}"))],
            )
            .await;
        assert_eq!(r.status, expect);
    }
}

// ── 4. Browser OIDC SSO (/auth/oidc/start + /auth/oidc/callback) ─────────────

#[tokio::test]
async fn e2e_0146_020_browser_oidc_pkce_sso_confidential_and_public_clients() {
    let idp = FakeIdp::start().await;
    idp.register_client(
        FakeClient::confidential(WEB_CLIENT_ID, WEB_CLIENT_SECRET)
            .with_redirect_uris(vec!["https://fsa.test/auth/oidc/callback".into()]),
    )
    .await;
    idp.register_client(
        FakeClient::public("fsa-public")
            .with_redirect_uris(vec!["https://fsa.test/auth/oidc/callback".into()]),
    )
    .await;
    idp.set_default_user(FakeUser {
        sub: "u-ada".into(),
        email: Some("Ada@Example.com".into()),
        email_verified: Some(true),
        preferred_username: Some("ada".into()),
        name: Some("Ada".into()),
        roles: vec![],
        groups: vec![],
    })
    .await;

    // Login page shows local form with no SSO button when OIDC is disabled.
    let off = Kit::with_config(&[], |_| {}).await;
    let off_login = off.get("/login", &[HOST]).await;
    assert_eq!(off_login.status, StatusCode::OK);
    assert!(off_login.body.contains("action=\"/login\""), "{}", off_login.body);
    assert!(!off_login.body.contains("Sign in with SSO"));
    assert_eq!(off.get("/auth/oidc/start", &[HOST]).await.status, StatusCode::NOT_FOUND);

    // Confidential client flow (EdDSA) + public PKCE client flow (RS256).
    for (cid, secret, alg) in [
        (WEB_CLIENT_ID, WEB_CLIENT_SECRET, SigningAlg::EdDsa),
        ("fsa-public", "", SigningAlg::Rs256),
    ] {
        idp.set_signing_alg(alg).await;
        let kit = stand_with_idp(&idp, |c| {
            c.auth.oidc.client_id = cid.into();
            c.auth.oidc.client_secret = Secret::new(secret);
        })
        .await;

        // Visiting /login redirects straight to /auth/oidc/start, preserving safe ?next=.
        let login = kit.get("/login?next=/app/home", &[("Host", "fsa.test")]).await;
        assert_eq!(login.status, StatusCode::SEE_OTHER);
        assert_eq!(login.location(), "/auth/oidc/start?next=%2Fapp%2Fhome");

        // Break glass local form stays reachable via /login?local=1 and still offers SSO.
        let local_login = kit.get("/login?local=1&next=/app/home", &[("Host", "fsa.test")]).await;
        assert_eq!(local_login.status, StatusCode::OK);
        assert!(local_login.body.contains("action=\"/login\""), "{}", local_login.body);
        assert!(local_login.body.contains("Sign in with SSO"), "{}", local_login.body);
        assert!(
            local_login.body.contains("/auth/oidc/start?next=%2Fapp%2Fhome"),
            "{}",
            local_login.body
        );

        // Start redirects to FakeIdp /authorize with PKCE S256 + state + nonce + state cookie.
        let start = kit.get(&login.location(), &[("Host", "fsa.test")]).await;
        assert_eq!(start.status, StatusCode::SEE_OTHER);
        assert_eq!(start.header("referrer-policy"), "no-referrer");
        let loc = start.location();
        assert!(loc.starts_with(&format!("{}/authorize?", idp.issuer())), "{loc}");
        let q = query_map(&loc);
        assert_eq!(q["response_type"], "code");
        assert_eq!(q["client_id"], cid);
        assert_eq!(q["redirect_uri"], "https://fsa.test/auth/oidc/callback");
        assert_eq!(q["code_challenge_method"], "S256");
        assert!(!q["code_challenge"].is_empty());
        assert!(!q["state"].is_empty());
        assert!(!q["nonce"].is_empty());

        let cookie_line = start.cookie_line(STATE_COOKIE).expect("state cookie");
        for flag in ["HttpOnly", "SameSite=Lax", "Path=/auth/oidc", "Max-Age=600", "Secure"] {
            assert!(cookie_line.contains(flag), "missing {flag} in {cookie_line}");
        }
        let binding_cookie = start.cookie_pair(STATE_COOKIE).unwrap();

        // Hit FakeIdp /authorize (no redirects) to obtain real code + state redirect.
        let http =
            reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
        let idp_resp = http.get(&loc).send().await.unwrap();
        assert_eq!(idp_resp.status().as_u16(), 302);
        let cb_loc = idp_resp.headers().get("location").unwrap().to_str().unwrap();
        let cb_url = url::Url::parse(cb_loc).unwrap();
        let cb_path = format!("{}?{}", cb_url.path(), cb_url.query().unwrap());

        // Callback exchanges code, verifies ID token & nonce, sets mcpfs_token session cookie!
        let cb = kit.get(&cb_path, &[("Host", "fsa.test"), ("Cookie", &binding_cookie)]).await;
        assert_eq!(cb.status, StatusCode::SEE_OTHER, "callback failed: {}", cb.body);
        assert_eq!(cb.location(), "/app/home");
        assert!(cb.cookie_line(STATE_COOKIE).unwrap().contains("Max-Age=0"));
        let session_cookie = cb.cookie_pair(COOKIE).expect("mcpfs_token session cookie");

        // Session works on /app/home and is marked via_sso.
        let home = kit.get("/app/home", &[("Host", "fsa.test"), ("Cookie", &session_cookie)]).await;
        assert_eq!(home.status, StatusCode::OK);
        let raw_sid = session_cookie.strip_prefix(&format!("{COOKIE}=")).unwrap();
        let acc = Accounts::for_state(&kit.state).unwrap();
        let user = acc.session_user(raw_sid).await.unwrap().unwrap();
        assert_eq!(user.email, "ada@example.com");
        assert!(user.via_sso);

        // Replaying the exact same callback URL fails (single use state).
        let replay = kit.get(&cb_path, &[("Host", "fsa.test"), ("Cookie", &binding_cookie)]).await;
        assert_eq!(replay.status, StatusCode::BAD_REQUEST);
    }
}

#[tokio::test]
async fn e2e_0146_021_browser_sso_rejects_bad_cookie_and_expired_state_and_exempts_require_mfa() {
    let idp = FakeIdp::start().await;
    idp.register_client(
        FakeClient::public(WEB_CLIENT_ID)
            .with_redirect_uris(vec!["https://fsa.test/auth/oidc/callback".into()]),
    )
    .await;
    let kit = stand_with_idp(&idp, |c| {
        c.auth.oidc.client_secret = Secret::default();
        c.auth.require_mfa = true;
    })
    .await;

    // Missing binding cookie -> 400 with link to /login?local=1 (no redirect loop).
    let start = kit.get("/auth/oidc/start", &[("Host", "fsa.test")]).await;
    let q = query_map(&start.location());
    let bad_cb = kit
        .get(
            &format!("/auth/oidc/callback?code=fake&state={}", q["state"]),
            &[("Host", "fsa.test")],
        )
        .await;
    assert_eq!(bad_cb.status, StatusCode::BAD_REQUEST);
    assert!(bad_cb.body.contains("href=\"/login?local=1\""), "{}", bad_cb.body);
    assert!(!bad_cb.body.contains("href=\"/login\""), "{}", bad_cb.body);

    // State expired (>600s) -> 400.
    let start2 = kit.get("/auth/oidc/start", &[("Host", "fsa.test")]).await;
    let q2 = query_map(&start2.location());
    let c2 = start2.cookie_pair(STATE_COOKIE).unwrap();
    kit.state.identity.local().advance(601);
    let exp_cb = kit
        .get(
            &format!("/auth/oidc/callback?code=fake&state={}", q2["state"]),
            &[("Host", "fsa.test"), ("Cookie", &c2)],
        )
        .await;
    assert_eq!(exp_cb.status, StatusCode::BAD_REQUEST);

    // Valid SSO login bypasses auth.require_mfa when user has no local MFA enrolled.
    let start3 = kit.get("/auth/oidc/start", &[("Host", "fsa.test")]).await;
    let loc3 = start3.location();
    let c3 = start3.cookie_pair(STATE_COOKIE).unwrap();
    let http =
        reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let cb_loc = http
        .get(&loc3)
        .send()
        .await
        .unwrap()
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let cb_url = url::Url::parse(&cb_loc).unwrap();
    let cb3 = kit
        .get(
            &format!("{}?{}", cb_url.path(), cb_url.query().unwrap()),
            &[("Host", "fsa.test"), ("Cookie", &c3)],
        )
        .await;
    assert_eq!(cb3.status, StatusCode::SEE_OTHER);
    let sess = cb3.cookie_pair(COOKIE).unwrap();
    let roots = kit.get("/api/fs/roots", &[("Host", "fsa.test"), ("Cookie", &sess)]).await;
    assert_eq!(roots.status, StatusCode::OK);
}

#[tokio::test]
async fn e2e_0146_022_login_seamless_sso_redirect_and_local_break_glass() {
    let idp = FakeIdp::start().await;
    idp.register_client(
        FakeClient::public(WEB_CLIENT_ID)
            .with_redirect_uris(vec!["https://fsa.test/auth/oidc/callback".into()]),
    )
    .await;

    // 1. OIDC disabled: GET /login renders local form without SSO button (unchanged).
    let disabled = Kit::with_config(&[], |_| {}).await;
    let r_off = disabled.get("/login", &[HOST]).await;
    assert_eq!(r_off.status, StatusCode::OK);
    assert!(r_off.body.contains("action=\"/login\""), "{}", r_off.body);
    assert!(r_off.body.contains("name=\"email\""), "{}", r_off.body);
    assert!(r_off.body.contains("name=\"password\""), "{}", r_off.body);
    assert!(!r_off.body.contains("Sign in with SSO"), "{}", r_off.body);

    // 2. OIDC enabled: GET /login redirects straight to /auth/oidc/start.
    let kit = stand_with_idp(&idp, |c| {
        c.auth.oidc.client_secret = Secret::default();
    })
    .await;

    let bare = kit.get("/login", &[("Host", "fsa.test")]).await;
    assert_eq!(bare.status, StatusCode::SEE_OTHER);
    assert_eq!(bare.location(), "/auth/oidc/start");
    assert_eq!(bare.header("cache-control"), "no-store");

    // Preserves safe ?next=/app/settings across /login -> /auth/oidc/start -> callback.
    let with_next = kit.get("/login?next=/app/settings", &[("Host", "fsa.test")]).await;
    assert_eq!(with_next.status, StatusCode::SEE_OTHER);
    assert_eq!(with_next.location(), "/auth/oidc/start?next=%2Fapp%2Fsettings");

    let start = kit.get(&with_next.location(), &[("Host", "fsa.test")]).await;
    assert_eq!(start.status, StatusCode::SEE_OTHER);
    let binding = start.cookie_pair(STATE_COOKIE).unwrap();
    let http =
        reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let cb_loc = http
        .get(start.location())
        .send()
        .await
        .unwrap()
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let cb_url = url::Url::parse(&cb_loc).unwrap();
    let cb = kit
        .get(
            &format!("{}?{}", cb_url.path(), cb_url.query().unwrap()),
            &[("Host", "fsa.test"), ("Cookie", &binding)],
        )
        .await;
    assert_eq!(cb.status, StatusCode::SEE_OTHER);
    assert_eq!(cb.location(), "/app/settings");
    let sess = cb.cookie_pair(COOKIE).unwrap();

    // Already signed in: GET /login still redirects to /app/home.
    let signed = kit.get("/login", &[("Host", "fsa.test"), ("Cookie", &sess)]).await;
    assert_eq!(signed.status, StatusCode::SEE_OTHER);
    assert_eq!(signed.location(), "/app/home");

    // Unsafe ?next= is stripped before redirecting to /auth/oidc/start.
    for evil in ["https://evil.example", "//evil.example", "/\\evil.example"] {
        let enc: String = url::form_urlencoded::byte_serialize(evil.as_bytes()).collect();
        let r = kit.get(&format!("/login?next={enc}"), &[("Host", "fsa.test")]).await;
        assert_eq!(r.status, StatusCode::SEE_OTHER);
        assert_eq!(r.location(), "/auth/oidc/start", "{evil}");
    }

    // local=0 still redirects; local=1 and local=true render the local form + SSO button.
    let not_local = kit.get("/login?local=0", &[("Host", "fsa.test")]).await;
    assert_eq!(not_local.status, StatusCode::SEE_OTHER);
    assert_eq!(not_local.location(), "/auth/oidc/start");

    for flag in ["local=1", "local=true"] {
        let r =
            kit.get(&format!("/login?{flag}&next=/app/settings"), &[("Host", "fsa.test")]).await;
        assert_eq!(r.status, StatusCode::OK, "{flag}");
        assert!(r.body.contains("action=\"/login\""), "{flag}: {}", r.body);
        assert!(r.body.contains("name=\"email\""), "{flag}: {}", r.body);
        assert!(r.body.contains("name=\"password\""), "{flag}: {}", r.body);
        assert!(r.body.contains("Sign in with SSO"), "{flag}: {}", r.body);
        assert!(r.body.contains("/auth/oidc/start?next=%2Fapp%2Fsettings"), "{flag}: {}", r.body);
    }

    // SSO refusal page links to /login?local=1 so it never loops back to /auth/oidc/start.
    let refused =
        kit.get("/auth/oidc/callback?state=unknown&code=x", &[("Host", "fsa.test")]).await;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST);
    assert!(refused.body.contains("href=\"/login?local=1\""), "{}", refused.body);
    assert!(!refused.body.contains("href=\"/login\""), "{}", refused.body);
}

// ── 5. POST /api/access-tokens with OIDC Bearer Token ────────────────────────

#[tokio::test]
async fn e2e_0146_030_mint_pat_with_oidc_bearer_and_extra_audience() {
    let idp = FakeIdp::start().await;
    let kit = stand_with_idp(&idp, |c| {
        c.auth.oidc.extra_audiences = vec!["fsa-android".into()];
    })
    .await;

    // Mobile client OIDC bearer token (extra_audiences) mints a PAT.
    let mobile_tok = mint_user_access_token(
        &idp,
        SigningAlg::EdDsa,
        "mobile@example.com",
        "fsa-android",
        "openid email",
        300,
        Some(true),
    )
    .await;
    let r = kit
        .call(
            Method::POST,
            "/api/access-tokens",
            &[
                ("Host", "fsa.test"),
                ("Content-Type", "application/json"),
                ("Authorization", &format!("Bearer {mobile_tok}")),
            ],
            r#"{"name":"android-phone","days":30}"#,
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let minted: Value = serde_json::from_str(&r.body).unwrap();
    let pat = minted["token"].as_str().unwrap();
    assert!(pat.starts_with("fsa_pat_"), "{pat}");

    // Minted PAT works on /api/fs/roots, but cannot mint another PAT (403).
    let roots = kit
        .get("/api/fs/roots", &[("Host", "fsa.test"), ("Authorization", &format!("Bearer {pat}"))])
        .await;
    assert_eq!(roots.status, StatusCode::OK);

    let pat_repro = kit
        .call(
            Method::POST,
            "/api/access-tokens",
            &[
                ("Host", "fsa.test"),
                ("Content-Type", "application/json"),
                ("Authorization", &format!("Bearer {pat}")),
            ],
            r#"{"name":"second"}"#,
        )
        .await;
    assert_eq!(pat_repro.status, StatusCode::FORBIDDEN);
}

// ── 6. Outbound client_credentials for DocoClient & search::embedding ────────

#[tokio::test]
async fn e2e_0146_040_doco_client_credentials_caches_retries_401_and_never_leaks() {
    let idp = FakeIdp::start().await;
    let doco_client_id = "fsa-doco-client";
    let doco_client_secret = "super-secret-doco-cred";
    let doco_resource = "https://doco.internal.test";
    let doco_scope = "doco:convert";

    idp.register_client(
        FakeClient::confidential(doco_client_id, doco_client_secret)
            .with_allowed_resources(vec![doco_resource.into()])
            .with_allowed_scopes(vec![doco_scope.into()]),
    )
    .await;

    // Build a real JwtVerifier in the fake doco server so we verify real EdDSA tokens!
    let transport = Arc::new(crate::accounts::oidc::transport::FsaHttpTransport::new().unwrap());
    let meta = OidcMetadata::discover(transport.as_ref(), idp.issuer()).await.unwrap();
    let jwks = JwksCache::new(Arc::clone(&transport), meta.jwks_uri);
    let verifier = Arc::new(JwtVerifier::new(
        JwtVerifierConfig::new(meta.issuer, doco_resource)
            .with_required_scopes(vec![doco_scope.into()]),
        jwks,
    ));

    #[derive(Clone)]
    struct FakeDocoState {
        verifier: Arc<JwtVerifier<crate::accounts::oidc::transport::FsaHttpTransport>>,
        fail_next_401: Arc<AtomicUsize>,
        return_500_echo: Arc<AtomicUsize>,
    }

    let doco_state = FakeDocoState {
        verifier,
        fail_next_401: Arc::new(AtomicUsize::new(0)),
        return_500_echo: Arc::new(AtomicUsize::new(0)),
    };

    async fn check_bearer(
        st: &FakeDocoState,
        headers: &HeaderMap,
    ) -> Result<String, (StatusCode, String)> {
        let Some(raw) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) else {
            return Err((StatusCode::UNAUTHORIZED, "missing authorization".into()));
        };
        let Some(tok) = raw.strip_prefix("Bearer ") else {
            return Err((StatusCode::UNAUTHORIZED, "not bearer".into()));
        };
        if st.fail_next_401.load(Ordering::SeqCst) > 0 {
            st.fail_next_401.fetch_sub(1, Ordering::SeqCst);
            return Err((StatusCode::UNAUTHORIZED, "token rejected once".into()));
        }
        if st.return_500_echo.load(Ordering::SeqCst) > 0 {
            st.return_500_echo.fetch_sub(1, Ordering::SeqCst);
            return Err((StatusCode::INTERNAL_SERVER_ERROR, format!("echoed={tok}")));
        }
        let verified = st
            .verifier
            .verify(tok)
            .await
            .map_err(|e| (StatusCode::UNAUTHORIZED, format!("bad jwt: {e}")))?;
        assert_eq!(verified.sub(), "fsa-doco-client");
        Ok(tok.to_string())
    }

    let doco_app = Router::new()
        .route(
            "/api/v1/jobs",
            post({
                let st = doco_state.clone();
                move |headers: HeaderMap| {
                    let st = st.clone();
                    async move {
                        if let Err((code, msg)) = check_bearer(&st, &headers).await {
                            return (code, msg);
                        }
                        (
                            StatusCode::ACCEPTED,
                            json!({"id": "job-1", "state": "Completed"}).to_string(),
                        )
                    }
                }
            }),
        )
        .route(
            "/api/v1/jobs/{id}",
            get({
                let st = doco_state.clone();
                move |headers: HeaderMap| {
                    let st = st.clone();
                    async move {
                        if let Err((code, msg)) = check_bearer(&st, &headers).await {
                            return (code, msg);
                        }
                        (StatusCode::OK, json!({"id": "job-1", "state": "Completed"}).to_string())
                    }
                }
            }),
        )
        .route(
            "/api/v1/jobs/{id}/result",
            get({
                let st = doco_state.clone();
                move |headers: HeaderMap| {
                    let st = st.clone();
                    async move {
                        if let Err((code, msg)) = check_bearer(&st, &headers).await {
                            return (code, msg);
                        }
                        (
                            StatusCode::OK,
                            json!({"document_md": "# Converted via OAuth2", "files": []})
                                .to_string(),
                        )
                    }
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, doco_app).await;
    });

    // Register doco converter through Registry (encrypting client_secret under master key).
    let kit = Kit::with_config(&[], |_| {}).await;
    kit.state.admin.set_master_key(Some([7u8; 32]));
    let reg = Registry::of(kit.state.admin.as_ref(), 1536).unwrap();

    // Validation: non-doco converter refuses oauth_token_url.
    let err = reg
        .create_converter(
            "admin@test",
            ConverterInput {
                name: Some(json!("bad-http")),
                form: Some(json!(FORM_HTTP)),
                url: Some(json!("http://127.0.0.1:9999")),
                oauth_token_url: Some(json!(idp.token_endpoint())),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(err.message.contains("oauth_token_url is not valid for a http converter"), "{err}");

    let err = reg
        .create_converter(
            "admin@test",
            ConverterInput {
                name: Some(json!("bad-prog")),
                form: Some(json!(FORM_PROGRAM)),
                command: Some(json!(["tool", "{document}"])),
                oauth_token_url: Some(json!(idp.token_endpoint())),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(err.message.contains("oauth_token_url is not valid for a program converter"), "{err}");

    // Register valid doco converter with OAuth2 client_credentials.
    let conv = reg
        .create_converter(
            "admin@test",
            ConverterInput {
                name: Some(json!("doco-oauth")),
                form: Some(json!(FORM_DOCO)),
                url: Some(json!(format!("http://{addr}/api/v1"))),
                secret: Some(json!(doco_client_secret)),
                oauth_token_url: Some(json!(idp.token_endpoint())),
                oauth_client_id: Some(json!(doco_client_id)),
                oauth_scope: Some(json!(doco_scope)),
                oauth_resource: Some(json!(doco_resource)),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(conv.has_secret);
    assert_eq!(conv.oauth_token_url.as_deref(), Some(idp.token_endpoint().as_str()));
    assert_eq!(conv.oauth_client_id.as_deref(), Some(doco_client_id));
    let conv_json = serde_json::to_string(&conv).unwrap();
    assert!(!conv_json.contains(doco_client_secret));

    let (loaded, secret) = crate::settings::converters::converter_with_secret(
        kit.state.admin.as_ref(),
        &conv.converter_id,
    )
    .await
    .unwrap()
    .unwrap();
    let client = crate::docs::resolve::doco_client(&loaded, secret.as_ref()).unwrap();

    idp.clear_requests().await;
    let enq = client.enqueue(b"%PDF-1.4 test", "test.pdf", None).await.unwrap();
    assert_eq!(enq.report().id, "job-1");
    let st = client.status("job-1").await.unwrap();
    assert_eq!(st.id, "job-1");
    let res = client.result("job-1").await.unwrap();
    assert_eq!(res.markdown, "# Converted via OAuth2");

    // 3 doco calls shared 1 cached token from FakeIdp!
    let token_calls =
        || async { idp.requests().await.into_iter().filter(|r| r.path == "/token").count() };
    assert_eq!(token_calls().await, 1, "expected 1 cached /token fetch across 3 calls");

    // Force a single HTTP 401 -> DocoClient calls force_refresh and retries once!
    doco_state.fail_next_401.store(1, Ordering::SeqCst);
    let st2 = client.status("job-1").await.unwrap();
    assert_eq!(st2.id, "job-1");
    assert_eq!(token_calls().await, 2, "expected force_refresh on 401");

    // Zero token/secret leak when server echoes token in 500 body.
    doco_state.return_500_echo.store(1, Ordering::SeqCst);
    let err = client.status("job-1").await.unwrap_err().to_string();
    assert!(err.contains("[redacted]"), "expected redaction in error: {err}");
    assert!(!err.contains("eyJ"), "JWT leaked into error: {err}");
    assert!(!err.contains(doco_client_secret), "client_secret leaked: {err}");

    handle.abort();
}

#[tokio::test]
async fn e2e_0146_041_embedding_provider_client_credentials_caches_and_retries_401() {
    let idp = FakeIdp::start().await;
    let emb_client_id = "fsa-embed-client";
    let emb_client_secret = "super-secret-embed-cred";
    let emb_resource = "https://inference.internal.test";
    let emb_scope = "inference:embed";

    idp.register_client(
        FakeClient::confidential(emb_client_id, emb_client_secret)
            .with_allowed_resources(vec![emb_resource.into()])
            .with_allowed_scopes(vec![emb_scope.into()]),
    )
    .await;

    let transport = Arc::new(crate::accounts::oidc::transport::FsaHttpTransport::new().unwrap());
    let meta = OidcMetadata::discover(transport.as_ref(), idp.issuer()).await.unwrap();
    let jwks = JwksCache::new(Arc::clone(&transport), meta.jwks_uri);
    let verifier = Arc::new(JwtVerifier::new(
        JwtVerifierConfig::new(meta.issuer, emb_resource)
            .with_required_scopes(vec![emb_scope.into()]),
        jwks,
    ));
    let fail_next_401 = Arc::new(AtomicUsize::new(0));

    let emb_app = Router::new().route(
        "/v1/embeddings",
        post({
            let verifier = Arc::clone(&verifier);
            let fail_next_401 = Arc::clone(&fail_next_401);
            move |headers: HeaderMap| {
                let verifier = Arc::clone(&verifier);
                let fail_next_401 = Arc::clone(&fail_next_401);
                async move {
                    let Some(tok) = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.strip_prefix("Bearer "))
                    else {
                        return (StatusCode::UNAUTHORIZED, "missing bearer".into());
                    };
                    if fail_next_401.load(Ordering::SeqCst) > 0 {
                        fail_next_401.fetch_sub(1, Ordering::SeqCst);
                        return (StatusCode::UNAUTHORIZED, "stale token".into());
                    }
                    if verifier.verify(tok).await.is_err() {
                        return (StatusCode::UNAUTHORIZED, "bad jwt".into());
                    }
                    (
                        StatusCode::OK,
                        json!({"data": [{"embedding": [0.25, 0.75, 0.5, 0.1], "index": 0}]})
                            .to_string(),
                    )
                }
            }
        }),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, emb_app).await;
    });

    let kit = Kit::with_config(&[], |_| {}).await;
    kit.state.admin.set_master_key(Some([9u8; 32]));
    let reg = Registry::of(kit.state.admin.as_ref(), 4).unwrap();

    // Validation: oauth_token_url without oauth_client_id refused.
    let err = reg
        .create_provider(
            "admin@test",
            ProviderInput {
                name: "bad-prov".into(),
                endpoint: format!("http://{addr}/v1"),
                auth_scheme: "bearer".into(),
                secret: SecretText::new(emb_client_secret),
                oauth_token_url: Some(idp.token_endpoint()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(
        err.message.contains("oauth_token_url and oauth_client_id must be set together"),
        "{err}"
    );

    let prov = reg
        .create_provider(
            "admin@test",
            ProviderInput {
                name: "inference-oauth".into(),
                endpoint: format!("http://{addr}/v1"),
                auth_scheme: "bearer".into(),
                secret: SecretText::new(emb_client_secret),
                oauth_token_url: Some(idp.token_endpoint()),
                oauth_client_id: Some(emb_client_id.into()),
                oauth_scope: Some(emb_scope.into()),
                oauth_resource: Some(emb_resource.into()),
            },
        )
        .await
        .unwrap();
    assert!(prov.has_secret);
    assert_eq!(prov.oauth_client_id.as_deref(), Some(emb_client_id));
    let prov_json = serde_json::to_string(&prov).unwrap();
    assert!(!prov_json.contains(emb_client_secret));

    // Register model (dimension measured automatically via OAuth2 client_credentials!) and set as default.
    idp.clear_requests().await;
    let model = reg
        .create_model(
            "admin@test",
            ModelInput {
                provider_id: prov.provider_id.clone(),
                name: "embed-v1".into(),
                kind: "text_embedding".into(),
                dimension: None,
                max_input_tokens: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(model.dimension, Some(4));
    reg.set_default_model("admin@test", "text_embedding", &model.model_id).await.unwrap();

    // Resolve through RegistryTargets and call search::embedding::embed twice -> still 1 cached /token call!
    use crate::search::embedding::EmbedTargets;
    let targets = crate::settings::RegistryTargets {
        admin: kit.state.admin.clone(),
        fallback: crate::config::EmbeddingConfig::default(),
    };
    let http = reqwest::Client::new();
    let t1 = targets.target().await.unwrap();
    let v1 = crate::search::embedding::embed(&http, &t1, "hello").await.unwrap();
    assert_eq!(v1, vec![0.25, 0.75, 0.5, 0.1]);
    let t2 = targets.target().await.unwrap();
    let v2 = crate::search::embedding::embed(&http, &t2, "world").await.unwrap();
    assert_eq!(v2, vec![0.25, 0.75, 0.5, 0.1]);

    let token_calls =
        || async { idp.requests().await.into_iter().filter(|r| r.path == "/token").count() };
    assert_eq!(token_calls().await, 1, "expected 1 cached /token fetch across measure + 2 embeds");

    // Simulate HTTP 401 -> embed() refreshes token once and succeeds!
    fail_next_401.store(1, Ordering::SeqCst);
    let v3 = crate::search::embedding::embed(&http, &t2, "after-401").await.unwrap();
    assert_eq!(v3, vec![0.25, 0.75, 0.5, 0.1]);
    assert_eq!(token_calls().await, 2, "expected force_refresh on 401");

    handle.abort();
}
