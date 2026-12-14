//! SPEC-0138 R3 and R4: the choice at creation and the storage of each project.

use super::e2e::{ADMIN, ANN, BOB, Bx};
use crate::tools::admin::create_own_project;
use crate::tools::backends as ops;

fn prefix() -> String {
    crate::config::BlobConfig::default().bucket_prefix
}

fn blob_files(dir: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![std::path::PathBuf::from(dir)];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                out.push(p.display().to_string());
            }
        }
    }
    out
}

#[tokio::test]
async fn e2e_0138_r3_001_the_only_allowed_backend_is_the_default() {
    let bx = Bx::new().await;
    let a = bx.make_local("a", &["*"]).await;
    create_own_project(&bx.state, ANN, "proj1", None).await.unwrap();
    assert_eq!(bx.store().project_backend("proj1").await.unwrap().as_deref(), a["id"].as_str());
}

#[tokio::test]
async fn e2e_0138_r3_002_several_allowed_backends_need_a_choice_by_name_or_id() {
    let bx = Bx::new().await;
    let a = bx.make_local("alpha", &["*"]).await;
    bx.make_local("beta", &["*"]).await;
    let e = create_own_project(&bx.state, ANN, "proj1", None).await.unwrap_err();
    assert!(e.message.contains("alpha, beta"), "{}", e.message);
    assert!(bx.state.admin.get_project("proj1").await.unwrap().is_none());
    create_own_project(&bx.state, ANN, "proj1", Some("BETA")).await.unwrap();
    create_own_project(&bx.state, ANN, "proj2", a["id"].as_str()).await.unwrap();
    assert_eq!(bx.store().project_backend("proj2").await.unwrap().as_deref(), a["id"].as_str());
}

#[tokio::test]
async fn e2e_0138_r3_003_a_person_with_no_backend_cannot_create_a_project() {
    let bx = Bx::new().await;
    bx.make_local("a", &[BOB]).await;
    bx.state.stores.relational().require_backends();
    let e = create_own_project(&bx.state, ANN, "proj1", None).await.unwrap_err();
    assert!(e.message.contains("no storage backend is available"), "{}", e.message);
    assert!(bx.state.admin.get_project("proj1").await.unwrap().is_none());
}

#[tokio::test]
async fn e2e_0138_r3_004_a_fresh_server_creates_no_project_until_a_backend_exists() {
    let bx = Bx::new().await;
    bx.state.stores.relational().require_backends();
    let e = create_own_project(&bx.state, ADMIN, "proj1", None).await.unwrap_err();
    assert!(e.message.contains("no storage backend"), "{}", e.message);
    bx.make_local("first", &[]).await;
    create_own_project(&bx.state, ADMIN, "proj1", None).await.unwrap();
}

#[tokio::test]
async fn e2e_0138_r3_005_an_unknown_backend_name_is_refused_and_leaves_no_project() {
    let bx = Bx::new().await;
    bx.make_local("a", &["*"]).await;
    let e = create_own_project(&bx.state, ANN, "proj1", Some("nope")).await.unwrap_err();
    assert_eq!(e.code, "ERR_NOT_FOUND");
    assert!(e.message.contains("nope"));
    assert!(bx.state.admin.get_project("proj1").await.unwrap().is_none());
}

#[tokio::test]
async fn e2e_0138_r3_006_an_admin_creating_for_another_owner_uses_her_own_access() {
    let bx = Bx::new().await;
    bx.make_local("a", &[]).await;
    crate::tools::admin::provision_project(&bx.state, ADMIN, "for-ann", ANN, Some("a"))
        .await
        .unwrap();
    assert!(bx.store().project_backend("for-ann").await.unwrap().is_some());
}

#[tokio::test]
async fn e2e_0138_r3_007_an_embedded_server_with_no_backend_still_follows_infra_blob() {
    let bx = Bx::new().await;
    create_own_project(&bx.state, ADMIN, "legacy", None).await.unwrap();
    assert_eq!(bx.store().project_backend("legacy").await.unwrap(), None);
    let client = bx.state.stores.client("legacy").await.unwrap();
    client.write_bytes_atomic("/f", b"x").await.unwrap();
    assert!(!blob_files(&bx.state.config.infra.blob.dir).is_empty());
}

