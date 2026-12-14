# SPEC-0139 design

- DEC-001 `storage/blob/gdrive.rs`: `GdriveBlobStore { api, root_id, folder_name, folder_id }` with its own small Drive client
  (`GdriveApi`): token cache, `send` with the retry of `drive::google`. Endpoints from `DriveConfig` (`test_base`).
- DEC-002 `build::store_for` takes the `DriveConfig` (client id and secret); kind `gdrive` config `{root_id, bucket_prefix}`,
  secrets `{refresh_token}`.
- DEC-003 Connect: `storage::backends::connect` keeps pending connections in memory (state, admin, name, access, or an existing
  backend id) for ten minutes; the callback `/app/storage/gdrive/callback` completes it. The root folder is created at that
  point and its id stored in the config.
- DEC-004 Names: a blob is a file named by its key; Drive allows equal names, so `put` looks the name up first and updates, and
  a lookup that finds several uses the oldest and logs the extra ones.
- DEC-005 Stories: US-0402 Drive store and fake, US-0403 connect flow and surfaces, US-0404 docs and landing.
