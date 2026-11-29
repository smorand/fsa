# Local accounts: setup, login, sessions and users admin: functional specification

> Id: SPEC-0120
> Nature: FEAT
> Depth: L
> Depth evidence: FEAT / depth L: 6 areas (first administrator, login and lock, sessions, password change, users administration with its tools, reach of the session on every door), 24 requirements, 4 new tables, 5 new tools, 1 new dependency. Auto run 4 part 2 of 3 (BL-0184 part 1/2); part 3 (MFA) is BL-0189.
> Status: implemented
> Generated on: 2026-11-29
> Project: existing
> From backlog: BL-0184
> Depends on: SPEC-0119, SPEC-0118
> Security: authentication and session handling are new; no existing vulnerability is fixed; FR-MOD-002 stops git OAuth tokens being kept only in memory when the key is a key file
> CVSS: n/a
> Affected: n/a
> Fixed in: n/a

## 1. Summary
The server has its own accounts. On a server with no administrator, the first visit shows a setup page; a person who holds the one time setup code printed at the start creates the first administrator. After that an administrator creates the other users (there is no self sign up) and each person signs in with an email and a password, gets a session cookie, and signs out. A signed in person lands on a menu page, can change their own password, and an administrator manages users on a screen and with matching tools: create with a one time password, disable, enable, give or take the administrator flag, reset a password. A browser session works on the same doors a bearer token does (`/mcp`, `/api/fs`, the screens). The external identity mode (a gateway sets a verified token) stays and is preferred when its token is present.

## 2. Current State (MANDATORY, every depth)
No account, password, session or login page exists. A person is only the identity string inside a verified token; the browser screens read that token from a cookie named `mcpfs_token` that nothing in the product sets, so a plain browser gets 401 or 403 everywhere. Platform administrators are the emails listed in the configuration file; a first start from an empty database (SPEC-0119) says that the first administrator does not exist and gives no way to create one. The root address `/` answers nothing. Git tokens held for a person are encrypted only when the key text variable is set; a key file (SPEC-0119) does not reach them.

### 2.1 What users can do today
- Call `/mcp`, `/api/fs` and the git routes with a bearer token signed by a key the server trusts; the screens accept the same token in a cookie.
- Be a platform administrator only through the configuration list `auth.admins`.
- Start the program with no configuration and read that setup is pending.

### 2.2 Specs governing this area
SPEC-0119 (first start, key file, setup pending message), SPEC-0118 (page shell, sidebar, assets), SPEC-0114 to 0117 (settings in the database, restart flags), SPEC-0116 (the auth section, trusted token keys). This increment adds identity sources next to the token; it changes none of the token rules.

### 2.3 What is verified today
Tests cover token verification (issuer, expiry, key list), the cookie token on the screens with one time anti forgery tokens, the admin list check, and the start with no configuration. No test covers a password, a session, a login page, a setup page or the users of a server.

## 3. Scope
### 3.1 In scope
- Setup page and setup code; first administrator.
- Login page, logout, session cookie, lock after repeated failures.
- A browser session accepted on `/mcp`, `/api/fs` and the screens; a disabled person refused at once.
- Landing page with the menu; own password change.
- Users screen for administrators; five administrator tools that mirror it.
- Git OAuth tokens encrypted under the resolved key file too.

### 3.2 Out of scope, and why
- Two factor authentication: BL-0189 (part 2 of 2).
- Self sign up, email recovery of a password, login with an outside provider: not asked; an administrator resets a password.
- Personal access tokens for scripts: BL-0185.
- Deleting a user (a user is disabled, never deleted: the identity stays valid in project membership and access lists).
- Several servers sharing sessions and the admin list cache: a second server on the same database keeps its own list of administrators until restart (BL-0015).
- Renaming a user's email.

### 3.3 Constraints imposed by the context
- The login id is the email, compared without letter case, the same identity string projects and access lists already use.
- Passwords are hashed with argon2id, per person salt (owner decision of run 4; bcrypt rejected: 72 byte truncation, not memory hard).
- The product ships no script and no CDN: pages are built on the embedded design assets (SPEC-0118).
- The owner's development server on port 5002 and its data folder must not be touched by any test.

## 4. Actors
- **Visitor**: no session; sees only the setup page (empty server) or the login page.
- **Person**: a local user with a session.
- **Platform administrator**: a person with the administrator flag, or listed in `auth.admins`; manages users.
- **Gateway user**: a caller whose verified token is set by a gateway (unchanged).
- **Operator**: starts the server and reads the setup code.

## 4.5 Bounded contexts
| Context | What it owns | Key concepts |
|---|---|---|
| Accounts | users, passwords, administrator flag, disabled flag | account, one time password, last active administrator |
| Sessions | session cookie, expiry, logout | session, idle limit, absolute limit |
| Sign in guard | failures, locks, setup code | lock, address, setup code |
| Reach | where a session is accepted | door, identity source |

## 5. Usage scenarios
### SC-001: First administrator
**Actor:** operator, then visitor
**Preconditions:** the server has no local administrator and `auth.admins` is empty.
**Flow:**
1. The operator starts the server → the start prints the setup code and the address of the setup page, on the standard output and in the log.
2. The visitor opens `/` → the setup page asks for the setup code, an email, a password and its confirmation.
3. The visitor submits correct values → the administrator exists, the visitor is signed in and lands on the menu page.
**Postconditions:** the setup page now answers not found; the setup code is no longer valid.
**Exceptions:**
- EXC-001a: wrong setup code → refused, nothing created, failures count toward the lock (SC-003).
- EXC-001b: password shorter than 12 characters, equal to the email, or different from its confirmation, or an invalid email → refused with the reason, nothing created.
- EXC-001c: two submissions at the same instant → exactly one administrator exists.
**Interactions:** SC-003.

### SC-002: Sign in and out
**Actor:** person
**Preconditions:** a local user exists and is not disabled.
**Flow:**
1. The person opens a protected screen with no session → they are sent to the login page and, after signing in, come back to that screen.
2. The person gives email and password → a session starts and a cookie is set; they land on the menu page (or on the screen asked for).
3. The person uses the screens, `/mcp` and `/api/fs` with the cookie → they act as themselves.
4. The person signs out → the session is deleted on the server and the cookie is cleared.
**Postconditions:** the old cookie opens nothing after sign out.
**Exceptions:**
- EXC-002a: wrong password or unknown email → the same answer in both cases.
- EXC-002b: a return address that leaves the server (`//evil.example`) → ignored, the person lands on the menu page.
- EXC-002c: the session was idle for 8 hours or is 7 days old → the person is asked to sign in again.
- EXC-002d: the account was disabled meanwhile → every door refuses at once.
**Interactions:** SC-003, SC-005.

### SC-003: Lock after repeated failures
**Actor:** visitor
**Preconditions:** none.
**Flow:**
1. Five wrong attempts in a row for one email, or five from one address, in any mix of existing and unknown emails → the sixth attempt is refused for 15 minutes, even with the right password.
2. After the lock ends and five more failures → the lock lasts 30 minutes, then 60, doubling up to 24 hours.
3. A correct sign in resets the failure count of that email and of that address.
**Postconditions:** an unknown email locks exactly like an existing one.
**Interactions:** SC-001, SC-002.

### SC-004: Change own password
**Actor:** person
**Preconditions:** signed in.
**Flow:**
1. The person opens the account page, gives the current password, a new one and its confirmation → the password changes and every other session of that person ends.
**Postconditions:** the old password no longer works.
**Exceptions:**
- EXC-004a: wrong current password → refused, counts toward the lock of that email.
- EXC-004b: new password too short or equal to the email → refused.
- EXC-004c: the person signed in with a one time password → every door except this page and sign out answers "change your password first" until it changes.

### SC-005: Users administration
**Actor:** platform administrator
**Preconditions:** signed in as an administrator.
**Flow:**
1. The administrator opens the users screen → every user is listed with role, state and creation date.
2. The administrator creates a user by email, with or without the administrator flag → a one time password is shown once.
3. The administrator disables a user, enables them again, gives or takes the administrator flag, or resets a password → the change applies at once; a reset or a disable ends that person's sessions; a reset shows a new one time password once.
**Postconditions:** the same five actions exist as tools for an agent, with the same rules.
**Exceptions:**
- EXC-005a: the last active administrator cannot be disabled or demoted, even by two people at the same instant.
- EXC-005b: a person who is not an administrator gets 403 on the screen and on the tools.
- EXC-005c: an email already used (any letter case) is refused.

