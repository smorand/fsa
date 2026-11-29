# US-0378: PAT migration, empty install verification and docs

> Spec: SPEC-0122 (sdlc/specs/SPEC-0122-personal-access-tokens/)
> Nature: FEAT
> Priority: P1
> Depends on: US-0377
> Files touched: crates/core/src/migrate.rs, README.md, AGENTS.md, .agent_docs/
> Closes spec: yes

## Objective
Include `personal_access_token` in `fsa migrate`, add migration test, verify on an empty install, and update docs.

## Requirements covered
FR-NEW-012

## Independent Test
`cargo test -p fsa-core --lib -- e2e_0122_`

## Definition of done
- [ ] Failing test recorded before production code.
- [ ] Workspace gate green: fmt, clippy all features, cargo test --workspace.
- [ ] Docs updated.