#[tokio::test]
async fn e2e_0138_r3_008_a_backend_that_fails_to_provision_leaves_no_project() {
    let bx = Bx::new().await;
    let dir = bx.local_dir("a");
    bx.make_local("a", &["*"]).await;
    std::fs::remove_dir_all(&dir).ok();
    std::fs::write(&dir, b"now a file").unwrap();
    let e = create_own_project(&bx.state, ANN, "proj1", None).await.unwrap_err();
    assert!(!e.message.is_empty());
    assert!(bx.state.admin.get_project("proj1").await.unwrap().is_none(), "rolled back");
}

#[tokio::test]
async fn e2e_0138_r4_001_the_files_of_a_project_land_in_its_backend_with_the_known_layout() {
    let bx = Bx::new().await;
    bx.make_local("a", &["*"]).await;
    create_own_project(&bx.state, ANN, "proj1", None).await.unwrap();
    let client = bx.state.stores.client("proj1").await.unwrap();
    client.write_bytes_atomic("/f.txt", b"hello").await.unwrap();
    let files = blob_files(&bx.local_dir("a"));
    assert_eq!(files.len(), 1, "{files:?}");
    assert!(
        files[0].contains(&format!("/{}proj1/", prefix()))
            && files[0]
                .ends_with("2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"),
        "{files:?}"
    );
    assert!(blob_files(&bx.state.config.infra.blob.dir).is_empty(), "nothing in the legacy folder");
}

#[tokio::test]
async fn e2e_0138_r4_002_two_projects_on_two_backends_do_not_share_anything() {
    let bx = Bx::new().await;
    bx.make_local("a", &["*"]).await;
    bx.make_local("b", &["*"]).await;
    bx.project(ANN, "proj-a", "a").await;
    bx.project(ANN, "proj-b", "b").await;
    bx.state
        .stores
        .client("proj-a")
        .await
        .unwrap()
        .write_bytes_atomic("/f", b"in a")
        .await
        .unwrap();
    bx.state
        .stores
        .client("proj-b")
        .await
        .unwrap()
        .write_bytes_atomic("/f", b"in b")
        .await
        .unwrap();
    assert_eq!(blob_files(&bx.local_dir("a")).len(), 1);
    assert_eq!(blob_files(&bx.local_dir("b")).len(), 1);
}

#[tokio::test]
async fn e2e_0138_r4_003_an_s3_backend_stores_the_blobs_of_its_projects() {
    let bx = Bx::new().await;
    ops::create_backend(&bx.state, ADMIN, "minio", "s3", &bx.s3_settings(), &["*".into()])
        .await
        .unwrap();
    create_own_project(&bx.state, ANN, "proj1", None).await.unwrap();
    bx.state
        .stores
        .client("proj1")
        .await
        .unwrap()
        .write_bytes_atomic("/f", b"s3 bytes")
        .await
        .unwrap();
    // The bucket itself shows as the empty key in the stand in.
    let keys: Vec<String> =
        bx.s3.keys(&format!("{}proj1", prefix())).into_iter().filter(|k| !k.is_empty()).collect();
    assert_eq!(keys.len(), 1, "{keys:?}");
}

#[tokio::test]
async fn e2e_0138_r4_004_git_objects_follow_the_backend_of_the_project() {
    let bx = Bx::new().await;
    bx.make_local("a", &["*"]).await;
    bx.project(ANN, "proj1", "a").await;
    let store = crate::storage::backends::legacy::blob_store(
        &bx.state.config,
        bx.state.stores.relational(),
        "proj1",
    )
    .await
    .unwrap();
    store.ensure_bucket().await.unwrap();
    let key = format!("git:{}", "a".repeat(40));
    store.put(&key, b"object").await.unwrap();
    assert!(blob_files(&bx.local_dir("a")).iter().any(|f| f.ends_with(&"a".repeat(40))));
}

