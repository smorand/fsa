# SPEC-0120: Local accounts, login and users admin, design

> Spec: sdlc/specs/SPEC-0120-local-accounts-login-and-users/spec.md
> Nature: FEAT
> Depth: L
> Security: authentication, sessions, lock, CSRF, setup race; separate adversarial review after the stories
> Designed on: 2026-11-29
> Target tier: 1

## 1. Stack and skills
Existing stack, skill `rust`. One new dependency (S-22): `argon2` 0.6.0 (RustCrypto password-hashes), verified with context7 (`/rustcrypto/password-hashes`): `Argon2::default()` is argon2id v19 at m=19 MiB, t=2, p=1 (the OWASP floor), `hash_password` draws a random salt (feature `getrandom`), `PasswordHash` lives under `password_hash::phc`. Rejected: `bcrypt` (72 byte truncation, not memory hard), `pbkdf2` and `scrypt` (argon2id is the current first choice), a hand written hash. Everything else is already in the tree: `sha2`, `rand` 0.8, `base64`, `hex`, `uuid`, `chrono`, `axum`.

## 2. Approaches
### Chosen: a layer in front of the router hands the session person to the existing code through a stripped header
The identity code is a synchronous read of headers in about ten places; a session needs the database. One `from_fn` layer, applied last in `app::build`, removes any `x-fsa-local-person` from the incoming request (a client can never set it), resolves `fsa_session` against the store (async), checks the Origin rule, and sets the header for a valid session. The existing resolvers gain one rung: verified token, then `x-fsa-local-person` (source Cookie, so the one time anti forgery token applies), then `mcpfs_token`. No async signature changes.
### Rejected: an in memory session map read synchronously
Disabling a user would have to reach every process; the database is the one truth (BL-0015 stays out of scope).
### Rejected: sessions as signed cookies (JWT)
Logout and disable could not take effect server side at once.
### Rejected: a session token bound to the person, reused as login CSRF
The login form has no person; a double submit token from a random cookie is used instead (DEC-004).

## 3. Architecture
```
request -> session_layer (strip header; cookie -> AccountStore::session_user(hash, now); Origin rule; must_change gate)
        -> existing routers (/mcp, /api/fs, screens) -> resolve_person: token, local header, mcpfs_token
accounts::pages::router: / /setup /login /logout /app/home /app/account /app/users/*   (page shell)
accounts::Accounts (engine) <- pages and tools/users.rs (five admin.* tools)
accounts::LocalAuth (inside IdentityResolver): clock, local admin set, setup gate (hash of code), check counter
```

## 4. Data model
Four tables in the admin schema, plain columns (times are Unix seconds BigInt, flags 0 or 1 BigInt) so SQLite and PostgreSQL share every query:
- `local_user(email_key PK, user_id, email, password_hash, is_admin, disabled, must_change, created_at, created_by, password_changed_at)`
- `local_session(sid_hash PK, email_key, created_at, last_seen)`, index on `email_key`
- `login_failure(fkey PK, failures, level, locked_until, updated_at)`; keys `u:<email_key>`, `a:<address>`, `s:setup`
- `account_lock(slot PK, n)`: slot `setup` (created in the setup transaction, the primary key conflict makes setup single) and slot `admins` (touched by every change of the administrator set, which serializes it on PostgreSQL)
`migrate.rs` copies and counts them.

## 5. Contracts and interfaces
`accounts::{password, lock, session, url, store::AccountStore, engine::Accounts, layer, pages, LocalAuth}`; `AdminBackend::accounts() -> Option<AccountStore>`; `IdentityResolver::local() -> &LocalAuth`; `AppState::is_admin` also asks `identity.local().is_admin`; five tools in `tools/users.rs` and `mcp/server.rs`; `OAuthTokenStore::from_env(config, registry)` reads `registry.master_key()` first; `RelationalRegistry::set_master_key`.

