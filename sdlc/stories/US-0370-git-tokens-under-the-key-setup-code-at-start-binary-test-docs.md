# US-0370: git tokens under the key setup code at start binary test docs

> Spec: SPEC-0120 (sdlc/specs/SPEC-0120-local-accounts-login-and-users/)
> Nature: FEAT
> Priority: P1
> Depends on: US-0369
> Files touched: see design section 6
> Closes spec: yes

## Objective
Git tokens under the key setup code at start binary test docs.

## Requirements covered
FR-NEW-001, 021, FR-MOD-002

## Independent Test
`cargo test -p fsa-core --lib -- e2e_0120_` (tests of this story: see the design test to story map)

## Constraints
No dashes as punctuation. Tests written and run RED before production code. Never use port 5002, the owner's data folder, install folder or state/. No password, email, session id or setup code in a log.

## Definition of done
- [ ] A failing test recorded (RED run) before production code.
- [ ] Gate green: fmt check, clippy all features, `cargo test --workspace`.
- [ ] Docs updated.
