# US-0409: browser OIDC PKCE SSO and Phase 4 Google auth cleanup

Spec: SPEC-0146
Nature: FEAT
Priority: P1

Replace `accounts/google/` and `/auth/google/*` with `accounts/oidc/` and `/auth/oidc/{start,callback}` using `scm_auth::oidc_flow` + `JwtVerifier::verify_id_token`, render "Sign in with SSO" on `/login`, preserve local MFA and `via_sso` handling (including legacy `"google"` session rows).
