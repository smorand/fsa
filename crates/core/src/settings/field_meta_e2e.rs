//! Tests for SPEC-0125 (BL-0188): settings field metadata drift guard, form conversion, reset
//! and `(i)` helpers on `/app/settings`, `/app/models` and `/app/converters`.

use super::field_meta::{self, FIELDS, build_patch_from_form, collect_leaf_paths};
use super::server_settings::{SECTIONS, section_json};
use crate::config::ServerConfig;
use serde_json::json;
use std::collections::{BTreeSet, HashMap};

/// Exhaustive drift guard: every leaf key in `ServerConfig::default()` across all 14 sections
/// MUST exist in `field_meta::FIELDS` with a non empty `(i)` helper, and no stale keys exist.
#[test]
fn e2e_0125_ut001_every_config_leaf_has_metadata_and_helper() {
    let cfg = ServerConfig::default();
    for section in SECTIONS {
        let json_val = section_json(&cfg, section);
        let actual = collect_leaf_paths(section, &json_val);
        let declared: BTreeSet<String> =
            field_meta::for_section(section).into_iter().map(|f| f.path.to_string()).collect();
        let missing: Vec<_> = actual.difference(&declared).collect();
        let extra: Vec<_> = declared.difference(&actual).collect();
        assert!(
            missing.is_empty() && extra.is_empty(),
            "section '{section}' metadata drift: missing={missing:?}, extra={extra:?}"
        );
    }
    for f in FIELDS {
        assert!(!f.label.trim().is_empty(), "{}.{} empty label", f.section, f.path);
        assert!(
            f.helper.trim().len() >= 20,
            "{}.{} helper text too short or empty: '{}'",
            f.section,
            f.path,
            f.helper
        );
    }
}

#[test]
fn e2e_0125_ut002_form_patch_booleans_numbers_lists_and_maps() {
    // Unchecked boolean -> false; checked -> true; numbers parsed; empty OptInt -> null.
    let mut safety = HashMap::new();
    safety.insert("f.write_quota_bytes".into(), "1048576".into());
    safety.insert("f.trash_dir".into(), ".trash".into());
    safety.insert("f.read_guard".into(), "1".into());
    // allow_hard_delete omitted -> false
    safety.insert("f.max_read_lines".into(), "500".into());
    safety.insert("f.purge_interval_secs".into(), "3600".into());
    safety.insert("f.project_purge_grace_days".into(), "14".into());
    safety.insert("f.activity_retention_days".into(), "180".into());
    safety.insert("f.max_diff_file_bytes".into(), "".into());

    let patch = build_patch_from_form("safety", &safety).unwrap();
    assert_eq!(patch["write_quota_bytes"], json!(1048576));
    assert_eq!(patch["read_guard"], json!(true));
    assert_eq!(patch["allow_hard_delete"], json!(false));
    assert_eq!(patch["max_diff_file_bytes"], json!(null));

    // Multiline list + FreeMap on git.
    let mut web = HashMap::new();
    web.insert("f.enabled".into(), "1".into());
    web.insert("f.max_results".into(), "10".into());
    web.insert("f.request_timeout_secs".into(), "15".into());
    web.insert("f.safe_search".into(), "strict".into());
    web.insert("f.black_list_url".into(), "10.0.0.0/8\n  169.254.169.254 \n\n".into());
    web.insert("f.white_list_url".into(), "".into());
    let wpatch = build_patch_from_form("web", &web).unwrap();
    assert_eq!(wpatch["black_list_url"], json!(["10.0.0.0/8", "169.254.169.254"]));
    assert_eq!(wpatch["white_list_url"], json!([]));
}

