//! SPEC-0137 R4 and R5: the copy and its schedule.

use super::fake::{DOC, FOLDER};
use super::harness::{Dk, OWNER};
use super::service::{self, Claim};
use chrono::{Duration, Utc};

async fn seeded() -> Dk {
    let dk = Dk::new().await;
    dk.google.file("f-readme-001", "readme.txt", "root-folder-id", b"hello");
    dk.google.folder("d-sub-0001", "sub", "root-folder-id");
    dk.google.file("f-data-0001", "data.bin", "d-sub-0001", &[1, 2, 3]);
    dk.linked().await;
    dk
}

async fn sync(dk: &Dk) -> super::sync::Outcome {
    service::sync_now(&dk.state, "proj").await.unwrap()
}

#[tokio::test]
async fn e2e_0137_r4_001_a_first_sync_copies_files_and_subfolders() {
    let dk = seeded().await;
    let out = sync(&dk).await;
    assert_eq!(out.status, "ok", "{out:?}");
    assert_eq!(out.summary.added, 2);
    assert_eq!(dk.read("/drive/readme.txt").await.unwrap(), b"hello");
    assert_eq!(dk.read("/drive/sub/data.bin").await.unwrap(), vec![1, 2, 3]);
    let link = dk.store().link("proj").await.unwrap().unwrap();
    assert_eq!(link.last_status.as_deref(), Some("ok"));
    assert!(link.last_summary.unwrap().contains("\"added\":2"));
}

#[tokio::test]
async fn e2e_0137_r4_002_an_unchanged_file_is_not_downloaded_again() {
    let dk = seeded().await;
    sync(&dk).await;
    let before = dk.google.calls("download:");
    let out = sync(&dk).await;
    assert_eq!((out.summary.added, out.summary.updated, out.summary.unchanged), (0, 0, 2));
    assert_eq!(dk.google.calls("download:"), before);
}

#[tokio::test]
async fn e2e_0137_r4_003_a_changed_file_is_copied_again_alone() {
    let dk = seeded().await;
    sync(&dk).await;
    dk.google.change("f-readme-001", b"hello v2");
    let before = dk.google.calls("download:");
    let out = sync(&dk).await;
    assert_eq!((out.summary.updated, out.summary.unchanged), (1, 1));
    assert_eq!(dk.google.calls("download:"), before + 1);
    assert_eq!(dk.read("/drive/readme.txt").await.unwrap(), b"hello v2");
}

#[tokio::test]
async fn e2e_0137_r4_004_google_documents_are_exported_to_office_formats() {
    let dk = Dk::new().await;
    dk.google.native("g-doc-00001", "Plan", "root-folder-id", DOC);
    dk.google.native(
        "g-sheet-001",
        "Budget",
        "root-folder-id",
        "application/vnd.google-apps.spreadsheet",
    );
    dk.google.native(
        "g-slide-001",
        "Deck",
        "root-folder-id",
        "application/vnd.google-apps.presentation",
    );
    dk.linked().await;
    let out = sync(&dk).await;
    assert_eq!(out.summary.added, 3, "{out:?}");
    for (path, id) in
        [("Plan.docx", "g-doc-00001"), ("Budget.xlsx", "g-sheet-001"), ("Deck.pptx", "g-slide-001")]
    {
        let body = String::from_utf8(dk.read(&format!("/drive/{path}")).await.unwrap()).unwrap();
        assert!(body.starts_with(&format!("EXPORT {id}")), "{path}: {body}");
    }
    assert!(dk.google.calls("export:g-doc-00001:application/vnd.openxmlformats-officedocument.wordprocessingml.document") == 1);
}

#[tokio::test]
async fn e2e_0137_r4_005_a_google_form_is_skipped_and_counted() {
    let dk = seeded().await;
    dk.google.native("g-form-0001", "Survey", "root-folder-id", "application/vnd.google-apps.form");
    let out = sync(&dk).await;
    assert_eq!((out.summary.added, out.summary.skipped_unsupported), (2, 1));
    assert!(dk.read("/drive/Survey").await.is_none());
}

#[tokio::test]
async fn e2e_0137_r4_006_the_drive_trash_is_ignored() {
    let dk = seeded().await;
    dk.google.file("f-trash-0001", "old.txt", "root-folder-id", b"old");
    dk.google.trash("f-trash-0001");
    let out = sync(&dk).await;
    assert_eq!(out.summary.added, 2);
    assert!(dk.read("/drive/old.txt").await.is_none());
}

