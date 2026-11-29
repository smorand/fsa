# US-0380: Home dashboard and project management screen

> Spec: SPEC-0123 (sdlc/specs/SPEC-0123-home-navigation-and-projects/)
> Nature: FEAT
> Priority: P1
> Depends on: US-0379
> Files touched: crates/core/src/projects_screen.rs, crates/core/src/accounts/pages.rs, crates/core/src/app.rs, crates/core/src/lib.rs, crates/core/src/mcp_mount.rs
> Closes spec: no

## Objective
Implement the upgraded `/app/home` project dashboard and `/app/projects/{mount_id}` project management screen with CSRF and role filtered navigation.

## Requirements covered
FR-NEW-004, FR-NEW-005, FR-NEW-006, FR-NEW-007, FR-NEW-008

## Independent Test
`cargo test -p fsa-core --lib -- e2e_0123_`
