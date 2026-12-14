//! SPEC-0138 R5: an install made before the registry.

use super::e2e::{ADMIN, Bx, KEY};
use super::legacy::{DEFAULT_NAME, migrate_legacy};

async fn legacy_install(bx: &Bx, ids: &[&str]) {
    for id in ids {
        bx.state.admin.create_project(id, "owner@example.com").await.unwrap();
        bx.state.stores.provision_volume(id).await.unwrap();
    }
}

#[tokio::test]
async fn e2e_0138_r5_001_projects_move_to_a_default_backend_and_their_files_stay_readable() {
    let bx = Bx::new().await;
    legacy_install(&bx, &["p1", "p2"]).await;
    let client = bx.state.stores.client("p1").await.unwrap();
    client.write_bytes_atomic("/f.txt", b"written before").await.unwrap();
    let moved = migrate_legacy(&bx.state.config, &bx.store(), Some(KEY)).await.unwrap();
    assert_eq!(moved.projects, 2);
    let row = bx.store().find(DEFAULT_NAME).await.unwrap().unwrap();
    assert_eq!(row.kind, "local");
    assert_eq!(row.config["dir"], bx.state.config.infra.blob.dir);
    assert_eq!(bx.store().access(&row.id).await.unwrap(), vec!["*".to_string()]);
    let fresh = crate::storage::StoreManager::new(
        bx.state.config.clone(),
        bx.state.stores.relational().clone(),
    );
    assert_eq!(
        fresh.client("p1").await.unwrap().read_bytes("/f.txt").await.unwrap(),
        b"written before"
    );
}

#[tokio::test]
async fn e2e_0138_r5_002_a_second_run_changes_nothing() {
    let bx = Bx::new().await;
    legacy_install(&bx, &["p1"]).await;
    migrate_legacy(&bx.state.config, &bx.store(), Some(KEY)).await.unwrap();
    let again = migrate_legacy(&bx.state.config, &bx.store(), Some(KEY)).await.unwrap();
    assert_eq!(again.projects, 0);
    assert_eq!(bx.store().list().await.unwrap().len(), 1);
}

#[tokio::test]
async fn e2e_0138_r5_003_a_fresh_install_creates_nothing() {
    let bx = Bx::new().await;
    let moved = migrate_legacy(&bx.state.config, &bx.store(), Some(KEY)).await.unwrap();
    assert_eq!((moved.backend, moved.projects), (None, 0));
    assert!(bx.store().list().await.unwrap().is_empty());
}

#[tokio::test]
async fn e2e_0138_r5_004_an_s3_install_keeps_its_endpoint_and_its_encrypted_keys() {
    let bx = Bx::new().await;
    let endpoint = bx.s3.endpoint.clone();
    let bx = Bx::with(|c| {
        c.infra.blob.backend = "minio".into();
        c.infra.blob.endpoint = endpoint;
        c.infra.blob.access_key = "legacy-access-key".into();
        c.infra.blob.secret_key = "legacy-secret-key-1234".into();
    })
    .await;
    legacy_install(&bx, &["p1"]).await;
    migrate_legacy(&bx.state.config, &bx.store(), Some(KEY)).await.unwrap();
    let row = bx.store().find("default").await.unwrap().unwrap();
    assert_eq!(row.kind, "s3");
    let secrets = bx.store().secrets(&row.id, Some(KEY)).await.unwrap();
    assert_eq!(secrets["secret_key"], "legacy-secret-key-1234");
    let raw = std::fs::read(bx.dir.path().join("admin.db")).unwrap();
    assert!(!String::from_utf8_lossy(&raw).contains("legacy-secret-key-1234"));
}

#[tokio::test]
async fn e2e_0138_r5_005_without_a_master_key_s3_projects_stay_on_infra_blob() {
    let bx = Bx::with(|c| {
        c.infra.blob.backend = "minio".into();
        c.infra.blob.endpoint = "http://127.0.0.1:1".into();
        c.infra.blob.access_key = "a".into();
        c.infra.blob.secret_key = "b".into();
    })
    .await;
    bx.state.admin.create_project("p1", "o@example.com").await.unwrap();
    let moved = migrate_legacy(&bx.state.config, &bx.store(), None).await.unwrap();
    assert_eq!(moved.projects, 0);
    assert_eq!(bx.store().project_backend("p1").await.unwrap(), None);
}

#[tokio::test]
async fn e2e_0138_r5_006_a_none_install_is_left_alone() {
    let bx = Bx::with(|c| c.infra.blob.backend = "none".into()).await;
    bx.state.admin.create_project("p1", "o@example.com").await.unwrap();
    let moved = migrate_legacy(&bx.state.config, &bx.store(), Some(KEY)).await.unwrap();
    assert_eq!(moved.projects, 0);
}

#[tokio::test]
async fn e2e_0138_r5_007_projects_that_already_have_a_backend_are_untouched() {
    let bx = Bx::new().await;
    let other = bx.make_local("other", &["*"]).await;
    bx.project(ADMIN, "chosen", "other").await;
    bx.state.admin.create_project("old", "o@example.com").await.unwrap();
    let moved = migrate_legacy(&bx.state.config, &bx.store(), Some(KEY)).await.unwrap();
    assert_eq!(moved.projects, 1);
    assert_eq!(
        bx.store().project_backend("chosen").await.unwrap().as_deref(),
        other["id"].as_str()
    );
    assert_ne!(bx.store().project_backend("old").await.unwrap().as_deref(), other["id"].as_str());
}
