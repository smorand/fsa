//! SPEC-0133 tests: the persistent activity log, its writer, retention, search and the
//! one row per operation table. SQLite always runs; PostgreSQL runs on the same suite
//! when `MCPFS_TEST_PG_DSN` is set and the build has the `postgres` feature.

use crate::activity::{
    ActivityRow, ActivitySink, ActivityStore, ActivityWriter, FACET_CAP, Filters,
};
use crate::errors::code;
use crate::storage::rel::{Query, RelationalDb, SqliteRelationalDb};
use serde_json::Value;
use std::sync::Arc;

fn row(at: &str, person: &str, project: &str, op: &str, path: &str) -> ActivityRow {
    ActivityRow {
        id: format!("act-{}", uuid::Uuid::new_v4().simple()),
        at: at.into(),
        person: person.into(),
        project: project.into(),
        op: op.into(),
        path: path.into(),
        detail: String::new(),
    }
}

fn at(day: u32, sec: u32) -> String {
    format!("2025-03-{day:02}T10:00:{sec:02}.000Z")
}

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect()
}

async fn find(store: &ActivityStore, list: &[(&str, &str)], marker: &str) -> Value {
    let f = Filters::from_pairs(&pairs(list)).expect("valid filters");
    store.search(&f, marker).await.expect("search")
}

fn paths(v: &Value) -> Vec<String> {
    v["entries"].as_array().unwrap().iter().map(|e| e["path"].as_str().unwrap().into()).collect()
}

async fn sqlite() -> (Arc<dyn RelationalDb>, ActivityStore) {
    let admin = crate::storage::admin::RelationalAdminStore::in_memory().await.unwrap();
    use crate::storage::traits::AdminBackend;
    admin.connect().await.unwrap();
    let store = admin.activity().unwrap();
    // The same database through the admin's own handle.
    let db: Arc<dyn RelationalDb> = Arc::new(SqliteRelationalDb::open_in_memory().unwrap());
    db.migrate(&crate::storage::admin::schema()).await.unwrap();
    drop(store);
    (db.clone(), ActivityStore::new(db))
}

#[cfg(feature = "postgres")]
async fn postgres() -> Option<(Arc<dyn RelationalDb>, ActivityStore)> {
    use crate::storage::rel::{PoolSettings, PostgresRelationalDb};
    let dsn = std::env::var("MCPFS_TEST_PG_DSN").ok()?;
    let schema = format!("act_{}", uuid::Uuid::new_v4().simple());
    let db: Arc<dyn RelationalDb> = Arc::new(
        PostgresRelationalDb::connect(&dsn, &schema, PoolSettings::default())
            .await
            .expect("MCPFS_TEST_PG_DSN is set but connection failed"),
    );
    db.migrate(&crate::storage::admin::schema()).await.unwrap();
    Some((db.clone(), ActivityStore::new(db)))
}

#[cfg(not(feature = "postgres"))]
async fn postgres() -> Option<(Arc<dyn RelationalDb>, ActivityStore)> {
    None
}

async fn setting(db: &Arc<dyn RelationalDb>, n: u32, at: &str, person: &str, action: &str) {
    db.execute(
        &Query::new(
            "INSERT INTO setting_change (change_id, at, person, action, target_kind, target_id, \
             target_name, fields) VALUES (?1, ?2, ?3, ?4, 'provider', 'p1', 'Acme', '[\"endpoint\"]')",
        )
        .bind(format!("chg-{n:012}"))
        .bind(at)
        .bind(person)
        .bind(action),
    )
    .await
    .unwrap();
}

/// Run `suite` on every engine this run has.
macro_rules! on_engines {
    ($name:ident, $suite:ident) => {
        #[tokio::test]
        async fn $name() {
            let (db, store) = sqlite().await;
            $suite(db, store).await;
            if let Some((db, store)) = postgres().await {
                $suite(db, store).await;
            }
        }
    };
}

