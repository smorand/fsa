//! The backup bucket, reached with the same S3 client as the blob store. Keys
//! given here are relative to the configured folder.

use crate::config::{BackupConfig, BlobConfig};
use crate::errors::Result;
use crate::storage::BlobBackend;
use crate::storage::blob::s3::S3BlobStore;

pub(crate) struct Bucket {
    store: S3BlobStore,
    /// Empty, or ends with `/`.
    lead: String,
}

impl Bucket {
    pub fn new(config: &BackupConfig) -> Result<Self> {
        let s3 = BlobConfig {
            endpoint: config.endpoint.trim().to_string(),
            region: config.region.clone(),
            access_key: config.access_key.expose().to_string(),
            secret_key: config.secret_key.expose().to_string(),
            ..BlobConfig::default()
        };
        let folder = config.folder.trim().trim_matches('/');
        let lead = if folder.is_empty() { String::new() } else { format!("{folder}/") };
        Ok(Self { store: S3BlobStore::new(&s3, config.bucket.trim().to_string())?, lead })
    }

    fn key(&self, name: &str) -> String {
        format!("{}{name}", self.lead)
    }

    pub async fn put(&self, name: &str, data: &[u8]) -> Result<()> {
        self.store.put(&self.key(name), data).await
    }

    pub async fn get(&self, name: &str) -> Result<Vec<u8>> {
        self.store.get(&self.key(name), 0, None).await
    }

    pub async fn delete(&self, name: &str) -> Result<()> {
        self.store.delete(&self.key(name)).await
    }

    /// The names under `prefix`, sorted.
    pub async fn list(&self, prefix: &str) -> Result<Vec<String>> {
        let lead = self.key(prefix);
        let mut names: Vec<String> = self
            .store
            .list()
            .await?
            .into_iter()
            .filter(|e| e.key.starts_with(&lead))
            .map(|e| e.key[self.lead.len()..].to_string())
            .collect();
        names.sort();
        Ok(names)
    }
}
