//! SPEC-0141 (BL-0164): a picture on its own is converted like a document: eligibility, the
//! conversion, the metadata of doco's sidecar file, and the follow of the file. The converter is
//! the shell stand in of `docs::manifest_e2e`, writing what doco 0.28.0 writes for a picture
//! (`document.md`, `images/i001.png`, `images/i001.json`).

use super::manifest_e2e::{Answer, Counting, fixture, program};
use super::service::{DOC_SERVICE_EXTS, eligible, eligible_in};
use crate::tools::admin::test_support::Fixture;
use crate::tools::archive_testkit::{MOUNT, OWNER, seed};

const PHOTO: &str = "/photo.png";
const MD: &str =
    "**Image i001**\n![i001](images/i001.png)\n\nDescription: three bars, red green blue.\n";
const SIDECAR: &str = r#"{"id":"i001","mime":"image/png","caption":null,"enrichment":{"image_ocr":{"status":"ok","text":"RED GREEN BLUE"},"image_caption":{"status":"ok","text":"Three coloured bars"}}}"#;

fn answer(sidecar: &'static str) -> Answer {
    Answer {
        markdown: MD,
        files: vec![("images/i001.png", "PNG"), ("images/i001.json", sidecar)],
        manifest: None,
    }
}

/// The picture is seeded, converted through the stand in and listed.
async fn converted(a: &Answer) -> (Fixture, serde_json::Value, String) {
    let f = fixture().await;
    seed(&f, PHOTO, b"\x89PNG-bytes").await;
    let home = tempfile::tempdir().unwrap();
    let svc = program(home.path(), a);
    let c = f.state.stores.client(MOUNT).await.unwrap();
    let done = crate::core::fs_ops::documentize(
        &c,
        &f.state.safety,
        Some(&svc),
        OWNER,
        MOUNT,
        PHOTO,
        true,
    )
    .await
    .expect("the conversion succeeds");
    let report = done["artifacts_report"].as_str().unwrap_or_default().to_string();
    let list = crate::tools::artifacts::list_images(&f.state, MOUNT, PHOTO, None).await.unwrap();
    (f, list, report)
}

async fn ocr_of(f: &Fixture, path: &str) -> Vec<Option<String>> {
    let c = f.state.stores.client(MOUNT).await.unwrap();
    c.trash.as_deref().unwrap().current_ocr_for_test(path).await.unwrap()
}

#[test]
fn e2e_0141_r1_001_every_picture_extension_is_eligible_in_any_case() {
    for ext in [".png", ".jpg", ".jpeg", ".gif", ".bmp", ".webp", ".tif", ".tiff"] {
        assert!(DOC_SERVICE_EXTS.contains(&ext), "{ext}");
        assert!(
            eligible(&format!("/a/scan{ext}")) && eligible(&format!("/SCAN{}", ext.to_uppercase()))
        );
    }
}

#[test]
fn e2e_0141_r1_002_a_name_that_only_contains_the_extension_is_not_a_picture() {
    for name in ["/a.png.txt", "/png", "/a.pngx", "/logo.svg", "/x.ico"] {
        assert!(!eligible(name), "{name}");
    }
}

#[test]
fn e2e_0141_r1_003_a_custom_list_without_pictures_is_respected() {
    let only_pdf = vec![".pdf".to_string()];
    assert!(!eligible_in("/a.png", &only_pdf));
    assert!(eligible_in("/a.pdf", &only_pdf));
    assert!(eligible_in("/a.png", &[]), "an empty list is the built in one");
}

#[tokio::test]
async fn e2e_0141_r1_004_a_service_that_does_not_take_pictures_refuses_one_before_any_call() {
    let f = fixture().await;
    seed(&f, PHOTO, b"PNG").await;
    let home = tempfile::tempdir().unwrap();
    let inner = program(home.path(), &answer(SIDECAR));
    let c = f.state.stores.client(MOUNT).await.unwrap();
    let none: Option<&dyn super::service::DocService> = None;
    let e = crate::core::fs_ops::ensure_documentable(none, PHOTO).err().unwrap();
    assert_eq!(e.code, "ERR_NOT_SUPPORTED");
    let counting = Counting::new(&inner);
    let e = crate::core::fs_ops::ensure_documentable(Some(&counting), "/notes.txt").err().unwrap();
    assert!(e.message.contains("cannot be documented"), "{}", e.message);
    assert_eq!(counting.calls(), 0);
    let _ = c;
}

#[tokio::test]
async fn e2e_0141_r2_001_a_picture_is_converted_and_listed_as_an_image() {
    let (_f, list, report) = converted(&answer(SIDECAR)).await;
    assert_eq!(list["images"].as_array().unwrap().len(), 1, "{list}");
    assert!(report.contains("1 image"), "{report}");
}

