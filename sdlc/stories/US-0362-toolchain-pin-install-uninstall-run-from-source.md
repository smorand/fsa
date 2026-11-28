# US-0362: toolchain pin, install, uninstall, run from source

> Spec: SPEC-0119 (sdlc/specs/SPEC-0119-install-and-first-start/)
> Nature: FEAT
> Priority: P1
> Depends on: main
> Files touched: see design section 6
> Closes spec: no

## Objective
Toolchain pin, install, uninstall, run from source.

## Requirements covered
FR-NEW-001, 002, 016, 017, FR-DEL-001

## Independent Test
`cargo test -p fsa --test makefile_targets --test toolchain_pin` (tests of this story: see the design test to story map)

## Constraints
No dashes as punctuation. Tests written and run RED before production code. Never use port 5002, the owner's data folder, install folder or state/.

## Definition of done
- [ ] A failing test recorded (RED run) before production code.
- [ ] Gate green: fmt check, clippy all features, `cargo test --workspace`.
- [ ] Docs updated.
