# US-0382: Safe inline preview and REST search routes on /api/fs

> Spec: SPEC-0124 (sdlc/specs/SPEC-0124-file-explorer/)
> Nature: FEAT
> Priority: P1
> Depends on: US-0381
> Files touched: crates/core/src/api/dataplane.rs, crates/core/src/api/openapi.rs, crates/core/src/explorer_e2e.rs
> Closes spec: no

## Objective
Add `GET /api/fs/{mount_id}/preview` (CSP sandboxed raster image and PDF allowlist, active formats forced attachment) and `GET /api/fs/{mount_id}/search` (wrapping `tools::search_semantic::query`), with OpenAPI entries and tests.

## Requirements covered
FR-NEW-001, FR-NEW-002, FR-NEW-003

## Independent Test
`cargo test -p fsa-core --lib -- e2e_0124_ openapi`
