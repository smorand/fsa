# US-0364: first start with defaults, refusals, hold

> Spec: SPEC-0119 (sdlc/specs/SPEC-0119-install-and-first-start/)
> Nature: FEAT
> Priority: P1
> Depends on: US-0363
> Files touched: see design section 6
> Closes spec: no

## Objective
First start with defaults, refusals, hold.

## Requirements covered
FR-NEW-009 to 013, FR-MOD-001

## Independent Test
`cargo test -p fsa-core --lib -- e2e_0119_` and `cargo test -p fsa --test first_start_e2e` (tests of this story: see the design test to story map)

## Constraints
No dashes as punctuation. Tests written and run RED before production code. Never use port 5002, the owner's data folder, install folder or state/.

## Definition of done
- [ ] A failing test recorded (RED run) before production code.
- [ ] Gate green: fmt check, clippy all features, `cargo test --workspace`.
- [ ] Docs updated.
