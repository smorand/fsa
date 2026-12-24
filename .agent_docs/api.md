# The `/api/fs` REST plane

Mounted only when `api.enabled` is true (default). Two families share one guard:
a **bytes plane** for a UI or a script (browse, upload, download, zip) and
**endpoint for endpoint parity with the `fs.*` tools**, which calls the very same
`core::fs_ops` functions the tools call. Every route is asserted against the
documentation table by a test, so a route cannot ship undocumented.

Implementation: `api/dataplane.rs` (routes), `api/openapi.rs` (spec plus UI).

## Auth rules

| Route group | Bearer | Membership |
|---|---|---|
| `/api/fs/roots` | required | none (the answer *is* the ACL for the caller) |
| `/api/fs/{mount_id}/**` | required | `require_member(mount_id, person)` |
| `/api/admin/projects/{project_id}/quota` | required | none: the tool's own gate (admin, or owner; a non admin gets 403 even for a missing project) |
| `/api/admin/{providers,models,defaults,setting-changes,converters,converter-default,projects/{id}/converter}/**` | required | none: platform admin only, reading included (the tool's own gate, `ERR_FORBIDDEN: '<person>' is not a platform admin`) |
| `/api/swagger.json`, `/api/docs`, `/api/docs/*` | none | none |

The bearer comes from the configured header (`auth.jwt.header`, default
`X-Forwarded-Authorization`) then `Authorization`; `Basic` is accepted with the
token as the password. A 401 body is `{"error": "ERR_UNAUTHENTICATED", "detail":
"ERR_UNAUTHENTICATED: ..."}`; `detail` repeats the code, matching the reference.

## Bytes plane

| Method | Path | Parameters | Purpose |
|---|---|---|---|
| GET | `/api/fs/roots` | none | `{person, roots[{mount_id, owner}]}` |
| GET | `/api/fs/{mount_id}/list` | query `path` (default `/`) | listing for a browser: directories first, then names caselessly; entries carry `name`, `kind`, `size`, `mtime` |
| POST | `/api/fs/{mount_id}/mkdir` | body `path` | create with parents, idempotent |
| POST | `/api/fs/{mount_id}/delete` | body `path` | **hard** delete (no trash), file or subtree; 404 `{detail}` when absent |
| POST | `/api/fs/{mount_id}/move` | body `source`, `destination` | rename or relocate; 404 `{detail}` when the source is absent |
| POST | `/api/fs/{mount_id}/upload` | multipart: file parts, field `directory` (destination, default `/`), repeated field `paths` (per file relative path), field `trigger_documentation_service` (`"true"`/`"1"`) | `{written[], count, documentation[]}` |
| GET | `/api/fs/{mount_id}/download` | query `path` (required) | raw bytes as an attachment, MIME guessed |
| GET | `/api/fs/{mount_id}/download-zip` | query `path` (default `/`) | subtree as a zip, entry names relative to that root |
| POST | `/api/fs/{mount_id}/export-zip` | body `{"paths": [...]}` | `{"url"}` single use link, same function as `fs.export_zip` |
| POST | `/api/fs/{mount_id}/extract-archive` | body `{"path", "destination"?, "overwrite"?, "password"?}` | `{destination, files_written, dirs_created, bytes_written}`, same function as `fs.extract_archive` (SPEC-0015) |
| GET | `/api/admin/projects/{project_id}/quota` | none | `{project_id, max_mb, used_bytes}`, the body of `admin.get_project_quota` byte for byte, same function (SPEC-0020 DEC-006) |
| GET | `/api/admin/projects/{project_id}/disk-usage` | query `limit` (1 to 500, default 100) | `{project_id, max_mb, used_bytes, file_count, truncated, entries}`, the body of `admin.get_project_disk_usage` byte for byte, same function (SPEC-0047 DEC-009); a non numeric `limit` gets the cap refusal |
| GET | `/api/admin/projects/{project_id}/folder-usage` | query `folder` (default `/`; `folder=` empty is refused), `limit` (1 to 500, default 100) | `{project_id, max_mb, used_bytes, folder, item_count, truncated, items}`, the body of `admin.get_project_folder_usage` byte for byte, same function (SPEC-0049 DEC-009) |

### Registry routes (SPEC-0102 US-0288, `api/admin_settings.rs`)

Twelve routes, platform admin only, each calling the `tools::models` function of the matching `admin.*`
tool (the handlers add only `person_of`, input shaping and `error_response`). JSON bodies equal the tool
inputs, answers and `{error, detail}` refusals equal the tools'. Mounted by `api::router` with the data
plane, so they vanish with `api.enabled: false`; documented in `/api/swagger.json` (12 `Op` rows, 5 body
schemas). `REST_ROUTES` keys a route ending in a path parameter by its braces (`{provider_id}`).

| Method | Path | Input | Tool |
|---|---|---|---|
| POST, GET | `/api/admin/providers` | body (`name`, `endpoint`, `auth_scheme`, `secret`); query `marker` | `admin.create_provider`, `admin.list_providers` |
| PATCH, DELETE | `/api/admin/providers/{provider_id}` | body (`name`, `endpoint`, `auth_scheme`, `secret`, `clear_secret`) | `admin.update_provider`, `admin.delete_provider` |
| POST, GET | `/api/admin/models` | body (`provider_id`, `name`, `kind`, `dimension`, `max_input_tokens`); query `provider_id`, `kind`, `marker` | `admin.create_model`, `admin.list_models` |
| PATCH, DELETE | `/api/admin/models/{model_id}` | body (`name`, `dimension`, `max_input_tokens`) | `admin.update_model`, `admin.delete_model` |
| GET | `/api/admin/defaults` | none | `admin.get_default_models` |
| PUT, DELETE | `/api/admin/defaults/{kind}` | PUT body `{model_id}` | `admin.set_default_model`, `admin.clear_default_model` |
| GET | `/api/admin/setting-changes` | query `marker` | `admin.list_setting_changes` |
| GET | `/api/admin/activity` | query `from`, `to` (ISO date or datetime, inclusive), `person`, `op`, `project` (repeatable), `target` (regex over `project:path`, max 200 chars, `case=1` for case sensitive), `kind` (`file`, `setting`, `all`), `marker`, `page_size` (1..200, default 50) | no tool (SPEC-0133) |
| GET | `/api/admin/activity/facets` | none | no tool; distinct `persons`, `ops`, `projects`, 500 each at most |
| POST, GET | `/api/admin/converters` | body (converter fields); query `marker` | `admin.create_converter`, `admin.list_converters` |
| PATCH, DELETE | `/api/admin/converters/{converter_id}` | body (converter fields, `clear_secret`) | `admin.update_converter`, `admin.delete_converter` |
| GET, PUT, DELETE | `/api/admin/converter-default` | PUT body `converter_id` | `admin.get_default_converter`, `admin.set_default_converter`, `admin.clear_default_converter` |
| GET, PUT, DELETE | `/api/admin/projects/{project_id}/converter` | PUT body `converter_id` | `admin.get_project_converter`, `admin.set_project_converter`, `admin.clear_project_converter` |

`trigger_documentation_service` on the upload applies to **every** file of the
form, and only `"true"` or `"1"` turn it on, because a form field is free text and
a typo must not silently spend minutes of a converter's time. Eligibility is
validated for all files through the engine's own gate **before the first byte is
written**, so a mixed batch is refused with `ERR_NOT_SUPPORTED` (501) and nothing
is stored. The response gains `documentation`, one entry per written file in
order: `{md_path, bytes_written}`, `{error: {code, message}}`, or `null` when the
flag was off. A conversion that fails after the source was written is reported
there and never rolls the upload back.

`delete` and `move` behave exactly like their tools: `delete` accepts `recursive`
(required for a non empty directory) and `trash` (default true, so a delete is
recoverable and audited), `move` accepts `overwrite` (default false). They used to
call the volume client directly, which skipped the trash, ignored
`safety.allow_hard_delete`, dropped a whole tree without `recursive` and wrote no
audit entry: the same operation through two doors behaved differently and the REST
door was the destructive one. Attachment responses send the filename twice
(sanitized ASCII plus RFC 5987 `filename*`) so unicode names survive.

## Tool parity, GET

Query parameter names are the tool parameter names, and the payload is the tool
payload (see `.agent_docs/tools.md` for the return keys). `mount_id` is the path
segment; `path` is required unless stated.

| Path | Query parameters | Tool |
|---|---|---|
| `read` | `path`, `offset_lines=0`, `limit_lines=2000`, `line_numbered=true` | `fs.read` |
| `read-bytes` | `path`, `offset_bytes=0`, `length_bytes=65536` | `fs.read_bytes` |
| `read-lines` | `path`, `start_line`, `end_line` (both required) | `fs.read_lines` |
| `read-section` | `path`, `anchor_line` (required), `max_lines=200` | `fs.read_section` |
| `head` / `tail` | `path`, `lines=20` | `fs.head` / `fs.tail` |
| `stat` | `path` | `fs.stat` |
| `exists` | `path` | `fs.exists` |
| `hash` | `path`, `algo=sha256` | `fs.hash` |
| `count-lines` | `path` | `fs.count_lines` |
| `glob` | `pattern` (required), `root=/`, `exclude_patterns` (repeatable) | `fs.glob` |
| `grep` | `pattern` (required), `root=/`, `include_glob`, `exclude_glob`, `regex=true`, `case_sensitive=true`, `output_mode=content`, `context_lines=0`, `max_matches=100` | `fs.grep` |
| `tree` | `path=/`, `max_depth=3`, `exclude_patterns` (repeatable), `with_sizes=false` | `fs.tree` |
| `find-definition` | `name` (required), `root=/`, `kind` | `fs.find_definition` |
| `find-references` | `name` (required), `root=/` | `fs.find_references` |
| `diff` (route `GET /api/fs/diff`, no `{mount_id}` segment) | `mount_id_a`, `path_a`, `mount_id_b`, `path_b` (all four required), `context_lines` (optional) | `fs.diff_files` |
| `audit-log` | `since` (number), `limit=20` | `fs.audit_log` |
| `images` | `path`, `marker` | `fs.list_images` |
| `image` | `path`, `id` (required) | `fs.get_image` |
| `image-file` | `path`, `id` (required); the picture bytes as a download, media type from its format, `attachment; filename="<id>.<ext>"`, REST only (SPEC-0104) | none |
| `tables` | `path`, `marker` | `fs.list_tables` |
| `table` | `path`, `id` (required), `format=markdown` | `fs.get_table` |
| `document-view` | `path`, `captions=true`, `table_mode=markdown`, `view=standard` (`text`, `full`) | `fs.get_document_view` |
| `structure` | `path`, `marker` (`headings[{level,title,page}]`, empty for an older or built in conversion) | `fs.get_document_structure` |

`GET /api/fs/diff` (2026-10-20, SPEC-0045) spans two projects, so it sits outside
`/api/fs/{mount_id}/**`: Bearer only, and `fs.diff_files` authorizes each side. The
answer is the tool's `{identical, diff}`. A missing or blank value (spaces only)
is 400 `ERR_INVALID_ARGUMENT` with the message `'<name>' is required`, the first
missing one in the order `mount_id_a`, `path_a`, `mount_id_b`, `path_b`.
`context_lines` (2026-10-20, SPEC-0046) is optional, default 3, a whole number from 0 to
10000000; the first occurrence counts and an empty value is refused, not ignored. A refusal is
400 `ERR_INVALID_ARGUMENT: 'context_lines' must be a whole number from 0 to 10000000`, checked after the
missing value check and before anything else.

The artifact routes, five from SPEC-0019 and `structure` and `image-file` from SPEC-0104 (2026-10-10, SPEC-0019 DEC-001) call `tools::artifacts`, the
functions the tools call, so the body is byte for byte the tool's text (pinned by
E2E-033/049/067 in `tools/artifacts.rs`). A refusal maps through the usual table:
`ERR_NOT_FOUND` 404, `ERR_INVALID_ARGUMENT` 400, a non member 403.

