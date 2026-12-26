# fsa: File System Agentic (Rust)

## Overview
A **streamable-HTTP MCP server** exposing a **simulated
multi-project filesystem** (177 tools: 55 `fs.*`, 68 `admin.*`, 44 `git.*`, 4 `git.auth*`, 6 `git.pr_*`;
+ 7 `search.*` when search enabled),
a REST data plane at `/api/fs` with OpenAPI at `/api/swagger.json` and Swagger UI at
`/api/docs`, and an optional Git HTTP smart server at `/git/{mount_id}/` with push,
fetch and pull against any declared host (including GitHub Enterprise), a per-host
token store, a browser token screen at `/app/tokens`, and a browser screen at
`/app/deleted-projects` listing soft-deleted projects with an undelete action. A browser screen at `/app/models` lets platform administrators manage the model registry (SPEC-0102). A browser screen at `/app/file-metadata` lets a member follow the metadata of one file and recalculate it (SPEC-0111). Git tags are
supported: create (plain or annotated), delete, publish one tag, receive on fetch, pull and clone,
each change audited in one line (SPEC-0052); every due tag can be previewed then
published in one guarded push (`git.remote_push_tags`, SPEC-0054). The explorer has a selection column, a bulk bar, a folder picker and a new folder window (SPEC-0132: `web/assets/js/explorer.js`, `folderpicker.js`, REST `GET /api/fs/{mount}/selection-info` in `tools/selection_info.rs`, `mkdir` name refusals `check_folder_name`; tests `cargo test -p fsa-core --lib -- e2e_0132_`; details in `.agent_docs/screens.md`, "Explorer selection"). The seven browser screens share one page shell drawn with the app-design system (SPEC-0118, `app_shell`, assets embedded with `rust-embed` and copied by `scripts/sync-design.sh`, served at `/app/assets/`; details in `.agent_docs/screens.md`). Tooltip rule (SPEC-0131): every action carries a `data-tip` (helpers `app_shell::tip_attrs`, `data_tip`, `tipped`), never `title`; `tips.js` shows the one bubble after `DELAY_MS = 1000`. Ships with `agent`, an
interactive CLI agent that drives the tools through an LLM (`./agent.sh`).

Server state (metadata tree, ACL, git index, OAuth tokens) lives in a relational store:
**SQLite** by default, or **PostgreSQL** per store via config. Blob bytes
stay in `infra.blob` (local or S3).

An optional `doc_service` section plugs an external document to Markdown converter in,
either a CLI (`doc-convert --quiet -o {outdir} {document}`, sandboxed in a per call tempdir,
`{outdir}` optional: without it the Markdown is stdout) or an HTTP endpoint (a JSON answer
is a `{markdown, files, manifest}` bundle; manifest version 2 adds OCR text per picture, an
exact CSV, caption and page per table and the document headings, SPEC-0103). It is off by default and drives `fs.write_bytes`'s
`trigger_documentation_service` flag, the same flag on the REST `/upload`, and
`fs.documentize`. SPEC-0130: a conversion writes NO `.md` file, its text, images, tables and headings live only in the artifact set (`doc_artifact_sets.converted_sha` marks a converter set); `fs.extract_text`, `search.*`, chunk sets and the File metadata screen read it, `fs.grep` and `fs.read` stay file only.

Started as a strict 1:1 port of a C# implementation. **That is history**: the C# is not a
reference, must not be read, and is diverging by design (it has no PostgreSQL support,
which is not its target). This project's own tool contract is authoritative:
`TOOL_CONTRACT.txt` for humans, `tool-contract-golden.json` machine checked on every test
run. Lineage and design decisions: `.agent_docs/lineage.md`.

Stack: Rust 2024, axum + tokio, rmcp 3.5.0 (`server` + `transport-streamable-http-server`
features only, the one production MCP transport, SPEC-0013), rusqlite (bundled), sqlx (optional,
PostgreSQL), aws-sdk-s3, jsonwebtoken + rsa, git2
(libgit2), tree-sitter, pdf-extract, quick-xml, zip, aes-gcm, liblzma (every xz, bare or in a `.tar.xz`; `lzma-rs` removed), weezl (LZW, PDF bound), reqwest, clap, tracing.

