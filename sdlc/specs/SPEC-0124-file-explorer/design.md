# SPEC-0124: File explorer in the browser, design

> Spec: sdlc/specs/SPEC-0124-file-explorer/spec.md
> Nature: FEAT
> Depth: L
> Security: CSP sandbox on previews, no inline SVG/HTML, escaped Markdown, zero external resources
> Designed on: 2026-11-29
> Target tier: 1

## 1. Stack and skills
Existing Rust / axum / `app_shell` / `rust-embed` stack (`S-20`, `S-25`). Zero new crates (`S-22`), zero npm or external CDNs.

## 2. Decisions
- **DEC-001 (Preview route security)**: `GET /api/fs/{mount_id}/preview?path=...` allows inline rendering ONLY for a strict allowlist: `image/png`, `image/jpeg`, `image/gif`, `image/webp`, `image/bmp`, `application/pdf`, always setting `Content-Security-Policy: sandbox` and `X-Content-Type-Options: nosniff`. Every other MIME type (including `image/svg+xml`, `text/html`, `application/xhtml+xml`) is forced to `Content-Disposition: attachment` and `application/octet-stream`.
- **DEC-002 (Script loading)**: `app_shell::page` keeps the existing `<head>` intact; `projects_screen.rs` includes `<script src="/app/assets/js/explorer.js" defer></script>` inside the `#files-panel` mount only for project members (external script tag pointing to embedded asset, no inline script). `app_shell/assets_e2e.rs` checks only `MANIFEST.sha256` entries (`FILES`), so `js/explorer.js` behaves like `css/nojs.css`.
- **DEC-003 (OpenAPI parity)**: Both `preview` and `search` are added to `api/dataplane.rs::REST_ROUTES` and `api/openapi.rs` so OpenAPI parity tests stay green.

## 3. Stories
- **US-0382**: `/api/fs/{mount_id}/preview` and `/api/fs/{mount_id}/search` in `api/dataplane.rs` and `api/openapi.rs`, unit and API E2E tests (`e2e_0124_ut*`, `e2e_0124_it*`).
- **US-0383**: `crates/core/web/assets/js/explorer.js` and `#files-panel` explorer UI in `projects_screen.rs`, E2E tests (`e2e_0124_e2e*`).
- **US-0384**: Docs (`README.md`, `AGENTS.md`, `.agent_docs/screens.md`, `.agent_docs/api.md`) and full workspace gate.
