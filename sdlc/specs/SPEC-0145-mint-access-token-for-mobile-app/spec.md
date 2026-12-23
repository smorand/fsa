# Mint a personal access token from a mobile app: functional specification

> Id: SPEC-0145
> Nature: FEAT
> Depth: M
> Depth evidence: FEAT / depth M: 3 requirements (route, extra audiences, documentation), 16 tests, 1 new REST route, 1 new settings key, no new table, no new MCP tool
> Status: implemented
> Generated on: 2026-12-23
> Project: existing
> From backlog: BL-0191
> Depends on: SPEC-0122, SPEC-0135
> Security: credential issuance, audience check of a bearer identity token, no secret in logs, a token cannot mint a token
> CVSS: n/a
> Affected: n/a
> Fixed in: n/a

## 1. Summary
A native app (the Android File Classifier) signs the user in with Google, then calls `POST /api/access-tokens` with the Google ID token as `Authorization: Bearer`. The server creates an ordinary personal access token through the engine the browser screen uses, and returns it once. The app keeps it, so the user never copies a token by hand. An administrator lists the Android OAuth client ids in the new setting `auth.google.extra_client_ids`; they count as audiences for the bearer ID token only.

## 2. Current State (MANDATORY)
- `Accounts::create_pat(owner, name, days, expires_at)` (`crates/core/src/accounts/pat.rs:333`) validates the name (`validate_name`), the expiry (`resolve_expiry`, 1 to 365 days, default 90), refuses a disabled account (403) and a second active token of the same name and owner (409 `no_clobber`), stores only a salted keyed hash and logs the id only.
- The screen `POST /app/access-tokens/create` (`accounts/pages_pat.rs:250`) is the only caller and needs a session cookie plus a CSRF token. The tools only list and revoke (`tools/users.rs:127,138`).
- `accounts::layer::session_layer` accepts a Google ID token as bearer (`layer.rs:148`) through `google::bearer::resolve` (`google/bearer.rs:14`), sets `x-fsa-local-person` and `x-fsa-local-kind: google` (`layer.rs:157`). A PAT sets kind `pat` (`layer.rs:129`), a session sets `session` (`layer.rs:213`).
- `GoogleAuth::verify_id_token` (`google/oidc.rs:195`) accepts one audience, `cfg.client_id` (`oidc.rs:210`). An ID token issued to an Android client is refused with `WrongAudience`.
- `GoogleConfig` (`config.rs:258`) has `enabled`, `client_id`, `client_secret`, `allowed_domains`, `allowed_emails`; `validate_google` (`config.rs:290`) checks them; the settings screen reads `settings/field_meta.rs:985` and `settings/change_rules.rs:195` (`AUTH_KEYS`, 17 keys). A change applies at the next start.
- REST routes are listed in `REST_ROUTES` (`api/dataplane.rs:45`, 81 entries, asserted by a test at `:3134`) and documented by `Op` rows in `api/openapi.rs`. The tool contract (`tool-contract-golden.json`) is frozen.

## 3. Requirements
- **FR-1 (Route)**: When a caller sends `POST /api/access-tokens` with a body `{name, days?}` and a valid Google ID token as bearer, the system SHALL create a personal access token for the email of that token through `Accounts::create_pat` and answer 201 `{token_id, token, prefix, expires_at}`. `token` appears in this answer only. `days` defaults to 90 and follows the bounds of FR-NEW-003 of SPEC-0122.
  - IF the bearer is not a Google ID token (a personal access token, an external JWT, a session cookie), the system SHALL answer 403 `ERR_FORBIDDEN` and create nothing.
  - IF the token is missing, invalid, expired, of an unknown audience, or `auth.google.enabled` is false, the system SHALL answer 401 `ERR_UNAUTHENTICATED`.
  - IF the address is outside `allowed_domains` and `allowed_emails`, the system SHALL answer 401; IF the account is disabled, 403. Both write the usual activity line.
  - IF the name is empty, over 100 characters or the expiry is out of bounds, or the body is absent, not JSON or `days` is not a whole number, the system SHALL answer 400. IF an active token of the same name exists for the owner, 409. Nothing is created in any refusal.
  - The system SHALL write one activity line `access_token.create` (person, name, expiry) without the token value, and SHALL log neither the Google token nor the created token.
- **FR-2 (Extra audiences)**: The system SHALL add `auth.google.extra_client_ids` (list of text, default empty) to the Google settings. A Google ID token carried as API bearer SHALL be accepted when its audience is `client_id` or one of the listed ids. The browser sign in SHALL keep `client_id` as its only audience and keep its nonce check. IF an entry is empty or holds a space, `ServerConfig::check()` SHALL refuse the change and nothing is saved. With the list empty the behavior is the one of SPEC-0135, byte for byte.
- **FR-3 (Documentation)**: The route SHALL be in `REST_ROUTES` and as an `Op` row of the OpenAPI document; `README.md` and `.agent_docs/api.md` SHALL describe the route, its refusals and the setting; `.agent_docs/config.md` SHALL list `extra_client_ids`. The 155 tool contract SHALL NOT change.

## 4. Test plan (approved at C2)
16 tests under `e2e_0191_`: FR-1 ten (created and shown once, token usable on `GET /api/fs/roots`, listed by prefix only, revoked then 401, PAT caller 403, bad or expired or foreign audience 401, Google disabled 401, domain 401, disabled account 403, duplicate name 409 with a concurrent pair giving one success, bad name or days or body 400, no secret in the captured logs, one activity line); FR-2 five (an Android audience accepted as bearer, the same token refused by the browser sign in, empty list refuses a foreign audience, invalid entry refused by `check()`, existing SPEC-0135 tests pass unmodified); FR-3 one (route and OpenAPI agree, golden contract unchanged).

## 5. Assumptions
- Auto decision (S-26): the token is stored hashed only, never logged.
- Auto decision (S-04): the new list holds public client ids, no secret.
- Auto decision (S-05): default expiry 90 days, as the screen.
- Auto decision (S-2B): one engine, `create_pat`; no copy of its rules in the route.
- The real Android audience is untested here: Google keys are faked as in SPEC-0135.