A missing required value or an unparsable one is `ERR_INVALID_ARGUMENT` (400),
never a silent default. Booleans accept `true/false/1/0`. A repeatable parameter
is read with every occurrence in order (`?exclude_patterns=a&exclude_patterns=b`).

## Tool parity, POST

JSON body, snake_case, same names and defaults as the tool minus `mount_id`.

| Path | Body | Tool |
|---|---|---|
| `read-many` | `paths` (required), `per_file_cap_lines=500` | `fs.read_many` |
| `write` | `path`, `content`, `overwrite=false`, `create_parents=true` | `fs.write` |
| `append` | `path`, `content`, `create=false` | `fs.append` |
| `create-empty` | `path`, `exist_ok=false` | `fs.create_empty` |
| `copy` | `source`, `destination`, `overwrite=false`, `recursive=false` | `fs.copy` |
| `edit` | `path`, `old_string`, `new_string`, `replace_all=false`, `dry_run=false` | `fs.edit` |
| `multi-edit` | `path`, `edits` (array), `dry_run=false` | `fs.multi_edit` |
| `search-replace` | `path`, `search_block`, `replace_block`, `fuzzy=false` | `fs.search_replace` |
| `insert-at-line` | `path`, `line`, `content` | `fs.insert_at_line` |
| `apply-patch` | `patch_text` | `fs.apply_patch` |
| `extract-text` | `path`, `max_chars=200000`, `preview_chars=4000`, `refresh=false` | `fs.extract_text` |
| `write-docx` | `path`, `markdown`, `title=null`, `overwrite=false` | `fs.write_docx` |
| `write-bytes` | `path`, `base64`, `overwrite=false`, `create_parents=true`, `trigger_documentation_service=false` | `fs.write_bytes` |
| `documentize` | `path`, `overwrite=false` | `fs.documentize` |

