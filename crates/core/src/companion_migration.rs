//! SPEC-0130 FR-7: the one time move of converted text from `.md` companions to
//! the metadata.
//!
//! Before SPEC-0130 a conversion wrote `<document>.md` next to its source and
//! recorded it in `companion_origin`. The converted text now lives only in the
//! artifact set, so at start every recorded companion is settled once:
//!
//! * the set holds the converter's text and the file still has the recorded
//!   sha256 (untouched): the file is deleted, never trashed;
//! * the set holds the text but the file was edited by hand: the file stays as
//!   an ordinary file;
//! * the set does not hold the text (swept, source changed since): the file
//!   stays and the case is logged.
//!
//! In every case the record is dropped, which is what makes a rerun a no op: no
//! marker is stored, the records themselves are the work list.

use crate::state::AppState;
use crate::storage::VolumeClient;

/// What one run did, in rows of `companion_origin`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    /// Untouched companions deleted.
    pub removed: usize,
    /// Companions edited by hand, kept as ordinary files.
    pub kept_edited: usize,
    /// Companions kept because the set no longer holds the converted text.
    pub kept_no_text: usize,
    /// Records whose file was already gone.
    pub already_gone: usize,
}

impl Report {
    fn add(&mut self, other: Report) {
        self.removed += other.removed;
        self.kept_edited += other.kept_edited;
        self.kept_no_text += other.kept_no_text;
        self.already_gone += other.already_gone;
    }
}

/// The identity the migration audits under.
const MIGRATION_PERSON: &str = "system:migration";

/// Settle the companions of every project. A project that cannot be opened is
/// logged and skipped, never a reason to stop the boot.
pub async fn run(state: &AppState) -> Report {
    let mut total = Report::default();
    let projects = match state.admin.list_all_projects().await {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!(error = %e.message, "companion migration cannot list the projects");
            return total;
        }
    };
    for project in projects {
        let Ok(client) = state.stores.client(&project.id).await else { continue };
        match migrate_volume(state, &project.id, &client).await {
            Ok(done) => total.add(done),
            Err(e) => {
                tracing::warn!(project = %project.id, error = %e.message, "companion migration failed")
            }
        }
    }
    if total != Report::default() {
        tracing::info!(
            removed = total.removed,
            kept_edited = total.kept_edited,
            kept_no_text = total.kept_no_text,
            already_gone = total.already_gone,
            "companion migration finished"
        );
    }
    total
}

/// Settle the companions of one volume.
pub async fn migrate_volume(
    state: &AppState,
    project: &str,
    client: &VolumeClient,
) -> crate::errors::Result<Report> {
    let mut report = Report::default();
    let Some(store) = client.trash.as_deref() else { return Ok(report) };
    for origin in store.list_companion_origins().await? {
        let md = origin.md_path.as_str();
        let stamped = store
            .stamp_converted_set(&origin.source_path, &origin.source_sha, &origin.md_sha)
            .await?;
        let current = client.meta.get(md).await?.filter(|n| n.is_file());
        match current {
            None => report.already_gone += 1,
            Some(_) if !stamped => {
                tracing::warn!(project, md, source = %origin.source_path, "companion kept: the stored conversion no longer holds its text");
                report.kept_no_text += 1;
            }
            Some(node) if node.sha256.clone().unwrap_or_default() != origin.md_sha => {
                report.kept_edited += 1;
            }
            Some(_) => {
                {
                    // The lock every write takes, so a hand edit cannot land
                    // between the sha check and the delete.
                    let _window = client.admission.clone().lock_owned().await;
                    let still = client.meta.get(md).await?.filter(|n| n.is_file());
                    if still.is_none_or(|n| n.sha256.unwrap_or_default() != origin.md_sha) {
                        report.kept_edited += 1;
                        store.drop_companion_origin(md).await?;
                        continue;
                    }
                    client.delete_file(md).await?;
                }
                state.safety.record_audit(
                    MIGRATION_PERSON,
                    project,
                    "delete",
                    md,
                    "companion migration",
                );
                crate::search::indexer::after_delete(state, project, md).await;
                report.removed += 1;
            }
        }
        store.drop_companion_origin(md).await?;
        if stamped {
            crate::search::indexer::index_converted(state, project, &origin.source_path, client)
                .await;
        }
    }
    Ok(report)
}
