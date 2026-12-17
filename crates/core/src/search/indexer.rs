//! Auto indexing: the side effects of a project's [`IndexMode`].
//!
//! One place knows how a mode maps to index operations, so the write tools, the
//! delete tool, the REST upload and `admin.set_index_mode` all behave the same.
//!
//! Two rules hold everywhere here:
//!
//! * **A write never waits for the index.** A write, edit, patch or upload hands
//!   the file to the rebuild scheduler (SPEC-0100, `search::derived`), which
//!   rebuilds it once it has been quiet for `search.settle_delay_seconds`; a
//!   backend without a scheduler (tests that build an `AppState` by hand) keeps
//!   the immediate detached task. `on_write` and `on_delete` detach too, so a
//!   slow or absent embedding endpoint costs a write nothing and fails it never.
//! * **An index failure is a log line, not an error.** The caller already
//!   committed bytes; refusing the write afterwards would be a lie.
//!
//! The search backend is process wide and serves whatever engine the server was
//! configured with (`search.mode`). A project's mode decides WHETHER its content
//! is indexed, not which engine indexes it.

use crate::chunking::ChunkDefaults;
use crate::chunking::service::{cut, default_request, rebuild_file_sets, title};
use crate::core::fs_ops;
use crate::errors::Result;
use crate::search::derived::JobCause;
use crate::search::{IndexedChunk, SearchBackend};
use crate::state::AppState;
use crate::storage::VolumeClient;
use crate::storage::traits::{IndexMode, MetaBackend};
use serde_json::Value;
use std::sync::Arc;
use tokio::task::JoinHandle;

/// True when `path` is the top level trash folder or lives directly under it.
///
/// Top level only, by design: `fs_ops::iter_files` exclusions match a segment
/// at any depth, which would also drop a live file at `/docs/.mcp_trash/a.txt`.
/// An index walk must skip the trash, not every folder that happens to share
/// its name.
pub(crate) fn is_trash_path(path: &str, trash_dir: &str) -> bool {
    let prefix = format!("/{trash_dir}");
    path == prefix || path.starts_with(&format!("{prefix}/"))
}

/// Replaces the search entries of `path` by the chunks of its default set,
/// one entry per chunk (SPEC-0101 DEC-009, DEC-011): the one indexing path of
/// `search.index`, the full index, the write hooks, the companion and the
/// rebuild. A current default set is indexed as it is unless `recut`, as a
/// rebuild asks; otherwise every set of the file is cut again from `text`
/// (FR-NEW-021), the entries are written, and only then the sets, so an engine
/// failure or a discard leaves the previous sets and entries (FR-NEW-022).
/// `still_current` is checked before the engine's commit and before each set's
/// transaction; `Ok(None)` means it refused. Cost: one node lookup, the sets
/// (one read, or one linear cut per set and one transaction per set), then the
/// engine's replacement.
#[allow(clippy::too_many_arguments)]
pub async fn index_default_set(
    backend: &dyn SearchBackend,
    meta: &dyn MetaBackend,
    volume_id: &str,
    path: &str,
    text: String,
    d: ChunkDefaults,
    recut: bool,
    still_current: &(dyn Fn() -> bool + Send + Sync),
) -> Result<Option<usize>> {
    let sha = meta.get(path).await?.and_then(|n| n.sha256).unwrap_or_default();
    let Some(store) = meta.chunk_store() else {
        // A meta store that holds no sets (a test double) still gets entries cut
        // the way its default set would be.
        let chunks = cut(text, title(path), default_request(), d).await?.chunks;
        let entries: Vec<IndexedChunk> = chunks.iter().map(IndexedChunk::from_chunk).collect();
        return backend.index_chunks_checked(volume_id, path, &entries, still_current).await;
    };
    if !recut && let Some(set) = store.default_set(path).await?.filter(|s| s.source_sha == sha) {
        let chunks = store.get_chunk_window(&set.set_id, 1, u32::MAX).await?;
        let entries: Vec<IndexedChunk> = chunks.iter().map(IndexedChunk::from_chunk).collect();
        return backend.index_chunks_checked(volume_id, path, &entries, still_current).await;
    }
    let built = rebuild_file_sets(&store, path, &sha, &text, d).await?;
    let entries: Vec<IndexedChunk> =
        built.default_chunks.iter().map(IndexedChunk::from_chunk).collect();
    let Some(n) = backend.index_chunks_checked(volume_id, path, &entries, still_current).await?
    else {
        return Ok(None);
    };
    if !built.commit(&store, still_current).await? {
        return Ok(None);
    }
    Ok(Some(n))
}

/// The side effect engine for one search backend.
///
/// Stateless and cheap to build: it borrows the backend out of the app state for
/// the duration of one call.
pub struct ProjectIndexer<'a> {
    backend: &'a Arc<dyn SearchBackend>,
    /// The chunk set defaults a default set is cut with.
    defaults: ChunkDefaults,
}

impl<'a> ProjectIndexer<'a> {
    pub fn new(backend: &'a Arc<dyn SearchBackend>, defaults: ChunkDefaults) -> Self {
        Self { backend, defaults }
    }

