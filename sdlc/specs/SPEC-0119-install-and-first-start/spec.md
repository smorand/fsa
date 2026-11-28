# Install and first start from an empty database: functional specification

> Id: SPEC-0119
> Nature: FEAT
> Depth: M
> Depth evidence: FEAT / depth M: 4 areas (install and uninstall, the key, the first start, start refusals and the old volume), 17 requirements, no new table, no new tool, no new dependency. Auto run 4 part 1 of 3 (BL-0183); parts 2 and 3 (accounts, then MFA) are BL-0184.
> Status: implemented
> Generated on: 2026-11-28
> Project: existing
> From backlog: BL-0183
> Depends on: SPEC-0114, SPEC-0116
> Security: n/a (hardens how the encryption key is stored and checked; no existing vulnerability is fixed)
> CVSS: n/a
> Affected: n/a
> Fixed in: n/a

## 1. Summary
A person installs the program with one command, sets at most two variables (where the administration database is, and where the file holding the encryption key is) and starts it. With no variable at all it still starts: it creates its data folder under the person's own data area, creates the key file there, and says where both are and that the first administrator is not created yet. No configuration file and no helper script are needed. The old local volume that cannot be opened is reported once at each start and left untouched.

## 2. Current State (MANDATORY, every depth)
There is no install command: a person builds the program and runs a helper script that copies a configuration template, creates a development keypair and builds. A start with no configuration file and no database URL is refused. The encryption key is read only from a variable holding the key text; no key file exists. Data lives in folders relative to where the program is started. A start with no authentication key stored is refused. The pinned build tool version is too old for the current dependencies, so a build on a clean machine fails. One local volume written by an older version cannot be opened, and the background cleanup reports it at every cycle.

### 2.1 What users can do today
- Build with the helper script, then start with a configuration file (or with a database URL, which makes the file optional).
- Give the encryption key as text in a variable; the old variable name still works with a deprecation warning.
- Run the cleanup of every project in the background; a project whose volume cannot be opened is skipped with a warning each cycle.

### 2.2 Specs governing this area
SPEC-0114 (settings stored in the database, database URL, secrets encrypted under a master key), SPEC-0116 (start refusals: no key, banner), SPEC-0014 (cleanup cycle). This increment deviates from SPEC-0116 FR-NEW-011 only for a start with no configuration file: that start no longer refuses for lack of an authentication key (FR-NEW-009).

### 2.3 What is verified today
Tests cover the start from a configuration file, the database URL option, the key text variable and its deprecated name, the refusal with no authentication key, and the cleanup skipping an unopenable volume. No test covers an install, a key file, a start with no configuration, or a second server on the same data.

## 3. Scope
### 3.1 In scope
- `make install` and `make uninstall` (binary only).
- A key file: created at first start, checked at each start, alternative to the key text variable.
- A start with no configuration file and no variable: default data folder, key file, clear first start message, serving the health check.
- Refusals: key file too open, empty or a folder; key file missing while the database holds encrypted values; unreachable database with the password hidden; a second server on the same data folder.
- One warning per start for the old volume, data untouched.
- The pinned build tool version fixed; the helper script removed; `make run` runs the program from source.

### 3.2 Out of scope, and why
- The setup page, accounts, login (BL-0184 part 1 of 2): this part only says setup is pending.
- Two factor authentication (BL-0184 part 2 of 2).
- Migrating or repairing the old volume: nothing may delete or rewrite existing data.
- The label of the theme bar, which lives in the design system project.
- Encrypted values held outside the administration database (the git token store): not checked by the missing key refusal.
- A service manager integration (launchd): the program is a single command.
- Changing where an installed binary goes beyond one variable.

### 3.3 Constraints imposed by the context
- The owner forbids deleting or migrating existing data (hard stop for irreversible changes).
- The owner's development server keeps running during the work: no test may use its port, its data folder or its install folder.

## 4. Actors
- **Person installing**: a developer or operator on one machine, with a shell.
- **Operator**: sets the two variables, reads the start messages, restarts after a refusal.
- **Platform administrator**: does not exist yet at first start (BL-0184).

## 4.5 Bounded contexts
| Context | What it owns | Key concepts |
|---|---|---|
| Installation | the installed command | install folder, install, uninstall |
| Key custody | the encryption key and where it rests | key file, key text, key check |
| First start | defaults and the start messages | data folder, setup pending |
| Start safety | refusals and warnings at start | refusal, old volume, second server |

## 5. Usage scenarios
### SC-001: Install and uninstall
**Actor:** person installing
**Preconditions:** the source is checked out, the install folder is `~/.local/bin` unless overridden.
**Flow:**
1. The person runs `make install` → the optimized program is built and copied to the install folder as `fsa`, replacing any previous copy.
2. The person runs `make install` again → same result, no error.
3. The person runs `make uninstall` → the installed `fsa` is removed; nothing else is removed.
**Postconditions:** after step 3 the install folder holds no `fsa`; the data folder and the key file are intact.
**Exceptions:**
- EXC-001a: `make uninstall` when nothing is installed → success with the line `nothing to remove: <path>`.
**Interactions:** none.