#[tokio::test]
async fn e2e_0137_r4_007_a_file_that_left_drive_stays_and_is_marked_absent() {
    let dk = seeded().await;
    sync(&dk).await;
    dk.google.remove("f-readme-001");
    let out = sync(&dk).await;
    assert_eq!(out.summary.absent, 1);
    assert_eq!(dk.read("/drive/readme.txt").await.unwrap(), b"hello", "never deleted");
    assert!(dk.store().files("proj").await.unwrap()["f-readme-001"].absent);
    assert_eq!(sync(&dk).await.summary.absent, 0, "counted once");
}

#[tokio::test]
async fn e2e_0137_r4_008_a_file_that_comes_back_is_present_again() {
    let dk = seeded().await;
    sync(&dk).await;
    dk.google.trash("f-readme-001");
    sync(&dk).await;
    assert!(dk.store().files("proj").await.unwrap()["f-readme-001"].absent);
    dk.google
        .g
        .lock()
        .unwrap()
        .files
        .iter_mut()
        .find(|f| f.id == "f-readme-001")
        .unwrap()
        .trashed = false;
    let out = sync(&dk).await;
    assert_eq!(out.summary.unchanged, 2);
    assert!(!dk.store().files("proj").await.unwrap()["f-readme-001"].absent);
}

#[tokio::test]
async fn e2e_0137_r4_009_a_file_above_the_limit_is_skipped_and_the_rest_goes_on() {
    let dk = Dk::with(|c| c.drive.max_file_mb = 1).await;
    dk.google.file("f-big-000001", "big.bin", "root-folder-id", &vec![7u8; 2 * 1024 * 1024]);
    dk.google.file("f-small-0001", "small.txt", "root-folder-id", b"ok");
    dk.linked().await;
    let out = sync(&dk).await;
    assert_eq!(
        (out.summary.added, out.summary.skipped_too_big, out.status.as_str()),
        (1, 1, "partial")
    );
    assert!(dk.read("/drive/big.bin").await.is_none());
    assert_eq!(dk.google.calls("download:f-big"), 0, "never downloaded");
}

#[tokio::test]
async fn e2e_0137_r4_010_hostile_names_cannot_leave_the_target_folder() {
    let dk = Dk::new().await;
    dk.google.file("f-evil-00001", "../../etc/passwd", "root-folder-id", b"x");
    dk.google.file("f-dots-00001", "..", "root-folder-id", b"y");
    dk.google.file("f-back-00001", "a\\b.txt", "root-folder-id", b"z");
    dk.linked().await;
    let out = sync(&dk).await;
    assert_eq!(out.summary.added, 3, "{out:?}");
    let files = dk.store().files("proj").await.unwrap();
    for c in files.values() {
        let name = c.path.strip_prefix("/drive/").unwrap_or_else(|| panic!("{}", c.path));
        assert!(!name.contains('/') && name != "..", "{}", c.path);
    }
}

#[tokio::test]
async fn e2e_0137_r4_011_two_files_with_one_name_are_both_kept() {
    let dk = Dk::new().await;
    dk.google.file("f-twin-a-001", "same.txt", "root-folder-id", b"first");
    dk.google.file("f-twin-b-001", "same.txt", "root-folder-id", b"second");
    dk.linked().await;
    let out = sync(&dk).await;
    assert_eq!(out.summary.added, 2);
    let mut got = vec![
        dk.read("/drive/same.txt").await.unwrap(),
        dk.read("/drive/same-f-twin-b.txt").await.unwrap(),
    ];
    got.sort();
    assert_eq!(got, vec![b"first".to_vec(), b"second".to_vec()]);
}

#[tokio::test]
async fn e2e_0137_r4_012_every_page_of_a_long_folder_is_read() {
    let dk = Dk::new().await;
    for i in 0..7 {
        dk.google.file(&format!("f-page-{i:05}"), &format!("n{i}.txt"), "root-folder-id", b"p");
    }
    dk.linked().await;
    assert_eq!(sync(&dk).await.summary.added, 7);
    assert!(dk.google.calls("list:root-folder-id") >= 4, "pages of two");
}