#[tokio::test]
async fn e2e_0138_r4_005_removing_a_project_empties_its_bucket_in_its_own_backend() {
    let bx = Bx::new().await;
    bx.make_local("a", &["*"]).await;
    bx.project(ANN, "proj1", "a").await;
    bx.state.stores.client("proj1").await.unwrap().write_bytes_atomic("/f", b"x").await.unwrap();
    bx.state.stores.teardown_volume("proj1").await.unwrap();
    assert!(blob_files(&bx.local_dir("a")).is_empty());
}

#[tokio::test]
async fn e2e_0138_r4_006_an_unreachable_backend_is_an_error_and_metadata_stays() {
    let bx = Bx::new().await;
    bx.make_local("a", &["*"]).await;
    bx.project(ANN, "proj1", "a").await;
    bx.state.stores.client("proj1").await.unwrap().write_bytes_atomic("/f", b"x").await.unwrap();
    let fresh = crate::storage::StoreManager::new(
        bx.state.config.clone(),
        bx.state.stores.relational().clone(),
    );
    let dir = bx.local_dir("a");
    std::fs::rename(&dir, format!("{dir}.moved")).unwrap();
    std::fs::write(&dir, b"blocked").unwrap();
    assert!(fresh.client("proj1").await.is_err());
    assert!(bx.state.admin.get_project("proj1").await.unwrap().is_some(), "the project is intact");
}

#[tokio::test]
async fn e2e_0138_r4_007_a_backend_without_its_key_cannot_be_read_and_says_so() {
    let bx = Bx::new().await;
    ops::create_backend(&bx.state, ADMIN, "minio", "s3", &bx.s3_settings(), &["*".into()])
        .await
        .unwrap();
    bx.project(ANN, "proj1", "minio").await;
    bx.state.stores.relational().set_master_key(Some([1u8; 32]));
    let e = crate::storage::backends::legacy::blob_store(
        &bx.state.config,
        bx.state.stores.relational(),
        "proj1",
    )
    .await
    .err()
    .expect("another key cannot decrypt");
    assert!(e.message.contains("cannot be read with this key"), "{}", e.message);
}

// ---- backup and restore follow the backend (R4) ----

mod backup_follow {
    use super::super::e2e::{ADMIN, ANN, Bx, KEY, SECRET};
    use super::blob_files;
    use crate::backup::fake_s3::FakeS3;
    use crate::backup::objects::Bucket;
    use crate::backup::restore;
    use crate::config::ServerConfig;
    use crate::tools::admin::create_own_project;
    use crate::tools::backends as ops;
    use serde_json::json;
    use std::sync::Arc;

    async fn with_backup(store: &FakeS3) -> Bx {
        let endpoint = store.endpoint.clone();
        Bx::with(move |c| {
            c.backup.enabled = true;
            c.backup.endpoint = endpoint;
            c.backup.bucket = "saves".into();
            c.backup.access_key = crate::config::Secret::new("backup-access");
            c.backup.secret_key = crate::config::Secret::new("backup-secret-value-zzzz");
        })
        .await
    }

    struct Dest {
        _dir: tempfile::TempDir,
        config: ServerConfig,
        registry: Arc<crate::storage::RelationalRegistry>,
    }

    fn dest(bx: &Bx) -> Dest {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut config = ServerConfig::default();
        config.infra.admin.path = root.join("admin.db").display().to_string();
        config.infra.meta.dir = root.join("volumes").display().to_string();
        config.infra.blob.dir = root.join("blobs").display().to_string();
        config.backup = bx.state.config.backup.clone();
        let registry = crate::storage::test_registry();
        registry.set_master_key(Some(KEY));
        Dest { _dir: dir, config, registry }
    }

    async fn back_up(bx: &Bx) {
        crate::backup::run::backup(&bx.state, chrono::Utc::now()).await.unwrap();
    }

    async fn go(bx: &Bx, d: &Dest) -> crate::errors::Result<restore::Report> {
        let bucket = Bucket::new(&bx.state.config.backup).unwrap();
        restore::restore(&d.config, &d.registry, &bucket, "latest", Some(KEY)).await
    }

