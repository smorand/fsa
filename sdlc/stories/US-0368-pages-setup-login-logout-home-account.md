# US-0368: pages setup login logout home account

> Spec: SPEC-0120 (sdlc/specs/SPEC-0120-local-accounts-login-and-users/)
> Nature: FEAT
> Priority: P1
> Depends on: US-0367
> Files touched: see design section 6
> Closes spec: no

## Objective
Pages setup login logout home account.

## Requirements covered
FR-NEW-001 to 004, 008 to 010, 012, 013, 021, 024, FR-MOD-003

## Independent Test
`cargo test -p fsa-core --lib -- e2e_0120_` (tests of this story: see the design test to story map)

## Constraints
No dashes as punctuation. Tests written and run RED before production code. Never use port 5002, the owner's data folder, install folder or state/. No password, email, session id or setup code in a log.

## Definition of done
- [ ] A failing test recorded (RED run) before production code.
- [ ] Gate green: fmt check, clippy all features, `cargo test --workspace`.
- [ ] Docs updated.