Bodies go through the same tolerant accessors as `tools/call` arguments, so a
REST body and an MCP argument object behave identically (a string array accepts an
array, a bare string, or a comma separated string).

`apply-patch` is the one endpoint that does not call `fs_ops` directly: there is
no `fs_ops::apply_patch`, so it dispatches to the registered `fs.apply_patch`
tool (a documented TODO at the call site) and answers `ERR_NOT_SUPPORTED` if that
tool is not registered. No logic is duplicated either way.

Apart from the three project usage reads and the registry routes above, the `admin.*` and `git.*` tools have no REST counterpart.

### Search indexing

Every route above that mutates content runs the same auto index hooks as its
`fs.*` twin, from `search/indexer.rs`: one helper per operation, called from both
doors, so the two cannot drift. `create-empty` runs none, because an empty file
has nothing to index, and neither does `fs.create_empty`. Hooks run on the
success path only, so a refused write leaves the index untouched. See
`.agent_docs/search.md` for the per-project mode that gates them.

## Error mapping

Body is always `{"error": "ERR_*", "detail": "ERR_*: message"}`, except the bytes
plane short circuits which answer `{"detail": "..."}` with 404, matching the
reference.

| Code | Status |
|---|---|
| `ERR_UNAUTHENTICATED` | 401 |
| `ERR_FORBIDDEN` | 403 |
| `ERR_PROJECT_NOT_FOUND`, `ERR_NOT_FOUND` | 404 |
| `ERR_NO_CLOBBER` | 409 |
| `ERR_PASSWORD_REQUIRED` | 428 (SPEC-0015: missing or wrong archive password, retry with it) |
| `ERR_PATH_OUT_OF_BOUNDS`, `ERR_INVALID_ARGUMENT` | 400 |
| `ERR_PROJECT_QUOTA_EXCEEDED` | 507 (SPEC-0020: the write would push the project over its storage limit; `/upload`, `/extract-archive` and the other growing routes share the tool path, so the same message; `/move` and `/delete` are never refused for quota) |
| `ERR_EDIT_WITHOUT_PRIOR_READ`, `ERR_AMBIGUOUS_MATCH`, `ERR_NO_MATCH`, `ERR_WRITE_QUOTA_EXCEEDED`, `ERR_NOT_SUPPORTED`, `ERR_PROJECT_EXISTS`, `ERR_INTERNAL_ERROR` | 500 (no explicit mapping, fallback) |

