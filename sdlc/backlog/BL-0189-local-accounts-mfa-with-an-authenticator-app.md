---
Id: BL-0189
Title: Local accounts: MFA with an authenticator app, part 2/2
Nature: FEAT
Source: auto cut of BL-0184
Created: 2026-11-29
Depends on: BL-0184
---

## What
Part 2 of the local accounts (part 1 is BL-0184: setup, login, sessions, password change, users admin). Each person sets up MFA with an authenticator app (TOTP, with recovery codes). An administrator can require MFA and reset the MFA of a person. Copied verbatim from the approved scope of run 4 (`.implement/auto/approved4.md`, "Part 3 scope"):

Part 3 scope: per user TOTP (QR + text secret, confirm with one valid code), 10 single use recovery codes shown once stored hashed, admin setting to require MFA, admin reset of MFA (audited), login asks code after password; replay of valid code refused; window +-1 step only; failures share lock counters with passwords; TOTP secret encrypted under key file; disabling MFA needs password and code; QR matches otpauth URI with issuer and email; required MFA also gates cookie session use on /mcp.
Test counts: P3 4/6/8.
Process limits: spec gate at most 4 rounds with fresh auditors; tests RED before production code; one commit and one full workspace gate per story; timing.py marks per story; per story review subagent; separate security review pass.
New crate: totp-rs (version verified with context7), rejected a hand written TOTP.

## Why
A password alone is a weak guard for an administrator account; a second factor limits the damage of a leaked or guessed password.

## Evidence
- BL-0184 part 1/2 gives accounts, sessions, the login lock counters and the users screen this part extends.
- The key file of BL-0183 already protects secrets in the admin store (SPEC-0119); the TOTP secret is stored under it.

## Notes
- Depends on BL-0184 part 1/2 (accounts, sessions, lock counters) and BL-0183 (key file).
- Security work: attacking tests and a separate review pass are part of the entry (code replay, brute force of codes sharing the lock counters of passwords, recovery code single use, secret never shown again after the confirmation, no secret in logs).