### SC-002: First start with no variable
**Actor:** person installing
**Preconditions:** no configuration file, no variable set, the data folder does not exist.
**Flow:**
1. The person runs `fsa` → the data folder is created, private to the person, with the administration database and the key file inside.
2. The start prints where the data and the key are and that the first administrator is not created yet → the health check answers.
3. The person stops and runs `fsa` again → the same data and the same key are used, nothing is recreated.
**Postconditions:** the key file is private to the person; the key text appears nowhere in the output.
**Exceptions:**
- EXC-002a: the home folder cannot be found → the start stops with `cannot find the home folder; set HOME`.
- EXC-002b: a second `fsa` is started on the same data folder → it stops (SC-004).
**Interactions:** SC-004.

### SC-003: First start with the two variables
**Actor:** operator
**Preconditions:** a database address and a key file path are set, the key file may not exist.
**Flow:**
1. The operator runs `fsa` → the database at that address is used; a missing key file is created private to the person, and the start says so.
2. An existing valid key file is used as is.
3. When the key text variable is set too, the key file wins and the start says so.
**Postconditions:** secrets stored in the database are readable on the next start with the same key file.
**Exceptions:**
- EXC-003a: the key text variable alone is set → it works as before, no key file is created.
**Interactions:** SC-004.

### SC-004: Start refusals
**Actor:** operator
**Preconditions:** a start that cannot be safe.
**Flow:**
1. The operator starts with a key file that other users can read → the start stops and gives the fix.
2. With a key file that is empty, is a folder, or holds no valid key → the start stops naming the file.
3. With the key file missing while the database already holds encrypted values → the start stops and creates no key file.
4. With a database address that cannot be reached → the start stops and never shows the password.
5. With a second server on the same data folder → the second one stops.
**Postconditions:** a refused start creates no key file and changes no existing data; an empty data folder and the hold may remain.
**Exceptions:**
- EXC-004a: a refused start prints `error: <message>` as its last line on the error output and exits with a failure status.
**Interactions:** SC-002, SC-003.

### SC-005: The old volume
**Actor:** operator
**Preconditions:** a project whose volume was written by an older version and cannot be opened; another project is healthy.
**Flow:**
1. The operator starts the program → one warning names the project and the volume file.
2. Background cleanup cycles run → they skip that project without repeating the warning; the healthy project is still swept.
**Postconditions:** the old volume file is byte for byte unchanged.
**Interactions:** none.

### SC-006: Build on a clean machine
**Actor:** person installing
**Preconditions:** a machine with the build tool manager and no earlier build.
**Flow:**
1. The person runs `make install` → the pinned build tool version is fetched if missing and the build succeeds.
2. The person runs `make run` → the program is built from source and started without a helper script.
**Postconditions:** no helper script remains in the repository.

## 6. Functional requirements
### 6.1 New
#### FR-NEW-001 [EARS-E]: Install
> WHEN the person runs `make install` THE installation context SHALL build the optimized program and copy it to the install folder as `fsa` with execute permission, creating the folder when missing; a failed build prints the build error, installs nothing and exits with a failure status.
- **Business rules:** the install folder is `~/.local/bin`; the variable `BINDIR` replaces it; an existing `fsa` is replaced; running twice gives the same result.
- **User visible text:** `installed <path>` where `<path>` is `BINDIR` as typed, a slash, then `fsa`.
- **Scenario:** SC-001
- **Priority:** Must

#### FR-NEW-002 [EARS-E]: Uninstall
> WHEN the person runs `make uninstall` THE installation context SHALL remove the installed `fsa` and nothing else.
- **Business rules:** the data folder, the key file and the database are never touched; no installed copy is a success.
- **User visible text:** `removed <path>`, `nothing to remove: <path>`, or `error: <path> is a folder, not the installed program` when the path is a folder (nothing is removed).
- **Scenario:** SC-001
- **Priority:** Must

#### FR-NEW-003 [EARS-E]: Key file creation
> WHEN the program starts and the key file does not exist and the database holds no encrypted value THE key custody context SHALL create the key file, private to the person, holding a new random 32 byte key written as base64 text, and its folder when missing.
- **Business rules:** created folders are private to the person (mode 700) and the file is mode 600; two creations never produce the same key; an existing file is never overwritten.
- **User visible text:** `created the key file <path>` on the error output.
- **Scenario:** SC-002, SC-003
- **Priority:** Must

#### FR-NEW-004 [EARS-E]: Key file use
> WHEN the program starts and the key file exists and is valid THE key custody context SHALL use its key to encrypt and decrypt stored values.
- **Business rules:** the key is standard base64 with padding of 32 bytes (44 characters), the same format as the key text variable; the file is read after trimming white space; the same file gives the same key at every start.
- **Scenario:** SC-003
- **Priority:** Must

#### FR-NEW-005 [EARS-W]: Key file too open
> IF the key file can be read or written by the group or by others THEN THE key custody context SHALL stop the start with `error: the key file <path> can be read by other users; run: chmod 600 <path>`.
- **Scenario:** SC-004
- **Priority:** Must

