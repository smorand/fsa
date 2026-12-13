# SPEC-0137 design

- DEC-001 `drive` is the sixteenth settings section (last in `SECTIONS`), model: `backup`. A serde skipped `test_base` points the
  four Google endpoints at the in process fake.
- DEC-002 Three admin tables: `drive_account` (person, email, `secret_enc`, connected_at), `drive_link` (project_id,
  folder_id, folder_name, target_dir, owner, state ok|reconnect|error, last_at, last_status, last_summary, last_error),
  `drive_file` (project_id, drive_id, path, version, absent). Dumped by the backup plan automatically (no `volume_id`).
  `holds_encrypted` probes `drive_account` too.
- DEC-003 Code in `crates/core/src/drive/` (`google.rs` client, `store.rs`, `sync.rs`, `service.rs` schedule, `fake.rs` test
  Google), screen and routes in `drive_screen.rs`. Writes go through `fs_ops::write_bytes_documented` and `search::indexer`.
- DEC-004 OAuth `state`: in memory store with ten minute expiry bound to the person; the callback also needs the same session.
- DEC-005 One sync per project at a time: process wide claim set (409 `ERR_NO_CLOBBER`).
- DEC-006 Retries: 429 and 5xx up to 3 attempts, backoff 200 ms times 2^n.
- DEC-007 Version key: `md5Checksum` else `version`. Absent means missing from a complete walk; a truncated walk marks nothing.
- DEC-008 Stories: US-0393 settings, US-0394 store and Google client, US-0395 account connect, US-0396 sync engine and
  schedule, US-0397 screen, API, docs.