async fn filters_suite(db: Arc<dyn RelationalDb>, store: ActivityStore) {
    store
        .insert_batch(&[
            row(&at(1, 1), "ann@x.io", "alpha", "write", "/a.txt"),
            row(&at(2, 1), "bob@x.io", "alpha", "delete", "/b.txt"),
            row(&at(3, 1), "ann@x.io", "beta", "move", "/c.txt"),
            row(&at(4, 1), "bob@x.io", "beta", "write", "/d.txt"),
        ])
        .await
        .unwrap();
    setting(&db, 1, "2025-03-02T12:00:00Z", "ann@x.io", "create").await;
    let all = find(&store, &[], "").await;
    assert_eq!(all["entries"].as_array().unwrap().len(), 5);
    assert_eq!(paths(&all)[0], "/d.txt", "newest first");
    // Inclusive dates: both ends count, and a date `to` covers the whole day.
    let r = find(&store, &[("from", "2025-03-02"), ("to", "2025-03-03")], "").await;
    assert_eq!(paths(&r), ["/c.txt", "provider Acme", "/b.txt"]);
    let r =
        find(&store, &[("from", "2025-03-02T10:00:01Z"), ("to", "2025-03-02T10:00:01Z")], "").await;
    assert_eq!(paths(&r), ["/b.txt"]);
    assert_eq!(
        paths(
            &find(&store, &[("person", "ann@x.io"), ("person", "bob@x.io"), ("op", "write")], "")
                .await
        ),
        ["/d.txt", "/a.txt"]
    );
    assert_eq!(paths(&find(&store, &[("project", "alpha")], "").await), ["/b.txt", "/a.txt"]);
    assert_eq!(
        paths(&find(&store, &[("kind", "file"), ("person", "ann@x.io")], "").await),
        ["/c.txt", "/a.txt"]
    );
    let s = find(&store, &[("kind", "setting")], "").await;
    assert_eq!(s["entries"][0]["source"], "setting");
    assert_eq!(s["entries"][0]["op"], "create");
    assert_eq!(s["entries"][0]["detail"], "endpoint");
    // A setting change has no project, so a project filter leaves it out.
    assert!(
        !paths(&find(&store, &[("project", "alpha"), ("project", "beta")], "").await)
            .contains(&"provider Acme".to_string())
    );
    // Merged: the setting change sits between the files around its time.
    let merged = paths(&all);
    assert_eq!(merged.iter().position(|p| p == "provider Acme"), Some(2));
    for bad in [
        vec![("from", "2025-03-05"), ("to", "2025-03-01")],
        vec![("from", "not a date")],
        vec![("kind", "nope")],
        vec![("page_size", "0")],
        vec![("page_size", "201")],
    ] {
        let e = Filters::from_pairs(&pairs(&bad)).unwrap_err();
        assert_eq!(e.code, code::INVALID_ARGUMENT, "{bad:?}");
    }
    assert!(store.search(&Filters::from_pairs(&[]).unwrap(), "garbage").await.is_err());
}
on_engines!(filters_dates_persons_ops_projects_kind_and_merge, filters_suite);