#### FR-NEW-006 [EARS-W]: Key file unusable
> IF the key file path is a folder, or the file is empty, or its content is not a valid key THEN THE key custody context SHALL stop the start with one of `error: the key file <path> is a folder, not a file`, `error: the key file <path> is empty`, `error: the key file <path> does not hold a valid key: expected base64 text of 32 bytes`.
- **Business rules:** the file content is never shown.
- **Scenario:** SC-004
- **Priority:** Must

#### FR-NEW-007 [EARS-W]: Missing key with encrypted values
> IF the key file does not exist and the administration database already holds encrypted values THEN THE key custody context SHALL stop the start with `error: the key file <path> does not exist but the database holds encrypted settings; restore the key file or set FSA_KEY_FILE to its path` and create nothing.
- **Business rules:** encrypted values are the stored provider, converter and server setting secrets.
- **Scenario:** SC-004
- **Priority:** Must

#### FR-NEW-008 [EARS-S]: Key text variable and precedence
> WHILE the key text variable `FSA_TOKEN_KEY` is set and the key file variable `FSA_KEY_FILE` is not THE key custody context SHALL use the key text and create no key file; WHILE both are set it SHALL use the key file and print `warning: FSA_KEY_FILE wins over FSA_TOKEN_KEY` on the error output.
- **Business rules:** the deprecated key text variable `MCPFS_TOKEN_KEY` keeps working with its existing deprecation warning, on the same terms as `FSA_TOKEN_KEY`; the key file variable set to blank counts as unset.
- **Scenario:** SC-003
- **Priority:** Must

#### FR-NEW-009 [EARS-E]: First start with no configuration
> WHEN the program starts with no configuration file found and no explicit configuration named, whether or not a database address is given, THE first start context SHALL use built in defaults for every setting except the database address, create the data folder `~/.local/share/fsa` (private to the person, mode 700) holding the administration database (unless `FSA_DATABASE_URL` is set), the volumes, the blobs and the default key file `key`, serve, and print where the data and the key are and that the first administrator is not created yet.
- **Business rules:** the default key file is `<data folder>/key` whenever `FSA_KEY_FILE` is unset; `<path>` is printed exactly as the person gave it, default paths absolute; an existing data folder is accepted unchanged whatever its mode, and when the path is a file the start stops with `error: <path> is not a folder`; the lines print in this order: `created the key file <path>` (when created), the start banner `Serving fsa <version> on 0.0.0.0:<port> (config=none, settings from the database)`, `data folder: <path>`, `key file: <path>`, `setup pending: no administrator exists yet`; an explicit configuration path that does not exist keeps today's refusal `configuration file not found: <path>`; a key file that is a link is followed; a key file with mode 400 is accepted; without an authentication key the program serves the health check and refuses every authenticated request; this replaces the refusal of SPEC-0116 FR-NEW-011 for this start only (a start with a configuration file keeps it); a start with a configuration file creates no data folder and no key file unless `FSA_KEY_FILE` is set; the default port is 5002 on all interfaces unless the person gives `--port`; the messages are printed on the error output, one line each.
- **User visible text:** `data folder: <path>`, `key file: <path>`, `setup pending: no administrator exists yet`.
- **Scenario:** SC-002
- **Priority:** Must

#### FR-NEW-010 [EARS-E]: Port option
> WHEN the person starts with `--port <number>` THE first start context SHALL listen on that port instead of the default.
- **Business rules:** the option applies to every `fsa serve` start, with or without a configuration file, and overrides any stored or configured port; the number is 1 to 65535; anything else stops the start with `error: the port must be a number from 1 to 65535`.
- **Scenario:** SC-002
- **Priority:** Should

#### FR-NEW-011 [EARS-W]: Home folder missing
> IF the first start needs the default data folder and the home folder cannot be found THEN THE first start context SHALL stop with `error: cannot find the home folder; set HOME`.
- **Scenario:** SC-002
- **Priority:** Must

#### FR-NEW-012 [EARS-W]: Unreachable database
> IF the administration database cannot be reached THEN THE start safety context SHALL stop the start with `error: cannot reach the <kind> database at <host>:<port>` and never show the password.
- **Business rules:** `<kind>` is `postgres` for both `postgres://` and `postgresql://` addresses; a missing port prints 5432; a `sqlite:` address that cannot be opened stops with `error: cannot open the sqlite database <path>`; a malformed address keeps today's message `the database URL must start with postgres://, postgresql:// or sqlite:PATH`; checks run in this order and only the first failure is reported: the port option (FR-NEW-010), the home folder (FR-NEW-011), the hold on the data folder (FR-NEW-013), the key file as a file (FR-NEW-005, FR-NEW-006, in the order folder, too open, empty, invalid), the database connection (this requirement), then a missing key file with encrypted values (FR-NEW-007).
- **Scenario:** SC-004
- **Priority:** Must

