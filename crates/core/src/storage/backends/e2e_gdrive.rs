//! SPEC-0139: the Google Drive backend kind.

use super::e2e::{ADMIN, ANN, Bx, KEY};
use crate::drive::fake::{FakeGoogle, GOOD_CODE, REFRESH};
use crate::storage::blob::gdrive::GdriveBlobStore;
use crate::storage::traits::BlobBackend;
use crate::tools::backends as ops;
use serde_json::{Value, json};

const BASE: &str = "https://fsa.example.org";
const REDIRECT: &str = "https://fsa.example.org/app/storage/gdrive/callback";

struct Gx {
    bx: Bx,
    google: FakeGoogle,
}

async fn gx() -> Gx {
    let google = FakeGoogle::start().await;
    let (base, secret) = (google.base.clone(), crate::drive::fake::CLIENT_SECRET);
    let bx = Bx::with(move |c| {
        c.drive.enabled = true;
        c.drive.client_id = "client-id-1".into();
        c.drive.client_secret = crate::config::Secret::new(secret);
        c.drive.test_base = base;
        c.server.public_base_url = BASE.into();
    })
    .await;
    Gx { bx, google }
}

impl Gx {
    fn raw_store(&self, folder: &str) -> GdriveBlobStore {
        self.google.folder("root-x", "fsa blobs", "root");
        GdriveBlobStore::new(&self.bx.state.config.drive, "root-x", folder.into(), REFRESH).unwrap()
    }

    /// Starts and finishes a connection the way Google would.
    async fn connect(&self, name: &str, access: &[&str]) -> Value {
        let access: Vec<String> = access.iter().map(|s| s.to_string()).collect();
        let out = ops::create_backend(&self.bx.state, ADMIN, name, "gdrive", &json!({}), &access)
            .await
            .unwrap();
        let st = crate::drive::harness_state_of(out["url"].as_str().unwrap());
        ops::finish_gdrive(&self.bx.state, None, GOOD_CODE, &st, REDIRECT).await.unwrap()
    }

    fn files_named(&self, name: &str) -> usize {
        self.google.g.lock().unwrap().files.iter().filter(|f| f.name == name).count()
    }
}

#[tokio::test]
async fn e2e_0139_g1_001_the_project_folder_is_made_once() {
    let g = gx().await;
    let s = g.raw_store("proj-a");
    s.ensure_bucket().await.unwrap();
    s.ensure_bucket().await.unwrap();
    let other = g.raw_store("proj-a");
    other.ensure_bucket().await.unwrap();
    assert_eq!(g.files_named("proj-a"), 1);
}

#[tokio::test]
async fn e2e_0139_g1_002_a_blob_goes_in_and_comes_back() {
    let g = gx().await;
    let s = g.raw_store("proj-a");
    s.ensure_bucket().await.unwrap();
    s.put("k1", b"hello drive").await.unwrap();
    assert_eq!(s.get("k1", 0, None).await.unwrap(), b"hello drive");
    assert!(s.exists("k1").await.unwrap() && !s.exists("nope").await.unwrap());
}

#[tokio::test]
async fn e2e_0139_g1_003_putting_a_key_again_replaces_it_without_a_copy() {
    let g = gx().await;
    let s = g.raw_store("proj-a");
    s.put("k1", b"first").await.unwrap();
    s.put("k1", b"second").await.unwrap();
    assert_eq!(s.get("k1", 0, None).await.unwrap(), b"second");
    assert_eq!(g.files_named("k1"), 1);
    assert_eq!(g.google.calls("upload-update"), 1);
}

#[tokio::test]
async fn e2e_0139_g1_004_a_range_is_read_and_a_range_past_the_end_is_empty() {
    let g = gx().await;
    let s = g.raw_store("proj-a");
    s.put("k1", b"0123456789").await.unwrap();
    assert_eq!(s.get("k1", 2, Some(3)).await.unwrap(), b"234");
    assert_eq!(s.get("k1", 7, None).await.unwrap(), b"789");
    assert_eq!(s.get("k1", 99, Some(5)).await.unwrap(), b"");
    assert_eq!(s.get("k1", 3, Some(0)).await.unwrap(), b"");
}

#[tokio::test]
async fn e2e_0139_g1_005_a_missing_blob_is_not_found() {
    let g = gx().await;
    let s = g.raw_store("proj-a");
    assert_eq!(s.get("nope", 0, None).await.unwrap_err().code, "ERR_NOT_FOUND", "no folder yet");
    s.ensure_bucket().await.unwrap();
    assert_eq!(s.get("nope", 0, None).await.unwrap_err().code, "ERR_NOT_FOUND");
}