#[test]
fn e2e_0125_ut003_form_patch_preserves_blank_secret_and_supports_clear() {
    let mut form = HashMap::new();
    form.insert("f.enabled".into(), "1".into());
    form.insert("f.mode".into(), "api".into());
    form.insert("f.extensions".into(), "".into());
    form.insert("f.max_input_bytes".into(), "1048576".into());
    form.insert("f.cli.command".into(), "doc-convert\n{document}".into());
    form.insert("f.cli.timeout_secs".into(), "900".into());
    form.insert("f.api.url".into(), "https://conv.example".into());
    form.insert("f.api.auth_header".into(), "Authorization".into());
    form.insert("f.api.file_field".into(), "file".into());
    form.insert("f.api.response_field".into(), "".into());
    form.insert("f.api.timeout_secs".into(), "900".into());
    form.insert("s.api.auth_token".into(), "".into());

    // Blank secret without clear checkbox -> omitted from patch (preserves stored secret).
    let p1 = build_patch_from_form("doc_service", &form).unwrap();
    assert!(p1["api"].get("auth_token").is_none());

    // Explicit clear checkbox -> empty string in patch (clears stored secret).
    form.insert("c.api.auth_token".into(), "1".into());
    let p2 = build_patch_from_form("doc_service", &form).unwrap();
    assert_eq!(p2["api"]["auth_token"], json!(""));

    // New value -> included.
    form.insert("s.api.auth_token".into(), "new-secret-value".into());
    let p3 = build_patch_from_form("doc_service", &form).unwrap();
    assert_eq!(p3["api"]["auth_token"], json!("new-secret-value"));
}

#[test]
fn e2e_0125_ut004_form_patch_invalid_number_and_bad_json_map_refused() {
    let mut bad_num = HashMap::new();
    bad_num.insert("f.write_quota_bytes".into(), "not-a-number".into());
    let err = build_patch_from_form("safety", &bad_num).unwrap_err();
    assert!(err.message.contains("whole number"), "{}", err.message);

    let mut bad_map = HashMap::new();
    bad_map.insert("f.max_pack_size_mb".into(), "512".into());
    bad_map.insert("f.remote_timeout_secs".into(), "120".into());
    bad_map.insert("f.max_stash_entries".into(), "100".into());
    bad_map.insert("f.max_rebase_todo".into(), "200".into());
    bad_map.insert("f.provider_api_timeout_secs".into(), "30".into());
    bad_map.insert("f.max_pr_diff_mb".into(), "12".into());
    bad_map.insert("f.hosts".into(), "{bad json".into());
    let err = build_patch_from_form("git", &bad_map).unwrap_err();
    assert!(err.message.contains("valid JSON object"), "{}", err.message);
}

#[tokio::test]
async fn e2e_0125_it001_reset_section_removes_db_override_and_records_change() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (_, public) = crate::keys::write_keypair(root.join("keys")).unwrap();
    let mut c = ServerConfig::default();
    c.auth.jwt.public_key_path = public.display().to_string();
    c.infra.meta.dir = root.join("volumes").display().to_string();
    c.infra.blob.dir = root.join("blobs").display().to_string();
    c.infra.admin.path = root.join("admin.db").display().to_string();
    c.auth.admins = vec!["root@x.io".into()];
    let (_app, state) = crate::app::build_with_state(c).await.unwrap();

    // Override safety.max_read_lines in DB.
    let saved = crate::tools::settings::set_setting(
        &state,
        "root@x.io",
        "safety",
        json!({"max_read_lines": 777}),
    )
    .await
    .unwrap();
    assert_eq!(saved["source"], "database");
    assert_eq!(saved["value"]["max_read_lines"], 777);

    // Non admin cannot reset.
    assert!(crate::tools::settings::reset_setting(&state, "ann@x.io", "safety").await.is_err());

    // Admin resets safety -> source returns to default, value returns to 2000, change audited.
    let reset = crate::tools::settings::reset_setting(&state, "root@x.io", "safety").await.unwrap();
    assert_eq!(reset["source"], "default");
    assert_eq!(reset["value"]["max_read_lines"], 2000);
    let changes = crate::tools::settings::recent_changes(&state, "root@x.io", 5).await.unwrap();
    assert!(
        changes.iter().any(|ch| ch["action"] == "reset_setting" && ch["target_name"] == "safety"),
        "{changes:?}"
    );
}