#### FR-NEW-013 [EARS-W]: Second server
> IF another running program already holds the same data folder THEN THE start safety context SHALL stop the second one with `error: another fsa is already running on <data folder>`.
- **Business rules:** the first server keeps serving; the hold ends when its process ends, however it ends; the hold is on the default data folder for every start with no configuration file, with or without a database address; a start with a configuration file takes no hold and is never refused for this reason.
- **Scenario:** SC-004
- **Priority:** Must

#### FR-NEW-014 [EARS-E]: Old volume warning
> WHEN the program starts and a project volume was written by an older version and cannot be opened THE start safety context SHALL print one warning on the error output naming the project and the volume file, and background cleanup SHALL skip that project at every cycle without repeating the warning.
- **Business rules:** a volume counts as written by an older version when it opens as a database and its file listing table has no volume identifier column; a volume that is not a database, is corrupt or is locked keeps today's warning at each cleanup cycle; the warning is printed once during start, before the first cleanup cycle, for each old volume found then, and a volume that becomes unopenable later is warned once at the first cycle that finds it; the volume file is only inspected: its content is unchanged and it is not repaired, moved or deleted; other projects are swept as usual.
- **User visible text:** `warning: the volume of project '<project>' (<path>) was written by an older version and is skipped; its data is untouched`.
- **Scenario:** SC-005
- **Priority:** Must

#### FR-NEW-015 [EARS-U]: No secret in the output
> THE key custody context SHALL never print the key text, a key file content or a database password in the banner, the logs or an error.
- **Scenario:** SC-002, SC-004
- **Priority:** Must

#### FR-NEW-016 [EARS-E]: Build tool version
> WHEN a person builds on a machine whose default build tool version is older than the pinned one THE installation context SHALL use the pinned version 1.99.1 and the build SHALL succeed.
- **Scenario:** SC-006
- **Priority:** Must

#### FR-NEW-017 [EARS-E]: Run from source
> WHEN the person runs `make run` THE installation context SHALL build and start the program from source with the arguments given in `ARGS`, with no helper script.
- **Scenario:** SC-006
- **Priority:** Should

### 6.2 Modified
#### FR-MOD-001 [EARS-E]: Start with no configuration (modifies SPEC-0114 FR-NEW-011)
> WHEN the program starts with no configuration file and no explicit configuration, with or without a database address, THE first start context SHALL start with defaults (FR-NEW-009).
- **Before:** with no database address the start was refused with `no configuration file found, tried: ...`; with one, it started with the defaults relative to the start folder.
- **After:** the statement above; with a configuration file or an explicit configuration path, nothing changes.
- **Reason:** BL-0183, no configuration file at runtime.

### 6.3 Removed
#### FR-DEL-001: Helper script (removes the run helper)
- **What the user loses:** the script that copied a template, generated a development keypair and built.
- **Reason:** `make install` and the defaults replace it; `make run` starts from source.
- **What happens to existing data or habits:** configuration files, development keys and data folders are untouched; a person keeps starting with a configuration file as before.

## 7. Non functional requirements (user observable)
### 7.2 Security and access
- The key file is mode 600 in a mode 700 folder; a more open file is refused (FR-NEW-005).
- The key, the file content and any password never reach the output (FR-NEW-015).
- A first start with no administrator refuses every authenticated request.
### 7.5 Reliability
- A refused start creates no key file and changes no existing data.
- The hold on the data folder ends with the process, including after a crash.
### 7.6 Operability
- Every refusal is one line `error: <message>` as the last line of the error output, with a failure status.
- Every start says where the data and the key are when the defaults are in use.

## 8. Edge cases
| Category | Case | Expected behavior | Test |
|---|---|---|---|
| Empty states | no folder, no file, no database | created private | E2E-003 |
| Boundary | key file holding 31 or 33 bytes, port 70000 | refused | E2E-011, E2E-021 |
| Concurrent | two servers on one data folder; first killed | second stops; new start works | E2E-012, E2E-022 |
| Access | key file mode 644, 640 | refused | E2E-007 |
| Data variations | key file with trailing newline, with a path containing spaces | used | E2E-004 |
| Partial operations | start refused after the data folder was created | no key file is created when values are encrypted | E2E-008 |
| Dependency failures | database down | stop, no password | E2E-009 |
| Ordering | both key variables set | key file wins | E2E-016 |
| Idempotency | install twice, uninstall twice | same result | E2E-013, E2E-014 |
| Navigation, slow connectivity, exhaustion, time | not applicable: a command line start with no screen or deadline | | |

