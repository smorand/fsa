# Architecture

Three client facing surfaces, one engine, one storage layer. Nothing above
`core::fs_ops` holds filesystem logic, which is why the MCP tools and the REST
plane can never disagree.

```text
   MCP client              REST client / browser            git CLI
       |                          |                            |
 POST {mcp_path}          /api/fs/**   /api/docs        /git/{mount_id}/**
       |                          |                            |
+------v--------------------------v----------------------------v-----------+
| axum router (app::build)                                                 |
|   bearer JWT -> person; public: /health, /api/swagger.json, /api/docs     |
+------+--------------------------+----------------------------+-----------+
       |                          |                            |
+------v---------+     +----------v-----------+     +----------v---------+
| mcp::server    |     | api::dataplane       |     | git::http          |
| 140 tools      |     | REST routes          |     | smart protocol v0  |
+------+---------+     +----------+-----------+     +----------+---------+
       |                          |                            |
       +------------+-------------+                            |
                    |                                          |
           +--------v---------+                     +----------v---------+
           | core::fs_ops     |                     | git::repo          |
           | core::diff docs::*|                    | git::odb, git::db  |
           +--------+---------+                     +----------+---------+
                    |                                          |
        +-----------v------------------------------------------v----------+
        | storage: VolumeClient (MetaBackend + BlobBackend), AdminBackend  |
        | RelationalMetaStore | LocalBlobStore / S3BlobStore | Relational- |
        | AdminStore                                          | ...        |
        +-----------+------------------------------------------+----------+
                    |
        +-----------v------------------------------------------------------+
        | storage::rel: RelationalDb / RelationalTx + Dialect              |
        | SqliteRelationalDb | PgRelationalDb                              |
        +------------------------------------------------------------------+
```

## Storage model

A volume is a pair: a metadata tree in a relational database and content addressed
bytes in a blob store. The two are bound by `storage::volume::VolumeClient`.

| Table | Where | Columns |
|---|---|---|
| `nodes` | `state/volumes/{project}.db`, or one shared database | `volume_id` + `path` (PK), `parent`, `name`, `kind` (dir/file), `size`, `mode`, `mtime`, `ctime`, `atime`, `sha256` |
| `blob_refs` | same db | `volume_id` + `sha256` (PK), `refcount`, `size` |
| `project`, `project_member` | `state/admin.db`, or one shared database | ACL registry, all identities normalized caseless |

Rules that the on disk contract depends on (`storage/meta.rs`,
`storage/volume.rs`):

* **Content addressing.** A file node stores the sha256 of its bytes; the bytes
  live once per distinct sha in the blob store. Two identical files share one
  blob.
* **An empty file stores no blob.** `sha256` is NULL, `size` is 0, and a read
  short circuits to an empty vector. Nothing is written to the blob store.
* **Copy is metadata only.** `copy_file` inserts a node pointing at the same sha
  and increments the refcount. No byte is moved, whatever the file size.
* **GC at refcount 0.** `put_file`, `delete_file` and `remove_subtree` decrement
  the refcount inside the same transaction and return the sha that reached 0;
  `VolumeClient` then deletes exactly that blob. A blob is never deleted while
  another node references it.
* **Overwrite preserves `ctime`.** `put_file` reads the previous row and reuses
  its `ctime`, so only `mtime` and `atime` move.
* **Local blob layout: `{infra.blob.dir}/{bucket}/{sha[..2]}/{sha}`** where
  `bucket` is `{bucket_prefix}{project_id}`. The two character shard directory is
  part of the cross implementation contract, not an implementation detail.
* **S3 layout: one bucket per volume (`mcpfs-{project_id}` by default), object
  key = the sha256**, path style addressing forced because MinIO requires it.
* **Git objects share the bucket** under the key `git:{sha}`, holding the
  canonical `{type} {len}\0{payload}` bytes. A sha256 is plain hex, so the prefix
  makes a collision impossible. See `.agent_docs/git.md`.
