# Local accounts: MFA with an authenticator app: functional specification

> Id: SPEC-0121
> Nature: FEAT
> Depth: L
> Depth evidence: FEAT / depth L: 5 areas (enrollment, sign in with a code, recovery codes, requirement and reset by an administrator, reach on the doors), 16 requirements, 1 new dependency, 3 new tools, security sensitive. Part 3 of 3 of auto run 4 (part 2 of the local accounts, BL-0189; the accounts themselves are SPEC-0120, run 4 part 2).
> Status: implemented
> Generated on: 2026-11-29
> Project: existing
> From backlog: BL-0189
> Depends on: SPEC-0120, SPEC-0119
> Security: second factor on a sign in; code replay, brute force of codes, recovery code single use, secret custody
> CVSS: n/a
> Affected: n/a
> Fixed in: n/a

## 1. Summary
A person can protect their account with an authenticator app. In the account page the person starts the setup, scans a QR image (or types the text secret), confirms with one valid code, and receives 10 recovery codes shown once. From then on the sign in asks for a code after the password. A person disables the protection with the password and a code. An administrator can require the protection for everyone and can reset the protection of a person who lost the phone. A person who must have the protection and has none can use nothing but the page that sets it up.

## 2. Current State (MANDATORY, every depth)
SPEC-0120 gave local accounts: setup, sign in with email and password, sessions in the cookie `fsa_session`, a lock after five failures per email or per address, the account page, the users screen and five administrator tools. A sign in needs only the password. No second factor, no recovery code and no requirement setting exist. The key file (SPEC-0119) already encrypts the secrets of the administration store.

### 2.1 What users can do today
- Sign in with a password; change the own password; an administrator creates, disables, enables, promotes and resets users.

### 2.2 Specs governing this area
SPEC-0120 (accounts, lock, sessions, doors, users screen), SPEC-0119 (key file), SPEC-0114 and 0116 (settings in the database, the `auth` section), SPEC-0118 (page shell).

### 2.3 What is verified today
Tests cover the sign in, the lock counters, sessions, the doors and the users screen of SPEC-0120. Nothing covers a second factor.

## 3. Scope
### 3.1 In scope
- Enrollment with a QR image and a text secret, confirmed by one valid code.
- 10 single use recovery codes.
- A code asked after the password at sign in; replay refused; failures share the lock counters of passwords.
- Disabling the protection with the password and a code.
- A setting that requires the protection; the gate on the doors.
- Reset of the protection of a person by an administrator, recorded, on the users screen and as a tool.
- The secret held encrypted under the key; no secret or code in logs.

### 3.2 Out of scope, and why
- Hardware keys, SMS and email codes: not asked.
- Remembering a device to skip the code: not asked.
- Gateway token callers and the `mcpfs_token` cookie: the gateway governs them; this feature changes only local sessions.
- Regenerating recovery codes without disabling: a person disables then enrolls again.
- The only administrator who lost both the phone and the recovery codes: no other administrator can reset them; there is no command line reset in this increment (reported to the owner, not a backlog entry).
- Re-authentication of an administrator for a reset: accepted risk, a reset is recorded and a session ends after 8 idle hours (SPEC-0120).

### 3.3 Constraints imposed by the context
- The code is the standard time based one time password: 6 digits, 30 second step, SHA-1, as every common authenticator app expects.
- The computation comes from a maintained library (`totp-rs`); a hand written one is rejected by the owner.
- Time is the one injectable clock of SPEC-0120.
- The owner's server on port 5002 and its data folder must not be touched by any test.

## 4. Actors
- **Person**: a local user with a session.
- **Platform administrator**: manages users and settings.
- **Visitor**: signing in, between the password and the code.

## 4.5 Bounded contexts
| Context | What it owns | Key concepts |
|---|---|---|
| Second factor | secret, recovery codes, enrollment, requirement | code, step, recovery code, proof |
| Sign in guard | failures and locks (SPEC-0120) | lock, address |
| Reach | the gate on the doors | door |