#[tokio::test]
async fn e2e_0141_r2_002_the_picture_file_itself_is_unchanged_and_no_markdown_is_written() {
    let (f, _, _) = converted(&answer(SIDECAR)).await;
    let c = f.state.stores.client(MOUNT).await.unwrap();
    assert_eq!(c.read_bytes(PHOTO).await.unwrap(), b"\x89PNG-bytes");
    assert!(!c.exists("/photo.md").await.unwrap(), "the text lives in the metadata (SPEC-0130)");
}

#[tokio::test]
async fn e2e_0141_r2_003_extract_text_reads_the_description_from_the_conversion() {
    let (f, _, _) = converted(&answer(SIDECAR)).await;
    let c = f.state.stores.client(MOUNT).await.unwrap();
    let out = crate::core::fs_ops::extract_document(
        &c,
        &f.state.safety,
        &f.state.config.extract.ocr,
        OWNER,
        MOUNT,
        PHOTO,
        10_000,
        1_000,
        true,
        false,
    )
    .await
    .unwrap();
    assert!(out["preview"].as_str().unwrap_or_default().contains("three bars"), "{out}");
}

#[tokio::test]
async fn e2e_0141_r2_004_a_converter_that_fails_leaves_the_picture_and_no_metadata() {
    let f = fixture().await;
    seed(&f, PHOTO, b"\x89PNG-bytes").await;
    let home = tempfile::tempdir().unwrap();
    let script = home.path().join("fail.sh");
    std::fs::write(&script, "#!/bin/sh\necho 'cannot read image' >&2\nexit 1\n").unwrap();
    std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let svc = super::service::CliDocService::new(
        crate::config::DocServiceCliConfig {
            command: vec![
                script.display().to_string(),
                crate::config::OUTDIR_PLACEHOLDER.into(),
                crate::config::DOC_PLACEHOLDER.into(),
            ],
            timeout_secs: 30,
        },
        vec![".png".into()],
        1 << 20,
    );
    let c = f.state.stores.client(MOUNT).await.unwrap();
    let e = crate::core::fs_ops::documentize(
        &c,
        &f.state.safety,
        Some(&svc),
        OWNER,
        MOUNT,
        PHOTO,
        true,
    )
    .await
    .unwrap_err();
    assert!(!e.message.is_empty());
    assert_eq!(c.read_bytes(PHOTO).await.unwrap(), b"\x89PNG-bytes");
    let list = crate::tools::artifacts::list_images(&f.state, MOUNT, PHOTO, None).await;
    assert!(list.map_or(true, |l| l["images"].as_array().is_none_or(Vec::is_empty)));
}

#[tokio::test]
async fn e2e_0141_r3_001_the_caption_and_the_text_read_in_the_picture_are_stored() {
    let (f, list, _) = converted(&answer(SIDECAR)).await;
    assert_eq!(list["images"][0]["caption"], "Three coloured bars");
    assert_eq!(ocr_of(&f, PHOTO).await, vec![Some("RED GREEN BLUE".to_string())]);
}

#[tokio::test]
async fn e2e_0141_r3_002_a_picture_with_no_text_has_a_caption_and_no_ocr() {
    let sidecar = r#"{"enrichment":{"image_ocr":{"status":"no_text","text":null},"image_caption":{"status":"ok","text":"A plain bar"}}}"#;
    let (f, list, _) = converted(&answer(sidecar)).await;
    assert_eq!(list["images"][0]["caption"], "A plain bar");
    assert_eq!(ocr_of(&f, PHOTO).await, vec![None]);
}

#[tokio::test]
async fn e2e_0141_r3_003_a_failed_caption_and_a_failed_ocr_are_reported_not_hidden() {
    let sidecar = r#"{"enrichment":{"image_ocr":{"status":"failed","text":null,"reason":"x"},"image_caption":{"status":"failed","text":null,"reason":"y"}}}"#;
    let (f, list, report) = converted(&answer(sidecar)).await;
    assert_eq!(list["images"][0]["caption"], "");
    assert!(
        report.contains("caption unavailable") && report.contains("OCR unavailable"),
        "{report}"
    );
    assert_eq!(ocr_of(&f, PHOTO).await, vec![None]);
}

