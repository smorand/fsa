---
Id: BL-0193
Title: Generic OAuth 2.1 / OIDC authentication via scm-auth, RFC 9728 metadata and outbound client_credentials
Nature: FEAT
Source: Platform identity unification (Rauthy migration, Phase 2 and Phase 4 cleanup)
Created: 2026-12-24
---

## What
Replace the direct Google OIDC integration (`auth.google`, `/auth/google/*`) with generic OAuth 2.1 / OpenID Connect support backed by `scm-auth` (`v0.1.1`), ready for Rauthy or any standard OIDC provider:
1. Generic `auth.oidc` configuration in `ServerConfig` and `server_setting` (encrypted `oidc.client_secret` under `FSA_TOKEN_KEY`), retiring `auth.google` cleanly while tolerating legacy YAML and database rows at boot.
2. Inbound OAuth 2.1 Bearer JWT verification (`EdDSA` and `RS256` via lazy OIDC Discovery and cached JWKS) on `/mcp`, `/api/fs/*`, `/api/admin/*`, and `POST /api/access-tokens`, plus RFC 9728 Protected Resource Metadata (`/.well-known/oauth-protected-resource` and `/.well-known/oauth-protected-resource/mcp`) and `WWW-Authenticate: Bearer resource_metadata=...` challenges on HTTP 401/403.
3. Browser SSO over Authorization Code + PKCE S256 + state + nonce at `/auth/oidc/start` and `/auth/oidc/callback`, opening the standard `mcpfs_token` session cookie and showing "Sign in with SSO" on `/login`.
4. Outbound OAuth 2.0 `client_credentials` authentication (`scm_auth::TokenProvider` with caching and single 401 force refresh retry) on `doco` converters and model providers (embeddings and rerankers), reusing the existing encrypted secret column.

## Notes
- `fsa` uses `reqwest 0.12`, so `scm-auth` is imported with `default-features = false, features = ["axum"]` and bridged by a dedicated `FsaHttpTransport` implementing `scm_auth::HttpTransport`.
- Local accounts, MFA, personal access tokens (`fsa_pat_`), static PEM `auth.jwt`, and the 177 tool MCP contract stay intact.