### SC-006: Gateway mode stays
**Actor:** gateway user
**Preconditions:** the server trusts a token key.
**Flow:**
1. The caller sends a verified token and a session cookie of another person → the token wins.
2. The caller sends only a token → unchanged behavior, no account is needed or created.

## 6. Functional requirements
### 6.1 New
#### FR-NEW-001 [EARS-S]: Setup offered on an empty server
> WHILE no local administrator exists and `auth.admins` is empty THE accounts context SHALL print a setup code at the start and answer the setup page at `/setup` and at `/` for a visitor with no session.
- **Business rules:** the code is 128 random bits written as 8 groups of 4 hexadecimal digits separated by `-`; it is a new code at every start; the server keeps only a hash of it; it is printed on the standard output and in the log at the start and never again.
- **User visible text:** start line `setup code: <code>`, then `setup page: /setup`; page title `Set up fsa`, fields `Setup code`, `Email`, `Password`, `Confirm password`, button `Create administrator`.
- **Scenario:** SC-001
- **Priority:** Must

#### FR-NEW-002 [EARS-E]: Create the first administrator
> WHEN a visitor submits the setup page with the right code, a valid email, a valid password and its confirmation THE accounts context SHALL create one active administrator, sign the visitor in and send them to `/app/home`.
- **Business rules:** the email is trimmed and lower cased; valid means one `@`, a non empty part on each side, a dot in the right part, at most 254 characters, no white space or control character; the password rules are FR-NEW-013; exactly one administrator exists whatever the number of simultaneous submissions; the others get the same answer as FR-NEW-003. Order of checks, the first failing one is the only one reported: 1 anti forgery token (403 CSRF body, FR-NEW-009); 2 setup closed (404); 3 lock (429, FR-NEW-006); 4 setup code (403, counts as a failure); 5 email (400 `Enter a valid email address.`); 6 password rules (400, the FR-NEW-013 rule text; a password over 256 characters gets the same text); 7 confirmation (400 `The two passwords differ.`). Checks 5 to 7 never count as lock failures.
- **User visible text:** `Enter a valid email address.`, `The two passwords differ.`, the password rule text of FR-NEW-013, `The setup code is not correct.`
- **Scenario:** SC-001
- **Priority:** Must

#### FR-NEW-003 [EARS-W]: Setup closed
> IF a local administrator exists, or `auth.admins` is not empty, THEN THE accounts context SHALL answer 404 `Not found` on `/setup`, on a submission to it, and `/` SHALL behave as for any other server.
- **Business rules:** a submission with a wrong code answers 403 and counts as a failure for the address (FR-NEW-006) and for the setup itself; five failures lock the setup for 15 minutes with the doubling of FR-NEW-006; a refused submission creates nothing.
- **Scenario:** SC-001
- **Priority:** Must

#### FR-NEW-004 [EARS-E]: Sign in
> WHEN a visitor submits the login page with an email and a password THE accounts context SHALL check the password against the stored hash and, if it matches an active user, start a session and redirect to the return address or `/app/home`.
- **Business rules:** order of checks: 1 anti forgery token (403), 2 lock (429), 3 password; an empty email or password is a wrong answer (401) and counts as a failure; the email is compared without letter case; a disabled user cannot sign in and gets the wrong password answer; an unknown email runs the same password check against a fixed hash so both cases cost the same work; the wrong answer is the same page, status 401 and text for an unknown email, a wrong password and a disabled user: `Wrong email or password.`; a person with a one time password is sent to `/app/account` instead.
- **User visible text:** page title `Sign in`, fields `Email`, `Password`, button `Sign in`.
- **Scenario:** SC-002
- **Priority:** Must

#### FR-NEW-005 [EARS-S]: Passwords at rest
> WHILE a password is stored THE accounts context SHALL hold only an argon2id hash with its own random salt, never the password.
- **Business rules:** two users with the same password have different hashes; a password longer than 256 characters is refused before hashing.
- **Scenario:** SC-001, SC-002
- **Priority:** Must

#### FR-NEW-006 [EARS-W]: Lock
> IF five attempts in a row fail for one email, or five in a row fail from one address, THEN THE accounts context SHALL refuse every further attempt on that email, or from that address, for 15 minutes, answering 429 with the text `Too many attempts. Try again later.` and a `Retry-After` header holding the whole seconds left until the lock ends, rounded up.
- **Business rules:** an attempt is a submission of the login page, of the setup page with a wrong code, or of the own password change with a wrong current password; a locked attempt is refused before any password check; an unknown email counts and locks like a known one, with the same answers; the lock doubles at each new lock (15, 30, 60 minutes, up to 24 hours); a successful sign in resets the failures and the doubling for that email and that address; the keys of an attempt are: login, the normalized email and the address; wrong setup code, the address and the single key `setup` (the email typed on the setup page is never a key); wrong current password on the account page, the email of the signed in person and the address; five consecutive failures on one key lock that key; the lock of the key `setup` refuses every setup submission whatever its address with 429 and the same text; a success resets only the keys of its own form (a correct setup clears the `setup` key, a correct sign in or a correct password change resets the email key and the address key); a lock refuses while now is strictly before its end; a lock that ended keeps its doubling until a success and restarts the failure count of that key at 0; a locked attempt changes no counter and does not extend the lock; an attempt is judged against the email lock and the address lock together and `Retry-After` carries the longer remaining time. The address is the peer address of the connection; when the peer is the loopback address and a `X-Forwarded-For` header is present whose last entry is an IP address, that entry.
- **Scenario:** SC-003
- **Priority:** Must

#### FR-NEW-007 [EARS-E]: Session
> WHEN a sign in succeeds THE accounts context SHALL create a session with a new random identifier of 32 random bytes, written as 43 characters of unpadded URL safe base64, and set it in the cookie `fsa_session`.
- **Business rules:** the server stores only a hash of the identifier; a session presented at sign in is deleted and never reused; a session is refused when now minus its last use is at least 8 hours or now minus its creation is at least 7 days; expired sessions are refused and removed; the cookie is `HttpOnly`, `SameSite=Lax`, `Path=/`, with a maximum age of 7 days, and `Secure` exactly when `server.public_base_url` starts with `https://`.
- **Scenario:** SC-002
- **Priority:** Must

#### FR-NEW-008 [EARS-E]: Sign out
> WHEN a person submits the sign out form THE accounts context SHALL delete the session on the server, clear the cookie and redirect to `/login`.
- **Business rules:** signing out twice is not an error; the form carries an anti forgery token; a POST `/logout` whose cookie holds no live session, or no cookie, is not judged by the anti forgery rule: it answers 303 `/login` with the cookie cleared and changes nothing; with a live session the one time token is required (403 CSRF body otherwise).
- **Scenario:** SC-002
- **Priority:** Must

#### FR-NEW-009 [EARS-U]: Anti forgery on every form
> THE accounts context SHALL refuse a submission of any form of this feature without a valid anti forgery token with `403` and `{"error":"ERR_FORBIDDEN","detail":"missing or invalid csrf_token"}`.
- **Business rules:** the forms of a signed in person use the one time token bound to that person that the other screens already use; the login and setup forms, which have no person yet, carry a token derived from a random cookie `fsa_csrf` (`HttpOnly`, `SameSite=Strict`) set when the form is shown; a token from another browser is refused; the login and setup tokens stay valid for as long as that cookie does (they are not one time), while the tokens of signed in forms are one time; a refused submission changes nothing.
- **Scenario:** SC-001, SC-002, SC-004, SC-005
- **Priority:** Must

#### FR-NEW-010 [EARS-W]: No open redirect
> IF the return address given to the login page is not a path of this server THEN THE accounts context SHALL ignore it and redirect to `/app/home`.
- **Business rules:** a path of this server starts with one `/` followed by a character that is neither `/` nor `\`, contains no control character and no `://`; `/app/tokens?x=1` is kept.
- **Scenario:** SC-002
- **Priority:** Must

