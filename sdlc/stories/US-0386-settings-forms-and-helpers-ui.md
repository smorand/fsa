# US-0386: Settings typed forms, first run guide and (i) helpers on models and converters

> Spec: SPEC-0125 (sdlc/specs/SPEC-0125-settings-forms-and-helpers/)
> Nature: FEAT
> Priority: P1
> Depends on: US-0385
> Files touched: crates/core/src/settings_screen.rs, crates/core/src/models_screen.rs, crates/core/src/converters_screen.rs, crates/core/src/mcp_mount.rs
> Closes spec: no

## Objective
Render typed form controls, defaults, `(i)` helpers, section reset and first run setup guide on `/app/settings`, and add `(i)` helpers to `/app/models` and `/app/converters`.

## Requirements covered
FR-NEW-002, FR-NEW-003, FR-NEW-004, FR-NEW-005, FR-NEW-006, FR-NEW-007, FR-NEW-008

## Independent Test
`cargo test -p fsa-core --lib -- e2e_0125_ e2e_0114_ e2e_0102_ e2e_0106_`