* **Orphan sweep, once a day per project (SPEC-0034, 2026-10-16).** A crash or
  database error between a blob's write and its metadata transaction can leave
  bytes nothing references. The purge cycle lists each project's bucket and
  deletes, strictly older than 24 hours, a content blob with no `blob_refs`
  row, an `export:{token}` zip with no `export_links` row, and a local
  `.tmp-*` leftover; `git:` keys are excluded on purpose (git's own
  reachability rules apply). Each candidate is re-checked, age and reference,
  right before its delete, since a write can land between the listing and the
  delete. A circuit breaker holds back every content blob of a project (export
  zips and temp files are unaffected) when the qualifying count exceeds
  max(1, floor(10% of that project's listed content blobs)), counted in
  `CycleSummary::orphan_breakers_tripped`. The schedule (last sweep per
  project) lives in memory on `StoreManager`, so it resets with the process.

## Project usage (SPEC-0020, 2026-10-12)

`volume_usage` (`volume_id` PK, `used_bytes`) holds a project's usage: the sum of the
declared sizes of its files, trashed files included (trash is a rename), each path once even
when content is shared. `put_file` adds `size - old_size`, `delete_file` subtracts the size,
`remove_subtree` the sum of its files, each in its own node transaction; `rename` changes
nothing. Export zips, git objects and artifact blobs are not nodes, so not usage.

* **Derived data.** A missing row (a volume written before the table existed) is rebuilt by
  `MetaBackend::used_bytes` from `SUM(size)` over the volume's files, in one transaction, at
  `RelationalMetaStore::open` and on read. An update that finds no row is a no-op: the
  backfill reads `nodes`, which already holds it. Dropping the table loses nothing.
* **Read.** `quota::used_bytes` takes the volume's admission lock (`VolumeClient::admission`,
  one tokio mutex per cached client) then reads one row. `admin.get_project_quota` and
  `GET /api/admin/projects/{project_id}/quota` call `tools::admin::get_project_quota`.
* **Disk usage read (2026-10-22, SPEC-0047).** `admin.get_project_disk_usage` and `GET
  /api/admin/projects/{project_id}/disk-usage` call `tools::admin::get_project_disk_usage`:
  cap check, `reader_project` gate (shared with the quota read), trash row backfill, then
  `quota::disk_usage`, which holds `VolumeClient::admission` while it reads the counter and
  runs `RelationalMetaStore::largest_files` (count, cutoff size, rows at least that big, all in
  one transaction). The order of equal sizes is decided in Rust (UTF-8 byte order), because
  text collation differs per engine. A trashed file's original path is its flat trash entry
  `/<trash_dir>/<stamp>__<flat>` row plus the rest of the path. No index: top N scan,
  O(n log k). The default trash directory is `.mcp_trash`.
* **Case exact subtree selection (2026-10-23, SPEC-0050).** A path and everything below it is
  selected by `SubtreeMatch` (`storage/meta.rs`), never by a bare `LIKE`: the escaped `LIKE` narrows
  the rows, a substring equality (`substr(col, 1, n) = prefix`, `n` counted in characters)
  decides, letter case included. SQLite's `LIKE` folds ASCII case, so `/video/%` alone also selected
  `/Video/x` and a permanent delete, a move, a copy, a glob or a trash listing of one reached the
  other (BL-0072). The git abbreviated hash `LIKE` is untouched.
* **Folder usage read (2026-10-22, SPEC-0049).** `admin.get_project_folder_usage` and `GET
  /api/admin/projects/{project_id}/folder-usage` call `tools::admin::get_project_folder_usage`: cap,
  `reader_project` gate, `parse_folder` (one trailing `/` dropped, `.`/`..`/empty segments refused as typed,
  no normalization), then `quota::folder_usage`, which holds `VolumeClient::admission` while it checks the
  folder with `meta.get` and runs `RelationalMetaStore::folder_items`: one query for the file rows below the
  folder (pattern from `descendant_pattern`), one for the direct `dir` rows by `parent`, bucketed in Rust by
  the first component after the folder (whole component match, `/doc` never absorbs `/docs`), empty folders
  listed with 0, ties by path in code point order. The trash folder is an ordinary stored directory that
  the purge never removes, so it stays listed (0 bytes) after restore and purge. 100 000 files read in
  well under 5 seconds on SQLite (E2E-039).
* **Admission (2026-10-12, US-0020).** Every growing operation goes through
  `quota::admit*`: take `VolumeClient::admission`, compute the net change from the current
  sizes, check the project limit, THEN charge the session budget, and hold the lock until
  the last write landed, so two racing writes that fit alone but not together see each
  other (one refused) and usage never overshoots. A multi file operation (folder copy,
  extraction, every git apply) is admitted once for its total, all or nothing. Moves,
  trash, trash restore, git aborts and receive pack never call `admit` (DEC-009): they add
  no project bytes. A limit lowered below usage removes nothing; every positive delta is
  then refused. Fail closed: an error reading the limit or the counter refuses the
  operation rather than letting it through unchecked.
* **Gap.** Two processes sharing one PostgreSQL database can lose an update
  only during the very first backfill of a volume, if the other process writes between the
  SUM and the insert; the in process lock does not cross processes.

## Document artifacts (SPEC-0019, 2026-10-10)

The images and tables a conversion keeps live in four meta tables, every row keyed by
`volume_id`, never in `nodes`, so no file enumerator sees them (`storage/meta.rs`,
`docs/artifacts/`):

| Table | Role |
|---|---|
| `doc_artifact_current` | `(volume_id, path)` to the current `set_id` plus the `node_rev` it was built from |
| `doc_artifact_sets` | one row per set: `path`, `node_rev`, conversion text blob `text_sha`, `report`, `superseded_at` |
| `doc_images` | `seq`, caption, page, format, picture `sha256` (a counted blob ref), line position |
| `doc_tables` | `seq`, caption, row/col counts, CSV quality, cells as JSON, line position |

* **Validity token.** `nodes.rev` is a uuid restamped on every content write and move. A
  reader joins the pointer to `nodes` on `rev = node_rev`; a mismatch is `No artifacts`, so a
  changed document loses its set at once, with no write path touching artifact tables.
* **Commit.** `capture::PendingSet` is weighed and charged with the sibling before any write
  (one quota charge). The commit is one transaction: refuse when the node rev moved
  (`Document changed during conversion`), mark the previous set superseded, insert the new
  set and its rows, replace the pointer. A reader that resolved the old set keeps reading it.
* **Artifacts follow their document (SPEC-0105, 2026-11-26).** `tx_rename` (`storage/meta.rs`),
  shared by move and trash, rewrites `doc_artifact_sets.path` and `node_rev` and the pointer
  `doc_artifact_current` to the node's new `rev`, inside the rename transaction, only for a set
  whose `node_rev` equals the node's old `rev` and that is not superseded (a set a rewrite already
  invalidated stays dead). The pointer at the destination is deleted first, so an overwrite keeps
  no old pointer; the old set is then swept. Cost: three indexed statements per moved node. Trash
  keeps the sets (the trash path carries them), restore carries them back, so the sweep sees a
  matching revision. Removal for good relies on the sweep: no write path touches the artifact
  tables. A copy (`copy_artifact_sets`, one transaction) makes a new set per destination with the
  destination's revision and its own blob references; its `artifact_set_weight` (images with
  caption and OCR text, tables CSV and Markdown, headings, conversion text) is admitted with the
  file bytes (`admit_file_with` extra session bytes, `admit_paths` for a folder) so a refusal
  precedes every write. `fs_ops::move_path` refuses a move onto, into or above itself before the
  overwrite deletes the destination. No operation calls the converter; chunk sets and the audit
  log keep their rules (a restore writes no audit entry). Tests: `e2e_0105_`.
* **Per path lock.** `lock_artifacts(path)` orders overlapping conversions of one document,
  so the one committing last also wrote the sibling. Ordinary writers take no lock.
* **Sweep.** `purge::run_cycle` calls `sweep_stale_artifact_sets`: a set superseded for more
  than 600 s, or whose `node_rev` no longer matches its node, loses its rows and blob refs in
  one transaction; the blobs reaching refcount 0 are deleted after.
* The real `doc-convert` emits PNG only and deduplicates identical figures, so one picture referenced twice is one image. Manifest version 2 (below) defines the page, caption, OCR text, exact CSV and headings a converter may send; a converter that sends no manifest still gets the version 1 reading.
* **Manifest versions (SPEC-0103, 2026-10-12).** `Conversion.manifest` is the raw JSON the converter gave (a program `artifacts.json` that is not JSON becomes the marker `docs::manifest::not_json()`). `docs::manifest::parse` reads it by hand, never fails: no `version` or 1 is today's reading, 2 and newer read as 2 (newer adds `manifest version <n> is newer than supported 2`), an invalid version or a malformed manifest is ignored whole with `manifest ignored: <reason>`, a wrong typed picture `caption`, `caption_failed` or `page` is dropped with `image-<n>: invalid <field>`. Lines come after the `<N> images, <M> tables` header, manifest lines first, then per image. The conversion always succeeds. Tests: `cargo test -p fsa-core --lib -- e2e_0103_` (`docs/manifest_e2e.rs`).
* **Structure per set (SPEC-0103 US-0291, 2026-11-21).** Every external conversion stores its headings in `doc_headings` (`volume_id, set_id, seq, level, title, page`), written by `commit_artifact_set` and deleted with the set by the sweep: a version 2 manifest's valid `headings` (even an empty list, then nothing is derived), else `docs/artifacts/headings.rs::derive` (fence aware, the chunking heading rule, titles over 1 000 characters dropped). At most 10 000 are kept. A version 2 manifest adds `metadata: 0 images with OCR text, 0 tables with exact CSV, <h> headings` right after the header and heading lines last (`heading <i>: invalid`, at most 100, `heading lines over 100 dropped: <n>`, `headings over 10000 dropped: <n>`, derived overflow only for version 2). No manifest or version 1: no metadata line. The built in extraction stores no structure.
* **OCR text per image (SPEC-0103 US-0292, 2026-11-23).** A version 2 manifest picture's `ocr_text` (at most 100 000 `chars()`) is stored in the nullable `doc_images.ocr_text` (additive `ColumnMigration`) and charged to the storage quota; empty or null is none. Picture lines in order: `caption unavailable`, `not an object` / `invalid <field>` (`ocr_text`, `ocr_failed` included), `OCR text too long` (no text kept), `OCR unavailable` (`ocr_failed`, the text is kept if both). A picture not kept (`picture unavailable`, unsupported format) gets only its own line and no OCR count. The `metadata:` line counts the kept images with a text. Version 1 manifests ignore both OCR fields. OCR text is not in the conversion text, view or search; no read tool yet (BL-0167).