async fn regex_suite(_db: Arc<dyn RelationalDb>, store: ActivityStore) {
    store
        .insert_batch(&[
            row(&at(1, 1), "a@x.io", "docs", "write", "/Reports/q1 (final).PDF"),
            row(&at(1, 2), "a@x.io", "docs", "write", "/notes/a_b.txt"),
            row(&at(1, 3), "a@x.io", "other", "write", "/notes/axb.txt"),
        ])
        .await
        .unwrap();
    // Anchors apply to project:path as a whole.
    assert_eq!(paths(&find(&store, &[("target", "^docs:/notes/")], "").await), ["/notes/a_b.txt"]);
    assert_eq!(paths(&find(&store, &[("target", "^other:")], "").await), ["/notes/axb.txt"]);
    // Special characters of a path are matched when escaped.
    assert_eq!(
        paths(&find(&store, &[("target", r"\(final\)\.pdf$")], "").await),
        ["/Reports/q1 (final).PDF"]
    );
    assert_eq!(paths(&find(&store, &[("target", r"a_b\.txt")], "").await), ["/notes/a_b.txt"]);
    // Case insensitive by default, exact with case=1.
    assert_eq!(
        find(&store, &[("target", "reports")], "").await["entries"].as_array().unwrap().len(),
        1
    );
    assert!(
        find(&store, &[("target", "reports"), ("case", "1")], "").await["entries"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        find(&store, &[("target", "Reports"), ("case", "1")], "").await["entries"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    // Invalid pattern: 400 class error carrying the parse message.
    let e = Filters::from_pairs(&pairs(&[("target", "(unclosed")])).unwrap_err();
    assert_eq!(e.code, code::INVALID_ARGUMENT);
    assert!(e.message.contains("invalid target pattern"), "{}", e.message);
    // Length limit: 200 characters pass, 201 do not.
    assert!(Filters::from_pairs(&pairs(&[("target", &"a".repeat(200))])).is_ok());
    assert!(Filters::from_pairs(&pairs(&[("target", &"a".repeat(201))])).is_err());
}
on_engines!(target_regex_cases, regex_suite);

async fn catastrophic_suite(_db: Arc<dyn RelationalDb>, store: ActivityStore) {
    let long = format!("/{}!", "a".repeat(5000));
    store.insert_batch(&[row(&at(1, 1), "a@x.io", "p", "write", &long)]).await.unwrap();
    let started = std::time::Instant::now();
    let r = find(&store, &[("target", "(a+)+$")], "").await;
    assert!(r["entries"].as_array().unwrap().is_empty());
    let r = find(&store, &[("target", "^(a|aa)+$")], "").await;
    assert!(r["entries"].as_array().unwrap().is_empty());
    assert!(started.elapsed().as_secs() < 5, "a backtracking pattern stays linear");
}
on_engines!(a_catastrophic_pattern_is_linear_and_bounded, catastrophic_suite);

async fn scan_cap_suite(_db: Arc<dyn RelationalDb>, store: ActivityStore) {
    let rows: Vec<ActivityRow> = (0..21_000)
        .map(|i| {
            row(
                &format!("2025-03-01T00:{:02}:{:02}.{:03}Z", i / 3600 % 60, i / 60 % 60, i % 60),
                "a@x.io",
                "p",
                "write",
                &format!("/f{i}"),
            )
        })
        .collect();
    for chunk in rows.chunks(5000) {
        store.insert_batch(chunk).await.unwrap();
    }
    let r = find(&store, &[("target", "zzz")], "").await;
    assert_eq!(r["truncated"], true);
    assert!(r["entries"].as_array().unwrap().is_empty());
    let marker = r["marker"].as_str().unwrap().to_string();
    assert!(!marker.is_empty(), "the marker continues the scan");
    // The remaining ~1000 rows are scanned by the continuation, which finishes.
    let r2 = find(&store, &[("target", "zzz")], &marker).await;
    assert_eq!(r2["truncated"], false);
    assert_eq!(r2["marker"], "");
}
on_engines!(regex_scan_is_bounded_and_continues_with_the_marker, scan_cap_suite);

async fn keyset_suite(_db: Arc<dyn RelationalDb>, store: ActivityStore) {
    let rows: Vec<ActivityRow> =
        (0..30).map(|i| row(&at(1, i), "a@x.io", "p", "write", &format!("/f{i:02}"))).collect();
    store.insert_batch(&rows).await.unwrap();
    let first = find(&store, &[("page_size", "10")], "").await;
    let marker = first["marker"].as_str().unwrap().to_string();
    // New rows arrive between the pages; they are newer, so the next page is unchanged.
    let fresh: Vec<ActivityRow> =
        (0..5).map(|i| row(&at(9, i), "a@x.io", "p", "write", &format!("/new{i}"))).collect();
    store.insert_batch(&fresh).await.unwrap();
    let second = find(&store, &[("page_size", "10")], &marker).await;
    let third = find(&store, &[("page_size", "10")], second["marker"].as_str().unwrap()).await;
    let mut seen: Vec<String> = paths(&first);
    seen.extend(paths(&second));
    seen.extend(paths(&third));
    let expect: Vec<String> = (0..30).rev().map(|i| format!("/f{i:02}")).collect();
    assert_eq!(seen, expect, "no repeat, no gap");
    assert_eq!(third["marker"], "", "the last page ends the listing");
}
on_engines!(keyset_pagination_is_stable_while_rows_arrive, keyset_suite);

async fn facets_suite(db: Arc<dyn RelationalDb>, store: ActivityStore) {
    let rows: Vec<ActivityRow> =
        (0..600).map(|i| row(&at(1, 1), &format!("u{i:03}@x.io"), "p", "write", "/f")).collect();
    store.insert_batch(&rows).await.unwrap();
    setting(&db, 1, "2025-03-02T12:00:00Z", "admin@x.io", "create").await;
    let f = store.facets().await.unwrap();
    assert_eq!(f["persons"].as_array().unwrap().len(), FACET_CAP);
    assert_eq!(f["projects"], serde_json::json!(["p"]));
    let ops: Vec<&str> = f["ops"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    assert_eq!(ops, ["create", "write"]);
}
on_engines!(facets_are_distinct_sorted_and_capped, facets_suite);

async fn purge_suite(db: Arc<dyn RelationalDb>, store: ActivityStore) {
    let old: Vec<ActivityRow> = (0..5100)
        .map(|i| row("2020-01-01T00:00:00.000Z", "a@x.io", "p", "write", &format!("/old{i}")))
        .collect();
    for chunk in old.chunks(2000) {
        store.insert_batch(chunk).await.unwrap();
    }
    store
        .insert_batch(&[row("2025-03-01T00:00:00.000Z", "a@x.io", "p", "write", "/keep")])
        .await
        .unwrap();
    let n = store.purge_before("2025-01-01T00:00:00.000Z").await.unwrap();
    assert_eq!(n, 5100, "batches of 5000 loop to the end");
    assert_eq!(paths(&find(&store, &[], "").await), ["/keep"]);
    setting(&db, 1, "2020-01-01T00:00:00Z", "a@x.io", "create").await;
    store.purge_before("2030-01-01T00:00:00.000Z").await.unwrap();
    assert_eq!(
        find(&store, &[("kind", "setting")], "").await["entries"].as_array().unwrap().len(),
        1,
        "setting changes are never purged here"
    );
}
on_engines!(retention_purge_removes_only_old_rows, purge_suite);

#[tokio::test]
async fn sweep_activity_honours_the_retention_setting() {
    use crate::storage::traits::AdminBackend;
    let admin = crate::storage::admin::RelationalAdminStore::in_memory().await.unwrap();
    admin.connect().await.unwrap();
    let store = admin.activity().unwrap();
    let now = chrono::Utc::now();
    let stamp = |days: i64| {
        (now - chrono::Duration::days(days)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    };
    store
        .insert_batch(&[
            row(&stamp(200), "a@x.io", "p", "write", "/old"),
            row(&stamp(10), "a@x.io", "p", "write", "/new"),
        ])
        .await
        .unwrap();
    let now_unix = now.timestamp() as f64;
    assert_eq!(
        crate::purge::sweep_activity(now_unix, &admin, 0).await.unwrap(),
        0,
        "0 disables the purge"
    );
    assert_eq!(paths(&find(&store, &[], "").await).len(), 2);
    assert_eq!(crate::purge::sweep_activity(now_unix, &admin, 180).await.unwrap(), 1);
    assert_eq!(paths(&find(&store, &[], "").await), ["/new"]);
}

#[tokio::test]
async fn a_full_queue_drops_the_oldest_and_never_blocks() {
    let (_db, store) = sqlite().await;
    let w = ActivityWriter::new(store.clone(), 3);
    // Not spawned: nothing drains, so the fourth and fifth entries overflow.
    for i in 0..5 {
        w.record(row(&at(1, i), "a@x.io", "p", "write", &format!("/f{i}")));
    }
    assert_eq!(w.pending(), 3);
    assert_eq!(w.dropped(), 2);
    w.flush().await;
    assert_eq!(w.pending(), 0);
    assert_eq!(paths(&find(&store, &[], "").await), ["/f4", "/f3", "/f2"], "the newest survive");
}

#[tokio::test]
async fn the_spawned_writer_stores_in_the_background_and_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("admin.db");
    {
        let db: Arc<dyn RelationalDb> = Arc::new(SqliteRelationalDb::open(&file).unwrap());
        db.migrate(&crate::storage::admin::schema()).await.unwrap();
        let w = ActivityWriter::new(ActivityStore::new(db.clone()), 100);
        let task = w.spawn();
        w.record(row(&at(1, 1), "a@x.io", "p", "write", "/kept"));
        for _ in 0..100 {
            if w.pending() == 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        w.flush().await;
        task.abort();
    }
    let db: Arc<dyn RelationalDb> = Arc::new(SqliteRelationalDb::open(&file).unwrap());
    db.migrate(&crate::storage::admin::schema()).await.unwrap();
    let store = ActivityStore::new(db);
    assert_eq!(paths(&find(&store, &[], "").await), ["/kept"], "the row outlives the process");
}

// ── one row per operation ────────────────────────────────────────────────────────

mod ops_table {
    use super::*;
    use crate::config::ServerConfig;
    use crate::mcp::server::McpServer;
    use crate::state::AppState;
    use crate::storage::traits::AdminBackend;
    use base64::Engine as _;
    use rmcp::handler::server::wrapper::Parameters;
    use rmcp::model::{CallToolResult, ContentBlock};
    use serde::de::DeserializeOwned;
    use serde_json::json;
    use std::collections::HashSet;

    const ADA: &str = "ada@example.com";
    const BOB: &str = "bob@example.com";
    const P: &str = "atlas";

    struct Fx {
        _dir: tempfile::TempDir,
        state: Arc<AppState>,
        writer: Arc<ActivityWriter>,
        store: ActivityStore,
        seen: std::sync::Mutex<HashSet<String>>,
    }

    fn args<T: DeserializeOwned>(v: Value) -> Parameters<T> {
        Parameters(serde_json::from_value(v).expect("arguments deserialize"))
    }

    fn outcome(
        r: std::result::Result<CallToolResult, rmcp::ErrorData>,
    ) -> std::result::Result<Value, String> {
        let r = r.expect("a tool result");
        let text = r
            .content
            .iter()
            .find_map(|c| match c {
                ContentBlock::Text(t) => Some(t.text.clone()),
                _ => None,
            })
            .expect("text");
        if r.is_error == Some(true) { Err(text) } else { Ok(serde_json::from_str(&text).unwrap()) }
    }

    impl Fx {
        async fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let mut config = ServerConfig::default();
            config.infra.meta.dir = dir.path().join("volumes").display().to_string();
            config.infra.blob.dir = dir.path().join("blobs").display().to_string();
            config.auth.jwt.public_key_path = String::new();
            config.auth.admins = vec![ADA.into()];
            config.safety.allow_hard_delete = true;
            let config = Arc::new(config);
            let admin =
                Arc::new(crate::storage::admin::RelationalAdminStore::in_memory().await.unwrap());
            admin.connect().await.unwrap();
            admin.create_project(P, ADA).await.unwrap();
            let store = admin.activity().unwrap();
            let safety = Arc::new(crate::safety::SafetyManager::new(config.safety.clone()));
            safety.attach_limits(admin.clone());
            let writer = ActivityWriter::new(store.clone(), 1000);
            safety.attach_activity(writer.clone());
            let state = Arc::new(AppState {
                config: config.clone(),
                admin,
                stores: Arc::new(crate::storage::StoreManager::new(
                    config.clone(),
                    crate::storage::test_registry(),
                )),
                safety,
                identity: Arc::new(crate::identity::IdentityResolver::new(&config.auth)),
                editors: Arc::new(crate::tools::editor::EditorRegistry::new()),
                doc_service: Some(Arc::new(crate::docs::service::StubDocService::ok(
                    "# converted",
                ))),
                search: None,
            });
            state.stores.provision_volume(P).await.unwrap();
            Self { _dir: dir, state, writer, store, seen: Default::default() }
        }

        fn server(&self) -> McpServer {
            McpServer::new(self.state.clone(), ADA.to_string())
        }

        /// The rows that appeared since the last call, oldest first.
        async fn fresh(&self) -> Vec<Value> {
            self.writer.flush().await;
            let all = find(&self.store, &[("page_size", "200")], "").await;
            let mut seen = self.seen.lock().unwrap();
            let mut out: Vec<Value> = all["entries"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|e| seen.insert(e["id"].as_str().unwrap().into()))
                .cloned()
                .collect();
            out.reverse();
            out
        }

        /// Assert exactly one new row, with this op and path (and detail containing `detail`).
        async fn one(&self, what: &str, op: &str, project: &str, path: &str, detail: &str) {
            let rows = self.fresh().await;
            assert_eq!(rows.len(), 1, "{what}: exactly one row, got {rows:?}");
            let r = &rows[0];
            assert_eq!(
                (
                    r["op"].as_str().unwrap(),
                    r["project"].as_str().unwrap(),
                    r["path"].as_str().unwrap()
                ),
                (op, project, path),
                "{what}"
            );
            assert!(
                r["detail"].as_str().unwrap().contains(detail),
                "{what}: detail {}",
                r["detail"]
            );
            assert_eq!(r["source"], "file");
            assert_eq!(r["person"], ADA);
        }

        async fn none(&self, what: &str) {
            let rows = self.fresh().await;
            assert!(rows.is_empty(), "{what}: a refusal logs nothing, got {rows:?}");
        }
    }

    fn b64(b: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(b)
    }

    #[tokio::test]
    async fn every_operation_leaves_exactly_one_row_and_a_refusal_none() {
        let fx = Fx::new().await;
        let s = || fx.server();
        let m = |extra: Value| {
            let mut v = json!({"mount_id": P});
            v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            v
        };
        let ok = |r| outcome(r).unwrap_or_else(|e| panic!("expected success: {e}"));

        // Files: every write family member.
        ok(s()
            .fs_write(args(m(
                json!({"path": "/w.txt", "content": "one\n", "create_parents": true}),
            )))
            .await);
        fx.one("fs.write", "write", P, "/w.txt", "bytes").await;
        ok(s().fs_append(args(m(json!({"path": "/w.txt", "content": "two\n"})))).await);
        fx.one("fs.append", "append", P, "/w.txt", "bytes").await;
        ok(s().fs_create_empty(args(m(json!({"path": "/e.txt"})))).await);
        fx.one("fs.create_empty", "create_empty", P, "/e.txt", "").await;
        ok(s()
            .fs_write_bytes(args(m(
                json!({"path": "/u/b.bin", "base64": b64(b"xyz"), "create_parents": true}),
            )))
            .await);
        fx.one("fs.write_bytes", "write", P, "/u/b.bin", "3 bytes").await;
        ok(s().fs_read(args(m(json!({"path": "/w.txt"})))).await);
        fx.none("a read").await;
        ok(s()
            .fs_edit(args(m(json!({"path": "/w.txt", "old_string": "one", "new_string": "ONE"}))))
            .await);
        fx.one("fs.edit", "edit", P, "/w.txt", "").await;
        ok(s()
            .fs_multi_edit(args(m(
                json!({"path": "/w.txt", "edits": [{"old_string": "two", "new_string": "TWO"}]}),
            )))
            .await);
        fx.one("fs.multi_edit", "multi_edit", P, "/w.txt", "").await;
        ok(s()
            .fs_search_replace(args(m(
                json!({"path": "/w.txt", "search_block": "TWO", "replace_block": "2"}),
            )))
            .await);
        fx.one("fs.search_replace", "search_replace", P, "/w.txt", "").await;
        ok(s()
            .fs_insert_at_line(args(m(json!({"path": "/w.txt", "line": 1, "content": "top"}))))
            .await);
        fx.one("fs.insert_at_line", "insert_at_line", P, "/w.txt", "").await;
        ok(s().fs_read(args(m(json!({"path": "/w.txt"})))).await);
        fx.none("a read again").await;
        let patch = "*** Begin Patch\n*** Update File: /w.txt\n@@\n-ONE\n+one\n*** End Patch\n";
        ok(s().fs_apply_patch(args(m(json!({"patch_text": patch})))).await);
        fx.one("fs.apply_patch", "apply_patch", P, "/w.txt", "").await;
        ok(s().fs_mkdir(args(m(json!({"path": "/dir/sub", "parents": true})))).await);
        fx.one("fs.mkdir", "mkdir", P, "/dir/sub", "").await;
        ok(s().fs_copy(args(m(json!({"source": "/w.txt", "destination": "/c.txt"})))).await);
        fx.one("fs.copy", "copy", P, "/w.txt", "/c.txt").await;
        ok(s().fs_move(args(m(json!({"source": "/c.txt", "destination": "/moved.txt"})))).await);
        fx.one("fs.move", "move", P, "/c.txt", "/moved.txt").await;
        ok(s().fs_delete(args(m(json!({"path": "/moved.txt"})))).await);
        fx.one("fs.delete soft", "delete", P, "/moved.txt", "mcp_trash").await;
        let listed = ok(s().fs_trash_list(args(m(json!({})))).await);
        let trash_path = listed["entries"][0]["trash_path"].as_str().unwrap().to_string();
        fx.none("a trash list").await;
        ok(s().fs_trash_restore(args(m(json!({"trash_path": trash_path})))).await);
        fx.one("fs.trash_restore", "trash_restore", P, "/moved.txt", "from").await;
        ok(s().fs_delete(args(m(json!({"path": "/moved.txt", "trash": false})))).await);
        fx.one("fs.delete hard", "delete", P, "/moved.txt", "hard").await;
        ok(s().fs_delete(args(m(json!({"path": "/e.txt"})))).await);
        fx.fresh().await;
        let listed = ok(s().fs_trash_list(args(m(json!({})))).await);
        let trash_path = listed["entries"][0]["trash_path"].as_str().unwrap().to_string();
        ok(s().fs_trash_delete(args(m(json!({"trash_path": trash_path})))).await);
        fx.one("fs.trash_delete", "delete", P, &trash_path, "hard").await;

        // Archive, docx, conversion, recalculation.
        let zip = crate::tools::archive::tests::build_zip(&[("in.txt", b"zipped")], None);
        ok(s()
            .fs_write_bytes(args(m(
                json!({"path": "/uploads/p.zip", "base64": b64(&zip), "create_parents": true}),
            )))
            .await);
        fx.fresh().await;
        ok(s()
            .fs_extract_archive(args(m(json!({"path": "/uploads/p.zip", "destination": "/out"}))))
            .await);
        fx.one("fs.extract_archive", "extract_archive", P, "/uploads/p.zip", "").await;
        ok(s().fs_write_docx(args(m(json!({"path": "/d.docx", "markdown": "# T\n\nbody"})))).await);
        fx.one("fs.write_docx", "write_docx", P, "/d.docx", "bytes").await;
        ok(s().fs_documentize(args(m(json!({"path": "/d.docx"})))).await);
        fx.one("fs.documentize", "doc_service", P, "/d.docx", "").await;
        let set = ok(s()
            .fs_create_chunk_set(args(m(json!({"path": "/w.txt", "strategy": "fixed"}))))
            .await);
        fx.fresh().await;
        let set_id = set["set_id"].as_str().unwrap_or_else(|| panic!("set: {set}")).to_string();
        ok(s()
            .fs_recalculate(args(m(json!({"path": "/w.txt", "kind": "chunks", "set_id": set_id}))))
            .await);
        fx.one("fs.recalculate chunks", "recalculate", P, "/w.txt", "chunks").await;

        // Refusals log nothing: no clobber, missing path, hard delete off, a non member.
        let e = outcome(s().fs_write(args(m(json!({"path": "/w.txt", "content": "x"})))).await);
        assert!(e.is_err());
        fx.none("fs.write without overwrite").await;
        assert!(outcome(s().fs_delete(args(m(json!({"path": "/nope.txt"})))).await).is_err());
        fx.none("fs.delete of a missing path").await;
        assert!(
            outcome(
                s().fs_recalculate(args(m(json!({"path": "/nope.txt", "kind": "chunks"})))).await
            )
            .is_err()
        );
        fx.none("fs.recalculate of a missing path").await;
        let stranger = McpServer::new(fx.state.clone(), BOB.to_string());
        assert!(
            outcome(stranger.fs_write(args(m(json!({"path": "/x.txt", "content": "x"})))).await)
                .is_err()
        );
        fx.none("a write by a non member").await;

        // Projects and members.
        ok(s().admin_create_project(args(json!({"project_id": "beta", "owner": BOB}))).await);
        fx.one("admin.create_project", "project.create", "beta", "/", BOB).await;
        ok(s()
            .admin_add_member(args(json!({"project_id": "beta", "person": "cy@example.com"})))
            .await);
        fx.one("admin.add_member", "project.member_add", "beta", "/", "cy@example.com").await;
        ok(s()
            .admin_remove_member(args(json!({"project_id": "beta", "person": "cy@example.com"})))
            .await);
        fx.one("admin.remove_member", "project.member_remove", "beta", "/", "cy@example.com").await;
        ok(s().admin_set_project_quota(args(json!({"project_id": "beta", "max_mb": 5}))).await);
        fx.one("admin.set_project_quota", "project.quota", "beta", "/", "5242880").await;
        ok(s().admin_set_purge_config(args(json!({"project_id": "beta", "autopurge_enabled": false, "use_internal_purge": false}))).await);
        fx.one("admin.set_purge_config", "project.purge_config", "beta", "/", "").await;
        assert!(
            outcome(
                s().admin_add_member(args(
                    json!({"project_id": "ghost", "person": "x@example.com"})
                ))
                .await
            )
            .is_err()
        );
        fx.none("add_member on a missing project").await;
        ok(s().admin_delete_project(args(json!({"project_id": "beta"}))).await);
        fx.one("admin.delete_project", "project.delete", "beta", "/", "").await;
        // Undelete needs a soft deleted project.
        fx.state.admin.soft_delete_project(P).await.unwrap();
        ok(s().admin_undelete_project(args(json!({"project_id": P}))).await);
        fx.one("admin.undelete_project", "project.undelete", P, "/", "").await;
        // The shared engine functions the REST plane and the screens call log too.
        crate::tools::admin::create_own_project(&fx.state, ADA, "gamma", None).await.unwrap();
        fx.one("create_own_project", "project.create", "gamma", "/", ADA).await;
        crate::tools::admin::transfer_owner_for(&fx.state, ADA, "gamma", BOB).await.unwrap();
        fx.one("transfer_owner_for", "project.owner_transfer", "gamma", "/", BOB).await;
        crate::tools::admin::set_quota_for(&fx.state, ADA, "gamma", None).await.unwrap();
        fx.one("set_quota_for", "project.quota", "gamma", "/", "unlimited").await;
        crate::tools::admin::delete_project_for(&fx.state, ADA, "gamma").await.unwrap();
        fx.one("delete_project_for", "project.delete", "gamma", "/", "").await;
    }
}
