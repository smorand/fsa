# SPEC-0123: Home page, navigation and projects, design

> Spec: sdlc/specs/SPEC-0123-home-navigation-and-projects/spec.md
> Nature: FEAT
> Depth: L
> Security: role filtered navigation, CSRF, platform admin file isolation, owner protection
> Designed on: 2026-11-29
> Target tier: 1

## 1. Stack and skills
Existing Rust / axum / `RelationalDb` / `app_shell` stack (`S-20`, `S-25`). Zero new dependencies (`S-22`). Zero new MCP tools (existing `admin.*` tools stay unchanged; self service creation and ownership transfer are internal `pub(crate)` engine functions in `tools/admin.rs` called by the browser screen).

## 2. Decisions
- **DEC-001 (Live setting read for `allow_project_creation`)**: `AppState::allow_project_creation()` reads the stored `auth` JSON in `server_setting` when available (checking `allow_project_creation`), falling back to `self.config.auth.allow_project_creation` (default `true`). Changing it via `admin.set_setting` or `/app/settings` takes effect immediately and persists across restart.
- **DEC-002 (Routes)**:
  - `GET /app/home` (upgraded in `projects_screen.rs`, replacing the minimal handler in `accounts/pages.rs`)
  - `POST /app/projects/create`
  - `GET /app/projects/{mount_id}`
  - `POST /app/projects/{mount_id}/members/add`
  - `POST /app/projects/{mount_id}/members/remove`
  - `POST /app/projects/{mount_id}/transfer`
  - `POST /app/projects/{mount_id}/quota`
  - `POST /app/projects/{mount_id}/delete`
  All registered in `mcp_mount.rs::ROUTES`.
- **DEC-003 (Zero new tables)**: Uses existing `project`, `project_member`, `server_setting` tables; no schema golden change needed.

## 3. Stories
- **US-0379**: `AuthConfig::allow_project_creation`, `change_rules.rs`, `AppState::allow_project_creation()`, `AdminBackend::transfer_project_ownership`, `tools::admin` shared `pub(crate)` helpers (`create_own_project`, `add_member_for`, `remove_member_for`, `transfer_owner_for`, `set_quota_for`, `delete_project_for`), unit and integration tests.
- **US-0380**: `projects_screen.rs` (upgraded `/app/home` and `/app/projects/{mount_id}` + all POST actions), wire into `app.rs` and `mcp_mount.rs`, E2E tests (`e2e_0123_e2e*`).
- **US-0381**: Docs (`README.md`, `AGENTS.md`, `.agent_docs/screens.md`, `.agent_docs/config.md`) and full workspace gate.
