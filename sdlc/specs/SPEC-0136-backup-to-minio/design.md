# SPEC-0136 design

## Modules
`crates/core/src/backup/`: `objects.rs` (the S3 client of the backup bucket: put, get, head, list, delete), `dump.rs` (table plan, NDJSON codec, one transaction per database), `archive.rs` (manifest, tar.gz build and verified read), `run.rs` (one backup, files, retention), `service.rs` (one at a time, `backup_run` rows, schedule loop, activity row), `restore.rs`, `fake_s3.rs` (test only).

## Decisions
- DEC-001 `ServerConfig.backup` is the fifteenth section, last in `SECTIONS`. `access_key` and `secret_key` use the existing secret split. `Debug` prints it only when it differs from the default, so the recorded Debug values of the config tests do not move.
- DEC-002 The table plan is computed from the four `schema()` functions, column migrations included. Exclusions are one list with a reason each: `local_session` and `mfa_proof` (sessions), `export_links` (export links), `derived_job`, `conversion_job`, `backup_run` (transient jobs). A table with a `volume_id` column is read per project with `volume_id` in the WHERE.
- DEC-003 One transaction per physical database; on PostgreSQL it is set to REPEATABLE READ first, since READ COMMITTED would let two tables disagree.
- DEC-004 NDJSON: one object per row, a binary value is `{"$hex": ".."}`. Files `tables/<store>.<table>.ndjson`; per volume rows of every project share one file.
- DEC-005 Order of a backup: dump rows, copy blobs, upload the snapshot, then retention. A snapshot therefore never lists a blob that was not copied.
- DEC-006 The blobs of a project are the keys its blob store lists plus the keys its rows reference, minus `export:` keys. A referenced blob that cannot be read fails the backup; an unreferenced one that disappeared meanwhile is skipped.
- DEC-007 Master key fingerprint: sha256 of a fixed label followed by the key.
- DEC-008 Run state is the admin table `backup_run`. At start every `running` row becomes `failed`. The last attempt is the newest `started_at`; no row means due now. A second run is refused with `ERR_NO_CLOBBER` (409), no new error code.
- DEC-009 Retention orders snapshots by name (the name starts with the UTC time). It reads every retained manifest before removing any blob; one unreadable manifest means no blob is removed. A retention failure leaves the run successful and is written in its error field.
- DEC-010 Restore checks everything first (archive checksums, versions, fingerprint, empty destination, every blob present), then writes blobs, meta, git, OAuth and the admin store last in one transaction, so an interrupted restore leaves no account and no project and can be run again.
- DEC-011 The `infra` row of `server_setting` describes where the old server kept its data. Restore replaces its content with the stores of the destination, otherwise the next start would leave the restored data.
- DEC-012 Tests drive the real S3 client against an in process fake on the loopback interface.

## Failure modes and limits
- The snapshot is built in memory and sent in one PUT (5 GiB S3 ceiling).
- A file removed between the row dump and the blob copy fails that backup; the next due date retries.
- A server started from a configuration file takes no install hold, so restore cannot detect it.
- Search indexes and vectors are not saved; they are recalculated after a restore.