#### FR-NEW-011 [EARS-S]: A session reaches every door
> WHILE a request carries a valid session cookie and no verified token THE accounts context SHALL treat it as that person on `/mcp`, `/api/fs` and every screen.
- **Business rules:** a verified token (gateway mode) is tried first and wins when present, whatever the cookie says; a token header that is present but fails verification is refused exactly as before and the cookie is not consulted (the cookie is read only when no token header is present); a person disabled after the session started is refused at the next request on every door with the answer of a missing identity; a POST, PUT, PATCH or DELETE that carries a session cookie and an `Origin` header whose host differs from the host of `server.public_base_url` (from the `Host` header when that setting is empty), or `Origin: null`, is refused as if the cookie were absent; the comparison is on the authority (host and port) of `Origin`, compared without letter case, against the authority of `server.public_base_url` (of the `Host` header when that setting is empty), the scheme is not compared and a default port equals an omitted one; a request with no `Origin` header is not judged by this rule; the session cookie is not read on the git routes (`/git/{mount_id}/`), which keep token identity only; the screens keep applying their own anti forgery token to a session.
- **Scenario:** SC-002, SC-006
- **Priority:** Must

#### FR-NEW-012 [EARS-E]: Landing page
> WHEN a signed in person opens `/app/home` THE accounts context SHALL show the menu page: the person's email, a link to each screen the person may open, a link to the account page, and a sign out button.
- **Business rules:** `/` redirects a signed in person to `/app/home` and a visitor to `/login`; the page uses the shared page shell; an administrator also sees `Users`.
- **User visible text:** title `Home`; the sign out button `Sign out`; the link `Account`; the page lists every sidebar screen the person may open, with the titles of the shell (a person who is not an administrator sees `Git tokens`, `Trash`, `Deleted projects`, and `File metadata` when member of a project; an administrator also sees `Users`, `Models`, `Converters`, `Settings`).
- **Scenario:** SC-002
- **Priority:** Must

#### FR-NEW-013 [EARS-E]: Change own password
> WHEN a signed in person submits the account page with the current password, a new password and its confirmation THE accounts context SHALL replace the password and end every other session of that person.
- **Business rules:** the new password has at least 12 and at most 256 characters and is not equal to the email without letter case; a wrong current password is refused with 403 and counts toward the lock of FR-NEW-006; order of checks, the first failing one is the only one reported: 1 anti forgery token, 2 lock (429), 3 current password (403, counts as a failure), 4 new password rules (400, rule text, also above 256 characters), 5 confirmation (400 `The two passwords differ.`), validation failures never count as lock failures; a person with a one time password may use only `/app/account` (with its form) and sign out until it changes; every other request whose path starts with `/app/` answers 303 to `/app/account`, every other path answers 403 `ERR_FORBIDDEN` with detail `change your password first`; the person's current session stays; a one time password stops being pending at success; a GET or POST of `/app/account` by an identity with no local account (a gateway token, or `auth.admins` only) answers 403 `ERR_FORBIDDEN`, detail `no local account`.
- **User visible text:** `The password must have at least 12 characters and differ from the email.`, `The current password is not correct.`, `Your password was changed. Other sessions were closed.`; account page title `Account`, fields `Current password`, `New password`, `Confirm new password`, button `Change password`; exempt from the lock-out of a one time password: `/app/account` and its form, sign out, `/login`, `/health` and the design assets under `/app/assets`.
- **Scenario:** SC-004
- **Priority:** Must

#### FR-NEW-014 [EARS-E]: Users screen
> WHEN an administrator opens `/app/users` THE accounts context SHALL list every user with email, role (`Administrator` or `User`), state (`Active` or `Disabled`), whether a password change is pending, and the creation date, and offer the five actions. Rows are ordered by email ascending.
- **User visible text:** title `Users`; columns `Email`, `Role`, `State`, `Password change pending` (`Yes` or `No`), `Created` (`YYYY-MM-DD`, UTC); create form field `Email`, checkbox `Administrator`, button `Create user`; row buttons `Disable`, `Enable`, `Make administrator`, `Remove administrator`, `Reset password`.
- **Business rules:** order for every POST under `/app/users` and for the tools, the first failing check is the only one reported: 1 anti forgery token (403 CSRF body, screens only); 2 the caller is a platform administrator (403 with the text below); 3 the email is valid after normalization (400 `Enter a valid email address.`, also on disable, enable, make admin, remove admin and reset); 4 the user exists (404 `No such user.`) or, for create, does not exist (409 `A user with this email already exists.`); 5 last active administrator (409); no refusal changes anything; a person who is not an administrator gets 403 with the text `only a platform administrator can manage users` (the JSON error body of the other screens, `detail` equal to that text, and the page shell with that text for a browser); no hash and no password is ever shown.
- **Scenario:** SC-005
- **Priority:** Must

#### FR-NEW-015 [EARS-E]: Create a user
> WHEN an administrator submits a new email and an optional administrator flag THE accounts context SHALL create an active user with a random one time password, and show that password once.
- **Business rules:** the one time password is 20 characters from an alphabet of 56 letters and digits without look alike characters; the alphabet is the 62 ASCII letters and digits minus `0 O o 1 l I`; it is shown only in the answer to the creation, with `Cache-Control: no-store`; the user must change it at the first sign in (FR-NEW-013); an email that exists, in any letter case, is refused with 409 `A user with this email already exists.`; an invalid email gets `Enter a valid email address.`
- **User visible text:** `User created. One time password (shown once): <password>`
- **Scenario:** SC-005
- **Priority:** Must

#### FR-NEW-016 [EARS-E]: Disable and enable
> WHEN an administrator disables a user THE accounts context SHALL end every session of that user and refuse every door to them at once; WHEN an administrator enables a user THE accounts context SHALL let them sign in again.
- **Business rules:** disabling an already disabled user, or enabling an enabled one, succeeds and changes nothing; an unknown email answers 404 `No such user.`
- **Scenario:** SC-005
- **Priority:** Must

#### FR-NEW-017 [EARS-E]: Administrator flag and the last administrator
> WHEN an administrator gives or takes the administrator flag of a user THE accounts context SHALL apply it at once to the screens and the tools; IF the change would leave no active administrator THEN THE accounts context SHALL refuse it.
- **Business rules:** the refusal applies only when the target is currently an active local administrator and the change (disable, or removing the flag) would leave zero active local administrators, any other change is applied (including disabling a plain user when no local administrator exists); the check counts active local administrators; two simultaneous changes that would each leave one but together leave none end with at least one active administrator and one refusal; the person listed in `auth.admins` does not count as a local administrator; a user who is disabled is not active.
- **User visible text:** `The last active administrator cannot be disabled or demoted.` (409)
- **Scenario:** SC-005
- **Priority:** Must

#### FR-NEW-018 [EARS-E]: Reset a password
> WHEN an administrator resets the password of a user THE accounts context SHALL set a new random one time password, end every session of that user and require a change at the next sign in, showing the password once.
- **Business rules:** same alphabet, same single display as FR-NEW-015; the lock counters of that email are cleared; a disabled user stays disabled; an administrator may reset their own password, which ends their own sessions including the current one; an unknown email answers 404 `No such user.`
- **User visible text:** `Password reset. One time password (shown once): <password>`
- **Scenario:** SC-005
- **Priority:** Must

#### FR-NEW-019 [EARS-E]: Users tools
> WHEN an administrator calls `admin.create_user`, `admin.list_users`, `admin.set_user_disabled`, `admin.set_user_admin` or `admin.reset_user_password` THE accounts context SHALL do exactly what the matching screen action does, with the same rules and texts.
- **Business rules:** arguments: `admin.create_user {email, is_admin?: boolean, default false}`, `admin.list_users {}`, `admin.set_user_disabled {email, disabled: boolean}`, `admin.set_user_admin {email, is_admin: boolean}`, `admin.reset_user_password {email}`; results: `create_user` and `reset_user_password` return `{email, one_time_password}`, `list_users` returns `{users: [{email, role, state, must_change_password, created_at}]}` ordered by email ascending, the two setters return `{email, is_admin, disabled}`; `email` is normalized as in FR-NEW-002; errors reuse the existing codes (no new code): `ERR_FORBIDDEN` for a person who is not an administrator, `ERR_INVALID_ARGUMENT` for an invalid email, `ERR_NO_CLOBBER` (409) for an existing email and for the last administrator, `ERR_NOT_FOUND` for an unknown email, each with the text of the screen; the one time password is part of the answer of `admin.create_user` and `admin.reset_user_password` and of nothing else; `created_at` is an RFC 3339 UTC timestamp with second precision such as `2026-11-29T10:00:00Z`; the tools appear in the tool contract.
- **Scenario:** SC-005
- **Priority:** Must