## 9. Acceptance tests (the contract)
### 9.1 Summary
| Test | Action | Category | Scenario | Requirements | Priority |
|---|---|---|---|---|---|
| E2E-001 | New | happy | SC-001 | FR-NEW-001 | Critical |
| E2E-002 | New | happy | SC-001 | FR-NEW-002 | High |
| E2E-003 | New | happy | SC-002 | FR-NEW-003, 009, 010, 015 | Critical |
| E2E-004 | New | happy | SC-003 | FR-NEW-004 | High |
| E2E-005 | New | happy | SC-003 | FR-NEW-008 | High |
| E2E-006 | New | happy | SC-002 | FR-NEW-009, FR-MOD-001 | High |
| E2E-007 | New | failure | SC-004 | FR-NEW-005 | Critical |
| E2E-008 | New | failure | SC-004 | FR-NEW-007 | Critical |
| E2E-009 | New | failure | SC-004 | FR-NEW-012 | High |
| E2E-010 | New | failure | SC-004 | FR-NEW-006 | High |
| E2E-011 | New | failure | SC-004 | FR-NEW-006 | High |
| E2E-012 | New | failure | SC-004 | FR-NEW-013 | High |
| E2E-013 | New | edge | SC-001 | FR-NEW-001 | Medium |
| E2E-014 | New | edge | SC-001 | FR-NEW-002 | Medium |
| E2E-015 | New | edge | SC-002 | FR-NEW-003 | Medium |
| E2E-016 | New | edge | SC-003 | FR-NEW-008 | High |
| E2E-017 | New | security | SC-002 | FR-NEW-015 | Critical |
| E2E-018 | New | edge | SC-003 | FR-NEW-008 | Medium |
| E2E-019 | New | failure | SC-005 | FR-NEW-014 | High |
| E2E-020 | New | edge | SC-006 | FR-NEW-011, 016, 017 | Medium |
| E2E-021 | New | failure | SC-002 | FR-NEW-010 | High |
| E2E-022 | New | edge | SC-004 | FR-NEW-013 | High |
| E2E-023 | New | happy | SC-002 | FR-NEW-003, 004 | High |
| E2E-024 | New | edge | SC-003 | FR-NEW-004, 008 | Medium |
| E2E-025 | New | happy | SC-002 | FR-NEW-009 | High |
| E2E-026 | New | failure | SC-004 | FR-NEW-006, 012 | High |

Coverage: happy 8 (001 to 006, 023, 025), failure 9 (007 to 012, 019, 021, 026), security 1 (017), edge 8 (013 to 016, 018, 020, 022, 024). 26 tests. Happy to failure ratio 8:10 (failure plus security), beats 1:1. Requirements with fewer than 3 distinct tests (FR-NEW-005, 007, 011, 014, 016, 017) are covered by tests that walk several cases each; declared deviation from the 3 tests rule, bounded by the approved test counts.

### 9.2 New tests
#### E2E-001: Install puts the program in the install folder
- **Category:** journey
- **Scenario:** SC-001
- **Requirements:** FR-NEW-001
- **Given** an install folder `bin1` that does not exist yet
- **When** the person runs `make install BINDIR=bin1`
- **Then** the output says `installed bin1/fsa`, `bin1/fsa` exists, is executable, and `bin1/fsa version` prints the version of the source
- **Priority:** Critical

#### E2E-002: Uninstall removes only the program
- **Category:** requirement
- **Scenario:** SC-001
- **Requirements:** FR-NEW-002
- **Given** `bin1/fsa` installed and a data folder `data1` holding a key file `data1/key` with the text `abc`
- **When** the person runs `make uninstall BINDIR=bin1`
- **Then** the output says `removed bin1/fsa`, `bin1/fsa` is gone, `data1/key` still holds `abc`
- **Priority:** High

#### E2E-003: First start with no variable
- **Category:** journey
- **Scenario:** SC-002
- **Requirements:** FR-NEW-003, FR-NEW-009, FR-NEW-010, FR-NEW-015
- **Given** an empty home folder, no variable set, no configuration file, a free port 41000 given with `--port 41000`
- **When** the person runs `fsa` and asks the health check
- **Then** the health check answers with status ok and the version; the data folder `<home>/.local/share/fsa` exists with mode 700; the key file `<home>/.local/share/fsa/key` exists with mode 600 and holds 44 characters of base64 text; the start printed `data folder: <home>/.local/share/fsa`, `key file: <home>/.local/share/fsa/key` and `setup pending: no administrator exists yet`; a request to the file service with no credential answers 401
- **And** the key text appears in neither the standard output nor the error output
- **Priority:** Critical

#### E2E-004: A valid key file is reused
- **Category:** requirement
- **Scenario:** SC-003
- **Requirements:** FR-NEW-004
- **Given** a key file `my keys/k1` (path with a space) holding a valid key followed by a newline, mode 600, and the setting `doc_service` with the token `tok-1234`, stored by an administrator on an earlier start with a configuration file, an authentication key and the key text from that key file
- **When** the program starts with the same database (`FSA_DATABASE_URL`), no configuration file and that key file
- **Then** the start succeeds, an administrator who reads the setting `doc_service` sees the token as set with last four characters `1234`, and the key file is unchanged byte for byte
- **Priority:** High

#### E2E-005: The key text alone still works
- **Category:** requirement
- **Scenario:** SC-003
- **Requirements:** FR-NEW-008
- **Given** the key text variable set to a valid key and the key file variable unset, empty home folder, no configuration file
- **When** the program starts
- **Then** the start succeeds, an administrator reading the setting `doc_service` (token `tok-1234` stored earlier under that key) sees the token as set with last four characters `1234`, and no key file exists in the data folder
- **Priority:** High

