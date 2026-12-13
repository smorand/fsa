//! SPEC-0136 R2: snapshot, schedule and retention, against the in process S3.

use super::dump::{self, EXCLUDED};
use super::fake_s3::FakeS3;
use super::{archive, run, service};
use crate::config::{Secret, ServerConfig};
use crate::state::AppState;
use crate::storage::rel::{Query, RelationalDb, SqliteRelationalDb};
use chrono::{DateTime, TimeZone, Utc};
use serde_json::Value;
use std::collections::BTreeSet;
use std::sync::Arc;

pub(super) const KEY: [u8; 32] = [7u8; 32];
pub(super) const BUCKET: &str = "saves";
pub(super) const SECRET: &str = "backup-secret-value-zzzz";

pub(super) struct Bk {
    pub dir: tempfile::TempDir,
    pub s3: FakeS3,
    pub state: Arc<AppState>,
}

impl Bk {
    pub async fn new() -> Self {
        Self::with(|_| {}).await
    }

    /// A platform with one project `proj` holding `/a.txt`, backup enabled.
    pub async fn with(change: impl FnOnce(&mut ServerConfig)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let s3 = FakeS3::start().await;
        let root = dir.path();
        let mut config = ServerConfig::default();
        config.infra.admin.path = root.join("admin.db").display().to_string();
        config.infra.meta.dir = root.join("volumes").display().to_string();
        config.infra.blob.dir = root.join("blobs").display().to_string();
        config.auth.admins = vec!["admin@example.com".into()];
        config.backup.enabled = true;
        config.backup.endpoint = s3.endpoint.clone();
        config.backup.bucket = BUCKET.into();
        config.backup.access_key = Secret::new("backup-access");
        config.backup.secret_key = Secret::new(SECRET);
        let public = crate::keys::write_keypair(root.join("keys")).unwrap().1;
        config.auth.jwt.public_key_path = public.display().to_string();
        change(&mut config);
        let config = Arc::new(config);
        let relational = crate::storage::test_registry();
        relational.set_master_key(Some(KEY));
        let admin = crate::storage::build_admin_store(&config, &relational).await.unwrap();
        admin.connect().await.unwrap();
        admin.set_master_key(Some(KEY));
        admin.create_project("proj", "bob@example.com").await.unwrap();
        let stores = Arc::new(crate::storage::StoreManager::new(config.clone(), relational));
        let safety = Arc::new(crate::safety::SafetyManager::new(config.safety.clone()));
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
        let client = state.stores.client("proj").await.unwrap();
        client.write_text_atomic("/a.txt", "hello").await.unwrap();
        Self { dir, s3, state }
    }

    pub fn admin_db(&self) -> SqliteRelationalDb {
        SqliteRelationalDb::open(self.dir.path().join("admin.db")).unwrap()
    }

    pub fn snapshots(&self) -> Vec<String> {
        self.s3.keys(BUCKET).into_iter().filter(|k| k.starts_with("fsa/snapshots/")).collect()
    }

    pub fn open(&self, key: &str) -> archive::Snapshot {
        archive::read(&self.s3.get(BUCKET, key).unwrap()).unwrap()
    }

    pub async fn runs(&self) -> Vec<service::Run> {
        self.state.admin.backup_runs().unwrap().recent(100).await.unwrap()
    }
}

pub(super) fn at(day: u32, hour: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 3, day, hour, 0, 0).unwrap()
}