The 500 fallback row is a faithful copy of the reference map and part of the
pinned contract; it is why a quota rejection reaches a REST client as 500.

## Body limits

| Limit | Value | Why |
|---|---|---|
| JSON endpoints | 30 MiB | axum defaults to 2 MiB, far below what the reference (Kestrel `MaxRequestBodySize`) accepts, so a large `write` would fail on one server only |
| `upload` (multipart) | 128 MiB | the ASP.NET Core `MultipartBodyLengthLimit` the reference runs with |

## OpenAPI surface

* `GET /api/swagger.json`: OpenAPI 3.0.1, built per request from the live state.
* `GET /api/docs` (and `/api/docs/`): Swagger UI, assets served from the copy
  embedded in `utoipa-swagger-ui`, so the page works with no network access.
* Both are **public**: the reference guards only the MCP prefix, and an
  unauthenticated client still needs the docs to learn how to authenticate.

**Descriptions are inherited from the tool registry, never written on the
endpoint.** For each route, `api/openapi.rs` maps `/api/fs/{mount_id}/{sub}` to
the tool `fs.{sub with hyphens replaced by underscores}` (overrides: `list` to
`fs.list_dir`, `roots` to `fs.list_allowed_roots`), then copies the tool
description into `summary`/`description` and each tool parameter description onto
the matching REST parameter or request body field. Consequences, all deliberate:

