# File explorer in the browser: functional specification

> Id: SPEC-0124
> Nature: FEAT
> Depth: L
> Depth evidence: FEAT / depth L: 3 areas (safe inline preview and search REST routes, embedded vanilla JS explorer over /api/fs, project page integration and docs), 10 requirements, security sensitive (XSS/SVG/Markdown sandboxing, path traversal, session/CSRF). Part 3 of 4 of auto run 5 (BL-0187).
> Status: implemented
> Generated on: 2026-11-29
> Project: existing
> From backlog: BL-0187
> Depends on: SPEC-0123, SPEC-0118
> Security: CSP sandbox on inline previews, no inline HTML/SVG execution, escaped Markdown rendering, zero external CDN/scripts, path traversal rejected
> CVSS: n/a
> Affected: n/a
> Fixed in: n/a

## 1. Summary
Every project page (`/app/projects/{mount_id}`) embeds a full browser file explorer for project members, powered exclusively by the existing `/api/fs/{mount_id}/*` REST routes and an embedded vanilla JS asset (`/app/assets/js/explorer.js`, no CDN, no npm). Members browse folders with a breadcrumb, upload multiple files (including drag and drop, showing the 128 MiB upload limit and remaining quota), download files or folders as zip, create folders, rename, move, copy, delete to the trash, open Trash and File metadata directly, preview text, escaped Markdown, images and PDFs safely, and search the project by name (`glob`), content (`grep`) or search index when enabled.

## 2. Current State (MANDATORY, every depth)
`/api/fs/{mount_id}/*` already serves `list`, `mkdir`, `move`, `copy`, `delete`, `upload` (multipart, 128 MiB limit), `download`, `download-zip`, `read`, `glob`, `grep` and `stat` with session cookie authentication. `/app/projects/{mount_id}` (SPEC-0123) renders a `#files-panel` placeholder for members. No inline preview route or REST semantic search route exists yet.

## 3. Requirements
- **FR-NEW-001 (Safe preview route)**: `GET /api/fs/{mount_id}/preview?path=...` serves raster images (`image/png`, `image/jpeg`, `image/gif`, `image/webp`, `image/bmp`) and PDFs (`application/pdf`) inline with `Content-Security-Policy: sandbox`, `X-Content-Type-Options: nosniff` and `Cache-Control: no-store`. Active/scriptable formats (HTML, SVG, XML, JS) are never served as active inline MIME types: they are served as `Content-Disposition: attachment` with `application/octet-stream` (or `text/plain` when requested via `/read`).
- **FR-NEW-002 (REST search wrapper)**: `GET /api/fs/{mount_id}/search?query=...&top_k=...` calls `tools::search_semantic::query` directly with project authorization. When search is disabled, it returns `ERR_NOT_SUPPORTED` (`501`).
- **FR-NEW-003 (Zero duplicated engine)**: Every explorer operation (`list`, `upload`, `download`, `download-zip`, `mkdir`, `move`, `copy`, `delete`, `read`, `glob`, `grep`, `search`, `preview`) calls `/api/fs/{mount_id}/*` using the browser session cookie; no second filesystem implementation is added.
- **FR-NEW-004 (Folder navigation and breadcrumb)**: The explorer starts at `/`, displays folders before files with size and modified timestamp, updates the breadcrumb as folders are opened, and supports navigating back to any ancestor segment.
- **FR-NEW-005 (Multi file upload and drag and drop)**: Members can pick multiple files or drop them onto the upload zone, posting multipart `FormData` to `/api/fs/{mount_id}/upload` with `directory` set to the current folder. Upload limit (`128 MiB`) and project storage/quota are shown; server quota/conflict errors display in an app-design alert.
- **FR-NEW-006 (File and folder actions)**: Create folder, rename, move, copy, delete (to trash), download file, download folder as zip, link to Trash (`/app/trash?mount_id=...`), and link to File metadata (`/app/file-metadata?mount_id=...&path=...` with proper URL encoding for spaces, accents, `#` and `?`).
- **FR-NEW-007 (Safe in browser preview)**: Clicking a file previews text/code (up to 512 KiB, safely inserted via `textContent`), Markdown (escaped HTML renderer blocking `<script>`, inline event handlers and `javascript:` links), raster images (`<img>` via `/preview`), and PDF (`<iframe sandbox>` via `/preview`). Binary or oversized files display a clean fallback with a Download link.
- **FR-NEW-008 (Project search)**: Search bar supports mode selector: file names (`/glob`), file contents (`/grep`), and indexed search (`/search`, shown only when `search.enabled` is true). Clicking a match opens or previews that file.
- **FR-NEW-009 (Embedded asset, no external URLs, no inline script/style)**: Explorer JS lives in `crates/core/web/assets/js/explorer.js`, served by `/app/assets/js/explorer.js` via `rust-embed`, with zero external URLs and zero inline `<script>` or `style=` in the rendered HTML.
- **FR-NEW-010 (Platform admin separation preserved)**: Non member platform administrators viewing `/app/projects/{mount_id}` still do NOT receive the explorer or file access (`403` on `/api/fs/{mount_id}/*`).

## 4. Test plan (approved at C2)
21 tests (5 unit, 6 integration, 10 E2E) under `e2e_0124_*` covering preview MIME sandboxing (PNG/PDF inline with CSP sandbox, SVG/HTML forced attachment), path traversal rejection, search REST route authorization and disabled mode, explorer HTML rendering, embedded `explorer.js` asset with zero external URLs, Markdown XSS safety assertions, OpenAPI parity and full CRUD over `/api/fs` with session cookie.