#[tokio::test]
async fn e2e_0139_g1_006_a_delete_removes_and_a_second_delete_is_quiet() {
    let g = gx().await;
    let s = g.raw_store("proj-a");
    s.put("k1", b"x").await.unwrap();
    s.delete("k1").await.unwrap();
    s.delete("k1").await.unwrap();
    assert!(!s.exists("k1").await.unwrap());
    assert_eq!(g.files_named("k1"), 0, "permanently removed, not left in the trash");
}

#[tokio::test]
async fn e2e_0139_g1_007_the_list_reads_every_page() {
    let g = gx().await;
    let s = g.raw_store("proj-a");
    for i in 0..5 {
        s.put(&format!("key{i}"), format!("v{i}").as_bytes()).await.unwrap();
    }
    let mut list = s.list().await.unwrap();
    list.sort_by(|a, b| a.key.cmp(&b.key));
    assert_eq!(
        list.iter().map(|e| e.key.as_str()).collect::<Vec<_>>(),
        ["key0", "key1", "key2", "key3", "key4"]
    );
    assert!(list.iter().all(|e| e.size == 2 && e.modified > 0.0));
    assert!(g.google.calls("list:") >= 3, "pages of two");
}

#[tokio::test]
async fn e2e_0139_g1_008_the_modified_time_is_read_and_a_missing_entry_is_not_found() {
    let g = gx().await;
    let s = g.raw_store("proj-a");
    s.put("k1", b"x").await.unwrap();
    let entry = s.list().await.unwrap().remove(0);
    assert!(s.modified(&entry).await.unwrap() > 0.0);
    s.delete("k1").await.unwrap();
    assert_eq!(s.modified(&entry).await.unwrap_err().code, "ERR_NOT_FOUND");
}

#[tokio::test]
async fn e2e_0139_g1_009_removing_the_bucket_removes_the_folder_and_what_it_holds() {
    let g = gx().await;
    let s = g.raw_store("proj-a");
    s.put("k1", b"x").await.unwrap();
    s.remove_bucket().await.unwrap();
    assert_eq!(g.files_named("proj-a") + g.files_named("k1"), 0);
    assert!(s.list().await.unwrap().is_empty());
    s.remove_bucket().await.unwrap();
}

#[tokio::test]
async fn e2e_0139_g1_010_a_folder_removed_behind_our_back_is_made_again_on_the_next_write() {
    let g = gx().await;
    let s = g.raw_store("proj-a");
    s.put("k1", b"x").await.unwrap();
    let id =
        g.google.g.lock().unwrap().files.iter().find(|f| f.name == "proj-a").unwrap().id.clone();
    g.google.remove(&id);
    g.google.g.lock().unwrap().files.retain(|f| f.name != "k1");
    s.put("k2", b"y").await.unwrap();
    assert_eq!(s.get("k2", 0, None).await.unwrap(), b"y");
    assert_eq!(g.files_named("proj-a"), 1);
}

#[tokio::test]
async fn e2e_0139_g1_011_a_rate_limit_is_retried() {
    let g = gx().await;
    let s = g.raw_store("proj-a");
    s.ensure_bucket().await.unwrap();
    {
        let mut st = g.google.g.lock().unwrap();
        st.fail_next = 2;
        st.fail_status = 429;
    }
    s.put("k1", b"x").await.unwrap();
    assert!(s.exists("k1").await.unwrap());
}

#[tokio::test]
async fn e2e_0139_g1_012_google_down_is_an_error_that_names_the_status_and_no_secret() {
    let g = gx().await;
    let s = g.raw_store("proj-a");
    s.ensure_bucket().await.unwrap();
    {
        let mut st = g.google.g.lock().unwrap();
        st.fail_next = 1000;
        st.fail_status = 503;
    }
    let e = s.put("k1", b"x").await.unwrap_err();
    assert!(e.message.contains("503"), "{}", e.message);
    assert!(!e.message.contains(REFRESH));
}

#[tokio::test]
async fn e2e_0139_g1_013_an_expired_access_token_is_refreshed_once() {
    let g = gx().await;
    let s = g.raw_store("proj-a");
    s.put("k1", b"x").await.unwrap();
    let before = g.google.calls("token:refresh_token");
    {
        // Google no longer accepts the token the store holds, only what it will issue next.
        let mut st = g.google.g.lock().unwrap();
        st.valid.clear();
        st.valid.insert("at-someone-else".into());
    }
    assert!(s.exists("k1").await.unwrap());
    assert_eq!(g.google.calls("token:refresh_token"), before + 1, "one refresh, not a loop");
}