#### FR-NEW-020 [EARS-S]: Local administrators are platform administrators
> WHILE a local user is an active administrator THE accounts context SHALL grant that person the platform administrator rights that `auth.admins` grants, on every door.
- **Business rules:** the right ends at once when the user is disabled or demoted; a person listed in `auth.admins` keeps it whatever the accounts say.
- **Scenario:** SC-005, SC-006
- **Priority:** Must

#### FR-NEW-021 [EARS-S]: Nothing secret in the logs
> WHILE the server runs THE accounts context SHALL write to the log no password, no email, no session identifier and no hash, and no setup code after the start line.
- **Business rules:** a log line about a sign in, a lock, a password change or a user change names the user by an opaque id; the setup code appears only in the start line.
- **Scenario:** SC-001, SC-002, SC-005
- **Priority:** Must

#### FR-NEW-022 [EARS-S]: Accounts survive a restart on both stores
> WHILE the administration database is SQLite or PostgreSQL THE accounts context SHALL keep users, sessions and lock counters in it, so a restart keeps users and unexpired sessions, and `fsa migrate` copies them.
- **Scenario:** SC-002
- **Priority:** Must

#### FR-NEW-023 [EARS-E]: One time setup code for a running server
> WHEN the setup page is submitted with the right code and the creation succeeds THE accounts context SHALL discard the code so it opens nothing again.
- **Scenario:** SC-001
- **Priority:** Must

#### FR-NEW-024 [EARS-U]: Responses of the sign in pages are not cached
> THE accounts context SHALL send `Cache-Control: no-store` on the setup, login, account and users pages and on every answer that shows a one time password.
- **Scenario:** SC-001, SC-005
- **Priority:** Must

### 6.2 Modified
#### FR-MOD-001: The root address and the identity order
> The address `/` answers (FR-NEW-001, FR-NEW-012) instead of nothing; the identity order on every door becomes verified token, then local session, then the `mcpfs_token` cookie. A request that carries no `fsa_session` cookie, or one that is unknown, expired or of a disabled user (the answer sets no cookie, the stale cookie is left in place), behaves exactly as before, with one addition: a request to a screen (a path starting `/app/`) that resolves no identity and whose `Accept` header names `text/html` answers `303` to `/login?next=<the path and query, percent encoded>` (to `/login` for a POST); without that `Accept` the answer is the same JSON 401 or 403 as before. `/mcp`, `/api/fs` and `/git/` with no identity answer exactly as before; on a server where setup is open a screen still redirects to `/login`, never to `/setup`.
#### FR-MOD-002: Git OAuth tokens use the resolved key
> The git OAuth token store is encrypted under the key the start resolved (key file or key text variable), not only under the key text variable (decided by S-26; SPEC-0119 concern AUTO-086).
- **Business rules:** with a key file and no key text variable the tokens are persisted encrypted; with neither they stay in memory as before.
#### FR-MOD-003: Sidebar and brand
> The sidebar gains `Home` and, for administrators, `Users`; the brand link points to `/app/home`; every page shows a sign out button when the identity comes from a local session (not for a gateway token identity).

### 6.3 Removed
None.

## 7. Non functional requirements (user observable)
### 7.2 Security and access
- Passwords: argon2id with a per person salt; compared in constant time; an unknown email does the same work as a known one.
- Session identifiers and the setup code are random and at least 128 bits; the server keeps only hashes.
- The cookie is `HttpOnly`, `SameSite=Lax`, and `Secure` on an https server; a new session is created at every sign in.
- Every form has an anti forgery token; a return address cannot leave the server.
- The setup page opens only with a code that was printed at the start.
- A disabled person is refused at the next request on every door.
- The answers to a wrong password, an unknown email and a disabled user are identical.
### 7.5 Reliability
- A refused action changes nothing.
- Two simultaneous setups create one administrator; two simultaneous demotions leave one.
### 7.6 Operability
- The start prints the setup code only while setup is open.

## 8. Edge cases
| Category | Case | Expected behavior | Test |
|---|---|---|---|
| Empty states | empty server, no user | setup page offered | E2E-001 |
| Boundary | password of 11, 12 and 257 characters, email of 255 characters | 11 and 257 refused, 12 kept; email refused | UT-002 |
| Concurrent | 8 simultaneous setups; two administrators demoting each other | one administrator; one remains | IT-003, IT-004, IT-005 |
| Access | non administrator on users screen and tools | 403 | E2E-010, IT-009 |
| Data variations | email with capitals and spaces, duplicate in another case | one user, caseless | IT-001, UT-006 |
| Partial operations | refused change | nothing changed | E2E-010 |
| Dependency failures | not applicable: one local database, covered by the start of SPEC-0119 | | |
| Ordering | token and cookie of another person together | token wins | E2E-008 |
| Idempotency | sign out twice, disable twice | same result | E2E-007, E2E-010 |
| Time | idle 8 hours, absolute 7 days, lock 15 minutes then 30 | expiries as stated | UT-003, UT-004, IT-007, E2E-011, E2E-012 |
| Navigation, slow connectivity, exhaustion | not applicable: plain pages with no script need | | |

## 9. Acceptance tests (the contract)
### 9.1 Summary
Categories: UT unit, IT integration (engine on a real store), E2E whole path (HTTP, real server or real binary).
| Test | Action | Category | Scenario | Requirements | Priority |
|---|---|---|---|---|---|
| UT-001 | New | happy | SC-001 | FR-NEW-005 | Critical |
| UT-002 | New | failure | SC-001 | FR-NEW-002, 013 | High |
| UT-003 | New | edge | SC-003 | FR-NEW-006 | Critical |
| UT-004 | New | edge | SC-002 | FR-NEW-007 | Critical |
| UT-005 | New | security | SC-002 | FR-NEW-010 | Critical |
| UT-006 | New | edge | SC-005 | FR-NEW-002, 015 | High |
| IT-001 | New | happy | SC-005 | FR-NEW-015, 022 | High |
| IT-002 | New | happy | SC-005 | FR-NEW-022 | High |
| IT-003 | New | security | SC-001 | FR-NEW-002, 003 | Critical |
| IT-004 | New | security | SC-005 | FR-NEW-017 | Critical |
| IT-005 | New | security | SC-005 | FR-NEW-017, 022 | Critical |
| IT-006 | New | security | SC-003 | FR-NEW-004, 006 | Critical |
| IT-007 | New | security | SC-002 | FR-NEW-007, 011, 016 | Critical |
| IT-008 | New | security | SC-001 | FR-NEW-001, 003, 021, 023 | Critical |
| IT-009 | New | happy | SC-005 | FR-NEW-019, 020 | High |
| IT-010 | New | security | SC-004 | FR-MOD-002 | High |
| IT-011 | New | happy | SC-005 | FR-NEW-022 | High |
| IT-012 | New | failure | SC-005 | FR-NEW-014, 016, 017, 018, 019 | High |
| IT-013 | New | failure | SC-004 | FR-MOD-002 | High |
| E2E-001 | New | happy | SC-001 | FR-NEW-001, 002, 009, 024 | Critical |
| E2E-002 | New | failure | SC-001 | FR-NEW-002, 003, 023 | Critical |
| E2E-003 | New | security | SC-002 | FR-NEW-004, 005 | Critical |
| E2E-004 | New | happy | SC-002 | FR-NEW-007, 012, FR-MOD-003 | Critical |
| E2E-005 | New | security | SC-002 | FR-NEW-010 | Critical |
| E2E-006 | New | security | SC-002 | FR-NEW-009 | Critical |
| E2E-007 | New | happy | SC-002 | FR-NEW-008 | Critical |
| E2E-008 | New | happy | SC-002, SC-006 | FR-NEW-011, FR-MOD-001 | Critical |
| E2E-009 | New | happy | SC-004, SC-005 | FR-NEW-013, 015 | Critical |
| E2E-010 | New | failure | SC-005 | FR-NEW-014, 016, 017, 018 | Critical |
| E2E-011 | New | security | SC-003 | FR-NEW-006 | Critical |
| E2E-012 | New | edge | SC-002 | FR-NEW-007 | High |
| E2E-013 | New | security | SC-002 | FR-NEW-021 | Critical |
| E2E-014 | New | happy | SC-001, SC-002 | FR-NEW-001, 004, 011, 022 | Critical |
| E2E-015 | New | happy | SC-002 | FR-NEW-012, FR-MOD-001, FR-MOD-003 | Critical |
| E2E-016 | New | failure | SC-004 | FR-NEW-006, 013 | Critical |
| E2E-017 | New | edge | SC-004 | FR-NEW-013 | High |
| E2E-018 | New | security | SC-006 | FR-NEW-011, 020, FR-MOD-001 | Critical |
| E2E-019 | New | edge | SC-005 | FR-NEW-016, 018 | High |