## 5. Usage scenarios
### SC-001: Enroll
**Actor:** person
**Preconditions:** signed in, protection off.
**Flow:**
1. The person opens the account page and starts the setup → a QR image and the text secret are shown.
2. The person scans, types the code the app shows → the protection is on and 10 recovery codes are shown once.
**Postconditions:** the secret is never shown again.
**Exceptions:**
- EXC-001a: a wrong code → refused, the setup stays pending with the same secret, the failure counts toward the lock.
- EXC-001b: the setup is abandoned → nothing is on; a new start gives a new secret.

### SC-002: Sign in with a code
**Actor:** person
**Preconditions:** protection on.
**Flow:**
1. The person gives email and password → no session yet; a code page asks for a code.
2. The person gives the current code, or opens the recovery field and gives a recovery code → the session starts.
**Exceptions:**
- EXC-002a: wrong code → the same answer for every kind of wrong code; counts as a failure.
- EXC-002b: the same valid code used twice → the second is refused.
- EXC-002c: a recovery code used twice → the second is refused.
**Interactions:** SC-003.

### SC-003: Codes and the lock
**Actor:** visitor
**Flow:** five failures of any mix of password, code, recovery code and setup confirmation for one email, or five from one address, lock the next attempt for 15 minutes with the doubling of SPEC-0120.

### SC-004: Disable
**Actor:** person
**Flow:** the person gives the current password and a valid code → the protection is off and the recovery codes are gone.

### SC-005: Require and reset
**Actor:** platform administrator
**Flow:**
1. The administrator turns on `auth.require_mfa` in the settings; after the next start every local session without the protection can open only the account page until enrolled.
2. The administrator resets the protection of a person → it is off, the sessions of that person end, the reset is recorded.
**Exceptions:**
- EXC-005a: the person is required and has no protection after the reset → after the password they land on the account page with the setup offered.

## 6. Functional requirements
### 6.1 New
#### FR-NEW-001 [EARS-E]: Start the setup
> WHEN a signed in person with the protection off starts the setup on the account page THE accounts context SHALL show a QR image and the same secret as text, and keep the setup pending.
- **Business rules:** the secret is 160 random bits shown as 32 base32 characters in groups of 4; the QR encodes the standard otpauth address with the type `totp`, the issuer `fsa`, the person's email as account name, the secret, 6 digits, a 30 second period and the algorithm SHA1; a pending setup has no expiry and lives until replaced, confirmed or dropped by a reset; after a reload of the account page in the middle of a setup the person starts again; a new start replaces the pending secret; nothing is on until confirmed; a reload of the account page after the start shows no secret; order of checks, the first failing one is the only one reported: 1 anti forgery token (403), 2 lock (429), 3 the protection is on (409 `Two factor is already on.`), 4 the current password (403 `The current password is not correct.`, counts as a failure); a stolen session alone cannot enroll an authenticator.
- **User visible text:** section `Two factor authentication`, field `Current password`, button `Set up`, labels `Secret` and `Code`, button `Confirm`.
- **Scenario:** SC-001
- **Priority:** Must

#### FR-NEW-002 [EARS-E]: Confirm the setup
> WHEN the person submits one code that is valid for the pending secret THE accounts context SHALL turn the protection on and show 10 recovery codes once.
- **Business rules:** order of checks, the first failing one is the only one reported: 1 anti forgery token (403), 2 lock (429), 3 a setup is pending (409 `No setup in progress.`), 4 the code (400 `The code is not correct.`, counts as a failure); the step of the confirming code counts as accepted, so signing in with a code of the same or an earlier step is refused; the answer is `no-store`; the secret is not in the answer; a recovery code never confirms a setup; on success the other sessions of the person end and the current one stays.
- **User visible text:** `Two factor is on. Recovery codes (shown once):` then the codes.
- **Scenario:** SC-001
- **Priority:** Must

#### FR-NEW-003 [EARS-S]: Secret shown once
> WHILE a pending or confirmed secret exists THE accounts context SHALL show the secret only in the answer that starts the setup.
- **Business rules:** after confirmation or abandonment no page, tool or message returns the secret or a recovery code; the users screen shows only `On` or `Off`; a repeated read of the account page shows no secret; a refused confirmation shows the Confirm form again without the secret; a reload of a pending setup shows only `Set up`.
- **Scenario:** SC-001
- **Priority:** Must