    /// Apply a mode change. Returns true when a background full index was started.
    ///
    /// The wipe is awaited, because `admin.set_index_mode` promises the index is
    /// empty when it answers. The rebuild is not: a large volume takes minutes and
    /// an admin call must not hold a request open for them.
    pub async fn on_mode_change(
        &self,
        volume_id: &str,
        old_mode: IndexMode,
        new_mode: IndexMode,
        client: Arc<VolumeClient>,
        trash_dir: &str,
    ) -> Result<bool> {
        if old_mode == new_mode {
            // Same mode twice: wiping here would throw away a good index for nothing.
            return Ok(false);
        }

        // Every transition wipes, including none -> active: the volume may carry
        // chunks from an earlier mode, or from a manual `search.index` call.
        let wiped = self.backend.delete_all(volume_id).await?;
        tracing::info!(
            volume_id,
            old_mode = %old_mode,
            new_mode = %new_mode,
            wiped,
            "search index mode changed"
        );

        // FR-NEW-015: after the wipe and before the full index, so no job of the
        // old mode outlives it; the full index is not a job.
        if let Some(scheduler) = self.backend.scheduler() {
            // Active to active: the full index below rewrites every path, so a
            // removed rebuild must not clear its path when it ends.
            scheduler.forget_project(volume_id, !new_mode.is_active()).await;
        }

        if !new_mode.is_active() {
            return Ok(false);
        }

        let backend = self.backend.clone();
        let vol = volume_id.to_string();
        let trash_dir = trash_dir.to_string();
        let d = self.defaults;
        tokio::task::spawn(async move {
            match full_index(&backend, &vol, &client, &trash_dir, d).await {
                Ok(n) => {
                    tracing::info!(volume_id = %vol, chunks = n, "initial full index finished")
                }
                Err(e) => {
                    tracing::warn!(volume_id = %vol, error = %e, "initial full index failed")
                }
            }
        });
        Ok(true)
    }

    /// Index one file's new content through its default set, without waiting
    /// for it. `meta` is the file's volume store, which holds the set.
    ///
    /// The returned handle exists so a test can await the work; production callers
    /// drop it, which detaches the task.
    pub fn on_write(
        &self,
        volume_id: &str,
        path: &str,
        text: &str,
        meta: Arc<dyn MetaBackend>,
    ) -> JoinHandle<()> {
        self.spawn_index(volume_id, path, text, meta, false)
    }

    /// The task of [`Self::on_write`]; `recut` cuts every set again, as the
    /// companion of a converted document asks (FR-NEW-021).
    fn spawn_index(
        &self,
        volume_id: &str,
        path: &str,
        text: &str,
        meta: Arc<dyn MetaBackend>,
        recut: bool,
    ) -> JoinHandle<()> {
        let backend = self.backend.clone();
        let vol = volume_id.to_string();
        let p = path.to_string();
        let t = text.to_string();
        let d = self.defaults;
        tokio::task::spawn(async move {
            let indexed =
                index_default_set(&*backend, &*meta, &vol, &p, t, d, recut, &|| true).await;
            if let Err(e) = indexed {
                tracing::warn!(volume_id = %vol, path = %p, error = %e, "auto index write failed");
            }
        })
    }

    /// Drop one file from the index, without waiting for it.
    pub fn on_delete(&self, volume_id: &str, path: &str) -> JoinHandle<()> {
        let backend = self.backend.clone();
        let vol = volume_id.to_string();
        let p = path.to_string();
        tokio::task::spawn(async move {
            if let Err(e) = backend.delete_path(&vol, &p).await {
                tracing::warn!(volume_id = %vol, path = %p, error = %e, "auto index delete failed");
            }
        })
    }
}

/// Index every file of a volume. Returns the number of chunks written.
///
/// Unreadable and non UTF-8 files are skipped, exactly as `search.index` skips
/// them: a volume full of binaries must not fail the pass.
pub async fn full_index(
    backend: &Arc<dyn SearchBackend>,
    volume_id: &str,
    client: &VolumeClient,
    trash_dir: &str,
    d: ChunkDefaults,
) -> Result<usize> {
    let files = fs_ops::iter_files(client, "/", &[]).await?;
    let mut chunks = 0usize;
    for (path, _mtime) in files {
        if is_trash_path(&path, trash_dir) {
            continue;
        }
        let Some(text) = index_text(client, &path).await else { continue };
        let indexed =
            index_default_set(&**backend, &*client.meta, volume_id, &path, text, d, false, &|| {
                true
            })
            .await;
        match indexed {
            Ok(n) => chunks += n.unwrap_or(0),
            Err(e) => {
                tracing::warn!(volume_id, path = %path, error = %e, "full index skipped a file");
            }
        }
    }
    Ok(chunks)
}

/// What a file is indexed from: the stored conversion of a converted document
/// (SPEC-0130 FR-3), else its content when it reads as UTF-8, else nothing.
pub(crate) async fn index_text(client: &VolumeClient, path: &str) -> Option<String> {
    match fs_ops::converted_text(client, path).await {
        Ok(Some(text)) => Some(text),
        _ => read_utf8(client, path).await,
    }
}

/// A file's content as text, or `None` when it cannot be read as UTF-8.
///
/// `read_text` is lossy, so the bytes are decoded here instead: indexing the
/// replacement characters of a binary file is noise, not content.
pub(crate) async fn read_utf8(client: &VolumeClient, path: &str) -> Option<String> {
    let bytes = client.read_bytes(path).await.ok()?;
    String::from_utf8(bytes).ok()
}

// ── the hooks the tool handlers call ────────────────────────────────────────