Coverage: happy 12 (UT-001, IT-001, IT-002, IT-009, IT-011, E2E-001, 004, 007, 008, 009, 014, 015), failure 6 (UT-002, IT-012, IT-013, E2E-002, E2E-010, E2E-016), security 14 (UT-005, IT-003 to 008, IT-010, E2E-003, 005, 006, 011, 013, 018), edge 6 (UT-003, UT-004, UT-006, E2E-012, E2E-017, E2E-019). 38 tests: 6 unit, 13 integration, 19 end to end (the approved counts 6/10/14 plus the migrate test, two failure tests and four end to end tests the gate asked for; the cache header, route and the promotion checks are folded into E2E-001, E2E-009, E2E-015 and IT-009). Failure plus security 20 against happy 12. The categories named in section 9.2 (journey, requirement) are the type of the test, not a coverage class. Declared: FR-NEW-008 (E2E-004, 006, 007), FR-NEW-010 (UT-005, E2E-004, 005), FR-NEW-014 (E2E-009, 010, 015, IT-012), FR-NEW-018 (E2E-009, 010, 019, IT-012) are walked by those journeys; FR-NEW-023 and 024 have two tests of their own; FR-NEW-023 is also walked by IT-008, FR-NEW-024 by E2E-001, 009 and 015, the others by the journeys named in section 10.

### 9.2 New tests
#### UT-001: Hash and verify
- **Category:** requirement; **Scenario:** SC-001; **Requirements:** FR-NEW-005; **Priority:** Critical
- **Given** the password `correct horse battery` hashed twice
- **When** both hashes are read
- **Then** each starts with `$argon2id$`, the two differ, each verifies the password and rejects `correct horse batterz`; a password of 257 characters is refused before hashing.

#### UT-002: Password and email rules
- **Category:** failure; **Scenario:** SC-001; **Requirements:** FR-NEW-002, FR-NEW-013; **Priority:** High
- **Given** the email `Ann@Example.com`
- **When** the rules judge `elevenchars` (11), `twelvecharsx` (12), `ANN@EXAMPLE.COM` (equal to the email), a 256 character text and a 257 character text; and the email rules judge `a@b.co`, `a@b`, `a b@c.de`, `@c.de`, `a@@c.de`, and a 255 character email
- **Then** only the 12 character text and the 256 character text pass; only `a@b.co` passes; the refusal text is the one of FR-NEW-013 for passwords and `Enter a valid email address.` for emails.

#### UT-003: Lock arithmetic
- **Category:** edge; **Scenario:** SC-003; **Requirements:** FR-NEW-006; **Priority:** Critical
- **Given** a fresh failure record and a clock the test moves
- **When** four, then five failures are recorded; then 15 minutes pass and five more failures are recorded; then a success
- **Then** after four failures there is no lock; after the fifth the lock ends 15 minutes later; after the next five it lasts 30 minutes; the doubling stops at 24 hours after enough locks; a success clears failures and doubling; a lock that ended and was followed by a success lasts 15 minutes again at the next lock.

#### UT-004: Session lifetime
- **Category:** edge; **Scenario:** SC-002; **Requirements:** FR-NEW-007; **Priority:** Critical
- **Given** a session created at time T and last used at T plus 7 hours 59 minutes
- **When** the validity is judged at T plus 8h58, at T plus 16h (idle 8h01), and for a session used every hour at T plus 7 days
- **Then** valid, refused (idle), refused (absolute); two identifiers differ, each is 43 characters of unpadded base64 text of 32 random bytes, and the stored hash is 64 hexadecimal digits that differ from the identifier.

#### UT-005: Return address
- **Category:** security; **Scenario:** SC-002; **Requirements:** FR-NEW-010; **Priority:** Critical
- **When** the check judges `/app/tokens?x=1`, `//evil.example`, `/\evil.example`, `https://evil.example`, `javascript:alert(1)`, `/a/../b`, the bytes `/x` CR LF `Set-Cookie: a=b`, ``, `app/tokens`, `/http://evil`
- **Then** only `/app/tokens?x=1` and `/a/../b` are kept; the others give `/app/home`.

#### UT-006: Email normalization and constant time compare
- **Category:** edge; **Scenario:** SC-005; **Requirements:** FR-NEW-002, FR-NEW-015; **Priority:** High
- **When** ` Ann@Example.COM ` is normalized and two equal and two different 32 byte hashes are compared by the constant time helper
- **Then** the email becomes `ann@example.com`; equal hashes compare true and different false, also when they differ only in the last byte.

#### IT-001: Users on SQLite
- **Category:** requirement; **Scenario:** SC-005; **Requirements:** FR-NEW-015, FR-NEW-022; **Priority:** High
- **Given** an administration database on SQLite
- **When** a user `ann@example.com` is created, then `ANN@example.com` is attempted, then the database is closed and reopened
- **Then** the second creation is refused as existing, the reopened database holds one user with the same hash and flags, and a session created before the reopen is still valid.

#### IT-002: Users on PostgreSQL
- **Category:** requirement; **Scenario:** SC-005; **Requirements:** FR-NEW-022; **Priority:** High
- **Given** the PostgreSQL test database named by `MCPFS_TEST_PG_DSN` (skipped with a printed note when unset), real time
- **When** the steps of IT-001 run
- **Then** the same results.

#### IT-003: Concurrent setup
- **Category:** security; **Scenario:** SC-001; **Requirements:** FR-NEW-002, FR-NEW-003; **Priority:** Critical
- **Given** an empty server with its setup code
- **When** eight setups with different emails and the right code run at the same instant
- **Then** exactly one succeeds, seven are refused as closed, exactly one administrator exists, and a later setup answers closed.

#### IT-004: Last administrator on SQLite
- **Category:** security; **Scenario:** SC-005; **Requirements:** FR-NEW-017; **Priority:** Critical
- **Given** one active administrator `a@x.io` and one active user
- **When** `a@x.io` is disabled, demoted, then a second administrator is added and the two demote each other at the same instant from two tasks
- **Then** the first two are refused with the last administrator text; of the simultaneous pair one succeeds and one is refused; one active administrator remains.

#### IT-005: Last administrator on PostgreSQL
- **Category:** security; **Scenario:** SC-005; **Requirements:** FR-NEW-017, FR-NEW-022; **Priority:** Critical
- **Given** PostgreSQL as in IT-002 and two active administrators
- **When** both are demoted at the same instant, repeated 20 times with fresh pairs
- **Then** each round ends with exactly one active administrator.

#### IT-006: Lock engine
- **Category:** security; **Scenario:** SC-003; **Requirements:** FR-NEW-004, FR-NEW-006; **Priority:** Critical
- **Given** two active users `u1@x.io` and `u2@x.io`, a clock the test moves, and three distinct peer addresses A1, A2, A3
- **When** five wrong passwords for `u1@x.io` come from A1, then the right one from A1; five wrong passwords for `nobody@x.io` come from A2, then the right one from A2; five wrong passwords for five different emails come from A3, then the right one for `u2@x.io` from A3
- **Then** the sixth try is refused as locked in each case, with the right password too, and with the same text for the unknown email as for the known one; in the third run the address lock refuses although `u2@x.io` has no failure; the lock ends 15 minutes later; the password check seam (Section 14.3) counted one check for each attempt that was not locked, including those for the unknown email.

#### IT-007: Session lifecycle
- **Category:** security; **Scenario:** SC-002; **Requirements:** FR-NEW-007, FR-NEW-011, FR-NEW-016; **Priority:** Critical
- **Given** a user with two sessions and a clock the test moves
- **When** a third sign in presents the first session's identifier, then the user is disabled, enabled, signs in (session S4) and signs in again (session S5), changes the password from S4, and S4 signs out
- **Then** the third session has a different identifier and the presented one is deleted; the stored value is a hash of the identifier; the disable ends all sessions; after the password change only S4 remains (S5 is gone); after sign out the row of S4 is gone.