## The relational layer

Every store speaks `storage::rel::RelationalDb` rather than a driver, so the metadata
tree, the ACL registry, the git index and the OAuth store each run on SQLite (default)
or PostgreSQL, chosen per store in the config. Full reference in
[`backends.md`](backends.md).

```text
RelationalMetaStore  RelationalAdminStore  RelationalGitDb  RelationalOAuthPersistence
         |                   |                   |                    |
         +---------+---------+---------+---------+--------------------+
                   |  RelationalDb (dyn) + Dialect
     +-------------+--------------+----------------+
     |                            |                |
SqliteRelationalDb        PgRelationalDb
(serialized, actor)       (sqlx pool)
```

Three properties matter above the layer:

* **A transaction is an owned handle.** `db.begin()` returns a `Box<dyn RelationalTx>`;
  `commit()` consumes it and a drop rolls back. Not a closure, because a closure cannot
  carry a value out and is unusable across these call sites.
* **`run_retrying` is opt in and asserts idempotence.** It re runs the whole closure on a
  transient failure (up to `MAX_TX_ATTEMPTS`, 3). Work that touches state outside the
  transaction must use `begin()` instead. See `backends.md`.
* **`volume_id` scopes every row.** One shared PostgreSQL database holds
  every volume, so `volume_id` is the first key column of `nodes`, `blob_refs` and the
  `git_*` tables and belongs in every `WHERE` clause. Under SQLite it is constant per
  file, so that deployment keeps one file per volume.

`storage::RelationalRegistry` opens one pool per distinct backend, dsn and schema triple
and shares it process wide, so pointing all four stores at one dsn uses one pool. SQLite
is excluded from that sharing: each file keeps its own serialized connection.

## Write, read, delete end to end

Write (`fs.write` and every edit tool through `fs_ops::commit`):

1. Normalize the path, then the no clobber check (`ERR_NO_CLOBBER` when the file
   exists and `overwrite` is false).
2. If the file exists: read guard (`ERR_EDIT_WITHOUT_PRIOR_READ`), then compute
   the unified diff that the result carries.
