# US-0411: end to end OIDC and client_credentials tests against FakeIdp

Spec: SPEC-0146
Nature: FEAT
Priority: P1

Replace legacy Google OIDC tests and add comprehensive E2E tests against `scm_auth::testutil::FakeIdp` covering RFC 9728 discovery, `WWW-Authenticate` 401/403 headers, EdDSA and RS256 bearer access on `/mcp` and `/api/fs/roots` with project ACLs, negative token/scope/disabled checks, browser PKCE + nonce SSO, `POST /api/access-tokens`, and outbound `client_credentials` on `DocoClient` and `search::embedding`.
