# SPEC-0122: Personal access tokens, design

> Spec: sdlc/specs/SPEC-0122-personal-access-tokens/spec.md
> Nature: FEAT
> Depth: L
> Security: bearer credential custody, HMAC SHA256, constant time compare, rate limit, instant revocation
> Designed on: 2026-11-29
> Target tier: 1

## 1. Stack and skills
Existing Rust / axum / `RelationalDb` stack (`S-20`). Zero new crates (`S-22`): `sha2`, `rand`, `base64`, `hex` are already in `crates/core/Cargo.toml`. Pure RFC 2104 HMAC SHA256 helper lives in `accounts/pat.rs`.

## 2. Decisions
- **DEC-001 (Token shape)**: `fsa_pat_<prefix8>_<secret43>`. Distinct prefix avoids colliding with JWTs (`eyJ...`) and lets `session_layer` dispatch in O(1) without touching the database for JWT requests.
- **DEC-002 (Keyed HMAC)**: `k1:<hex>` when `master_key` is present (`HMAC(SHA256("fsa-pat-key-v1\0" || master_key || salt), token)`), `s1:<hex>` otherwise (`HMAC(SHA256("fsa-pat-salt-v1\0" || salt), token)`). Lookup queries active rows by `prefix` (indexed) and checks every candidate with `ct_eq`.
- **DEC-003 (Header kind)**: `session_layer` strips and sets `x-fsa-local-person` and `x-fsa-local-kind` (`pat` or `session`). `token_screen::resolve_person` returns `IdentitySource::Header` for `pat` (no CSRF cookie required on API/REST routes) and `IdentitySource::Cookie` for `session`. `git/http/mod.rs::gate` falls back to `local_person(headers)` just like `/mcp` and `/api/fs`.
- **DEC-004 (No second engine)**: `accounts/pat_engine.rs` holds creation, listing, verification and revocation. Both `accounts/pages_pat.rs` and `tools/users.rs` call it.

## 3. Schema (`storage/admin.rs`)
Table `personal_access_token`:
- `token_id` TEXT PRIMARY KEY
- `email_key` TEXT NOT NULL
- `owner_email` TEXT NOT NULL
- `name` TEXT NOT NULL
- `prefix` TEXT NOT NULL
- `token_salt` TEXT NOT NULL
- `token_hash` TEXT NOT NULL
- `created_at` BIGINT NOT NULL
- `expires_at` BIGINT NOT NULL
- `last_used_at` BIGINT NULL
- `revoked_at` BIGINT NULL
Indexes: `idx_pat_prefix (prefix)`, `idx_pat_owner (email_key)`.

## 4. Stories
- **US-0375**: PAT core (`accounts/pat.rs`), schema (`storage/admin.rs`, schema golden), store methods, engine (`accounts/pat_engine.rs`), unit and integration tests.
- **US-0376**: `session_layer` PAT verification, address lock, `LOCAL_AUTH_KIND_HEADER`, `git/http/mod.rs` integration, `token_screen::resolve_person` header vs cookie distinction, door E2E tests (`/mcp`, `/api/fs`, `/git`).
- **US-0377**: Browser screen `/app/access-tokens` (`accounts/pages_pat.rs`), `app_shell` sidebar link, `mcp_mount.rs` routes, MCP tools `admin.list_access_tokens` and `admin.revoke_access_token`, golden contract update, E2E tests.
- **US-0378**: `migrate.rs` table copy + migration test, empty install binary verification, docs (`README.md`, `AGENTS.md`, `.agent_docs/`).
