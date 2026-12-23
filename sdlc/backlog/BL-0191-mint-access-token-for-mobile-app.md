---
Id: BL-0191
Title: Let a mobile app obtain a personal access token after a Google sign in
Nature: FEAT
Source: analysis of the android-file-classifier FSA backend (2026-12-23)
Created: 2026-12-23
---

## What
Today a personal access token (`fsa_pat_...`) is created only in the browser: `POST /app/access-tokens/create`
needs a session cookie and a CSRF token (`crates/core/src/accounts/pages_pat.rs`). The tools only list and
revoke (`admin.list_access_tokens`, `admin.revoke_access_token`). A native app cannot get a token without the
user copying it by hand.
Add a way for the app to mint its own token after the user signs in once with Google: for example
`POST /api/access-tokens` called with a Google ID token as `Authorization: Bearer` (already accepted when
`auth.google` is on), body `{name, days}`, answer `{token_id, token, expires_at}` shown once.

## Why
The Android app File Classifier must store a permanent token without any copy and paste. The user signs in
with Google in the app, the app mints and keeps the token (encrypted on the phone). Copying a token from
`/app/access-tokens` makes the setup painful.

## Notes
- Same rules as the screen: name validation, expiry bounds, one active token per name and owner, audit line.
- Refuse when the caller used a PAT to mint a PAT, or decide that explicitly in the spec.
- Listed and revocable in `/app/access-tokens`, so the user can cut a lost phone.
- Open question for the spec: Google ID token audience for a native Android client id (today the server checks
  its own web client id), or a browser redirect flow with a custom scheme.
- Related: BL-0190 (resumable upload).
