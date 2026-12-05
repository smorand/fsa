# SPEC-0130: the converted text lives in the metadata, not in a `.md` file

Status: specified
Nature: FEAT (behavior change). Approved by the owner in conversation: "la version convertie est uniquement des metadata, et ce sont ces metadata qui servent pour le moteur de recherche & co". Decisions approved: D1, D2, D3 below.

## Context
A conversion (`core/fs_ops.rs` `write_companion`, `rebuild_companion`, `fs.documentize`, the `trigger_documentation_service` flag, the doco poller `conversion_poller.rs`, the scheduler `search/derived/conversion.rs`) writes `<document>.md` next to the source and records its origin in the volume table `companion_origin` (SPEC-0113). The same text is also stored as the document artifact set text blob (`doc_artifact_sets`, `artifact_text_sha`, read by `tools::artifacts::document_view`); both point at one content addressed blob. The `.md` plays three roles today: cache of `fs.extract_text` (docs/extract.rs `companion_path`), content the search indexer reads (`search/indexer.rs` `index_companion`, `follow_source`), proof of freshness plus no clobber of a hand edited file (`converted_origin`).

## Requirements
- FR-1 A conversion writes NO `.md` file. The converted text, images, tables and headings live only in the artifact set (metadata). Freshness is decided from the artifact set (source sha256 of the set against the current node), no companion file and no `companion_origin` row for new conversions.
- FR-2 `fs.extract_text` on a converted document returns the metadata text first (no file read); a document never converted keeps the built in extraction as before.
- FR-3 Search (BM25, vectors, chunk sets, `search.query`, `search.chunks`, `search.documents`, `search.images`, `fs.get_vectors`, `fs.recalculate` kinds search_index and chunks) indexes the converted text FROM THE METADATA, keyed by the SOURCE document path. Results name the source path (the pptx), never a `.md`. A change of the source reruns conversion then reindexing (settle delay rules of SPEC-0100 unchanged). Deleting, moving, copying, trashing or restoring a document keeps its metadata and index consistent (artifacts already follow the document, SPEC-0105; extend the index follow rules to the source path).
- FR-4 `fs.documentize` and the `trigger_documentation_service` flag of `fs.write_bytes` (and REST upload) return the SOURCE path and the number of characters of the converted text (plus `converting` when deferred by an async doco converter), no `md_path`. Tool descriptions, `TOOL_CONTRACT.txt`, golden and docs updated deliberately.
- FR-5 `fs.grep` and `fs.read` stay file only (D2): they do not see converted text. `search.*` and `fs.extract_text` and the File metadata screen are the readers of converted text.
- FR-6 Doco async poller and doco sync service write the artifact set only (no file), then trigger the same reindex.
- FR-7 Migration (D1): at server start (once, recorded so it never reruns, idempotent) every `companion_origin` row whose `.md` still has the recorded md sha (untouched companion) has its file removed (through the normal delete path, so blob refcounts and quota are correct, never the trash) and its row dropped; a companion edited by hand (sha differs) is KEPT as an ordinary file and its row dropped; the artifact set text must already exist, else the file is kept and the case logged. Report counts in the server log. Tests prove: untouched removed, edited kept, missing artifact text kept, rerun is a no op.
- FR-8 The explorer folds nothing anymore: remove the companion folding and the `Show the converted Markdown files` toggle from `web/assets/js/explorer.js`; the Preview icon of a convertible document shows its metadata text (call the existing metadata text view) when a conversion exists, else the usual preview. `file_metadata_screen` unchanged except wording.
- FR-9 Non regression: the search of a converted document finds it before (companion) and after (metadata) with the same query in a test (E2E with the fake converter stand in already used by conversion_e2e / archive tests). Existing converter, doco and poller tests are updated, each change argued in the commit message; the frozen tool contract changes only for FR-4 descriptions.

## Out of scope
`fs.grep` over metadata; changing `fs.extract_text` for never converted documents; conversion of audio/video beyond what already exists.

## Auto decisions
- AUTO-003 migration runs at boot after the admin store opens, one marker row in `server_setting`-like storage is NOT used: idempotency comes from removing the `companion_origin` rows themselves.
