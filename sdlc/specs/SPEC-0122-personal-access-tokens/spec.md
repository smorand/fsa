# Personal access tokens: functional specification

> Id: SPEC-0122
> Nature: FEAT
> Depth: L
> Depth evidence: FEAT / depth L: 4 areas (token core and store, door authentication across MCP REST and git HTTP, browser screen and admin tools, migration and docs), 12 requirements, 2 new admin tools, security sensitive. Part 1 of 4 of auto run 5 (BL-0185).
> Status: implemented
> Generated on: 2026-11-29
> Project: existing
> From backlog: BL-0185
> Depends on: SPEC-0120, SPEC-0119
> Security: bearer credential lifecycle, high entropy, keyed hash, constant time compare, rate limit, instant revocation, no secret in logs
> CVSS: n/a
> Affected: n/a
> Fixed in: n/a

## 1. Summary
A signed in person creates, lists and revokes personal access tokens from `/app/access-tokens`. A token carries a name and a bounded expiry (default 90 days, maximum 365 days), is displayed once at creation and stored only as a keyed hash. It authenticates as `Authorization: Bearer <token>` on `/mcp`, `/api/fs`, `/api/admin` and `/git/{mount_id}/`, and as HTTP Basic password on `/git/{mount_id}/`, carrying the exact permissions of its owner. An administrator can list and revoke any person's tokens from the screen and via two MCP tools. External RS256 JWT authentication remains unchanged.

## 2. Current State (MANDATORY, every depth)
SPEC-0120 added local accounts and browser sessions (`fsa_session`), resolved by `accounts::layer::session_layer` into the stripped internal header `x-fsa-local-person`. `IdentityResolver::bearer_from_headers` already parses `Bearer`, `Basic` (password as token) and bare tokens, and `IdentityResolver::verify` checks RS256 JWTs only. `git/http/mod.rs::gate` currently calls only `identity.resolve` and does not read `local_person`.

## 3. Requirements
- **FR-NEW-001 (Token format and entropy)**: A personal access token has the shape `fsa_pat_<prefix8>_<secret43>` where `<prefix8>` is 8 random lowercase hex characters (independent of the secret) and `<secret43>` is 32 random bytes from `OsRng` encoded in unpadded URL safe base64 (256 bits).
- **FR-NEW-002 (Keyed hash and custody)**: Only `token_salt` (16 random bytes) and the keyed HMAC SHA256 digest (`token_hash`) are stored in `personal_access_token`. When a server master key is configured (`FSA_KEY_FILE` or `FSA_TOKEN_KEY`), the HMAC key is derived from the master key and salt (`k1:` prefix); otherwise from the per token salt (`s1:` prefix). Verification compares digests in constant time (`ct_eq`). The raw token is never persisted, logged or printed in `Debug`.
- **FR-NEW-003 (Validation and lifetime)**: Creating a token requires a non empty trimmed name (at most 100 characters, unique among the owner's active tokens) and an expiry between 1 day and 365 days from creation (presets 30, 90, 365 days or custom date, default 90 days).
- **FR-NEW-004 (One time display and listing)**: Creation returns the raw token once. Listing returns `token_id`, `owner_email`, `name`, `prefix` (`fsa_pat_<prefix8>`), `created_at`, `expires_at`, `last_used_at` and `revoked_at`, never the raw token or hash.
- **FR-NEW-005 (Authentication on all doors)**: `accounts::layer::session_layer` intercepts any bearer or git Basic password starting with `fsa_pat_`. A valid, non revoked, non expired token belonging to an active account sets `x-fsa-local-person` and `x-fsa-local-kind: pat`, and updates `last_used_at` (throttled to at most once every 60 seconds). `/mcp`, `/api/fs`, `/api/admin` and `/git/{mount_id}/` accept it with the owner's exact permissions.
- **FR-NEW-006 (External JWT precedence and isolation)**: Non `fsa_pat_` bearer tokens bypass PAT lookup completely and go straight to `IdentityResolver::verify`. When a `fsa_pat_` header is present and invalid, the session cookie is ignored (never falls back to cookie).
- **FR-NEW-007 (Revocation and disabled account)**: Revoking a token sets `revoked_at` and refuses the token immediately (`401`). Revoking an already revoked token is idempotent. Disabling a local account refuses all its tokens immediately (`401`).
- **FR-NEW-008 (Rate limit on invalid tokens)**: Each failed `fsa_pat_` authentication increments the peer address lock counter (`a:<ip>`). Five failures lock the address (`429`). A valid PAT releases the attempt without clearing the address counter (anti spray).
- **FR-NEW-009 (MFA gate on creation)**: When `auth.require_mfa` is enabled, a local session without MFA enrolled cannot reach `/app/access-tokens` (already redirected to `/app/account` by `session_layer`). Once MFA is enrolled, a created PAT works directly on `/mcp`, `/api/fs` and `/git`.
- **FR-NEW-010 (Browser screen `/app/access-tokens`)**: Authenticated users list, create and revoke their own tokens. Platform administrators also see a tab or section listing all tokens (filterable by owner) and can revoke any token. Every POST checks CSRF and `Origin`. Sidebar link appears under Workspace for every signed in person.
- **FR-NEW-011 (Admin MCP tools)**: `admin.list_access_tokens` (optional `owner` filter) and `admin.revoke_access_token` (`token_id`) are platform admin only, call the same engine as the screen, audit creation and revocation, and update `tool-contract-golden.json`.
- **FR-NEW-012 (Schema and migration)**: Table `personal_access_token` is defined in `storage/admin.rs` for SQLite and PostgreSQL and copied by `fsa migrate`.

## 4. Test plan (approved at C2)
24 tests (6 unit, 8 integration, 10 E2E) under `e2e_0122_*` covering format, entropy, keyed HMAC, constant time compare, no secret in logs, JWT preservation, all doors (`/mcp`, `/api/fs`, `/git` Bearer and Basic), instant revocation, disabled account, MFA gate, address lock and anti spray, browser screen and CSRF, admin tools and golden contract, and migration.