/// The project's mode, or `None` when nothing should be indexed.
///
/// Answers `None` rather than an error when search is off or the mode cannot be
/// read: a write must not fail because of the index.
async fn active_backend<'s>(
    state: &'s AppState,
    volume_id: &str,
) -> Option<&'s Arc<dyn SearchBackend>> {
    let backend = state.search.as_ref()?;
    match state.admin.get_index_mode(volume_id).await {
        Ok(mode) if mode.is_active() => Some(backend),
        Ok(_) => None,
        Err(e) => {
            tracing::warn!(volume_id, error = %e, "cannot read the project index mode");
            None
        }
    }
}

/// Auto index a file whose new text the caller already holds.
///
/// With a scheduler the text is not kept: the rebuild reads the file when it
/// starts, so it indexes the last save (DEC-021).
pub async fn after_write(state: &AppState, volume_id: &str, path: &str, text: &str) {
    follow_source(state, volume_id, path).await;
    if let Some(backend) = active_backend(state, volume_id).await {
        match backend.scheduler() {
            Some(s) => s.schedule(volume_id, path, JobCause::Change).await,
            None => match state.stores.client(volume_id).await {
                Ok(client) => {
                    // A converted document is indexed from its stored conversion,
                    // never from its own bytes (SPEC-0130 FR-3): the two would
                    // race for the same path otherwise.
                    let converted = fs_ops::converted_text(&client, path).await.ok().flatten();
                    drop(ProjectIndexer::new(backend, state.config.search.chunking()).on_write(
                        volume_id,
                        path,
                        converted.as_deref().unwrap_or(text),
                        client.meta.clone(),
                    ))
                }
                Err(e) => {
                    tracing::warn!(volume_id, error = %e, "auto index cannot open the volume")
                }
            },
        }
    }
}

/// Auto index a file whose new text the caller does not hold.
///
/// Nothing happens unless the project has an active mode, so a project that
/// indexes nothing pays nothing and schedules nothing. With a scheduler the file
/// is read by the rebuild, not here; without one it is read back now. A non
/// UTF-8 file is skipped silently.
pub async fn after_write_reread(
    state: &AppState,
    volume_id: &str,
    path: &str,
    client: &VolumeClient,
) {
    follow_source(state, volume_id, path).await;
    if let Some(backend) = active_backend(state, volume_id).await {
        reread_with(backend, state, volume_id, path, client).await;
    }
}

/// SPEC-0113 FR-NEW-003, SPEC-0130: a file was written. When it is a converted
/// document, its conversion is scheduled, or a waiting one is cancelled when
/// the stored conversion was made from this very content (the upload flag
/// converted inside the request, or the same bytes written again, in which case
/// the stored set is pointed at the new revision). Independent of the index
/// mode, it needs the rebuild scheduler only. Cost: without a scheduler
/// nothing; else one read of the pointer row of the path.
async fn follow_source(state: &AppState, volume_id: &str, path: &str) {
    let Some(scheduler) = state.search.as_ref().and_then(|b| b.scheduler()) else { return };
    let Ok(client) = state.stores.client(volume_id).await else { return };
    // Cheap first read: most files were never converted.
    let Some(store) = client.trash.as_deref() else { return };
    let kept = match store.converted_set(path).await {
        Ok(Some(kept)) => kept,
        Ok(None) => return,
        Err(e) => {
            tracing::warn!(volume_id, path, error = %e.message, "cannot read the conversion of a document");
            return;
        }
    };
    let sha = match client.meta.get(path).await {
        Ok(Some(node)) => node.sha256.unwrap_or_default(),
        _ => return,
    };
    if sha != kept.converted_sha {
        scheduler.schedule_conversion(volume_id, path, JobCause::Change).await;
        return;
    }
    if !kept.current
        && let Err(e) = store.restamp_converted_set(path, &kept.converted_sha).await
    {
        tracing::warn!(volume_id, path, error = %e.message, "cannot keep the conversion of a rewritten document");
    }
    scheduler.cancel_conversion(volume_id, path).await;
}

/// [`after_write_reread`] once the mode is known active, so a batch checks it once.
async fn reread_with(
    backend: &Arc<dyn SearchBackend>,
    state: &AppState,
    volume_id: &str,
    path: &str,
    client: &VolumeClient,
) {
    match backend.scheduler() {
        Some(s) => s.schedule(volume_id, path, JobCause::Change).await,
        None => index_now(backend, volume_id, path, client, state.config.search.chunking()).await,
    }
}

/// Follow a git operation (SPEC-0112): every path it really wrote is scheduled
/// like a write, every path it deleted leaves the index like a deleted file
/// (jobs forgotten first, DEC-010). The index mode is read once for the batch;
/// nothing is read from the volume here, the rebuild reads each file. A path
/// under the trash folder is left alone, as an arrival does. Cost: one mode
/// read, then O(paths) scheduler calls.
pub async fn after_git_changes(
    state: &AppState,
    volume_id: &str,
    applied: &crate::git::repo::AppliedPaths,
    client: &VolumeClient,
) {
    let trash_dir = &state.safety.config().trash_dir;
    let live = |p: &&String| !is_trash_path(p, trash_dir);
    for path in applied.written.iter().filter(live) {
        follow_source(state, volume_id, path).await;
    }
    let Some(backend) = active_backend(state, volume_id).await else { return };
    for path in applied.deleted.iter().filter(live) {
        delete_with(backend, state, volume_id, path).await;
    }
    for path in applied.written.iter().filter(live) {
        reread_with(backend, state, volume_id, path, client).await;
    }
}

