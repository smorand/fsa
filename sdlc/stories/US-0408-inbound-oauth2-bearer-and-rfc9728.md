# US-0408: inbound OAuth 2.1 Bearer JWT verification and RFC 9728 metadata

Spec: SPEC-0146
Nature: FEAT
Priority: P1

Verify EdDSA and RS256 OIDC Bearer JWTs in `accounts/layer.rs` via `scm_auth::JwtVerifier`, resolve user and service identities, mount RFC 9728 `/.well-known/oauth-protected-resource` (and `/mcp` path scoped variant), emit `WWW-Authenticate` on 401/403 responses on `/mcp` and `/api/*`, and accept OIDC bearer tokens in `POST /api/access-tokens`.
