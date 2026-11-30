# US-0385: Settings field metadata table, drift guard, form patch builder and section reset

> Spec: SPEC-0125 (sdlc/specs/SPEC-0125-settings-forms-and-helpers/)
> Nature: FEAT
> Priority: P1
> Depends on: US-0384
> Files touched: crates/core/src/settings/field_meta.rs, crates/core/src/settings/mod.rs, crates/core/src/settings/server_settings.rs, crates/core/src/settings/server_settings_store.rs, crates/core/src/tools/settings.rs
> Closes spec: no

## Objective
Create the single source of truth metadata table covering every leaf key of all 14 sections with `(i)` helpers, form-to-patch conversion, section reset in `ServerSettings`, and the exhaustive drift guard test.

## Requirements covered
FR-NEW-001, FR-NEW-002, FR-NEW-004

## Independent Test
`cargo test -p fsa-core --lib -- e2e_0125_`