#### FR-NEW-004 [EARS-E]: A code after the password
> WHEN the password of a person with the protection on is right THE accounts context SHALL not start a session and SHALL ask for a code.
- **Business rules:** the answer to the login form is the code page (200, `no-store`) at the same address; it records that the password was right, valid 5 minutes inclusive (a proof exactly 5 minutes old is valid, one 5 minutes and 1 second old is refused), usable only for that person and only from the browser that gave the password; wrong codes do not use up the proof, a right code or recovery code uses it up at once; the proof stays valid through a lock of that email or of the address, and the code form then answers 429; the proof is dead after a reset of the protection, a disable of the user, or a disable of the protection; order of checks on the code form: 1 anti forgery token (403), 2 the proof is valid (303 `/login`, also when expired, from another browser, used up or dead), 3 lock of the email and of the address (429), 4 the code or recovery code (401 `Wrong code.`, counts as a failure); the code form has two fields, `Code` accepts the 6 digit code only, and the link `Use a recovery code` shows the field `Recovery code`, which accepts a recovery code only; both fields filled, or neither, gives 401 `Wrong code.` and counts as a failure; a person with the protection off signs in as in SPEC-0120; a right password for a locked email stays locked (SPEC-0120); the session starts new at the code step and replaces any session id the browser presented; the return address given at the password step is kept through the code page and judged by the same site rule as SPEC-0120; a second password step in the same browser replaces the proof; a lock of the email or of the address leaves the proof valid and the code form answers 429; after the code, the person lands on the return address or `/app/home`, or on `/app/account` when a password change is pending.
- **User visible text:** page title `Two factor`, field `Code`, link text `Use a recovery code`, field `Recovery code`, button `Verify`, refusal `Wrong code.`
- **Scenario:** SC-002
- **Priority:** Must

#### FR-NEW-005 [EARS-E]: The code rules
> WHEN a code is submitted THE accounts context SHALL accept it only if it equals the code of the current 30 second step, the step before or the step after, and no code of that step or a later one was accepted before for that person.
- **Business rules:** a code is 6 digits, spaces around or inside it are ignored; steps further than one away are refused; the last accepted step is kept per person and a code of that step or any earlier one is refused even when inside the window; a disable, a reset and a new enrollment clear it; a step already accepted, and every earlier step, is refused (replay), also for the confirmation of the setup and for the disable; a recovery code does not use up a step; two simultaneous submissions of one valid code let exactly one pass; a person who confirms the setup and signs in with a code of the same step is refused and waits for a later step; a code of a later step passes.
- **Scenario:** SC-002
- **Priority:** Must

#### FR-NEW-006 [EARS-E]: Recovery codes
> WHEN the protection is turned on THE accounts context SHALL create 10 recovery codes, show them once, and accept each only once in place of a code at sign in and at disable.
- **Business rules:** a recovery code is 10 characters from the alphabet of the one time password of SPEC-0120 (no look alike characters) written as two groups of 5 separated by `-`; the server keeps no readable copy; a used code is spent at once; letter case, spaces and the dash are ignored when comparing, and codes are generated in upper case; a recovery code does not work for the setup; two simultaneous submissions of one recovery code let exactly one pass; a refused recovery code gives the answer of the form it was sent on (401 `Wrong code.` at sign in, 403 `The code is not correct.` at disable) and counts as a failure.
- **User visible text:** `Wrong code.`
- **Scenario:** SC-002
- **Priority:** Must