async fn send_http(
    app: &axum::Router,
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

fn csrf_of(html: &str) -> String {
    let needle = "name=\"csrf_token\" value=\"";
    html.rsplit(needle)
        .next()
        .filter(|_| html.contains(needle))
        .and_then(|s| s.split('"').next())
        .unwrap_or_default()
        .to_string()
}

async fn setup_screen_app()
-> (axum::Router, std::sync::Arc<crate::state::AppState>, tempfile::TempDir, String, String) {
    use crate::accounts::engine::{Accounts, ChangeRequest, LoginOutcome};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (_, public) = crate::keys::write_keypair(root.join("keys")).unwrap();
    let mut c = ServerConfig::default();
    c.auth.jwt.public_key_path = public.display().to_string();
    c.infra.meta.dir = root.join("volumes").display().to_string();
    c.infra.blob.dir = root.join("blobs").display().to_string();
    c.infra.admin.path = root.join("admin.db").display().to_string();
    c.auth.admins = vec!["root@x.io".into()];
    let (app, state) = crate::app::build_with_state(c).await.unwrap();
    state.admin.set_master_key(Some([5u8; 32]));

    let acc = Accounts::for_state(&state).unwrap();
    let mut cookies = Vec::new();
    for (email, is_admin) in [("adm@x.io", true), ("ann@x.io", false)] {
        let (_, otp) = acc.create_user(email, is_admin).await.unwrap();
        let LoginOutcome::Ok(s) = acc.login(email, &otp, None, "t").await.unwrap() else {
            panic!("login");
        };
        let me = acc.session_user(&s.session_id).await.unwrap().unwrap();
        let pw = "correct horse battery";
        acc.change_password(&ChangeRequest { user: &me, current: &otp, new: pw, confirm: pw }, "t")
            .await
            .unwrap();
        cookies.push(format!("fsa_session={}", s.session_id));
    }
    (app, state, dir, cookies[0].clone(), cookies[1].clone())
}

#[tokio::test]
async fn e2e_0125_e2e001_settings_screen_renders_typed_forms_helpers_defaults_and_guide() {
    use axum::http::{Method, StatusCode};

    let (app, _state, _dir, adm, ann) = setup_screen_app().await;

    // Non admin refused 403.
    let (st, _, _) = send_http(
        &app,
        Method::GET,
        "/app/settings",
        &[("Cookie", &ann), ("Accept", "text/html")],
        "",
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Admin sees typed form fields, (i) helpers, defaults, reset button and first run guide.
    let (st, _, html) = send_http(
        &app,
        Method::GET,
        "/app/settings",
        &[("Cookie", &adm), ("Accept", "text/html")],
        "",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{html}");
    for needle in [
        "First run setup guide",
        "class=\"tip\"",
        "name=\"f.max_read_lines\"",
        "name=\"f.read_guard\"",
        "name=\"f.safe_search\"",
        "name=\"s.api.auth_token\"",
        "action=\"/app/settings/reset\"",
        "Default:",
    ] {
        assert!(html.contains(needle), "settings screen missing {needle}");
    }
    assert!(!html.contains("style="), "no inline style= allowed");
}

#[tokio::test]
async fn e2e_0125_e2e002_settings_screen_typed_form_save_validation_and_reset() {
    use axum::http::{Method, StatusCode};

    const FORM: (&str, &str) = ("Content-Type", "application/x-www-form-urlencoded");
    let (app, _state, _dir, adm, ann) = setup_screen_app().await;

    let (_, _, html) = send_http(
        &app,
        Method::GET,
        "/app/settings",
        &[("Cookie", &adm), ("Accept", "text/html")],
        "",
    )
    .await;
    let csrf = csrf_of(&html);

    // Save typed safety form: max_read_lines=450, read_guard=1, allow_hard_delete unchecked (false).
    let body = format!(
        "section=safety&csrf_token={csrf}&f.write_quota_bytes=52428800&f.trash_dir=.mcp_trash\
         &f.read_guard=1&f.max_read_lines=450&f.purge_interval_secs=3600\
         &f.project_purge_grace_days=30&f.activity_retention_days=180&f.max_diff_file_bytes=5242880"
    );
    let (st, hm, resp) = send_http(
        &app,
        Method::POST,
        "/app/settings/set",
        &[("Cookie", &adm), FORM, ("Accept", "text/html")],
        &body,
    )
    .await;
    assert_eq!(st, StatusCode::SEE_OTHER, "{resp}");
    assert_eq!(hm.get("location").unwrap().to_str().unwrap(), "/app/settings");

    let (_, _, html2) = send_http(
        &app,
        Method::GET,
        "/app/settings",
        &[("Cookie", &adm), ("Accept", "text/html")],
        "",
    )
    .await;
    assert!(html2.contains("value=\"450\""));
    assert!(html2.contains("Source: database"));

    // Invalid number rejected with 400 and alert, DB value untouched.
    let csrf2 = csrf_of(&html2);
    let bad = format!(
        "section=safety&csrf_token={csrf2}&f.write_quota_bytes=52428800&f.trash_dir=.mcp_trash\
         &f.max_read_lines=notanumber&f.purge_interval_secs=3600&f.project_purge_grace_days=30&f.activity_retention_days=180"
    );
    let (st, _, err_html) = send_http(
        &app,
        Method::POST,
        "/app/settings/set",
        &[("Cookie", &adm), FORM, ("Accept", "text/html")],
        &bad,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{err_html}");
    assert!(err_html.contains("whole number"));

    // Reset without CSRF -> 403; non admin reset -> 403.
    let (st, _, _) = send_http(
        &app,
        Method::POST,
        "/app/settings/reset",
        &[("Cookie", &adm), FORM],
        "section=safety",
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _, _) = send_http(
        &app,
        Method::POST,
        "/app/settings/reset",
        &[("Cookie", &ann), FORM],
        "section=safety",
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Valid reset returns safety to default (2000).
    let (_, _, html3) = send_http(
        &app,
        Method::GET,
        "/app/settings",
        &[("Cookie", &adm), ("Accept", "text/html")],
        "",
    )
    .await;
    let csrf3 = csrf_of(&html3);
    let (st, _, _) = send_http(
        &app,
        Method::POST,
        "/app/settings/reset",
        &[("Cookie", &adm), FORM, ("Accept", "text/html")],
        &format!("section=safety&csrf_token={csrf3}"),
    )
    .await;
    assert_eq!(st, StatusCode::SEE_OTHER);
    let (_, _, html4) = send_http(
        &app,
        Method::GET,
        "/app/settings",
        &[("Cookie", &adm), ("Accept", "text/html")],
        "",
    )
    .await;
    assert!(html4.contains("value=\"2000\""));
}

#[tokio::test]
async fn e2e_0125_e2e003_models_and_converters_screens_render_helpers() {
    use axum::http::{Method, StatusCode};

    let (app, _state, _dir, adm, _) = setup_screen_app().await;
    for path in ["/app/models", "/app/converters"] {
        let (st, _, html) =
            send_http(&app, Method::GET, path, &[("Cookie", &adm), ("Accept", "text/html")], "")
                .await;
        assert_eq!(st, StatusCode::OK, "{path}: {html}");
        assert!(html.contains("class=\"tip\""), "{path} missing (i) helpers");
    }
}

#[test]
fn e2e_0125_ut005_pem_list_preserves_multiline_blocks_and_diff_patch_sends_only_changes() {
    let pem1 = "-----BEGIN PUBLIC KEY-----\nMIIBIjANBgkq\nAQAB\n-----END PUBLIC KEY-----";
    let pem2 = "-----BEGIN PUBLIC KEY-----\nMIIBIjANSecond\nAQAB\n-----END PUBLIC KEY-----";
    let blocks = field_meta::split_pem_blocks(&format!("{pem1}\n\n{pem2}\n"));
    assert_eq!(blocks, vec![pem1.to_string(), pem2.to_string()]);

    let cfg = ServerConfig::default();
    let current = section_json(&cfg, "auth");
    let mut form = HashMap::new();
    form.insert("f.admins".into(), "".into());
    form.insert("f.require_mfa".into(), "1".into());
    form.insert("f.allow_project_creation".into(), "1".into());
    form.insert("f.oidc.issuer_url".into(), "".into());
    form.insert("f.oidc.audience".into(), "".into());
    form.insert("f.oidc.client_id".into(), "".into());
    form.insert("s.oidc.client_secret".into(), "".into());
    form.insert("f.oidc.required_scopes".into(), "".into());
    form.insert("f.oidc.username_claim".into(), "email".into());
    form.insert("f.oidc.allowed_domains".into(), "".into());
    form.insert("f.oidc.allowed_emails".into(), "".into());
    form.insert("f.oidc.extra_audiences".into(), "".into());
    form.insert("f.jwt.public_key_path".into(), "".into());
    form.insert("f.jwt.public_keys".into(), "".into());
    form.insert("f.jwt.header".into(), "X-Forwarded-Authorization".into());
    form.insert("f.jwt.algorithms".into(), "RS256".into());
    form.insert("f.jwt.audience".into(), "".into());
    form.insert("f.jwt.issuer".into(), "web-a2a".into());
    form.insert("f.jwt.username_claim".into(), "email".into());

    let diff = field_meta::build_diff_patch_from_form("auth", &form, &current).unwrap();
    assert_eq!(diff, json!({"require_mfa": true}), "only the changed key must be emitted");
}

#[test]
fn e2e_0125_ut006_every_section_has_clean_label_summary_and_state_dot() {
    let cfg = ServerConfig::default();
    for sec in SECTIONS {
        let meta = field_meta::section_meta(sec);
        assert_eq!(meta.section, sec);
        assert!(!meta.title.trim().is_empty(), "{sec} missing title");
        assert!(meta.summary.trim().len() >= 20, "{sec} summary too short");
        let v = section_json(&cfg, sec);
        let st = field_meta::section_state(sec, &v, None, false, false);
        assert!(!st.dot_class().is_empty());
    }
    // Disabled search -> Disabled; enabled bm25 -> Enabled; enabled rag without endpoint -> Partial.
    let mut s = section_json(&cfg, "search");
    assert_eq!(
        field_meta::section_state("search", &s, None, false, false),
        field_meta::SectionState::Disabled
    );
    s["enabled"] = json!(true);
    s["mode"] = json!("bm25");
    assert_eq!(
        field_meta::section_state("search", &s, None, false, false),
        field_meta::SectionState::Enabled
    );
    s["mode"] = json!("rag");
    assert_eq!(
        field_meta::section_state("search", &s, None, false, false),
        field_meta::SectionState::Partial
    );
    assert_eq!(
        field_meta::section_state("search", &s, None, true, false),
        field_meta::SectionState::Enabled
    );
}

#[tokio::test]
async fn e2e_0125_e2e004_branding_fsa_settings_labels_dots_and_remote_probes() {
    use axum::http::{Method, StatusCode};
    use axum::routing::{get, post};

    // Start a tiny local mock server answering OpenAI /embeddings, Cohere/Jina /rerank and /health.
    let mock = axum::Router::new()
        .route(
            "/v1/embeddings",
            post(|| async {
                axum::Json(json!({"data": [{"embedding": [0.1, 0.2, 0.3, 0.4], "index": 0}]}))
            }),
        )
        .route(
            "/v1/rerank",
            post(|| async {
                axum::Json(json!({"results": [{"index": 0, "relevance_score": 0.95}]}))
            }),
        )
        .route("/conv", get(|| async { "ok" }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, mock).await;
    });

    const FORM: (&str, &str) = ("Content-Type", "application/x-www-form-urlencoded");
    let (app, state, _dir, adm, _) = setup_screen_app().await;

    // 1. Settings page shows FSA branding, clean labels, dots and (i) summary next to tabs.
    let (st, _, html) = send_http(
        &app,
        Method::GET,
        "/app/settings",
        &[("Cookie", &adm), ("Accept", "text/html")],
        "",
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(html.contains("<span class=\"t\">FSA</span>"));
    assert!(html.contains("<title>Settings · FSA</title>"));
    assert!(html.contains(">Safety<"));
    assert!(html.contains(">Search<"));
    assert!(html.contains("st-on"));
    assert!(html.contains("/app/settings/test"));

    // 2. Document converters screen uses new title and explains what converters are.
    let (st, _, conv_html) = send_http(
        &app,
        Method::GET,
        "/app/converters",
        &[("Cookie", &adm), ("Accept", "text/html")],
        "",
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(conv_html.contains("<title>Document converters · FSA</title>"));
    assert!(conv_html.contains("turns a binary file"));

    // 3. Register provider + embedding model (dim=4) + reranker model -> test both via /app/models/model/test.
    let reg = crate::settings::Registry::of(state.admin.as_ref(), 4).unwrap();
    let prov = reg
        .create_provider(
            "adm@x.io",
            crate::settings::ProviderInput {
                name: "local-mock".into(),
                endpoint: format!("http://{mock_addr}/v1"),
                auth_scheme: "none".into(),
                secret: crate::settings::SecretText::new(""),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let emb = reg
        .create_model(
            "adm@x.io",
            crate::settings::ModelInput {
                provider_id: prov.provider_id.clone(),
                name: "mock-embed".into(),
                kind: "text_embedding".into(),
                dimension: Some(4),
                max_input_tokens: Some(8192),
            },
        )
        .await
        .unwrap();
    let rrk = reg
        .create_model(
            "adm@x.io",
            crate::settings::ModelInput {
                provider_id: prov.provider_id.clone(),
                name: "mock-rerank".into(),
                kind: "reranker".into(),
                dimension: None,
                max_input_tokens: Some(4096),
            },
        )
        .await
        .unwrap();

    let (_, _, m_html) = send_http(
        &app,
        Method::GET,
        "/app/models",
        &[("Cookie", &adm), ("Accept", "text/html")],
        "",
    )
    .await;
    let csrf = csrf_of(&m_html);
    let (st, _, out) = send_http(
        &app,
        Method::POST,
        "/app/models/model/test",
        &[("Cookie", &adm), FORM, ("Accept", "text/html")],
        &format!("model_id={}&csrf_token={csrf}", emb.model_id),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{out}");
    assert!(out.contains("Embedding OK") && out.contains("4 dimensional vector"), "{out}");

    let csrf2 = csrf_of(&out);
    let (st, _, out2) = send_http(
        &app,
        Method::POST,
        "/app/models/model/test",
        &[("Cookie", &adm), FORM, ("Accept", "text/html")],
        &format!("model_id={}&csrf_token={csrf2}", rrk.model_id),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{out2}");
    assert!(out2.contains("Rerank OK") && out2.contains("1 scored result"), "{out2}");

    // 4. Register an HTTP converter and test it via /app/converters/converter/test.
    let conv = reg
        .create_converter(
            "adm@x.io",
            crate::settings::ConverterInput {
                name: Some(json!("mock-conv")),
                form: Some(json!("http")),
                url: Some(json!(format!("http://{mock_addr}/conv"))),
                auth_header: Some(json!("Authorization")),
                file_field: Some(json!("file")),
                extensions: Some(json!(["pdf"])),
                max_input_bytes: Some(json!(1024 * 1024)),
                timeout_seconds: Some(json!(30)),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let (_, _, c_html) = send_http(
        &app,
        Method::GET,
        "/app/converters",
        &[("Cookie", &adm), ("Accept", "text/html")],
        "",
    )
    .await;
    let c_csrf = csrf_of(&c_html);
    let (st, _, c_out) = send_http(
        &app,
        Method::POST,
        "/app/converters/converter/test",
        &[("Cookie", &adm), FORM, ("Accept", "text/html")],
        &format!("converter_id={}&csrf_token={c_csrf}", conv.converter_id),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{c_out}");
    assert!(c_out.contains("reachable: HTTP 200"), "{c_out}");
}