#[tokio::test]
async fn e2e_0137_r4_013_the_project_quota_stops_the_sync_and_keeps_what_was_copied() {
    let dk = Dk::new().await;
    dk.google.file("f-q1-0000001", "a.bin", "root-folder-id", &[1u8; 600]);
    dk.google.file("f-q2-0000001", "b.bin", "root-folder-id", &[2u8; 600]);
    dk.google.file("f-q3-0000001", "c.bin", "root-folder-id", &[3u8; 600]);
    dk.linked().await;
    dk.state.admin.set_quota("proj", Some(1000)).await.unwrap();
    let out = sync(&dk).await;
    assert_eq!(out.summary.stopped.as_deref(), Some("quota"), "{out:?}");
    assert_eq!(out.status, "partial");
    assert_eq!(out.summary.added, 1);
    assert!(dk.read("/drive/a.bin").await.is_some());
    assert!(dk.read("/drive/c.bin").await.is_none());
}

#[tokio::test]
async fn e2e_0137_r4_014_a_revoked_token_parks_the_link_and_copies_nothing() {
    let dk = seeded().await;
    dk.google.g.lock().unwrap().revoked.insert(super::fake::REFRESH.into());
    let out = sync(&dk).await;
    assert_eq!(out.status, "failed");
    let link = dk.store().link("proj").await.unwrap().unwrap();
    assert_eq!(link.state, "reconnect");
    assert!(link.last_error.unwrap().contains("connect Google Drive again"));
    assert!(dk.read("/drive/readme.txt").await.is_none());
}

#[tokio::test]
async fn e2e_0137_r4_015_a_deleted_folder_fails_clearly_and_touches_nothing() {
    let dk = seeded().await;
    sync(&dk).await;
    dk.google.remove("root-folder-id");
    let out = sync(&dk).await;
    assert_eq!(out.status, "failed");
    let link = dk.store().link("proj").await.unwrap().unwrap();
    assert_eq!(link.state, "error");
    assert!(link.last_error.unwrap().contains("folder was not found"));
    assert_eq!(dk.read("/drive/readme.txt").await.unwrap(), b"hello");
    assert!(
        !dk.store().files("proj").await.unwrap()["f-readme-001"].absent,
        "nothing is marked absent"
    );
}

#[tokio::test]
async fn e2e_0137_r4_016_a_rate_limit_is_retried() {
    let dk = seeded().await;
    {
        let mut g = dk.google.g.lock().unwrap();
        g.fail_next = 2;
        g.fail_status = 429;
    }
    let out = sync(&dk).await;
    assert_eq!(out.status, "ok", "{out:?}");
    assert_eq!(out.summary.added, 2);
}

#[tokio::test]
async fn e2e_0137_r4_017_google_down_is_a_recorded_failure_not_a_crash() {
    let dk = seeded().await;
    {
        let mut g = dk.google.g.lock().unwrap();
        g.fail_next = 1000;
        g.fail_status = 500;
    }
    let out = sync(&dk).await;
    assert_eq!(out.status, "failed");
    assert!(out.error.unwrap().contains("500"));
    let link = dk.store().link("proj").await.unwrap().unwrap();
    assert_eq!(link.state, "ok", "a transient failure does not park the link");
    assert!(dk.read("/drive/readme.txt").await.is_none());
}

#[tokio::test]
async fn e2e_0137_r4_018_a_second_sync_of_the_same_project_is_refused() {
    let dk = seeded().await;
    let _held = Claim::take(&dk.state, "proj").unwrap();
    let e = service::sync_now(&dk.state, "proj").await.unwrap_err();
    assert_eq!(e.code, "ERR_NO_CLOBBER");
    let e = service::start_sync(&dk.state, OWNER, "proj").await.unwrap_err();
    assert_eq!(e.code, "ERR_NO_CLOBBER");
}

#[tokio::test]
async fn e2e_0137_r4_019_a_local_change_is_overwritten_when_drive_changes() {
    let dk = seeded().await;
    sync(&dk).await;
    let client = dk.state.stores.client("proj").await.unwrap();
    client.write_bytes_atomic("/drive/readme.txt", b"edited here").await.unwrap();
    assert_eq!(sync(&dk).await.summary.unchanged, 2, "an untouched Drive file is not copied again");
    dk.google.change("f-readme-001", b"drive wins");
    sync(&dk).await;
    assert_eq!(dk.read("/drive/readme.txt").await.unwrap(), b"drive wins");
}

