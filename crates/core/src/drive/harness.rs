//! A platform with project `proj` owned by `owner@example.com`, Drive enabled against the fake Google.

use super::fake::{CLIENT_SECRET, FakeGoogle, GOOD_CODE};
use super::service;
use crate::config::{Secret, ServerConfig};
use crate::state::AppState;
use std::sync::Arc;

pub(super) const KEY: [u8; 32] = [9u8; 32];
pub(super) const OWNER: &str = "owner@example.com";
pub(super) const REDIRECT: &str = "http://localhost:5002/app/drive/callback";

pub(super) struct Dk {
    pub dir: tempfile::TempDir,
    pub google: FakeGoogle,
    pub state: Arc<AppState>,
    pub key_path: std::path::PathBuf,
    /// One router for the whole test, so a form token issued by a page is known to the next post.
    pub router: axum::Router,
}

impl Dk {
    pub async fn new() -> Self {
        Self::with(|_| {}).await
    }

    pub async fn with(change: impl FnOnce(&mut ServerConfig)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let google = FakeGoogle::start().await;
        let root = dir.path();
        let mut config = ServerConfig::default();
        config.infra.admin.path = root.join("admin.db").display().to_string();
        config.infra.meta.dir = root.join("volumes").display().to_string();
        config.infra.blob.dir = root.join("blobs").display().to_string();
        config.auth.admins = vec!["admin@example.com".into()];
        config.drive.enabled = true;
        config.drive.client_id = "client-id-1".into();
        config.drive.client_secret = Secret::new(CLIENT_SECRET);
        config.drive.test_base = google.base.clone();
        let (key_path, public) = crate::keys::write_keypair(root.join("keys")).unwrap();
        config.auth.jwt.public_key_path = public.display().to_string();
        change(&mut config);
        let config = Arc::new(config);
        let relational = crate::storage::test_registry();
        relational.set_master_key(Some(KEY));
        let admin = crate::storage::build_admin_store(&config, &relational).await.unwrap();
        admin.connect().await.unwrap();
        admin.set_master_key(Some(KEY));
        admin.create_project("proj", OWNER).await.unwrap();
        admin.create_project("other", "bob@example.com").await.unwrap();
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
        let router = crate::drive_screen::router(state.clone());
        Self { dir, google, state, key_path, router }
    }

    /// The `state` value of the URL a connect sends the person to.
    pub fn state_of(url: &str) -> String {
        url::Url::parse(url)
            .unwrap()
            .query_pairs()
            .find(|(k, _)| k == "state")
            .map(|(_, v)| v.to_string())
            .unwrap()
    }

    pub async fn connect(&self, person: &str) {
<<<<<<< HEAD
        let url = service::begin_connect(&self.state, person, REDIRECT, false).unwrap();
        let st = Self::state_of(&url);
        service::finish_connect(&self.state, Some(person), GOOD_CODE, &st, REDIRECT).await.unwrap();
=======
        let url = service::begin_connect(&self.state, person, REDIRECT).unwrap();
        let st = Self::state_of(&url);
        service::finish_connect(&self.state, person, GOOD_CODE, &st, REDIRECT).await.unwrap();
>>>>>>> feat/SPEC-0137-google-drive
    }

    /// Connected, and `proj` linked to `root-folder` under `/drive`.
    pub async fn linked(&self) {
        self.connect(OWNER).await;
        service::link(&self.state, OWNER, "proj", "root-folder-id", "").await.unwrap();
    }

    pub async fn read(&self, path: &str) -> Option<Vec<u8>> {
        let client = self.state.stores.client("proj").await.unwrap();
        client.read_bytes(path).await.ok()
    }

    pub fn store(&self) -> super::store::DriveStore {
        self.state.admin.drive().unwrap()
    }
}

impl Dk {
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