* documenting a tool parameter documents the REST endpoint at the same time;
* **the Swagger page doubles as an audit of the LLM facing tool docs**: a blank
  description there means a blank description in the tool schema;
* **REST parameter names must equal the tool parameter names**, which is why
  `/read-bytes` takes `offset_bytes` and `length_bytes` rather than `offset` and
  `length`. Rename one side and the description silently disappears.

The bytes plane routes have no tool, so they carry the small explicit summaries in
`REST_ONLY` / `REST_ONLY_PARAMS`. `upload` is the one route whose body is a form:
its `multipart/form-data` schema is rendered inline by `upload_request_body`
rather than living in `SCHEMAS` (which renders JSON bodies only, and has no way to
spell a binary part), and its field descriptions go through the same lookup as
every other parameter. `/health` is documented without a tool. The
three git HTTP paths appear only when `git.enabled`, mirroring the router. The
route and body shapes themselves live in the `OPERATIONS` and `SCHEMAS` tables,
because the REST surface is not the tool surface (`mkdir` takes only `path` while
`fs.mkdir` also takes `parents` and `exist_ok`).

## The models screen (SPEC-0102 US-0289, 2026-11-22)

`GET /app/models` and eight form posts `POST /app/models/{provider/create, provider/update, provider/delete,
model/create, model/update, model/delete, default/set, default/clear}` (`models_screen.rs`), always mounted
outside `api.enabled`. Form fields are named like the tool inputs plus `csrf_token`. Identity is the token
screen's `resolve_person` (header, bearer, `mcpfs_token` cookie). The single use token (one `CsrfStore` per
router, bound to the person, a page load issues a new one) is required only for a cookie identity; a missing,
used or foreign token answers 403 `{"error":"ERR_FORBIDDEN","detail":"missing or invalid csrf_token"}`.
A success answers 303 to `/app/models`; a refused action renders the page again with the refusal text
(`ERR_<CODE>: <text>`) and the status of the error; an ordinary member gets 403 with
`ERR_FORBIDDEN: '<person>' is not a platform admin` and no page. Empty optional fields are fields not given;
an empty secret on `provider/update` keeps the stored secret, `clear_secret=true` removes it.

