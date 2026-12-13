//! SPEC-0136 R5: restore into an empty install, refusals before any write.

use super::e2e::{Bk, KEY, at};
use super::objects::Bucket;
use super::restore::restore;
use super::{archive, service};
use crate::config::ServerConfig;
use crate::storage::RelationalRegistry;
use std::sync::Arc;

struct Dest {
    _dir: tempfile::TempDir,
    config: ServerConfig,
    registry: Arc<RelationalRegistry>,
}

fn dest(bk: &Bk) -> Dest {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut config = ServerConfig::default();
    config.infra.admin.path = root.join("admin.db").display().to_string();
    config.infra.meta.dir = root.join("volumes").display().to_string();
    config.infra.blob.dir = root.join("blobs").display().to_string();
    config.backup = bk.state.config.backup.clone();
    let registry = crate::storage::test_registry();
    registry.set_master_key(Some(KEY));
    Dest { _dir: dir, config, registry }
}

fn bucket(bk: &Bk) -> Bucket {
    Bucket::new(&bk.state.config.backup).unwrap()
}

async fn backed_up() -> Bk {
    let bk = Bk::new().await;
    service::tick(&bk.state, at(1, 0)).await.unwrap();
    bk
}

async fn go(
    bk: &Bk,
    d: &Dest,
    name: &str,
    key: Option<[u8; 32]>,
) -> crate::errors::Result<super::restore::Report> {
    restore(&d.config, &d.registry, &bucket(bk), name, key).await
}

/// Nothing at all was written to the destination.
fn untouched(d: &Dest) -> bool {
    !std::path::Path::new(&d.config.infra.admin.path).exists()
        && !std::path::Path::new(&d.config.infra.meta.dir).exists()
        && !std::path::Path::new(&d.config.infra.blob.dir).exists()
}

async fn put_snapshot(bk: &Bk, name: &str, data: &[u8]) {
    bucket(bk).put(&format!("snapshots/{name}"), data).await.unwrap();
}

const LATE: &str = "fsa-20990101T000000Z-deadbeef.tar.gz";

#[tokio::test]
async fn e2e_0136_r5_001_a_round_trip_brings_back_projects_and_files() {
    let bk = backed_up().await;
    let d = dest(&bk);
    let report = go(&bk, &d, "latest", Some(KEY)).await.unwrap();
    assert!(report.rows > 0 && report.blobs > 0, "{report:?}");
    let config = Arc::new(d.config.clone());
    let admin = crate::storage::build_admin_store(&config, &d.registry).await.unwrap();
    admin.connect().await.unwrap();
    assert!(admin.list_all_projects().await.unwrap().iter().any(|p| p.id == "proj"));
    let stores = crate::storage::StoreManager::new(config, d.registry);
    let client = stores.client("proj").await.unwrap();
    assert_eq!(client.read_text("/a.txt").await.unwrap(), "hello");
}

#[tokio::test]
async fn e2e_0136_r5_002_a_named_snapshot_is_restored_not_the_latest() {
    let bk = backed_up().await;
    let first = bk.snapshots()[0].rsplit('/').next().unwrap().to_string();
    service::run_now(&bk.state, "manual", at(2, 0)).await.unwrap();
    let d = dest(&bk);
    let report = go(&bk, &d, &first, Some(KEY)).await.unwrap();
    assert_eq!(report.snapshot, first);
    let err = go(&bk, &dest(&bk), "fsa-20000101T000000Z-00000000.tar.gz", Some(KEY)).await;
    assert!(err.is_err());
}

#[tokio::test]
async fn e2e_0136_r5_003_a_destination_with_a_project_is_refused_and_untouched() {
    let bk = backed_up().await;
    let d = dest(&bk);
    let admin =
        crate::storage::build_admin_store(&Arc::new(d.config.clone()), &d.registry).await.unwrap();
    admin.connect().await.unwrap();
    admin.create_project("other", "bob@example.com").await.unwrap();
    let err = go(&bk, &d, "latest", Some(KEY)).await.unwrap_err();
    assert!(err.message.contains("already holds"), "{}", err.message);
    assert!(!std::path::Path::new(&d.config.infra.blob.dir).exists());
    assert!(!std::path::Path::new(&d.config.infra.meta.dir).exists());
}

#[tokio::test]
async fn e2e_0136_r5_004_another_master_key_is_refused_before_any_write() {
    let bk = backed_up().await;
    let d = dest(&bk);
    let err = go(&bk, &d, "latest", Some([9u8; 32])).await.unwrap_err();
    assert!(err.message.contains("master key"), "{}", err.message);
    assert!(untouched(&d));
}

#[tokio::test]
async fn e2e_0136_r5_005_no_master_key_is_refused_before_any_write() {
    let bk = backed_up().await;
    let d = dest(&bk);
    let err = go(&bk, &d, "latest", None).await.unwrap_err();
    assert!(err.message.contains("no master key"), "{}", err.message);
    assert!(untouched(&d));
}

