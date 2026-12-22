//! SPEC-0144 R2: connect and disconnect a Microsoft account.

use super::fake::{GOOD_CODE, REFRESH};
use super::harness::{OWNER, REDIRECT, Sk};
use super::service;

#[tokio::test]
async fn e2e_0144_r2_001_the_connect_url_carries_what_microsoft_needs() {
    let sk = Sk::new().await;
    let url = service::begin_connect(&sk.state, OWNER, REDIRECT).unwrap();
    let u = url::Url::parse(&url).unwrap();
    let q: std::collections::HashMap<_, _> = u.query_pairs().into_owned().collect();
    assert_eq!(q["client_id"], "client-id-1");
    assert_eq!(q["redirect_uri"], REDIRECT);
    assert_eq!(q["response_type"], "code");
    for scope in ["offline_access", "Files.Read.All", "Sites.Read.All", "User.Read"] {
        assert!(q["scope"].contains(scope), "{}", q["scope"]);
    }
    assert!(!q["scope"].contains("ReadWrite"), "read only: {}", q["scope"]);
    assert!(q["state"].len() >= 32);
    assert!(!url.contains("client_secret"), "the secret never leaves the server");
    assert!(u.path().contains("/common/"), "no tenant means common: {}", u.path());
}

#[tokio::test]
async fn e2e_0144_r2_002_a_tenant_is_part_of_the_sign_in_address() {
    let sk = Sk::with(|c| c.sharepoint.tenant = "contoso.onmicrosoft.com".into()).await;
    let url = service::begin_connect(&sk.state, OWNER, REDIRECT).unwrap();
    assert!(url.contains("/contoso.onmicrosoft.com/oauth2/v2.0/authorize"), "{url}");
}

#[tokio::test]
async fn e2e_0144_r2_003_a_connection_stores_the_account_and_encrypts_the_token() {
    let sk = Sk::new().await;
    sk.connect(OWNER).await;
    let acc = sk.store().account(OWNER).await.unwrap().unwrap();
    assert_eq!(acc.email, "alice@example.com", "lower case, the mail first");
    let token = sk.store().refresh_token(OWNER).await.unwrap().unwrap();
    assert_eq!(token.expose(), REFRESH);
    let raw = std::fs::read(sk.dir.path().join("admin.db")).unwrap();
    assert!(!String::from_utf8_lossy(&raw).contains(REFRESH), "stored encrypted");
    assert!(sk.ms.m.lock().unwrap().scopes.iter().all(|s| s.contains("offline_access")));
}

#[tokio::test]
async fn e2e_0144_r2_004_the_user_name_answers_when_the_account_has_no_mail() {
    let sk = Sk::new().await;
    sk.ms.m.lock().unwrap().mail_missing = true;
    sk.ms.m.lock().unwrap().email = "Only.Upn@Example.com".into();
    sk.connect(OWNER).await;
    let acc = sk.store().account(OWNER).await.unwrap().unwrap();
    assert_eq!(acc.email, "only.upn@example.com");
}

#[tokio::test]
async fn e2e_0144_r2_005_a_state_cannot_be_used_twice_nor_by_another_person() {
    let sk = Sk::new().await;
    let url = service::begin_connect(&sk.state, OWNER, REDIRECT).unwrap();
    let st = Sk::state_of(&url);
    let other =
        service::finish_connect(&sk.state, "mallory@example.com", GOOD_CODE, &st, REDIRECT).await;
    assert_eq!(other.unwrap_err().code, "ERR_FORBIDDEN");
    // The refused try spent it: even the right person cannot reuse it.
    let again = service::finish_connect(&sk.state, OWNER, GOOD_CODE, &st, REDIRECT).await;
    assert_eq!(again.unwrap_err().code, "ERR_FORBIDDEN");
    let unknown = service::finish_connect(&sk.state, OWNER, GOOD_CODE, "nope", REDIRECT).await;
    assert_eq!(unknown.unwrap_err().code, "ERR_FORBIDDEN");
    assert!(sk.store().account(OWNER).await.unwrap().is_none());
    assert_eq!(sk.ms.count("token:"), 0, "Microsoft is not even asked");
}

#[tokio::test]
async fn e2e_0144_r2_006_a_refused_code_stores_nothing() {
    let sk = Sk::new().await;
    let url = service::begin_connect(&sk.state, OWNER, REDIRECT).unwrap();
    let e = service::finish_connect(&sk.state, OWNER, "bad-code", &Sk::state_of(&url), REDIRECT)
        .await
        .unwrap_err();
    assert!(!e.message.contains("bad-code"), "{}", e.message);
    assert!(sk.store().account(OWNER).await.unwrap().is_none());
}

#[tokio::test]
async fn e2e_0144_r2_007_no_refresh_token_means_no_account_and_the_reason_is_clear() {
    let sk = Sk::new().await;
    sk.ms.m.lock().unwrap().no_refresh = true;
    let url = service::begin_connect(&sk.state, OWNER, REDIRECT).unwrap();
    let e = service::finish_connect(&sk.state, OWNER, GOOD_CODE, &Sk::state_of(&url), REDIRECT)
        .await
        .unwrap_err();
    assert!(e.message.contains("offline_access"), "{}", e.message);
    assert!(sk.store().account(OWNER).await.unwrap().is_none());
}

#[tokio::test]
async fn e2e_0144_r2_008_a_disabled_sharepoint_connects_nobody() {
    let sk = Sk::with(|c| c.sharepoint.enabled = false).await;
    let e = service::begin_connect(&sk.state, OWNER, REDIRECT).unwrap_err();
    assert_eq!(e.code, "ERR_NOT_SUPPORTED");
    assert!(service::disconnect(&sk.state, OWNER).await.is_err());
}

#[tokio::test]
async fn e2e_0144_r2_009_disconnecting_removes_the_token_and_puts_the_links_to_reconnect() {
    let sk = Sk::new().await;
    sk.linked().await;
    assert!(service::disconnect(&sk.state, OWNER).await.unwrap());
    assert!(sk.store().refresh_token(OWNER).await.unwrap().is_none());
    assert_eq!(sk.store().link("proj").await.unwrap().unwrap().state, "reconnect");
    assert!(!service::disconnect(&sk.state, OWNER).await.unwrap(), "nothing left to remove");
    sk.connect(OWNER).await;
    assert_eq!(sk.store().link("proj").await.unwrap().unwrap().state, "ok", "connecting again");
}