#### IT-008: Setup code custody
- **Category:** security; **Scenario:** SC-001; **Requirements:** FR-NEW-001, FR-NEW-003, FR-NEW-021, FR-NEW-023; **Priority:** Critical
- **Given** a server started on an empty database, its output and log captured
- **When** the start prints, a setup with a wrong code is submitted five times from one address, then a sixth with the right code, then 16 minutes pass and the right code is submitted
- **Then** the code appears once in the output and once in the log and not in the database or any later line; the sixth submission is locked; after 16 minutes the right code works once; the same code is then useless; a restart prints a different code.

#### IT-009: Tools mirror the screen
- **Category:** requirement; **Scenario:** SC-005; **Requirements:** FR-NEW-019, FR-NEW-020; **Priority:** High
- **Given** a local administrator and a local user
- **When** the administrator calls the five tools, and the user calls `admin.list_users`
- **Then** create returns the user and a one time password of 20 characters, list shows both users with no hash, disable and enable and set admin and reset work with the codes of FR-NEW-019, the user gets `ERR_FORBIDDEN`, a freshly promoted user is a platform administrator for another admin tool at once and loses it at once when demoted; a person listed in `auth.admins` who is also a disabled local user keeps the administrator rights and `auth.admins` is never changed by any of it; the frozen tool contract lists the five tools.

#### IT-010: Git tokens under the key file
- **Category:** security; **Scenario:** SC-004; **Requirements:** FR-MOD-002; **Priority:** High
- **Given** a server state started with a key file and no key text variable
- **When** a git token is saved for a person and the state is rebuilt with the same key file
- **Then** the token is read back from the encrypted store, the stored bytes are not the token, and with no key at all the token store stays in memory only.

#### IT-011: The migrate verb copies accounts
- **Category:** requirement; **Scenario:** SC-005; **Requirements:** FR-NEW-022; **Priority:** High
- **Given** a SQLite administration database holding one user and one session
- **When** `fsa migrate` copies it to another SQLite file
- **Then** the destination holds the same user and session rows, and the report lists exactly `local_user`, `local_session`, `login_failure` and `account_lock` with their row counts (1, 1, 0, 1 at least when setup was done through the engine).

#### IT-012: Tool errors
- **Category:** failure; **Scenario:** SC-005; **Requirements:** FR-NEW-014, 016, 017, 018, 019; **Priority:** High
- **Given** administrator `a@x.io` and active user `u@x.io`
- **When** `admin.create_user {email:"a b"}`, `admin.create_user {email:"U@X.IO"}`, `admin.set_user_disabled {email:"zz@x.io", disabled:true}`, `admin.set_user_admin {email:"a@x.io", is_admin:false}`, `admin.reset_user_password {email:"zz@x.io"}` are called by `a@x.io`, and `admin.create_user` by `u@x.io` with an invalid email
- **Then** `ERR_INVALID_ARGUMENT` `Enter a valid email address.`, `ERR_NO_CLOBBER` `A user with this email already exists.`, `ERR_NOT_FOUND` `No such user.`, `ERR_NO_CLOBBER` `The last active administrator cannot be disabled or demoted.`, `ERR_NOT_FOUND` `No such user.`, and `ERR_FORBIDDEN` for `u@x.io` (check 2 before check 3); no row changed.

#### IT-013: Git tokens with another key
- **Category:** failure; **Scenario:** SC-004; **Requirements:** FR-MOD-002; **Priority:** High
- **Given** a git token store persisted under key file A with one token
- **When** the store is opened again with key file B
- **Then** the stored token is not returned, the failure is the existing decrypt error, and nothing stored is overwritten.

#### E2E-001: Setup page and first administrator
- **Category:** journey; **Scenario:** SC-001; **Requirements:** FR-NEW-001, 002, 009, 024; **Priority:** Critical
- **Given** an empty server with `auth.admins` empty, its setup code known
- **When** a visitor opens `/`, reads the page, and submits the form with the right code, `Boss@Example.com`, a 14 character password twice and the token of the page
- **Then** the page has the title `Set up fsa`, the four fields, `Cache-Control: no-store` and a hidden token; the submission answers 303 to `/app/home` with a `fsa_session` cookie; `/app/home` shows `boss@example.com`; the users screen lists one `Administrator`.

#### E2E-002: Setup refusals and closure
- **Category:** failure; **Scenario:** SC-001; **Requirements:** FR-NEW-002, 003, 023; **Priority:** Critical
- **Given** the empty server
- **When** the form is submitted with a wrong code, then with a short password, a different confirmation, an invalid email, then correctly; then `/setup` is requested by GET and by POST (the POST carries the token and the `fsa_csrf` cookie obtained from the page before the closure), and `/` with no session
- **Then** the answers are 403 `The setup code is not correct.`, then 400 with each reason, nothing is created until the last submission; afterwards `/setup` answers 404 `Not found` for GET and POST and `/` redirects to `/login`.

#### E2E-003: Same answer for every wrong sign in
- **Category:** security; **Scenario:** SC-002; **Requirements:** FR-NEW-004, 005; **Priority:** Critical
- **Given** an active user, a disabled user and an unknown email
- **When** five submissions are made in this order: unknown email with a wrong password; disabled user with the right password; disabled user with a wrong password; active user with a wrong password; active user with the right password
- **Then** the first four answer 401 with the same body text `Wrong email or password.` and no `Set-Cookie`; the fifth signs in; the password check seam (Section 14.3) counted one check for each of the five.

#### E2E-004: Sign in, cookie and landing page
- **Category:** journey; **Scenario:** SC-002; **Requirements:** FR-NEW-007, 012, FR-MOD-003; **Priority:** Critical
- **Given** an active user and a server whose base address is `http://localhost`, then one whose base address is `https://fsa.example`
- **When** the user signs in on each
- **Then** the cookie has `HttpOnly`, `SameSite=Lax`, `Path=/`, `Max-Age=604800`; `Secure` only on the second server; the identifier is 43 characters; the landing page shows the email, `Home` and the sign out button and a link per screen the user may open; the administrator sees `Users`, the user does not.

#### E2E-005: No open redirect
- **Category:** security; **Scenario:** SC-002; **Requirements:** FR-NEW-010; **Priority:** Critical
- **Given** an active user
- **When** `/app/trash` with no session is requested, the user signs in through the page it redirected to, and then signs in with `next` set to `//evil.example`, `https://evil.example` and `/app/tokens`
- **Then** the first request redirects to `/login?next=%2Fapp%2Ftrash`; the sign in lands on `/app/trash`; the evil values land on `/app/home`; `/app/tokens` lands there.

#### E2E-006: Anti forgery everywhere
- **Category:** security; **Scenario:** SC-002; **Requirements:** FR-NEW-009; **Priority:** Critical
- **Given** server A (empty, setup open, code known) and server B (an administrator signed in, a visitor, an active user)
- **When** on A the setup form is submitted with no token, with a wrong token, with a token derived from another browser's `fsa_csrf` cookie, and a valid token twice with a WRONG setup code; on B the login form is submitted with no token, a wrong token, another browser's token, and a valid token twice with a wrong password; on B each signed in form (sign out, account password, create, disable, make admin, reset) is submitted with no token, a wrong token, a token issued to another person, and a valid token twice
- **Then** the three bad setup and login cases answer 403 with the CSRF body and change nothing; the valid setup token twice answers 403 `The setup code is not correct.` both times (not a CSRF refusal); the valid login token twice answers 401 `Wrong email or password.` both times; each signed in form answers 403 with the CSRF body for every bad case and for the second use of a valid token, and succeeds on the first use; the exception is sign out, whose second use of a valid token answers 303 `/login` because the session is already gone.

#### E2E-007: Sign out
- **Category:** journey; **Scenario:** SC-002; **Requirements:** FR-NEW-008; **Priority:** Critical
- **Given** a signed in person with the cookie value C
- **When** the person signs out, then C is sent to `/app/home`, `/mcp` and `/api/fs`, then signs out again with C
- **Then** sign out answers 303 to `/login` and clears the cookie; the session row is gone; the three doors refuse C; the second sign out is not an error.