#[tokio::test]
async fn e2e_0137_r4_020_a_file_deleted_in_the_project_is_copied_back() {
    let dk = seeded().await;
    sync(&dk).await;
    let client = dk.state.stores.client("proj").await.unwrap();
    client.delete_file("/drive/readme.txt").await.unwrap();
    let out = sync(&dk).await;
    assert_eq!(dk.read("/drive/readme.txt").await.unwrap(), b"hello", "{out:?}");
}

#[tokio::test]
async fn e2e_0137_r4_021_a_folder_nested_too_deep_ends_the_walk_without_marking_absent() {
    let dk = Dk::new().await;
    let mut parent = "root-folder-id".to_string();
    for i in 0..13 {
        let id = format!("deep-folder-{i:03}");
        dk.google.folder(&id, &format!("d{i}"), &parent);
        parent = id;
    }
    dk.google.file("f-top-000001", "top.txt", "root-folder-id", b"t");
    dk.linked().await;
    let out = sync(&dk).await;
    assert_eq!(out.summary.stopped.as_deref(), Some("truncated"));
    assert_eq!(out.status, "partial");
    dk.google.remove("f-top-000001");
    assert_eq!(sync(&dk).await.summary.absent, 0, "a truncated walk proves nothing is gone");
}

#[tokio::test]
async fn e2e_0137_r5_001_a_manual_only_drive_never_syncs_alone() {
    let dk = seeded().await;
    assert_eq!(service::tick(&dk.state, Utc::now()).await.unwrap(), 0);
    assert!(dk.store().link("proj").await.unwrap().unwrap().last_at.is_none());
}

#[tokio::test]
async fn e2e_0137_r5_002_a_link_never_synced_is_due_at_once() {
    let dk = Dk::with(|c| c.drive.interval_hours = 6).await;
    dk.google.file("f-sched-0001", "s.txt", "root-folder-id", b"s");
    dk.linked().await;
    assert_eq!(service::tick(&dk.state, Utc::now()).await.unwrap(), 1);
    assert_eq!(dk.read("/drive/s.txt").await.unwrap(), b"s");
}

#[tokio::test]
async fn e2e_0137_r5_003_the_interval_counts_from_the_last_attempt() {
    let dk = Dk::with(|c| c.drive.interval_hours = 6).await;
    dk.linked().await;
    let t0 = Utc::now();
    assert_eq!(service::tick(&dk.state, t0).await.unwrap(), 1);
    assert_eq!(service::tick(&dk.state, t0 + Duration::hours(5)).await.unwrap(), 0);
    assert_eq!(service::tick(&dk.state, t0 + Duration::hours(7)).await.unwrap(), 1);
}

#[tokio::test]
async fn e2e_0137_r5_004_a_long_stop_is_caught_up_once() {
    let dk = Dk::with(|c| c.drive.interval_hours = 1).await;
    dk.linked().await;
    let t0 = Utc::now();
    service::tick(&dk.state, t0).await.unwrap();
    assert_eq!(service::tick(&dk.state, t0 + Duration::days(10)).await.unwrap(), 1);
    // The attempt is stamped with the real clock: a tick right after finds nothing due.
    assert_eq!(service::tick(&dk.state, Utc::now()).await.unwrap(), 0);
}

#[tokio::test]
async fn e2e_0137_r5_005_a_parked_link_is_not_tried_again_and_a_disabled_drive_does_nothing() {
    let dk = Dk::with(|c| c.drive.interval_hours = 1).await;
    dk.linked().await;
    dk.google.g.lock().unwrap().revoked.insert(super::fake::REFRESH.into());
    let t0 = Utc::now() + Duration::hours(2);
    assert_eq!(service::tick(&dk.state, t0).await.unwrap(), 1);
    let tokens = dk.google.calls("token:refresh_token");
    assert_eq!(service::tick(&dk.state, t0 + Duration::hours(5)).await.unwrap(), 0);
    assert_eq!(dk.google.calls("token:refresh_token"), tokens, "no new attempt");
    let off = Dk::with(|c| {
        c.drive.enabled = false;
        c.drive.interval_hours = 1;
    })
    .await;
    assert_eq!(service::tick(&off.state, Utc::now()).await.unwrap(), 0);
    let _ = FOLDER;
}