/// Reads `path` back and indexes it at once, without waiting for the result.
async fn index_now(
    backend: &Arc<dyn SearchBackend>,
    volume_id: &str,
    path: &str,
    client: &VolumeClient,
    d: ChunkDefaults,
) {
    if let Some(text) = index_text(client, path).await {
        drop(ProjectIndexer::new(backend, d).on_write(volume_id, path, &text, client.meta.clone()));
    }
}

/// Index the conversion a document tool just stored, if it stored one.
///
/// The converted text lives in the metadata of the source document and is what
/// RAG is for, but the engine stores it rather than a write tool, so no write
/// hook covers it. Accepts both payload shapes: a top level report, and the
/// nested `documentation` one that the documented write returns. A report with
/// `characters` is an external conversion, indexed under the SOURCE path
/// (SPEC-0130 FR-3); one with `md_path` is a built in extraction that wrote a
/// Markdown file, indexed under that file as before.
pub async fn after_companion(
    state: &AppState,
    volume_id: &str,
    payload: &Value,
    client: &VolumeClient,
) {
    // A documented write nests its report and reports a failed conversion as an
    // `error` key instead of a path: there is nothing to index then.
    let report = match &payload["documentation"] {
        Value::Object(map) if map.contains_key("error") => return,
        report @ Value::Object(_) => report,
        _ => payload,
    };
    if report["characters"].is_number()
        && let Some(path) = report["path"].as_str()
    {
        // A conversion just stored: the waiting rebuild of its source has
        // nothing left to do (SPEC-0113 FR-NEW-009).
        cancel_waiting_for(state, volume_id, path).await;
        index_converted(state, volume_id, path, client).await;
        return;
    }
    let Some(md_path) = report["md_path"].as_str() else { return };
    index_text_file(state, volume_id, md_path, client).await;
}

/// Indexes the text of the file `path` at once, never scheduled: SPEC-0100
/// leaves the Markdown written by the built in extraction out (DEC-015). Its
/// sets are cut again first, its default set included (SPEC-0101 FR-NEW-021).
async fn index_text_file(state: &AppState, volume_id: &str, path: &str, client: &VolumeClient) {
    if let Some(backend) = active_backend(state, volume_id).await
        && let Some(text) = read_utf8(client, path).await
    {
        let indexer = ProjectIndexer::new(backend, state.config.search.chunking());
        drop(indexer.spawn_index(volume_id, path, &text, client.meta.clone(), true));
    }
}

/// Indexes the stored conversion of the source `path` at once, never
/// scheduled, under the source path (SPEC-0130 FR-3). Its sets are cut again
/// first, its default set included (SPEC-0101 FR-NEW-021).
pub async fn index_converted(state: &AppState, volume_id: &str, path: &str, client: &VolumeClient) {
    if let Some(backend) = active_backend(state, volume_id).await
        && let Ok(Some(text)) = fs_ops::converted_text(client, path).await
    {
        let indexer = ProjectIndexer::new(&backend, state.config.search.chunking());
        drop(indexer.spawn_index(volume_id, path, &text, client.meta.clone(), true));
        // The pictures of the conversion are vectorized by the rebuild of the file, which the
        // text index above does not run: schedule it when an image model applies (SPEC-0141 R5).
        if backend.embeds_images(volume_id).await.unwrap_or(false)
            && let Some(scheduler) = backend.scheduler()
        {
            scheduler.schedule(volume_id, path, JobCause::Change).await;
        }
    }
}

/// Drops the waiting conversion of the source `path`.
async fn cancel_waiting_for(state: &AppState, volume_id: &str, path: &str) {
    if let Some(scheduler) = state.search.as_ref().and_then(|b| b.scheduler()) {
        scheduler.cancel_conversion(volume_id, path).await;
    }
}

/// Reflect one patch in the search index: a patch touches several files and can
/// add, update, delete and move in one call, so each entry of the report drives
/// its own hook rather than assuming a single written path.
pub async fn after_patch(state: &AppState, volume_id: &str, report: &Value, client: &VolumeClient) {
    let Some(files) = report["files"].as_array() else { return };
    for entry in files {
        let Some(path) = entry["path"].as_str() else { continue };
        match entry["op"].as_str() {
            Some("delete") => after_delete(state, volume_id, path).await,
            Some("add" | "update") => match entry["moved_to"].as_str() {
                // A move leaves nothing at the old path, so its chunks must go.
                Some(moved_to) => {
                    after_delete(state, volume_id, path).await;
                    after_write_reread(state, volume_id, moved_to, client).await;
                }
                None => after_write_reread(state, volume_id, path, client).await,
            },
            _ => {}
        }
    }
}

/// Auto remove one path from the index, and its rebuild jobs first: the
/// scheduler flags a running rebuild before the entries go (DEC-010).
pub async fn after_delete(state: &AppState, volume_id: &str, path: &str) {
    if let Some(backend) = active_backend(state, volume_id).await {
        delete_with(backend, state, volume_id, path).await;
    }
}

/// [`after_delete`] once the mode is known active: the scheduler forgets the
/// jobs of the path before its entries go.
async fn delete_with(
    backend: &Arc<dyn SearchBackend>,
    state: &AppState,
    volume_id: &str,
    path: &str,
) {
    if let Some(s) = backend.scheduler() {
        s.forget_path(volume_id, path).await;
    }
    drop(ProjectIndexer::new(backend, state.config.search.chunking()).on_delete(volume_id, path));
}