#### E2E-006: A start with a configuration file is unchanged
- **Category:** state transition
- **Scenario:** SC-002
- **Requirements:** FR-NEW-009, FR-MOD-001
- **Given** a configuration file with its own folders and a stored authentication key, empty home folder, no variable
- **When** the program starts with `--config` on that file
- **Then** the banner `Serving fsa <version> on <host>:<port> (config=<file>)` is printed, the health check answers, and the home folder still holds no data folder and no key file; with no file and no variable the start no longer says `no configuration file found`
- **Priority:** High

#### E2E-007: A key file open to others is refused
- **Category:** failure
- **Scenario:** SC-004
- **Requirements:** FR-NEW-005
- **Given** a key file `k2` holding a valid key with mode 644, then again with mode 640
- **When** the program starts with that key file
- **Then** each start stops with `error: the key file <path> can be read by other users; run: chmod 600 <path>` as the last error line and a failure status; the file is unchanged
- **Priority:** Critical

#### E2E-008: A missing key with encrypted values stops the start
- **Category:** failure
- **Scenario:** SC-004
- **Requirements:** FR-NEW-007
- **Given** a database holding the setting `doc_service` with the token `tok-1234` (stored by an administrator on an earlier start with a configuration file), and a key file path `gone/key` that does not exist
- **When** the program starts with that database and that key file path
- **Then** the start stops with `error: the key file gone/key does not exist but the database holds encrypted settings; restore the key file or set FSA_KEY_FILE to its path`; neither `gone` nor `gone/key` exists afterwards
- **Priority:** Critical

#### E2E-009: An unreachable database stops the start without showing the password
- **Category:** failure
- **Scenario:** SC-004
- **Requirements:** FR-NEW-012
- **Given** the database address `postgres://alice:s3cretpw@127.0.0.1:1/fsa`
- **When** the program starts with it
- **Then** the start stops with a failure status and the last error line `error: cannot reach the postgres database at 127.0.0.1:1`; the text `s3cretpw` appears in neither output
- **Priority:** High

#### E2E-010: A key path that is a folder is refused
- **Category:** failure
- **Scenario:** SC-004
- **Requirements:** FR-NEW-006
- **Given** the key file variable naming an existing folder `keys`
- **When** the program starts
- **Then** the start stops with `error: the key file keys is a folder, not a file`
- **Priority:** High

#### E2E-011: An empty or invalid key file is refused
- **Category:** failure
- **Scenario:** SC-004
- **Requirements:** FR-NEW-006
- **Given** key files with mode 600: an empty one, one holding `hello`, one holding the base64 text of 31 bytes, one holding the base64 text of 33 bytes
- **When** the program starts with each
- **Then** the first stops with `error: the key file <path> is empty`, the other three with `error: the key file <path> does not hold a valid key: expected base64 text of 32 bytes`; the text `hello` is never printed
- **Priority:** High

#### E2E-012: A second server on the same data folder stops
- **Category:** failure
- **Scenario:** SC-004
- **Requirements:** FR-NEW-013
- **Given** a first program serving with the default data folder in an empty home folder
- **When** a second program starts with the same home folder on another port
- **Then** the second stops with `error: another fsa is already running on <home>/.local/share/fsa`; the first still answers its health check; after the first stops, a new start succeeds
- **Priority:** High

#### E2E-013: Installing twice is the same as once
- **Category:** edge
- **Scenario:** SC-001
- **Requirements:** FR-NEW-001
- **Given** `bin1/fsa` already installed
- **When** the person runs `make install BINDIR=bin1` again
- **Then** it succeeds, `bin1/fsa` is the new build, and `bin1` holds no other file
- **Priority:** Medium

#### E2E-014: Uninstalling with nothing installed succeeds
- **Category:** edge
- **Scenario:** SC-001
- **Requirements:** FR-NEW-002
- **Given** an install folder `bin2` with no `fsa` and an install folder `bin3`
- **When** the person runs `make uninstall BINDIR=bin2` twice, then `make uninstall BINDIR=bin3` where `bin3/fsa` is a folder
- **Then** the first two succeed and say `nothing to remove: bin2/fsa`; the third fails with `error: bin3/fsa is a folder, not the installed program` and the folder stays
- **Priority:** Medium

#### E2E-015: Two fresh installs have different keys
- **Category:** edge
- **Scenario:** SC-002
- **Requirements:** FR-NEW-003
- **Given** two empty home folders
- **When** the program starts once in each
- **Then** the two key files differ
- **Priority:** Medium

#### E2E-016: The key file wins over the key text
- **Category:** edge
- **Scenario:** SC-003
- **Requirements:** FR-NEW-008
- **Given** the key file variable naming a valid key file and the key text variable holding another valid key, and the setting `doc_service` with token `tok-1234` stored under the key file's key
- **When** the program starts with `FSA_DATABASE_URL` naming that database
- **Then** the error output has the line `warning: FSA_KEY_FILE wins over FSA_TOKEN_KEY` and an administrator reading the setting `doc_service` sees the token as set with last four characters `1234`
- **Priority:** High

