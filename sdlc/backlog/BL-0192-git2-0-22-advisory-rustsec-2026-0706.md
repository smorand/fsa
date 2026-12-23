---
Id: BL-0192
Title: Upgrade git2 to 0.22 to clear RUSTSEC-2026-0706
Nature: DEBT
Source: make check of SPEC-0145 (2026-12-23), red on main before that spec
Created: 2026-12-23
---

## What
`cargo audit` reports RUSTSEC-2026-0706 (unsound `DiffBinaryFile::data()`) on git2 0.21.0, fixed in 0.22.0. `make security` fails, and so do `cargo_audit_reports_no_vulnerability_and_no_warning`, `deny_toml_drops_the_fixed_git2_ignores` and `make_security_passes`.

## Evidence
Bumping `Cargo.toml` to `git2 = "0.22"` compiles after two fixes: `builder.branch(b)` at `crates/core/src/git/remote.rs:483` and `opts.pathspec(..)` at `crates/core/src/tools/git.rs:7949` now return a `Result` (clippy `unused_must_use`). Two tests of `crates/fsa/tests/security_gate.rs` pin `0.21.x` (`lockfile_pins_git2_0_21_and_libgit2_sys_unchanged`, `resolved_graph_has_no_vulnerable_git2_and_no_yanked_yoke_derive`) and must be updated, and the `libgit2-sys` pin rechecked.

## Notes
Flaky test seen in the same run: `spec_0024_bt_020_other_projects_untouched_tantivy` (passes alone).
