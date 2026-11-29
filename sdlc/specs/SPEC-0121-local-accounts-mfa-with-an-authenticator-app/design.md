# SPEC-0121: Local accounts, MFA with an authenticator app, design

> Spec: sdlc/specs/SPEC-0121-local-accounts-mfa-with-an-authenticator-app/spec.md
> Nature: FEAT
> Depth: L
> Security: second factor, replay, brute force, secret custody; separate adversarial review after the stories
> Designed on: 2026-11-29
> Target tier: 1

## 1. Stack and skills
Existing stack, skill `rust`. One new dependency: `totp-rs` 6.0.0 (context7 `/constantoine/totp-rs`), features `otpauth`, `qr`, `gen_secret`. It gives the otpauth address (`Builder` with issuer and account name), code generation at a given time, and `to_qr_base64()` (PNG). The window of plus or minus one step and the replay rule are enforced by our code over `generate` at a given time, so the step of an accepted code is known. A hand written TOTP is rejected by the owner. Everything else is in the tree: `sha2`, `rand`, `base64`, `hex`, and the key file helpers of `git/oauth/cipher.rs` (AES-GCM under the 32 byte master key held by `RelationalRegistry`, SPEC-0120 DEC-008).

## 2. Approaches
### Chosen: the second factor lives in the accounts engine, the proof is a row, the gate is one more step of the existing layer
The login engine returns a new outcome (`NeedCode`) that carries a proof id. The proof is a random id stored hashed in a new table with the person, the `fsa_csrf` cookie hash and a creation time. The code form consumes it. The layer that already resolves `fsa_session` also checks "required and not enrolled" and refuses, so no door needs its own check.
### Rejected: a signed cookie proof
It could not be used up or killed by a reset or a disable of the user.
### Rejected: a session flagged "half signed in"
A half session would be accepted by the resolvers of every door and by the idle timeout code. A proof that is not a session cannot open anything by construction.
### Rejected: a step check inside the library only
`check_current` does not say which step matched, so replay could not be refused. The engine computes the three candidate codes with `generate` and keeps the matching step.

## 3. Architecture
```
POST /login        -> Accounts::login -> LoginOutcome::NeedCode{proof_id} -> code page (cookie fsa_mfa=proof_id)
POST /login/code   -> Accounts::verify_code(proof, csrf_hash, code|recovery, addr) -> Signed | Wrong | Locked | NoProof
/app/account       -> mfa start, confirm, disable (Accounts::mfa_*)  forms bound to the person token
/app/users/reset-mfa, admin.reset_user_mfa -> Accounts::reset_mfa
layer.rs           -> after the password change gate: require_mfa running and person not enrolled -> 403 / redirect
auth.require_mfa   -> AuthConfig field, settings section "auth", helper text, tools get/set
```

## 4. Data model
Admin schema, plain columns, SQLite and PostgreSQL share every query text.
- `local_user` gains nullable or defaulted column migrations (`ColumnMigration`): `mfa_secret` (Text, AES-GCM of the base32 secret as hex, null when off), `mfa_pending` (Text, same form, the pending secret), `mfa_last_step` (BigInt, default 0), `mfa_on` (BigInt, default 0). `migrate.rs::columns_of` already copies migrated columns.
- `mfa_recovery(email_key, code_hash, PK(email_key, code_hash))`: SHA-256 of the normalized code (upper case, no dash or space). A delete with the affected row count makes single use atomic.
- `mfa_proof(proof_hash PK, email_key, csrf_hash, created_at)`: one live row per csrf hash (a second password step replaces it).
Single use of a step: `UPDATE local_user SET mfa_last_step = ?step WHERE email_key = ? AND mfa_last_step < ?step AND mfa_on = 1`; one row affected means accepted. This is the one atomic decision for simultaneous submissions. Recovery codes use `DELETE ... WHERE email_key AND code_hash` and test rows affected.
Attempts: counted before judgement through the existing `reserve` on keys `u:<email>` and `a:<address>`; a right code at the code step clears the email key and releases the address key. A right password with protection on releases both and clears nothing.