3. `quota::admit_file` (SPEC-0020, 2026-10-12): under the volume's admission
   lock, refuse with `ERR_PROJECT_QUOTA_EXCEEDED` (HTTP 507) when the net change
   (new size minus the path's current size) would push `volume_usage` over the
   project limit, then charge the session write quota (`ERR_WRITE_QUOTA_EXCEEDED`).
   Project check first, so a refusal charges no session budget. The lock is held
   until the write landed. The limit is read through the admin store attached
   with `SafetyManager::attach_limits` (composition root); unattached means no limit.
4. `create_parents` walks the parent chain, inserting missing directories.
5. `VolumeClient::write_bytes_atomic`: hash the bytes, `blob.put` (a temp file
   plus rename locally, so a reader never sees a partial blob; a put of an
   existing sha is a no op), then `meta.put_file`, then GC the sha that the
   overwrite orphaned.
6. Record the path as read (a fresh write satisfies the guard for a follow up
   edit) and append an audit entry.

Read (`fs.read` and friends): `meta.get` for the node, then `blob.get` with an
optional byte range. A NULL sha yields empty content. Text reads go through
`String::from_utf8_lossy`, so a binary file never fails a read, it comes back
lossy (use `fs.read_bytes` for exact bytes).

Delete (`fs_ops::delete_path`): a directory needs `recursive`. Soft delete is the
default: the node is renamed to `/{safety.trash_dir}/{epoch_ms}__{flattened
path}`, which keeps the blob and its refcount untouched. A hard delete
(`trash=false`) requires `safety.allow_hard_delete` on the server, otherwise
`ERR_NOT_SUPPORTED`; it removes the nodes and deletes every blob whose refcount
reached 0.

Soft delete and the purge sweep move the node and write its `trash_entries` row in ONE
transaction (`MetaBackend::rename_into_trash`, SPEC-0044, 2026-10-19), so a crash never leaves a
trashed file untracked; `rename_with_collision_retry` calls it once per `dst`/`dst~n` attempt and a
refused attempt rolls back both. `record_trash_entry` is `#[cfg(test)]` (fixtures only) and a
structural test (DT-001) fails if production code calls it. The lazy backfill (FR-NEW-011) remains
for legacy untracked nodes.

## Project removal (SPEC-0024, 2026-10-13)

`purge::remove_project` is the ONE permanent removal, called by `admin.delete_project`
(`mcp/server.rs`) and by the grace period purge (`purge::sweep_grace_period`, from the
background loop in `app.rs` and the `purge` CLI verb). Steps, in order:

1. `StoreManager::teardown_volume`: every metadata row of the volume (US-0025).
2. `SearchBackend::delete_all(project_id)` when a search backend is configured: drops the
   Tantivy directory and its cache entry, the cached sqlite-vec rows, the PostgreSQL
   `search_fts`/`search_chunks` rows. Without it a project recreated under the same id
   found the old content through `search.query` (CWE-226).
3. `GitRepoStore::purge_repo` when `git.enabled`.
4. `AdminBackend::delete_project`, last, so a failure at any step leaves the project
   listed and deletable again; every step is idempotent, a retry completes it.

Never add a store wipe to one caller only: add it to `remove_project`. Soft delete
(`soft_delete_project`) wipes nothing, so `admin.undelete_project` restores the trash,
artifacts and index unchanged. The `purge` CLI verb builds its search backend with
`search::build_backend` for the grace sweep. Tests: `tools/project_removal_e2e.rs`.

## Derived data rebuilds (SPEC-0100, 2026-11-21)

A write does not index its file at once any more: the write hooks of `search/indexer.rs`
hand the path to `search::derived::Scheduler`, reached through the `ScheduledBackend`
decorator `app.rs` builds around the search engine. The scheduler keeps waiting and
running jobs in memory (one async mutex, one dispatcher task) and mirrors each job in the
admin table `derived_job`; a rebuild starts when the file has been quiet for
`search.settle_delay_seconds` and stores its result only if the file did not change
meanwhile (guarded update). `fs.recalculate` asks a rebuild now, `fs.list_derived_jobs`
lists the jobs; both MCP only (DEC-012). `fs.recalculate` of kind `chunks` (SPEC-0101 US-0282)
cuts one chunk set at once through a job of that kind in the same scheduler (own key, own slot); kind `conversion` (SPEC-0113) converts a source again and replaces its companion, images and tables. Details: `.agent_docs/search.md`, "Rebuild scheduler".

Since SPEC-0101 (US-0280, 2026-11-22) a rebuild first cuts every chunk set of the file (meta
store `chunk_sets`/`chunks`, volume scoped), indexes the default set's chunks, then writes the
sets one transaction each, each write behind the stale guard: a failed or discarded rebuild
leaves both the previous sets and the previous entries. A file no longer text loses its sets
unless it is a converted document. Details: `.agent_docs/search.md`, "The rebuild builds the sets".

## Request lifecycle

| Step | Where | Failure |
|---|---|---|
| Bearer extraction | `identity.rs`, configured header then `Authorization`, also Basic with the token as password | `ERR_UNAUTHENTICATED` |
| RS256 verification | signature, `iss`, `exp`/`nbf`, 30s leeway, identity from `username_claim`, lowercased | HTTP 401 JSON `{error, detail}` |
| Membership gate | `AppState::authorize` -> `AdminBackend::require_member` | `ERR_PROJECT_NOT_FOUND` (404) or `ERR_FORBIDDEN` (403) |
| Tool dispatch | `mcp::server::McpServer`'s `rmcp` tool router (`#[tool_router]`/`#[tool]`) | unknown tool: JSON-RPC `-32602` |
| Argument parsing | `rmcp`'s `schemars`-derived `Parameters<T>` structs, one per tool, deserialized straight from the JSON-RPC params; every `#[tool]` method passes typed fields directly into the engine function it calls (no `Args`/JSON accessor layer in production) | `ERR_INVALID_ARGUMENT` (400) |

The MCP endpoint is the only guarded route on the JSON-RPC side; `/health` and
the OpenAPI pair are public by design. The REST plane verifies the bearer per
request in `dataplane::guarded`, and the git routes have their own gate (see
`.agent_docs/git.md`). A tool failure is a *result* carrying `isError`, not a
JSON-RPC error: only an unknown tool or an unknown method is a protocol error.

**Served tool set (2026-10-14, SPEC-0027 US-0030).** `McpServer::new` removes
every `git.*` route (`git.auth*` and `git.pr_*` included) when `git.enabled` is
false and every `search.*` route when `search.enabled` is false, so `tools/list`
omits them and `tools/call` answers `-32602` `tool not found` before any handler
runs. Membership never gated git on its own (CWE-284: any member could clone and
push with git off). Counts: 82 by default, 136 with git, 140 with git and
search. The static `McpServer::tool_router()` is still the full catalog the
golden contract and `/api/swagger.json` read; do not filter it. A test that
calls a git or search tool over MCP must enable the flag in its config.
Tests: `tools/tool_surface_e2e.rs`.

**MCP transport (rmcp 3.5.0, SPEC-0013).** `app::build` mounts `rmcp`'s
`StreamableHttpService` over `mcp::server::McpServer` at `mcp_path`, configured
with `LocalSessionManager` + `legacy_session_mode: true`. Two real, observed
behaviors to know before touching this:
* `initialize` is genuinely mandatory. A bare `tools/call`/`tools/list` with no
  prior `initialize` on a fresh connection gets **HTTP 400** (it was 422 up to rmcp 3.5, changed by rmcp 3.9, 2026-11-09, BL-0138), plain-text body
  `"Bad Request: Session ID is required"` (`"Unexpected message, expect initialize request"` up to rmcp 3.5) — not a JSON-RPC envelope.
  This is rmcp's own behavior under this session-manager pairing, empirically
  verified against the real crate source (not assumed from docs); see the
  SPEC-0013 drift directory for the full investigation.
* Once initialized, a plain tool call's response stays **`text/event-stream`**
  (SSE), same as before the migration — `rmcp`'s JSON-default framing mode is
  only reachable in a *stateless* configuration incompatible with mandatory
  `initialize`, so that particular declared break never materializes in this
  server's actual shipped behavior.
* `crates/agent/src/mcp.rs`'s client performs `initialize` + `notifications/
  initialized` before its first real call, matching this.

## Safety contract (`safety.rs`)

Session state is in memory, keyed `(person, project_id)`, so it resets on restart
and never leaks across callers.

| Rail | Behaviour |
|---|---|
| Path normalization | NUL byte rejected; a relative path becomes absolute; `..` is normalized away so traversal is contained rather than rejected (`/../../etc/passwd` becomes `/etc/passwd`, still inside the volume) |
| Read before write | an edit of an existing file needs a read of that exact path in this session; a write records the read; disabled with `safety.read_guard: false` |
| Write quota | `safety.write_quota_bytes` per session, charged before the write; a rejected write consumes nothing |
| Audit | ring buffer of 500 entries per session (`timestamp`, `op`, `path`, `detail`), served by `fs.audit_log` |
| Trash | `/{trash_dir}/{epoch_ms}__{path with / replaced by __}` |

## Concurrency

* **SQLite: one connection per database**, wrapped in a mutex, opened with
  `journal_mode=WAL`, `busy_timeout=5000`, `foreign_keys=ON`. Every access runs
  in a transaction (commit on `Ok`, rollback on `Err`) inside
  `tokio::task::spawn_blocking`, so a request thread never blocks on the db and
  "database is locked" cannot happen from within the process. A transaction is driven
  by a short lived actor holding the lock for its whole life, because a
  `rusqlite::Transaction` borrows its `Connection` and a `MutexGuard` is not `Send`, so
  it cannot be held across an `.await`.
* **PostgreSQL: a real connection pool** (`pool.max_connections`,
  `pool.acquire_timeout_secs`), so writes run concurrently instead of serialized. That
  makes two failures newly possible which SQLite could not produce: a serialization
  conflict and a deadlock victim. Both are marked `retryable` and are re run by
  `rel::run_retrying`, which is why work wrapped in it must be idempotent.
* **`StoreManager` caches one `VolumeClient` per project** behind a tokio mutex;
  the first access provisions the blob bucket.
* **Git**: one `GitRepoEntry` per project, `git2::Repository` behind a mutex
  because it is `Send` but not `Sync`, plus a dedicated `write_lock` held for a
  whole push. libgit2 work runs on the blocking pool.
* The safety manager uses a plain `std::sync::Mutex`: the critical sections are
  pure map updates with no await inside.

## Error logging split

`errors.rs` maps each `ERR_*` to an HTTP status; `logging.rs` uses that mapping as
the classifier. A `ToolError` below 500 (unauthenticated, forbidden, not found,
project not found, no clobber, out of bounds, invalid argument) is an expected
client caused outcome: logged once at INFO, concise, no context dump. Everything
else, including `ERR_INTERNAL_ERROR` and anything that is not a `ToolError`,
stays at ERROR with the full message. A misbehaving client therefore cannot flood
the log, and an ERROR line is always worth reading. Logs go to stderr so stdout
stays usable for `fsa token`.

Wired at both doors (SPEC-0088, 2026-11-10): `mcp::server::to_call_result` calls
`logging::log_tool_failure(tool, &e)` for every failed tool call and `api::dataplane::error_response`
calls `log_tool_failure("rest", err)`, so a refusal leaves one INFO line (a 5xx stays ERROR). The line
carries the error display only, never an argument, token or password. Before this the classifier had
no production caller and nothing was logged.

Every `ERR_*` code has an explicit HTTP status (see `ToolError::http_status`). The
reference mapped six codes and defaulted the rest to a generic 400, so a spent
quota, an edit without a prior read, an ambiguous match and an unsupported format
were indistinguishable by status. Here they are 429, 428, 409 and 501 respectively,
and `ToolError::is_client_error` tells the logging layer whether a failure was the
caller's fault, so a 4xx stays concise and monitoring is not paged for it.

### Transient database failures

A remote database adds failure modes an in process SQLite call could not have: a
serialization conflict, a deadlock victim, a pool timeout and a dropped connection. These
carry no new `ERR_*` code, so the code list did not grow for them (it is 16 today, after
`ERR_PASSWORD_REQUIRED` and `ERR_PROJECT_QUOTA_EXCEEDED`). Instead `ToolError` has a
`retryable` flag, set by `mark_retryable()` at the driver boundary, and
`rel::run_retrying` is the only thing that reads it.

The reason it is a flag and not a code: whether a failure is worth retrying is orthogonal
to what a client should be told. A caller still sees `ERR_INTERNAL_ERROR`, because a
conflict the server already retried three times is a server problem, not something the
caller can fix by changing the request. The message names the real cause, so a pool
timeout never reads as a generic SQLite failure.
## S3 blob client and the OS trust store (SPEC-0059, 2026-10-29)

`S3BlobStore::new` hands the SDK an explicit HTTP client chosen by endpoint scheme. The SDK
default client loads the operating system root certificates and asserts (debug and test
builds) that one parsed, so a locked or slow keychain made a plain `http://` MinIO build
panic or wait. `http://` now uses an empty trust store (no TLS, nothing to trust); `https://`
and the empty (AWS) endpoint use the OS store, probed once per process, and fall back to an
empty root set when it is unusable, so the first request fails instead of the constructor.
Certificate verification is never switched off. Tests run each case in a child process
because the SDK loads the roots once per process; `SSL_CERT_FILE` and `SSL_CERT_DIR` steer
the loader on every platform. Gotcha: `--ignored --exact` skips a non ignored test, use
`--include-ignored`.

## Office extraction bound (SPEC-0088, 2026-11-10)

`fs.extract_text` on a Word, Excel or PowerPoint document (`.docx`, `.xlsx`, `.xlsm`, `.pptx`,
`.pptm`, `.potx`, `.ppsx`, any letter case) refuses, with `ERR_INVALID_ARGUMENT`, a part that
declares more than 104 857 600 bytes once decoded, before decoding it; a part holding more than it
declares is refused too. One call holds at most 268 435 456 bytes of decoded parts and 268 435 456
bytes of extracted content. Parts are read in reading order, so the first refusal wins. A refused call
leaves no companion change, artifact, charge or audit line, and logs one INFO line. Test only
measurement hook: the thread local `OFFICE_HELD` in `docs/extract.rs`, read through `parts_held` and
`content_held` in `tools/archive_testkit.rs`; tests are in `tools/office_bound_e2e.rs`
(filter `e2e_0088_`, take `heavy()` first).

## PDF extraction bound (SPEC-0089, 2026-11-11)

`fs.extract_text` on a `.pdf` (any letter case, also `POST /api/fs/{mount}/extract-text`) runs
`docs/pdf_bound.rs::extract` instead of handing the file to the reader. Every stream is measured
first (inflated chunk by chunk, nothing kept), then decoded only if it fits: a stream over
104 857 600 bytes is refused with `ERR_INVALID_ARGUMENT`, `could not extract <path>: a PDF stream
decodes to more than 104857600 bytes`. Five limits, met in this order: (1) more than 1 000 000
objects; (2) one stream over 104 857 600 bytes; (3) compressed object streams over 268 435 456 bytes
in total (the load); (4) the streams one page decodes, repeats counted, over 268 435 456 bytes;
(5) extracted content over 268 435 456 bytes. The load comes first (object streams in increasing
object number), then pages in page order, then the title read, under the same limits. Membership and
`not a file` come before any of it (`prepare_extraction` is unchanged, and the cached companion
answers without reading the PDF).

How: after the load every `Filter` is moved aside ("defuse") and put back, page by page, only on the
streams the walk measured within the limits ("arm"; `Armed` defuses again on every exit, a panic
included). A colour profile or other stream the reader would inflate without needing it is replaced
by a stand in. A cross reference stream lopdf would inflate itself is measured the same way, and an
encrypted document is followed on its own path (a `/Encrypt` key that cannot be read is refused,
`pdf: ...`). A load error stays `pdf: PDF error: <e>`, a panic `pdf parser failed on this document`.

A refused call leaves no companion change, artifact, charge or audit line, and logs one INFO line (the
existing `log_tool_failure` wiring, no new call). Test only measurement hook: the thread local
`PDF_HELD` in `docs/extract.rs`, keyed by path (so three joined calls keep three figures; a cached call
leaves no entry), read through `decoded_held` and `pdf_content_held` in `tools/pdf_testkit.rs`; tests
are in `tools/pdf_bound_e2e.rs` and `api/dataplane.rs` (filter `e2e_0089_`, take `heavy()` first).

### Nesting refusals (SPEC-0092, 2026-11-11)

The walk of `docs/pdf_bound.rs` also refuses three nestings that would overflow the reader's stack,
each as `ERR_INVALID_ARGUMENT` before the reader runs: forms drawn more than 64 deep (`page <N> draws
PDF forms nested more than 64 deep`, a self drawing form included), a page tree climb past 256 page
groups for `Resources` or `MediaBox`, and a character map or code map nested more than 64 levels. They
come in the order of the page walk: the load first (SPEC-0089 limits), then per page the climb, then
each decode and draw in drawing order (a draw checks the form depth before its stream is measured; a map
is scanned after its stream limit). Membership and a cached companion still come first. A refusal leaves
no companion change (a stored companion is kept byte for byte on refresh), artifact, charge or audit
line, and logs one INFO line. The walk stops where the reader would panic (a `Tf`, `cs` or `Do` with no
name or no entry in the resources, a `Do` on a non stream, a form whose content does not parse) and the
reader then fails, contained, as `pdf parser failed on this document`; eight child process parity tests
pin each stop. The code search scan (`docs/symbols.rs`) uses an explicit stack, so a deeply nested source
is searched, never refused. Tests: `tools/nesting_e2e.rs` (filter `e2e_0092_`, `parity_`), builders in
`tools/nesting_testkit.rs`; each case that could abort runs in a child process (`in_child`).

## Document decoding apart from the request threads (SPEC-0091, 2026-11-12)

The six readers (PDF, Word, PowerPoint, Excel, HTML, CSV) decode on the blocking pool, behind
`DecodePlaces` (`docs/extract.rs`): one place per request processing thread, granted in arrival
order, owned by the `SafetyManager` so each server has its own. The place is taken on the request
side before the task is spawned and moves into it, so a request dropped while it waits never starts
a decoding, and a request dropped mid decoding (a client that gives up) leaves the decoding its place
until it ends; its result is dropped with the future, so no companion, artifact, audit line or charge
follows, and asking again decodes afresh. A reader that panics (or a runtime that shuts down) frees its
place as the task unwinds and is answered `ERR_INTERNAL_ERROR` `could not extract <path>: the document
reader stopped unexpectedly` by `prepare_extraction`, with nothing written; the request side logs the one
ERROR line (`log_tool_failure`), the decoding logs nothing. The Office readers are never wrapped in
`catch_unwind` for this; the PDF reader's own `catch_unwind` still answers `pdf parser failed on this
document`. Tests drive the stop with `DecodePlaces::inject_fault(path)` (test only, per server) in
`tools/offload_e2e.rs` (filter `e2e_0091_`).

## Platform settings and the models screen (SPEC-0102, 2026-11-22)

`settings::{store,registry,secrets,model}` own the registry on the admin store; `tools/models.rs`, `api/admin_settings.rs`
and `models_screen.rs` are three thin adapters over `settings::Registry` that add the platform admin check and the
shaping of the answer. The screen shares the token screen's anti forgery items (`pub(crate)`), each router with its own
`CsrfStore`. Search reads the default embedding model through `RegistryTargets` on every call (no cache). Detail:
`search.md` "Embedding source", `api.md`, `config.md`.
* **Exact CSV, caption and page per table (SPEC-0103 US-0293, 2026-11-23).** A version 2 manifest `tables` entry `i` applies to pipe table `seq` `i` (malformed tables count, their entry is unused). `csv` is resolved by `resolve_target` and read only from the in memory `Conversion.files` (UTF-8, at most 5 000 000 `chars()`), else the line `table-<i>: CSV unavailable`; the text is stored in the nullable `doc_tables.csv_text` (never as a file), `quality` is `exact`, the non empty `caption` replaces the Markdown one, `page` goes to the nullable `doc_tables.page` (metadata only). Charge: the exact CSV bytes replace the derived CSV length. Extra entries add `manifest lists <n> tables, the document has <m>`. Code: `docs/manifest.rs::table`, `docs/artifacts/capture.rs::table_entry`.
* **Lifecycle (SPEC-0103 US-0295, 2026-11-24).** No new mechanism: a conversion is one `commit_artifact_set` transaction that supersedes the previous set (images, tables, OCR text, CSV, headings together) or fails with nothing written; a converter failure, timeout or HTTP error happens before it, so the previous set stays. New columns read null and `doc_headings` is empty for sets stored before SPEC-0103; nothing converts at upgrade. The built in path (`PendingSet::builtin`) has no structure, no OCR and no metadata line. Session weight only: the OCR text and CSV are refused by the session write quota, not `ERR_PROJECT_QUOTA_EXCEEDED` (SPEC-0020 DEC-008; the spec E2E-075 wording says project quota, amendment pending).

## Document converters registry (SPEC-0106, 2026-11-27)

Tables `converter` and `converter_default` and the nullable `project.converter_id` live on the admin store;
the code is `settings/{converter,converter_rules,converter_store,converters}.rs` on the SPEC-0102 registry
(same record `setting_change`, same `SecretText`, same `FSA_TOKEN_KEY`). The tools (`tools/converters.rs`),
the REST routes and `/app/converters` (`converters_screen.rs`) are thin adapters, each starting with the
platform administrator check.
* **Resolution order.** `AppState::doc_service_for(mount_id)` answers the project converter, else the
  platform default, else `AppState.doc_service` (the configuration file converter, unchanged and still
  validated at start, DEC-018). It builds the service from the row at every call (`docs/resolve.rs`), never
  caches, and the caller holds the `Arc` for the whole conversion: a change applies to the next one, a
  running conversion is not affected. Program rows feed the same `CliDocService`, http rows the same `ApiDocService`.
* **Preflight.** `DocService::preflight` runs after the extension and size gates and before any write. A row
  whose secret cannot be read is built as `BrokenSecretService`, whose preflight and convert answer
  `ERR_INTERNAL_ERROR: the secret of converter '<name>' cannot be read`.
* **Redirect rule.** Every http converter, file or registry, uses `redirect::Policy::none()`; a 3xx is the
  existing `document service returned HTTP <status>` refusal.
* **Redaction.** `redact` removes the trimmed secret from the whole response body before it is cut for a
  failure text, for the registry secret and the file token. Rows expose `has_secret` only; records hold field
  names only; no input struct derives `Debug` over a secret.
* **Usage.** A project counts as using a converter whatever its `deleted_at`; a project removed for good no
  longer counts. Upgrade: `connect()` creates the tables and the column empty and writes no record (E2E-105).

## Indexing profile (SPEC-0107, 2026-11-25)

Five nullable columns of `project` (`ColumnMigration`, no new table): `chunk_strategy`, `chunk_settings` (JSON
object of the settings as requested, canonical order), `text_model_id`, `image_model_id`, `vectors_stale_at`.
Code: `settings/profile.rs` (rules, `impl Registry`), `settings/profile_store.rs` (SQL), `tools/profile.rs`
(access and loose JSON arguments), two `#[tool]` methods, `models_screen.rs::profile_section` (read only).
* **Checks in order.** Project, strategy and settings (`chunking::service::Requested::parse`, the same texts as
  `fs.create_chunk_set`), text model, image model. One transaction, one `UPDATE` of the five columns, one record
  (`set_indexing_profile`, target kind `project_profile`, field names). A set that changes nothing writes nothing.
* **Out of date.** `vectors_stale_at` is set when `text_model_id` or `image_model_id` changes (a clear included),
  never by a chunk change, and (SPEC-0108) by `admin.update_model` changing the dimension or the name of a model a profile names. A whole project recalculation that ends `done` clears it, compare and clear on the value read at its start (`JobStore::clear_stale_if`).
* **Fallback.** Text model: project, else the registry default `text_embedding`, else `search.embedding` when its
  endpoint is set (`model_id` null, `source: configuration`); image model none. A strategy change drops the old settings.
* **Delete guard.** `Registry::try_delete_model` counts `project` rows naming the model, soft removed projects included.
* **Migrate.** `migrate.rs::columns_of` appends the `ColumnMigration` columns of a table; before, `fsa migrate` copied
  neither these columns nor `index_mode`, `quota_bytes`, `deleted_at` or `converter_id`.


## Vectors per project dimension and recalculation (SPEC-0108, 2026-11-26)

* **Target per project.** `EmbedTargets::target_for(project)` and `image_target_for(project)` (`search/embedding.rs`);
  `RegistryTargets` (`settings/registry.rs`) reads the profile row and the model with its provider
  (`SettingsStore::model_with_provider`), else the server default, else `search.embedding`. The width of a profile model is
  its `dimension`; `None` means the platform width (`search.embedding.dimensions`). Two to three admin queries per index or
  query call, no cache (SPEC-0102 DEC-007).
* **Stores.** pgvector: `table_name(kind, dim, platform)`, created on first use under one in process lock, ivfflat index up to 2000
  dimensions; a write deletes the path in every table of the kind (a model change leaves no old width), a query reads the
  table of the width in force and writes nothing on SQLite (on PostgreSQL it creates the empty table). sqlite-vec: per volume
  in memory connection, `search_vec_meta` and `search_img_meta` carry a `dim` column, one `vec0` table per width.
* **Checks.** `embedding::check_vector` (length, finite, not all zero) runs after every embedding, before any write.
* **Job.** `derived_job` kind `vectors`, path `/` for a project, columns `progress_done` and `progress_total`, state
  `cancelled`. `Scheduler::start_vectors` (`search/derived/scheduler/vectors.rs`) keeps one run per project in a map, spawns a
  task that rebuilds each file with `rebuild_file` (text entries then `rebuild_images`), a stale flag per file in flight
  raised by `schedule` and `forget_path`, a cancel flag read between files and by the guard. `recover` ends running
  `vectors` rows failed and `resume_vectors` (called by `app.rs`) starts their scopes again.
* **Images.** `SearchBackend::index_images_checked`, only for engines that report mode `rag`; a converted document's
  pictures are read from the artifact set and sent as `data:image/<format>;base64,...`.

## Server settings store (SPEC-0114, 2026-11-26)

One row per section in `server_setting`, JSON of the serde struct, secrets split out and encrypted (`server_settings.rs::split_secrets`, `join_secrets`). Why JSON per section and not a row per key: lists (`doc_service.extensions`, `cli.command`) and nested blocks round trip exactly and the real `ServerConfig::check()` is the one validator (DEC-001). Why restart only: the consumers (`SafetyManager`, the search backend, the doc service) capture their section at build (DEC-004). Why `check()` and not `validate()`: `validate()` publishes the git host map (a process global); a settings change must not touch it. Why the `from_yaml_file` flag and not "no row": a programmatic configuration (tests, embedders) must never be seeded.

## doco converter, tracker and poller (SPEC-0127, 2026-12-04)

* **Client** `docs/doco.rs` (`DocoClient`: `enqueue`, `list_page`, `walk`, `status`, `result`), capped by
  `max_input_bytes`, no redirect, token only in the header, bodies quoted in errors are redacted. `walk` reads
  the list newest first and stops when every tracked id was found or a page is older than the oldest tracked
  submission (minus 120 s). A list entry has no failure reason: the poller asks `GET /jobs/{id}` for it.
  A 404 on a job status is a Failed job "job not found".
* **Service** `docs/doco_service.rs` implements `DocService`. The trait gained `submit(bytes, name, SourceRef)`
  (default `Ok(None)`): the engine (`core/fs_ops.rs::write_companion_guarded`) calls it before `convert`; an async
  doco service records the row and returns `Submitted`, the engine answers `Written::Deferred` /
  `Landing::Deferred` / `Rebuilt::Deferred`. `convert` on an async service still runs the sync flow (image search
  and the converter test need the text now).
* **Tracker** table `conversion_job` (`storage/admin.rs`, SQL in `settings/conversion_jobs.rs`): `pending`,
  `done`, `failed`, `superseded`. `claimed_by`/`claimed_at` make two servers never both fetch a result (a claim
  older than 10 minutes is taken over); `result_json` keeps the one `/result` answer (files base64) until the
  result stays until the conversion is stored as metadata. A new submission of a file supersedes its pending row in the same transaction.
* **Poller** `conversion_poller.rs`: `Poller::cycle(state, force)` is the unit (tests call it); `spawn` runs the
  loop from `app.rs`, woken by `wake()` (a process wide `Notify`) when a row is added, idle recheck every 60 s.
  The write goes through `fs_ops::rebuild_companion` with `JobCause::Manual` and a `ReadyService` that holds the
  fetched `Conversion`: same artifact set, no file (SPEC-0130), then `index_converted`. Errors that are
  `ERR_NO_CLOBBER` or `ERR_NOT_SUPPORTED` fail the row; others retry from the kept result up to 10 attempts.
* **Status** `conversion_poller::status_report` backs `GET /api/fs/{mount}/conversion-status` and the file
  metadata section; superseded rows are never reported.
* **Tests** `docs/doco_e2e.rs`, `settings/{conversion_jobs,doco_converters}_e2e.rs`, `conversion_poller_e2e.rs`,
  `conversion_ui_e2e.rs` on the stand-in service `docs/doco_testkit.rs`.
* **Gotcha** a doco that rejects a non PDF at enqueue answers 400 (a real header such as `%PDF-1.4` is needed to
  reach a Failed job). The link step may need `cargo clean -p libgit2-sys` after a Homebrew libgit2 upgrade.

## Persistent activity log (SPEC-0133, 2026-12-05)

`SafetyManager::record_audit` keeps the capped in memory session log and also hands each entry to an optional `ActivitySink` (`attach_activity`, set once at composition in `app.rs`). The production sink is `activity::ActivityWriter`: a bounded queue (10000), one background task that inserts batches of 500 in one transaction, drop oldest plus a warning when full (never blocks a request), flushed after the server drains (`SafetyManager::flush_activity`). Rows live in the admin table `activity_log(id, at, person, project, op, path, detail, source)` with indexes on `(at)`, `(person, at)`, `(project, at)`, `(op, at)`; `at` is ISO UTC with milliseconds, `id` a uuid. No file content or secret goes into `detail`: it holds sizes, destinations, `hard`, member emails, quota bytes, a job kind.

Coverage is at the engine level, so MCP, REST and the screens each leave one row: `core::fs_ops` (write, append, create_empty, edit family, apply_patch, mkdir, move, copy, delete soft and hard, write_docx, doc_service on a conversion or `deferred` for a doco job), `tools::archive` (extract_archive), `tools::trash::trash_restore_by` (every transport calls it), `tools::derived::recalculate` and `tools::recalc` (op `recalculate`, `recalculate_cancel`), git operations (existing audit calls), and `tools::admin::record_project_op` for `project.create|delete|undelete|member_add|member_remove|owner_transfer|quota|index_mode|purge_config` (called by the `*_for` engine functions and by the MCP handlers that do not go through them). `apply_patch` keeps its historical duplicate in the session log only (`record_session_audit`). A refused or failed operation logs nothing, reads are not logged, and the purge loop and the background rebuilds are not user operations.

Retention: `purge::sweep_activity` runs in every `run_cycle` (hourly by default) and deletes rows older than `safety.activity_retention_days` in batches of 5000 (`0` disables it); `setting_change` is never purged. Tests: `cargo test -p fsa-core --lib -- activity_e2e e2e_0133` (PostgreSQL variants run when `MCPFS_TEST_PG_DSN` is set and the build has `--features postgres`).

## Google sign in (SPEC-0135, 2026-12-08)

Code in `crates/core/src/accounts/google/`; the runtime half (`GoogleAuth`) lives inside `LocalAuth` (so every `AppState` test literal reaches it, `AppState` gained no field). Tests: `cargo test -p fsa-core --lib -- e2e_0135_` (`accounts/google_e2e.rs` with a fake Google on an axum port with its own RSA keys, `settings/server_settings11_e2e.rs` for the settings).

- **State**: 256 bit random, kept in memory as its SHA-256 (single use: removed at the first look whatever follows, 10 minutes, at most 2000 pending), with the PKCE verifier, the nonce, the safe `next` and the redirect URI. Bound to the browser by the cookie `fsa_google_state` (random binding, only its hash is kept, compared in constant time, `HttpOnly`, `SameSite=Lax` because the callback is a cross site navigation, `Secure` when `public_base_url` is https, `Path=/auth/google`).
- **ID token** (`oidc.rs::verify_id_token`): RS256 only (`none` and HS256 are refused before any key is looked at), key by `kid` from the Google key set (cached for the `Cache-Control` max age, bounded 0 to 24 h, default 300 s; an unknown `kid` forces one refresh, at most once per 10 s; a failed fetch fails closed and an expired cache is never used), `iss` in the two Google spellings, `aud` = client id, `exp` and `iat` judged on the server clock (`LocalAuth::now`, so tests move it) with 60 s skew, `sub` non empty, `email` valid and `email_verified` true (boolean or the text `true`), `nonce` equal for the interface flow. Domain rule: `oidc::allowed`.
- **HTTP**: one `reqwest` client, 5 s timeout (60 s under `cfg(test)`), no redirect, answers capped at 1 MiB, failure logs carry the status or the timeout flag only. Google URLs are constants; `GoogleAuth::set_endpoints` is `cfg(test)` only.
- **Accounts**: identity is the lower cased email. A local account is used as it is (MFA, roles, password untouched; the sign in goes through the existing code step when its MFA is on). Otherwise a `local_user` row with an **empty `password_hash`** (the column is `NOT NULL`, and an empty hash is read as "no password": `Accounts::check_password` judges it on the fixed hash, so it can never log in with a password), role user. `auth.admins` and the existing promotion still decide administrators; a Google sign in never opens the first administrator setup.
- **Sessions**: `local_session.via` (nullable column, `ColumnMigration`, both `storage::admin` fingerprints moved) is `google` for a session opened by Google. The layer exempts those from `auth.require_mfa` and from the one time password redirect; a Google only account sets its first password through `/app/account` with no current password (`ChangeRequest.current` is ignored when the hash is empty and the session is a Google one). Local MFA enrolment and removal still ask the current password, so a Google only account cannot enrol a local second factor.
- **Bearer** (`bearer.rs`, called by `session_layer` after the PAT branch): a token that is not `fsa_pat_` and whose payload names a Google issuer is verified like the interface one (no nonce), allowed, then the account is found or created. The layer sets `x-fsa-local-person` with kind `google` (`is_local_pat` is true for `pat` and `google`: no cookie anti forgery rule, no cookie fallback). An invalid `fsa_pat_` key never reaches this branch.
- **Activity** (`SafetyManager::record_activity`, persistent log only): `login.google` (detail `account created`, `existing account`, `second factor required`, `api, account created`) and `login.google.refused` (detail is the reason code, never a token, code or secret). A bearer token Google did not sign is only traced, so junk cannot fill the log.
- **Gotchas**: `/auth/google/start` and `/callback` are not under `/app/`, so the layer never redirects them; the `fsa_csrf` cookie is `SameSite=Strict` and is not sent on the callback, so the MFA code step after Google issues a fresh one; a refused page also clears the state cookie.
- **Known limits**: any allowed Gmail address can create an account (that is the spec; keep `allow_project_creation` in mind); while Google is unreachable and the key cache is stale, each Google looking bearer request waits for the (5 s bounded) fetch; the Google `sub` is not stored, identity is the email.


## Blocking work follows the decode ceiling (BL-0155, 2026-12-18)
`DecodePlaces::run(label, stopped, job)` (`docs/extract.rs`) is the one way to run CPU heavy work that is not a document reader: one place of the fair ceiling, `spawn_blocking`, one `ERR_INTERNAL` answer (`stopped`) if the job panics, the place free either way. Used by `fs_ops::find_definitions` and `find_references` (one place per parsed file, files with no grammar never take one), `fs_ops::write_docx` (after every refusal that needs no CPU: extension, no clobber, read before write), and `docs::zip_check::check_apart` (the OOXML header check at write, documentize, rebuild and on the cached extraction path; it uses `spawn_blocking` WITHOUT a place, because a cached extraction must answer while every place is busy, test e2e_0091_018). `ensure_well_formed` returns the bytes it was given, so an owned buffer is never copied; `write_bytes_documented` holds a borrowed slice and copies it only for an OOXML name. The signatures of `find_definitions` and `find_references` take the places (`safety.decode_places()`). Tests: `cargo test -p fsa-core --lib -- e2e_0155` (`tools/offload_e2e.rs`, module `bl0155`; `e2e_0155_009` is a timing test, run serially with `--ignored`).
