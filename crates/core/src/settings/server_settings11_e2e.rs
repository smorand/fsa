//! Generic OIDC settings in the database (SPEC-0146 FR-1): validation,
//! encrypted `oidc.client_secret`, type guards, boot overlay, and retirement
//! of legacy `auth.google` rows.

use super::ServerSettings;
use super::e2e::Fx;
use super::server_settings_e2e::{KEY_A, boot, boot_config, set_on};
use super::server_settings4_e2e::{get, nothing_stored, set};
use serde_json::json;

const ISSUER: &str = "https://auth.scm-platform.org/auth/v1";
const AUD: &str = "https://fsa.scm-platform.org";
const CID: &str = "fsa-web";
const SECRET: &str = "oidc-secret-value-abcd";

#[tokio::test]
async fn e2e_0146_070_enabled_needs_issuer_and_audience_or_client_id() {
    let fx = Fx::new().await;
    let m = set(&fx, "auth", json!({"oidc": {"enabled": true}})).await.unwrap_err();
    assert_eq!(m, "auth.oidc.issuer_url is required when auth.oidc.enabled is true");

    let m = set(&fx, "auth", json!({"oidc": {"enabled": true, "issuer_url": "ftp://bad"}}))
        .await
        .unwrap_err();
    assert_eq!(m, "auth.oidc.issuer_url must be an http or https URL without credentials");

    let m = set(&fx, "auth", json!({"oidc": {"enabled": true, "issuer_url": ISSUER}}))
        .await
        .unwrap_err();
    assert_eq!(
        m,
        "auth.oidc.audience or auth.oidc.client_id is required when auth.oidc.enabled is true"
    );
    nothing_stored(&fx, "auth").await;

    // Public PKCE client without client_secret is valid.
    let out = set(
        &fx,
        "auth",
        json!({"oidc": {"enabled": true, "issuer_url": ISSUER, "audience": AUD, "client_id": CID}}),
    )
    .await
    .unwrap();
    assert_eq!(out["value"]["oidc"]["enabled"], true);
    assert_eq!(out["value"]["oidc"]["issuer_url"], ISSUER);
    assert_eq!(out["value"]["oidc"]["audience"], AUD);
    assert_eq!(out["value"]["oidc"]["client_id"], CID);
    assert_eq!(out["value"]["oidc"]["username_claim"], "email");
    assert_eq!(out["value"]["oidc"]["allowed_domains"], json!([]));
    assert_eq!(out["value"]["oidc"]["allowed_emails"], json!([]));
    assert_eq!(out["secrets"]["oidc.client_secret"], json!({"has_value": false, "last4": ""}));
}

#[tokio::test]
async fn e2e_0146_071_the_secret_is_write_only_and_encrypted() {
    let fx = Fx::new().await;
    let out = set(
        &fx,
        "auth",
        json!({"oidc": {
            "enabled": true,
            "issuer_url": ISSUER,
            "audience": AUD,
            "client_id": CID,
            "client_secret": SECRET
        }}),
    )
    .await
    .unwrap();
    assert_eq!(out["secrets"]["oidc.client_secret"], json!({"has_value": true, "last4": "abcd"}));
    assert!(out["value"]["oidc"].get("client_secret").is_none(), "{out}");

    let read = get(&fx, "auth").await;
    assert_eq!(read["secrets"]["oidc.client_secret"]["has_value"], true);

    let kept =
        set(&fx, "auth", json!({"oidc": {"allowed_emails": ["boss@corp.example"]}})).await.unwrap();
    assert_eq!(kept["secrets"]["oidc.client_secret"]["has_value"], true);
    assert_eq!(kept["value"]["oidc"]["allowed_emails"], json!(["boss@corp.example"]));

    // Clearing the secret removes it while keeping a public PKCE client enabled.
    let cleared = set(&fx, "auth", json!({"oidc": {"client_secret": ""}})).await.unwrap();
    assert_eq!(cleared["secrets"]["oidc.client_secret"], json!({"has_value": false, "last4": ""}));

    // Raw DB value never holds the plaintext secret.
    let db = fx.state.admin.accounts().unwrap().db;
    let raw: String = db
        .query_opt(&crate::storage::rel::Query::new(
            "SELECT value FROM server_setting WHERE section='auth'",
        ))
        .await
        .unwrap()
        .unwrap()
        .text(0)
        .unwrap();
    assert!(!raw.contains(SECRET), "{raw}");

    let m = set(&fx, "auth", json!({"oidc": {"client_secret": 5}})).await.unwrap_err();
    assert!(m.contains("oidc.client_secret"), "{m}");
    assert!(!m.contains("5"), "no value echo: {m}");
}