#[tokio::test]
async fn e2e_0139_g1_014_odd_names_and_a_few_megabytes_survive() {
    let g = gx().await;
    let s = g.raw_store("proj-a");
    let big: Vec<u8> = (0..3 * 1024 * 1024).map(|i| (i % 251) as u8).collect();
    s.put("it's \"fine\"", &big).await.unwrap();
    assert_eq!(s.get("it's \"fine\"", 0, None).await.unwrap(), big);
}

#[tokio::test]
async fn e2e_0139_g2_001_creating_a_gdrive_backend_answers_with_a_google_url_and_saves_nothing() {
    let g = gx().await;
    let out =
        ops::create_backend(&g.bx.state, ADMIN, "drive one", "gdrive", &json!({}), &[ANN.into()])
            .await
            .unwrap();
    assert_eq!(out["pending"], true);
    let url = out["url"].as_str().unwrap();
    assert!(url.starts_with(&g.google.base) && url.contains("auth%2Fdrive.file"), "{url}");
    assert_eq!(out["redirect_uri"], REDIRECT);
    assert!(g.bx.store().list().await.unwrap().is_empty());
}

#[tokio::test]
async fn e2e_0139_g2_002_the_return_from_google_saves_the_backend_with_an_encrypted_token() {
    let g = gx().await;
    let v = g.connect("drive one", &[ANN]).await;
    assert_eq!((v["kind"].as_str(), v["name"].as_str()), (Some("gdrive"), Some("drive one")));
    assert_eq!(v["access"], json!([ANN]));
    assert!(v["config"]["root_id"].as_str().is_some_and(|r| !r.is_empty()));
    assert_eq!(v["secrets"]["refresh_token"]["has_value"], true);
    assert_eq!(g.files_named("fsa blobs"), 1, "the root folder of the backend");
    assert!(!v.to_string().contains(REFRESH));
    let raw = std::fs::read(g.bx.dir.path().join("admin.db")).unwrap();
    assert!(!String::from_utf8_lossy(&raw).contains(REFRESH));
    assert_eq!(g.files_named("probe-"), 0);
    let probes =
        g.google.g.lock().unwrap().files.iter().filter(|f| f.name.starts_with("probe-")).count();
    assert_eq!(probes, 0, "the probe folder is gone");
}

#[tokio::test]
async fn e2e_0139_g2_003_a_state_cannot_be_used_twice() {
    let g = gx().await;
    let out =
        ops::create_backend(&g.bx.state, ADMIN, "d", "gdrive", &json!({}), &[]).await.unwrap();
    let st = crate::drive::harness_state_of(out["url"].as_str().unwrap());
    ops::finish_gdrive(&g.bx.state, None, GOOD_CODE, &st, REDIRECT).await.unwrap();
    let again = ops::finish_gdrive(&g.bx.state, None, GOOD_CODE, &st, REDIRECT).await.unwrap_err();
    assert_eq!(again.code, "ERR_FORBIDDEN");
    assert_eq!(g.bx.store().list().await.unwrap().len(), 1);
}

#[tokio::test]
async fn e2e_0139_g2_004_a_browser_connection_needs_its_own_session_and_a_tool_one_needs_none() {
    let g = gx().await;
    let url = ops::begin_gdrive_at(&g.bx.state, ADMIN, "b", &[], None, REDIRECT, false).unwrap();
    let st = crate::drive::harness_state_of(&url);
    let e = ops::finish_gdrive(&g.bx.state, None, GOOD_CODE, &st, REDIRECT).await.unwrap_err();
    assert_eq!(e.code, "ERR_FORBIDDEN", "no session, begun in a browser");
    let url = ops::begin_gdrive_at(&g.bx.state, ADMIN, "b", &[], None, REDIRECT, false).unwrap();
    let st = crate::drive::harness_state_of(&url);
    let e = ops::finish_gdrive(&g.bx.state, Some(ANN), GOOD_CODE, &st, REDIRECT).await.unwrap_err();
    assert_eq!(e.code, "ERR_FORBIDDEN", "another person");
    assert!(g.bx.store().list().await.unwrap().is_empty());
}

#[tokio::test]
async fn e2e_0139_g2_005_a_store_that_fails_its_test_leaves_nothing_behind() {
    let g = gx().await;
    let out =
        ops::create_backend(&g.bx.state, ADMIN, "d", "gdrive", &json!({}), &[]).await.unwrap();
    let st = crate::drive::harness_state_of(out["url"].as_str().unwrap());
    g.google.g.lock().unwrap().full = true;
    let e = ops::finish_gdrive(&g.bx.state, None, GOOD_CODE, &st, REDIRECT).await.unwrap_err();
    assert!(e.message.contains("cannot be used"), "{}", e.message);
    assert!(g.bx.store().list().await.unwrap().is_empty());
    assert_eq!(g.files_named("fsa blobs"), 0, "the root folder made for it is removed");
}

