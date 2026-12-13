//! SPEC-0136 R3: the blobs of a backup and their retention.

use super::e2e::{BUCKET, Bk, at};
use super::service;
use crate::storage::volume::VolumeClient;
use std::sync::Arc;

async fn client(bk: &Bk) -> Arc<VolumeClient> {
    bk.state.stores.client("proj").await.unwrap()
}

fn object(data: &[u8]) -> String {
    format!("fsa/blobs/proj/{}", VolumeClient::sha256_hex(data))
}

fn blobs(bk: &Bk) -> Vec<String> {
    bk.s3.keys(BUCKET).into_iter().filter(|k| k.starts_with("fsa/blobs/")).collect()
}

async fn backup(bk: &Bk, day: u32) -> service::Run {
    service::run_now(&bk.state, "manual", at(day, 0)).await.unwrap()
}

#[tokio::test]
async fn e2e_0136_r3_001_every_blob_is_copied_before_the_snapshot() {
    let bk = Bk::new().await;
    let git = format!("git:{}", "ab".repeat(20));
    let store = client(&bk).await.blob.clone();
    store.put(&git, b"object").await.unwrap();
    store.put("export:token", b"zip").await.unwrap();
    assert!(bk.state.admin.soft_delete_project("proj").await.unwrap());
    let run = backup(&bk, 1).await;
    assert_eq!((run.state.as_str(), run.files_sent), ("success", 2), "{run:?}");
    let expected = vec![object(b"hello"), format!("fsa/blobs/proj/{git}")];
    assert_eq!(blobs(&bk), expected);
    assert_eq!(bk.s3.get(BUCKET, &object(b"hello")).unwrap(), b"hello");
    let puts = bk.s3.objects.puts.lock().unwrap().clone();
    assert!(puts.last().unwrap().contains("/snapshots/"), "{puts:?}");
    let listed = bk.open(&bk.snapshots()[0]).manifest.blobs;
    assert_eq!(listed["proj"], vec![VolumeClient::sha256_hex(b"hello"), git]);
}

#[tokio::test]
async fn e2e_0136_r3_002_an_object_already_there_is_not_sent_again() {
    let bk = Bk::new().await;
    assert_eq!(backup(&bk, 1).await.files_sent, 1);
    assert_eq!(backup(&bk, 2).await.files_sent, 0);
    client(&bk).await.write_text_atomic("/b.txt", "world").await.unwrap();
    assert_eq!(backup(&bk, 3).await.files_sent, 1);
    let puts = bk.s3.objects.puts.lock().unwrap();
    assert_eq!(puts.iter().filter(|p| p.contains("/blobs/")).count(), 2, "{puts:?}");
}

#[tokio::test]
async fn e2e_0136_r3_003_an_unreadable_blob_fails_the_backup() {
    let bk = Bk::with(|c| c.backup.keep = 1).await;
    let old = "fsa/snapshots/fsa-20200101T000000Z-0123abcd.tar.gz";
    bk.s3.insert(BUCKET, old, b"old");
    let store = client(&bk).await.blob.clone();
    store.delete(&VolumeClient::sha256_hex(b"hello")).await.unwrap();
    let run = backup(&bk, 1).await;
    assert_eq!(run.state, "failed");
    assert!(run.error.unwrap().contains("proj"));
    assert_eq!(bk.snapshots(), vec![old.to_string()]);
}

#[tokio::test]
async fn e2e_0136_r3_004_without_files_no_blob_is_copied() {
    let bk = Bk::with(|c| c.backup.include_files = false).await;
    let run = backup(&bk, 1).await;
    assert_eq!((run.state.as_str(), run.files_sent), ("success", 0));
    assert!(blobs(&bk).is_empty());
    assert!(bk.open(&bk.snapshots()[0]).manifest.blobs.is_empty());
}

#[tokio::test]
async fn e2e_0136_r3_005_a_blob_stays_while_a_retained_snapshot_lists_it() {
    let bk = Bk::with(|c| c.backup.keep = 2).await;
    let foreign = "fsa/blobs/proj/readme.txt";
    bk.s3.insert(BUCKET, foreign, b"mine");
    let volume = client(&bk).await;
    volume.write_text_atomic("/b.txt", "world").await.unwrap();
    backup(&bk, 1).await;
    volume.write_text_atomic("/b.txt", "hello").await.unwrap();
    // The first snapshot is retained and still lists "world".
    backup(&bk, 2).await;
    assert!(blobs(&bk).contains(&object(b"world")));
    let run = backup(&bk, 3).await;
    assert_eq!(run.error, None, "{run:?}");
    let mut expected = vec![object(b"hello"), foreign.to_string()];
    expected.sort();
    assert_eq!(blobs(&bk), expected);
}

#[tokio::test]
async fn e2e_0136_r3_006_an_unreadable_retained_snapshot_stops_every_removal() {
    let bk = Bk::with(|c| c.backup.keep = 2).await;
    let orphan = object(b"nobody lists this");
    bk.s3.insert(BUCKET, &orphan, b"nobody lists this");
    bk.s3.insert(BUCKET, "fsa/snapshots/fsa-20990101T000000Z-0123abcd.tar.gz", b"broken");
    let run = backup(&bk, 1).await;
    assert_eq!(run.state, "success");
    assert!(run.error.unwrap().starts_with("retention:"));
    assert!(blobs(&bk).contains(&orphan));
}
