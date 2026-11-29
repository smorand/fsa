//! SPEC-0120 US-0370: git OAuth tokens are encrypted under the key the start resolved
//! (the key file included), not only under `FSA_TOKEN_KEY`.

use crate::config::ServerConfig;
use crate::git::oauth::store::OAuthTokenStore;
use crate::storage::RelationalRegistry;

const TOKEN: &str = "ghp_secret_token_value_0120";

fn config(dir: &std::path::Path) -> ServerConfig {
    let mut c = ServerConfig::default();
    c.infra.meta.dir = dir.join("state/volumes").display().to_string();
    c
}

fn registry(key: Option<[u8; 32]>) -> RelationalRegistry {
    let r = RelationalRegistry::new();
    r.set_master_key(key);
    r
}

fn no_env(_: &str) -> Option<String> {
    None
}

async fn open(c: &ServerConfig, key: Option<[u8; 32]>) -> OAuthTokenStore {
    OAuthTokenStore::from_env_with(c, &registry(key), &no_env).await.unwrap()
}

#[tokio::test]
async fn e2e_0120_it010_git_tokens_under_the_key_file() {
    let d = tempfile::tempdir().unwrap();
    let c = config(d.path());
    let store = open(&c, Some([7u8; 32])).await;
    assert!(store.is_persistent());
    store.store_token("a@x.io", "github.com", "github", TOKEN, vec![], None, None).await.unwrap();
    drop(store);

    let again = open(&c, Some([7u8; 32])).await;
    assert_eq!(again.get_token("a@x.io", "github.com").unwrap().access_token, TOKEN);

    let raw = std::fs::read(c.oauth_db_path()).unwrap();
    assert!(!raw.windows(TOKEN.len()).any(|w| w == TOKEN.as_bytes()), "token stored in clear");

    let d2 = tempfile::tempdir().unwrap();
    let memory = open(&config(d2.path()), None).await;
    assert!(!memory.is_persistent());
    assert!(!config(d2.path()).oauth_db_path().exists());
}

#[tokio::test]
async fn e2e_0120_it013_git_tokens_with_another_key() {
    let d = tempfile::tempdir().unwrap();
    let c = config(d.path());
    let store = open(&c, Some([1u8; 32])).await;
    store.store_token("a@x.io", "github.com", "github", TOKEN, vec![], None, None).await.unwrap();
    drop(store);

    let other = open(&c, Some([2u8; 32])).await;
    assert!(other.get_token("a@x.io", "github.com").is_none());
    drop(other);

    // Nothing stored was overwritten: the first key still reads the token.
    let first = open(&c, Some([1u8; 32])).await;
    assert_eq!(first.get_token("a@x.io", "github.com").unwrap().access_token, TOKEN);
}
