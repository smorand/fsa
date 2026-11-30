# Settings screen with real forms and (i) helpers: functional specification

> Id: SPEC-0125
> Nature: FEAT
> Depth: L
> Depth evidence: FEAT / depth L: 4 areas (single source of truth field metadata and drift guard, form patch conversion and section reset, upgraded /app/settings with first run guide and typed forms, (i) helpers on /app/models and /app/converters), 9 requirements. Part 4 of 4 of auto run 5 (BL-0188).
> Status: implemented
> Generated on: 2026-11-29
> Project: existing
> From backlog: BL-0188
> Depends on: SPEC-0114, SPEC-0118, SPEC-0120
> Security: platform admin only, CSRF on save and reset, secrets write only (never rendered or prefilled), existing secrets preserved when blank
> CVSS: n/a
> Affected: n/a
> Fixed in: n/a

## 1. Summary
`/app/settings` replaces raw JSON textareas with typed form fields across all 14 configuration sections (switches, numbers with units, choice lists, text fields, multiline lists, structured `git.hosts` editor and write only secret inputs). Every setting carries its default value, source badge, restart status and an `(i)` helper explaining what it does and what a wrong value costs. Field definitions live in one table next to `server_settings.rs`, enforced by an automated test that fails if any key in `ServerConfig::default()` lacks a helper. Administrators can reset a section to default, follow a first run guide reflecting real server state, and find matching `(i)` helpers on `/app/models` and `/app/converters`.

## 2. Current State (MANDATORY, every depth)
`settings_screen.rs` renders tabs for the 14 sections, each with a pretty printed JSON `<pre>` and a raw JSON `<textarea name="value">`. Only `auth.require_mfa` has a hand written `(i)` line. `/app/models` and `/app/converters` have working forms with no `(i)` helpers.

## 3. Requirements
- **FR-NEW-001 (Single metadata table and drift guard)**: `settings/field_meta.rs` lists every leaf setting key across all 14 sections (`safety`, `api`, `extract`, `doc`, `sqlite`, `db`, `doc_service`, `search`, `git`, `web`, `context7`, `server`, `auth`, `infra`) with label, control type, optional unit, choices and a non empty `(i)` helper describing both purpose and risk of a bad value. A unit test walks `ServerConfig::default()` serialized to JSON and fails on any missing or undocumented key.
- **FR-NEW-002 (Typed form controls and conversion)**: Each section tab renders labeled controls matching `FieldKind`: checkbox switch (submitting `false` when unchecked), number input with unit, `<select>` for enum choices, text/optional text, multiline list (one item per line), JSON/structured editor for `git.hosts`, and write only secret input (`type="password"`, never prefilled, showing `has_value` and `last4`, preserving the existing secret when submitted blank and offering an explicit clear checkbox).
- **FR-NEW-003 (Backward compatible POST `/app/settings/set`)**: Accepts typed form fields (`f.<key>`, `s.<key>`, `c.<key>`) and builds the nested JSON patch passed to `tools::settings::set_setting`. Legacy JSON `value` submissions remain accepted so existing API/screen tests stay green.
- **FR-NEW-004 (Reset section to default)**: `POST /app/settings/reset` (platform admin + CSRF) deletes the database override for the section via `tools::settings::reset_setting`, records a `reset` change in `setting_change`, and returns the source to `yaml` or `default`.
- **FR-NEW-005 (Validation and error preservation)**: Invalid inputs (non numeric number, invalid JSON for `git.hosts`, `ServerConfig::check()` refusal) display the exact message in an app-design alert without modifying the database.
- **FR-NEW-006 (First run setup guide)**: Top card on `/app/settings` reports live readiness checks (Models configured, Converters configured, Search enabled, MFA required, Project creation policy) with direct links to `/app/models`, `/app/converters` and the relevant tabs.
- **FR-NEW-007 (`(i)` helpers on `/app/models` and `/app/converters`)**: Form fields on `/app/models` and `/app/converters` render `(i)` `<details>` helpers explaining each field, keeping all existing `e2e_0102_` and `e2e_0106_` tests green.
- **FR-NEW-008 (Pure HTML helpers, no inline script/style)**: Helpers use `<details class="helper"><summary>(i)</summary>...</details>` with zero inline `<script>` or `style=`.

## 4. Test plan (approved at C2)
20 tests (6 unit, 6 integration, 8 E2E) under `e2e_0125_*` covering the exhaustive 14 section drift guard, form to patch conversion (booleans, numbers, lists, maps, blank secrets preserved, explicit secret clear, invalid numbers rejected), section reset and `setting_change` audit, first run guide, CSRF/admin refusals, and `(i)` helpers on `/app/settings`, `/app/models` and `/app/converters`.
