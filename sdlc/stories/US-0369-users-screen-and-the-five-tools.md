# US-0369: users screen and the five tools

> Spec: SPEC-0120 (sdlc/specs/SPEC-0120-local-accounts-login-and-users/)
> Nature: FEAT
> Priority: P1
> Depends on: US-0368
> Files touched: see design section 6
> Closes spec: no

## Objective
Users screen and the five tools.

## Requirements covered
FR-NEW-014 to 019

## Independent Test
`cargo test -p fsa-core --lib -- e2e_0120_` (tests of this story: see the design test to story map)

## Constraints
No dashes as punctuation. Tests written and run RED before production code. Never use port 5002, the owner's data folder, install folder or state/. No password, email, session id or setup code in a log.

## Definition of done
- [ ] A failing test recorded (RED run) before production code.
- [ ] Gate green: fmt check, clippy all features, `cargo test --workspace`.
- [ ] Docs updated.
