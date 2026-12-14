//! SPEC-0138 R1: the registry of backends.

use crate::backup::fake_s3::FakeS3;
use crate::config::ServerConfig;
use crate::state::AppState;
use crate::tools::backends as ops;
use serde_json::{Value, json};
use std::sync::Arc;

pub(super) const KEY: [u8; 32] = [5u8; 32];
pub(super) const ADMIN: &str = "admin@example.com";
pub(super) const ANN: &str = "ann@example.com";
pub(super) const BOB: &str = "bob@example.com";
pub(super) const ACCESS: &str = "AKIA-backend-access-0001";
pub(super) const SECRET: &str = "backend-secret-value-wxyz";

/// An install with no backend and no project, on the legacy `infra.blob` (a local folder).
pub(super) struct Bx {
    pub dir: tempfile::TempDir,
    pub s3: FakeS3,
    pub state: Arc<AppState>,
    pub key_path: std::path::PathBuf,
}

impl Bx {
    pub async fn new() -> Self {
        Self::with(|_| {}).await
    }

    pub async fn with(change: impl FnOnce(&mut ServerConfig)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let s3 = FakeS3::start().await;
        let root = dir.path();
        let mut config = ServerConfig::default();
        config.infra.admin.path = root.join("admin.db").display().to_string();
        config.infra.meta.dir = root.join("volumes").display().to_string();
        config.infra.blob.dir = root.join("legacy-blobs").display().to_string();
        config.auth.admins = vec![ADMIN.into()];
        let (key_path, public) = crate::keys::write_keypair(root.join("keys")).unwrap();
        config.auth.jwt.public_key_path = public.display().to_string();
        change(&mut config);
        let config = Arc::new(config);
        let relational = crate::storage::test_registry();
        relational.set_master_key(Some(KEY));
        let admin = crate::storage::build_admin_store(&config, &relational).await.unwrap();
        admin.connect().await.unwrap();
        admin.set_master_key(Some(KEY));
        let stores = Arc::new(crate::storage::StoreManager::new(config.clone(), relational));
        let safety = Arc::new(crate::safety::SafetyManager::new(config.safety.clone()));
        safety.attach_limits(admin.clone());
        let state = Arc::new(AppState {
            config: config.clone(),
            admin,
            stores,
            safety,
            identity: Arc::new(crate::identity::IdentityResolver::new(&config.auth)),
            editors: Arc::new(crate::tools::editor::EditorRegistry::new()),
            doc_service: None,
            search: None,
        });
        Self { dir, s3, state, key_path }
    }

    pub fn store(&self) -> super::BackendStore {
        self.state.stores.relational().backends().unwrap()
    }

    pub fn local_dir(&self, name: &str) -> String {
        self.dir.path().join(name).display().to_string()
    }

    pub fn local(&self, name: &str) -> Value {
        json!({"dir": self.local_dir(name)})
    }

    pub fn s3_settings(&self) -> Value {
        json!({"endpoint": self.s3.endpoint, "access_key": ACCESS, "secret_key": SECRET})
    }

    pub async fn make_local(&self, name: &str, access: &[&str]) -> Value {
        let who: Vec<String> = access.iter().map(|s| s.to_string()).collect();
        ops::create_backend(&self.state, ADMIN, name, "local", &self.local(name), &who)
            .await
            .unwrap()
    }

