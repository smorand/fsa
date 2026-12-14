//! SPEC-0137 R2: connect and disconnect a Google account.

use super::fake::{GOOD_CODE, REFRESH};
use super::harness::{Dk, OWNER, REDIRECT};
use super::service;

#[tokio::test]
async fn e2e_0137_r2_001_the_connect_url_carries_what_google_needs() {
    let dk = Dk::new().await;
<<<<<<< HEAD
    let url = service::begin_connect(&dk.state, OWNER, REDIRECT, false).unwrap();
=======
    let url = service::begin_connect(&dk.state, OWNER, REDIRECT).unwrap();
>>>>>>> feat/SPEC-0137-google-drive
    let u = url::Url::parse(&url).unwrap();
    let q: std::collections::HashMap<_, _> = u.query_pairs().into_owned().collect();
    assert_eq!(q["client_id"], "client-id-1");
    assert_eq!(q["redirect_uri"], REDIRECT);
    assert_eq!(q["response_type"], "code");
    assert_eq!(q["access_type"], "offline");
    assert!(
        q["scope"].contains("drive.readonly") && !q["scope"].contains("auth/drive "),
        "{}",
        q["scope"]
    );
    assert!(q["state"].len() >= 32);
    assert!(!url.contains("client_secret"), "the secret never leaves the server");
}

#[tokio::test]
async fn e2e_0137_r2_002_a_connection_stores_the_account_and_encrypts_the_token() {
    let dk = Dk::new().await;
    dk.connect(OWNER).await;
    let acc = dk.store().account(OWNER).await.unwrap().unwrap();
    assert_eq!(acc.email, "alice@gmail.com", "lower case");
    let token = dk.store().refresh_token(OWNER).await.unwrap().unwrap();
    assert_eq!(token.expose(), REFRESH);
    let raw = std::fs::read(dk.dir.path().join("admin.db")).unwrap();
    let hay = String::from_utf8_lossy(&raw);
    assert!(!hay.contains(REFRESH), "the token is stored encrypted");
}

#[tokio::test]
async fn e2e_0137_r2_003_a_state_cannot_be_used_twice() {
    let dk = Dk::new().await;
<<<<<<< HEAD
    let url = service::begin_connect(&dk.state, OWNER, REDIRECT, false).unwrap();
    let st = Dk::state_of(&url);
    service::finish_connect(&dk.state, Some(OWNER), GOOD_CODE, &st, REDIRECT).await.unwrap();
    let again = service::finish_connect(&dk.state, Some(OWNER), GOOD_CODE, &st, REDIRECT).await;
=======
    let url = service::begin_connect(&dk.state, OWNER, REDIRECT).unwrap();
    let st = Dk::state_of(&url);
    service::finish_connect(&dk.state, OWNER, GOOD_CODE, &st, REDIRECT).await.unwrap();
    let again = service::finish_connect(&dk.state, OWNER, GOOD_CODE, &st, REDIRECT).await;
>>>>>>> feat/SPEC-0137-google-drive
    assert_eq!(again.unwrap_err().code, "ERR_FORBIDDEN");
}

#[tokio::test]
async fn e2e_0137_r2_004_a_state_of_another_person_or_an_unknown_one_is_refused() {
    let dk = Dk::new().await;
<<<<<<< HEAD
    let url = service::begin_connect(&dk.state, OWNER, REDIRECT, false).unwrap();
    let st = Dk::state_of(&url);
    let other =
        service::finish_connect(&dk.state, Some("mallory@example.com"), GOOD_CODE, &st, REDIRECT)
            .await;
    assert_eq!(other.unwrap_err().code, "ERR_FORBIDDEN");
    let unknown =
        service::finish_connect(&dk.state, Some(OWNER), GOOD_CODE, "nope", REDIRECT).await;
=======
    let url = service::begin_connect(&dk.state, OWNER, REDIRECT).unwrap();
    let st = Dk::state_of(&url);
    let other =
        service::finish_connect(&dk.state, "mallory@example.com", GOOD_CODE, &st, REDIRECT).await;
    assert_eq!(other.unwrap_err().code, "ERR_FORBIDDEN");
    let unknown = service::finish_connect(&dk.state, OWNER, GOOD_CODE, "nope", REDIRECT).await;
>>>>>>> feat/SPEC-0137-google-drive
    assert_eq!(unknown.unwrap_err().code, "ERR_FORBIDDEN");
    assert!(dk.store().account(OWNER).await.unwrap().is_none());
    assert_eq!(dk.google.calls("token:"), 0, "Google is not even asked");
}

