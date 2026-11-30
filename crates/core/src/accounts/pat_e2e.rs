//! Unit and integration tests for personal access tokens (SPEC-0122 US-0375).

use super::LocalAuth;
use super::engine::Accounts;
use super::pat::{
    self, DEFAULT_DAYS, MAX_DAYS, PatOutcome, generate, hash_token, is_pat, new_salt, parse_prefix,
    resolve_expiry, validate_name, verify_hash,
};
use super::store::AccountStore;
use crate::storage::admin::RelationalAdminStore;
use crate::storage::rel::sqlite::SqliteRelationalDb;
use crate::storage::traits::AdminBackend;
use std::sync::Arc;

async fn stand(key: Option<[u8; 32]>) -> (Accounts, Arc<LocalAuth>) {
    let db: Arc<dyn crate::storage::rel::RelationalDb> =
        Arc::new(SqliteRelationalDb::open_in_memory().unwrap());
    let admin = RelationalAdminStore::new(db.clone());
    admin.connect().await.unwrap();
    let local = Arc::new(LocalAuth::default());
    let store = AccountStore::new(db).with_key(key);
    (Accounts::new(store, local.clone(), true), local)
}

#[test]
fn e2e_0122_ut001_format_entropy_and_prefix() {
    let (t1, p1) = generate();
    let (t2, p2) = generate();
    assert_ne!(t1, t2);
    assert_ne!(p1, p2);
    assert!(is_pat(&t1));
    assert!(!is_pat("eyJhbGciOiJSUzI1NiJ9.a.b"));
    assert_eq!(parse_prefix(&t1).as_deref(), Some(p1.as_str()));
    assert!(p1.starts_with(pat::TOKEN_PREFIX));
    assert_eq!(p1.len(), pat::TOKEN_PREFIX.len() + 8);
    let secret = t1.strip_prefix(&format!("{p1}_")).expect("prefix plus underscore");
    assert_eq!(secret.len(), 43, "32 random bytes as unpadded URL safe base64");
    assert!(parse_prefix("fsa_pat_short_abc").is_none());
    assert!(parse_prefix("fsa_pat_ZZZZZZZZ_abc").is_none());
}

#[test]
fn e2e_0122_ut002_keyed_hash_and_redacted_debug() {
    let (raw, prefix) = generate();
    let salt = new_salt();
    let key = [42u8; 32];
    let other_key = [99u8; 32];

    let h_keyed = hash_token(&raw, &salt, Some(&key));
    assert!(h_keyed.starts_with("k1:"));
    assert!(!h_keyed.contains(&raw));
    assert!(verify_hash(&raw, &salt, &h_keyed, Some(&key)));
    assert!(!verify_hash(&raw, &salt, &h_keyed, Some(&other_key)));
    assert!(!verify_hash(&raw, &salt, &h_keyed, None));
    assert!(!verify_hash(&format!("{raw}x"), &salt, &h_keyed, Some(&key)));

    let h_salted = hash_token(&raw, &salt, None);
    assert!(h_salted.starts_with("s1:"));
    assert!(verify_hash(&raw, &salt, &h_salted, None));
    assert!(!verify_hash("wrong", &salt, &h_salted, None));

    let created = pat::CreatedPat {
        view: pat::PatView {
            token_id: "id1".into(),
            owner_email: "a@x.io".into(),
            name: "ci".into(),
            prefix,
            created_at: 1,
            expires_at: 2,
            last_used_at: None,
            revoked_at: None,
        },
        token: raw.clone(),
    };
    let dbg = format!("{created:?}");
    assert!(!dbg.contains(&raw), "Debug must redact the raw token");
    assert!(dbg.contains("REDACTED"));
}

#[test]
fn e2e_0122_ut003_name_and_expiry_validation() {
    assert!(validate_name("").is_err());
    assert!(validate_name("   ").is_err());
    assert!(validate_name(&"a".repeat(101)).is_err());
    assert!(validate_name("bad\nname").is_err());
    assert_eq!(validate_name("  deploy bot  ").unwrap(), "deploy bot");

    let now = 1_700_000_000;
    assert_eq!(resolve_expiry(None, None, now).unwrap(), now + DEFAULT_DAYS * 86_400);
    assert_eq!(resolve_expiry(Some(30), None, now).unwrap(), now + 30 * 86_400);
    assert_eq!(resolve_expiry(Some(MAX_DAYS), None, now).unwrap(), now + MAX_DAYS * 86_400);
    assert!(resolve_expiry(Some(0), None, now).is_err());
    assert!(resolve_expiry(Some(MAX_DAYS + 1), None, now).is_err());
    assert!(resolve_expiry(None, Some(now), now).is_err());
    assert!(resolve_expiry(None, Some(now - 10), now).is_err());
    assert!(resolve_expiry(None, Some(now + MAX_DAYS * 86_400 + 1), now).is_err());
    assert_eq!(resolve_expiry(None, Some(now + 3600), now).unwrap(), now + 3600);
}

