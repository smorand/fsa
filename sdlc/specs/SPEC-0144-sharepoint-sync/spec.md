# SPEC-0144: SharePoint linked folder (part 1 of 2)

Status: implemented (part 1). Nature: FEAT. From backlog: BL-0163 (the synchronization half).

In: connect a Microsoft account (Graph, public client, device code flow, no secret), link a SharePoint folder by its address to a project, sync now, one way and read only, screen `/app/sharepoint`, settings section `sharepoint`. Out: the storage backend (rest of BL-0163), writing to SharePoint, application permissions.
Part 2 (BL-0165): scheduled sync, MCP tools `admin.sharepoint_*`.

Scenarios: H1 enable in Settings; H2 connect (a code typed on microsoft.com/devicelogin); H3 link by address; H4 sync now copies, a second sync copies only changes and marks what left; E1 refused address or unreadable folder reopens the window with the reason; E2 revoked token parks the link in `reconnect`; E3 quota stops the sync; E4 a file above the limit is skipped; E5 non owner or disabled.

Amendment (owner, 2026-12-22): the first build used the code flow with a secret and a callback; the owner asked for the public Office client of `mcp-sharepoint` and `outlook-tool`, which has neither, so the connect is the device code flow.
Auto decisions: separate module of the same shape as `drive/` reusing its pure helpers (S-20); one link per project; the pre authorized download address is fetched without the token; the next page address must stay on the Graph host; no new dependency.
Tests: `e2e_0144_r1` to `r5` (51 tests). Not verified: real Microsoft calls (tenants, consent).
