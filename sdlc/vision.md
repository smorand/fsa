# fsa product vision and use case map

## Purpose
`fsa` is a self hosted multi project filesystem server exposing an MCP surface, a REST data plane, a Git HTTP server and a browser interface embedded in a single Rust binary. After `make install`, starting `fsa` requires at most two environment variables (`FSA_DATABASE_URL` and `FSA_KEY_FILE`); every other setting is managed from the browser administration screens.

## Actors
* **Signed in user**: authenticated via local account session cookie, personal access token, or external RS256 JWT header.
* **Project owner**: member who owns a project and manages its members, quota, files and deletion.
* **Platform administrator**: manages users, platform settings, models, converters, personal access tokens of all accounts, and project administration (without implicit file access unless also a member).

## Global decisions
* Existing Rust / axum / SQLite + PostgreSQL stack (`S-20`), local install via `make install` (`S-2A`).
* Embedded browser UI using `app-design`, no CDN and no npm (`S-25`).
* One core implementation shared by MCP, REST and browser screens (`S-2B`).
* Secrets encrypted under the resolved master key (`FSA_KEY_FILE` / `FSA_TOKEN_KEY`), never returned or logged (`S-26`).
* External RS256 JWT gateway authentication remains supported and takes precedence when present.
* Login identity is the lower cased email address, shared across accounts, ACL and project ownership.

## Use case map

| Entry | Spec | Title | Actors | Depends on | Status | Branch |
|---|---|---|---|---|---|---|
| BL-0183 | SPEC-0119 | Install and first start | Operator | none | landed (v0.24.0) | main |
| BL-0184 | SPEC-0120 | Local accounts, setup, login and users | User, Admin | BL-0183 | landed (v0.25.0) | main |
| BL-0189 | SPEC-0121 | MFA with an authenticator app | User, Admin | BL-0184 | landed (v0.26.0) | main |
| BL-0185 | SPEC-0122 | Personal access tokens | User, Admin | BL-0184 | landed (v0.27.0) | feat/0185-personal-access-tokens |
| BL-0186 | SPEC-0123 | Home page, navigation and projects | User, Owner, Admin | BL-0184 | specified_pending | feat/0186-home-navigation-and-projects |
| BL-0187 | SPEC-0124 | File explorer in the browser | Member, Owner | BL-0186 | specified_pending | feat/0187-file-explorer |
| BL-0188 | SPEC-0125 | Settings screen with forms and helpers | Admin | BL-0184 | specified_pending | feat/0188-settings-forms-helpers |