#### FR-NEW-007 [EARS-W]: Shared lock
> IF five attempts in a row fail for one email or from one address, counting wrong passwords, wrong codes, wrong recovery codes, a wrong current password, a wrong code at disable and a wrong setup confirmation, THEN THE accounts context SHALL lock that email or address as SPEC-0120 FR-NEW-006 says.
- **Business rules:** one counter per email and one per address, the same as the passwords (for the forms of a signed in person, the email of that person and the address); this supersedes the wording of SPEC-0120 SC-003 and FR-NEW-006 that a success resets both counters (FR-MOD-001); a right password of a person with the protection on clears nothing: the code step that follows is a new attempt, and only a completed sign in clears the counter of the email, never the counter of the address (an attacker who knows one password cannot reset the address counter by signing in to an own account); the address is the real peer address, or the last `X-Forwarded-For` entry when the peer is loopback; a locked attempt answers 429 `Too many attempts. Try again later.` with `Retry-After`, before the code is looked at; an attempt is counted before the code is judged, so a burst of simultaneous wrong codes gets at most 5 judgements and the rest are 429; a right current password at setup start or disable is not counted as a failure, a wrong code at disable is.
- **Scenario:** SC-003
- **Priority:** Must

#### FR-NEW-008 [EARS-E]: Disable
> WHEN a signed in person with the protection on submits the current password and a valid code or recovery code THE accounts context SHALL turn the protection off and delete the secret and the recovery codes.
- **Business rules:** order of checks: 1 anti forgery token (403), 2 lock (429), 3 the protection is off (409 `Two factor is off.`), 4 the person is required (409 `Two factor is required.`, nothing spent, not counted), 5 password (403 `The current password is not correct.`, counts), 6 code or recovery code (403 `The code is not correct.`, counts); on success the other sessions of the person end and the current one stays
- **Scenario:** SC-004
- **Priority:** Must

#### FR-NEW-009 [EARS-S]: Required protection
> WHILE the running setting `auth.require_mfa` is on THE accounts context SHALL let a local session without the protection open only the account page, its forms, sign out and the login pages, on every door.
- **Business rules:** the setting is in the `auth` section, changed on the settings screen and with the settings tools, and applies at the next start like every setting; the gate follows the running value; the gate covers `/mcp`, `/api/fs` and every screen for a cookie session; the setting is off by default; a refused door answers 403 with `{"error":"ERR_FORBIDDEN","detail":"enable two factor first"}` and a screen redirects to `/app/account`; the exemptions are those of the one time password rule of SPEC-0120 , unchanged; the forms of a person live under `/app/account`, so they are exempt; the administrator reset on `/app/users` and the three tools are gated like every other door, which is intended; the gate runs after the password change gate, so on `/api/fs` and `/mcp` the body is the one of the first refusing gate; when a password change is pending as well, `change your password first` is answered first, then `enable two factor first`; gateway tokens and the `mcpfs_token` cookie are not affected.
- **Scenario:** SC-005
- **Priority:** Must

#### FR-NEW-010 [EARS-E]: Reset by an administrator
> WHEN an administrator resets the protection of a person THE accounts context SHALL turn it off, delete secret and recovery codes, end every session of that person and record the reset.
- **Business rules:** order of checks: anti forgery token, administrator, email, user exists; resetting a person with the protection off behaves the same: sessions end, a pending setup is dropped, the lock counters are cleared and the log line is written; an administrator may reset their own, which ends their current session; a pending setup of that person is dropped; the lock counters of that email are cleared; the record is one line of the server log with the event `account.mfa_reset`, who, whom and when, and no secret; a reset of the password by an administrator (SPEC-0120) does not touch the protection.
- **User visible text:** button `Reset two factor`, answer `Two factor reset.` (an administrator who resets their own protection is sent to `/login` with that text, since their session ends)
- **Scenario:** SC-005
- **Priority:** Must

#### FR-NEW-011 [EARS-U]: Anti forgery
> THE accounts context SHALL refuse every form of this feature without a valid anti forgery token with `403` and the body of FR-NEW-009 of SPEC-0120.
- **Business rules:** the forms of a signed in person (start, confirm, disable, reset) use the one time token bound to that person; the code form uses the token of the login form.
- **Scenario:** SC-001, SC-002, SC-004, SC-005
- **Priority:** Must

#### FR-NEW-012 [EARS-U]: The secret at rest
> THE accounts context SHALL hold the secret only encrypted under the key of the server.
- **Business rules:** when the running server has no key available the setup is refused with 409 `Two factor needs a key file.`; a pending secret that the key cannot open is dropped, the confirmation then answers 409 `No setup in progress.` and the person starts again; no key available means the key file of SPEC-0119 cannot be read at the start of the server; a stored secret that the key cannot open makes the code of that person wrong (`Wrong code.`, counts as a failure) while the recovery codes still work, and a log line without the secret says so.
- **Scenario:** SC-001, SC-002
- **Priority:** Must

