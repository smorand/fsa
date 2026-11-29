# Home page, navigation and projects: functional specification

> Id: SPEC-0123
> Nature: FEAT
> Depth: L
> Depth evidence: FEAT / depth L: 4 areas (auth.allow_project_creation setting, ownership transfer and shared admin wrappers, home dashboard with project list and self service creation, project detail screen with quota and members), 10 requirements. Part 2 of 4 of auto run 5 (BL-0186).
> Status: implemented
> Generated on: 2026-11-29
> Project: existing
> From backlog: BL-0186
> Depends on: SPEC-0120, SPEC-0118
> Security: role filtered navigation, CSRF and Origin on all state changes, platform admin separation from project files, owner protection
> CVSS: n/a
> Affected: n/a
> Fixed in: n/a

## 1. Summary
Signing in lands on `/app/home` (reached from `/`) built on the shared app-design shell. The home page displays the person's projects (role, storage usage against quota, activity), a self service form to create a project (controlled by `auth.allow_project_creation`, default `true`), and quick navigation to every permitted screen. Each project has a page at `/app/projects/{mount_id}` displaying storage usage, quota, members (with add, remove and ownership transfer for the owner or a platform admin), quota settings, soft delete, and links to Files, Trash and Git tokens. Platform administrators can view and administer all projects without gaining implicit file read access.

## 2. Current State (MANDATORY, every depth)
`GET /` redirects authenticated callers to `/app/home`, which currently renders only navigation cards. Projects are created only through `admin.create_project` (platform admin only). `AdminBackend` already enforces `require_member`, `require_owner`, `require_owner_or_admin` and protects the owner from `remove_member`, but has no ownership transfer method and no self service project creation setting.

## 3. Requirements
- **FR-NEW-001 (`auth.allow_project_creation`)**: `AuthConfig` gains `allow_project_creation: bool` (default `true`, serde default `true`), registered in `settings/change_rules.rs`. `AppState::allow_project_creation()` reads the stored database override if present, falling back to the boot config, so toggling it takes effect immediately and persists across restarts.
- **FR-NEW-002 (Self service project creation)**: Any signed in person can create a project (`tools::admin::create_own_project`), becoming its owner and provisioning its volume through the same provisioning code as `admin.create_project`. When `auth.allow_project_creation` is `false`, non administrators are refused with `ERR_FORBIDDEN` (`403`); platform administrators can always create projects. Existing `admin.create_project` behavior and authorization stay unchanged.
- **FR-NEW-003 (Ownership transfer)**: `AdminBackend::transfer_project_ownership` updates `project.owner`, ensures the new owner is in `project_member` with role `owner`, and demotes the previous owner to `member` in one transaction. Only the current owner or a platform administrator can transfer ownership. Removing the owner without transferring remains refused.
- **FR-NEW-004 (Home dashboard at `/app/home`)**: Lists the person's live projects (excluding soft deleted) with role (`owner` or `member`), used bytes vs quota, and created timestamp; shows a clean empty state when the person has no projects; displays the "Create a project" form when permitted; displays permitted screen cards and role filtered sidebar links (no administration links for non administrators).
- **FR-NEW-005 (Platform admin all projects tab)**: Platform administrators can switch to `?scope=all` on `/app/home` to see every live project on the server, open its administration view, manage members/quota/deletion, while remaining refused (`403`) on `/api/fs/{mount_id}/*` unless they are also a member.
- **FR-NEW-006 (Project detail screen `/app/projects/{mount_id}`)**: Accessible to members and platform administrators (non members receive `403` or `404` for missing projects). Shows project overview (owner, role, storage used vs quota, top disk usage), member table, and for owners or platform administrators: add member, remove member, transfer ownership, set quota, and soft delete project (with modal confirmation). Provides links to Trash (`/app/trash?mount_id=...`), Git tokens, File metadata, and a Files section ready for SPEC-0124.
- **FR-NEW-007 (CSRF and Origin)**: Every POST route under `/app/projects/...` validates CSRF via `check_csrf` and relies on `session_layer` `Origin` checks. All rendered user/project text is HTML escaped.
- **FR-NEW-008 (Single engine)**: Every screen action delegates directly to `tools::admin` and `quota` functions; no duplicated project or membership SQL in the screen layer.

## 4. Test plan (approved at C2)
20 tests (4 unit, 6 integration, 10 E2E) under `e2e_0123_*` covering `allow_project_creation` default/override/live toggle, self service creation, ownership transfer and owner removal protection, role filtered HTML navigation, platform admin non member file isolation, project page CRUD, CSRF/Origin refusals, invalid project id escaping and empty state.