Cargo features, none in `default`: `postgres`, `rag`, `all-backends` (PostgreSQL plus `rag`). A default
build is SQLite only and carries no network database driver. The `rag` feature enables pgvector (PostgreSQL)
and sqlite-vec (SQLite) for vector search; it implies `postgres`. The `rar` feature (not in
`all-backends`, but in `--all-features`) adds `.rar` to `fs.extract_archive` through the `unrar` crate
(RARLAB's UnRAR source, non free licence, builds C++) and the optional `aes`, `cbc`, `hmac` and `sha2`
crates for RAR header decryption; its tests run only with it.

Optional web access lists (SPEC-0097): `web.black_list_url` and `web.white_list_url` (names, `*.host`,
addresses, ranges, checked at boot) decide `web.fetch` and `web.download` on the typed site and on every
address a name resolves to (one lookup, the connection pinned to the checked addresses), before any
storage charge; both empty keeps the original path. Behind an environment proxy the proxy opens the
connection (BL-0157). Code in `tools/web_access.rs`, details in `.agent_docs/config.md`.

`search.chunks` and `search.images` (SPEC-0109, `tools/search_chunks.rs`, MCP only, `--features rag`): labeled text and image inputs, an image turned into text by the project converter; chunk lines (document, chunk, text, similarity = 1 minus cosine distance, optional context chunks) from a dense plus keyword fusion (50 candidates each, `1/(60+rank)`, ties by best rank then path and number, one line per chunk, `search/fusion.rs::fuse_units`), image lines from the image vectors. `search.query` is unchanged (pinned byte for byte). Tests: `cargo test -p fsa-core --lib --features rag -- e2e_0109_`. Details in `.agent_docs/search.md`, "Search by chunk and by image".
`search.documents` (SPEC-0110, same module, formula in `search/reconcile.rs`): documents ranked per input by `S_q = m + boost(1 - m)(1 - product(1 - s_i))` over the chunk pool of `search.chunks` (`s_i` at or above `floor`, a missed input scores 0, weighted mean, best chunk per input as proof); `floor`, `boost`, `weights` are parameters. `search.chunks` and `search.documents` say `mode_used: rag` plus a `warning` when the keyword list failed. Tests: `cargo test -p fsa-core --lib --features rag -- e2e_0110_ reconcile`.

Search entries are rebuilt after the file settles (SPEC-0100): the write hooks hand the path to
`search::derived::Scheduler` (`search/derived/`), which runs one rebuild once the file has been
quiet for `search.settle_delay_seconds` (default 30, `0` keeps the immediate timing), discards a
result whose file changed meanwhile, and records every job in the admin table `derived_job`.
`fs.list_derived_jobs` lists the jobs, `fs.recalculate` rebuilds one file now (kind `search_index`) or
one chunk set (kind `chunks`, optional `set_id`, SPEC-0101) or the conversion of a source (kind `conversion`, SPEC-0113); engine
`tools/derived.rs`, MCP only. Details in `.agent_docs/search.md`, "Rebuild scheduler".
Git operations and `fs.extract_archive` follow the index too (SPEC-0112): `merge::apply_changes_atomically` records each path it
really wrote or deleted in `GitRepoEntry::applied`, the `tool_*` git wrappers (`followed` in `tools/git.rs`) drain it after the operation and call
`indexer::after_git_changes`; the extraction collects the files it wrote and calls the same function after its run, on error too. No second
indexing path. Tests: `cargo test -p fsa-core --lib -- e2e_0112_` (`tools/git_index_e2e.rs`, `tools/archive_index_e2e.rs`). Details in `.agent_docs/search.md`, "Git and archive follow the index".
A converted document follows its source (SPEC-0113, reshaped by SPEC-0130): `write_companion` in `core/fs_ops.rs` stores only the artifact set, marked with `converted_sha` (sha256 of the converted source); `fs_ops::converted_text(client, path)` is the one reader of the converted text (current set only), used by `fs.extract_text` first, the scheduler `rebuild_text`, `indexer::index_text`/`index_converted` (search entries keyed by the SOURCE path, results name the source). `indexer::follow_source` (called by
`after_write`, `after_write_reread`, `after_git_changes`) schedules a `conversion` job (`JobKind::Conversion`, key = the source) when a converted source changes (its `converted_sha` differs from the node), cancels it and restamps the set when the same bytes are written again; `Scheduler::rebuild_conversion` runs it through the
`ConversionHost` the state attaches (`search/derived/conversion.rs`), which calls `fs_ops::rebuild_companion` (same engine as `fs.documentize`, identity `system:conversion`, session charge refunded). A conversion weighs the session budget once (set weight), never the project quota (no file).
`fs.recalculate` kind `conversion` asks it by hand. `companion_migration::run` (boot, `app.rs`) settles the old `companion_origin` rows once: untouched `.md` deleted (hard, never trash), edited kept, missing stored text kept and logged, every row dropped. Tests: `cargo test -p fsa-core --lib -- e2e_0113_ e2e_0130_` (`search/conversion_e2e.rs`, `search/companion_migration_e2e.rs`). Details in `.agent_docs/search.md`, "Converted documents follow their source" and "SPEC-0130".

Asynchronous doco conversion (SPEC-0127, `docs/{doco,doco_service}.rs`, `settings/conversion_jobs.rs`, `conversion_poller.rs`): a third converter form `doco` (`mode` async or sync, `poll_interval_seconds`, `max_poll_errors`); in async mode `fs.documentize`, the write flag, `fs.recalculate conversion` and the source change rebuild answer `{"status":"converting","job_id"}` and a per server poller writes the companion through `fs_ops::rebuild_companion` when doco ends (tracker table `conversion_job`, `GET /api/fs/{mount}/conversion-status`, `conversion.js`). Tests: `cargo test -p fsa-core --lib -- e2e_0127_`; live ones with `FSA_TEST_DOCO_URL`. Details in `.agent_docs/architecture.md`, "doco converter, tracker and poller".

Server settings in the database (SPEC-0114, `settings/server_settings*.rs`, `tools/settings.rs`, `settings_screen.rs`): fourteen YAML sections (`safety`, `api`, `doc`, `sqlite`, `db`, `doc_service`, `search`, since SPEC-0115 `git`, `web`, `context7`, since SPEC-0116 `server`, `auth`, since SPEC-0117 `infra`) are one JSON row each in the admin table `server_setting`, read and changed by `admin.list_settings`, `get_setting`, `set_setting` (platform admin only), `/api/admin/settings[/{section}]` and `/app/settings`; the secret `doc_service.api.auth_token` is encrypted under `FSA_TOKEN_KEY`, never returned (`has_value`, `last4`). A change is validated by `ServerConfig::check()` (the YAML rules, no side effect) and applies at the next start (`restart_required`). Boot: `settings::server_settings_boot::apply` after the admin store opens: a row replaces its section (the database wins), a YAML start seeds the missing sections once (`system:yaml`), a stored secret without its key stops the boot. `fsa serve --database-url` (or `FSA_DATABASE_URL`) makes the file optional. A section is added by extending `SECTIONS`, `section_json`, `with_section`. SPEC-0117 (`settings/infra_rules.rs`, `infra_check.rs`, `infra_testkit.rs`, tests `settings/server_settings10_*e2e.rs`; `cargo test -p fsa-core --lib -- e2e_0117_`): `infra` holds `meta`, `blob`, `git`, `oauth` (`config::InfraStores`, never `admin`); five write only secrets (`blob.access_key`, `blob.secret_key`, the three `dsn`, `last4` empty for a DSN); a change is probed and compared before it is saved (`infra_check::run`: a moved relational store must hold the same rows per project, a moved blob store every content address, an S3 store answers one HEAD; the server never copies, the message names `fsa migrate`); `BlobConfig` has a hand written `Debug` (keys as set or unset). SPEC-0116 (`settings/change_rules.rs`, `mcp_mount.rs`, `identity.rs`, `app.rs::serve_with_env`, tests `settings/server_settings4_e2e.rs` to `8`, `crates/fsa/tests/serve_e2e.rs`; `cargo test -p fsa-core --lib -- e2e_0116_`): `server` and `auth` are settings; `change_rules` holds every rule only a change obeys (a given key judged alone, types that never echo a value, key stages private/form/size/count, the removals that would lock callers out, the `FSA_SECRET_<SINK>_` names of the five secret variable keys), `config.rs` the rules the start obeys too (`check_server_forms`, `check_mcp_path`, `check_auth_keys`, `MASTER_NAMES`), `mcp_mount.rs` the route table that decides which MCP path the router can mount (tested against the real router), `IdentityResolver` holds several keys (list then file, first that verifies serves, first non signature error reported). The server listens on the address of the stored settings (`serve_with_env` builds, prints the banner, refuses with no key, then binds). SPEC-0115 (`settings/server_settings3*_e2e.rs`): `git.hosts` is a free key map (`free_paths`) replaced whole by a change, `HostMap` serializes as an object (byte order) and also reads a list of pairs (a repeated host stays refusable), `server_settings_boot::apply` publishes the stored host map (never from `config.rs`, `e2e_new_224`); no secret key in these sections. Tests: `cargo test -p fsa-core --lib -- e2e_0114_ e2e_0115_`. Details in `.agent_docs/config.md`, "Server settings in the database".

Git tokens under the key and setup code (SPEC-0120 US-0370, `accounts/git_key_e2e.rs`, `accounts/start_e2e.rs`, `crates/fsa/tests/first_start_e2e.rs`): the registry carries the resolved master key, `announce_setup` prints `setup code: <code> open <url>/setup` once at start. Tests: `cargo test -p fsa-core --lib -- e2e_0120_`.

Persistent activity log (SPEC-0133, `activity.rs`): `SafetyManager::record_audit` also feeds an `ActivitySink` (bounded queue, batching writer, admin table `activity_log`), coverage is at the engine level (`core::fs_ops`, `tools::admin::record_project_op`, `tools::trash::trash_restore_by`, `tools::derived`, `tools::recalc`), `purge::sweep_activity` applies `safety.activity_retention_days`, `GET /api/admin/activity[/facets]` searches it merged with `setting_change` (regex on `project:path`, linear `regex` crate, bounded scan) and `/app/change-logs` (`web/assets/js/changelogs.js`) shows it. No new MCP tool, the 155 tool contract is unchanged. Tests: `cargo test -p fsa-core --lib -- activity_e2e e2e_0133`. Details in `.agent_docs/architecture.md`, "Persistent activity log".

Platform settings live in the admin store (SPEC-0102, `settings/`): model providers and their models (`admin.create_model`, `update_model`, `delete_model`, `list_models`) with write only
secrets encrypted under `FSA_TOKEN_KEY` (checked at boot: a malformed key stops `serve`), and the record
of changes (`setting_change`). `settings::Registry` is the one implementation; the `admin.*_provider`, `admin.*_model`
and `admin.list_setting_changes` tools (`tools/models.rs`) are platform admin only, reading included.
The same registry is served by the `/api/admin/{providers,models,defaults,setting-changes}` REST routes and by the
`/app/models` browser screen (`models_screen.rs`, SPEC-0102 US-0289). Tests: `cargo test -p fsa-core --lib -- e2e_0102_`.
Converter manifest version 2 tests (SPEC-0103, `docs/manifest_e2e.rs`): `cargo test -p fsa-core --lib -- e2e_0103_`.
Read tools of the document metadata (SPEC-0104, `tools/read_metadata_e2e.rs`): `cargo test -p fsa-core --lib -- e2e_0104_` (OCR text on the image reads, `fs.get_document_structure`, the `view` argument, the `image-file` download, access and older documents).
Artifacts follow their document (SPEC-0105, `tools/artifacts_follow_e2e.rs`): a move, copy, trash and restore keep or copy the images, tables, headings and conversion text, never call the converter; `cargo test -p fsa-core --lib -- e2e_0105_`. Details in `.agent_docs/architecture.md`.

## Key commands
```
make build | make test               same as ./build.sh / ./test.sh
make install | make uninstall         fsa into BINDIR (default ~/.local/bin) and back; SKIP_BUILD=1 FSA_BIN=path for tests
make run ARGS='serve --port 5003'     cargo run from source, sources .env (run.sh is gone)
make check                            clean-stale + format-check + lint + typecheck + security + test
make clean-stale                      cargo sweep: drop target/ artifacts unused for STALE_DAYS (2) days
make test-e2e-full                    real PostgreSQL + MinIO + git CLI, full lifecycle (mandatory infra, see .agent_docs/testing.md)
make test-mobile                      opt in: no horizontal scroll on every screen at 360, 390, 768 px (Chrome headless, scripts/mobile_check.py, SPEC-0134)
make help                             list every target
./build.sh                            cargo build --release
./test.sh                             cargo test --workspace
fsa                                   first start with no file and no variable: data under ~/.local/share/fsa, key file there, setup pending (SPEC-0119)
cargo clippy --all-targets --all-features -- -D warnings   quality gate, must be clean
fsa serve [--database-url URL] | keys | token | migrate | purge | version
fsa migrate --from a.yaml --to b.yaml  offline copy of relational state between backends
fsa purge [--project <id> [--on-demand]]  run the auto-purge sweep once; no --project runs
                                      every configured project plus the grace-period removal
docker compose -f docker-compose.test.yml up -d  postgres for the opt-in suites
cargo test -p fsa-core --lib --features rar -- e2e_0080_  the `.rar` extraction tests (feature `rar`, SPEC-0080; ./test.sh runs them)
cargo test -p fsa-core --lib --features rar -- e2e_0087_ api::dataplane tool_contract   the truncated RAR tests (SPEC-0087)
env -u MCPFS_TEST_PG_DSN cargo test -p fsa-core --lib -- e2e_0089_ api::dataplane tool_contract --test-threads=1   the PDF and converter bound tests (SPEC-0089)
env -u MCPFS_TEST_PG_DSN cargo test -p fsa-core --lib -- e2e_0092_ api::dataplane tool_contract --test-threads=1   the nesting tests (SPEC-0092; the exploit cases re run the binary in a child process)
cargo test -p fsa-core --lib --features rag -- e2e_0109_   search.chunks and search.images (SPEC-0109, settings/search_e2e.rs; the PostgreSQL ones need MCPFS_TEST_PG_DSN with pgvector)
cargo test -p fsa-core --lib --features rag -- e2e_0110_ reconcile   search.documents and the reconciliation formula (SPEC-0110, settings/search_e2e/documents_e2e.rs; E2E-014 needs MCPFS_TEST_PG_DSN with pgvector)
cargo test -p fsa-core --lib -- e2e_0115_   the git, web and context7 settings tests (SPEC-0115, settings/server_settings3_e2e.rs and server_settings3_boot_e2e.rs; the PostgreSQL ones, server_settings3_pg_e2e.rs, need MCPFS_TEST_PG_DSN and --features postgres)
cargo test -p fsa-core --lib -- e2e_0111_   the file metadata screen tests (SPEC-0111, file_metadata_screen/e2e.rs)
cargo test -p fsa-core --lib --features postgres -- e2e_0117_   the infra store settings tests (SPEC-0117, settings/server_settings10_*e2e.rs; the PostgreSQL ones need MCPFS_TEST_PG_DSN)
cargo test -p fsa-core --lib -- e2e_0114_   the server settings store, boot overlay and screen tests (SPEC-0114, settings/server_settings_e2e.rs; the PostgreSQL ones need MCPFS_TEST_PG_DSN)
cargo test -p fsa-core --lib -- e2e_0106_   the document converter registry tests (SPEC-0106, settings/converters_e2e.rs)
cargo test -p fsa-core --lib -- e2e_0107_   the per project indexing profile tests (SPEC-0107, settings/profile_e2e.rs)
cargo test -p fsa-core --lib --features rag -- e2e_0108_   the vectors per dimension and recalculation tests (SPEC-0108, settings/vectors_e2e.rs, search/vector_store_e2e.rs; PostgreSQL ones need MCPFS_TEST_PG_DSN)
cargo test -p fsa-core --lib -- e2e_0100_   the settle delay rebuild tests (SPEC-0100, paused clock, search/derived_e2e.rs)
cargo test -p fsa-core --lib -- e2e_0101_   the chunk set tests (SPEC-0101, paused clock, chunking/e2e.rs)
env -u MCPFS_TEST_PG_DSN cargo test -p fsa-core --lib -- e2e_0094_ --test-threads=1   the damaged PDF page tests (SPEC-0094; 21 tests in tools/damage_e2e.rs, E2E-009 waits 1100 ms of real time)
MCPFS_REWRITE_TOOL_CONTRACT=1 cargo test -p fsa-core --lib tool_contract_golden_is_current
                                      regenerate the frozen tool contract, then review the diff
python3 scripts/doc_service_fake.py --port 8099   fake document service, for doc_service api mode
./agent.sh --user <name>              interactive CLI agent; starts/stops the server if needed
python3 scripts/pty_check.py          agent line editor checks on a real pty
```

## Project structure
All logic lives in the library crate `crates/core` (package `fsa-core`, crate name
`fsa_core`; the directory is `crates/core`, not `crates/fsa-core`, to match the skill's
mandated layout while keeping the Cargo package/crate name off the language's own `core`
sysroot crate). `crates/fsa` keeps only `src/main.rs` (9 lines) and a path dependency on
`fsa-core`; its `postgres`/`rag`/`all-backends` features forward to the same
features on `fsa-core`. The paths below are all under `crates/core/src/` unless noted.
- `cli.rs` : clap verbs (serve/keys/token/migrate/purge/version), config path resolution.
- `purge.rs` : the auto-purge engine — `sweep_project_files`/`sweep_project`/`sweep_grace_period`,
  each driven by `atime`/`created_at`/`deleted_at` against the per-project `PurgeConfig` and the
  global `project_purge_grace_days`; `run_cycle` is the background loop's entry point (`app.rs`);
  the CLI `purge` verb calls the same sweep functions directly (`--project`: files then project;
  no flag: grace period) and never `run_cycle` (SPEC-0014). Once a day per project `run_cycle`
  also runs `sweep_project_orphans_at`: blobs no reference holds (content without `blob_refs`,
  `export:` without `export_links`, local `.tmp-*`), older than 24 h, re checked just before each
  delete, behind a 10% breaker; `git:` keys are never touched (SPEC-0034). Also
  writes/reconciles `trash_entries` rows as files move through soft-delete, backfill and permanent
  removal, the same bookkeeping `tools/trash.rs` reads (SPEC-0011). A soft delete writes its row in
  the rename's own transaction (`MetaBackend::rename_into_trash`, SPEC-0044); never rename then insert.
- `app.rs` : axum Router assembly, shared state, the MCP route (an `rmcp` `StreamableHttpService`
  wrapping `mcp::server::McpServer`, `LocalSessionManager` + `legacy_session_mode: true` so
  `initialize` is mandatory; see `.agent_docs/architecture.md` for the exact wire shapes), `/health`.
- `mcp/` : `server.rs` only — `McpServer`, one `#[tool]` method per entry in `TOOL_CONTRACT.txt`
  (162 tools, `#[tool_router]`), each calling the same `core::fs_ops`/engine function the REST plane
  calls, never reimplementing an operation. The hand-rolled JSON-RPC/SSE framing layer this module
  used to own (`ToolRegistry`/`ToolSchema`/`Args`/`ToolHandler`) is gone (SPEC-0013); what remains
  of that machinery lives at `tools::registry_support`, kept only because `Args`/`ToolCtx` are the
  test-dispatch types for the five optional families' `#[cfg(test)]`-gated `register()` and the
  shared test harness, and `ToolRegistry`/`ToolSchema` back the five optional families'
  (`web`/`context7`/`sqlite`/`db`/`doc`) production `catalog()` read by `/api/swagger.json`.
  `tools/web.rs` and `tools/context7.rs` read every remote answer through the capped `read_answer`
  (16 MiB, `response from host '<host>' exceeds the 16 MiB limit`, limit plus 1 048 576 bytes held,
  SPEC-0093); a download or saved page stops at `write_limit`, the lower of the project and session
  sides. `WebConfig::test_base` is test only; the stand in is `tools/web_testkit.rs`.
- `config.rs` : full `ServerConfig` + `${VAR}` expansion + `Dsn` (redacts in Debug and
  Display) + boot validation of every `infra.*` store.
- `quota.rs` : project storage quota (SPEC-0020): `admit`/`admit_file`/`admit_paths`/
  `admit_sibling` take the volume's admission lock, check the `volume_usage` counter against
  the limit, then charge the session; `used_bytes` backs `admin.get_project_quota`; `disk_usage` backs
  `admin.get_project_disk_usage` (SPEC-0047, largest files first, read under the same lock);
  `folder_usage` backs `admin.get_project_folder_usage` (SPEC-0049, one folder's direct items rolled up).
- `errors.rs` : the 16 `ERR_*` codes, `ToolError`, HTTP status mapping, plus a `retryable`
  flag for transient database failures (no new code).
- `migrate.rs` : the `migrate` verb, offline row for row copy between backends.
- `identity.rs` : RS256 verification, 30s clock skew, forwarded header then `Authorization`.
- `safety.rs` : path normalization, read-before-write, write quota, capped audit, trash.
- `storage/` : `rel/` (the relational layer: `RelationalDb`/`RelationalTx` owned handle,
  `dialect.rs`, `schema.rs`, `sqlite.rs`, `postgres.rs`, `run_retrying`),
  `sqlite.rs` (serialized, WAL, offloaded), `meta.rs` (nodes + blob_refs,
  content-addressing, refcount GC), `admin.rs` (project/project_member, caseless ACL,
  project id validation), `blob/local.rs` + `blob/s3.rs`, `volume.rs` (VolumeClient),
  `conformance.rs` (one suite, every engine), `mod.rs` (factories, `RelationalRegistry`
  pool cache, StoreManager).
- `core/` : `fs_ops.rs` (every filesystem operation, the engine the tools call), `diff.rs`.
- `docs/` : `extract.rs` (the six built in readers decode on the blocking pool, behind `DecodePlaces`, owned
  by `SafetyManager`: one place per runtime worker thread, granted in arrival order, taken on the request
  side so a request dropped while waiting never starts; a reader that stops is answered `ERR_INTERNAL_ERROR`
  `could not extract <path>: the document reader stopped unexpectedly`; the held figure hooks are carried
  back to the caller thread, SPEC-0091; the Office readers go through `OfficeBudget`: part limit 104857600 decoded
  bytes, call limit 268435456 declared bytes, content limit 268435456 bytes, SPEC-0088),
  `docx.rs`, `symbols.rs` (tree-sitter + lexical fallback, each file parsed behind a place of the ceiling through `DecodePlaces::run`, BL-0155; the scan walks the syntax tree with an explicit
  stack, so a source of any nesting is searched, SPEC-0092),
  `mime.rs`, `service.rs` (the external
  document to Markdown converter, cli or api, off by default; its answer is capped by
  `doc_service.max_input_bytes` on every channel: stdout, web body, bundle files; the child is killed
  and reaped before its folder goes; diagnostic output keeps its last 8 192 bytes; SPEC-0089),
  `pdf_bound.rs` (PDF text extraction, measured then decoded: every stream is measured before the
  reader decodes it, an over limit stream is defused; limits 1 000 000 objects, 104857600 bytes per
  decoded stream, 268435456 bytes for the object streams at load, per page and for the extracted text;
  LZW and ASCII85 chains, `weezl`; SPEC-0089; the same walk refuses forms nested more than 64 deep, a page
  tree climb past 256 page groups, and a character or code map nested more than 64 levels, as
  `ERR_INVALID_ARGUMENT`, no trace on refusal, SPEC-0092; the same walk also reads each page content strict
  first (`decode_flagging`, lopdf `Content::decode_strict`, lenient fallback) and a drawn XObject only when
  its dictionary has `/Subtype /Form`, and returns the pages whose content the strict parse refused, which
  `extract.rs::damage_note` words as the `note` of `fs.extract_text`, at most 20 page numbers then `and N more`,
  kept for a cached answer in the nullable `doc_artifact_sets.note` column, SPEC-0094), `artifacts/` (parse,
  capture and render of the images and tables a conversion keeps; meta rows, never `nodes`).
- `tools/` : one module per family. Every family exposes typed `pub(crate)` async functions
  (the real logic, called directly by `mcp::server::McpServer`'s `#[tool]` methods and by the
  REST plane); `register(&mut ToolRegistry)` survives only as `#[cfg(test)]`-gated glue for the
  shared test harness, except the five optional families (`web`/`context7`/`sqlite`/`db`/`doc`,
  off by default, not part of the 162-tool contract), whose `register()`/`catalog()` are genuine
  production code backing `/api/swagger.json`. `catalog.rs` holds the transport-agnostic
  `ToolCatalogEntry` shape; `all.rs` has the now-test-only `register_all`. `trash.rs` holds
  `fs.trash_list`/`fs.trash_restore` (SPEC-0011): the backfill of untracked trash nodes into
  `trash_entries`, paginated listing, and restore-with-rename-on-collision. `export.rs` holds
  `fs.export_zip` (SPEC-0012), also served by `POST /api/fs/{mount_id}/export-zip`: zip a
  selection into blob key `export:{token}` plus an `export_links` row, return the URL.
  `archive.rs` holds `fs.extract_archive` (SPEC-0015), also served by `POST
  /api/fs/{mount_id}/extract-archive`: format by extension; zip, 7z and RAR go list (headers
  only), check (declared total and declared net growth against the two limits, checked
  arithmetic, nothing decoded, SPEC-0085), decode (each entry capped at its declared size), then
  collisions, one quota charge and the writes; stateless password retry via `ERR_PASSWORD_REQUIRED`.
  `archive_rar.rs` also walks a RAR archive block by block before the listing and refuses every cut,
  RAR 4 and RAR 5, as `archive is corrupt or not a valid rar file: unexpected end of archive` (SPEC-0087,
  complete means the end block was reached); `archive_rar_crypt.rs` decrypts the encrypted headers for that
  walk when the password is right (RAR 5 PBKDF2 HMAC SHA-256 plus AES 256 CBC, RAR 4 SHA-1 key schedule plus
  AES 128 CBC), safe Rust only; a RAR 4 archive with encrypted names and a non empty password is judged
  on its first protected block (SPEC-0090): a wrong password is `ERR_PASSWORD_REQUIRED`, a cut stays the
  truncation refusal, with an accepted limit of a few wrong passwords reading as a cut. A compressed tar (`.tar.gz`, `.tar.bz2`, `.tar.xz`) is decoded
  under a bound (SPEC-0084): the lower of the project side (remaining storage plus the bytes stored under
  the destination) and the session write allowance, plus `TAR_FRAMING` (1 048 576 bytes); a plain `.tar`
  is unbounded. `archive_single.rs` holds `resolve_destination`, the one destination rule of every
  format (SPEC-0086: a climb above the root is refused with `path escapes the volume root: <destination
  as typed>`, `..out` is a valid folder name, it never calls `normalize_path`; the other tools still
  clamp, BL-0135), and the single file flow for a
  bare gzip `.gz` (SPEC-0081), bare bzip2 `.bz2` (SPEC-0083) and bare xz `.xz` (SPEC-0082, liblzma): refusals in a fixed order (membership, missing path, folder, password,
  output name, destination climbing above the root, destination is a file, collision, then corrupt or a
  limit, whichever decoding meets first), a capped reader that stops at the lower of the project's
  remaining storage and the session write allowance, nothing written before the decode succeeds.
  `artifacts.rs` holds the five SPEC-0019 tools
  (`fs.list_images`/`get_image`/`list_tables`/`get_table`/`get_document_view`), also served by
  five `GET /api/fs/{mount_id}/...` routes with byte identical payloads.
  `git_tags.rs` holds the tag engines (SPEC-0052): `git.tags`, `git.tag_create`, `git.tag_delete`,
  `git.remote_push_tag` (one tag, never a commit, overwrite only with `expected_remote_commit`),
  `git.remote_delete_tag` (SPEC-0053: delete one remote tag, only after the member states its commit
  in `expected_remote_commit`; local tags untouched; audit `git.tag_remote_delete`),
  `git.remote_push_tags` (SPEC-0054: preview every local tag's outcome, then send the due ones in
  one push of creation refspecs leased on "absent" once `confirm_count` equals their count;
  audit `git.tag_publish` per tag sent, `differs` tags never replaced)
  and `reconcile_incoming_tags`, which fetch, pull and clone call to add `tags_added`/`tags_kept_local`.
  `diff_files.rs` holds `fs.diff_files` (SPEC-0045): unified diff of two text files, possibly in
  two projects (both must be readable), also served by `GET /api/fs/diff`; the diff runs in
  `spawn_blocking`, files are capped by `safety.max_diff_file_bytes` (5 MiB).
- `api/` : `dataplane.rs` (the `/api/fs` routes), `openapi.rs` (spec + Swagger UI).
- `exports.rs` : `GET /exports/{token}` (SPEC-0012), mounted unconditionally (outside `api.enabled`),
  no auth: the token is the credential. Atomic single use via `meta::delete_export_link_if_live`
  probed per project (SQLite meta is one file per volume), expiry checked once; no `DELETE` route.
- `token_screen.rs` : the `/app/tokens` browser screen (git enabled only), session-cookie +
  CSRF, delegating to `tools::git_auth`.
- `deleted_projects_screen.rs` : the `/app/deleted-projects` browser screen (always mounted),
  the same session-cookie + CSRF convention, delegating to `tools::admin::{list_deleted_projects,
  undelete_project}` — never a second implementation (SPEC-0014 US-0012).
- `models_screen.rs` : the `/app/models` browser screen (always mounted, platform admin only): providers, models, defaults,
  three tabs (Defaults, Providers, Models; icon actions in tables, modals for forms, `?tab=` returns to the tab of an action), eight form posts; the setting changes are the `/app/change-logs` screen (Change logs, after Settings) (`provider|model/{create,update,delete}`, `default/{set,clear}`), calling `tools::models`
  (never a second implementation); reuses `token_screen`'s `CsrfStore` (own instance per router), `resolve_person`,
  `check_csrf`, `escape_html`; no secret rendered, secret inputs never prefilled (SPEC-0102 DEC-014).
- `settings_screen.rs` : the `/app/settings` browser screen (always mounted, SPEC-0114, platform admin only): sections, source, restart flag, secrets as `has_value` and last 4, one JSON patch form per section; calls `tools::settings` (never a second implementation); own `CsrfStore`, `resolve_person`, `check_csrf`, `escape_html` as `models_screen`.
- `file_metadata_screen.rs` : the `/app/file-metadata` browser screen (always mounted, SPEC-0111): text, images (caption, OCR),
  tables, headings, chunk sets, one chunk with previous and next, 100 chunk rows per page, the jobs of the file, and a
  recalculate form (`search_index`, `chunks`) posting to `/app/file-metadata/recalculate`; calls the typed functions of
  `tools::{artifacts, chunks, derived}` (never a second implementation); own `CsrfStore`, `resolve_person`, `check_csrf`,
  `escape_html` as `models_screen`. Tests: `cargo test -p fsa-core --lib -- e2e_0111_`. Details in `.agent_docs/api.md`, "The file metadata screen".
- `trash_screen.rs` : the `/app/trash` browser screen (always mounted), the same session-cookie +
  CSRF convention, delegating to `tools::trash::{trash_list, trash_restore}` (SPEC-0011).
- `git/` : `db.rs` (SQLite index, plus the `git_operations` row that persists a paused
  combine operation), `merge.rs` (the shared merge engine: one three way merge, one atomic
  volume apply, one quota charge, and the response TYPES every combine operation
  serializes through, so a wire shape disagreement fails to compile),
  `odb.rs` (objects in the blob store under `git:{sha}`),
  `repo.rs` (per project repository + write lock), `http/` (pkt-line, `negotiate.rs`: the
  fetch negotiation that answers like git's own upload-pack, SPEC-0067; upload-pack,
  receive-pack), `oauth/` (store, AES-GCM cipher, encrypted persistence, device flow),
  `provider/` (the pull request seam: host to provider and API base resolution, the
  injectable `ProviderClient`, the transport safety rules, and `model.rs`, the ONE
  normalized pull request object every `git.pr_*` tool returns).
- `crates/agent/` : the interactive CLI agent (an MCP **client**, not part of the server).
  `mcp.rs` (stateless JSON-RPC, fuzzy tool name resolution), `llm.rs` (OpenAI compatible
  streaming with tool calling), `input.rs` (wrap aware line editor), `ui.rs` (markdown to
  ANSI), `spinner.rs`, `session.rs`. Config: `config/agent_test.yaml`.
- `TOOL_CONTRACT.txt` : the 177 tool schemas and return shapes, human readable. **This is
  the authoritative contract.**
- `tool-contract-golden.json` : the same contract, machine checked. Three tests compare
  every name, description and `inputSchema` against it, serialized, so a reordered schema
  key fails too. Never hand edited: regenerate with `MCPFS_REWRITE_TOOL_CONTRACT=1` and
  review the diff (`tools/contract_golden.rs`).

## Conventions
- **Backlog rule:** no backlog entry (`sdlc/backlog/BL-*.md`) is created without the owner's explicit validation. A side finding goes into one line of the end-of-work report, never into the backlog. A review or audit fixes what it finds inside the story, or says so in the report.
- `mount_id` is a required parameter on every `fs.*` and `git.*` tool. Errors are
  `ToolError::<code>(msg)` carrying a stable `ERR_*`.
- Tool parameter names are snake_case, which is what the generated JSON schema exposes.
  Parameter descriptions are the LLM-facing docs and are frozen: copy them verbatim from
  `TOOL_CONTRACT.txt`, and treat any edit as a deliberate contract change.
- Every `fs.*`/`git.*` handler: `state.authorize(mount_id, person)` first, then normalize
  every path through `state.safety.normalize_path`, then call the engine in `core::fs_ops`.
  Never reimplement an operation in the tool layer, and never in `api/dataplane.rs`
  either: the MCP surface and the REST plane MUST share one implementation, otherwise a
  fix on one path silently leaves the other on the old behaviour. `core::fs_ops` is the
  only place an operation is written; both layers are thin adapters over it.
- Platform admin manages projects and membership; it does NOT get implicit file access.
  Keep that separation.
- A store NEVER speaks a driver: it speaks `storage::rel::RelationalDb`. A transaction is
  an owned handle from `begin()`, not a closure. `run_retrying` re runs its closure, so
  calling it asserts the work is idempotent; use `begin()` for anything touching state
  outside the transaction. Never block a request thread on the database.
- `volume_id` scopes every row of `nodes`, `blob_refs` and `git_*`, because one PostgreSQL
  database holds every volume. It belongs in EVERY `WHERE` clause: omitting
  it leaks or corrupts another volume's rows.
- A path and everything below it is selected with `SubtreeMatch` (`storage/meta.rs`): an escaped
  `LIKE` (`Dialect::escape_like_literal`, never by hand) plus an exact substring equality, so letter case
  is compared exactly on every engine (SQLite's `LIKE` folds ASCII case, SPEC-0050). An unescaped prefix
  made `a_b` match `axb`, so a subtree delete removed unrelated rows.
- Files are content-addressed: write puts the blob then the node, copy is metadata only,
  delete GCs the blob at refcount 0, an empty file stores no blob. The local layout
  `{root}/{sha[..2]}/{sha}` is part of the on-disk contract.
- Secrets come from the environment only (`${VAR}` expansion in YAML, or read at the
  composition root). Never log a token or a key.
- Comments explain WHY. No dashes as punctuation anywhere in code, comments or output.
- Adding a blob backend: implement the trait in `storage/traits.rs` plus a branch in
  `storage/mod.rs`. Adding a relational backend: see `.agent_docs/backends.md` for the
  dialect checklist.
- Glob matching goes through `util::text::Fnmatch`, the single implementation in the tree.
  It is Python `fnmatch` semantics, so a single `*` DOES cross a '/' boundary (verified
  against the reference: `*.rs` matches `/src/nested.rs`). Do not reach for `globset` with
  `literal_separator`, it would silently narrow `fs.glob` and `fs.grep`.

## Quality gate
`cargo test --workspace`, `cargo clippy --all-targets --all-features -- -D warnings` and
`cargo fmt --all -- --check` must all be clean before any commit. `--all-features` matters:
without it the two optional drivers are never compiled.

`cargo fmt --all` is SAFE to run: the tree is kept clean against `rustfmt.toml`, which sets
`use_small_heuristics = "Max"` to encode the wide house style (calls and chains stay on one
line rather than exploding into one argument per line). Before that file existed the repo
was not fmt clean and running fmt rewrote 84 files, so do not reintroduce hand formatting
that fights it.

## Behaviour worth knowing
Each is documented at its call site and recorded in `.agent_docs/lineage.md`: `unpack ok`
in the push report, membership enforced on git routes, `max_pack_size_mb` enforced, pushed
objects really indexed, no custom libgit2 ODB backend (blob store is the source of truth,
bytes identical), `ERR_NOT_SUPPORTED` for an unsupported extraction format, numbered list
markers kept in generated docx, `volume_id` multi tenancy, dialect binary typing for the
OAuth token, a merge conflict being an `Ok` response carrying `status: "conflict"` rather
than an error (with every combine response serialized through the types in
`git/merge.rs`, never a hand built `json!`), and a configuration naming a database that was removed being refused before any other check
(`config.rs::reject_removed_backends`, SPEC-0051).

## Backlog
The backlog is the `backlog/` directory: one `BL-NNNN_slug.md` file per item.

## Install and first start (SPEC-0119)
`install/` (`mod.rs` start mode and hold, `key.rs` key file, `volumes.rs` old volume check): `cli::cmd_serve` finds no configuration file and no explicit path, so `install::first_start` gives defaults under `~/.local/share/fsa` and `app::serve_with_install` takes the hold (`fsa.lock`, OS file lock), checks the key file before the database opens and creates it after (never when the database holds encrypted values), serves with no administrator yet. `--port` applies to every start. Start mode is NOT a `ServerConfig` field (the Debug snapshot test pins that struct). Tests: `cargo test -p fsa-core --lib -- e2e_0119_`, `cargo test -p fsa --test first_start_e2e --test makefile_targets`. Details in `.agent_docs/config.md`, "Install and first start". Toolchain pinned to 1.99.1.

## Personal access tokens (SPEC-0122)
`accounts/pat.rs`, `accounts/pages_pat.rs`, `accounts/layer.rs`, `git/http/mod.rs`, `tools/users.rs`: tokens formatted `fsa_pat_<prefix8>_<secret43>` (256 bits random, stored only as keyed HMAC SHA256 in `personal_access_token`, verified in constant time with per address rate limit and anti spray). Accepted as `Authorization: Bearer` on `/mcp`, `/api/fs`, `/api/admin` and `/git/{mount_id}/`, and as Git HTTP Basic password. Screen at `/app/access-tokens` (own tokens + admin view/revoke) and admin tools `admin.list_access_tokens` and `admin.revoke_access_token`. Copied by `fsa migrate`. Tests: `cargo test -p fsa-core --lib -- e2e_0122_`.

## Home page, navigation and projects (SPEC-0123)
`projects_screen.rs`, `tools/admin.rs`, `storage/admin.rs`, `config.rs`: `/app/home` (reached from `/`) lists the caller's projects (role, storage vs quota, creation time), provides self service project creation governed by `auth.allow_project_creation` (default `true`, live DB override read by `AppState::allow_project_creation`), and offers an admin "All projects" scope. `/app/projects/{mount_id}` manages members (add, remove, `transfer_project_ownership`), quota and deletion while preserving platform admin separation from project files. Tests: `cargo test -p fsa-core --lib -- e2e_0123_`.

## Browser file explorer (SPEC-0124)
`crates/core/web/assets/js/explorer.js`, `projects_screen.rs`, `api/dataplane.rs`, `api/openapi.rs`: project members get an embedded vanilla JS file explorer on `/app/projects/{mount_id}` calling only `/api/fs/{mount_id}/*` (list, multi file multipart upload with drag and drop, download, download-zip, mkdir, move, copy, delete, read, glob, grep, plus `GET /api/fs/{mount_id}/preview` with `Content-Security-Policy: sandbox` for raster images and PDFs and forced attachment for SVG/HTML, and `GET /api/fs/{mount_id}/search` over `tools::search_semantic::query`). Deep links to `/app/trash` and `/app/file-metadata`; a click on a file opens a modal (Download, File metadata, Preview). Tests: `cargo test -p fsa-core --lib -- e2e_0124_`.

## Reserved trash, project list and converters (SPEC-0126)
The trash folder (`safety.trash_dir`, `/.mcp_trash`) is reserved: `SafetyManager::normalize_path` refuses it for every path argument (MCP and REST), listings, trees and zips skip it, and it has its own calls: `fs.trash_list`, `fs.trash_restore`, `fs.trash_delete` (needs `safety.allow_hard_delete`) and REST `GET trash-list`, `POST trash-restore`, `POST trash-delete` under `/api/fs/{mount_id}/`. `/app/home` is a table (owner, members, files, size, trash shortcut, delete with the project name typed) and a New project modal with tabs (general, search, indexing, converter, quota and purge) applied by `apply_creation_options`. `/app/converters` lists converters in a table with a New converter modal (Program or HTTP tab), edit modals and a default choice. Tests: `cargo test -p fsa-core --lib -- e2e_0126_ e2e_0106_`.

## Settings forms and `(i)` helpers (SPEC-0125)
`settings/field_meta.rs`, `settings/probe.rs`, `settings_screen.rs`, `models_screen.rs`, `converters_screen.rs`, `tools/settings.rs`: `/app/settings` renders all 14 configuration sections with readable labels, enabled/partial/disabled status dots, inline `(i)` section summaries, typed form controls (switch, number with unit, select choice, text, multiline list, PEM block list, structured JSON map for `git.hosts`, write only secret preserving existing value when blank), defaults, source, restart badge, per section reset (`POST /app/settings/reset`), a live First run setup guide, and remote connection tests (`POST /app/settings/test`, `/app/models/model/test`, `/app/converters/converter/test`). `/app/projects/{mount_id}` also exposes a Project settings card (search mode, vector recalculation, indexing profile, document converter, auto purge) and `set_index_mode_for` accepts registry embedding models. Tests: `cargo test -p fsa-core --lib -- e2e_0125_ e2e_0123_`.

## OAuth 2.1 / OIDC authentication (SPEC-0146)
`accounts/oidc/` (`mod.rs` lazy discovery and PKCE state, `transport.rs` `FsaHttpTransport` over `reqwest 0.12` and cached `TokenProviderPool`, `pages.rs` `/auth/oidc/start` and `/callback`, `account.rs`, `bearer.rs`), backed by `scm-auth` (`v0.1.1`, `default-features = false, features = ["axum"]`). Setting `auth.oidc.*` with optional write only `client_secret` encrypted under `FSA_TOKEN_KEY`; legacy `auth.google` DB and YAML rows are retired cleanly at boot. When `auth.oidc.enabled` is true and `client_id` is non empty, `GET /login` redirects (`303`) directly to `/auth/oidc/start` (preserving safe `?next=`), `/login?local=1` (or `local=true`) opens the break glass local login form, and SSO refusal pages link to `/login?local=1`. Inbound Bearer JWTs (`EdDSA` and `RS256`) are verified on `/mcp`, `/api/fs/*`, `/api/admin/*`, and `POST /api/access-tokens`; RFC 9728 Protected Resource Metadata is served at `/.well-known/oauth-protected-resource` and `/.well-known/oauth-protected-resource/mcp`, and 401/403 responses carry `WWW-Authenticate`. Outbound `client_credentials` (`oauth_token_url`, `oauth_client_id`, `oauth_scope`, `oauth_resource`, reusing encrypted `secret_enc`) is supported on `doco` converters (`DocoClient`) and model providers (`search::embedding`, `search::rerank`, `settings::probe`) with token caching and single 401 refresh retry. Tests: `cargo test -p fsa-core --lib -- e2e_0146_` (in process `FakeIdp`, no network). Details in `.agent_docs/config.md` ("`auth.oidc`") and `.agent_docs/architecture.md` ("OAuth 2.1 / OIDC authentication").

Google Drive linked folder (SPEC-0137): `drive/`, `drive_screen.rs`, settings section `drive`, screen `/app/drive`, routes `/api/drive`, read only one way copy with refresh token encrypted under the key file; tests `cargo test -p fsa-core --lib -- e2e_0137_`. Details in `.agent_docs/config.md`, "Google Drive", and `.agent_docs/api.md`.

Microsoft SharePoint linked folder (SPEC-0144, part 1): `sharepoint/`, `sharepoint_screen.rs`, settings section `sharepoint`, screen `/app/sharepoint`, read only one way copy through Microsoft Graph; tests `cargo test -p fsa-core --lib -- e2e_0144_`. Details in `.agent_docs/config.md`, "Microsoft SharePoint". Schedule and MCP tools are BL-0165.

Storage backend registry (SPEC-0138): `storage/backends/`, `tools/backends.rs`, `storage_screen.rs`; a project resolves to its store through `storage::backends::legacy::blob_store`, never through `build_blob_store` directly; `infra.blob` is only the seed of the `default` backend. Tests `cargo test -p fsa-core --lib -- e2e_0138_`. Details in `.agent_docs/config.md`, "Storage backends".

## Documentation index
- `.agent_docs/architecture.md` : storage model, project usage and quota admission, document
  artifact store, request lifecycle, safety, error logging.
- `.agent_docs/tools.md` : the 177 tool reference (families, parameters, authorization).
- `.agent_docs/api.md` : the `/api/fs` REST plane and the OpenAPI single source of truth.
- `.agent_docs/git.md` : git objects in the blob store, HTTP smart protocol, the
  `git.hosts` host map, OAuth/PAT tokens (per person+host), the remote pipeline
  (URL validation, credential supply, clone/push/fetch/pull), the `/app/tokens` screen,
  the `git.pr_*` surface and the normalized pull request model.
- `.agent_docs/config.md` : full YAML schema, backends and dsn, resolution order, secrets.
- `.agent_docs/backends.md` : the relational layer, adding a backend, dialect checklist,
  and the dialect checklist.
- `.agent_docs/testing.md` : test layout, PostgreSQL and MinIO opt-in suites.
- `.agent_docs/git-divergences.md` : register of where git support differs from standard git, with
  rationale and ranked gaps (BL-0027).
- `.agent_docs/lineage.md` : the C# lineage, why it is no longer a reference, design decisions.
- `.agent_docs/agent.md` : the CLI agent, its config, and the terminal invariants it depends on.
- `.agent_docs/dependencies.md` : dependencies pinned off crates.io (datafusion git revision), why, and the exit condition (BL-0089).
- `.agent_docs/screens.md` : the seven browser screens on the app-design system, the shared `app_shell`, the embedded assets and their sync, and the mobile rules (SPEC-0134: breakpoints 900 and 600 in `fsa.css`, explorer action sheet, `make test-mobile`).
- `.agent_docs/search.md` : search tools, per-project index modes and auto indexing,
  BM25/RAG/reranking config, per-backend caveats.

Restore of a backup (SPEC-0136 R5): `fsa restore <snapshot|latest> --endpoint --bucket`, engine `backup/restore.rs`, tests `e2e_0136_r5`. Details in `.agent_docs/config.md`, "Restore".
