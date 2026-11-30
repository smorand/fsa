# US-0383: Embedded browser file explorer on project page

> Spec: SPEC-0124 (sdlc/specs/SPEC-0124-file-explorer/)
> Nature: FEAT
> Priority: P1
> Depends on: US-0382
> Files touched: crates/core/web/assets/js/explorer.js, crates/core/src/projects_screen.rs, crates/core/src/explorer_e2e.rs
> Closes spec: no

## Objective
Add embedded `explorer.js` and wire the browser file explorer into `/app/projects/{mount_id}` calling `/api/fs/{mount_id}/*` with safe preview, drag and drop multi upload, file operations and search.

## Requirements covered
FR-NEW-003 to FR-NEW-010

## Independent Test
`cargo test -p fsa-core --lib -- e2e_0124_`
