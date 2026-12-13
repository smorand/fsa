//! SPEC-0137 R3: link a Drive folder to a project.

use super::google::folder_id;
use super::harness::{Dk, OWNER};
use super::service;

#[tokio::test]
async fn e2e_0137_r3_001_a_folder_url_is_linked_after_it_is_read() {
    let dk = Dk::new().await;
    dk.connect(OWNER).await;
    let url = "https://drive.google.com/drive/folders/root-folder-id?usp=sharing";
    let l = service::link(&dk.state, OWNER, "proj", url, "").await.unwrap();
    assert_eq!(
        (l.folder_name.as_str(), l.target_dir.as_str(), l.state.as_str()),
        ("Shared", "/drive", "ok")
    );
    assert_eq!(dk.store().link("proj").await.unwrap().unwrap().folder_id, "root-folder-id");
    assert!(dk.google.calls("meta:root-folder-id") >= 1, "the folder was checked");
}

#[tokio::test]
async fn e2e_0137_r3_002_a_bare_identifier_and_a_custom_target_are_accepted() {
    let dk = Dk::new().await;
    dk.connect(OWNER).await;
    let l = service::link(&dk.state, OWNER, "proj", "root-folder-id", "/in/drive/../from-drive/")
        .await
        .unwrap();
    assert_eq!(l.target_dir, "/in/from-drive");
}

#[test]
fn e2e_0137_r3_003_other_urls_and_garbage_are_refused() {
    for bad in [
        "",
        "short",
        "https://example.com/drive/folders/abcdefghijklmnop",
        "http://drive.google.com/drive/folders/abcdefghijklmnop",
        "https://drive.google.com/file/d/abcdefghijklmnop/view",
        "../../etc/passwd",
        "abc def ghi jkl",
    ] {
        assert_eq!(folder_id(bad), None, "{bad}");
    }
    assert_eq!(
        folder_id("https://drive.google.com/drive/u/0/folders/ABCdef_123-xyz").as_deref(),
        Some("ABCdef_123-xyz")
    );
    assert_eq!(
        folder_id("https://drive.google.com/open?id=ABCdef_123-xyz").as_deref(),
        Some("ABCdef_123-xyz")
    );
}

#[tokio::test]
async fn e2e_0137_r3_004_a_missing_or_unreadable_folder_saves_nothing() {
    let dk = Dk::new().await;
    dk.connect(OWNER).await;
    let e = service::link(&dk.state, OWNER, "proj", "does-not-exist-1", "").await.unwrap_err();
    assert_eq!(e.code, "ERR_NOT_FOUND");
    assert!(dk.store().link("proj").await.unwrap().is_none());
}

#[tokio::test]
async fn e2e_0137_r3_005_a_file_is_not_a_folder() {
    let dk = Dk::new().await;
    dk.google.file("a-plain-file-1", "x.bin", "root-folder-id", b"x");
    dk.connect(OWNER).await;
    let e = service::link(&dk.state, OWNER, "proj", "a-plain-file-1", "").await.unwrap_err();
    assert!(e.message.contains("not a folder"), "{}", e.message);
    assert!(dk.store().link("proj").await.unwrap().is_none());
}

#[tokio::test]
async fn e2e_0137_r3_006_only_an_owner_with_a_connected_account_can_link() {
    let dk = Dk::new().await;
    let no_account =
        service::link(&dk.state, OWNER, "proj", "root-folder-id", "").await.unwrap_err();
    assert!(no_account.message.contains("connect"), "{}", no_account.message);
    dk.connect("bob@example.com").await;
    for who in ["bob@example.com", "admin@example.com"] {
        let e = service::link(&dk.state, who, "proj", "root-folder-id", "").await.unwrap_err();
        assert_eq!(e.code, "ERR_FORBIDDEN", "{who}: {}", e.message);
    }
    assert!(dk.store().link("proj").await.unwrap().is_none());
}

#[tokio::test]
async fn e2e_0137_r3_007_the_root_is_refused_and_two_projects_may_share_a_folder() {
    let dk = Dk::new().await;
    dk.connect(OWNER).await;
    dk.connect("bob@example.com").await;
    let root = service::link(&dk.state, OWNER, "proj", "root-folder-id", "/").await.unwrap_err();
    assert_eq!(root.code, "ERR_INVALID_ARGUMENT");
    service::link(&dk.state, OWNER, "proj", "root-folder-id", "").await.unwrap();
    service::link(&dk.state, "bob@example.com", "other", "root-folder-id", "").await.unwrap();
    assert_eq!(dk.store().links().await.unwrap().len(), 2);
    assert!(service::unlink(&dk.state, OWNER, "proj").await.unwrap());
    assert_eq!(dk.store().links().await.unwrap().len(), 1);
    let e = service::unlink(&dk.state, "bob@example.com", "proj").await.unwrap_err();
    assert_eq!(e.code, "ERR_FORBIDDEN");
}