#### E2E-017: No secret in any output
- **Category:** security
- **Scenario:** SC-002
- **Requirements:** FR-NEW-015
- **Given** a first start, then a refused start with a group readable key file holding the text `hello-secret`, then a start with the address `postgres://alice:s3cretpw@127.0.0.1:1/fsa`
- **When** all standard output, error output and log lines of the three runs are collected
- **Then** none contains the generated key text, `hello-secret` or `s3cretpw`
- **Priority:** Critical

#### E2E-018: The deprecated key variable still works
- **Category:** edge
- **Scenario:** SC-003
- **Requirements:** FR-NEW-008
- **Given** only `MCPFS_TOKEN_KEY` set to a valid key
- **When** the program starts
- **Then** the start prints `warning: environment variable MCPFS_TOKEN_KEY is deprecated, use FSA_TOKEN_KEY` once, succeeds, and creates no key file
- **Priority:** Medium

#### E2E-019: The old volume is reported once per start and left untouched
- **Category:** failure
- **Scenario:** SC-005
- **Requirements:** FR-NEW-014
- **Given** project `docling-scripts` whose volume file has a file listing table (`nodes`) with no volume identifier column and holds 3 rows, project `notes` healthy, and the SHA 256 of the old file recorded
- **When** the program starts and three cleanup cycles run
- **Then** the output has exactly one warning `warning: the volume of project 'docling-scripts' (<path>) was written by an older version and is skipped; its data is untouched`; `notes` is swept in each cycle; the SHA 256 of the old file is unchanged
- **Priority:** High

#### E2E-020: Build and run from source, no helper script
- **Category:** edge
- **Scenario:** SC-006
- **Requirements:** FR-NEW-011, FR-NEW-016, FR-NEW-017
- **Given** the repository with the default build tool set to 1.94.1 (no override variable set)
- **When** the person runs `make run ARGS='version'`, then runs `env -i <absolute path of the built fsa>` (no variable, so no home folder)
- **Then** the build succeeds with the pinned version 1.99.1 and prints the version of the source; no helper script is run and none exists in the repository; the second start stops with `error: cannot find the home folder; set HOME`
- **Priority:** Medium

#### E2E-021: A bad port stops the start
- **Category:** failure
- **Scenario:** SC-002
- **Requirements:** FR-NEW-010
- **Given** an empty home folder
- **When** the person starts with `--port 70000`, then `--port abc`, then `--port 0`
- **Then** each stops with `error: the port must be a number from 1 to 65535`
- **Priority:** High

#### E2E-022: The hold ends when the first server is killed
- **Category:** edge
- **Scenario:** SC-004
- **Requirements:** FR-NEW-013
- **Given** a first program serving the default data folder of an empty home folder, killed with `kill -9`
- **When** a new program starts on the same home folder
- **Then** the new program starts and serves; no message names another running program
- **Priority:** High

#### E2E-023: A restart reuses the data and the key
- **Category:** happy
- **Scenario:** SC-002
- **Requirements:** FR-NEW-003, FR-NEW-004
- **Given** a first start with no variable completed and stopped, the key file content noted
- **When** the person starts again
- **Then** the key file content is identical, the start prints no `created the key file` line, and the data folder holds the same database file
- **Priority:** High

#### E2E-024: Accepted key file variants
- **Category:** edge
- **Scenario:** SC-003
- **Requirements:** FR-NEW-004, FR-NEW-008
- **Given** a valid key file with mode 400, a link to a valid key file with mode 600, and the key file variable set to blank with the key text variable holding a valid key
- **When** the program starts with each in turn
- **Then** each start succeeds; with the blank variable the key text is used and no key file is created
- **Priority:** Medium

#### E2E-025: First start with a database address
- **Category:** happy
- **Scenario:** SC-002
- **Requirements:** FR-NEW-009
- **Given** an empty home folder and the database address `sqlite:<home>/mine.db`
- **When** the program starts with no configuration file
- **Then** the database `<home>/mine.db` is used, the data folder and the key file are created as in a first start, and the start prints `setup pending: no administrator exists yet`
- **Priority:** High

#### E2E-026: The order of refusals
- **Category:** failure
- **Scenario:** SC-004
- **Requirements:** FR-NEW-006, FR-NEW-012
- **Given** a key file holding `hello` (mode 600) and the database address `postgres://alice:s3cretpw@127.0.0.1:1/fsa`
- **When** the program starts with both
- **Then** only `error: the key file <path> does not hold a valid key: expected base64 text of 32 bytes` is reported, not the unreachable database
- **Priority:** High