## The file metadata screen (SPEC-0111, 2026-11-26)

`GET /app/file-metadata?mount_id=&path=[&set_id=&chunk=&marker=&images_marker=&tables_marker=&headings_marker=]` and
`POST /app/file-metadata/recalculate` (form `mount_id`, `path`, `kind` `search_index|chunks`, `set_id`,
`csrf_token`), `file_metadata_screen.rs`, always mounted outside `api.enabled`. Same identity (`resolve_person`) and
one time token (own `CsrfStore`, required only for a cookie identity, membership checked before the token) as
`/app/models`. Every datum is read through the typed function of a tool: `artifacts::{document_view (view text),
list_images, list_tables, document_structure}`, `chunks::{list_chunk_sets, list_chunks, get_chunk}`,
`derived::{list_derived_jobs, recalculate}`; a `not found` of an artifact read is the empty state `No conversion yet`.
Status: 200, 401 JSON without identity, 403 not a member or bad token, 404 `file not found`, 400 for a folder or a
bad `chunk`/marker, the tool status for a refused recalculation. The POST answers the page (200) with the job
answer (`data-answer-job`), not a redirect. A page issues one token shared by its two forms, so pressing one
form uses it up and the next press needs a fresh page. The text is cut at 20000 characters, lists at 100 rows;
a 10000 chunk set is never read whole (`list_chunks` 101 rows, `get_chunk` a window of 3).

## Converter routes (SPEC-0106)

The five route families of the converters table above call the same functions as the `admin.*converter*`
tools and are platform administrator only. `/app/converters` is the browser screen (session cookie plus one
time form token, as `/app/models`): converters with `Secret stored` or `No secret`, the default, the project
choices and the latest 20 converter changes.

## Server settings routes and screen (SPEC-0114, 2026-11-26)

`GET /api/admin/settings`, `GET /api/admin/settings/{section}`, `PUT /api/admin/settings/{section}` with body `{"value": {...}}` (same answers and refusals as the tools, platform admin only, 403 otherwise). The screen `GET /app/settings` and `POST /app/settings/set` (form `section`, `value` a JSON object, `csrf_token`) is `settings_screen.rs`: sections with source and restart flag, secrets as `set, ends with ....`, one form per section, the latest 20 changes of kind `setting`. A refused value renders the page again with the refusal (400); a used or absent token is 403 for a cookie request.

`POST /api/fs/{mount_id}/recalculate?path=..&kind=search_index|chunks|conversion` (optional `set_id`, v0.38.0) is the REST face of `fs.recalculate`, called by the explorer row icons (search entries, convert again). The file metadata screen shows its recalculate buttons first, on one line.

`GET /api/fs/{mount_id}/selection-info?path=..&path=..` (SPEC-0132, `tools/selection_info.rs`, REST only, members only) answers `{files, folders, bytes, up_to_date, searchable, missing}` for the explorer Info action: folders expand to their files (trash left out, a file named twice counts once), `up_to_date` = files with no eligible converter or whose stored conversion was made from the current bytes, `searchable` = files readable as text while the project index mode is active, `missing` = paths no longer there. More than 500 paths is `400` (`at most 500 per request`), judged before any path is resolved. `POST /api/fs/{mount_id}/mkdir` also refuses, on the raw path and before anything is created, an empty name, `.` and `..` segments, an empty segment (`a//b`), a segment over 255 characters and control characters (`check_folder_name` in `api/dataplane.rs`, REST only); a file on the way is refused by the store in one transaction. Tests: `cargo test -p fsa-core --lib -- e2e_0132_`.