#### FR-NEW-013 [EARS-U]: Nothing secret in logs
> THE accounts context SHALL write no secret, code, recovery code or proof into any log line or error text.
- **Scenario:** SC-001, SC-002, SC-004, SC-005
- **Priority:** Must

#### FR-NEW-014 [EARS-E]: Users screen and tools
> WHEN an administrator opens the users screen THE accounts context SHALL show a column `Two factor` (`On` or `Off`) and a reset button per row.
- **Business rules:** the column and the button follow the layout of the users screen of SPEC-0120; the reset is subject to FR-NEW-010.
- **User visible text:** column `Two factor`, values `On` and `Off`.
- **Scenario:** SC-005
- **Priority:** Must

#### FR-NEW-016 [EARS-E]: Tools
> WHEN an administrator calls `admin.reset_user_mfa`, `admin.get_require_mfa` or `admin.set_require_mfa` THE accounts context SHALL do what the screen and the settings do.
- **Business rules:** tools `admin.reset_user_mfa` (email) returning `{email}`, `admin.get_require_mfa` returning `{require_mfa, restart_required}` (`require_mfa` is the running value, `restart_required` is true when the stored value differs) and `admin.set_require_mfa` (boolean) returning `{require_mfa, restart_required}` mirror the screen; `auth.require_mfa` is also reachable through the settings tools with the same validation; refusals are `ERR_FORBIDDEN` for a person who is not an administrator, `ERR_NOT_FOUND` `No such user.`, `ERR_INVALID_ARGUMENT` `Enter a valid email address.`, and `ERR_INVALID_ARGUMENT` `Enter true or false.` for a non boolean value; the frozen tool contract lists the three tools and its counts change.
- **Scenario:** SC-005
- **Priority:** Must

#### FR-NEW-015 [EARS-U]: Helper text
> THE settings screen SHALL show an `(i)` helper text beside `auth.require_mfa`.
- **User visible text:** `Everyone who signs in with a password must set up an authenticator app before using anything else.`
- **Scenario:** SC-005
- **Priority:** Should

### 6.2 Modified
#### FR-MOD-001: Counters and attempts (SPEC-0120 SC-003, FR-NEW-006)
The attempts counted toward a lock now also include wrong codes, wrong recovery codes, a wrong current password at setup start or disable, a wrong code at disable, and a wrong setup confirmation. A completed sign in clears the counter of the email only and never the counter of the address; the shipped behavior already does so and the SPEC-0120 wording is corrected. A right password of a person with the protection on clears nothing.
- **Priority:** Must

#### FR-MOD-002: The sign in answer (SPEC-0120 sign in flow)
For a person with the protection on a right password answers the code page instead of a session. Persons with the protection off are unchanged.
- **Priority:** Must

#### FR-MOD-003: Exempt pages (SPEC-0120 FR-NEW-013)
The pages reachable while a gate refuses are unchanged; the forms of a person are under `/app/account` and already exempt; the administrator reset is gated like any door.
- **Priority:** Must

#### FR-MOD-004: Users screen and tool contract (SPEC-0120 FR-NEW-014)
The users screen gains the column `Two factor` and the button `Reset two factor`; the tool count goes from 155 to 158 and the frozen contract is regenerated and reviewed.
- **Priority:** Must

## 7. Non functional requirements
Every refusal of a code at sign in (wrong digits, wrong recovery code, a stored secret the key cannot open) shows the same text and status, so the answer does not tell which case happened. A refused attempt for an unknown email never reaches the code step.