#### E2E-008: One session, every door; token wins
- **Category:** journey; **Scenario:** SC-002, SC-006; **Requirements:** FR-NEW-011, FR-MOD-001; **Priority:** Critical
- **Given** a user `ann@x.io` signed in, a gateway token of `bob@x.io` the server trusts, and a request with no cookie and a token
- **When** the cookie is sent to a screen, to `/mcp` (initialize and a tool call) and to `/api/fs`; then the cookie and the token of bob together; then the token alone; then a POST with the cookie and `Origin: https://evil.example`
- **Then** every door treats the cookie as `ann@x.io`; with both, bob is the person; the token alone behaves as before this feature; the cross origin POST to `/app/users/disable` with `Accept: text/html` answers 303 `/login`, with `Accept: application/json` the same JSON 401 or 403 as a request with no cookie; a POST to `/mcp` with that `Origin` and the cookie answers the same status and body as a POST with no cookie at all.

#### E2E-009: Own password and the one time password
- **Category:** journey; **Scenario:** SC-004, SC-005; **Requirements:** FR-NEW-013, 015; **Priority:** Critical
- **Given** an administrator who creates `new@x.io`, who then signs in twice with the one time password, holding sessions S1 and S2
- **When** from S1 `new@x.io` opens `/app/tokens`, then changes the password with a wrong current one, a short new one, and correctly; then S2 is used
- **Then** the creation page shows the one time password once and is `no-store`; each sign in lands on `/app/account`; `/app/tokens` answers 303 to `/app/account` and `/mcp` answers 403 `change your password first` until the change; the wrong current password answers 403, the short one 400; the correct change shows `Your password was changed. Other sessions were closed.`; the other session is refused; the old password no longer signs in.

#### E2E-010: Users administration and the last administrator
- **Category:** journey; **Scenario:** SC-005; **Requirements:** FR-NEW-014, 016, 017, 018; **Priority:** Critical
- **Given** administrator `a@x.io` and user `u@x.io` with a session
- **When** in this order `a@x.io` disables `u@x.io` twice, enables `u@x.io`, resets its password (the reset ends the session of `u@x.io` again), creates `U@X.IO`, disables an unknown email, promotes `u@x.io`, demotes `u@x.io`, then `u@x.io` signs in with the reset password, changes it, and opens `/app/users`; finally `a@x.io`, the only active administrator, disables itself and demotes itself
- **Then** the first disable ends the session of `u@x.io` at once and every door refuses it; the second disable is a success; the reset shows a new password once; the duplicate answers 409; the unknown answers 404; `u@x.io` gets 403 with the text of FR-NEW-014 on `/app/users`; the two last steps answer 409 with the last administrator text and change nothing; no page shows a hash.

#### E2E-011: Lock over HTTP
- **Category:** security; **Scenario:** SC-003; **Requirements:** FR-NEW-006; **Priority:** Critical
- **Given** an active user and a clock the test moves
- **When** five wrong passwords are sent for the user, then the right one, then 15 minutes pass, then five wrong passwords and the right one again; five wrong passwords for an unknown email from a second address follow
- **Then** the sixth is 429 with `Too many attempts. Try again later.` and `Retry-After: 900`, also with the right password; after 15 minutes five wrong passwords lock again and the next attempt, also with the right password, answers `Retry-After: 1800`; the unknown email from a second address is locked with the same texts.

#### E2E-012: Idle and absolute expiry
- **Category:** edge; **Scenario:** SC-002; **Requirements:** FR-NEW-007; **Priority:** High
- **Given** two sessions of one user and a clock the test moves
- **When** the first is idle for 8 hours and one minute, the second is used every 6 hours until 6 days 18 hours, then at 7 days minus one minute, then at 7 days and one hour
- **Then** the first answers 303 to `/login?next=%2Fapp%2Fhome` when `/app/home` is requested, and its row is gone from the store; the second is valid at 7 days minus one minute and answers the same 303 after 7 days and one hour, its row gone.

#### E2E-013: Nothing secret in the logs
- **Category:** security; **Scenario:** SC-002; **Requirements:** FR-NEW-021; **Priority:** Critical
- **Given** the log and the output captured at the debug level, the server started on an empty database
- **When** setup, sign in, three wrong passwords, a lock, a password change, user creation, reset, disable and sign out all run
- **Then** no line holds any password used, any email, any session identifier or its hash, any password hash; the setup code appears only in the start line.

#### E2E-014: The real program
- **Category:** journey; **Scenario:** SC-001, SC-002; **Requirements:** FR-NEW-001, 004, 011, 022; **Priority:** Critical
- **Given** the built program started with a scratch home folder, no variable and a free port other than 5002
- **When** the setup code is read from its standard output, the setup and a sign in are done over HTTP, `/mcp` is called with the cookie, the program is stopped and started again, and the sign in is made again with the same cookie
- **Then** the code is printed once with the page address; the cookie opens `/mcp` as the administrator; after the restart the same cookie is still valid and the setup page answers 404.

#### E2E-015: Root, menu and redirects
- **Category:** journey; **Scenario:** SC-002; **Requirements:** FR-NEW-012, FR-MOD-001, FR-MOD-003; **Priority:** Critical
- **Given** an active user `u@x.io`, an administrator `a@x.io`, both signed in, and a visitor
- **When** each person opens `/` and `/app/home`; the administrator and the user open `/app/users`; the visitor opens `/app/trash` with `Accept: text/html` and with `Accept: application/json` and posts `/app/tokens` with `Accept: text/html`; `/mcp`, `/api/fs` and `/git/x/` are called with no identity; a gateway token alone opens `/app/home`
- **Then** `/` answers 303 to `/app/home` for the two and 303 to `/login` for the visitor; the home page lists the titles of FR-NEW-012 for each role and shows `Sign out`; the user gets 403 on `/app/users`; the visitor gets 303 `/login?next=%2Fapp%2Ftrash`, then the old JSON 401 or 403, then 303 `/login`; the three doors answer exactly as before this feature; the home page of the gateway token holds no `Sign out`.

#### E2E-016: Lock on the password change
- **Category:** failure; **Scenario:** SC-004; **Requirements:** FR-NEW-006, FR-NEW-013; **Priority:** Critical
- **Given** a signed in user and a clock the test moves
- **When** five wrong current passwords are submitted to `/app/account`, then the right one
- **Then** five answers 403 `The current password is not correct.`, then 429 with `Retry-After: 900`; the password is unchanged and the old one still signs in after the lock ends.

#### E2E-017: Password length boundaries
- **Category:** edge; **Scenario:** SC-004; **Requirements:** FR-NEW-013; **Priority:** High
- **Given** a signed in user `u@x.io`, a fresh state for each case
- **When** the new password is 11 characters, 12, 256, 257, and `U@X.IO`
- **Then** 11, 257 and `U@X.IO` answer 400 with the FR-NEW-013 text; 12 and 256 are accepted; no failure was counted for the refused cases (five more refused cases do not lock).

#### E2E-018: Token against cookie, disabled people
- **Category:** security; **Scenario:** SC-006; **Requirements:** FR-NEW-011, FR-NEW-020, FR-MOD-001; **Priority:** Critical
- **Given** user `ann@x.io` with a valid cookie, a gateway token that fails verification (wrong key), a valid gateway token of `bob@x.io` who is listed in `auth.admins` and is also a disabled local user, and a disabled user `dan@x.io` with a cookie
- **When** the bad token and the cookie of ann are sent together to `/api/fs`; the valid token of bob is sent alone to an administrator tool; the cookie of dan is sent to `/mcp`, `/api/fs` and `/app/home`
- **Then** the bad token is refused as before with the 401 and the cookie is not used; bob keeps the administrator rights; dan is refused on the three doors with the answer of a missing identity.

#### E2E-019: Reset edge cases
- **Category:** edge; **Scenario:** SC-005; **Requirements:** FR-NEW-016, FR-NEW-018; **Priority:** High
- **Given** administrator `a@x.io`, a disabled user `d@x.io`, an active user `u@x.io` with five failed sign in attempts, all from the address 10.0.0.9 (peer loopback with `X-Forwarded-For: 10.0.0.9`)
- **When** `a@x.io` resets `d@x.io`, resets `u@x.io`, resets an unknown email, and resets itself; then `u@x.io` signs in with one wrong password from the address 10.0.0.8
- **Then** `d@x.io` is still disabled after its reset; after the reset of `u@x.io` the wrong password from 10.0.0.8 is a 401 and not a lock, and the reset did not clear the failures of the address 10.0.0.9; the unknown email answers 404 `No such user.`; the reset of `a@x.io` ends its own session (the next request is refused) and gives a one time password that signs in.