## Activity log search (SPEC-0133, 2026-12-05)

`GET /api/admin/activity` (platform admin only, 403 otherwise) answers `{entries, marker, truncated}`, newest first, file activity (`source: file`, table `activity_log`) merged with platform setting changes (`source: setting`, table `setting_change`: `op` is the action, `path` is `<target_kind> <target_name>`, `project` empty, so a `project` filter leaves them out). Every refusal is 400 `ERR_INVALID_ARGUMENT`: inverted range, unreadable date, unknown `kind`, `page_size` outside 1..200, bad `marker`, a `target` over 200 characters or that does not compile (the message carries the parse error). Pagination is keyset on `(at, id)`: rows that arrive during a listing are newer, so they never shift a page. SQL prefilters date, person, op and project; the `regex` crate (linear time, no backtracking) tests `project + ":" + path` in the application over pages of 1000 candidates, stopping at `page_size` matches or after 20000 rows scanned, then `truncated: true` and the marker continues. Code: `activity.rs` (`Filters::from_pairs`, `search`), route in `api/admin_settings.rs`. Tests: `cargo test -p fsa-core --lib -- activity_e2e e2e_0133`.

## Google Drive routes (SPEC-0137)
`GET /api/drive` (state of the caller: connected, her owned projects with their link), `PUT /api/drive/links/{project}` body `{folder, target_dir}`, `DELETE /api/drive/links/{project}`, `POST /api/drive/links/{project}/sync` (202, runs in the background, 409 when one is running), `DELETE /api/drive/account`. A cookie request that changes state needs a same site `Origin`; bearer and token requests are exempt. Browser: `/app/drive`, `/app/drive/connect`, `/app/drive/callback`, four form posts with the single use `csrf_token`.

The same operations are the six `admin.drive_*` MCP tools (`tools/drive.rs`). A connection begun by `admin.drive_connect` may finish in a browser with no session of this server (the one use `state` is the proof); one begun in the browser needs that browser's session.

## Mint a personal access token (SPEC-0145, updated SPEC-0146)

`POST /api/access-tokens`, body `{name, days?}` (days 1 to 365, default 90). The bearer MUST be an OIDC user token (`auth.oidc.enabled`, `x-fsa-local-kind: oidc`, audience matching `auth.oidc.audience` or `auth.oidc.extra_audiences`); the answer is 201 `{token_id, token, prefix, expires_at}` and `token` is shown once. Same engine as `/app/access-tokens` (`Accounts::create_pat`). Refusals: 401 no, invalid, expired or foreign audience token, OIDC off, domain not allowed; 403 a PAT, static JWT, service token or cookie caller, or a disabled account; 409 an active token of that name; 400 bad name, days or body. One activity line `access_token.create`, never the token.

## RFC 9728 Protected Resource Metadata and OAuth2 admin fields (SPEC-0146)

- When `auth.oidc.enabled` is true, public `GET /.well-known/oauth-protected-resource` and `GET /.well-known/oauth-protected-resource/mcp` advertise `resource`, `authorization_servers`, `scopes_supported`, and `bearer_methods_supported`.
- HTTP 401 on `/mcp` and `/api/*` carries `WWW-Authenticate: Bearer resource_metadata="..."` (plus `error="invalid_token"` when a token was presented, and `scope="..."` when `required_scopes` is set); missing required scope returns HTTP 403 with `error="insufficient_scope"`.
- `POST/PATCH /api/admin/providers` and `POST/PATCH /api/admin/converters` (form `doco`) accept optional `oauth_token_url`, `oauth_client_id`, `oauth_scope`, and `oauth_resource` fields alongside the write only encrypted `secret`. Tests: `cargo test -p fsa-core --lib -- e2e_0146_`.
