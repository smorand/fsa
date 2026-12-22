//! SPEC-0144 R4: one sync copies what is new or changed, marks what left, never deletes.

use super::fake::REFRESH;
use super::harness::Sk;
use super::service;
use crate::drive::sync::Outcome;

async fn sync(sk: &Sk) -> Outcome {
    service::sync_now(&sk.state, "proj").await.unwrap()
}

/// A linked project over a folder with two files and a sub folder.
async fn seeded() -> Sk {
    let sk = Sk::new().await;
    sk.ms.file("f1", "readme.txt", "root-item", b"hello");
    sk.ms.folder("d1", "docs", "root-item");
    sk.ms.file("f2", "guide.md", "d1", b"# guide");
    sk.linked().await;
    sk
}

#[tokio::test]
async fn e2e_0144_r4_001_a_first_sync_copies_the_tree_and_says_how_many() {
    let sk = seeded().await;
    let out = sync(&sk).await;
    assert_eq!(out.status, "ok", "{out:?}");
    assert_eq!((out.summary.added, out.summary.updated, out.summary.unchanged), (2, 0, 0));
    assert_eq!(sk.read("/sharepoint/readme.txt").await.unwrap(), b"hello");
    assert_eq!(sk.read("/sharepoint/docs/guide.md").await.unwrap(), b"# guide");
    let link = sk.store().link("proj").await.unwrap().unwrap();
    assert_eq!((link.last_status.as_deref(), link.state.as_str()), (Some("ok"), "ok"));
    assert!(link.last_at.is_some() && link.last_error.is_none());
}

#[tokio::test]
async fn e2e_0144_r4_002_a_second_sync_copies_nothing_and_downloads_nothing() {
    let sk = seeded().await;
    sync(&sk).await;
    let downloads = sk.ms.count("download:");
    let out = sync(&sk).await;
    assert_eq!((out.summary.added, out.summary.updated, out.summary.unchanged), (0, 0, 2));
    assert_eq!(sk.ms.count("download:"), downloads, "an unchanged file is not fetched again");
}

#[tokio::test]
async fn e2e_0144_r4_003_a_changed_file_replaces_its_copy() {
    let sk = seeded().await;
    sync(&sk).await;
    sk.ms.set_content("f1", b"hello again");
    let out = sync(&sk).await;
    assert_eq!((out.summary.added, out.summary.updated, out.summary.unchanged), (0, 1, 1));
    assert_eq!(sk.read("/sharepoint/readme.txt").await.unwrap(), b"hello again");
}

#[tokio::test]
async fn e2e_0144_r4_004_a_file_that_left_is_marked_gone_and_never_deleted() {
    let sk = seeded().await;
    sync(&sk).await;
    sk.ms.remove("f1");
    let out = sync(&sk).await;
    assert_eq!(out.summary.absent, 1);
    assert_eq!(sk.read("/sharepoint/readme.txt").await.unwrap(), b"hello", "the copy stays");
    let again = sync(&sk).await;
    assert_eq!(again.summary.absent, 0, "counted once");
}

#[tokio::test]
async fn e2e_0144_r4_005_every_page_of_a_long_folder_is_followed() {
    let sk = Sk::new().await;
    for i in 0..5 {
        sk.ms.file(&format!("p{i}"), &format!("f{i}.txt"), "root-item", format!("c{i}").as_bytes());
    }
    sk.ms.m.lock().unwrap().page_size = 2;
    sk.linked().await;
    let out = sync(&sk).await;
    assert_eq!(out.summary.added, 5, "{out:?}");
    assert!(sk.ms.count("children:root-item") >= 3, "three pages at least");
}

#[tokio::test]
async fn e2e_0144_r4_006_a_next_page_on_another_host_is_never_followed_with_the_token() {
    let sk = Sk::new().await;
    for i in 0..3 {
        sk.ms.file(&format!("p{i}"), &format!("f{i}.txt"), "root-item", b"x");
    }
    {
        let mut m = sk.ms.m.lock().unwrap();
        m.page_size = 1;
        m.evil_next = true;
    }
    sk.linked().await;
    let out = sync(&sk).await;
    assert_eq!(out.status, "failed", "{out:?}");
    assert!(out.error.unwrap().contains("next page"), "said clearly");
    assert_eq!(
        sk.store().link("proj").await.unwrap().unwrap().state,
        "ok",
        "not blamed on the link"
    );
}

#[tokio::test]
async fn e2e_0144_r4_007_the_download_address_never_sees_the_token() {
    let sk = seeded().await;
    sync(&sk).await;
    let m = sk.ms.m.lock().unwrap();
    assert!(m.calls.iter().any(|c| c.starts_with("predownload:")), "the redirect was followed");
    assert!(!m.token_sent_to_download, "the pre authorized address got an Authorization header");
}

