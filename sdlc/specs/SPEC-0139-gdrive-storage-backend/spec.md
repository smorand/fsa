# SPEC-0139: Google Drive storage backend kind

Status: landed
Nature: FEAT
Target version: v0.49.0
Part 2 of 2 of the cut of SPEC-0138 (the registry).

## Scope
A third backend kind, `gdrive`, next to `local` and `s3`. The platform admin connects a Google account (OAuth, scope
`drive.file`: fsa only sees what it created) and fsa keeps the blobs of the projects of that backend in Drive: a root folder
`fsa blobs`, one folder per project named `<bucket_prefix><project>`, one file per blob named by its key. The OAuth client is
the one of the `drive` settings section (SPEC-0137). The connection starts from the screen or from `admin.create_storage_backend
kind=gdrive`, which returns the Google URL; Google returns to the server which tests and saves the backend.

Out of scope: moving a project between backends, shared drives, Drive quota management, SharePoint (BL-0163).

## Requirements (EARS)
- **G1 Store.** The kind shall implement `BlobBackend` over Drive: put (create or replace), get with range, exists, delete
  (permanent), list (every page), ensure and remove of the project folder, modified time; names are looked up in the project
  folder; rate limits and server errors are retried; an expired access token is refreshed once.
- **G2 Connect.** Creating a `gdrive` backend shall need Drive enabled in Settings and shall return a Google URL with a one use
  state bound to the admin; the return exchanges the code, tests the store with a throwaway object, saves the backend with the
  refresh token encrypted and the access list, and a refused or replayed return saves nothing. The same flow reconnects an
  existing backend.
- **G3 Faults.** A revoked token reads as "connect Google Drive again", never a secret; a full Drive reads as such; a folder
  deleted behind fsa's back is recreated on the next write and reported as missing on read.
- **G4 Surfaces.** The `/app/storage` create form, `/api/storage/backends` and the tools shall offer the kind; project creation
  works unchanged; the backup carries the backend row with its token encrypted.

## Tests (28, `e2e_0139_g<k>_<nnn>`)
G1 14, G2 8, G3 4, G4 2.
