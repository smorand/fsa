# Generic OAuth 2.1 / OIDC authentication, RFC 9728 metadata and outbound client_credentials: technical design

> Id: SPEC-0146
> Linked spec: sdlc/specs/SPEC-0146-oauth2-oidc-auth/spec.md
> Generated on: 2026-12-24

## 1. Crate Integration and HTTP Transport
- `Cargo.toml` workspace dependency:
  `scm-auth = { git = "https://github.com/smorand/scm-auth.git", tag = "v0.1.1", default-features = false, features = ["axum"] }`
  (`reqwest` feature stays disabled because `fsa` uses `reqwest 0.12`).
- `crates/core/Cargo.toml` dev dependency adds `features = ["testutil"]` for `FakeIdp`.
- `deny.toml` appends `"https://github.com/smorand/scm-auth.git"` to `sources.allow-git`.
- `crates/core/src/accounts/oidc/transport.rs` defines `FsaHttpTransport` wrapping `reqwest::Client` (`Policy::none()`, `no_proxy()`, 10s connect and request timeout, 1 MiB body limit) implementing `scm_auth::HttpTransport` (`get_url`, `post_form`), plus a bounded process wide `TokenProviderPool` keyed by `(token_url, client_id, sha256(secret), scope, resource)` so outbound `TokenProvider<FsaHttpTransport>` instances cache tokens across requests while immediately reflecting DB config updates.

## 2. Configuration and Settings Migration
- `crates/core/src/config.rs`: replace `GoogleConfig` with `OidcConfig` under `AuthConfig.oidc`. Update `validate_oidc` and `LOCAL_TEMPLATE_SNAPSHOT` / `MINIO_TEMPLATE_SNAPSHOT`.
- `crates/core/src/settings/server_settings.rs`: `secret_paths("auth") => &["oidc.client_secret"]`. Strip retired `"google"` key and `"google.client_secret"` when reading stored `auth` rows so legacy databases boot and update cleanly.
- `crates/core/src/settings/server_settings_boot.rs`: add `"google"` under retired top level keys of `auth` and strip `"google.client_secret"` from decrypted secret maps before `join_secrets`; allow YAML import and server start when `auth.oidc.enabled` is true even without `auth.jwt` PEM keys.
- `crates/core/src/settings/change_rules.rs` and `field_meta.rs`: replace `google.*` entries with all 10 `oidc.*` entries.

## 3. Inbound OIDC Auth, Browser SSO and RFC 9728
- Replace `crates/core/src/accounts/google/` with `crates/core/src/accounts/oidc/`:
  - `mod.rs`: `OidcAuth` stored in `LocalAuth`, holding bounded `pending` PKCE sign ins, lazy `FsaHttpTransport`, lazy `OidcMetadata` + `JwtVerifier<FsaHttpTransport>` cache, and typed `Refusal` variants.
  - `transport.rs`: `FsaHttpTransport` and `TokenProviderPool`.
  - `account.rs`: `Accounts::oidc_account` and `Accounts::oidc_sign_in` (`OIDC_VIA = "oidc"`, `SessionUser.via_sso` matching `"oidc" | "google"`).
  - `bearer.rs`: `BearerOutcome` (`Authenticated { person, kind }`, `MissingScope { required }`, `Disabled`, `Rejected`, `Ignored`) verifying `looks_like_jwt` tokens via `JwtVerifier::verify`.
  - `pages.rs`: `GET /auth/oidc/start` and `GET /auth/oidc/callback` using `scm_auth::{generate_pkce, generate_random_token, build_authorization_url, exchange_authorization_code}` and `JwtVerifier::verify_id_token`.
- `crates/core/src/accounts/layer.rs`:
  - After `fsa_pat_` check, call `oidc::bearer::resolve` when `auth.oidc.enabled` and `looks_like_jwt`.
  - Return HTTP 403 with `WWW-Authenticate: Bearer resource_metadata="...", error="insufficient_scope", scope="..."` on `MissingScope`, HTTP 403 on `Disabled`, and inject `x-fsa-local-person` + `x-fsa-local-kind: oidc` (or `oidc_service`) on success.
  - After `next.run(req)`, when `auth.oidc.enabled` and status is 401 on the MCP path or `/api/*`, attach `WWW-Authenticate` via `scm_auth::www_authenticate_bearer`.
- `crates/core/src/app.rs`:
  - Mount `scm_auth::protected_resource_router(meta)` (`GET /.well-known/oauth-protected-resource`) plus `GET /.well-known/oauth-protected-resource/mcp` (and path scoped variant for custom `mcp_path`) when `auth.oidc.enabled` is true.
  - Update `mcp_mount::ROUTES` with the well known paths.
- `crates/core/src/api/dataplane.rs`: update `POST /api/access-tokens` to require `kind == Some("oidc")` (and update OpenAPI doc).

## 4. Outbound `client_credentials`
- `crates/core/src/storage/admin.rs`: add nullable `oauth_token_url`, `oauth_client_id`, `oauth_scope`, `oauth_resource` columns + `ColumnMigration`s to both `provider` and `converter` tables. Update `storage/rel/schema.rs` DDL fingerprints.
- `crates/core/src/settings/{converter,converter_rules,converter_store,converters}.rs` and `api/admin_converters.rs` and `converters_screen.rs`: persist, validate, and expose optional `oauth_*` fields on `doco` converters (`skip_serializing_if = "Option::is_none"`).
- `crates/core/src/settings/{model,store,registry}.rs` and `api/admin_settings.rs` and `models_screen.rs`: persist, validate, and expose optional `oauth_*` fields on model providers (`skip_serializing_if = "Option::is_none"`).
- `crates/core/src/docs/doco.rs` and `docs/resolve.rs`: attach optional `TokenProvider<FsaHttpTransport>` to `DocoClient`; send requests via closure factory so even multipart `enqueue` retries once on HTTP 401 after `force_refresh`, redacting tokens from error snippets.
- `crates/core/src/search/embedding.rs`, `search/rerank.rs`, `settings/probe.rs`: carry optional `OAuthClientCredentials` on targets; obtain Bearer JWT from `TokenProviderPool`, retry once on HTTP 401 after `force_refresh`.
- Keep the 177 tool MCP golden contract (`tool-contract-golden.json`) unchanged.
