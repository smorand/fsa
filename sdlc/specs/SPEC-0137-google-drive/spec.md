# SPEC-0137: Google Drive linked folder (read only)

Status: landed
Nature: FEAT
Target version: v0.46.0

Approved at C1 and C2 (auto mode). Standards: S-06 failure scenarios, S-90 no automatic deletion of user data.

## Scope
A project owner links one Google Drive folder to a project. A synchronisation copies the folder (recursively) into a
target folder of the project, one way, Drive to project, read only on the Drive side (`drive.readonly`). Google Docs,
Sheets and Slides are exported to docx, xlsx and pptx. Copies follow the normal write path: quota, audit, conversion,
search. A file that left Drive is marked absent and never deleted. A copy changed locally is overwritten at the next
Drive change (documented on the screen).

Out of scope: writing to Drive, two way sync, shared drives, MCP tool, Google app verification, webhooks, several
folders per project, automatic deletion.

## Requirements (EARS)
- **R1 Settings.** The system shall provide a settings section `drive` (`enabled`, `client_id`, `client_secret` write only,
  `interval_hours` 0 to 8760 with 0 meaning manual only, `max_file_mb` 1 to 2048), applied at the next start, refused when
  enabled without client id and secret. Disabled: no Drive route does anything and the connect button is absent.
- **R2 Account.** When enabled, a signed in person shall be able to connect and disconnect her own Google account. The
  authorisation code flow carries an unguessable one use `state` bound to the person; the refresh token is stored
  encrypted under the master key, never returned or logged. Disconnecting deletes the token and puts the person's links in
  `reconnect`.
- **R3 Link.** An owner of a project shall link one folder given as a URL or an identifier; the folder is verified with the
  person's token before the link is saved; a target folder in the project is chosen (default `/drive`).
- **R4 Sync.** A sync shall copy new and changed files, skip unchanged ones (same md5 or Drive version), export native
  Google files, ignore the Drive trash, stop on the quota, skip files above `max_file_mb`, make names safe, resolve
  collisions, mark absent files, retry rate limits, and refuse a second concurrent sync (409). It records a summary.
- **R5 Schedule.** When `interval_hours` is above 0 the server shall sync each ok link whose last attempt is older than the
  interval, and catch up after a restart once.
- **R6 Surfaces.** The `/app/drive` screen and the `/api/drive` routes shall expose R2 to R4 with the same rules; no new MCP
  tool; the backup shall carry the new tables.

## Tests (52, `e2e_0137_r<k>_<nnn>`, in process fake Google)
R1 7, R2 9, R3 7, R4 18, R5 5, R6 6.
