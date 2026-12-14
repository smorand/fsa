# SPEC-0138: Storage backend registry

Status: landed
Nature: FEAT
Target version: v0.48.0 (part 1), v0.49.0 (part 2, Google Drive kind)

Approved at C1 and C2 (auto mode), cut into two parts (S-12): part 1 the registry with `local` and `s3` kinds, part 2 the
`gdrive` kind. Auto decisions: existing installs get a `default` backend from `infra.blob` (S-90 no data loss), the backend of a
project is fixed at creation (move is backlog), `local` is a kind the admin creates explicitly.

## Scope (part 1)
fsa starts with no storage backend on a fresh install (`infra.blob.backend = none`). The platform admin creates one or more
backends (kind `local` or `s3`, which covers MinIO), tests them, and lists who may use each (people or everyone). A person who
creates a project picks one backend among those she may use. Every blob of a project (files, git objects, exports) lives in its
backend; the backup and the restore follow. An install that already has projects gets a `default` backend made from its
`infra.blob`, attached to every project, open to everyone, once.

Out of scope: moving a project to another backend, per backend quota, Drive kind (part 2), SharePoint (BL-0163).

## Requirements (EARS)
- **R1 Registry.** The system shall store backends (`name` unique case insensitively, `kind` local or s3, settings, write only
  encrypted secrets), let the platform admin create, update and delete them, and test a backend (write, read, delete a probe
  object) before saving. Delete is refused while a project uses it.
- **R2 Access.** Each backend shall have an access list of persons or `*` (everyone). A person sees and may use only listed
  backends; the platform admin sees all; an unlisted backend answers as not found. Removing a person never cuts the projects she
  already has.
- **R3 Create.** Project creation (screen, REST, `admin.create_project`) shall take a backend by name or id. One allowed backend
  is the default; several require the choice; none refuses with a message. A project never ends without its backend.
- **R4 Per project storage.** Blobs, git objects, exports, purge, orphan sweep, backup and restore shall use the backend of the
  project; an unreachable backend is a retryable error that touches no metadata.
- **R5 Migration.** At start an install with projects and no backend gets `default` from `infra.blob`, every project without
  backend is attached to it, everyone may use it; rerun changes nothing; a fresh install creates nothing.
- **R6 Surfaces.** `/app/storage` screen (admin), `/api/storage/backends` routes, MCP tools `admin.create_storage_backend`,
  `list_storage_backends`, `update_storage_backend`, `delete_storage_backend`, `set_storage_backend_access`; project creation form
  with the choice.

## Tests (58, `e2e_0138_r<k>_<nnn>`)
R1 12, R2 9, R3 10, R4 12, R5 7, R6 8.
