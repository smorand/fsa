# Generic OAuth 2.1 / OIDC authentication, RFC 9728 metadata and outbound client_credentials: functional specification

> Id: SPEC-0146
> Nature: FEAT
> Depth: L
> Depth evidence: FEAT / depth L: 6 user stories covering OIDC settings, inbound JWT + RFC 9728 discovery, browser PKCE SSO, Phase 4 Google auth cleanup, outbound client_credentials for doco and model providers, and FakeIdp E2E verification
> Status: implemented
> Generated on: 2026-12-24
> Project: existing
> From backlog: BL-0193
> Depends on: SPEC-0102, SPEC-0106, SPEC-0114, SPEC-0116, SPEC-0120, SPEC-0122, SPEC-0127, SPEC-0145
> Security: OAuth 2.1 Bearer JWT verification (EdDSA/RS256), PKCE S256, state/nonce binding, RFC 9728 discovery, encrypted client secrets, fail closed identity checks

## 1. Summary
`fsa` migrates from Google specific OIDC sign in (`auth.google`) to generic OAuth 2.1 and OpenID Connect powered by `scm-auth` (`v0.1.1`), enabling Rauthy (or any standards compliant OIDC IdP) for browser SSO, MCP and REST Bearer access tokens, mobile PAT minting, and outbound `client_credentials` calls to `doco` and embedding or reranking gateways.

## 2. Current State
- `AuthConfig` (`crates/core/src/config.rs`) holds `jwt`, `admins`, `require_mfa`, `allow_project_creation`, and `google: GoogleConfig`.
- `accounts/google/` implements Google only RS256 verification and `/auth/google/{start,callback}` routes.
- `accounts/layer.rs` resolves `fsa_pat_` tokens, then Google ID tokens, then `mcpfs_token` sessions, and injects `x-fsa-local-person` and `x-fsa-local-kind`.
- `app.rs` mounts `/mcp` behind `mcp_auth` with no RFC 9728 metadata endpoint and no `WWW-Authenticate` header on 401.
- `DocoClient` (`docs/doco.rs`) and `search/embedding.rs` only send static header secrets from encrypted columns `converter.secret_enc` and `provider.secret_enc`.
- `POST /api/access-tokens` (`api/dataplane.rs`) accepts only `x-fsa-local-kind: google`.

## 3. Requirements
- **FR-1 (Generic OIDC settings and Phase 4 cleanup)**:
  - `AuthConfig` SHALL include `oidc: OidcConfig` with fields `enabled`, `issuer_url`, `audience`, `client_id`, `client_secret` (write only encrypted secret under `FSA_TOKEN_KEY` via `secret_paths("auth")`), `required_scopes`, `username_claim` (default `"email"`), `allowed_domains` (default empty, meaning any email from the trusted issuer is permitted), `allowed_emails` (default empty), and `extra_audiences` (default empty, accepted for API bearer tokens only).
  - `auth.google` and `/auth/google/*` SHALL be removed from the active configuration and router. Existing YAML files and stored `server_setting` `auth` database rows carrying legacy `google` keys or `google.client_secret` SHALL still boot cleanly without error (retired keys dropped on read).
  - `ServerConfig::check()` SHALL validate `auth.oidc` when `enabled` is true (`issuer_url` must be an `http` or `https` URL with a host and no credentials; at least one of `audience` or `client_id` must be non empty; `username_claim` non empty; valid `required_scopes`, `allowed_domains`, `allowed_emails`, `extra_audiences`). `client_secret` SHALL remain optional to support public PKCE clients.
  - A server with `auth.oidc.enabled: true` SHALL be allowed to start without a static PEM key in `auth.jwt`.
  - All `auth.oidc.*` leaves SHALL be declared in `settings/field_meta.rs` and `settings/change_rules.rs` (`AUTH_KEYS`).

- **FR-2 (Inbound OAuth 2.1 Bearer JWT verification)**:
  - When `auth.oidc.enabled` is true and an incoming bearer token (`X-Forwarded-Authorization` or `Authorization: Bearer`) is not a `fsa_pat_` key and satisfies `scm_auth::looks_like_jwt`, `accounts/layer.rs` SHALL verify it through `scm_auth::JwtVerifier` (EdDSA and RS256, lazy OIDC discovery, cached JWKS).
  - Verification SHALL enforce `iss`, `aud` (configured `audience` plus `extra_audiences`, falling back to `client_id` when `audience` is empty), `exp`, `nbf`, and `required_scopes`.
  - For `VerifiedToken::User`, identity SHALL be resolved from `username_claim` (default `email`, refusing `email_verified == Some(false)`), checked against `allowed_domains`/`allowed_emails` when either list is non empty, matched or auto provisioned as a passwordless local account (refusing disabled accounts with HTTP 403), and injected as `x-fsa-local-person` + `x-fsa-local-kind: oidc`.
  - For `VerifiedToken::Service`, identity SHALL resolve to `service:<client_id>` (lowercased) with `x-fsa-local-kind: oidc_service` without creating a local user row.
  - Wrong audience, expired token, or bad signature SHALL NOT authenticate (HTTP 401); missing required scope SHALL return HTTP 403 with `WWW-Authenticate` carrying `error="insufficient_scope"`; disabled account SHALL return HTTP 403.
  - `POST /api/access-tokens` SHALL accept `x-fsa-local-kind: oidc` and continue refusing PATs, sessions, static JWTs, and service tokens with HTTP 403.
  - Existing `fsa_pat_` personal access tokens, local accounts with MFA, and static PEM `auth.jwt` tokens SHALL continue working unchanged.

