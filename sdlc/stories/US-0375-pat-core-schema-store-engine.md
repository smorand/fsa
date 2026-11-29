# US-0375: PAT core, schema, keyed hash store and engine

> Spec: SPEC-0122 (sdlc/specs/SPEC-0122-personal-access-tokens/)
> Nature: FEAT
> Priority: P1
> Depends on: US-0374
> Files touched: crates/core/src/accounts/{pat.rs,store.rs,engine.rs,mod.rs}, crates/core/src/storage/admin.rs, crates/core/src/storage/rel/schema.rs
> Closes spec: no

## Objective
Add `personal_access_token` table, pure token generation and keyed HMAC SHA256 verification, and engine methods for create, list, verify and revoke.

## Requirements covered
FR-NEW-001, FR-NEW-002, FR-NEW-003, FR-NEW-004, FR-NEW-007, FR-NEW-012

## Independent Test
`cargo test -p fsa-core --lib -- e2e_0122_`

## Definition of done
- [ ] Failing tests recorded before production code.
- [ ] Workspace gate green: fmt, clippy all features, cargo test --workspace.
