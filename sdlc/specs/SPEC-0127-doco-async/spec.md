# SPEC-0127: doco asynchronous conversion

Status: specified
Nature: FEAT. Approved at C1 and C2 of the /sdlc-auto run (scenarios S1 to S9, about 77 tests).

## Context
doco (`~/projects/perso/doco`, running on `http://127.0.0.1:5003/api/v1`, no token on that instance, token optional elsewhere, header configurable) is a job service:
- enqueue: `POST /jobs` multipart `file`, optional text part `wait` (1..60 s). 202 with the job report, or 200 when the job ended in time.
- status: `GET /jobs?state=&page_size=&marker=` (newest first, `{jobs:[{id,state,status,result_available,input,submitted_at,started_at,finished_at}], next_marker}`, page_size max 100) and `GET /jobs/{id}`. No filter by id list: filter locally.
- result: `GET /jobs/{id}/result` returns `{id,state,status,document_md,document_text_md,manifest,files[]}`; counts a retrieval; 410 after purge.
- states: Queued, Running, "Preview ready", Completed, Partial, Failed, Cancelled.
Today the converters registry (SPEC-0106, `settings/converter*.rs`, forms `program` and `http`) builds a `DocService` whose `convert(bytes,name)->Conversion` is synchronous; `core/fs_ops.rs` (`write_companion`, `rebuild_companion`) writes the companion; `search/derived/conversion.rs` rebuilds on source change.

## Requirements
- FR-1 New converter form `doco` (registry, admin tools, REST, `/app/converters` screen, validation, write only secret) with fields: url (base `.../api/v1`), auth header and token (optional), mode `async` (default for this form) or `sync`, poll interval seconds (default 5), max consecutive poll errors (default 20), timeout.
- FR-2 Doco client module: enqueue, list walk (stop when every tracked id found or older than the oldest tracked submission), single status fallback (404 = Failed "job not found"), result. Response size capped by `max_input_bytes`; token never in an error, row or log.
- FR-3 Sync mode: enqueue with `wait`; 200 Completed or Partial then `/result`; 202 or not finished: keep polling until the converter timeout; 200 is never taken as Markdown. The result becomes a `Conversion` (markdown = `document_md`, files, manifest) so existing artifact handling is reused.
- FR-4 Async mode: `convert` for the doco form enqueues, records a tracker row and returns "accepted" to the caller (`fs.documentize`, `fs.write_bytes` flag, `fs.recalculate kind conversion`, scheduler rebuild all report a tracked job instead of the converted file).
- FR-5 Tracker: admin store table `conversion_job` (id, project, path, source_sha256, converter_id, doco_job_id, state pending|done|failed|superseded, doco_state, attempts, errors, error text, created/updated/finished) in SQLite and PostgreSQL, schema golden updated. Survives restart.
- FR-6 Poller: one background task per server, runs only while pending rows exist, interval from the converter, one list walk per cycle for all tracked ids of that converter; claim a row before `/result` (two servers never both fetch); `/result` called exactly once per job; the bytes are kept in the row/blob until the companion write succeeds, write retried without a second `/result`; consecutive poll errors above the limit mark Failed; 410/404 on result marks Failed with the reason; Failed/Cancelled from doco marks Failed with its reason; a deleted converter or changed kind marks Failed "converter removed".
- FR-7 Writing: through the existing engine (no clobber, converted origin, artifacts, `index_companion`); skip when the source changed (sha differs, row superseded) or was deleted; a manual companion is never overwritten.
- FR-8 UI: REST `GET /api/fs/{mount}/conversion-status?path=` (member only, project scoped, optional list of paths) returning per file `converting|done|failed` with the reason; explorer and file metadata screens show it and poll it every 3 s only while a file is converting and the tab visible (`conversion.js`, no inline script or style). Separate from the server poller.
- FR-9 Compatibility: `program` and `http` converters unchanged; tool contract golden and counts unchanged unless a tool is added (none planned; add none).
- FR-10 Live tests against doco on 5003 (async PDF, sync PDF, corrupt file Failed, unreachable port). A doco bug stops the run and is reported; doco is never modified.

## Auto decisions
- AUTO-001 poller in-process per server, DB claim for safety (no external queue).
- AUTO-002 result bytes held in the tracker row (`result_json` text column) until written, no blob store use.
