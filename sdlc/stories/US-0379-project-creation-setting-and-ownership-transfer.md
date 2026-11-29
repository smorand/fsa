# US-0379: allow_project_creation setting, ownership transfer and shared admin helpers

> Spec: SPEC-0123 (sdlc/specs/SPEC-0123-home-navigation-and-projects/)
> Nature: FEAT
> Priority: P1
> Depends on: US-0378
> Files touched: crates/core/src/config.rs, crates/core/src/settings/change_rules.rs, crates/core/src/state.rs, crates/core/src/storage/traits.rs, crates/core/src/storage/admin.rs, crates/core/src/tools/admin.rs
> Closes spec: no

## Objective
Add `auth.allow_project_creation` (default true), `AdminBackend::transfer_project_ownership`, and shared `pub(crate)` admin helpers for self service project creation and project management.

## Requirements covered
FR-NEW-001, FR-NEW-002, FR-NEW-003, FR-NEW-008

## Independent Test
`cargo test -p fsa-core --lib -- e2e_0123_`