#[tokio::test]
async fn e2e_0122_it001_lifecycle_create_verify_revoke_and_expiry() {
    let (acc, local) = stand(Some([7u8; 32])).await;
    acc.create_user("alice@x.io", false).await.unwrap();

    let created = acc.create_pat("Alice@X.io", "laptop", Some(30), None).await.unwrap();
    assert_eq!(created.view.owner_email, "alice@x.io");
    assert!(created.view.last_used_at.is_none());
    assert!(created.view.revoked_at.is_none());

    // Duplicate active name refused for same owner.
    assert!(acc.create_pat("alice@x.io", "laptop", Some(30), None).await.is_err());

    // Verify succeeds and sets last_used_at.
    assert_eq!(
        acc.verify_pat(&created.token, "10.0.0.1").await.unwrap(),
        PatOutcome::Ok("alice@x.io".into())
    );
    let listed = acc.list_pats(Some("alice@x.io")).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert!(listed[0].last_used_at.is_some());

    // Revoke takes effect immediately and is idempotent.
    let rev = acc.revoke_pat(&created.view.token_id, Some("alice@x.io")).await.unwrap();
    assert!(rev.revoked_at.is_some());
    let rev2 = acc.revoke_pat(&created.view.token_id, Some("alice@x.io")).await.unwrap();
    assert_eq!(rev.revoked_at, rev2.revoked_at);
    assert_eq!(acc.verify_pat(&created.token, "10.0.0.1").await.unwrap(), PatOutcome::Invalid);

    // Same name can be reused after revocation; expiry is enforced.
    let created2 = acc.create_pat("alice@x.io", "laptop", Some(1), None).await.unwrap();
    local.advance(86_401);
    assert_eq!(acc.verify_pat(&created2.token, "10.0.0.2").await.unwrap(), PatOutcome::Invalid);
}

#[tokio::test]
async fn e2e_0122_it002_disabled_account_and_address_lock_anti_spray() {
    let (acc, _) = stand(Some([7u8; 32])).await;
    acc.create_user("bob@x.io", false).await.unwrap();
    let created = acc.create_pat("bob@x.io", "script", Some(30), None).await.unwrap();

    // Disabling the user kills the token immediately.
    acc.set_disabled("bob@x.io", true).await.unwrap();
    assert_eq!(acc.verify_pat(&created.token, "10.0.0.5").await.unwrap(), PatOutcome::Invalid);
    acc.set_disabled("bob@x.io", false).await.unwrap();
    assert_eq!(
        acc.verify_pat(&created.token, "10.0.0.6").await.unwrap(),
        PatOutcome::Ok("bob@x.io".into())
    );

    // Anti spray: 3 invalid tokens, then 1 valid token, then 2 invalid tokens -> address locked.
    for _ in 0..3 {
        assert_eq!(
            acc.verify_pat("fsa_pat_deadbeef_notarealkey", "10.0.0.9").await.unwrap(),
            PatOutcome::Invalid
        );
    }
    assert_eq!(
        acc.verify_pat(&created.token, "10.0.0.9").await.unwrap(),
        PatOutcome::Ok("bob@x.io".into())
    );
    for _ in 0..2 {
        assert_eq!(
            acc.verify_pat("fsa_pat_deadbeef_notarealkey", "10.0.0.9").await.unwrap(),
            PatOutcome::Invalid
        );
    }
    assert!(matches!(
        acc.verify_pat(&created.token, "10.0.0.9").await.unwrap(),
        PatOutcome::Locked(_)
    ));
}

