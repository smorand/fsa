//! SPEC-0119 tests, in process: the key file checks and creation (US-0363).

use crate::config::ServerConfig;
use crate::install::key::{self, Inspected};
use crate::settings::server_settings::ServerSettings;
use base64::Engine;
use serde_json::json;
use std::path::Path;
use std::sync::Arc;

const ALICE: &str = "admin@example.com";
const TOKEN: &str = "tok-abcdef123456";

fn b64(key: [u8; 32]) -> String {
    base64::engine::general_purpose::STANDARD.encode(key)
}

fn env_of(vars: &[(&str, String)]) -> impl Fn(&str) -> Option<String> + Sync + use<> {
    let vars: Vec<(String, String)> =
        vars.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
    move |n| vars.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone())
}

fn config(root: &Path) -> ServerConfig {
    let (_key, public) = crate::keys::write_keypair(root.join("keys")).unwrap();
    let mut c = ServerConfig::default();
    c.auth.jwt.public_key_path = public.display().to_string();
    c.auth.admins = vec![ALICE.into()];
    c.infra.meta.dir = root.join("volumes").display().to_string();
    c.infra.blob.dir = root.join("blobs").display().to_string();
    c.set_database_url(&format!("sqlite:{}", root.join("admin.db").display())).unwrap();
    c
}

async fn boot(root: &Path, vars: &[(&str, String)]) -> Result<Arc<crate::state::AppState>, String> {
    let env = env_of(vars);
    crate::app::build_with_env(config(root), &env).await.map(|(_, s)| s).map_err(|e| e.to_string())
}

/// Stores the setting `doc_service` with a token, as an administrator would, under the key of `vars`.
async fn store_token(state: &Arc<crate::state::AppState>) {
    ServerSettings::of(state.admin.as_ref(), state.config.clone())
        .unwrap()
        .set(ALICE, "doc_service", json!({"api": {"auth_token": TOKEN}}))
        .await
        .unwrap();
}

async fn token_last4(state: &Arc<crate::state::AppState>) -> serde_json::Value {
    let got = ServerSettings::of(state.admin.as_ref(), state.config.clone())
        .unwrap()
        .get("doc_service")
        .await
        .unwrap();
    got["secrets"]["api.auth_token"].clone()
}