/// Auto remove several paths from the index, for a recursive delete.
pub async fn after_delete_many(state: &AppState, volume_id: &str, paths: &[String]) {
    if paths.is_empty() {
        return;
    }
    if let Some(backend) = active_backend(state, volume_id).await {
        if let Some(s) = backend.scheduler() {
            for path in paths {
                s.forget_path(volume_id, path).await;
            }
        }
        let indexer = ProjectIndexer::new(backend, state.config.search.chunking());
        for path in paths {
            drop(indexer.on_delete(volume_id, path));
        }
    }
}

/// The paths a delete of `path` will remove from the index.
///
/// A directory delete takes every file underneath it, and each one has its own
/// index entries. Collected BEFORE the delete, because afterwards the tree is
/// gone. Returns just `path` when it is a file or cannot be walked.
pub async fn paths_under(
    state: &AppState,
    volume_id: &str,
    path: &str,
    client: &VolumeClient,
) -> Vec<String> {
    if active_backend(state, volume_id).await.is_none() {
        return Vec::new();
    }
    files_under(client, path).await
}

/// Every indexed path a move is about to invalidate: the source tree, which
/// moves away, and the destination tree, which `overwrite: true` destroys
/// outright. Both are enumerated BEFORE the rename, because afterwards neither
/// is there to list.
///
/// A file that lived only under the old destination has no counterpart in the
/// source, so nothing re-indexes it afterwards: without this it would keep an
/// index entry pointing at bytes the move deleted. Deduplicated, because a move
/// within one tree can list the same path on both sides.
pub async fn paths_displaced_by_move(
    state: &AppState,
    volume_id: &str,
    src: &str,
    dst: &str,
    client: &VolumeClient,
) -> Vec<String> {
    if active_backend(state, volume_id).await.is_none() {
        return Vec::new();
    }
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for path in files_under(client, src).await.into_iter().chain(files_under(client, dst).await) {
        if seen.insert(path.clone()) {
            out.push(path);
        }
    }
    out
}

/// Follow a move in the index: forget the displaced paths, index the destination.
///
/// `sources` must have been collected with [`paths_displaced_by_move`] BEFORE
/// the move, for
/// the same reason a recursive delete collects first: once the rename has
/// happened there is no source tree left to walk, so its entries would stay in
/// the index forever with no path to enumerate them by. The destination side is
/// walked here instead of derived from `sources`, so a tree move needs no prefix
/// arithmetic to stay correct.
///
/// Jobs follow by `src` (DEC-018): a source file under `src` carries its jobs
/// to its new path, any other one is a replaced destination file and loses
/// them. The replaced ones go first, so a carried job is never removed by the
/// path it lands on. The destination is still indexed here at once, without a
/// job. Done before the clears, so a running rebuild is flagged before its
/// entries go (DEC-010).
pub async fn after_move<'a>(
    state: &AppState,
    volume_id: &str,
    src: &str,
    sources: &'a [String],
    destination: &str,
    client: &VolumeClient,
) {
    let Some(backend) = active_backend(state, volume_id).await else { return };
    if let Some(scheduler) = backend.scheduler() {
        let moved = |p: &'a str| below(p, src);
        for path in sources.iter().filter(|p| moved(p).is_none()) {
            scheduler.forget_path(volume_id, path).await;
        }
        for path in sources {
            if let Some(rest) = moved(path) {
                scheduler.move_path(volume_id, path, &format!("{destination}{rest}")).await;
            }
        }
    }
    let d = state.config.search.chunking();
    let indexer = ProjectIndexer::new(backend, d);
    let clears: Vec<JoinHandle<()>> =
        sources.iter().map(|path| indexer.on_delete(volume_id, path)).collect();

    // The barrier. The cleared set and the re-indexed set OVERLAP: a file present
    // under both the source and the overwritten destination is cleared here and
    // written again just below, at the SAME path. `on_delete` and `on_write` both
    // detach, so without waiting the delete could land after the write and drop
    // the fresh chunks of a file that does exist. Awaiting is cheap: a clear is a
    // metadata-only backend delete, while the re-index below stays detached
    // because it costs an embedding round trip per file and must not sit on the
    // caller's write path.
    for clear in clears {
        if let Err(e) = clear.await {
            tracing::warn!(volume_id, error = %e, "an index clear task failed during a move");
        }
    }

    let trash_dir = &state.safety.config().trash_dir;
    index_tree(backend, volume_id, destination, client, trash_dir, d).await;
}

