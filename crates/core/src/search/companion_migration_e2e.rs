//! SPEC-0130 FR-7 and FR-9 acceptance tests: the one time migration of `.md`
//! companions to the metadata, and the search of a converted document by its
//! source path. Names are `e2e_0130_NNN_<slug>`, so
//! `cargo test -p fsa-core --lib -- e2e_0130_` runs them all.

use crate::companion_migration::{Report, run};
use crate::core::fs_ops;
use crate::search::conversion_e2e::W;
use crate::search::derived_e2e::{Options, PROJ};
use crate::storage::meta::CompanionOrigin;

impl W {
    /// Rebuilds the state a server of the previous version left: the companion
    /// file holding the conversion text, its record, and a set with no mark.
    async fn legacy_companion(&self, source: &str, md: &str, source_text: &str) {
        self.put(source, source_text, false).await.unwrap();
        self.documentize(source).await.unwrap();
        let c = self.client().await;
        let text = fs_ops::converted_text(&c, source).await.unwrap().unwrap();
        c.write_text_atomic(md, &text).await.unwrap();
        let store = c.trash.as_ref().unwrap();
        store.clear_converted_for_test(source).await.unwrap();
        store
            .set_companion_origin(&CompanionOrigin {
                md_path: md.into(),
                source_path: source.into(),
                source_sha: fs_ops::node_sha(source_text.as_bytes()),
                md_sha: fs_ops::node_sha(text.as_bytes()),
            })
            .await
            .unwrap();
        assert!(fs_ops::converted_text(&c, source).await.unwrap().is_none(), "legacy set");
    }
}

async fn all_cases(w: &W) {
    // Untouched, edited, and missing text.
    w.legacy_companion("/a.pdf", "/a.md", "one").await;
    w.legacy_companion("/b.pdf", "/b.md", "two").await;
    w.client().await.write_text_atomic("/b.md", "edited by a member").await.unwrap();
    w.legacy_companion("/c.pdf", "/c.md", "three").await;
    // The source changed since: the set no longer holds the converted text.
    w.put("/c.pdf", "three changed", false).await.unwrap();

    let report = run(&w.env.state).await;
    assert_eq!(
        report,
        Report { removed: 1, kept_edited: 1, kept_no_text: 1, already_gone: 0 },
        "{report:?}"
    );
    let c = w.client().await;
    assert!(!c.exists("/a.md").await.unwrap(), "the untouched companion is removed");
    assert!(
        fs_ops::converted_text(&c, "/a.pdf").await.unwrap().unwrap().contains("Converted one"),
        "its text now lives in the metadata"
    );
    assert_eq!(w.text("/b.md").await.as_deref(), Some("edited by a member"), "edit kept");
    assert!(fs_ops::converted_text(&c, "/b.pdf").await.unwrap().unwrap().contains("Converted two"));
    assert!(c.exists("/c.md").await.unwrap(), "no stored text: the file stays");
    let store = c.trash.as_ref().unwrap();
    assert!(store.list_companion_origins().await.unwrap().is_empty(), "every record dropped");
    // Never the trash: a hard delete leaves nothing to restore.
    assert_eq!(store.list_trash_entries_page("", 10, 0).await.unwrap().1, 0);

    // A rerun is a no op.
    assert_eq!(run(&w.env.state).await, Report::default());
    assert!(c.exists("/b.md").await.unwrap() && c.exists("/c.md").await.unwrap());
    assert!(!c.exists("/a.md").await.unwrap());
}

/// Untouched removed, edited kept, missing artifact text kept, rerun is a no op.
#[tokio::test(start_paused = true)]
async fn e2e_0130_001_the_migration_settles_every_companion_once() {
    all_cases(&W::new().await).await;
}

/// The same on PostgreSQL (needs `MCPFS_TEST_PG_DSN`).
#[cfg(feature = "postgres")]
#[tokio::test]
async fn e2e_0130_002_the_migration_on_postgres() {
    if std::env::var("MCPFS_TEST_PG_DSN").map_or(true, |v| v.trim().is_empty()) {
        eprintln!("skipping e2e_0130_002: MCPFS_TEST_PG_DSN is unset");
        return;
    }
    let w = W::with(Options { pg: true, ..Options::default() }).await;
    all_cases(&w).await;
    w.env.drop_schema().await;
}

/// FR-2 and FR-3: `fs.extract_text` answers from the metadata, search finds the
/// document by its source path, and nothing is written next to it.
#[tokio::test(start_paused = true)]
async fn e2e_0130_003_extract_text_and_search_read_the_metadata_by_source_path() {
    let w = W::new().await;
    w.put("/deck.pdf", "ocelot", false).await.unwrap();
    let out = w.documentize("/deck.pdf").await.unwrap();
    assert_eq!(out["path"], "/deck.pdf");
    assert!(out.get("md_path").is_none());
    assert!(w.no_md_file("/deck.md").await);
    let a = crate::search::derived_e2e::args(
        serde_json::json!({"mount_id": PROJ, "path": "/deck.pdf"}),
    );
    let got = crate::search::derived_e2e::tool_json(
        w.env.server(crate::search::derived_e2e::ALICE).fs_extract_text(a).await,
    )
    .unwrap();
    assert_eq!(got["cached"], true);
    assert!(got["preview"].as_str().unwrap().contains("Converted ocelot"), "{got}");
    assert!(w.no_md_file("/deck.md").await, "extract_text wrote nothing either");
    w.env.at(2).await;
    assert!(w.env.finds("ocelot", "/deck.pdf").await, "found under the source path");
    assert!(!w.env.finds("ocelot", "/deck.md").await);
}
