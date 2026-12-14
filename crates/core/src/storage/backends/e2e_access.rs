//! SPEC-0138 R2: who may use a backend.

use super::e2e::{ADMIN, ANN, BOB, Bx};
use crate::tools::backends as ops;
use serde_json::json;

#[tokio::test]
async fn e2e_0138_r2_001_a_new_backend_is_for_nobody_but_the_admin() {
    let bx = Bx::new().await;
    bx.make_local("a", &[]).await;
    assert!(
        ops::list_backends(&bx.state, ANN).await.unwrap()["backends"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        ops::list_backends(&bx.state, ADMIN).await.unwrap()["backends"].as_array().unwrap().len(),
        1
    );
}

#[tokio::test]
async fn e2e_0138_r2_002_a_listed_person_and_everyone_are_allowed() {
    let bx = Bx::new().await;
    bx.make_local("ann-only", &[ANN]).await;
    bx.make_local("all", &["*"]).await;
    let ann: Vec<String> = ops::list_backends(&bx.state, ANN).await.unwrap()["backends"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(ann, vec!["all", "ann-only"]);
    let bob = ops::list_backends(&bx.state, BOB).await.unwrap();
    assert_eq!(bob["backends"].as_array().unwrap().len(), 1);
    assert_eq!(bob["backends"][0]["name"], "all");
}

#[tokio::test]
async fn e2e_0138_r2_003_the_list_is_lower_cased_deduplicated_and_without_blanks() {
    let bx = Bx::new().await;
    let a = bx.make_local("a", &[]).await;
    let out = ops::set_backend_access(
        &bx.state,
        ADMIN,
        a["id"].as_str().unwrap(),
        &["Ann@Example.com".into(), " ann@example.com ".into(), "".into(), "*".into()],
    )
    .await
    .unwrap();
    assert_eq!(out["access"], json!(["*", "ann@example.com"]));
}

#[tokio::test]
async fn e2e_0138_r2_004_the_list_is_replaced_not_added_to() {
    let bx = Bx::new().await;
    let a = bx.make_local("a", &[ANN, BOB]).await;
    ops::set_backend_access(&bx.state, ADMIN, "a", &[BOB.into()]).await.unwrap();
    assert_eq!(bx.store().access(a["id"].as_str().unwrap()).await.unwrap(), vec![BOB.to_string()]);
    assert!(ops::choose_backend(&bx.state, ANN, Some("a")).await.is_err());
}

#[tokio::test]
async fn e2e_0138_r2_005_an_unlisted_backend_answers_as_a_missing_one() {
    let bx = Bx::new().await;
    bx.make_local("secret-place", &[BOB]).await;
    let unlisted = ops::choose_backend(&bx.state, ANN, Some("secret-place")).await.unwrap_err();
    let missing = ops::choose_backend(&bx.state, ANN, Some("nope")).await.unwrap_err();
    assert_eq!(unlisted.code, "ERR_NOT_FOUND");
    assert_eq!(missing.code, unlisted.code);
    assert!(!unlisted.message.contains("exists"), "{}", unlisted.message);
}

#[tokio::test]
async fn e2e_0138_r2_006_a_forged_identifier_gets_nothing_either() {
    let bx = Bx::new().await;
    let a = bx.make_local("a", &[BOB]).await;
    let id = a["id"].as_str().unwrap();
    let e = ops::choose_backend(&bx.state, ANN, Some(id)).await.unwrap_err();
    assert_eq!(e.code, "ERR_NOT_FOUND");
    let e = crate::tools::admin::create_own_project(&bx.state, ANN, "forged-1", Some(id))
        .await
        .unwrap_err();
    assert_eq!(e.code, "ERR_NOT_FOUND");
    assert!(bx.state.admin.get_project("forged-1").await.unwrap().is_none());
}

#[tokio::test]
async fn e2e_0138_r2_007_removing_a_person_keeps_her_projects_working() {
    let bx = Bx::new().await;
    bx.make_local("a", &[ANN]).await;
    bx.project(ANN, "annproj", "a").await;
    ops::set_backend_access(&bx.state, ADMIN, "a", &[]).await.unwrap();
    let client = bx.state.stores.client("annproj").await.unwrap();
    client.write_bytes_atomic("/f.txt", b"still here").await.unwrap();
    assert_eq!(client.read_bytes("/f.txt").await.unwrap(), b"still here");
    let e = crate::tools::admin::create_own_project(&bx.state, ANN, "second-1", Some("a"))
        .await
        .unwrap_err();
    assert_eq!(e.code, "ERR_NOT_FOUND", "but she cannot make a new one there");
}

#[tokio::test]
async fn e2e_0138_r2_008_the_platform_admin_may_use_any_backend() {
    let bx = Bx::new().await;
    bx.make_local("a", &[]).await;
    assert!(ops::choose_backend(&bx.state, ADMIN, Some("a")).await.unwrap().is_some());
}

#[tokio::test]
async fn e2e_0138_r2_009_the_access_of_a_missing_backend_is_not_found() {
    let bx = Bx::new().await;
    let e = ops::set_backend_access(&bx.state, ADMIN, "ghost", &[ANN.into()]).await.unwrap_err();
    assert_eq!(e.code, "ERR_NOT_FOUND");
}
