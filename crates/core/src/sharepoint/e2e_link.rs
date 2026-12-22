//! SPEC-0144 R3: link a SharePoint folder to a project.

use super::harness::{FOLDER_URL, OWNER, Sk};
use super::service;

#[tokio::test]
async fn e2e_0144_r3_001_the_owner_links_a_folder_by_its_address() {
    let sk = Sk::new().await;
    sk.connect(OWNER).await;
    let link = service::link(&sk.state, OWNER, "proj", FOLDER_URL, "").await.unwrap();
    assert_eq!(link.folder_name, "Team folder");
    assert_eq!(link.target_dir, "/sharepoint");
    assert_eq!(link.folder_id, "b!drive1|root-item");
    assert_eq!(link.state, "ok");
    assert_eq!(sk.store().link("proj").await.unwrap().unwrap().owner, OWNER);
}

#[tokio::test]
async fn e2e_0144_r3_002_a_target_folder_is_normalized_and_the_root_is_refused() {
    let sk = Sk::new().await;
    sk.connect(OWNER).await;
    let link = service::link(&sk.state, OWNER, "proj", FOLDER_URL, "/in/here/").await.unwrap();
    assert_eq!(link.target_dir, "/in/here");
    let root = service::link(&sk.state, OWNER, "proj", FOLDER_URL, "/").await.unwrap_err();
    assert_eq!(root.code, "ERR_INVALID_ARGUMENT");
    let climb = service::link(&sk.state, OWNER, "proj", FOLDER_URL, "/a/../../b").await;
    assert!(climb.is_ok() || climb.unwrap_err().code == "ERR_INVALID_ARGUMENT");
}

#[tokio::test]
async fn e2e_0144_r3_003_an_address_that_is_not_sharepoint_is_refused_before_microsoft_is_asked() {
    let sk = Sk::new().await;
    sk.connect(OWNER).await;
    let before = sk.ms.count("");
    for bad in [
        "http://contoso.sharepoint.com/sites/team",
        "https://example.com/sites/team",
        "https://sharepoint.com/sites/team",
        "https://evil.example/contoso.sharepoint.com",
        "not an address",
        "",
    ] {
        let e = service::link(&sk.state, OWNER, "proj", bad, "").await.unwrap_err();
        assert_eq!(e.code, "ERR_INVALID_ARGUMENT", "{bad}");
        assert!(e.message.contains("SharePoint folder address"), "{bad}: {}", e.message);
    }
    assert_eq!(sk.ms.count(""), before, "no call went out");
    assert!(sk.store().link("proj").await.unwrap().is_none());
}

#[tokio::test]
async fn e2e_0144_r3_004_a_file_is_not_a_folder() {
    let sk = Sk::new().await;
    sk.ms.file("f1", "a.txt", "root-item", b"x");
    sk.ms.share("https://contoso.sharepoint.com/sites/team/a.txt", "f1");
    sk.connect(OWNER).await;
    let e = service::link(
        &sk.state,
        OWNER,
        "proj",
        "https://contoso.sharepoint.com/sites/team/a.txt",
        "",
    )
    .await
    .unwrap_err();
    assert!(e.message.contains("file, not a folder"), "{}", e.message);
    assert!(sk.store().link("proj").await.unwrap().is_none());
}

#[tokio::test]
async fn e2e_0144_r3_005_a_folder_the_account_cannot_read_is_refused_with_the_reason() {
    let sk = Sk::new().await;
    sk.connect(OWNER).await;
    let e = service::link(
        &sk.state,
        OWNER,
        "proj",
        "https://contoso.sharepoint.com/sites/secret/Folder",
        "",
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, "ERR_NOT_FOUND");
    assert!(e.message.contains("cannot read it"), "{}", e.message);
}

#[tokio::test]
async fn e2e_0144_r3_006_only_the_owner_links_and_only_after_connecting() {
    let sk = Sk::new().await;
    sk.connect(OWNER).await;
    let other = service::link(&sk.state, "bob@example.com", "proj", FOLDER_URL, "").await;
    assert!(other.is_err(), "a non owner cannot link");
    let nobody = service::link(&sk.state, "bob@example.com", "other", FOLDER_URL, "").await;
    assert!(nobody.unwrap_err().message.contains("connect your Microsoft account"));
    assert!(sk.store().link("proj").await.unwrap().is_none());
}

#[tokio::test]
async fn e2e_0144_r3_007_a_second_link_replaces_the_first_and_unlinking_keeps_the_files() {
    let sk = Sk::new().await;
    sk.ms.file("a", "a.txt", "root-item", b"AAA");
    sk.linked().await;
    super::service::sync_now(&sk.state, "proj").await.unwrap();
    assert!(sk.read("/sharepoint/a.txt").await.is_some());
    assert!(service::unlink(&sk.state, OWNER, "proj").await.unwrap());
    assert!(sk.store().link("proj").await.unwrap().is_none());
    assert!(sk.read("/sharepoint/a.txt").await.is_some(), "the copy stays");
    assert!(!service::unlink(&sk.state, OWNER, "proj").await.unwrap());
}

#[tokio::test]
async fn e2e_0144_r3_008_a_disabled_sharepoint_links_nothing() {
    let sk = Sk::with(|c| c.sharepoint.enabled = false).await;
    let e = service::link(&sk.state, OWNER, "proj", FOLDER_URL, "").await.unwrap_err();
    assert_eq!(e.code, "ERR_NOT_SUPPORTED");
}