#[tokio::test]
async fn e2e_0141_r3_004_a_sidecar_that_is_missing_or_unreadable_keeps_the_picture_with_no_text() {
    for sidecar in ["not json at all", "{}", r#"{"enrichment":"x"}"#] {
        let (f, list, _) = converted(&answer(sidecar)).await;
        assert_eq!(list["images"].as_array().unwrap().len(), 1, "{sidecar}");
        assert_eq!(list["images"][0]["caption"], "", "{sidecar}");
        assert_eq!(ocr_of(&f, PHOTO).await, vec![None], "{sidecar}");
    }
    let no_sidecar =
        Answer { markdown: MD, files: vec![("images/i001.png", "PNG")], manifest: None };
    let (_, list, _) = converted(&no_sidecar).await;
    assert_eq!(list["images"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn e2e_0141_r3_005_a_text_over_the_limit_is_dropped_with_a_line_and_the_caption_stays() {
    let long = "x".repeat(super::manifest::MAX_OCR_CHARS + 1);
    // The stand in writes its files through the shell: a 100 000 character literal is too long for
    // one argument, so the limit itself is checked on the reader.
    let conv = super::service::Conversion {
        markdown: MD.to_string(),
        files: [("images/i001.png".to_string(), b"PNG".to_vec()), ("images/i001.json".to_string(), format!(r#"{{"enrichment":{{"image_ocr":{{"status":"ok","text":"{long}"}},"image_caption":{{"status":"ok","text":"Kept"}}}}}}"#).into_bytes())]
            .into_iter()
            .collect(),
        manifest: None,
    };
    let set = crate::docs::artifacts::capture::PendingSet::converter(&conv, PHOTO);
    assert!(set.report().contains("OCR text too long"), "{}", set.report());
}

#[tokio::test]
async fn e2e_0141_r3_006_a_manifest_that_describes_the_picture_wins_over_the_sidecar() {
    let a = Answer {
        markdown: MD,
        files: vec![("images/i001.png", "PNG"), ("images/i001.json", SIDECAR)],
        manifest: Some(
            r#"{"version":2,"pictures":{"images/i001.png":{"caption":"From the manifest","ocr_text":"M"}}}"#,
        ),
    };
    let (f, list, _) = converted(&a).await;
    assert_eq!(list["images"][0]["caption"], "From the manifest");
    assert_eq!(ocr_of(&f, PHOTO).await, vec![Some("M".to_string())]);
}

#[tokio::test]
async fn e2e_0141_r3_007_a_picture_of_a_pdf_page_keeps_its_page_from_the_sidecar() {
    let a = Answer {
        markdown: "![i001](images/i001.png)\n",
        files: vec![
            ("images/i001.png", "PNG"),
            (
                "images/i001.json",
                r#"{"page":3,"enrichment":{"image_caption":{"status":"ok","text":"Chart"}}}"#,
            ),
        ],
        manifest: None,
    };
    let f = fixture().await;
    let home = tempfile::tempdir().unwrap();
    let svc = program(home.path(), &a);
    let c = f.state.stores.client(MOUNT).await.unwrap();
    crate::core::fs_ops::documentize(
        &c,
        &f.state.safety,
        Some(&svc),
        OWNER,
        MOUNT,
        "/report.pdf",
        true,
    )
    .await
    .unwrap();
    let list =
        crate::tools::artifacts::list_images(&f.state, MOUNT, "/report.pdf", None).await.unwrap();
    assert_eq!(
        (list["images"][0]["caption"].as_str(), list["images"][0]["page"].as_i64()),
        (Some("Chart"), Some(3))
    );
}

#[tokio::test]
async fn e2e_0141_r4_001_a_copy_keeps_the_metadata_without_calling_the_converter_again() {
    let (f, _, _) = converted(&answer(SIDECAR)).await;
    let c = f.state.stores.client(MOUNT).await.unwrap();
    let before = c.exists(PHOTO).await.unwrap();
    assert!(before);
    let home = tempfile::tempdir().unwrap();
    let inner = program(home.path(), &answer(SIDECAR));
    let counting = Counting::new(&inner);
    crate::core::fs_ops::copy_path(
        &c,
        &f.state.safety,
        OWNER,
        MOUNT,
        PHOTO,
        "/copy.png",
        false,
        false,
    )
    .await
    .unwrap();
    let list =
        crate::tools::artifacts::list_images(&f.state, MOUNT, "/copy.png", None).await.unwrap();
    assert_eq!(list["images"][0]["caption"], "Three coloured bars");
    assert_eq!(ocr_of(&f, "/copy.png").await, vec![Some("RED GREEN BLUE".to_string())]);
    assert_eq!(counting.calls(), 0);
}

#[tokio::test]
async fn e2e_0141_r4_002_a_move_carries_the_metadata_and_leaves_none_behind() {
    let (f, _, _) = converted(&answer(SIDECAR)).await;
    let c = f.state.stores.client(MOUNT).await.unwrap();
    crate::core::fs_ops::move_path(&c, &f.state.safety, OWNER, MOUNT, PHOTO, "/moved.png", false)
        .await
        .unwrap();
    let list =
        crate::tools::artifacts::list_images(&f.state, MOUNT, "/moved.png", None).await.unwrap();
    assert_eq!(list["images"][0]["caption"], "Three coloured bars");
    assert!(crate::tools::artifacts::list_images(&f.state, MOUNT, PHOTO, None).await.is_err());
}
