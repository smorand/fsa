# SPEC-0125: Settings screen with real forms and (i) helpers, design

> Spec: sdlc/specs/SPEC-0125-settings-forms-and-helpers/spec.md
> Nature: FEAT
> Depth: L
> Security: platform admin only, CSRF, write only secrets never prefilled or logged
> Designed on: 2026-11-29
> Target tier: 1

## 1. Stack and skills
Existing Rust / axum / `app_shell` / `settings::ServerSettings` stack (`S-20`, `S-25`). Zero new dependencies (`S-22`), zero new MCP tools, zero schema changes.

## 2. Decisions
- **DEC-001 (One table)**: `crates/core/src/settings/field_meta.rs` defines `FieldSpec { section, path, label, kind, unit, helper }` for every leaf key of `SECTIONS`. The drift test serializes `ServerConfig::default()` via `section_json` and recursively collects every leaf dotted path (treating `git.hosts` as one `FreeMap` leaf) and asserts exact bijection with `field_meta::for_section(sec)`.
- **DEC-002 (Reset section)**: `ServerSettings::reset(&self, person, section)` deletes `section` from `server_setting` and appends a `setting_change` row with action `"reset"` in one transaction, then returns `self.get(section)`.
- **DEC-003 (Zero inline style/script)**: Every `(i)` helper is a standard HTML `<details><summary>(i)</summary><p class="muted">...</p></details>` element, accessible by keyboard and functional without JavaScript.

## 3. Stories
- **US-0385**: `settings/field_meta.rs` (exhaustive metadata table + form to JSON patch builder), `ServerSettings::reset` and `tools::settings::reset_setting`, unit and integration tests including the 14 section drift guard (`e2e_0125_ut*`, `e2e_0125_it*`).
- **US-0386**: Upgraded `settings_screen.rs` (typed forms, `(i)` helpers, defaults, reset button, first run guide, `mcp_mount.rs` route), `(i)` helpers on `models_screen.rs` and `converters_screen.rs`, E2E tests (`e2e_0125_e2e*`).
- **US-0387**: Docs (`README.md`, `AGENTS.md`, `.agent_docs/screens.md`) and full workspace gate.