/// The part of `path` after `root` when `path` is `root` or below it.
fn below<'p>(path: &'p str, root: &str) -> Option<&'p str> {
    path.strip_prefix(root).filter(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Follow a copy: the destination files are scheduled like a write, the source
/// keeps the entries it had, which are still true. Without a scheduler the
/// destination is indexed at once, as before.
pub async fn after_copy(
    state: &AppState,
    volume_id: &str,
    destination: &str,
    client: &VolumeClient,
) {
    if let Some(backend) = active_backend(state, volume_id).await {
        let trash_dir = &state.safety.config().trash_dir;
        let d = state.config.search.chunking();
        arrive(backend, volume_id, destination, client, trash_dir, d).await;
    }
}

/// Follow a restore from the trash: forget the trash path, then treat the
/// restored path as a change. A move re-indexes at once; a restore is a change
/// (DEC-017), so it waits for the settle delay like a write.
pub async fn after_restore(
    state: &AppState,
    volume_id: &str,
    trash_path: &str,
    restored_path: &str,
    client: &VolumeClient,
) {
    let Some(backend) = active_backend(state, volume_id).await else { return };
    if backend.scheduler().is_none() {
        let sources = [trash_path.to_string()];
        after_move(state, volume_id, trash_path, &sources, restored_path, client).await;
        return;
    }
    // Awaited so the clear cannot land after the scheduled rebuild.
    let d = state.config.search.chunking();
    if let Err(e) = ProjectIndexer::new(backend, d).on_delete(volume_id, trash_path).await {
        tracing::warn!(volume_id, error = %e, "an index clear task failed during a restore");
    }
    arrive(backend, volume_id, restored_path, client, &state.safety.config().trash_dir, d).await;
}

/// A tree has arrived at `root`: schedule each of its files when the backend
/// has a scheduler (one walk, no read), otherwise index them at once.
async fn arrive(
    backend: &Arc<dyn SearchBackend>,
    volume_id: &str,
    root: &str,
    client: &VolumeClient,
    trash_dir: &str,
    d: ChunkDefaults,
) {
    let Some(scheduler) = backend.scheduler() else {
        index_tree(backend, volume_id, root, client, trash_dir, d).await;
        return;
    };
    for path in files_under(client, root).await {
        if !is_trash_path(&path, trash_dir) {
            scheduler.schedule(volume_id, &path, JobCause::Change).await;
        }
    }
}

/// Every file at or under `path`, or just `path` when it is a file or cannot be
/// walked. Directories carry no index entries of their own.
async fn files_under(client: &VolumeClient, path: &str) -> Vec<String> {
    if client.is_dir(path).await.unwrap_or(false) {
        return fs_ops::iter_files(client, path, &[])
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|(p, _mtime)| p)
            .collect();
    }
    vec![path.to_string()]
}