## 5. Contracts and interfaces
`accounts::mfa` (pure: secret generation, otpauth, QR, candidate steps, recovery code generation and normalization; unit level). `Accounts` gains: `mfa_start(user, password, addr)`, `mfa_confirm(user, code, addr)`, `mfa_disable(user, password, code, addr)`, `verify_code(...)`, `reset_mfa(email, by)`, `mfa_on(email)`. `LoginOutcome::NeedCode(String)`. `LocalAuth` gains `require_mfa: AtomicBool` set at boot from the stored `auth.require_mfa`, and a flag for the master key being available. Tools in `tools/users.rs`: `admin.reset_user_mfa`, `admin.get_require_mfa`, `admin.set_require_mfa`; the latter two read and write the `auth` section through `tools::settings`, so validation is shared. Log line `account.mfa_reset` with ids only.

## 6. File structure impact
New `accounts/mfa.rs`, `accounts/pages_mfa.rs`, `accounts/mfa_e2e.rs`, `accounts/mfa_pages_e2e.rs`, `crates/fsa/tests/mfa_e2e.rs`. Edits: `Cargo.toml` and `crates/core/Cargo.toml` (totp-rs), `storage/admin.rs` (columns, two tables), `migrate.rs`, `accounts/{engine,store,layer,pages,pages_users,mod,testkit}.rs`, `config.rs` (`AuthConfig.require_mfa`), `settings/{server_settings,change_rules}` as needed, `settings_screen.rs` (helper text), `tools/users.rs`, `mcp/server.rs`, `TOOL_CONTRACT.txt`, `tool-contract-golden.json`, README, AGENTS.md, `.agent_docs`.

## 7. Compatibility and risks
Persons with protection off sign in unchanged. Tool count 155 to 158 and the sidebar and contract tests change (declared exceptions). Risk: a lost phone for the only administrator (reported, no command line reset). Risk: decrypt failure after a key change: code wrong, recovery works (FR-NEW-012). Risk: PostgreSQL concurrency: the conditional UPDATE and DELETE are single statement atomic.

## 8. Security design
One answer `Wrong code.` for every wrong code case. Attempts counted before judgement so a burst gets at most 5 judgements. Replay refused by the conditional update of `mfa_last_step`. Secret encrypted, shown only in the start answer, `no-store`. Proof stored hashed, bound to the csrf cookie, 5 minutes inclusive, killed by reset, user disable and MFA disable. No code, secret or proof in logs (ids only). Forms of a signed in person use the one time token; start and disable need the current password so a stolen session cannot enroll or remove.

## 9. Test strategy
`e2e_0121_NNN` in `accounts/mfa*_e2e.rs` with the movable clock and scratch SQLite; PostgreSQL where `MCPFS_TEST_PG_DSN` is set; a binary test in `crates/fsa/tests`. Tests RED first per story. Codes in tests are computed with the same crate at a chosen time.

## 10. Decisions log
- DEC-001 totp-rs 6.0.0, hand written rejected.
- DEC-002 the proof is a hashed row bound to the csrf cookie, not a half session.
- DEC-003 replay by atomic conditional update of the last step.
- DEC-004 recovery codes stored as SHA-256 of the normalized code (10 characters from a 32 symbol alphabet, about 50 bits each, plus the lock).
- DEC-005 the gate sits in the existing layer, after the password change gate.
- DEC-006 `require_mfa` follows the `auth` settings mechanism, applied at next start.

## 11. Stories
| Story | Covers | Tier |
|---|---|---|
| US-0371 mfa core: crate, secret, codes, recovery, schema, store | FR-NEW-001, 005, 006, 012 (core) | 1 |
| US-0372 enroll and disable on the account page | FR-NEW-001, 002, 003, 008, 011, 012, 013 | 1 |
| US-0373 sign in with a code, proof, shared lock | FR-NEW-004, 005, 006, 007, FR-MOD-001, 002 | 1 |
| US-0374 require, gate, reset, users screen, tools, docs | FR-NEW-009, 010, 014, 015, 016, FR-MOD-003, 004 | 1 |

### Test to story map
US-0371: UT-001 to 004, IT-001, IT-005. US-0372: IT-009, E2E-001, 002, 005, 010. US-0373: IT-002, 003, 004, 006, 008, 010, E2E-003, 004. US-0374: IT-007, IT-011, E2E-006, 007, 008, 009.

## 12. Drift notes (implementation)
