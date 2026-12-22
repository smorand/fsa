---
Id: BL-0165
Title: SharePoint scheduled sync and MCP tools (part 2/2 of BL-0163)
Nature: FEAT
Source: auto cut of BL-0163, approved by the owner at C1 on 2026-12-22
Created: 2026-12-22
---

## What
Add to the SharePoint linked folder of SPEC-0144: (H5) an automatic sync at an interval in hours (`sharepoint.interval_hours`, 0 to 8760, 0 means manual only, polled like `drive::service::tick` and `spawn_loop`), and (E6) the MCP tools `admin.sharepoint_status`, `admin.sharepoint_connect`, `admin.sharepoint_disconnect`, `admin.sharepoint_link`, `admin.sharepoint_unlink`, `admin.sharepoint_sync` with the REST routes `/api/sharepoint`, the same shape as the `admin.drive_*` tools (a connection begun from a tool is completable with no browser session).

## Scenarios
- H5. A sync starts by itself at the chosen interval, for each `ok` link that is due.
- E6. An MCP tool called by a non owner is refused like the other tools.