#[tokio::test]
async fn e2e_0139_g2_006_a_code_google_refuses_or_no_refresh_token_saves_nothing() {
    let g = gx().await;
    let out =
        ops::create_backend(&g.bx.state, ADMIN, "d", "gdrive", &json!({}), &[]).await.unwrap();
    let st = crate::drive::harness_state_of(out["url"].as_str().unwrap());
    assert!(ops::finish_gdrive(&g.bx.state, None, "bad-code", &st, REDIRECT).await.is_err());
    g.google.g.lock().unwrap().no_refresh = true;
    let out =
        ops::create_backend(&g.bx.state, ADMIN, "d", "gdrive", &json!({}), &[]).await.unwrap();
    let st = crate::drive::harness_state_of(out["url"].as_str().unwrap());
    let e = ops::finish_gdrive(&g.bx.state, None, GOOD_CODE, &st, REDIRECT).await.unwrap_err();
    assert!(e.message.contains("refresh token"), "{}", e.message);
    assert!(g.bx.store().list().await.unwrap().is_empty());
}

#[tokio::test]
async fn e2e_0139_g2_007_drive_off_no_base_url_a_taken_name_and_a_non_admin_are_refused() {
    let off = Bx::new().await;
    let e =
        ops::create_backend(&off.state, ADMIN, "d", "gdrive", &json!({}), &[]).await.unwrap_err();
    assert!(
        e.message.contains("public_base_url") || e.message.contains("not enabled"),
        "{}",
        e.message
    );
    let g = gx().await;
    g.bx.make_local("taken", &[]).await;
    let e = ops::create_backend(&g.bx.state, ADMIN, "Taken", "gdrive", &json!({}), &[])
        .await
        .unwrap_err();
    assert_eq!(e.code, "ERR_NO_CLOBBER");
    let e =
        ops::create_backend(&g.bx.state, ANN, "x", "gdrive", &json!({}), &[]).await.unwrap_err();
    assert_eq!(e.code, "ERR_FORBIDDEN");
}

#[tokio::test]
async fn e2e_0139_g2_008_reconnecting_replaces_the_token_and_keeps_the_backend() {
    let g = gx().await;
    let v = g.connect("drive one", &["*"]).await;
    let id = v["id"].as_str().unwrap().to_string();
    g.bx.store()
        .update(&id, "drive one", &v["config"], &json!({"refresh_token": "stale-token"}), Some(KEY))
        .await
        .unwrap();
    let project =
        crate::tools::admin::create_own_project(&g.bx.state, ANN, "proj-d", Some("drive one"))
            .await;
    assert!(project.is_err(), "the stale token cannot make the project folder");
    let out = ops::reconnect_backend(&g.bx.state, ADMIN, "drive one").await.unwrap();
    let st = crate::drive::harness_state_of(out["url"].as_str().unwrap());
    let back = ops::finish_gdrive(&g.bx.state, None, GOOD_CODE, &st, REDIRECT).await.unwrap();
    assert_eq!(back["id"], v["id"]);
    assert_eq!(back["config"]["root_id"], v["config"]["root_id"]);
    crate::tools::admin::create_own_project(&g.bx.state, ANN, "proj-d", Some("drive one"))
        .await
        .unwrap();
}

#[tokio::test]
async fn e2e_0139_g3_001_a_revoked_token_says_to_connect_again_and_never_shows_the_token() {
    let g = gx().await;
    g.connect("drive one", &["*"]).await;
    g.google.g.lock().unwrap().revoked.insert(REFRESH.into());
    let e = crate::tools::admin::create_own_project(&g.bx.state, ANN, "proj-r", Some("drive one"))
        .await
        .unwrap_err();
    assert!(e.message.contains("connect Google Drive again"), "{}", e.message);
    assert!(!e.message.contains(REFRESH));
    assert!(g.bx.state.admin.get_project("proj-r").await.unwrap().is_none());
}

#[tokio::test]
async fn e2e_0139_g3_002_a_full_drive_says_so() {
    let g = gx().await;
    g.connect("drive one", &["*"]).await;
    crate::tools::admin::create_own_project(&g.bx.state, ANN, "proj-f", Some("drive one"))
        .await
        .unwrap();
    g.google.g.lock().unwrap().full = true;
    let client = g.bx.state.stores.client("proj-f").await.unwrap();
    let e = client.write_bytes_atomic("/f.txt", b"x").await.unwrap_err();
    assert!(e.message.contains("storage is full"), "{}", e.message);
}

