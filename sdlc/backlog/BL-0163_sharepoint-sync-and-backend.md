---
Id: BL-0163
Title: SharePoint linked folder and SharePoint storage backend
Nature: FEAT
Source: owner request of 2026-12-13, during the Google Drive work (SPEC-0137)
Created: 2026-12-13
Status: part 1 (the sync half) done in v0.55.0, SPEC-0144; schedule and tools are BL-0165; the storage backend half remains here
Decision: owner asked for this entry; do the same as Google Drive, in the same shape
---

## What
Two things, as done for Google Drive: (1) a one way, read only copy of a SharePoint folder into a project (link, sync now, schedule), (2) SharePoint as a kind of storage backend once the backend registry exists.

## Why
Same need as Drive for the clients that live on Microsoft 365. The Drive code (`drive/`) is the model: OAuth account per person, link per project, sync engine, screen, routes, tools.

## Notes
- Microsoft Graph with the OAuth2 flow; the `mcp-sharepoint` tool already shows the URL based navigation and the public client id caveat.
- Depends on the storage backend registry entry for part (2).