    #[tokio::test]
    async fn e2e_0138_r4_008_a_backup_and_a_restore_follow_the_backend_of_each_project() {
        let saves = FakeS3::start().await;
        let bx = with_backup(&saves).await;
        let a = bx.make_local("alpha", &["*"]).await;
        create_own_project(&bx.state, ANN, "proj-a", Some("alpha")).await.unwrap();
        bx.state
            .stores
            .client("proj-a")
            .await
            .unwrap()
            .write_bytes_atomic("/f.txt", b"kept")
            .await
            .unwrap();
        back_up(&bx).await;
        let d = dest(&bx);
        // The destination holds nothing but the folder the backend names: remove the source files.
        std::fs::remove_dir_all(bx.local_dir("alpha")).unwrap();
        let report = go(&bx, &d).await.unwrap();
        assert!(report.blobs >= 1 && report.rows > 0, "{report:?}");
        assert_eq!(
            blob_files(&bx.local_dir("alpha")).len(),
            1,
            "the blob went back to the backend of the project"
        );
        let admin = crate::storage::build_admin_store(&Arc::new(d.config.clone()), &d.registry)
            .await
            .unwrap();
        admin.connect().await.unwrap();
        let back = d.registry.backends().unwrap();
        assert_eq!(back.project_backend("proj-a").await.unwrap().as_deref(), a["id"].as_str());
        assert!(back.find("alpha").await.unwrap().is_some());
    }

    #[tokio::test]
    async fn e2e_0138_r4_009_a_backend_that_does_not_answer_stops_the_restore_before_any_write() {
        let saves = FakeS3::start().await;
        let store = FakeS3::start().await;
        let bx = with_backup(&saves).await;
        let settings = json!({"endpoint": store.endpoint, "access_key": "a", "secret_key": SECRET});
        ops::create_backend(&bx.state, ADMIN, "remote", "s3", &settings, &["*".into()])
            .await
            .unwrap();
        create_own_project(&bx.state, ANN, "proj-r", Some("remote")).await.unwrap();
        bx.state
            .stores
            .client("proj-r")
            .await
            .unwrap()
            .write_bytes_atomic("/f", b"x")
            .await
            .unwrap();
        back_up(&bx).await;
        let d = dest(&bx);
        drop(store);
        let e = go(&bx, &d).await.unwrap_err();
        assert!(
            e.message.contains("not reachable") || e.message.contains("missing"),
            "{}",
            e.message
        );
        assert!(!std::path::Path::new(&d.config.infra.blob.dir).exists(), "no blob was written");
        assert!(
            !std::path::Path::new(&d.config.infra.meta.dir).exists(),
            "no project volume was made"
        );
    }

    #[tokio::test]
    async fn e2e_0138_r4_010_a_snapshot_of_a_project_with_no_backend_restores_through_infra_blob() {
        let saves = FakeS3::start().await;
        let bx = with_backup(&saves).await;
        create_own_project(&bx.state, ADMIN, "legacy-1", None).await.unwrap();
        bx.state
            .stores
            .client("legacy-1")
            .await
            .unwrap()
            .write_bytes_atomic("/f", b"old")
            .await
            .unwrap();
        back_up(&bx).await;
        let d = dest(&bx);
        go(&bx, &d).await.unwrap();
        assert_eq!(
            blob_files(&d.config.infra.blob.dir).len(),
            1,
            "followed the destination infra.blob"
        );
    }

    #[tokio::test]
    async fn e2e_0138_r4_011_the_snapshot_carries_the_secrets_of_a_backend_only_encrypted() {
        let saves = FakeS3::start().await;
        let store = FakeS3::start().await;
        let bx = with_backup(&saves).await;
        let settings = json!({"endpoint": store.endpoint, "access_key": "plain-access-key-1", "secret_key": SECRET});
        ops::create_backend(&bx.state, ADMIN, "remote", "s3", &settings, &["*".into()])
            .await
            .unwrap();
        back_up(&bx).await;
        let key = saves.keys("saves").into_iter().find(|k| k.contains("snapshots/")).unwrap();
        let snap = crate::backup::archive::read(&saves.get("saves", &key).unwrap()).unwrap();
        let table =
            String::from_utf8(snap.files["tables/admin.storage_backend.ndjson"].clone()).unwrap();
        assert!(
            table.contains("remote")
                && !table.contains(SECRET)
                && !table.contains("plain-access-key-1")
        );
    }
}