#[tokio::test]
async fn e2e_0144_r4_008_a_file_above_the_limit_is_skipped_and_counted() {
    let sk = Sk::with(|c| c.sharepoint.max_file_mb = 1).await;
    sk.ms.file("big", "big.bin", "root-item", &vec![7u8; 2 * 1024 * 1024]);
    sk.ms.file("small", "small.txt", "root-item", b"ok");
    sk.linked().await;
    let out = sync(&sk).await;
    assert_eq!((out.summary.skipped_too_big, out.summary.added), (1, 1), "{out:?}");
    assert!(sk.read("/sharepoint/big.bin").await.is_none());
    assert_eq!(out.status, "partial");
}

#[tokio::test]
async fn e2e_0144_r4_009_the_project_quota_stops_the_sync_and_keeps_what_was_copied() {
    let sk = Sk::new().await;
    sk.ms.file("q1", "a.bin", "root-item", &[1u8; 600]);
    sk.ms.file("q2", "b.bin", "root-item", &[2u8; 600]);
    sk.ms.file("q3", "c.bin", "root-item", &[3u8; 600]);
    sk.linked().await;
    sk.state.admin.set_quota("proj", Some(1000)).await.unwrap();
    let out = sync(&sk).await;
    assert_eq!(out.summary.stopped.as_deref(), Some("quota"), "{out:?}");
    assert_eq!((out.status.as_str(), out.summary.added), ("partial", 1));
    assert!(sk.read("/sharepoint/a.bin").await.is_some());
    assert!(sk.read("/sharepoint/c.bin").await.is_none());
}

#[tokio::test]
async fn e2e_0144_r4_010_a_revoked_token_parks_the_link_and_copies_nothing() {
    let sk = seeded().await;
    sk.ms.m.lock().unwrap().revoked.insert(REFRESH.into());
    let out = sync(&sk).await;
    assert_eq!(out.status, "failed");
    let link = sk.store().link("proj").await.unwrap().unwrap();
    assert_eq!(link.state, "reconnect");
    assert!(link.last_error.unwrap().contains("connect SharePoint again"));
    assert!(sk.read("/sharepoint/readme.txt").await.is_none());
}

#[tokio::test]
async fn e2e_0144_r4_011_a_microsoft_that_is_down_is_a_recorded_failure_not_a_blame() {
    let sk = seeded().await;
    {
        let mut m = sk.ms.m.lock().unwrap();
        m.fail_next = 9;
        m.fail_status = 503;
    }
    let out = sync(&sk).await;
    assert_eq!(out.status, "failed");
    let link = sk.store().link("proj").await.unwrap().unwrap();
    assert_eq!(link.state, "ok", "the link is not marked broken");
    assert!(link.last_error.unwrap().contains("503"));
    sk.ms.m.lock().unwrap().fail_next = 0;
    assert_eq!(sync(&sk).await.status, "ok", "the next try works");
}

#[tokio::test]
async fn e2e_0144_r4_012_a_deleted_folder_fails_clearly_and_touches_nothing() {
    let sk = seeded().await;
    sync(&sk).await;
    sk.ms.remove("root-item");
    let out = sync(&sk).await;
    assert_eq!(out.status, "failed");
    assert_eq!(sk.store().link("proj").await.unwrap().unwrap().state, "error");
    assert!(sk.read("/sharepoint/readme.txt").await.is_some());
}

#[tokio::test]
async fn e2e_0144_r4_013_a_sync_already_running_refuses_a_second_one() {
    let sk = seeded().await;
    let _claim = service::Claim::take(&sk.state, "proj").unwrap();
    assert!(service::is_busy(&sk.state, "proj"));
    let e = service::sync_now(&sk.state, "proj").await.unwrap_err();
    assert_eq!(e.code, "ERR_NO_CLOBBER");
}

#[tokio::test]
async fn e2e_0144_r4_014_names_that_could_leave_their_folder_are_made_harmless() {
    let sk = Sk::new().await;
    sk.ms.file("n1", "..", "root-item", b"dots");
    sk.ms.file("n2", "a\\b.txt", "root-item", b"slash");
    sk.linked().await;
    let out = sync(&sk).await;
    assert_eq!(out.summary.added, 2, "{out:?}");
    assert!(
        sk.read("/sharepoint/unnamed_").await.is_some()
            || sk.read("/sharepoint/..").await.is_none()
    );
    assert_eq!(sk.read("/sharepoint/a_b.txt").await.unwrap(), b"slash");
}

#[tokio::test]
async fn e2e_0144_r4_015_the_secret_and_the_token_are_in_no_summary_or_error() {
    let sk = seeded().await;
    sk.ms.m.lock().unwrap().revoked.insert(REFRESH.into());
    let out = sync(&sk).await;
    let link = sk.store().link("proj").await.unwrap().unwrap();
    let all = format!("{out:?} {:?} {:?}", link.last_error, link.last_summary);
    for secret in [REFRESH, super::fake::CLIENT_SECRET, "at-first"] {
        assert!(!all.contains(secret), "{secret} leaked");
    }
}