## 10. Traceability
| Scenario | Requirements | Happy | Failure and security | Edge |
|---|---|---|---|---|
| SC-001 | FR-NEW-001, 002, 003, 005, 009, 021, 023, 024 | E2E-001, UT-001, E2E-014 | E2E-002, IT-003, IT-008, E2E-006 | UT-002 |
| SC-002 | FR-NEW-004, 005, 007, 008, 009, 010, 011, 012, 022 | E2E-004, 007, 008, 014 | E2E-003, 005, 006, 013, IT-007 | UT-004, E2E-012 |
| SC-003 | FR-NEW-006 | E2E-011 (right password after the lock) | E2E-011, IT-006 | UT-003 |
| SC-004 | FR-NEW-013, FR-MOD-002 | E2E-009 | E2E-016, IT-010 | E2E-017 |
| SC-005 | FR-NEW-014 to 020, 022 | E2E-009, IT-001, IT-002, IT-009 | E2E-010, IT-004, IT-005 | UT-006 |
| SC-006 | FR-NEW-011, 020, FR-MOD-001 | E2E-008, E2E-015 | E2E-018, E2E-008 (cross origin) | E2E-018 (bad token) |

FR-NEW-001 to 024, FR-MOD-001 to 003 each appear in at least one row.

## 11. Open questions
None.

## 12. Glossary (MANDATORY)
| Term | Definition | Context |
|---|---|---|
| Setup code | a random one time code printed at the start while setup is open | Sign in guard |
| Local user | an account stored in the administration database | Accounts |
| One time password | a random password shown once that must be changed at the first sign in | Accounts |
| Session | the server side record behind the cookie `fsa_session` | Sessions |
| Idle limit | 8 hours without use ends a session | Sessions |
| Absolute limit | 7 days after creation ends a session | Sessions |
| Lock | the refusal of attempts for a time after five failures | Sign in guard |
| Active administrator | a local user with the administrator flag and not disabled | Accounts |
| Door | `/mcp`, `/api/fs` or a screen (the git routes keep token identity only) | Reach |
| Verified token | the signed token a gateway sets (gateway mode) | Reach |

## 13. Implementability gate (MANDATORY)
| Round | F | A | Verdict |
|---|---|---|---|
| 1 | 12 | 7 | NOT-IMPLEMENTABLE (precision, applied) |
| 2 | 13 | 10 | NOT-IMPLEMENTABLE (precision, applied) |
| 3 | 8 | 5 | NOT-IMPLEMENTABLE (precision, applied) |
| 4 | 9 | 3 | NOT-IMPLEMENTABLE (precision only, applied; limit of 4 rounds reached, closed with a declared deviation) |

**Declared deviation (AUTO-092):** the gate ran the 4 allowed rounds with fresh auditors; every round returned precision findings only (messages, order of checks, the observability of a Given, routes, statistics), each applied; no structural finding survived and no round 5 was run.

## 14. Evidence appendix (for /sdlc-design and the auditor, not for the product owner)
### 14.1 Current State evidence
| Claim (Section 2) | Evidence |
|---|---|
| Identity only from a verified token; cookie `mcpfs_token` read by screens | `crates/core/src/identity.rs:16-139`, `token_screen.rs:260-273` |
| Admins only from configuration | `config.rs:1563-1566`, `state.rs:32-34` |
| `/` has no route | `app.rs:259` (`/health` is the only plain route) |
| Screens, `/mcp` and `/api/fs` resolve identity by a synchronous header read | `app.rs:495-507`, `api/dataplane.rs:240`, `token_screen.rs:260`, `trash_screen.rs:240`, `deleted_projects_screen.rs:206`, `converters_screen.rs:52,65`, `settings_screen.rs:50,62`, `models_screen.rs:56,69`, `file_metadata_screen.rs:62,95`, `git/http/mod.rs:247` (git keeps token identity) |
| Git OAuth store reads only the key text variable | `git/oauth/store.rs:116-128`, `tools/git_auth.rs:43-51` |
| Setup pending message | `install/mod.rs`, `app.rs` banner (SPEC-0119) |
Test command: `cargo test --workspace`

### 14.4 HTTP contract (normative for tests)
```
GET  /            visitor: setup page when open (FR-NEW-001) else 303 /login; signed in: 303 /app/home
GET  /setup       setup page, 404 when closed;  POST /setup (setup_code,email,password,confirm_password,csrf_token)
GET  /login       login page (query next);       POST /login (email,password,next,csrf_token)
POST /logout      (csrf_token) -> 303 /login
GET  /app/home    menu page
GET  /app/account account page;                  POST /app/account (current_password,new_password,confirm_password,csrf_token)
GET  /app/users   users screen (administrators)
POST /app/users/create   (email,is_admin=on|absent,csrf_token) -> 200 page with the FR-NEW-015 text, no-store
POST /app/users/disable | enable | make-admin | remove-admin  (email,csrf_token) -> 303 /app/users
POST /app/users/reset    (email,csrf_token) -> 200 page with the FR-NEW-018 text, no-store
POST /app/account success: 200, the account page with `Your password was changed. Other sessions were closed.`, no-store.
Success of POST /setup and POST /login: 303 to the target with Set-Cookie fsa_session.
Every refusal of these forms is an HTML page (the page shell with an alert) holding the exact text, with the status of the requirement; a CSRF refusal is the JSON body of FR-NEW-009.
A request is "from a browser" when its Accept header names text/html; tests of redirects send it.
```

### 14.3 Design inputs
- Identity is read synchronously in at least ten places; a session needs the database. A layer in front of the router that resolves the cookie and hands the person to the existing code through a header that it first strips from every request avoids touching the async signature of every door.
- `AppState::is_admin` is synchronous and `AppState` is built by literal in many tests: the list of active local administrators must live inside a type the literal already holds (the identity resolver).
- The shell `Screen` enum and sidebar are pinned by `app_shell` tests; adding `Home`, `Users` and the account page changes the sidebar tests (declared exceptions).
- argon2 0.6.0 (RustCrypto), verified with context7: `Argon2::default()` is argon2id v19, `hash_password` draws the salt, `PasswordHash` is under `password_hash::phc`; needs the `getrandom` feature. A debug build hashes slowly: optimize the crate in the dev and test profiles.
- Test seam: a counter of password hash checks (incremented by the one function that verifies a password or the fixed hash), readable by tests only.
- The server is served with connection information (`into_make_service_with_connect_info`) so the peer address exists; signal: IT-006 and E2E-011 fail with every address equal. `ERR_NO_CLOBBER` maps to 409 (`errors.rs:127`); signal: the tool contract golden.
- `OAuthTokenStore::from_env` takes the resolved key from the relational registry (set at the start), and IT-010 and IT-013 call it directly with a tempdir persistence, because `token_store` is a process singleton; signal: IT-010 cannot rebuild the store.
- Files changed by this spec that carry old counts or shapes: the `app_shell` sidebar tests, `tool-contract-golden.json`, `TOOL_CONTRACT.txt`, the counts of 152 in `AGENTS.md`, `README.md` and `.agent_docs/tools.md`; signal: `tool_contract_golden_is_current` and the sidebar tests fail.
- Clock seam: one injectable clock held by the identity resolver and read by the lock engine and the session checks (signal: E2E-011, E2E-012, UT-003, UT-004 cannot be written without it). The peer address comes from the connection information; tests set it through the loopback address and `X-Forwarded-For`.
- Setup code seam: the start function writes the code through a writer it is given (standard output in production); the log goes to the error output.
- `migrate.rs` copies an explicit table list (`migrate.rs:225`): the four new tables, `local_user`, `local_session`, `login_failure` (lock counters, including the key `setup`) and `account_lock` (one row per slot, used to serialize the setup and the changes of the administrator set), are added to it and to its count check.
- Failure records with no live lock and older than 24 hours are removed by the periodic sweep (growth bound for unknown emails); not user observable.
- Frozen contract: five tools added, counts "152" in docs and tests change (declared exceptions).