- **FR-3 (RFC 9728 Protected Resource Metadata and WWW-Authenticate)**:
  - When `auth.oidc.enabled` is true, `app.rs` SHALL mount public `GET /.well-known/oauth-protected-resource` and `GET /.well-known/oauth-protected-resource/mcp` (and `/.well-known/oauth-protected-resource<mcp_path>` when customized) returning JSON with `resource` (`<public_base_url><mcp_path>` or configured audience), `authorization_servers: [issuer_url]`, `scopes_supported: ["openid", "email", "fsa:read", "fsa:write", "fsa:admin"]`, and `bearer_methods_supported: ["header"]`.
  - When `auth.oidc.enabled` is true, any HTTP 401 response on the MCP route or `/api/*` SHALL carry `WWW-Authenticate: Bearer resource_metadata="<base>/.well-known/oauth-protected-resource"` (with `error="invalid_token"` when a token was presented, and `scope="..."` when `required_scopes` is non empty).

- **FR-4 (Browser OIDC SSO)**:
  - `/login` SHALL display a "Sign in with SSO" button linking to `/auth/oidc/start` when `auth.oidc.enabled` is true and `client_id` is non empty.
  - `GET /auth/oidc/start` SHALL perform lazy OIDC discovery, generate 256 bit `state`, browser binding cookie (`fsa_oidc_state`, `HttpOnly`, `SameSite=Lax`, `Path=/auth/oidc`, `Max-Age=600`, `Secure` on HTTPS), `nonce`, and PKCE S256 verifier/challenge via `scm_auth`, and redirect with `Referrer-Policy: no-referrer`.
  - `GET /auth/oidc/callback` SHALL consume the single use state, verify constant time binding cookie and expiry, exchange the authorization code via `scm_auth::exchange_authorization_code`, verify the ID token via `JwtVerifier::verify_id_token` (audience `client_id`, constant time `nonce`), check allowlists and account status, preserve local MFA when enrolled on the account, and open a `mcpfs_token` session cookie (`via = "oidc"`, exempt from `auth.require_mfa`, compatible with legacy `via = "google"` sessions).
  - Activity log SHALL record `login.oidc` and `login.oidc.refused` without secrets or tokens.

- **FR-5 (Outbound OAuth 2.0 `client_credentials` for `doco` and model providers)**:
  - `converter` (form `doco`) and `provider` tables SHALL gain four additive nullable columns (`oauth_token_url`, `oauth_client_id`, `oauth_scope`, `oauth_resource`) via `ColumnMigration`, reusing `secret_enc` for encrypted `client_secret`.
  - Validation SHALL require `oauth_token_url` and `oauth_client_id` together, a valid `http`/`https` token URL without embedded credentials, and an encrypted secret (`has_secret == true`). `oauth_*` fields on converters SHALL be allowed on `doco` form only.
  - When configured, `DocoClient`, `search::embedding`, `search::rerank`, and `settings::probe` SHALL obtain tokens through a cached `scm_auth::TokenProvider<FsaHttpTransport>`, attach `Authorization: Bearer <jwt>`, and retry once after `force_refresh` on HTTP 401.
  - When unset, static header/bearer secret behavior SHALL remain unchanged.
  - Secrets and tokens SHALL never appear in error messages, API responses, or logs.

- **FR-6 (Tests, Documentation and Release)**:
  - E2E tests against `scm_auth::testutil::FakeIdp` SHALL cover RFC 9728 metadata, 401 `WWW-Authenticate`, EdDSA and RS256 bearer access on `/mcp` and `/api/fs/roots` with project ACLs, negative cases (wrong audience, expired, missing scope, disabled user), browser PKCE + nonce SSO flow, `POST /api/access-tokens`, and outbound `client_credentials` for `DocoClient` and `search::embedding` (caching, 401 retry, zero secret leak).
  - `README.md`, `AGENTS.md`, and `.agent_docs/{config,architecture,api,dependencies}.md` SHALL be updated; version bumped to `0.57.0`; `make check` green.

## 4. Amendments
- **2026-12-26 (v0.57.1, seamless SSO redirect on `/login`)**:
  - When `auth.oidc.enabled` is true and `client_id` is non empty, unauthenticated `GET /login` SHALL redirect (`303 See Other`, `Cache-Control: no-store`) directly to `/auth/oidc/start` (appending percent encoded `?next=...` when `safe_next` accepts the requested `next`), instead of showing the legacy email and password form.
  - Visiting `/login?local=1` or `/login?local=true` SHALL remain the break glass local login door, rendering the local email and password form along with the "Sign in with SSO" link.
  - Deployments with `auth.oidc.enabled = false` SHALL remain unchanged (`GET /login` returns `200` with the local form and no SSO link).
  - The OIDC refusal page (`accounts/oidc/pages.rs::refusal_page`) SHALL link to `/login?local=1` so an SSO failure never loops back into `/auth/oidc/start`.