#[tokio::test]
async fn e2e_0136_r5_006_a_newer_version_is_refused() {
    let bk = backed_up().await;
    let mut snapshot = bk.open(&bk.snapshots()[0]);
    snapshot.manifest.app_version = "999.0.0".into();
    let data = archive::build(&snapshot.manifest, &snapshot.files).unwrap();
    put_snapshot(&bk, LATE, &data).await;
    let d = dest(&bk);
    let err = go(&bk, &d, "latest", Some(KEY)).await.unwrap_err();
    assert!(err.message.contains("newer"), "{}", err.message);
    assert!(untouched(&d));
}

#[tokio::test]
async fn e2e_0136_r5_007_a_corrupt_or_truncated_archive_is_refused() {
    let bk = backed_up().await;
    let good = bk.s3.get(super::e2e::BUCKET, &bk.snapshots()[0]).unwrap();
    put_snapshot(&bk, LATE, &good[..good.len() / 2]).await;
    let d = dest(&bk);
    let err = go(&bk, &d, "latest", Some(KEY)).await.unwrap_err();
    assert!(err.message.contains("corrupt"), "{}", err.message);
    assert!(untouched(&d));
}

#[tokio::test]
async fn e2e_0136_r5_008_a_checksum_that_differs_is_refused() {
    let bk = backed_up().await;
    let mut snapshot = bk.open(&bk.snapshots()[0]);
    snapshot.manifest.tables[0].sha256 = "0".repeat(64);
    let data = archive::build(&snapshot.manifest, &snapshot.files).unwrap();
    put_snapshot(&bk, LATE, &data).await;
    let d = dest(&bk);
    let err = go(&bk, &d, "latest", Some(KEY)).await.unwrap_err();
    assert!(err.message.contains("checksum"), "{}", err.message);
    assert!(untouched(&d));
}

#[tokio::test]
async fn e2e_0136_r5_009_a_blob_missing_from_the_bucket_is_refused_before_any_write() {
    let bk = backed_up().await;
    let snapshot = bk.open(&bk.snapshots()[0]);
    let (project, keys) = snapshot.manifest.blobs.iter().next().unwrap();
    bucket(&bk).delete(&format!("blobs/{project}/{}", keys[0])).await.unwrap();
    let d = dest(&bk);
    let err = go(&bk, &d, "latest", Some(KEY)).await.unwrap_err();
    assert!(err.message.contains("missing"), "{}", err.message);
    assert!(!std::path::Path::new(&d.config.infra.blob.dir).exists());
    assert!(!std::path::Path::new(&d.config.infra.meta.dir).exists());
}

#[tokio::test]
async fn e2e_0136_r5_010_sessions_and_the_infra_row_are_not_restored() {
    let bk = backed_up().await;
    let d = dest(&bk);
    go(&bk, &d, "latest", Some(KEY)).await.unwrap();
    let db = crate::storage::open_admin_db(&d.config, &d.registry).await.unwrap();
    use crate::storage::rel::Query;
    let sessions = db.query(&Query::new("SELECT 1 FROM local_session")).await.unwrap();
    assert!(sessions.is_empty());
    let infra =
        db.query(&Query::new("SELECT 1 FROM server_setting WHERE section='infra'")).await.unwrap();
    assert!(infra.is_empty());
}

#[tokio::test]
async fn e2e_0137_r6_008_drive_accounts_and_links_travel_with_the_backup() {
    let bk = Bk::new().await;
    let store = bk.state.admin.drive().unwrap();
    store
        .save_account("bob@example.com", "bob@gmail.com", "refresh-token-plain-xyz")
        .await
        .unwrap();
    let link = crate::drive::store::Link {
        project_id: "proj".into(),
        folder_id: "folder-0000000001".into(),
        folder_name: "Shared".into(),
        target_dir: "/drive".into(),
        owner: "bob@example.com".into(),
        state: "ok".into(),
        last_at: None,
        last_status: None,
        last_summary: None,
        last_error: None,
    };
    store.put_link(&link).await.unwrap();
    service::tick(&bk.state, at(1, 0)).await.unwrap();
    let snapshot = bk.open(&bk.snapshots()[0]);
    let accounts =
        String::from_utf8(snapshot.files["tables/admin.drive_account.ndjson"].clone()).unwrap();
    assert!(accounts.contains("bob@gmail.com") && !accounts.contains("refresh-token-plain-xyz"));
    let d = dest(&bk);
    go(&bk, &d, "latest", Some(KEY)).await.unwrap();
    let admin =
        crate::storage::build_admin_store(&Arc::new(d.config.clone()), &d.registry).await.unwrap();
    admin.connect().await.unwrap();
    admin.set_master_key(Some(KEY));
    let back = admin.drive().unwrap();
    assert_eq!(back.link("proj").await.unwrap().unwrap().folder_name, "Shared");
    assert_eq!(
        back.refresh_token("bob@example.com").await.unwrap().unwrap().expose(),
        "refresh-token-plain-xyz"
    );
}