#[tokio::test]
async fn e2e_0146_072_wrong_shapes_and_invalid_values_are_refused() {
    let fx = Fx::new().await;
    for (patch, key) in [
        (json!({"oidc": {"enabled": "yes"}}), "oidc.enabled"),
        (json!({"oidc": {"issuer_url": 7}}), "oidc.issuer_url"),
        (json!({"oidc": {"audience": 7}}), "oidc.audience"),
        (json!({"oidc": {"client_id": 7}}), "oidc.client_id"),
        (json!({"oidc": {"required_scopes": "fsa:read"}}), "oidc.required_scopes"),
        (json!({"oidc": {"username_claim": 1}}), "oidc.username_claim"),
        (json!({"oidc": {"allowed_domains": "example.com"}}), "oidc.allowed_domains"),
        (json!({"oidc": {"allowed_emails": [1]}}), "oidc.allowed_emails"),
        (json!({"oidc": {"extra_audiences": "aud"}}), "oidc.extra_audiences"),
        (json!({"oidc": "on"}), "oidc"),
    ] {
        let m = set(&fx, "auth", patch).await.unwrap_err();
        assert_eq!(m, format!("invalid setting 'auth': the value of '{key}' has the wrong type"));
    }
    let m = set(&fx, "auth", json!({"oidc": {"extra": 1}})).await.unwrap_err();
    assert!(m.contains("unknown key 'oidc.extra'"), "{m}");

    let m = set(&fx, "auth", json!({"oidc": {"username_claim": "custom"}})).await.unwrap_err();
    assert_eq!(m, "auth.oidc.username_claim must be 'email', 'preferred_username' or 'sub'");

    let m =
        set(&fx, "auth", json!({"oidc": {"required_scopes": ["bad scope"]}})).await.unwrap_err();
    assert_eq!(m, "auth.oidc.required_scopes must hold scope names without spaces");

    let m = set(&fx, "auth", json!({"oidc": {"allowed_domains": ["a@example.com"]}}))
        .await
        .unwrap_err();
    assert_eq!(m, "auth.oidc.allowed_domains must hold domain names such as example.com");

    let m = set(&fx, "auth", json!({"oidc": {"allowed_emails": ["nobody"]}})).await.unwrap_err();
    assert_eq!(m, "auth.oidc.allowed_emails must hold email addresses");

    let m =
        set(&fx, "auth", json!({"oidc": {"extra_audiences": ["has space"]}})).await.unwrap_err();
    assert_eq!(m, "auth.oidc.extra_audiences must hold audience identifiers without spaces");
    nothing_stored(&fx, "auth").await;
}

#[tokio::test]
async fn e2e_0146_073_boot_reads_oidc_and_tolerates_legacy_google_row() {
    let d = tempfile::tempdir().unwrap();
    let (_r, first) = boot(boot_config(d.path()), Some(KEY_A)).await.unwrap();
    set_on(
        &first,
        "auth",
        json!({"oidc": {
            "enabled": true,
            "issuer_url": ISSUER,
            "audience": AUD,
            "client_id": CID,
            "client_secret": SECRET,
            "required_scopes": ["fsa:read"],
            "allowed_domains": ["corp.example"],
            "allowed_emails": ["guest@other.example"]
        }}),
    )
    .await;
    assert!(!first.config.auth.oidc.enabled, "a set is not live until restart");
    drop(first);

    let (_r, second) = boot(boot_config(d.path()), Some(KEY_A)).await.unwrap();
    let o = &second.config.auth.oidc;
    assert!(o.enabled);
    assert_eq!(o.issuer_url, ISSUER);
    assert_eq!(o.audience, AUD);
    assert_eq!(o.client_id, CID);
    assert_eq!(o.client_secret.expose(), SECRET);
    assert_eq!(o.required_scopes, vec!["fsa:read"]);
    assert_eq!(o.allowed_domains, vec!["corp.example"]);
    assert_eq!(o.allowed_emails, vec!["guest@other.example"]);
    assert!(!format!("{o:?}").contains(SECRET), "Debug is redacted");
    let s = ServerSettings::of(second.admin.as_ref(), second.config.clone()).unwrap();
    assert_eq!(s.get("auth").await.unwrap()["restart_required"], false);

    // Legacy row written before SPEC-0146 holding `google` and no `oidc`:
    // boots cleanly and reports `restart_required: false`.
    let d2 = tempfile::tempdir().unwrap();
    let (_r, st) = boot(boot_config(d2.path()), Some(KEY_A)).await.unwrap();
    let mut legacy = super::server_settings::section_json(&st.config, "auth");
    legacy.as_object_mut().unwrap().remove("oidc");
    legacy.as_object_mut().unwrap().insert(
        "google".into(),
        json!({
            "enabled": true,
            "client_id": "legacy.apps.googleusercontent.com",
            "allowed_domains": ["gmail.com"],
            "allowed_emails": []
        }),
    );
    let db = st.admin.accounts().unwrap().db;
    db.execute(
        &crate::storage::rel::Query::new(
            "INSERT INTO server_setting (section, value, secret_enc, updated_at, updated_by) \
             VALUES ('auth', ?1, NULL, '2026-01-01T00:00:00Z', 'x@x.io')",
        )
        .bind(legacy.to_string()),
    )
    .await
    .unwrap();
    drop(st);
    let (_r, third) = boot(boot_config(d2.path()), Some(KEY_A)).await.unwrap();
    assert!(!third.config.auth.oidc.enabled);
    let s3 = ServerSettings::of(third.admin.as_ref(), third.config.clone()).unwrap();
    assert_eq!(s3.get("auth").await.unwrap()["restart_required"], false);
}