pub(super) fn rows(snapshot: &archive::Snapshot, file: &str) -> Vec<Value> {
    String::from_utf8(snapshot.files[file].clone())
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[tokio::test]
async fn e2e_0136_r2_001_a_first_backup_is_due_at_once_and_has_a_manifest() {
    let bk = Bk::new().await;
    assert!(service::tick(&bk.state, at(1, 12)).await.unwrap());
    let names = bk.snapshots();
    assert_eq!(names.len(), 1, "{names:?}");
    assert!(names[0].starts_with("fsa/snapshots/fsa-20260301T120000Z-"), "{names:?}");
    assert!(run::is_snapshot_name(names[0].rsplit('/').next().unwrap()));
    let snapshot = bk.open(&names[0]);
    let m = &snapshot.manifest;
    assert_eq!(m.format, archive::FORMAT);
    assert_eq!(m.app_version, env!("CARGO_PKG_VERSION"));
    assert_eq!(m.key_fingerprint, Some(run::fingerprint(&KEY)));
    let project = m.tables.iter().find(|t| t.file == "tables/admin.project.ndjson").unwrap();
    assert_eq!(project.rows, 1);
    assert_eq!(project.sha256.len(), 64);
    let last = &bk.runs().await[0];
    assert_eq!((last.state.as_str(), last.trigger.as_str()), ("success", "schedule"));
    assert!(last.size > 0 && last.rows > 0, "{last:?}");
}

#[tokio::test]
async fn e2e_0136_r2_002_the_interval_counts_from_the_start_of_the_last_attempt() {
    let bk = Bk::new().await;
    // A manual run counts like a scheduled one.
    service::run_now(&bk.state, "manual", at(1, 12)).await.unwrap();
    assert!(!service::tick(&bk.state, at(2, 11)).await.unwrap());
    assert!(service::tick(&bk.state, at(2, 12)).await.unwrap());
    assert_eq!(bk.snapshots().len(), 2);
}

#[tokio::test]
async fn e2e_0136_r2_003_dates_missed_while_down_are_caught_up_once() {
    let bk = Bk::new().await;
    assert!(service::tick(&bk.state, at(1, 0)).await.unwrap());
    assert!(service::tick(&bk.state, at(11, 0)).await.unwrap());
    assert!(!service::tick(&bk.state, at(11, 1)).await.unwrap());
    assert_eq!(bk.snapshots().len(), 2);
}

#[tokio::test]
async fn e2e_0136_r2_004_a_disabled_backup_never_starts() {
    let bk = Bk::with(|c| c.backup.enabled = false).await;
    assert!(!service::tick(&bk.state, at(1, 0)).await.unwrap());
    assert!(bk.s3.keys(BUCKET).is_empty());
    assert!(bk.runs().await.is_empty());
}

#[tokio::test]
async fn e2e_0136_r2_005_every_declared_table_is_dumped_or_excluded_with_a_reason() {
    let declared: BTreeSet<String> = [
        ("admin", crate::storage::admin::schema()),
        ("meta", crate::storage::meta::schema()),
        ("git", crate::git::db::schema()),
        ("oauth", crate::git::oauth::persistence::schema()),
    ]
    .into_iter()
    .flat_map(|(s, set)| set.tables.into_iter().map(move |t| format!("{s}.{}", t.name)))
    .collect();
    for (table, reason) in EXCLUDED {
        assert!(declared.iter().any(|d| d.ends_with(&format!(".{table}"))), "{table}");
        assert!(!reason.is_empty());
    }
    let expected: BTreeSet<String> = declared
        .into_iter()
        .filter(|d| !EXCLUDED.iter().any(|(t, _)| d.ends_with(&format!(".{t}"))))
        .map(|d| format!("tables/{d}.ndjson"))
        .collect();
    let bk = Bk::new().await;
    service::tick(&bk.state, at(1, 0)).await.unwrap();
    let snapshot = bk.open(&bk.snapshots()[0]);
    assert_eq!(snapshot.files.keys().cloned().collect::<BTreeSet<_>>(), expected);
    // Column migrations are part of the plan, not only the CREATE TABLE columns.
    let project = &rows(&snapshot, "tables/admin.project.ndjson")[0];
    assert!(project.get("index_mode").is_some(), "{project}");
    assert!(dump::plan().iter().all(|p| !p.columns.is_empty()));
}

#[tokio::test]
async fn e2e_0136_r2_006_values_of_every_kind_and_deleted_projects_are_kept() {
    let bk = Bk::new().await;
    let oauth = SqliteRelationalDb::open(bk.state.config.oauth_db_path()).unwrap();
    oauth.migrate(&crate::git::oauth::persistence::schema()).await.unwrap();
    oauth
        .execute(
            &Query::new(
                "INSERT INTO oauth_tokens (person, host, provider, token_enc, scopes) \
                 VALUES ('bob', 'github.com', 'pat', ?1, '')",
            )
            .bind(vec![0u8, 255, 16]),
        )
        .await
        .unwrap();
    assert!(bk.state.admin.soft_delete_project("proj").await.unwrap());
    service::tick(&bk.state, at(1, 0)).await.unwrap();
    let snapshot = bk.open(&bk.snapshots()[0]);
    let token = &rows(&snapshot, "tables/oauth.oauth_tokens.ndjson")[0];
    assert_eq!(token["token_enc"], serde_json::json!({"$hex": "00ff10"}));
    assert_eq!(token["expires_at"], Value::Null);
    let nodes = rows(&snapshot, "tables/meta.nodes.ndjson");
    assert!(nodes.iter().any(|n| n["path"] == "/a.txt" && n["volume_id"] == "proj"), "{nodes:?}");
}

#[tokio::test]
async fn e2e_0136_r2_007_a_write_during_a_backup_does_not_tear_the_database_read() {
    let bk = Bk::new().await;
    let path = bk.dir.path().join("admin.db");
    // Written after `project` was read and before `project_member` is.
    dump::after_table("project", move || {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "INSERT INTO project (id, owner, created_at) VALUES ('late', 'x', 'now'); \
             INSERT INTO project_member (project_id, person, role, added_at, added_by) \
             VALUES ('late', 'x', 'owner', 'now', 'x');",
        )
        .unwrap();
    });
    service::tick(&bk.state, at(1, 0)).await.unwrap();
    let snapshot = bk.open(&bk.snapshots()[0]);
    let members = rows(&snapshot, "tables/admin.project_member.ndjson");
    assert!(members.iter().all(|m| m["project_id"] != "late"), "{members:?}");
    let written =
        bk.admin_db().query(&Query::new("SELECT id FROM project WHERE id='late'")).await.unwrap();
    assert_eq!(written.len(), 1, "the write itself was not blocked");
}