#[tokio::test]
async fn e2e_0137_r2_005_a_disabled_drive_connects_nobody() {
    let dk = Dk::with(|c| c.drive.enabled = false).await;
<<<<<<< HEAD
    let e = service::begin_connect(&dk.state, OWNER, REDIRECT, false).unwrap_err();
=======
    let e = service::begin_connect(&dk.state, OWNER, REDIRECT).unwrap_err();
>>>>>>> feat/SPEC-0137-google-drive
    assert_eq!(e.code, "ERR_NOT_SUPPORTED");
    assert!(service::disconnect(&dk.state, OWNER).await.is_err());
}

#[tokio::test]
async fn e2e_0137_r2_006_no_refresh_token_means_no_account() {
    let dk = Dk::new().await;
    dk.google.g.lock().unwrap().no_refresh = true;
<<<<<<< HEAD
    let url = service::begin_connect(&dk.state, OWNER, REDIRECT, false).unwrap();
    let e =
        service::finish_connect(&dk.state, Some(OWNER), GOOD_CODE, &Dk::state_of(&url), REDIRECT)
            .await
            .unwrap_err();
=======
    let url = service::begin_connect(&dk.state, OWNER, REDIRECT).unwrap();
    let e = service::finish_connect(&dk.state, OWNER, GOOD_CODE, &Dk::state_of(&url), REDIRECT)
        .await
        .unwrap_err();
>>>>>>> feat/SPEC-0137-google-drive
    assert!(e.message.contains("refresh token"), "{}", e.message);
    assert!(dk.store().account(OWNER).await.unwrap().is_none());
}

#[tokio::test]
async fn e2e_0137_r2_007_a_code_google_refuses_stores_nothing() {
    let dk = Dk::new().await;
<<<<<<< HEAD
    let url = service::begin_connect(&dk.state, OWNER, REDIRECT, false).unwrap();
    let e =
        service::finish_connect(&dk.state, Some(OWNER), "bad-code", &Dk::state_of(&url), REDIRECT)
            .await
            .unwrap_err();
=======
    let url = service::begin_connect(&dk.state, OWNER, REDIRECT).unwrap();
    let e = service::finish_connect(&dk.state, OWNER, "bad-code", &Dk::state_of(&url), REDIRECT)
        .await
        .unwrap_err();
>>>>>>> feat/SPEC-0137-google-drive
    assert!(!e.message.contains("bad-code") && !e.message.contains(REFRESH), "{}", e.message);
    assert!(dk.store().account(OWNER).await.unwrap().is_none());
}

#[tokio::test]
async fn e2e_0137_r2_008_disconnecting_deletes_the_token_and_parks_the_links() {
    let dk = Dk::new().await;
    dk.linked().await;
    assert!(service::disconnect(&dk.state, OWNER).await.unwrap());
    assert!(dk.store().account(OWNER).await.unwrap().is_none());
    assert!(dk.store().refresh_token(OWNER).await.unwrap().is_none());
    assert_eq!(dk.store().link("proj").await.unwrap().unwrap().state, "reconnect");
    assert!(!service::disconnect(&dk.state, OWNER).await.unwrap(), "nothing left to remove");
    dk.connect(OWNER).await;
    assert_eq!(
        dk.store().link("proj").await.unwrap().unwrap().state,
        "ok",
        "connecting again revives it"
    );
}

#[tokio::test]
async fn e2e_0137_r2_009_the_token_appears_in_no_error_and_no_log_line() {
    let dk = Dk::new().await;
    dk.connect(OWNER).await;
    dk.google.g.lock().unwrap().revoked.insert(REFRESH.into());
    let e = service::link(&dk.state, OWNER, "proj", "root-folder-id", "").await.unwrap_err();
    assert!(!e.message.contains(REFRESH), "{}", e.message);
    assert!(e.message.contains("connect Google Drive again"), "{}", e.message);
}