    /// A project on `backend` created the way a person does.
    pub async fn project(&self, person: &str, id: &str, backend: &str) {
        crate::tools::admin::create_own_project(&self.state, person, id, Some(backend))
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn e2e_0138_r1_001_a_local_backend_is_created_tested_and_listed() {
    let bx = Bx::new().await;
    let v = ops::create_backend(&bx.state, ADMIN, "Disk one", "local", &bx.local("d1"), &[])
        .await
        .unwrap();
    assert_eq!((v["name"].as_str(), v["kind"].as_str()), (Some("Disk one"), Some("local")));
    assert_eq!(
        v["config"]["bucket_prefix"],
        crate::config::BlobConfig::default().bucket_prefix.as_str()
    );
    assert_eq!(v["access"], json!([]));
    let listed = ops::list_backends(&bx.state, ADMIN).await.unwrap();
    assert_eq!(listed["backends"][0]["id"], v["id"]);
}

#[tokio::test]
async fn e2e_0138_r1_002_an_s3_backend_keeps_its_secrets_write_only() {
    let bx = Bx::new().await;
    let v = ops::create_backend(&bx.state, ADMIN, "minio", "minio", &bx.s3_settings(), &[])
        .await
        .unwrap();
    assert_eq!(v["kind"], "s3", "minio is an s3 endpoint");
    assert_eq!(v["secrets"]["secret_key"], json!({"has_value": true, "last4": "wxyz"}));
    let shown = v.to_string();
    assert!(!shown.contains(SECRET) && !shown.contains(ACCESS), "{shown}");
    let raw = std::fs::read(bx.dir.path().join("admin.db")).unwrap();
    let hay = String::from_utf8_lossy(&raw);
    assert!(!hay.contains(SECRET) && !hay.contains(ACCESS), "stored encrypted");
}

#[tokio::test]
async fn e2e_0138_r1_003_a_name_is_unique_without_regard_to_case() {
    let bx = Bx::new().await;
    bx.make_local("Archive", &[]).await;
    let e = ops::create_backend(&bx.state, ADMIN, "archive", "local", &bx.local("other"), &[])
        .await
        .unwrap_err();
    assert_eq!(e.code, "ERR_NO_CLOBBER");
    assert_eq!(bx.store().list().await.unwrap().len(), 1);
}

#[tokio::test]
async fn e2e_0138_r1_004_bad_names_kinds_and_settings_are_refused() {
    let bx = Bx::new().await;
    let cases: Vec<(&str, &str, Value)> = vec![
        ("", "local", bx.local("x")),
        ("bad/name", "local", bx.local("x")),
        ("ok", "ftp", json!({})),
        ("ok", "local", json!({})),
        ("ok", "s3", json!({"access_key": "a", "secret_key": "b"})),
        ("ok", "s3", json!({"endpoint": "ftp://h", "access_key": "a", "secret_key": "b"})),
        ("ok", "s3", json!({"endpoint": "http://h:1"})),
        ("ok", "local", json!({"dir": "/tmp/x", "bucket_prefix": "BAD PREFIX"})),
    ];
    for (name, kind, settings) in cases {
        let e =
            ops::create_backend(&bx.state, ADMIN, name, kind, &settings, &[]).await.unwrap_err();
        assert_eq!(e.code, "ERR_INVALID_ARGUMENT", "{name} {kind} {settings}: {}", e.message);
    }
    assert!(bx.store().list().await.unwrap().is_empty());
}

#[tokio::test]
async fn e2e_0138_r1_005_an_unreachable_store_saves_nothing_and_leaks_no_secret() {
    let bx = Bx::new().await;
    let settings =
        json!({"endpoint": "http://127.0.0.1:1", "access_key": ACCESS, "secret_key": SECRET});
    let e = ops::create_backend(&bx.state, ADMIN, "dead", "s3", &settings, &[]).await.unwrap_err();
    assert!(e.message.contains("cannot be used"), "{}", e.message);
    assert!(!e.message.contains(SECRET) && !e.message.contains(ACCESS), "{}", e.message);
    assert!(bx.store().list().await.unwrap().is_empty());
}

#[tokio::test]
async fn e2e_0138_r1_006_a_local_folder_that_cannot_be_made_saves_nothing() {
    let bx = Bx::new().await;
    let file = bx.dir.path().join("a-file");
    std::fs::write(&file, b"x").unwrap();
    let settings = json!({"dir": file.join("sub").display().to_string()});
    let e =
        ops::create_backend(&bx.state, ADMIN, "bad", "local", &settings, &[]).await.unwrap_err();
    assert!(e.message.contains("cannot be used"), "{}", e.message);
    assert!(bx.store().list().await.unwrap().is_empty());
}

#[tokio::test]
async fn e2e_0138_r1_007_the_probe_leaves_nothing_behind() {
    let bx = Bx::new().await;
    bx.make_local("clean", &[]).await;
    let left: Vec<_> = std::fs::read_dir(bx.local_dir("clean"))
        .map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect())
        .unwrap_or_default();
    assert!(left.iter().all(|n| !n.contains("probe")), "{left:?}");
}

#[tokio::test]
async fn e2e_0138_r1_008_an_update_renames_keeps_blank_secrets_and_is_tested_again() {
    let bx = Bx::new().await;
    let v =
        ops::create_backend(&bx.state, ADMIN, "store", "s3", &bx.s3_settings(), &[]).await.unwrap();
    let id = v["id"].as_str().unwrap();
    let patch = json!({"region": "eu-west-3", "secret_key": "  "});
    let u = ops::update_backend(&bx.state, ADMIN, id, Some("renamed"), &patch).await.unwrap();
    assert_eq!(
        (u["name"].as_str(), u["config"]["region"].as_str()),
        (Some("renamed"), Some("eu-west-3"))
    );
    assert_eq!(u["secrets"]["secret_key"]["last4"], "wxyz", "a blank value keeps the old secret");
}

#[tokio::test]
async fn e2e_0138_r1_009_a_new_secret_replaces_the_old_and_a_failing_update_changes_nothing() {
    let bx = Bx::new().await;
    let v =
        ops::create_backend(&bx.state, ADMIN, "store", "s3", &bx.s3_settings(), &[]).await.unwrap();
    let id = v["id"].as_str().unwrap();
    let u = ops::update_backend(
        &bx.state,
        ADMIN,
        id,
        None,
        &json!({"secret_key": "another-secret-9999"}),
    )
    .await
    .unwrap();
    assert_eq!(u["secrets"]["secret_key"]["last4"], "9999");
    let e =
        ops::update_backend(&bx.state, ADMIN, id, None, &json!({"endpoint": "http://127.0.0.1:1"}))
            .await
            .unwrap_err();
    assert!(e.message.contains("cannot be used"));
    let after = bx.store().by_id(id).await.unwrap().unwrap();
    assert_eq!(after.config["endpoint"], bx.s3.endpoint, "unchanged");
}

#[tokio::test]
async fn e2e_0138_r1_010_an_unused_backend_is_deleted_and_a_used_one_is_not() {
    let bx = Bx::new().await;
    let a = bx.make_local("a", &["*"]).await;
    let b = bx.make_local("b", &[]).await;
    bx.project(ADMIN, "proj", "a").await;
    let e = ops::delete_backend(&bx.state, ADMIN, a["id"].as_str().unwrap()).await.unwrap_err();
    assert!(e.message.contains("used by 1 project"), "{}", e.message);
    assert_eq!(ops::delete_backend(&bx.state, ADMIN, "b").await.unwrap()["deleted"], true);
    assert!(bx.store().by_id(b["id"].as_str().unwrap()).await.unwrap().is_none());
    assert_eq!(ops::delete_backend(&bx.state, ADMIN, "b").await.unwrap_err().code, "ERR_NOT_FOUND");
}

#[tokio::test]
async fn e2e_0138_r1_011_only_the_platform_admin_manages_backends() {
    let bx = Bx::new().await;
    let a = bx.make_local("a", &["*"]).await;
    let id = a["id"].as_str().unwrap();
    for e in [
        ops::create_backend(&bx.state, ANN, "n", "local", &bx.local("n"), &[]).await.unwrap_err(),
        ops::update_backend(&bx.state, ANN, id, Some("z"), &json!({})).await.unwrap_err(),
        ops::delete_backend(&bx.state, ANN, id).await.unwrap_err(),
        ops::set_backend_access(&bx.state, ANN, id, &[]).await.unwrap_err(),
    ] {
        assert_eq!(e.code, "ERR_FORBIDDEN");
    }
    let seen = ops::list_backends(&bx.state, ANN).await.unwrap();
    assert_eq!(
        seen["backends"][0],
        json!({"id": id, "name": "a", "kind": "local"}),
        "no settings for a person"
    );
}

#[tokio::test]
async fn e2e_0138_r1_012_the_admin_tables_are_in_the_backup_plan() {
    let plan: Vec<String> = crate::backup::dump::plan().iter().map(|t| t.file()).collect();
    assert!(plan.contains(&"tables/admin.storage_backend.ndjson".to_string()));
    assert!(plan.contains(&"tables/admin.storage_backend_access.ndjson".to_string()));
}

impl Bx {
    pub fn jwt(&self, email: &str) -> String {
        crate::keys::mint_token_from_file(
            &self.key_path,
            email,
            crate::keys::DEFAULT_ISSUER,
            crate::keys::DEFAULT_CLAIM,
            3600,
        )
        .unwrap()
    }
}
