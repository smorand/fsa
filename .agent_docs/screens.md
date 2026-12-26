# Browser screens and the design system

Created 2026-11-30 (SPEC-0118, BL-0182). Read when you add or change one of the seven screens.

## What it is
The seven server rendered screens (`/app/tokens`, `/app/trash`, `/app/deleted-projects`, `/app/file-metadata`,
`/app/models`, `/app/converters`, `/app/settings`) are drawn with the design system of
`~/projects/perso/app-design/` (tokens, components, themes). Only the look is shared: each screen keeps its
routes, identity, one time token and tool calls.

## Where it lives
- `crates/core/src/app_shell/mod.rs`: the one producer of the page document. `page(viewer, Page{screen,title,body,alert})`
  (head, sidebar by role, top bar with the person, page head), `alert`, `empty_state`, `confirm` (modal around the
  original form), `refusal`, `refuse`, `wants_html`, `Viewer::load` (admin, git, member facts read from `AppState`).
- `crates/core/src/app_shell/assets.rs`: `GET /app/assets/{*path}`, no authentication, exact key lookup in the
  `rust-embed` table (`debug-embed` so a debug build and a test read the binary's bytes), `Cache-Control: public,
  max-age=3600`, `nosniff`, 404 for an unknown key or a path with `..`, an empty segment or a backslash.
- `crates/core/web/assets/`: `css/tokens.css`, `css/app.css`, `js/app.js`, `js/icons-data.js`, `js/icons.js`, `logo.svg`,
  `sprite.svg` copied from the design by `scripts/sync-design.sh` (idempotent, writes `MANIFEST.sha256`), plus
  `css/nojs.css` which is ours and loaded only in `<noscript>`.
- Tests: `app_shell/{assets,shell,screens}_e2e.rs`, `cargo test -p fsa-core --lib -- e2e_0118_`. The embedded copies
  are checked against `MANIFEST.sha256` always and against the design folder when it exists.

## Rules
- A screen never writes a `<!doctype>`: it builds a body and calls `app_shell::page`.
- No `style=`, no `<style>`, no inline `<script>`, no hex colour, no `confirm(`; behaviour comes from `app.js`.
- A delete or remove form goes through `app_shell::confirm`; the form stays the same (same fields, same one time
  token), only wrapped in a modal. Without script the modal shows inline (`nojs.css`).
- A refusal: models, converters, settings, file metadata answer the shell with an alert (status and text kept);
  tokens, trash, deleted projects answer JSON unless `Accept` contains `text/html`. A bad CSRF token is 403 JSON everywhere.
- Update the design: `scripts/sync-design.sh` then run the e2e_0118 tests (they fail while the copies drift).
- Theme: the floating bar of `app.js` (light, dark, carbon, green), stored in `localStorage` key `pyr-theme`.

## Conversion status in the browser (SPEC-0127)
- `web/assets/js/conversion.js` is ours (not synced from the design). Any element with `data-conv-path` inside a
  container with `data-conv-mount` (or a `data-conv-auto` section) is filled from
  `GET /api/fs/{mount}/conversion-status`; it polls every 3 s only while a file converts and the tab is visible.
  `FsaConversion.scan(root, mount, onDone)` is what `explorer.js` calls after each listing (it reloads the folder
  when a conversion ends) and after loading the metadata modal.
- `/app/file-metadata` has a `data-section="conversion"` block, rendered only for a file with a tracked
  conversion, with the reason escaped. `/app/converters` has a **Doco service** tab and edit fields.

## Tooltips (SPEC-0131)
One tooltip: the white bubble of `web/assets/js/tips.js`, after `DELAY_MS = 1000` of hover or focus, for any element with `data-tip`. Rule: every action carries a `data-tip`, never `title`. Icon only controls also carry `aria-label` (`app_shell::tip_attrs`); controls with a visible label take `app_shell::data_tip` only; `app_shell::tipped(text, html)` wraps anything else. `tips.js` still converts a stray `title` (load, added nodes, attribute changes) as a safety net, and leaves `iframe`, `abbr` and `svg` titles alone. Text goes in with `textContent`. Tests: `cargo test -p fsa-core --lib -- e2e_0131_` (`app_shell/tips_e2e.rs`).


## Explorer selection, bulk bar and dialogs (SPEC-0132)
- `explorer.js`: a checkbox column (`data-select`, select all `#exp-select-all`, indeterminate when partial; ctrl or cmd click on a row too), the bulk bar `#exp-bulk` (`data-bulk`: clear, delete, info, download, move, reconvert, reindex). Selection is cleared on a folder change and after an action; a reload caused by a finished conversion keeps it. Every bulk action goes through `runBulk`: one request per item, a failure never stops the rest, the alert reads `Label: N requested, S skipped, F failed: <first reason>`. Info calls `selection-info` (max 500 paths, checked client side too), Download all posts `export-zip` and follows its `url`.
- `folderpicker.js` (`window.FsaDialogs`, loaded after `explorer.js`, used at click time): `modal`, `confirm`, `newFolder`, `pickFolder`, `validateFolderName`. The picker is a `role=tree` of folders (first level from `tree`, deeper levels from `list` on open), keyboard arrows, Enter selects, Escape closes, the source folder and what is below it are `aria-disabled`, and it has its own New folder button. Rename stays a `window.prompt` (a name, not a folder); Move and Copy never prompt.
- The new folder modal replaces the inline form: one name, slashes make levels (`mkdir` parents and exist_ok), the same rules checked in the browser and by the server.
- CSS in `fsa.css` (`.bulk-bar`, `.sel-col`, `.pk-*` with one indent class per depth, global `[hidden]`). No inline script or style; tooltips are `data-tip`.
- The JS cannot run in the Rust suite: tests check the served text (`e2e_0132_008` to `010`); `node -e "new Function(...)"` on each file checks the syntax.

## Change logs (SPEC-0133, 2026-12-05)

`/app/change-logs` (`models_screen.rs::changes_page`, platform admin only, 403 page otherwise) is now a shell: a Search button opens a modal (from, to, users, actions, projects, target regex with a help tip and a case box, type), `web/assets/js/changelogs.js` reads `GET /api/admin/activity` and `/api/admin/activity/facets`, fills the table (When, Who, Action, Project, Target, Details, Type), shows active filters as removable chips, loads more with the marker and says when a regex scan was truncated. Every value goes through `textContent`; no inline script or style; tooltips are `data-tip`. Tests: `cargo test -p fsa-core --lib -- e2e_0133`.

## Mobile (SPEC-0134, 2026-12-06)

- Rules only in `web/assets/css/fsa.css`: `@media(max-width:900px)` (tablet: tab bars and tables scroll in their own box, cards wrap, long names wrap) and `@media(max-width:600px)` (phone: explorer sheet, fixed bulk bar, full screen modals on `100dvh`, 16 px inputs, 40 px `.btn.icon`). `app.css`, `tokens.css`, `app.js` stay as synced.
- Gotcha: the design's `.tip::after` is an absolute nowrap label; on a narrow screen it widened every page. It is hidden under 900 px (the white bubble of `tips.js` replaces it). Any new absolutely placed nowrap element can do the same: measure.
- Explorer: `ROW_ACTIONS` plus `rowActions()` in `explorer.js` are the single source of the desktop icons (`.row-actions`) and the phone sheet (`openSheet`). A sheet entry carries the same `data-*` attribute, so the one panel click handler serves both. Add an action there, nowhere else; test `e2e_0134_004` compares the attribute sets.
- `tips.js`: `pointerdown` with `pointerType === "touch"` opens a `.tip` bubble at once; the emulated mouse events within 800 ms are ignored.
- Measuring: `make test-mobile` (`scripts/mobile_check.py`). Chrome headless has a minimum window width near 500 px, so each page is loaded in an iframe of the exact width inside a host page served by the script's own proxy (adds the session cookie, clicks every tab, opens the explorer sheet and bulk bar, reports `scrollWidth` against `innerWidth` in the title). `--live-assets` serves css and js from the source tree, to iterate without rebuilding the binary (assets are embedded, `debug-embed`).
- Contract tests: `cargo test -p fsa-core --lib -- e2e_0134_` (`app_shell/mobile_e2e.rs`).

## OIDC SSO on the login page (SPEC-0146, 2026-12-24; amended 2026-12-26 in v0.57.1)

When `auth.oidc.enabled` is true and `auth.oidc.client_id` is non empty, `GET /login` redirects (`303 See Other`, `Cache-Control: no-store`) directly to `/auth/oidc/start` (preserving a safe `?next=` query parameter via `safe_next`) for seamless SSO. The break glass local login form stays accessible at `/login?local=1` (or `local=true`), where it renders the password form plus a muted "or" and a plain link `<a class="btn block" id="oidc-signin" href="/auth/oidc/start[?next=...]">Sign in with SSO</a>` (no inline style or script, no `title=`). When OIDC is disabled (or has no `client_id`), `/login` renders the local password form unchanged without an SSO button. An already signed in session on `/login` still redirects to `/app/home`. The return address is passed through `safe_next` again at the start and at the callback. A refused SSO sign in is a bare page (`app_shell::bare`, alert with the reason text, a "Back to sign in" button linking to `/login?local=1` to avoid a redirect loop). `/app/settings` renders the ten `auth.oidc.*` keys from `settings/field_meta.rs` (`client_secret` as an optional write only secret field).


## Rule: forms are modals (2026-12-14)
A form that creates or changes something opens from a button in a modal (`app_shell::modal_trigger` and `modal_box`, a risky post goes through `app_shell::confirm`), never sits open on the page. A form that depends on a choice (a kind, a mode) shows only the fields of the chosen value: one `data-kind-fields` block per value and a small script file (`web/assets/js/storage.js` is the model) that hides and disables the others. First applied to `/app/storage` (v0.49.1), then to `/app/drive` and `/app/settings` (SPEC-0142, v0.53.0).

SPEC-0142 (2026-12-18): Settings panel = read only table (`summary_row`, secrets as `set, ends with xxxx`), buttons Edit (window `edit-<section>`), JSON patch (`patch-<section>`), Test connection (direct, it changes nothing), Reset (`confirm`), Back up now (window `backup-run`). A refused change comes back as the same page with the window already open (`class="overlay open"`, `open_now`), the reason inside it and what was typed kept (`Typed`, `overlay` merge); a field that is not even a number reopens it with the stored values. Drive: `link_window` per project (`drive-link-<project>`, reopened with the typed folder and the reason through `LinkRetry`), `confirm` for Disconnect and Unlink, Sync now direct. No new JS: the open state is a class the server writes. Tests: `cargo test -p fsa-core --lib -- e2e_0142_` (`settings/modals_e2e.rs`, `drive/e2e_screen.rs`). 

SPEC-0143 (v0.54.0): a Settings field that matters for one value of a choice (`doc_service` cli/api, the `infra` store backends) is wrapped with `data-when-field` and `data-when-values` and written `hidden` when the stored choice does not show it (`field_meta::WHEN`, `visible_when`, `applies`); `web/assets/js/choice-fields.js` follows the select while it is changed. A hidden field is never disabled: it is posted with its stored value so a change of choice never trips on a missing number. The read only table skips fields that do not apply. Tests `e2e_0143_` (`settings/modals_e2e.rs`, `when_tests` in `field_meta.rs`).