#[tokio::test]
async fn e2e_0122_it003_owner_isolation_and_admin_revoke() {
    let (acc, _) = stand(Some([7u8; 32])).await;
    acc.create_user("a@x.io", false).await.unwrap();
    acc.create_user("b@x.io", false).await.unwrap();
    let t = acc.create_pat("a@x.io", "t1", Some(30), None).await.unwrap();

    // Another non admin cannot revoke a@x.io's token.
    assert!(acc.revoke_pat(&t.view.token_id, Some("b@x.io")).await.is_err());
    // Admin (owner_restriction = None) lists and revokes it.
    let all = acc.list_pats(None).await.unwrap();
    assert_eq!(all.len(), 1);
    let rev = acc.revoke_pat(&t.view.token_id, None).await.unwrap();
    assert!(rev.revoked_at.is_some());
}

const INIT_MCP: &str = r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"0.1"}}}"#;
const MCP_HEADERS: [(&str, &str); 3] = [
    ("Content-Type", "application/json"),
    ("Accept", "application/json, text/event-stream"),
    ("Host", "localhost"),
];

#[tokio::test]
async fn e2e_0122_e2e001_pat_on_api_fs_mcp_and_git_bearer_basic() {
    use super::testkit::Kit;
    use axum::http::{Method, StatusCode};
    use base64::Engine;

    let kit = Kit::with_config(&["root@x.io"], |c| c.git.enabled = true).await;
    kit.state.admin.set_master_key(Some([9u8; 32]));
    let acc = Accounts::for_state(&kit.state).unwrap();
    acc.create_user("ann@x.io", false).await.unwrap();
    acc.create_user("bob@x.io", false).await.unwrap();
    kit.state.admin.create_project("pa", "ann@x.io").await.unwrap();
    kit.state.admin.create_project("pb", "bob@x.io").await.unwrap();

    // Initialize git repo for pa and pb so /git/{mount_id}/info/refs answers 200 for members.
    let ctx_a = crate::tools::registry_support::ToolCtx {
        state: kit.state.clone(),
        person: "ann@x.io".into(),
    };
    crate::tools::git::tool_init(
        ctx_a,
        crate::mcp::server::MountOnlyArgs { mount_id: "pa".into() },
        None,
    )
    .await
    .unwrap();
    let ctx_b = crate::tools::registry_support::ToolCtx {
        state: kit.state.clone(),
        person: "bob@x.io".into(),
    };
    crate::tools::git::tool_init(
        ctx_b,
        crate::mcp::server::MountOnlyArgs { mount_id: "pb".into() },
        None,
    )
    .await
    .unwrap();

    let pat = acc.create_pat("ann@x.io", "cli", Some(30), None).await.unwrap();
    let bearer = format!("Bearer {}", pat.token);
    let basic = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("ann@x.io:{}", pat.token))
    );

    // /api/fs/roots via Bearer PAT.
    let roots = kit.get("/api/fs/roots", &[("Authorization", &bearer)]).await;
    assert_eq!(roots.status, StatusCode::OK, "{}", roots.body);
    assert!(roots.body.contains("pa") && !roots.body.contains("pb"), "{}", roots.body);

    // /mcp initialize via Bearer PAT.
    let mut mcp_h = MCP_HEADERS.to_vec();
    mcp_h.push(("Authorization", &bearer));
    let mcp = kit.call(Method::POST, "/mcp", &mcp_h, INIT_MCP).await;
    assert_eq!(mcp.status, StatusCode::OK, "{}", mcp.body);

    // /git/pa via Bearer PAT and via Basic auth password = PAT.
    let git_b =
        kit.get("/git/pa/info/refs?service=git-upload-pack", &[("Authorization", &bearer)]).await;
    assert_eq!(git_b.status, StatusCode::OK, "{}", git_b.body);
    let git_basic =
        kit.get("/git/pa/info/refs?service=git-upload-pack", &[("Authorization", &basic)]).await;
    assert_eq!(git_basic.status, StatusCode::OK, "{}", git_basic.body);
    // Non member project refused with 403.
    let git_pb =
        kit.get("/git/pb/info/refs?service=git-upload-pack", &[("Authorization", &basic)]).await;
    assert_eq!(git_pb.status, StatusCode::FORBIDDEN, "{}", git_pb.body);

    // Revoke kills access immediately on every door.
    acc.revoke_pat(&pat.view.token_id, Some("ann@x.io")).await.unwrap();
    assert_eq!(
        kit.get("/api/fs/roots", &[("Authorization", &bearer)]).await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        kit.call(Method::POST, "/mcp", &mcp_h, INIT_MCP).await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        kit.get("/git/pa/info/refs?service=git-upload-pack", &[("Authorization", &basic)])
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn e2e_0122_e2e002_jwt_preserved_no_cookie_fallback_and_lockout() {
    use super::testkit::Kit;
    use axum::http::StatusCode;

    let kit = Kit::new(&["root@x.io"], None).await;
    kit.state.admin.set_master_key(Some([9u8; 32]));
    let ann_cookie = Kit::cookie(&kit.signed_in("ann@x.io", false).await);
    kit.state.admin.create_project("pa", "ann@x.io").await.unwrap();
    kit.state.admin.create_project("pb", "bob@x.io").await.unwrap();

    // External RS256 JWT keeps working unchanged.
    let bob_jwt = format!("Bearer {}", kit.token("bob@x.io"));
    let r = kit.get("/api/fs/roots", &[("Authorization", &bob_jwt)]).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body.contains("pb") && !r.body.contains("pa"));

    // Invalid PAT with a valid session cookie must NOT fall back to the cookie.
    let bad = "Bearer fsa_pat_deadbeef_notvalid";
    let r = kit
        .get(
            "/api/fs/roots",
            &[("Cookie", &ann_cookie), ("Authorization", bad), ("X-Forwarded-For", "198.51.100.2")],
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    // Forged internal headers are stripped.
    let r = kit
        .get("/api/fs/roots", &[("x-fsa-local-person", "ann@x.io"), ("x-fsa-local-kind", "pat")])
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    // Five invalid PATs from the same address trigger 429 on the 6th.
    for _ in 0..5 {
        let r = kit
            .get("/api/fs/roots", &[("Authorization", bad), ("X-Forwarded-For", "198.51.100.7")])
            .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    }
    let locked = kit
        .get("/api/fs/roots", &[("Authorization", bad), ("X-Forwarded-For", "198.51.100.7")])
        .await;
    assert_eq!(locked.status, StatusCode::TOO_MANY_REQUESTS, "{}", locked.body);
}

#[tokio::test]
async fn e2e_0122_e2e003_disabled_user_and_mfa_interaction() {
    use super::testkit::Kit;
    use axum::http::StatusCode;

    let kit = Kit::new(&["root@x.io"], None).await;
    kit.state.admin.set_master_key(Some([9u8; 32]));
    let acc = Accounts::for_state(&kit.state).unwrap();
    acc.create_user("ann@x.io", false).await.unwrap();
    kit.state.admin.create_project("pa", "ann@x.io").await.unwrap();
    let pat = acc.create_pat("ann@x.io", "bot", Some(30), None).await.unwrap();
    let bearer = format!("Bearer {}", pat.token);

    assert_eq!(
        kit.get("/api/fs/roots", &[("Authorization", &bearer)]).await.status,
        StatusCode::OK
    );

    // Disabling user kills PAT immediately.
    acc.set_disabled("ann@x.io", true).await.unwrap();
    assert_eq!(
        kit.get("/api/fs/roots", &[("Authorization", &bearer)]).await.status,
        StatusCode::UNAUTHORIZED
    );
    acc.set_disabled("ann@x.io", false).await.unwrap();

    // When require_mfa is on, an enrolled user can still use their PAT on /api/fs.
    kit.state.identity.local().set_require_mfa(true);
    assert_eq!(
        kit.get("/api/fs/roots", &[("Authorization", &bearer)]).await.status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn e2e_0122_e2e004_screen_create_list_revoke_csrf_and_admin_view() {
    use super::testkit::{HTML, Kit};
    use axum::http::{Method, StatusCode};

    const FORM: (&str, &str) = ("Content-Type", "application/x-www-form-urlencoded");
    let kit = Kit::new(&["root@x.io"], None).await;
    kit.state.admin.set_master_key(Some([9u8; 32]));
    let ann = Kit::cookie(&kit.signed_in("ann@x.io", false).await);
    let bob = Kit::cookie(&kit.signed_in("bob@x.io", false).await);
    let adm = Kit::cookie(&kit.signed_in("adm@x.io", true).await);
    kit.state.admin.create_project("pa", "ann@x.io").await.unwrap();

    // Unauthenticated HTML redirects to /login.
    let unauth = kit.get("/app/access-tokens", &[HTML]).await;
    assert_eq!(unauth.status, StatusCode::SEE_OTHER);

    // Ann opens /app/access-tokens.
    let page = kit.get("/app/access-tokens", &[("Cookie", &ann), HTML]).await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    assert!(page.body.contains("/app/access-tokens"));
    assert!(!page.body.contains("All users' tokens"), "non admin must not see admin section");
    let csrf = page.field_last("csrf_token");
    assert!(!csrf.is_empty());

    // Missing CSRF is 403.
    let no_csrf = kit
        .call(
            Method::POST,
            "/app/access-tokens/create",
            &[("Cookie", &ann), FORM],
            "name=x&days=30",
        )
        .await;
    assert_eq!(no_csrf.status, StatusCode::FORBIDDEN);

    // Create with CSRF returns raw token once.
    let created = kit
        .call(
            Method::POST,
            "/app/access-tokens/create",
            &[("Cookie", &ann), FORM, HTML],
            &format!("name=agent-one&days=30&csrf_token={csrf}"),
        )
        .await;
    assert_eq!(created.status, StatusCode::OK, "{}", created.body);
    let raw_start = created.body.find("fsa_pat_").expect("token displayed once");
    let raw_token: String = created.body[raw_start..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    assert!(pat::parse_prefix(&raw_token).is_some(), "parsed: {raw_token}");

    // Subsequent GET does NOT show the raw token, only the prefix.
    let again = kit.get("/app/access-tokens", &[("Cookie", &ann), HTML]).await;
    assert_eq!(again.status, StatusCode::OK);
    assert!(again.body.contains("agent-one"));
    assert!(!again.body.contains(&raw_token), "raw token must never appear again");

    // Token works immediately on /api/fs/roots.
    let roots =
        kit.get("/api/fs/roots", &[("Authorization", &format!("Bearer {raw_token}"))]).await;
    assert_eq!(roots.status, StatusCode::OK);
    assert!(roots.body.contains("pa"));

    // Find token_id from list.
    let acc = Accounts::for_state(&kit.state).unwrap();
    let tid = acc.list_pats(Some("ann@x.io")).await.unwrap()[0].token_id.clone();

    // Bob cannot revoke Ann's token.
    let bob_page = kit.get("/app/access-tokens", &[("Cookie", &bob), HTML]).await;
    let bob_csrf = bob_page.field_last("csrf_token");
    let bob_rev = kit
        .call(
            Method::POST,
            "/app/access-tokens/revoke",
            &[("Cookie", &bob), FORM, HTML],
            &format!("token_id={tid}&csrf_token={bob_csrf}"),
        )
        .await;
    assert_eq!(bob_rev.status, StatusCode::FORBIDDEN);

    // Admin sees Ann's token and revokes it.
    let adm_page = kit.get("/app/access-tokens?scope=all", &[("Cookie", &adm), HTML]).await;
    assert_eq!(adm_page.status, StatusCode::OK, "{}", adm_page.body);
    assert!(adm_page.body.contains("agent-one"));
    let adm_csrf = adm_page.field_last("csrf_token");
    let adm_rev = kit
        .call(
            Method::POST,
            "/app/access-tokens/revoke",
            &[("Cookie", &adm), FORM, HTML],
            &format!("token_id={tid}&csrf_token={adm_csrf}"),
        )
        .await;
    assert!(adm_rev.status == StatusCode::OK || adm_rev.status == StatusCode::SEE_OTHER);

    // Revoked token now 401.
    let after =
        kit.get("/api/fs/roots", &[("Authorization", &format!("Bearer {raw_token}"))]).await;
    assert_eq!(after.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn e2e_0122_e2e005_admin_mcp_tools_list_and_revoke() {
    use super::testkit::Kit;

    let kit = Kit::new(&["root@x.io"], None).await;
    kit.state.admin.set_master_key(Some([9u8; 32]));
    let acc = Accounts::for_state(&kit.state).unwrap();
    acc.create_user("ann@x.io", false).await.unwrap();
    let pat = acc.create_pat("ann@x.io", "ci-bot", Some(90), None).await.unwrap();

    // Non admin refused.
    assert!(crate::tools::users::list_access_tokens(&kit.state, "ann@x.io", None).await.is_err());
    assert!(
        crate::tools::users::revoke_access_token(&kit.state, "ann@x.io", &pat.view.token_id)
            .await
            .is_err()
    );

    // Admin lists and never sees raw token or hash.
    let listed = crate::tools::users::list_access_tokens(&kit.state, "root@x.io", Some("ann@x.io"))
        .await
        .unwrap();
    let s = listed.to_string();
    assert!(s.contains("ci-bot"));
    assert!(!s.contains(&pat.token));
    assert!(!s.contains("token_hash"));

    // Admin revokes.
    let revoked =
        crate::tools::users::revoke_access_token(&kit.state, "root@x.io", &pat.view.token_id)
            .await
            .unwrap();
    assert!(revoked["revoked_at"].as_i64().is_some());
    assert_eq!(acc.verify_pat(&pat.token, "127.0.0.1").await.unwrap(), PatOutcome::Invalid);
}

#[tokio::test]
async fn e2e_0122_e2e006_mfa_required_blocks_access_tokens_screen_until_enrolled() {
    use super::testkit::{HTML, Kit};
    use axum::http::StatusCode;

    let kit = Kit::new(&["root@x.io"], None).await;
    let ann = Kit::cookie(&kit.signed_in("ann@x.io", false).await);
    kit.state.identity.local().set_require_mfa(true);

    let r = kit.get("/app/access-tokens", &[("Cookie", &ann), HTML]).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(r.location(), "/app/account");
}

#[tokio::test]
async fn e2e_0122_it004_migrate_copies_personal_access_tokens() {
    use crate::config::ServerConfig;
    let tmp = tempfile::tempdir().unwrap();
    let deployment = |name: &str| {
        let mut c = ServerConfig::default();
        c.infra.meta.dir = tmp.path().join(name).join("volumes").display().to_string();
        c.infra.blob.dir = tmp.path().join(name).join("blobs").display().to_string();
        c.infra.admin.path = tmp.path().join(name).join("admin.db").display().to_string();
        c
    };
    let (from, to) = (deployment("src"), deployment("dst"));
    let reg = crate::storage::RelationalRegistry::new();
    let src_db = crate::storage::open_admin_db(&from, &reg).await.unwrap();
    let src_admin = RelationalAdminStore::new(src_db.clone());
    src_admin.connect().await.unwrap();
    let key = Some([11u8; 32]);
    let local = Arc::new(LocalAuth::default());
    let src_acc = Accounts::new(AccountStore::new(src_db).with_key(key), local.clone(), true);
    src_acc.create_user("ann@x.io", false).await.unwrap();
    let created = src_acc.create_pat("ann@x.io", "migrated-key", Some(60), None).await.unwrap();

    let report = crate::migrate::migrate(&from, &to).await.unwrap();
    let pat_entry = report
        .tables
        .iter()
        .find(|t| t.table == "personal_access_token")
        .expect("personal_access_token must be migrated");
    assert_eq!(pat_entry.rows, 1);

    let dst_db = crate::storage::open_admin_db(&to, &reg).await.unwrap();
    let dst_acc = Accounts::new(AccountStore::new(dst_db).with_key(key), local, true);
    assert_eq!(
        dst_acc.verify_pat(&created.token, "127.0.0.1").await.unwrap(),
        PatOutcome::Ok("ann@x.io".into())
    );
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn e2e_0122_pg001_pat_lifecycle_on_postgres() {
    use crate::storage::rel::{PoolSettings, PostgresRelationalDb, Query, RelationalDb};
    let Some(dsn) = std::env::var("MCPFS_TEST_PG_DSN").ok().filter(|v| !v.trim().is_empty()) else {
        eprintln!("MCPFS_TEST_PG_DSN not set: skipping PostgreSQL PAT test");
        return;
    };
    let id = uuid::Uuid::new_v4().to_string().replace('-', "");
    let schema = format!("fsa_p122_{}", &id[..12]);
    let db = Arc::new(
        PostgresRelationalDb::connect(&dsn, &schema, PoolSettings::default()).await.unwrap(),
    );
    let admin = RelationalAdminStore::new(db.clone());
    admin.connect().await.unwrap();
    let local = Arc::new(LocalAuth::default());
    let acc = Accounts::new(AccountStore::new(db.clone()).with_key(Some([3u8; 32])), local, true);
    acc.create_user("pguser@x.io", false).await.unwrap();
    let pat = acc.create_pat("pguser@x.io", "pg-key", Some(30), None).await.unwrap();
    assert_eq!(
        acc.verify_pat(&pat.token, "10.0.0.1").await.unwrap(),
        PatOutcome::Ok("pguser@x.io".into())
    );
    acc.revoke_pat(&pat.view.token_id, Some("pguser@x.io")).await.unwrap();
    assert_eq!(acc.verify_pat(&pat.token, "10.0.0.1").await.unwrap(), PatOutcome::Invalid);
    let _ = db.execute(&Query::new(format!("DROP SCHEMA \"{schema}\" CASCADE"))).await;
}