## 8. Edge case matrix
| Category | Case | Expected | Test |
|---|---|---|---|
| Time | code of the step before and after | accepted | UT-002 |
| Time | code two steps away | refused | UT-002 |
| Time | proof 5 minutes and 1 second old | 303 `/login` | E2E-003 |
| Idempotency | one valid code twice | second refused | IT-002 |
| Concurrency | one valid code from 8 requests | exactly one passes | IT-003 |
| Idempotency | recovery code twice | second refused, 9 remain | IT-004 |
| Data | code with spaces, 5 digits, 7 digits, letters | spaces ok; others `Wrong code.` | UT-003 |
| Data | recovery code lower case without dash | accepted once | UT-004 |
| Partial | setup abandoned, restarted | new secret, old refused | IT-001 |
| Dependency | no key file | 409 | IT-005 |
| Dependency | key changed | wrong code answer, recovery code works | IT-005 |
| Security | codes brute forced from one address | locked after five, shared with passwords | E2E-004 |
| Security | right password between wrong codes | email counter not cleared | IT-008 |
| Concurrency | 20 parallel wrong codes | at most 5 judged, rest 429 | IT-008 |
| Security | sign in to an own account to reset the address counter | address counter kept | IT-006 |
| Security | proof of one browser used by another | 303 `/login` | E2E-003 |
| Ordering | required, reset, then sign in | lands on account page | E2E-007 |
| Ordering | password change pending and required | `change your password first` first | E2E-007 |
| Navigation | code page opened with no proof | 303 `/login` | E2E-003 |
| Idempotency | reset of a person with the protection off | succeeds, sessions end, line written | IT-007 |
| Partial | disable while required | 409, nothing changes | E2E-005 |

## 9. Acceptance test summary
Test counts required by the owner: at least 4 unit, 6 integration, 8 end to end.
| Test | Action | Category | Scenario | Requirements | Priority |
|---|---|---|---|---|---|
| UT-001 | New | happy | SC-001 | FR-NEW-001 | Must |
| UT-002 | New | edge | SC-002 | FR-NEW-005 | Must |
| UT-003 | New | edge | SC-002 | FR-NEW-004, 005 | Must |
| UT-004 | New | edge | SC-002 | FR-NEW-006 | Must |
| IT-001 | New | edge | SC-001 | FR-NEW-001, 002 | Must |
| IT-002 | New | security | SC-002 | FR-NEW-005 | Must |
| IT-003 | New | security | SC-002 | FR-NEW-005, 006 | Must |
| IT-004 | New | security | SC-002 | FR-NEW-006 | Must |
| IT-005 | New | failure | SC-001, SC-002 | FR-NEW-012 | Must |
| IT-006 | New | security | SC-003 | FR-NEW-007 | Must |
| IT-007 | New | happy | SC-005 | FR-NEW-010, 014 | Must |
| IT-008 | New | security | SC-003 | FR-NEW-007 | Must |
| IT-009 | New | happy | SC-004 | FR-NEW-008 | Must |
| IT-010 | New | security | SC-002 | FR-NEW-004 | Must |
| IT-011 | New | failure | SC-005 | FR-NEW-016 | Must |
| E2E-001 | New | happy | SC-001, SC-002 | FR-NEW-001 to 004, 006 | Must |
| E2E-002 | New | security | SC-001 | FR-NEW-003, 013 | Must |
| E2E-003 | New | security | SC-002 | FR-NEW-004, 011 | Must |
| E2E-004 | New | security | SC-003 | FR-NEW-007 | Must |
| E2E-005 | New | failure | SC-004 | FR-NEW-008, 009 | Must |
| E2E-006 | New | happy | SC-005 | FR-NEW-010, 011, 014 | Must |
| E2E-007 | New | security | SC-005 | FR-NEW-009, 015 | Must |
| E2E-008 | New | journey | SC-001 to 005 | FR-NEW-001 to 016 | Must |
| E2E-009 | New | security | SC-001 to 005 | FR-NEW-013 | Must |
| E2E-010 | New | security | SC-001, SC-004 | FR-NEW-011 | Must |

### 9.2 Test details
#### UT-001: The otpauth address
- **Given** a secret and the email `ann@x.io`
- **When** the address is built
- **Then** it holds `totp`, issuer `fsa`, the email, the secret, 6 digits, period 30, SHA1, and the QR decodes to the same address.

#### UT-002: The window
- **Given** a fixed secret and a clock
- **When** codes of steps -2, -1, 0, +1, +2 are checked
- **Then** -1, 0, +1 pass and -2, +2 do not.

