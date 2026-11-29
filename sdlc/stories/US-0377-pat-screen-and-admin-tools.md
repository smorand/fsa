# US-0377: Access tokens screen and admin MCP tools

> Spec: SPEC-0122 (sdlc/specs/SPEC-0122-personal-access-tokens/)
> Nature: FEAT
> Priority: P1
> Depends on: US-0376
> Files touched: crates/core/src/accounts/pages_pat.rs, crates/core/src/accounts/pages.rs, crates/core/src/app_shell/mod.rs, crates/core/src/mcp_mount.rs, crates/core/src/tools/users.rs, crates/core/src/mcp/server.rs, tool-contract-golden.json
> Closes spec: no

## Objective
Add `/app/access-tokens` browser screen with CSRF, sidebar navigation entry, and `admin.list_access_tokens` plus `admin.revoke_access_token` MCP tools.

## Requirements covered
FR-NEW-009, FR-NEW-010, FR-NEW-011

## Independent Test
`cargo test -p fsa-core --lib -- e2e_0122_ tool_contract`

## Definition of done
- [ ] Failing tests recorded before production code.
- [ ] Workspace gate green: fmt, clippy all features, cargo test --workspace.