## 6. File structure impact
New `crates/core/src/accounts/{mod,password,lock,session,url,store,engine,layer,pages,pages_users,tools_glue}.rs` and `*_e2e.rs`, `tools/users.rs`, `crates/fsa/tests/accounts_e2e.rs`. Edits: `app.rs` (layer, routes, setup code print, connect info, key hand over), `identity.rs`, `state.rs`, `token_screen.rs`, `trash_screen.rs`, `deleted_projects_screen.rs`, `api/dataplane.rs`, `app_shell/mod.rs` (Home, Users, Account, sign out), `storage/admin.rs`, `storage/traits.rs`, `storage/mod.rs`, `migrate.rs`, `git/oauth/store.rs`, `Cargo.toml` (argon2 and an optimized dev profile for it), `TOOL_CONTRACT.txt`, `tool-contract-golden.json`, README, AGENTS, `.agent_docs`.

## 7. Compatibility and risks
A request with no `fsa_session` cookie behaves as before (the redirect to `/login` is for `Accept: text/html` on `/app/` only). Existing sidebar and tool count tests change (declared exceptions). Risk: a debug build hashes slowly: argon2 is optimized in the dev and test profiles. Risk: PostgreSQL write skew on the administrator set: the `admins` slot row is updated first in the transaction.

## 8. Security design
Constant time: hashes compared by a fixed length XOR fold after SHA-256 (setup code, csrf, session hash lookups are by indexed equality on a hash, which leaks nothing useful). Unknown email runs `verify` against a fixed dummy hash. All failures give one text. Lock per email, address and the setup key, doubling to 24 h. Session id 32 random bytes, only SHA-256 stored, new at every login, the presented one deleted. Cookie flags per FR-NEW-007. CSRF: one time token bound to the person for signed in forms, double submit from `fsa_csrf` (HttpOnly, SameSite Strict) for login and setup. Return address whitelist (a path, no `//`, no `\`, no control). Origin check on state changing requests that use a cookie. No password, email, session id or setup code reaches a log (user ids only). Pages are `no-store`.

## 9. Test strategy
`e2e_0120_NNN` in `accounts/*_e2e.rs` (library, in process with `tower::oneshot`, a movable clock, scratch SQLite, PostgreSQL through `MCPFS_TEST_PG_DSN` with real time) plus the built binary in `crates/fsa/tests/accounts_e2e.rs`. Tests are written and run RED before production code, per story.

## 10. Decisions log
- DEC-001 (S-22) argon2 0.6.0, bcrypt rejected.
- DEC-002 (S-2B) the layer plus stripped header, not async resolvers.
- DEC-003 (S-26) times are Unix seconds, flags are BigInt: one query text for both engines.
- DEC-004 (S-05) login and setup CSRF is a double submit token: `hex(sha256("fsa-csrf" + cookie value))`.
- DEC-005 (S-04) a disabled local account blocks its sessions only; a gateway token identity is governed by its gateway (except FR-NEW-020 keeps admin rights).
- DEC-006 (S-10) no user deletion, no email change.
- DEC-007 (S-05) address lock reads the peer, or the last `X-Forwarded-For` entry when the peer is loopback.
- DEC-008 (S-26) git OAuth key: the registry carries the resolved master key.

## 11. Stories
| Story | Covers | Tier |
|---|---|---|
| US-0366 accounts core: passwords, lock, sessions, store, engine | FR-NEW-005, 006, 007, 010 (url), 013 (rules), 016, 017, 018, 022, 023 | 1 |
| US-0367 reach: the layer, identity rungs, local admins, redirects | FR-NEW-011, 020, FR-MOD-001 | 1 |
| US-0368 pages: setup, login, logout, home, account, CSRF | FR-NEW-001, 002, 003, 004, 008, 009, 010, 012, 013, 021, 024, FR-MOD-003 | 1 |
| US-0369 users screen and the five tools | FR-NEW-014, 015, 016, 017, 018, 019 | 1 |
| US-0370 git tokens under the key, setup code at start, binary test, docs | FR-NEW-001 (start), FR-NEW-021, FR-MOD-002 | 1 |

### Test to story map
US-0366: UT-001 to 006, IT-001 to 008, IT-011. US-0367: E2E-008, 015 (reach part), 018. US-0368: E2E-001 to 007, 011 to 013, 015, 016, 017. US-0369: IT-009, IT-012, E2E-009, 010, 019. US-0370: IT-010, IT-013, E2E-014.

## 12. Drift notes (implementation)
