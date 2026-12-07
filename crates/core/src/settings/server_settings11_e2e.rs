//! SPEC-0135 FR-1: the Google keys of the `auth` setting (validator, write only secret,
//! restart rule, boot).

use super::ServerSettings;
use super::e2e::Fx;
use super::server_settings_e2e::{KEY_A, boot, boot_config, set_on};
use super::server_settings4_e2e::{get, nothing_stored, set};
use serde_json::json;

const SECRET: &str = "GOCSPX-settings-marker-0123456789abcd";
const ID: &str = "cid-9.apps.googleusercontent.com";

#[tokio::test]
async fn e2e_0135_070_enabled_needs_a_client_id_and_a_secret() {
    let fx = Fx::new().await;
    let m = set(&fx, "auth", json!({"google": {"enabled": true}})).await.unwrap_err();
    assert_eq!(m, "auth.google.client_id is required when auth.google.enabled is true");
    let m = set(&fx, "auth", json!({"google": {"enabled": true, "client_id": "  "}}))
        .await
        .unwrap_err();
    assert_eq!(m, "auth.google.client_id is required when auth.google.enabled is true");
    let m =
        set(&fx, "auth", json!({"google": {"enabled": true, "client_id": ID}})).await.unwrap_err();
    assert_eq!(m, "auth.google.client_secret is required when auth.google.enabled is true");
    nothing_stored(&fx, "auth").await;
    let out = set(
        &fx,
        "auth",
        json!({"google": {"enabled": true, "client_id": ID, "client_secret": SECRET}}),
    )
    .await
    .unwrap();
    assert_eq!(out["value"]["google"]["enabled"], true);
    assert_eq!(out["value"]["google"]["client_id"], ID);
    assert_eq!(out["value"]["google"]["allowed_domains"], json!(["gmail.com"]));
    assert_eq!(out["value"]["google"]["allowed_emails"], json!([]));
    assert_eq!(out["restart_required"], true);
    assert_eq!(out["source"], "database");
    // Taking the secret away while it is enabled is refused, and so is disabling nothing.
    let m = set(&fx, "auth", json!({"google": {"client_secret": ""}})).await.unwrap_err();
    assert_eq!(m, "auth.google.client_secret is required when auth.google.enabled is true");
    // Switching off first, then clearing, works.
    set(&fx, "auth", json!({"google": {"enabled": false, "client_secret": ""}})).await.unwrap();
    let out = get(&fx, "auth").await;
    assert_eq!(out["secrets"]["google.client_secret"], json!({"has_value": false, "last4": ""}));
}

#[tokio::test]
async fn e2e_0135_071_the_secret_is_write_only_and_encrypted() {
    let fx = Fx::new().await;
    let out = set(
        &fx,
        "auth",
        json!({"google": {"enabled": true, "client_id": ID, "client_secret": SECRET}}),
    )
    .await
    .unwrap();
    assert_eq!(out["secrets"]["google.client_secret"], json!({"has_value": true, "last4": "abcd"}));
    assert!(out["value"]["google"].get("client_secret").is_none(), "{out}");
    let read = get(&fx, "auth").await;
    assert!(!read.to_string().contains(SECRET));
    assert_eq!(read["secrets"]["google.client_secret"]["has_value"], true);
    // A later change of another key keeps the secret.
    let kept = set(&fx, "auth", json!({"google": {"allowed_emails": ["boss@corp.example"]}}))
        .await
        .unwrap();
    assert_eq!(kept["secrets"]["google.client_secret"]["has_value"], true);
    assert_eq!(kept["value"]["google"]["allowed_emails"], json!(["boss@corp.example"]));
    // The list of sections and the change records show no value.
    let list = ServerSettings::of(fx.state.admin.as_ref(), fx.state.config.clone())
        .unwrap()
        .list()
        .await
        .unwrap();
    assert!(!list.to_string().contains(SECRET));
    fx.assert_nowhere(SECRET).await;
    // A secret that is not a text is refused without being echoed.
    let m = set(&fx, "auth", json!({"google": {"client_secret": 5}})).await.unwrap_err();
    assert!(!m.contains(SECRET) && m.contains("client_secret"), "{m}");
}

