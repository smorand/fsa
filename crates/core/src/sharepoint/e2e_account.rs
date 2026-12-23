//! SPEC-0144 R2: connect and disconnect a Microsoft account by the device code flow, with the
//! public client of `mcp-sharepoint` and `outlook-tool` (no secret, no redirect address).

use super::fake::{REFRESH, USER_CODE};
use super::harness::{OWNER, Sk};
use super::service::{self, Connection};
use crate::config::OFFICE_CLIENT_ID;

async fn wait_for_end(sk: &Sk, person: &str) {
    for _ in 0..200 {
        if !matches!(service::connection(&sk.state, person), Some(Connection::Waiting { .. })) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("the sign in never ended");
}

#[tokio::test]
async fn e2e_0144_r2_001_a_start_gives_the_code_and_asks_for_read_only_access() {
    let sk = Sk::new().await;
    sk.ms.m.lock().unwrap().pending_polls = 1000;
    let Connection::Waiting { user_code, verification_uri, seconds_left } =
        service::begin_connect(&sk.state, OWNER).await.unwrap()
    else {
        panic!("a waiting sign in")
    };
    assert_eq!(user_code, USER_CODE);
    assert_eq!(verification_uri, "https://microsoft.com/devicelogin");
    assert!(seconds_left > 0);
    let m = sk.ms.m.lock().unwrap();
    assert!(m.scopes[0].contains("Files.Read.All") && m.scopes[0].contains("offline_access"));
    assert!(!m.scopes[0].contains("ReadWrite"), "read only: {}", m.scopes[0]);
}

#[tokio::test]
async fn e2e_0144_r2_002_the_public_office_client_is_used_unless_one_is_set() {
    let sk = Sk::new().await;
    sk.connect(OWNER).await;
    assert!(sk.ms.m.lock().unwrap().client_ids.iter().all(|c| c == OFFICE_CLIENT_ID));
    assert_eq!(OFFICE_CLIENT_ID, "d3590ed6-52b3-4102-aeff-aad2292ab01c");
    let own = Sk::with(|c| c.sharepoint.client_id = "my-own-client-id".into()).await;
    own.connect(OWNER).await;
    assert!(own.ms.m.lock().unwrap().client_ids.iter().all(|c| c == "my-own-client-id"));
}

#[tokio::test]
async fn e2e_0144_r2_003_a_tenant_is_part_of_the_sign_in_address() {
    let sk = Sk::with(|c| c.sharepoint.tenant = "contoso.onmicrosoft.com".into()).await;
    sk.connect(OWNER).await;
    assert!(sk.store().account(OWNER).await.unwrap().is_some(), "the fake answered on that tenant");
}

#[tokio::test]
async fn e2e_0144_r2_004_the_background_wait_stores_the_account_and_encrypts_the_token() {
    let sk = Sk::new().await;
    sk.ms.m.lock().unwrap().pending_polls = 2;
    sk.connect(OWNER).await;
    let acc = sk.store().account(OWNER).await.unwrap().unwrap();
    assert_eq!(acc.email, "alice@example.com", "lower case, from the sign in claims");
    let token = sk.store().refresh_token(OWNER).await.unwrap().unwrap();
    assert_eq!(token.expose(), REFRESH);
    let raw = std::fs::read(sk.dir.path().join("admin.db")).unwrap();
    assert!(!String::from_utf8_lossy(&raw).contains(REFRESH), "stored encrypted");
    assert!(service::connection(&sk.state, OWNER).is_none(), "nothing left to show");
    assert!(sk.ms.count("token:") >= 3, "it asked again while the person had not finished");
}

#[tokio::test]
async fn e2e_0144_r2_005_without_a_claim_the_profile_gives_the_address() {
    let sk = Sk::new().await;
    sk.ms.m.lock().unwrap().no_id_token = true;
    sk.connect(OWNER).await;
    assert_eq!(sk.store().account(OWNER).await.unwrap().unwrap().email, "alice@example.com");
    assert!(sk.ms.count("me") >= 1);
}

#[tokio::test]
async fn e2e_0144_r2_006_a_refusal_by_the_person_is_shown_without_the_trace() {
    let sk = Sk::new().await;
    sk.ms.m.lock().unwrap().denied = true;
    service::begin_connect(&sk.state, OWNER).await.unwrap();
    wait_for_end(&sk, OWNER).await;
    let Some(Connection::Failed(why)) = service::connection(&sk.state, OWNER) else {
        panic!("a failure")
    };
    assert!(why.contains("authorization_declined") && why.contains("The user declined."), "{why}");
    assert!(!why.contains("Trace id"), "only the first line: {why}");
    assert!(sk.store().account(OWNER).await.unwrap().is_none());
}

#[tokio::test]
async fn e2e_0144_r2_007_a_tenant_that_blocks_the_client_says_why_at_the_start() {
    let sk = Sk::new().await;
    sk.ms.m.lock().unwrap().device_refused = true;
    let e = service::begin_connect(&sk.state, OWNER).await.unwrap_err();
    assert!(e.message.contains("AADSTS7000112"), "{}", e.message);
    assert!(!e.message.contains("Trace id"));
    assert!(service::connection(&sk.state, OWNER).is_none());
}

#[tokio::test]
async fn e2e_0144_r2_008_a_code_that_expires_ends_the_wait() {
    let sk = Sk::new().await;
    {
        let mut m = sk.ms.m.lock().unwrap();
        m.pending_polls = 100_000;
        m.device_expires_in = 1;
    }
    service::begin_connect(&sk.state, OWNER).await.unwrap();
    for _ in 0..100 {
        if matches!(service::connection(&sk.state, OWNER), Some(Connection::Failed(_))) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let Some(Connection::Failed(why)) = service::connection(&sk.state, OWNER) else {
        panic!("expired")
    };
    assert!(why.contains("expired"), "{why}");
    assert!(sk.store().account(OWNER).await.unwrap().is_none());
}

#[tokio::test]
async fn e2e_0144_r2_009_no_refresh_token_means_no_account_and_the_reason_is_clear() {
    let sk = Sk::new().await;
    sk.ms.m.lock().unwrap().no_refresh = true;
    service::begin_connect(&sk.state, OWNER).await.unwrap();
    wait_for_end(&sk, OWNER).await;
    let Some(Connection::Failed(why)) = service::connection(&sk.state, OWNER) else {
        panic!("a failure")
    };
    assert!(why.contains("offline_access"), "{why}");
    assert!(sk.store().account(OWNER).await.unwrap().is_none());
}

#[tokio::test]
async fn e2e_0144_r2_010_a_second_start_replaces_the_first_and_each_person_has_her_own() {
    let sk = Sk::new().await;
    sk.ms.m.lock().unwrap().pending_polls = 1000;
    service::begin_connect(&sk.state, OWNER).await.unwrap();
    service::begin_connect(&sk.state, "bob@example.com").await.unwrap();
    assert!(matches!(service::connection(&sk.state, OWNER), Some(Connection::Waiting { .. })));
    assert!(matches!(
        service::connection(&sk.state, "bob@example.com"),
        Some(Connection::Waiting { .. })
    ));
    service::begin_connect(&sk.state, OWNER).await.unwrap();
    assert!(matches!(service::connection(&sk.state, OWNER), Some(Connection::Waiting { .. })));
    assert!(
        service::connection(&sk.state, "mallory@example.com").is_none(),
        "nobody sees another's code"
    );
}

#[tokio::test]
async fn e2e_0144_r2_011_a_disabled_sharepoint_connects_nobody() {
    let sk = Sk::with(|c| c.sharepoint.enabled = false).await;
    let e = service::begin_connect(&sk.state, OWNER).await.unwrap_err();
    assert_eq!(e.code, "ERR_NOT_SUPPORTED");
    assert!(service::disconnect(&sk.state, OWNER).await.is_err());
    assert_eq!(sk.ms.count("devicecode"), 0, "Microsoft is not even asked");
}

#[tokio::test]
async fn e2e_0144_r2_012_disconnecting_removes_the_token_and_connecting_again_wakes_the_links() {
    let sk = Sk::new().await;
    sk.linked().await;
    assert!(service::disconnect(&sk.state, OWNER).await.unwrap());
    assert!(sk.store().refresh_token(OWNER).await.unwrap().is_none());
    assert_eq!(sk.store().link("proj").await.unwrap().unwrap().state, "reconnect");
    assert!(!service::disconnect(&sk.state, OWNER).await.unwrap(), "nothing left to remove");
    sk.connect(OWNER).await;
    assert_eq!(sk.store().link("proj").await.unwrap().unwrap().state, "ok", "connecting again");
}

/// Stores the `sharepoint` section as Settings would, with the server already running.
async fn store_section(sk: &Sk, value: &str) {
    let store = sk.state.admin.settings().unwrap();
    let exists =
        store.all_server_settings().await.unwrap().iter().any(|r| r.section == "sharepoint");
    let mut tx = store.begin().await.unwrap();
    let row = crate::settings::server_settings_store::ServerSettingRow {
        section: "sharepoint".into(),
        value: value.into(),
        secret_enc: None,
        updated_at: "2026-12-23T00:00:00Z".into(),
        updated_by: "admin@example.com".into(),
    };
    crate::settings::store::SettingsStore::put_server_setting(&mut tx, &row, exists).await.unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn e2e_0144_r2_013_a_stored_change_applies_to_a_running_server_both_ways() {
    let off = Sk::with(|c| c.sharepoint.enabled = false).await;
    store_section(&off, r#"{"enabled": true}"#).await;
    assert!(service::begin_connect(&off.state, OWNER).await.is_ok(), "enabled with no restart");
    let on = Sk::new().await;
    store_section(&on, r#"{"enabled": false}"#).await;
    let e = service::begin_connect(&on.state, OWNER).await.unwrap_err();
    assert_eq!(e.code, "ERR_NOT_SUPPORTED", "disabled with no restart");
}

#[tokio::test]
async fn e2e_0144_r2_014_a_stored_row_the_rules_refuse_leaves_the_running_settings_in_force() {
    let sk = Sk::new().await;
    store_section(&sk, r#"{"enabled": false, "max_file_mb": 0}"#).await;
    assert!(sk.state.sharepoint_config().await.enabled, "the bad row is ignored");
    store_section(&sk, "not json").await;
    assert!(sk.state.sharepoint_config().await.enabled);
}

#[tokio::test]
async fn e2e_0144_r2_015_the_stand_in_address_of_the_running_server_survives_a_stored_row() {
    let sk = Sk::new().await;
    store_section(&sk, r#"{"enabled": true}"#).await;
    sk.connect(OWNER).await;
    assert!(sk.store().account(OWNER).await.unwrap().is_some(), "still talks to the stand in");
}