#[tokio::test]
async fn e2e_0136_r2_008_retention_keeps_the_newest_and_never_touches_other_objects() {
    let bk = Bk::with(|c| c.backup.keep = 2).await;
    let foreign = [
        "fsa/snapshots/notes.txt",
        "fsa/snapshots/fsa-20200101T000000Z-zzzzzzzz.tar.gz",
        "fsa/snapshots/fsa-20200101T000000Z-0123abcd.tar.gz.bak",
        "fsa/snapshots/old/fsa-20200101T000000Z-0123abcd.tar.gz",
        "other/snapshots/fsa-20200101T000000Z-0123abcd.tar.gz",
    ];
    for key in foreign {
        bk.s3.insert(BUCKET, key, b"mine");
    }
    for day in 1..=4 {
        service::tick(&bk.state, at(day, 0)).await.unwrap();
    }
    let left = bk.s3.keys(BUCKET);
    for key in foreign {
        assert!(left.iter().any(|k| k == key), "{key} was removed");
    }
    let kept: Vec<_> = left
        .iter()
        .filter(|k| !foreign.contains(&k.as_str()) && k.starts_with("fsa/snapshots/"))
        .collect();
    assert_eq!(kept.len(), 2, "{kept:?}");
    assert!(kept[0].contains("20260303") && kept[1].contains("20260304"), "{kept:?}");
}

#[tokio::test]
async fn e2e_0136_r2_009_a_failed_backup_deletes_nothing_and_is_retried_when_due() {
    let bk = Bk::with(|c| c.backup.keep = 1).await;
    let old = "fsa/snapshots/fsa-20200101T000000Z-0123abcd.tar.gz";
    let older = "fsa/snapshots/fsa-20190101T000000Z-0123abcd.tar.gz";
    bk.s3.insert(BUCKET, old, b"old");
    bk.s3.insert(BUCKET, older, b"older");
    *bk.s3.objects.refuse_put.lock().unwrap() = Some("snapshots/".into());
    assert!(service::tick(&bk.state, at(1, 0)).await.unwrap());
    assert_eq!(bk.snapshots(), vec![older.to_string(), old.to_string()]);
    let failed = bk.runs().await.remove(0);
    assert_eq!(failed.state, "failed");
    let error = failed.error.unwrap();
    assert!(error.contains("s3 put") && !error.contains(SECRET), "{error}");
    *bk.s3.objects.refuse_put.lock().unwrap() = None;
    assert!(!service::tick(&bk.state, at(1, 23)).await.unwrap());
    assert!(service::tick(&bk.state, at(2, 0)).await.unwrap());
    assert_eq!(bk.snapshots().len(), 1);
}

#[tokio::test]
async fn e2e_0136_r2_010_the_snapshot_just_made_survives_a_later_named_one() {
    let bk = Bk::with(|c| c.backup.keep = 1).await;
    // Left by a server whose clock was ahead.
    let ahead = "fsa/snapshots/fsa-20990101T000000Z-0123abcd.tar.gz";
    bk.s3.insert(BUCKET, ahead, b"ahead");
    service::tick(&bk.state, at(1, 0)).await.unwrap();
    let left = bk.snapshots();
    assert_eq!(left.len(), 2, "{left:?}");
    assert!(left[0].contains("20260301") && left[1] == ahead, "{left:?}");
}