#[tokio::test]
async fn e2e_0135_072_wrong_shapes_are_refused() {
    let fx = Fx::new().await;
    for (patch, key) in [
        (json!({"google": {"enabled": "yes"}}), "google.enabled"),
        (json!({"google": {"client_id": 7}}), "google.client_id"),
        (json!({"google": {"allowed_domains": "gmail.com"}}), "google.allowed_domains"),
        (json!({"google": {"allowed_emails": [1]}}), "google.allowed_emails"),
        (json!({"google": "on"}), "google"),
    ] {
        let m = set(&fx, "auth", patch).await.unwrap_err();
        assert!(m.contains(key), "{key}: {m}");
    }
    let m = set(&fx, "auth", json!({"google": {"extra": 1}})).await.unwrap_err();
    assert!(m.contains("unknown key 'google.extra'"), "{m}");
    let m = set(&fx, "auth", json!({"google": {"allowed_domains": ["a@gmail.com"]}}))
        .await
        .unwrap_err();
    assert_eq!(m, "auth.google.allowed_domains must hold domain names such as gmail.com");
    let m = set(&fx, "auth", json!({"google": {"allowed_domains": [" "]}})).await.unwrap_err();
    assert_eq!(m, "auth.google.allowed_domains must hold domain names such as gmail.com");
    let m = set(&fx, "auth", json!({"google": {"allowed_emails": ["nobody"]}})).await.unwrap_err();
    assert_eq!(m, "auth.google.allowed_emails must hold email addresses");
    nothing_stored(&fx, "auth").await;
}

/// The database wins at the next start, secret included; a row from before the keys existed
/// does not raise a restart flag.
#[tokio::test]
async fn e2e_0135_073_start_reads_the_google_settings_and_an_old_row_is_not_stale() {
    let d = tempfile::tempdir().unwrap();
    let (_r, first) = boot(boot_config(d.path()), Some(KEY_A)).await.unwrap();
    set_on(
        &first,
        "auth",
        json!({"google": {"enabled": true, "client_id": ID, "client_secret": SECRET,
                          "allowed_domains": ["gmail.com", "corp.example"]}}),
    )
    .await;
    assert!(!first.config.auth.google.enabled, "a set is not live");
    drop(first);
    let (_r, second) = boot(boot_config(d.path()), Some(KEY_A)).await.unwrap();
    let g = &second.config.auth.google;
    assert!(g.enabled);
    assert_eq!(g.client_id, ID);
    assert_eq!(g.client_secret.expose(), SECRET);
    assert_eq!(g.allowed_domains, vec!["gmail.com", "corp.example"]);
    assert!(!format!("{g:?}").contains(SECRET), "Debug is redacted");
    let s = ServerSettings::of(second.admin.as_ref(), second.config.clone()).unwrap();
    assert_eq!(s.get("auth").await.unwrap()["restart_required"], false);

    // A row written before the keys existed: the section without `google`.
    let d = tempfile::tempdir().unwrap();
    let (_r, st) = boot(boot_config(d.path()), Some(KEY_A)).await.unwrap();
    let mut old = super::server_settings::section_json(&st.config, "auth");
    old.as_object_mut().unwrap().remove("google");
    let db = st.admin.accounts().unwrap().db;
    db.execute(
        &crate::storage::rel::Query::new(
            "INSERT INTO server_setting (section, value, secret_enc, updated_at, updated_by) VALUES ('auth', ?1, NULL, '2026-01-01T00:00:00Z', 'x@x.io')",
        )
        .bind(old.to_string()),
    )
    .await
    .unwrap();
    let s = ServerSettings::of(st.admin.as_ref(), st.config.clone()).unwrap();
    assert_eq!(s.get("auth").await.unwrap()["restart_required"], false);
}