#### UT-003: Code forms
- **Then** `123 456` is read as `123456`; 5 digits, 7 digits, letters and an empty value in the field `Code` are wrong.

#### UT-004: Recovery code forms
- **Then** `abcde-fghjk` and `ABCDEFGHJK` compare equal; the generated codes use only the alphabet.

#### IT-001: Pending setup
- **Given** a person who starts the setup twice
- **When** the first secret's code is submitted
- **Then** it is refused, and the second secret's code turns the protection on.

#### IT-002: Replay
- **Given** protection on
- **When** one valid code signs in, then is sent again for a new sign in in the same step
- **Then** the second is refused; a code of the next step works; the confirming code of the setup is refused the same way.

#### IT-003: Simultaneous use
- **When** one valid code, and separately one recovery code, are each submitted by 8 tasks at once
- **Then** exactly one of each passes.

#### IT-004: Recovery code single use
- **When** a recovery code signs in twice
- **Then** the second is refused and 9 codes remain.

#### IT-005: Key custody
- **Then** with no key the setup answers 409; with another key the stored secret is not read, the code is wrong, a recovery code works, a log line without the secret says so, a pending secret is dropped; the stored bytes are not the secret.

#### IT-006: Address counter kept
- **Given** the attacker knows the passwords of A and B
- **When** four wrong codes for B come from the address, then a complete sign in to A from the same address, then one more wrong code for B
- **Then** the fifth failure locks the address.

#### IT-007: Reset
- **When** an administrator resets a person with the protection on, then a person with it off
- **Then** secret, codes and sessions are gone, the log line `account.mfa_reset` exists with no secret, the second reset also succeeds and writes its line, and the person signs in with the password alone.

#### IT-008: Email counter kept
- **When** four wrong codes for one person, the right password again, one more wrong code; separately 20 parallel wrong codes for one person
- **Then** the email is locked; the parallel burst gives at most 5 times 401 and the rest 429.

#### IT-009: Disable
- **When** the person disables with the right password and a code of a later step than the confirming one, and with a recovery code, then with a wrong recovery code (403 `The code is not correct.`, counted) and with a secret the key cannot open
- **Then** the protection is off, secret and codes are gone, other sessions ended, the current one stays.

#### IT-010: Life of the proof
- **Then** the proof survives wrong codes, is used up by a right code, and is dead after a reset, a disable of the user and a disable of the protection (each gives 303 `/login`); exactly 5 minutes is valid and 5 minutes and 1 second is not; a second password step replaces the proof; an email lock or an address lock keeps it valid and answers 429; the session id after the code differs from the one presented.

#### IT-011: Tools and contract
- **Then** the three tools answer their shapes; a person who is not an administrator gets `ERR_FORBIDDEN`; a bad email gets `ERR_INVALID_ARGUMENT`; an unknown person gets `ERR_NOT_FOUND`; the golden contract test passes after regeneration, whose diff holds only the three tools.

#### E2E-001: Enroll and sign in
- **Given** a signed in person
- **When** setup with a wrong then the right password, confirm, sign out, the clock moves one step, sign in with password then code
- **Then** the wrong password gives 403, the QR address matches FR-NEW-001, 10 codes are shown once, the other sessions ended at confirmation, the session starts only after the code.

#### E2E-002: Secret once
- **Then** the account page after confirmation, the users screen and every later answer hold neither the secret nor a recovery code.

#### E2E-003: The proof
- **Then** the code page with no proof is 303 `/login`; a proof older than 5 minutes is 303 `/login`; a proof from another browser is 303 `/login`; a used up proof is 303 `/login`.

#### E2E-004: Brute force
- **When** five wrong codes then the right code
- **Then** 401 five times, then 429 with `Retry-After`; a right password for the locked email stays refused.

#### E2E-005: Disable
- **Then** wrong password 403, wrong code 403, both right (code of a later step than the confirming one) turns it off; the required case is set up as in E2E-007; when required it answers 409 before any check of the password or code, nothing is spent and nothing is counted.

#### E2E-006: Admin reset on screen
- **Then** the users screen shows `On`, reset answers `Two factor reset.`, shows `Off`, non administrators get 403, a bad token 403.

