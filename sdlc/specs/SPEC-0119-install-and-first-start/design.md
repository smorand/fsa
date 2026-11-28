# SPEC-0119: Install and first start from an empty database, design

> Spec: sdlc/specs/SPEC-0119-install-and-first-start/spec.md
> Nature: FEAT
> Depth: M
> Security: key custody hardening (mode checks, no secret in output); no existing vulnerability fixed
> Designed on: 2026-11-28
> Target tier: 1

## 1. Stack and skills
Existing stack, skills `rust` and `shell` (Makefile recipes). No new dependency (S-22): `std::fs::File::try_lock` (stable since 1.89) holds the data folder, `rusqlite` (already a dependency) inspects the old volume, `rand` or the OS source already used by the cipher makes the key (checked at story time).

## 2. Approaches
### Chosen: one `install` module in the core library, a start plan decided in `cli.rs`
`cli::cmd_serve` asks `install::plan` whether the start is a YAML start (unchanged path) or an install start (no file found, no explicit configuration). The install start gets an `Install { data_dir, key_path }` value passed to `app::serve_with_install`; `serve_with_env` keeps its three arguments and calls it with `None`, so the dozens of existing tests are untouched.
### Rejected: new fields on `ServerConfig`
A Debug snapshot test pins the struct (`config.rs:2298`); a field would change two snapshots and mix start mode into settings (DEC-002).
### Rejected: key creation before the database opens
The refusal "key missing while the database holds encrypted values" needs the database, and a refused start must create no key file (DEC-003).
### Rejected: a lock through a pid file
A pid file outlives a crash; the OS file lock ends with the process (DEC-004).
### Rejected: opening the old volume with the volume store to detect it
That path applies the schema and writes; detection must leave the file byte for byte unchanged (DEC-005).

## 3. Architecture
```
fsa serve [--port N]
  cmd_serve -> install::plan(explicit, env, home) -> Yaml | Install{data_dir,key_path}
  app::serve_with_install(config, env, origin, install, port)
    1 port parse (cli)  2 home  3 hold (data_dir/fsa.lock, try_lock)  4 key::inspect (file checks)
    5 build_admin_store + connect (errors mapped, password never shown)  6 key::resolve (create if absent and no encrypted values)
    7 settings applied, port override, volumes::warn_old, serve
```

## 4. Data model
None. A file `<data folder>/fsa.lock` (empty, kept), `<data folder>/key`.

## 5. Contracts and interfaces
`install::{Install, Plan, plan, apply_defaults}`, `install::key::{inspect, resolve, KeyPath}`, `install::hold::take`, `install::volumes::{is_old, warn_old}`; `AdminBackend::holds_encrypted_values` (default false; the relational store reads `provider`, `converter`, `server_setting` for a non null `secret_enc`); `StoreManager::{mark_old_volume, is_old_volume}`; `serve --port`. TOOL_CONTRACT unchanged (no tool).

## 6. File structure impact
New `crates/core/src/install/{mod,key,hold,volumes}.rs` and tests. Edits: `cli.rs`, `app.rs`, `storage/mod.rs`, `storage/traits.rs`, `storage/admin.rs`, `purge.rs`, `Makefile`, `rust-toolchain.toml`, `Cargo.toml` (rust-version), `crates/fsa/tests/{toolchain_pin,makefile_targets}.rs`, new `crates/fsa/tests/first_start_e2e.rs`; `run.sh` removed; README, AGENTS, `.agent_docs/config.md`.

## 7. Compatibility and risks
YAML starts unchanged except the `--port` override and a set `FSA_KEY_FILE`. `make run` stops using `run.sh` (declared exception to `makefile_targets.rs`). Risk: serving without an authentication key on an install start; the identity resolver refuses every token with no key (E2E-003 asserts 401). Risk: `try_lock` unsupported on a network file system, then the start fails with the OS message.

## 8. Security design
Key file: created with `create_new`, mode 600 at creation (`OpenOptions::mode`), parent 700; read only after the mode check; content never echoed; errors name the path. A refused start creates no key file. No secret reaches `Debug`, banner or logs.

## 9. Test strategy
`e2e_0119_NNN` in `install/e2e.rs` (library, in process, tempdir homes through an injected environment and home) plus the real binary in `crates/fsa/tests/first_start_e2e.rs` and the make targets in `makefile_targets.rs`. Tests written and run RED before production code, per story.

## 10. Decisions log
- DEC-001 (S-2B) one `install` module, plan decided in `cli.rs`.
- DEC-002 start mode is a separate `Install` value, not `ServerConfig` fields.
- DEC-003 key phases: inspect before the database, create after it.
- DEC-004 hold by OS file lock.
- DEC-005 old volume detected by an immutable read only open, once at start, cached in `StoreManager`.
- DEC-006 `--port` is applied after the stored settings.
- DEC-007 `rust-version` becomes 1.99.1 with the pin so the existing equality test stays unmodified; only the floor test changes.
- DEC-008 `make install` has `SKIP_BUILD` and `FSA_BIN` for tests; real use builds `cargo build --release -p fsa`.

## 11. Stories
| Story | Covers | Tier |
|---|---|---|
| US-0362 toolchain pin, install, uninstall, run from source | FR-NEW-001, 002, 016, 017, FR-DEL-001 | 1 |
| US-0363 key file custody | FR-NEW-003 to 008, 015 | 1 |
| US-0364 first start with defaults, refusals, hold | FR-NEW-009 to 013, FR-MOD-001 | 1 |
| US-0365 old volume warning and docs | FR-NEW-014 | 1 |

### Test to story map
US-0362: E2E-001, 002, 013, 014, 020 (the make and pin parts). US-0363: E2E-004, 005, 007, 008, 010, 011, 015, 016, 018, 024. US-0364: E2E-003, 006, 009, 012, 017, 021, 022, 023, 025, 026 and the real binary test. US-0365: E2E-019.

## 12. Drift notes (implementation)
- DRIFT-001 Test ids are merged into functions named by the ids they cover (E2E-012 and 022 in one process test, E2E-019 in two tests); E2E-009 and the postgres part of E2E-026 run under `--features postgres` (the gate runs clippy and the rag suite with it), E2E-026 also runs with a sqlite address in the default build; E2E-020 is split between `makefile_targets.rs` (make, pin) and `first_start_e2e.rs` (home folder).
- DRIFT-002 The old volume check stays silent for a volume with a non empty write ahead log next to it (an immutable open cannot see it, so a healthy volume migrated just now must not be flagged).
- DRIFT-003 `FSA_KEY_FILE` also applies to YAML starts (E2E tests with a configuration file leave the home folder empty only without it).
