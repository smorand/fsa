# US-0376: PAT authentication across MCP, REST and Git HTTP doors

> Spec: SPEC-0122 (sdlc/specs/SPEC-0122-personal-access-tokens/)
> Nature: FEAT
> Priority: P1
> Depends on: US-0375
> Files touched: crates/core/src/accounts/layer.rs, crates/core/src/git/http/mod.rs, crates/core/src/token_screen.rs, crates/core/src/accounts/pages.rs
> Closes spec: no

## Objective
Authenticate `fsa_pat_` tokens in `session_layer` with address lock, disabled account check, `last_used_at` update and `x-fsa-local-kind: pat`, and wire `/git/{mount_id}/` and REST/MCP doors.

## Requirements covered
FR-NEW-005, FR-NEW-006, FR-NEW-007, FR-NEW-008, FR-NEW-009

## Independent Test
`cargo test -p fsa-core --lib -- e2e_0122_`

## Definition of done
- [ ] Failing tests recorded before production code.
- [ ] Workspace gate green: fmt, clippy all features, cargo test --workspace.