#[tokio::test]
async fn e2e_0139_g3_003_a_project_on_drive_reads_and_writes_its_files_in_its_folder() {
    let g = gx().await;
    g.connect("drive one", &["*"]).await;
    crate::tools::admin::create_own_project(&g.bx.state, ANN, "proj-e", Some("drive one"))
        .await
        .unwrap();
    let client = g.bx.state.stores.client("proj-e").await.unwrap();
    client.write_bytes_atomic("/notes/a.txt", b"in drive").await.unwrap();
    assert_eq!(client.read_bytes("/notes/a.txt").await.unwrap(), b"in drive");
    let prefix = crate::config::BlobConfig::default().bucket_prefix;
    assert_eq!(g.files_named(&format!("{prefix}proj-e")), 1);
}

#[tokio::test]
async fn e2e_0139_g3_004_the_files_of_a_project_survive_a_restart_of_the_server_state() {
    let g = gx().await;
    g.connect("drive one", &["*"]).await;
    crate::tools::admin::create_own_project(&g.bx.state, ANN, "proj-s", Some("drive one"))
        .await
        .unwrap();
    g.bx.state
        .stores
        .client("proj-s")
        .await
        .unwrap()
        .write_bytes_atomic("/f.txt", b"persist")
        .await
        .unwrap();
    let fresh = crate::storage::StoreManager::new(
        g.bx.state.config.clone(),
        g.bx.state.stores.relational().clone(),
    );
    assert_eq!(
        fresh.client("proj-s").await.unwrap().read_bytes("/f.txt").await.unwrap(),
        b"persist"
    );
}

#[tokio::test]
async fn e2e_0139_g4_001_the_screen_offers_the_kind_starts_the_flow_and_lists_the_backend() {
    use axum::body::{Body, to_bytes};
    use axum::http::{Request, StatusCode, header};
    use tower::ServiceExt;
    let g = gx().await;
    let router = crate::storage_screen::router(g.bx.state.clone());
    let jwt = g.bx.jwt(ADMIN);
    let get = |uri: &str| {
        Request::builder()
            .uri(uri)
            .header(header::HOST, "localhost:5002")
            .header(header::COOKIE, format!("mcpfs_token={jwt}"))
            .body(Body::empty())
            .unwrap()
    };
    let html = String::from_utf8_lossy(
        &to_bytes(
            router.clone().oneshot(get("/app/storage")).await.unwrap().into_body(),
            usize::MAX,
        )
        .await
        .unwrap(),
    )
    .to_string();
    assert!(html.contains("value=\"gdrive\""));
    let m = "name=\"csrf_token\" value=\"";
    let token = html[html.find(m).unwrap() + m.len()..].split('"').next().unwrap().to_string();
    let body = format!("csrf_token={token}&name=viaform&kind=gdrive&access=*");
    let req = Request::builder()
        .method("POST")
        .uri("/app/storage/create")
        .header(header::HOST, "localhost:5002")
        .header(header::COOKIE, format!("mcpfs_token={jwt}"))
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(body))
        .unwrap();
    let resp = router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    let loc = resp.headers().get(header::LOCATION).unwrap().to_str().unwrap().to_string();
    assert!(loc.starts_with(&g.google.base), "{loc}");
    // Google returns to the same browser, with its session.
    let st = crate::drive::harness_state_of(&loc);
    let back = format!("/app/storage/gdrive/callback?code={GOOD_CODE}&state={st}");
    let resp = router.clone().oneshot(get(&back)).await.unwrap();
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    let html = String::from_utf8_lossy(
        &to_bytes(router.oneshot(get("/app/storage")).await.unwrap().into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .to_string();
    assert!(html.contains("<strong>viaform</strong>") && html.contains("Reconnect"));
}

#[tokio::test]
async fn e2e_0139_g4_002_a_backup_carries_the_backend_with_its_token_encrypted() {
    let g = gx().await;
    let v = g.connect("drive one", &["*"]).await;
    let store = g.bx.store();
    let secret = store.secrets(v["id"].as_str().unwrap(), Some(KEY)).await.unwrap();
    assert_eq!(secret["refresh_token"], REFRESH);
    let plan: Vec<String> = crate::backup::dump::plan().iter().map(|t| t.file()).collect();
    assert!(plan.contains(&"tables/admin.storage_backend.ndjson".to_string()));
}
