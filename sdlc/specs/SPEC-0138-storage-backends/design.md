# SPEC-0138 design

- DEC-001 Admin tables `storage_backend` (id, name, kind, config json, secret_enc, created_at, created_by) and
  `storage_backend_access` (backend_id, person); nullable column `project.backend_id` (column migration). `BackendStore`
  (`storage/backends/`) over the admin database; the dump plan takes the tables automatically.
- DEC-002 Resolution: `RelationalRegistry` holds the `BackendStore` (attached by `build_admin_store`) and the master key;
  `storage::backends::blob_store(config, registry, project)` reads the project row, then the backend, then builds the store; a
  project with no `backend_id` (tests, legacy configs) falls back to `infra.blob`, and `none` there is an error.
- DEC-003 `infra.blob.backend` accepts `none`; `install::first_start` sets it. A config file install keeps its blob store and is
  migrated to `default` (R5) as soon as it has projects.
- DEC-004 Kinds: `local` {dir, bucket_prefix}, `s3` {endpoint, region, bucket_prefix} + secrets {access_key, secret_key}. The
  bucket of a project is `bucket_prefix + project_id`, so a migrated `default` keeps its layout byte for byte.
- DEC-005 Probe: `ensure_bucket`, put, get, delete of one object in a throwaway bucket, always cleaned.
- DEC-006 Backup: the dump already carries both tables; `copy_blobs` and the restore build each project's store from its backend
  row; a snapshot with no backend rows restores through `infra.blob` as before.
- DEC-007 Stories: US-0398 store, resolution, migration; US-0399 access and project creation; US-0400 screen, routes, tools;
  US-0401 backup, restore and docs. Part 2 stories follow.