## 10. Traceability
| Scenario | Requirements | Happy | Failure | Edge |
|---|---|---|---|---|
| SC-001 | FR-NEW-001, 002 | E2E-001, 002 | none of its own (EXC-001a is E2E-014) | E2E-013, 014 |
| SC-002 | FR-NEW-003, 004, 009, 010, 011, 015 | E2E-003, 006, 023, 025 | E2E-017, E2E-021 | E2E-015 |
| SC-003 | FR-NEW-004, 008 | E2E-004, 005 | E2E-008 (missing key file) | E2E-016, 018, 024 |
| SC-004 | FR-NEW-005, 006, 007, 012, 013 | E2E-012 (restart after stop) | E2E-007 to 012, 026 | E2E-011, 022 |
| SC-005 | FR-NEW-014 | E2E-019 (healthy project swept) | E2E-019 | E2E-019 (three cycles) |
| SC-006 | FR-NEW-011, 016, 017 | E2E-020 | E2E-020 (no home folder) | E2E-020 |

FR-NEW-001 to 017 each appear in at least one row; FR-MOD-001 in E2E-006; FR-DEL-001 in E2E-020.

## 11. Open questions
None.

## 12. Glossary (MANDATORY)
| Term | Definition | Context |
|---|---|---|
| Install folder | where `make install` puts `fsa`, `~/.local/bin` by default | Installation |
| Data folder | `~/.local/share/fsa`, holds the database, volumes, blobs, key file | First start |
| Key file | the file holding the encryption key as base64 text | Key custody |
| Key text | the same key given in a variable instead of a file | Key custody |
| Encrypted values | stored provider, converter and server setting secrets | Key custody |
| Setup pending | no administrator exists yet | First start |
| Old volume | a project volume written by an older version that cannot be opened | Start safety |
| Hold | the claim of a running program on its data folder | Start safety |

## 13. Implementability gate (MANDATORY)
| Round | F | A | Verdict |
|---|---|---|---|
| 1 | 4 | 1 | NOT-IMPLEMENTABLE (precision, applied) |
| 2 | 6 | 4 | NOT-IMPLEMENTABLE (precision, applied) |
| 3 | 5 | 1 | NOT-IMPLEMENTABLE (precision, applied) |
| 4 | 2 | 1 | NOT-IMPLEMENTABLE (precision only, applied; limit of 4 rounds reached, closed with a declared deviation) |

**Declared deviation (AUTO-084):** the gate ran the 4 allowed rounds with fresh auditors; rounds 1 to 4 returned only precision findings (messages, order, scope of a rule, test givens), each applied; no structural finding survived and no round 5 was run.
**Amendments applied:** rounds 1 to 3 precision findings (messages, order of refusals, port rules, hold scope, test givens)
**No implementation detail outside Section 14:** PASS (typed commands, variables, flags and printed messages of the command line product)

## 14. Evidence appendix (for /sdlc-design and the auditor, not for the product owner)
### 14.1 Current State evidence
| Claim (Section 2) | Evidence |
|---|---|
| No install target; run goes through the helper script | `Makefile` (targets list line 1, `run:` line 54) |
| The helper script copies a template, generates `.keys`, builds | `run.sh:11-29` |
| A start with no file and no URL is refused | `crates/core/src/cli.rs:472-490` (`load_serve_config_with`, `not_found_error`), test `crates/core/src/settings/server_settings_e2e.rs:446` |
| Key read only from variable text, deprecated name | `settings/secrets.rs:43-54`, `git/oauth/store.rs:26-34` |
| A start with no authentication key is refused | `app.rs:257`, `app.rs:272-274` |
| Data relative to the start folder | `config.rs:303,334,389` (`state/volumes`, `state/blobs`, `state/admin.db`), `config.rs:1540-1545` (`state_root`) |
| Pin too old | `rust-toolchain.toml` (1.94.1), `Cargo.toml:8`, `crates/fsa/tests/toolchain_pin.rs` |
| Old volume warned every cycle | `purge.rs:231-242` |
| Encrypted columns | `storage/admin.rs:114,179,198` (`provider`, `converter`, `server_setting` `secret_enc`) |
Test command: `cargo test --workspace`

### 14.3 Design inputs
- The default start must not add fields to `ServerConfig` (a Debug snapshot test pins it: `config.rs:2298`); carry the start mode separately.
- `serve_with_env` takes three arguments in many tests (`settings/server_settings7_e2e.rs:492,575,816,831`): keep it, add a sibling.
- `FSA_PORT` is not a variable; the port option is a `serve` flag.
- Existing tests that need a declared edit: `crates/fsa/tests/toolchain_pin.rs` (1.94.1 pin), `crates/fsa/tests/makefile_targets.rs:34` (`make run` invokes `run.sh`).
- `std::fs::File::try_lock` is stable from 1.89, enough for the hold; a stale hold after a crash must not exist.
- Moved from the body: the volume has a `nodes` table with no `volume_id` column; the unreadable secret message is at `server_settings_boot.rs:123`; the key format is base64 text of 32 bytes because the person may write the file by hand; the volume detection is a `nodes` table with no `volume_id` column (`purge.rs:231-242` today logs the open failure each cycle); the pinned build tool is 1.99.1.
- The old volume check reads the volume file read only (no writes, no extra files) and the cleanup must consult the same result.