fn write_key(path: &Path, text: &str, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn mode_of(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

const SET: &str = "has_value";

#[tokio::test]
async fn e2e_0119_004_a_valid_key_file_is_reused_and_left_unchanged() {
    let d = tempfile::tempdir().unwrap();
    let kf = d.path().join("my keys").join("k1");
    let text = format!("{}\n", b64([7u8; 32]));
    write_key(&kf, &text, 0o600);
    let vars = [(key::ENV_KEY_FILE, kf.display().to_string())];
    let first = boot(d.path(), &vars).await.unwrap();
    store_token(&first).await;
    drop(first);
    let second = boot(d.path(), &vars).await.unwrap();
    let got = token_last4(&second).await;
    assert_eq!(got[SET], true, "{got}");
    assert_eq!(got["last4"], "3456");
    assert_eq!(std::fs::read_to_string(&kf).unwrap(), text);
}

#[tokio::test]
async fn e2e_0119_005_the_key_text_alone_still_works_and_creates_no_key_file() {
    let d = tempfile::tempdir().unwrap();
    let vars = [("FSA_TOKEN_KEY", b64([5u8; 32]))];
    let first = boot(d.path(), &vars).await.unwrap();
    store_token(&first).await;
    drop(first);
    let second = boot(d.path(), &vars).await.unwrap();
    assert_eq!(token_last4(&second).await["last4"], "3456");
    let names: Vec<String> = std::fs::read_dir(d.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(!names.iter().any(|n| n == "key"), "{names:?}");
    // With the default of a first start in play, the key text still wins and no file is planned.
    let default = d.path().join("data").join("key");
    assert_eq!(key::plan(&env_of(&vars), Some(&default)), None);
}

#[tokio::test]
async fn e2e_0119_007_a_key_file_open_to_others_is_refused() {
    let d = tempfile::tempdir().unwrap();
    for mode in [0o644, 0o640, 0o604, 0o660, 0o601] {
        let kf = d.path().join(format!("k2-{mode:o}"));
        let text = b64([3u8; 32]);
        write_key(&kf, &text, mode);
        let vars = [(key::ENV_KEY_FILE, kf.display().to_string())];
        let e = boot(d.path(), &vars).await.err().expect("refused");
        let want = format!(
            "the key file {p} can be read by other users; run: chmod 600 {p}",
            p = kf.display()
        );
        assert!(e.contains(&want), "{e}");
        assert_eq!(std::fs::read_to_string(&kf).unwrap(), text);
        assert_eq!(mode_of(&kf), mode);
    }
}

#[tokio::test]
async fn e2e_0119_008_a_missing_key_with_encrypted_values_stops_the_start() {
    let d = tempfile::tempdir().unwrap();
    let first = boot(d.path(), &[("FSA_TOKEN_KEY", b64([5u8; 32]))]).await.unwrap();
    store_token(&first).await;
    drop(first);
    let gone = d.path().join("gone").join("key");
    let vars = [(key::ENV_KEY_FILE, gone.display().to_string())];
    let e = boot(d.path(), &vars).await.err().expect("refused");
    let want = format!(
        "the key file {} does not exist but the database holds encrypted settings; restore the key file or set FSA_KEY_FILE to its path",
        gone.display()
    );
    assert!(e.contains(&want), "{e}");
    assert!(!d.path().join("gone").exists(), "nothing is created by a refused start");
}

#[tokio::test]
async fn e2e_0119_010_a_key_path_that_is_a_folder_is_refused() {
    let d = tempfile::tempdir().unwrap();
    let keys = d.path().join("keys-dir");
    std::fs::create_dir_all(&keys).unwrap();
    let e = boot(d.path(), &[(key::ENV_KEY_FILE, keys.display().to_string())])
        .await
        .err()
        .expect("refused");
    assert!(e.contains(&format!("the key file {} is a folder, not a file", keys.display())), "{e}");
}

#[tokio::test]
async fn e2e_0119_011_an_empty_or_invalid_key_file_is_refused_without_showing_it() {
    let d = tempfile::tempdir().unwrap();
    let cases = [
        ("empty", String::new(), "is empty"),
        (
            "k-hello",
            "hello-secret".to_string(),
            "does not hold a valid key: expected base64 text of 32 bytes",
        ),
        (
            "short",
            b64([1u8; 32]).replace(
                &b64([1u8; 32]),
                &base64::engine::general_purpose::STANDARD.encode([1u8; 31]),
            ),
            "does not hold a valid key: expected base64 text of 32 bytes",
        ),
        (
            "long",
            base64::engine::general_purpose::STANDARD.encode([1u8; 33]),
            "does not hold a valid key: expected base64 text of 32 bytes",
        ),
    ];
    for (name, content, tail) in cases {
        let kf = d.path().join(name);
        write_key(&kf, &content, 0o600);
        let e = boot(d.path(), &[(key::ENV_KEY_FILE, kf.display().to_string())])
            .await
            .err()
            .expect("refused");
        assert!(e.contains(&format!("the key file {} {tail}", kf.display())), "{e}");
        if !content.is_empty() {
            assert!(!e.contains(&content), "the content is never shown: {e}");
        }
    }
}

#[tokio::test]
async fn e2e_0119_015_two_fresh_creations_differ_and_are_private() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let mut texts = Vec::new();
    for root in [a.path(), b.path()] {
        let kf = root.join("newdir").join("fresh");
        let vars = [(key::ENV_KEY_FILE, kf.display().to_string())];
        boot(root, &vars).await.unwrap();
        assert_eq!(mode_of(&kf), 0o600);
        assert_eq!(mode_of(kf.parent().unwrap()), 0o700);
        let text = std::fs::read_to_string(&kf).unwrap();
        assert_eq!(text.len(), 44, "{text}");
        texts.push(text);
    }
    assert_ne!(texts[0], texts[1]);
}

#[tokio::test]
async fn e2e_0119_016_the_key_file_wins_over_the_key_text() {
    let d = tempfile::tempdir().unwrap();
    let kf = d.path().join("k");
    write_key(&kf, &b64([7u8; 32]), 0o600);
    let first = boot(d.path(), &[(key::ENV_KEY_FILE, kf.display().to_string())]).await.unwrap();
    store_token(&first).await;
    drop(first);
    let vars = [(key::ENV_KEY_FILE, kf.display().to_string()), ("FSA_TOKEN_KEY", b64([9u8; 32]))];
    let env = env_of(&vars);
    let pending = key::pending(&env, None).unwrap().expect("a plan");
    assert_eq!(pending.inspected, Inspected::Present([7u8; 32]));
    let admin = crate::storage::build_admin_store(
        &config(d.path()),
        &Arc::new(crate::storage::RelationalRegistry::new()),
    )
    .await
    .unwrap();
    admin.connect().await.unwrap();
    let opened = pending.finish(admin.as_ref(), &env).await.unwrap();
    assert_eq!(opened.key, [7u8; 32]);
    assert_eq!(opened.notes, vec!["warning: FSA_KEY_FILE wins over FSA_TOKEN_KEY".to_string()]);
    let state = boot(d.path(), &vars).await.unwrap();
    assert_eq!(token_last4(&state).await["last4"], "3456");
}

#[tokio::test]
async fn e2e_0119_018_the_deprecated_key_variable_still_works_and_warns_once() {
    let d = tempfile::tempdir().unwrap();
    let vars = [(concat!("MCP", "FS_TOKEN_KEY"), b64([4u8; 32]))];
    let first = boot(d.path(), &vars).await.unwrap();
    store_token(&first).await;
    drop(first);
    let second = boot(d.path(), &vars).await.unwrap();
    assert_eq!(token_last4(&second).await["last4"], "3456");
    let warned = crate::env_compat::printed_lines()
        .iter()
        .filter(|l| l.contains(concat!("MCP", "FS_TOKEN_KEY is deprecated, use FSA_TOKEN_KEY")))
        .count();
    assert_eq!(warned, 1);
    assert!(!d.path().join("key").exists());
}

#[tokio::test]
async fn e2e_0119_024_key_file_variants_are_accepted() {
    let d = tempfile::tempdir().unwrap();
    let text = b64([6u8; 32]);
    let ro = d.path().join("ro");
    write_key(&ro, &text, 0o400);
    boot(d.path(), &[(key::ENV_KEY_FILE, ro.display().to_string())]).await.unwrap();
    let real = d.path().join("real");
    write_key(&real, &text, 0o600);
    let link = d.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    boot(d.path(), &[(key::ENV_KEY_FILE, link.display().to_string())]).await.unwrap();
    let vars = [(key::ENV_KEY_FILE, "   ".to_string()), ("FSA_TOKEN_KEY", b64([8u8; 32]))];
    boot(d.path(), &vars).await.unwrap();
    assert!(!d.path().join("key").exists());
    // A blank variable is unset: the key text wins; with no key text the default is planned.
    let default = d.path().join("data").join("key");
    assert_eq!(key::plan(&env_of(&vars), Some(&default)), None);
    let blank_only = [(key::ENV_KEY_FILE, " ".to_string())];
    let planned = key::plan(&env_of(&blank_only), Some(&default)).expect("the default");
    assert_eq!((planned.path, planned.explicit), (default, false));
}

#[tokio::test]
async fn e2e_0119_015_the_creation_is_announced_and_a_dangling_link_is_named() {
    let d = tempfile::tempdir().unwrap();
    let kf = d.path().join("made");
    let env = env_of(&[(key::ENV_KEY_FILE, kf.display().to_string())]);
    let pending = key::pending(&env, None).unwrap().expect("a plan");
    assert_eq!(pending.inspected, Inspected::Absent);
    let admin = crate::storage::build_admin_store(
        &config(d.path()),
        &Arc::new(crate::storage::RelationalRegistry::new()),
    )
    .await
    .unwrap();
    admin.connect().await.unwrap();
    let opened = pending.finish(admin.as_ref(), &env).await.unwrap();
    assert_eq!(opened.notes, vec![format!("created the key file {}", kf.display())]);
    let link = d.path().join("dangling");
    std::os::unix::fs::symlink(d.path().join("nowhere"), &link).unwrap();
    let e = key::inspect(&link).unwrap_err().to_string();
    assert_eq!(
        e,
        format!("the key file {} is a link to a file that does not exist", link.display())
    );
}

// ---- US-0364: the first start ----

use crate::install::{Install, first_start, parse_port};

#[test]
fn e2e_0119_021_the_port_option_takes_1_to_65535() {
    assert_eq!(parse_port("5003").unwrap(), 5003);
    assert_eq!(parse_port("1").unwrap(), 1);
    assert_eq!(parse_port("65535").unwrap(), 65535);
    for bad in ["70000", "abc", "0", "", "-1", "65536"] {
        let e = parse_port(bad).unwrap_err().message;
        assert_eq!(e, "the port must be a number from 1 to 65535", "{bad}");
    }
}

#[test]
fn e2e_0119_011_the_default_data_folder_needs_a_home_folder() {
    let e = first_start(None, None).expect_err("refused").message;
    assert_eq!(e, "cannot find the home folder; set HOME");
    let e = first_start(None, Some("  ")).expect_err("refused").message;
    assert_eq!(e, "cannot find the home folder; set HOME");
}

#[test]
fn e2e_0119_025_a_first_start_puts_everything_under_the_data_folder() {
    let (config, install) = first_start(None, Some("/home/p")).unwrap();
    assert_eq!(install.data_dir, std::path::PathBuf::from("/home/p/.local/share/fsa"));
    assert_eq!(install.key_path(), std::path::PathBuf::from("/home/p/.local/share/fsa/key"));
    assert_eq!(config.infra.admin.path, "/home/p/.local/share/fsa/admin.db");
    assert_eq!(config.infra.meta.dir, "/home/p/.local/share/fsa/volumes");
    assert_eq!(config.infra.blob.dir, "/home/p/.local/share/fsa/blobs");
    assert_eq!(config.state_root(), std::path::PathBuf::from("/home/p/.local/share/fsa"));
    let (with_url, _) = first_start(Some("sqlite:/home/p/mine.db"), Some("/home/p")).unwrap();
    assert_eq!(with_url.infra.admin.path, "/home/p/mine.db");
    assert_eq!(with_url.infra.meta.dir, "/home/p/.local/share/fsa/volumes");
    let e = first_start(Some("mysql://x"), Some("/home/p")).expect_err("refused").message;
    assert_eq!(e, "the database URL must start with postgres://, postgresql:// or sqlite:PATH");
}

#[test]
fn e2e_0119_012_a_second_hold_on_the_data_folder_is_refused() {
    let d = tempfile::tempdir().unwrap();
    let install = Install { data_dir: d.path().join("data") };
    let first = install.take_hold().unwrap();
    assert_eq!(mode_of(&install.data_dir), 0o700);
    let e = install.take_hold().expect_err("refused").to_string();
    assert_eq!(e, format!("another fsa is already running on {}", install.data_dir.display()));
    drop(first);
    install.take_hold().expect("the hold ends with its holder");
    let file = d.path().join("afile");
    std::fs::write(&file, "x").unwrap();
    let e = Install { data_dir: file.clone() }.take_hold().expect_err("refused").to_string();
    assert_eq!(e, format!("{} is not a folder", file.display()));
}

#[tokio::test]
async fn e2e_0119_026_an_invalid_key_file_is_reported_before_an_unreachable_database() {
    let d = tempfile::tempdir().unwrap();
    let kf = d.path().join("k-bad");
    write_key(&kf, "hello-secret", 0o600);
    let mut c = config(d.path());
    c.set_database_url("sqlite:/definitely/not/here/admin.db").unwrap();
    let env = env_of(&[(key::ENV_KEY_FILE, kf.display().to_string())]);
    let e = crate::app::build_with_install(c.clone(), &env, None, None).await.err().unwrap();
    assert!(e.to_string().contains("does not hold a valid key"), "{e}");
    let env = env_of(&[]);
    let e = crate::app::build_with_install(c, &env, None, None).await.err().unwrap();
    assert_eq!(e.to_string(), "cannot open the sqlite database /definitely/not/here/admin.db");
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn e2e_0119_009_an_unreachable_database_never_shows_its_password() {
    let d = tempfile::tempdir().unwrap();
    let mut c = config(d.path());
    c.set_database_url("postgres://alice:s3cretpw@127.0.0.1:1/fsa").unwrap();
    let e = crate::app::build_with_install(c, &env_of(&[]), None, None).await.err().unwrap();
    assert_eq!(e.to_string(), "cannot reach the postgres database at 127.0.0.1:1");
    assert!(!format!("{e:?}").contains("s3cretpw"));
}

// ---- US-0365: the old volume ----

struct Capture(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Capture {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn old_volume_line(project: &str, path: &Path) -> String {
    format!(
        "warning: the volume of project '{project}' ({}) was written by an older version and is skipped; its data is untouched",
        path.display()
    )
}

#[tokio::test]
async fn e2e_0119_019_the_old_volume_is_reported_once_per_start_and_left_untouched() {
    use crate::install::volumes::warn_old;
    use crate::storage::traits::AdminBackend;
    let d = tempfile::tempdir().unwrap();
    let state = boot(d.path(), &[]).await.unwrap();
    for id in ["docling-scripts", "notes", "broken"] {
        AdminBackend::create_project(state.admin.as_ref(), id, "owner@t.c").await.unwrap();
    }
    let old = state.config.volume_meta_path("docling-scripts");
    std::fs::create_dir_all(old.parent().unwrap()).unwrap();
    {
        let c = rusqlite::Connection::open(&old).unwrap();
        c.execute_batch(
            "CREATE TABLE nodes (path TEXT PRIMARY KEY, content TEXT);\
             INSERT INTO nodes VALUES ('/a','1'),('/b','2'),('/c','3');",
        )
        .unwrap();
    }
    let garbage = state.config.volume_meta_path("broken");
    std::fs::write(&garbage, b"this is not a database").unwrap();
    let before = std::fs::read(&old).unwrap();

    let lines = warn_old(&state.config, state.admin.as_ref(), &state.stores).await;
    assert_eq!(lines, vec![old_volume_line("docling-scripts", &old)]);
    assert!(state.stores.is_old_volume("docling-scripts"));
    assert!(!state.stores.is_old_volume("broken"), "a corrupt file is not an old volume");

    let logs = Arc::new(std::sync::Mutex::new(Vec::new()));
    let w = logs.clone();
    let sub =
        tracing_subscriber::fmt().with_writer(move || Capture(w.clone())).with_ansi(false).finish();
    let guard = tracing::subscriber::set_default(sub);
    for _ in 0..3 {
        crate::purge::run_cycle(
            &state.stores,
            state.admin.as_ref(),
            &state.safety,
            state.search.as_ref(),
        )
        .await
        .unwrap();
    }
    drop(guard);
    let text = String::from_utf8_lossy(&logs.lock().unwrap()).into_owned();
    assert!(!text.contains("docling-scripts"), "no per cycle line for the old volume: {text}");
    assert!(text.contains("project=broken") || text.contains("project=\"broken\""), "{text}");
    assert!(state.stores.last_orphan_sweep("notes").is_some(), "the healthy project is swept");
    assert!(state.stores.last_orphan_sweep("docling-scripts").is_none());
    assert_eq!(std::fs::read(&old).unwrap(), before, "the old file is unchanged");
    let again = warn_old(&state.config, state.admin.as_ref(), &state.stores).await;
    assert_eq!(again.len(), 1, "one warning at each start");
    assert_eq!(std::fs::read(&old).unwrap(), before);
}

#[test]
fn e2e_0119_019_the_check_reads_odd_paths_and_never_flags_a_healthy_or_logged_volume() {
    use crate::install::volumes::is_old;
    let d = tempfile::tempdir().unwrap();
    let odd = d.path().join("vol ume#1%2?x");
    std::fs::create_dir_all(&odd).unwrap();
    let make = |name: &str, ddl: &str| {
        let p = odd.join(name);
        rusqlite::Connection::open(&p).unwrap().execute_batch(ddl).unwrap();
        p
    };
    let old = make("old.db", "CREATE TABLE nodes (path TEXT);");
    let healthy = make("healthy.db", "CREATE TABLE nodes (volume_id TEXT, path TEXT);");
    let other = make("other.db", "CREATE TABLE things (a TEXT);");
    assert!(is_old(&old), "an old volume in a folder with odd characters");
    assert!(!is_old(&healthy));
    assert!(!is_old(&other), "no nodes table is not an old volume");
    assert!(!is_old(&odd.join("absent.db")));
    let bytes = std::fs::read(&old).unwrap();
    let mut wal = old.as_os_str().to_owned();
    wal.push("-wal");
    std::fs::write(&wal, b"pending frames").unwrap();
    assert!(!is_old(&old), "a volume with a pending log is not told old");
    assert_eq!(std::fs::read(&old).unwrap(), bytes);
    let names: Vec<_> = std::fs::read_dir(&odd).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names.len(), 4, "the check created no file: {names:?}");
}