#### E2E-007: Required
- **Given** `auth.require_mfa` on at the start of the server (the test builds the server again over the same database)
- **Then** a person without the protection gets 403 `enable two factor first` on `/mcp` and `/api/fs`, a redirect on screens, and can enroll; after enrolling every door opens; a person reset meanwhile lands on the account page after the password; with a password change pending the answer is `change your password first`; a gateway token is unaffected; the settings screen shows the helper text.

#### E2E-008: The whole path
- **Then** the journey of the five scenarios passes in order, including `admin.reset_user_mfa`, `admin.get_require_mfa` and `admin.set_require_mfa`.

#### E2E-009: Nothing secret in logs
- **Then** after setup, sign in, wrong codes, recovery code use, disable and reset, no log line holds a secret, a code, a recovery code or a proof.

#### E2E-010: Anti forgery on every form
- **Then** start, confirm, disable, reset and the code form answer 403 with the CSRF body when the token is missing or foreign.

## 10. Traceability
| Scenario | Requirements | Happy | Failure and security | Edge |
|---|---|---|---|---|
| SC-001 | FR-NEW-001, 002, 003, 012, 013 | UT-001, E2E-001 | E2E-002, IT-005, E2E-010, E2E-009 | IT-001 |
| SC-002 | FR-NEW-004, 005, 006, 011, 012 | E2E-001 | IT-002, IT-003, IT-004, E2E-003, IT-005, IT-010 | UT-002, UT-003, UT-004 |
| SC-003 | FR-NEW-007 | E2E-008 | IT-006, IT-008, E2E-004 | IT-008 |
| SC-004 | FR-NEW-008 | IT-009 | E2E-005, E2E-010 | E2E-005 |
| SC-005 | FR-NEW-009, 010, 014, 015, 016 | IT-007, E2E-006 | E2E-007, IT-011 | E2E-007, IT-007 |

FR-NEW-001 to 016 each appear in at least one row.

## 11. Open questions
None.

## 12. Glossary (MANDATORY)
| Term | Definition | Context |
|---|---|---|
| Code | the 6 digit number an authenticator app shows for a 30 second step | Second factor |
| Step | a 30 second period of time | Second factor |
| Recovery code | a one use code kept by the person in place of a code | Second factor |
| Proof | the short lived record that the password was right, before the code | Sign in |
| Required | the running setting `auth.require_mfa` is on | Settings |

## 13. Implementability gate (MANDATORY)
| Round | F | A | Verdict |
|---|---|---|---|
| 1 | 7 | 14 | NOT-IMPLEMENTABLE (applied) |
| 2 | 3 | 10 | NOT-IMPLEMENTABLE (applied) |
| 3 | 1 | 15 | NOT-IMPLEMENTABLE (applied) |
| 4 | 1 | 6 | NOT-IMPLEMENTABLE (applied; round cap reached, deviation declared in AUTO-095) |

## 14. Evidence appendix (for /sdlc-design and the auditor, not for the product owner)
### 14.1 Current State evidence
| Claim (Section 2) | Evidence |
|---|---|
| Sign in needs only the password | `crates/core/src/accounts/engine.rs:277` (`login`) |
| Lock counters per email and address | `crates/core/src/accounts/lock.rs`, `engine.rs` (`reserve`, `release`, `clear`) |
| Key file protects the store secrets | `crates/core/src/settings/secrets.rs`, `git/oauth/cipher.rs` |
| Exempt paths | `crates/core/src/accounts/layer.rs:42` |
Test command: `cargo test --workspace`

### 14.3 Design inputs
- `totp-rs` 6.0.0 (context7 `/constantoine/totp-rs`), features `otpauth`, `qr`, `gen_secret`.
- `engine.rs::login` reserves the attempt, then on a right password clears the email counter and releases the address one; for a person with the protection on it must release both reservations and clear nothing (FR-NEW-007); the completed code step clears the email key only.
- The `login` outcome gains a variant carrying the proof; the proof is bound to the `fsa_csrf` cookie of the browser.
- The tool contract golden and the tool counts change (declared exceptions).