/// Index every file that has just arrived at `root`, by re-reading it.
///
/// The counterpart of [`paths_under`]: that one enumerates before a removal,
/// this one after an arrival. A converted document is read from its stored
/// conversion; other non UTF-8 files are skipped like everywhere else.
async fn index_tree(
    backend: &Arc<dyn SearchBackend>,
    volume_id: &str,
    root: &str,
    client: &VolumeClient,
    trash_dir: &str,
    d: ChunkDefaults,
) {
    let indexer = ProjectIndexer::new(backend, d);
    for path in files_under(client, root).await {
        if is_trash_path(&path, trash_dir) {
            continue;
        }
        let Some(text) = index_text(client, &path).await else { continue };
        drop(indexer.on_write(volume_id, &path, &text, client.meta.clone()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::errors::ToolError;
    use crate::search::{IndexStats, SearchResult};
    use async_trait::async_trait;
    use std::sync::Mutex;

    /// Records every call so a test can assert on what the indexer asked for.
    #[derive(Default)]
    struct RecordingBackend {
        calls: Mutex<Vec<String>>,
        /// When set, every index call fails, to prove errors stay contained.
        fail_index: bool,
        /// Latency added to every delete, recorded on completion. A real backend
        /// delete is a network round trip, so a test that needs the "delete lands
        /// after the write" interleaving has to make it reachable rather than
        /// hope the scheduler produces it.
        delete_delay: std::time::Duration,
    }

    impl RecordingBackend {
        fn calls(&self) -> Vec<String> {
            self.calls.lock().expect("calls mutex").clone()
        }

        fn record(&self, what: String) {
            self.calls.lock().expect("calls mutex").push(what);
        }
    }

    #[async_trait]
    impl SearchBackend for RecordingBackend {
        async fn index_chunks_checked(
            &self,
            volume_id: &str,
            path: &str,
            chunks: &[IndexedChunk],
            _still_current: &(dyn Fn() -> bool + Send + Sync),
        ) -> Result<Option<usize>> {
            // Recorded as the chunk texts without their header lines, so a test
            // reads the content it wrote.
            let body: Vec<&str> =
                chunks.iter().map(|c| c.text.split_once('\n').map_or("", |(_, t)| t)).collect();
            self.record(format!("index {volume_id} {path} '{}'", body.join("|")));
            if self.fail_index {
                return Err(ToolError::internal("embedding endpoint is down"));
            }
            Ok(Some(chunks.len()))
        }

        async fn delete_path(&self, volume_id: &str, path: &str) -> Result<usize> {
            tokio::time::sleep(self.delete_delay).await;
            self.record(format!("delete {volume_id} {path}"));
            Ok(1)
        }

        async fn delete_all(&self, volume_id: &str) -> Result<usize> {
            self.record(format!("delete_all {volume_id}"));
            Ok(3)
        }

        async fn query_bm25(&self, _v: &str, _q: &str, _k: usize) -> Result<Vec<SearchResult>> {
            Ok(Vec::new())
        }

        async fn query_vector(&self, _v: &str, _q: &str, _k: usize) -> Result<Vec<SearchResult>> {
            Ok(Vec::new())
        }

        async fn stats(&self, _volume_id: &str) -> Result<IndexStats> {
            Ok(IndexStats { bm25_docs: 0, vector_chunks: 0, bm25_warm: false, mode: "bm25".into() })
        }

        fn supported_modes(&self) -> Vec<&'static str> {
            vec!["bm25"]
        }
    }

    fn recording() -> (Arc<dyn SearchBackend>, Arc<RecordingBackend>) {
        with_delete_delay(std::time::Duration::ZERO)
    }

    fn with_delete_delay(
        delete_delay: std::time::Duration,
    ) -> (Arc<dyn SearchBackend>, Arc<RecordingBackend>) {
        let inner = Arc::new(RecordingBackend { delete_delay, ..Default::default() });
        (inner.clone() as Arc<dyn SearchBackend>, inner)
    }

    /// SPEC-0101: the hook indexes the chunks of the file's default set, which
    /// it builds.
    #[tokio::test]
    async fn on_write_hook_indexes_the_default_set_of_the_file() {
        let (backend, rec) = recording();
        let client = client().await;
        client.write_text_atomic("/a.md", "hello").await.expect("seed");
        ProjectIndexer::new(&backend, ChunkDefaults::default())
            .on_write("proj", "/a.md", "hello", client.meta.clone())
            .await
            .expect("the task must not panic");
        assert_eq!(rec.calls(), vec!["index proj /a.md 'hello'"]);
        let store = client.meta.chunk_store().expect("a relational meta store");
        let set = store.default_set("/a.md").await.unwrap().expect("the default set was built");
        assert_eq!(set.chunk_count, 1);
    }

    #[tokio::test]
    async fn on_delete_hook_removes_the_path() {
        let (backend, rec) = recording();
        ProjectIndexer::new(&backend, ChunkDefaults::default())
            .on_delete("proj", "/a.md")
            .await
            .expect("the task must not panic");
        assert_eq!(rec.calls(), vec!["delete proj /a.md"]);
    }

    /// A failing backend must not surface anywhere: the write already happened.
    #[tokio::test]
    async fn a_failing_index_call_is_contained_in_the_task() {
        let inner = Arc::new(RecordingBackend { fail_index: true, ..Default::default() });
        let backend = inner.clone() as Arc<dyn SearchBackend>;
        let client = client().await;
        ProjectIndexer::new(&backend, ChunkDefaults::default())
            .on_write("proj", "/a.md", "hello", client.meta.clone())
            .await
            .expect("a backend error must not panic the task");
        assert_eq!(inner.calls().len(), 1);
    }

    #[tokio::test]
    async fn on_mode_change_to_none_wipes_and_starts_nothing() {
        let (backend, rec) = recording();
        let client = client().await;
        let started = ProjectIndexer::new(&backend, ChunkDefaults::default())
            .on_mode_change("proj", IndexMode::Bm25, IndexMode::None, client, ".mcp_trash")
            .await
            .expect("the wipe must succeed");
        assert!(!started, "none must not start a reindex");
        assert_eq!(rec.calls(), vec!["delete_all proj"]);
    }

    #[tokio::test]
    async fn on_mode_change_to_an_active_mode_wipes_then_backfills() {
        let (backend, rec) = recording();
        let client = client().await;
        client.write_text_atomic("/a.md", "alpha").await.expect("seed");
        client.write_text_atomic("/b.md", "beta").await.expect("seed");

        let started = ProjectIndexer::new(&backend, ChunkDefaults::default())
            .on_mode_change("proj", IndexMode::None, IndexMode::Bm25, client, ".mcp_trash")
            .await
            .expect("the transition must succeed");
        assert!(started, "an active mode must start a reindex");

        // The backfill is a detached task, so wait for it rather than assume it ran.
        let calls = wait_for(&rec, 3).await;
        assert_eq!(calls[0], "delete_all proj", "the wipe comes first");
        assert!(calls.iter().any(|c| c.contains("index proj /a.md 'alpha'")), "{calls:?}");
        assert!(calls.iter().any(|c| c.contains("index proj /b.md 'beta'")), "{calls:?}");
    }

    #[tokio::test]
    async fn the_same_mode_twice_touches_nothing() {
        let (backend, rec) = recording();
        let client = client().await;
        let started = ProjectIndexer::new(&backend, ChunkDefaults::default())
            .on_mode_change("proj", IndexMode::Both, IndexMode::Both, client, ".mcp_trash")
            .await
            .expect("a no op must succeed");
        assert!(!started);
        assert!(rec.calls().is_empty(), "no wipe, no reindex: {:?}", rec.calls());
    }

    /// A binary file has no text to index, so the pass skips it instead of
    /// storing the replacement characters of a lossy decode.
    #[tokio::test]
    async fn full_index_skips_a_non_utf8_file() {
        let (backend, rec) = recording();
        let client = client().await;
        client.write_text_atomic("/good.md", "readable").await.expect("seed");
        client.write_bytes_atomic("/bad.bin", &[0xFF, 0xFE, 0x00]).await.expect("seed");

        full_index(&backend, "proj", &client, ".mcp_trash", ChunkDefaults::default())
            .await
            .expect("the pass must succeed");
        let calls = rec.calls();
        assert_eq!(calls.len(), 1, "only the readable file is indexed: {calls:?}");
        assert!(calls[0].contains("/good.md"), "{calls:?}");
    }

    /// A file move must index the destination, by reading the bytes back.
    #[tokio::test]
    async fn index_tree_indexes_a_single_file_from_the_volume() {
        let (backend, rec) = recording();
        let client = client().await;
        client.write_text_atomic("/moved.md", "arrived").await.expect("seed");

        index_tree(&backend, "proj", "/moved.md", &client, ".mcp_trash", ChunkDefaults::default())
            .await;
        let calls = wait_for(&rec, 1).await;
        assert_eq!(calls, vec!["index proj /moved.md 'arrived'"]);
    }

    /// A tree move or copy must reach every file at every depth, not just the root.
    #[tokio::test]
    async fn index_tree_indexes_every_file_of_a_subtree() {
        let (backend, rec) = recording();
        let client = client().await;
        client.write_text_atomic("/dst/a.md", "alpha").await.expect("seed");
        client.write_text_atomic("/dst/deep/b.md", "beta").await.expect("seed");

        index_tree(&backend, "proj", "/dst", &client, ".mcp_trash", ChunkDefaults::default()).await;
        let calls = wait_for(&rec, 2).await;
        assert!(calls.iter().any(|c| c.contains("index proj /dst/a.md 'alpha'")), "{calls:?}");
        assert!(calls.iter().any(|c| c.contains("index proj /dst/deep/b.md 'beta'")), "{calls:?}");
    }

    /// A binary that lands at the destination is skipped, exactly as a written one is.
    #[tokio::test]
    async fn index_tree_skips_a_non_utf8_file() {
        let (backend, rec) = recording();
        let client = client().await;
        client.write_text_atomic("/dst/good.md", "readable").await.expect("seed");
        client.write_bytes_atomic("/dst/bad.bin", &[0xFF, 0xFE, 0x00]).await.expect("seed");

        index_tree(&backend, "proj", "/dst", &client, ".mcp_trash", ChunkDefaults::default()).await;
        let calls = wait_for(&rec, 1).await;
        assert_eq!(calls.len(), 1, "only the readable file is indexed: {calls:?}");
        assert!(calls[0].contains("/dst/good.md"), "{calls:?}");
    }

    /// A path that does not exist yields no index call, which is what a failed
    /// move or copy must leave behind.
    #[tokio::test]
    async fn index_tree_on_a_missing_path_indexes_nothing() {
        let (backend, rec) = recording();
        let client = client().await;
        index_tree(
            &backend,
            "proj",
            "/nowhere.md",
            &client,
            ".mcp_trash",
            ChunkDefaults::default(),
        )
        .await;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(rec.calls().is_empty(), "{:?}", rec.calls());
    }

    /// The barrier in `after_move`, pinned: a path that is both cleared and
    /// re-indexed must see its delete STRICTLY before its index call. Both hooks
    /// detach, so an unordered version can land the delete last and drop the
    /// chunks of a file that still exists.
    #[tokio::test]
    async fn after_move_clears_a_path_before_reindexing_it() {
        let (state, client, rec) = indexing_state().await;
        client.write_text_atomic("/dst/a.md", "arrived").await.expect("seed");

        let displaced = vec!["/dst/a.md".to_string(), "/dst/gone.md".to_string()];
        after_move(&state, crate::tools::testkit::MOUNT, "/src", &displaced, "/dst", &client).await;

        let calls = wait_for(&rec, 3).await;
        let vol = crate::tools::testkit::MOUNT;
        let deleted = calls
            .iter()
            .position(|c| c == &format!("delete {vol} /dst/a.md"))
            .unwrap_or_else(|| panic!("the clear must have run: {calls:?}"));
        let indexed = calls
            .iter()
            .position(|c| c.starts_with(&format!("index {vol} /dst/a.md")))
            .unwrap_or_else(|| panic!("the re-index must have run: {calls:?}"));
        assert!(deleted < indexed, "the clear must precede the re-index: {calls:?}");
        assert!(
            calls.contains(&format!("delete {vol} /dst/gone.md")),
            "a path with no counterpart must still be cleared: {calls:?}"
        );
    }

    // ── fixtures ────────────────────────────────────────────────────────────

    /// An `AppState` whose search backend is the recorder and whose project has
    /// an active mode, so the `after_*` hooks actually fire.
    async fn indexing_state() -> (Arc<AppState>, Arc<VolumeClient>, Arc<RecordingBackend>) {
        let (backend, rec) = with_delete_delay(std::time::Duration::from_millis(150));
        let h = crate::tools::testkit::harness_with_search(|_| {}, Some(backend)).await;
        let state = h.state.clone();
        let client = h.client().await;
        state
            .admin
            .set_index_mode(crate::tools::testkit::MOUNT, IndexMode::Bm25)
            .await
            .expect("the mode must be settable");
        // The harness owns the temp dir; leaking it keeps the volume alive for the
        // length of the test, which is what a fixture is for.
        std::mem::forget(h);
        (state, client, rec)
    }

    /// A volume client over a temp dir, to drive `full_index` against real files.
    async fn client() -> Arc<VolumeClient> {
        let h = crate::tools::testkit::harness().await;
        let c = h.client().await;
        // The harness owns the temp dir; leaking it keeps the volume alive for
        // the length of the test, which is what a fixture is for.
        std::mem::forget(h);
        c
    }

    /// Poll until the recorder has at least `n` calls, then return them.
    /// Fails the test rather than hanging when the detached task never runs.
    async fn wait_for(rec: &Arc<RecordingBackend>, n: usize) -> Vec<String> {
        for _ in 0..200 {
            let calls = rec.calls();
            if calls.len() >= n {
                return calls;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        panic!("timed out waiting for {n} backend calls, saw {:?}", rec.calls());
    }
}
