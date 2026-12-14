//! The six Google Drive tools of SPEC-0137 (`admin.drive_*`): the same operations as the
//! `/app/drive` screen and the `/api/drive` routes, over `drive::service`.
//!
//! Typed functions only; the `#[tool]` methods in `mcp::server` call them. Connecting needs a
//! browser, so `drive_connect` returns the Google URL to open and the connection completes when
//! Google returns to the server.

use crate::drive::service;
use crate::errors::{Result, ToolError};
use crate::state::AppState;
#[cfg(test)]
use crate::tools::registry_support::{ToolRegistry, ToolSchema, handler};
use serde_json::{Value, json};
use std::sync::Arc;

/// Must equal the `#[tool]` descriptions in `mcp::server`, literals there.
#[cfg(test)]
pub(crate) const DRIVE_STATUS: &str = "Read the Google Drive state of the caller: whether Drive is enabled, whether her Google account is connected, and for each project she owns its linked folder, last sync result and whether a sync is running.";
#[cfg(test)]
pub(crate) const DRIVE_CONNECT: &str = "Start connecting the caller's Google account to Drive: returns the Google consent URL to open in a browser, valid ten minutes; the connection completes when Google returns to the server.";
#[cfg(test)]
pub(crate) const DRIVE_DISCONNECT: &str = "Delete the caller's stored Google token; the folders she linked stop syncing until she connects again.";
#[cfg(test)]
pub(crate) const DRIVE_LINK: &str = "Link one Google Drive folder, given as a URL or an identifier, to a project the caller owns, read only; the folder is read first. Files are copied into target_dir, /drive by default.";
#[cfg(test)]
pub(crate) const DRIVE_UNLINK: &str =
    "Unlink the Drive folder of a project the caller owns; the files already copied stay.";
#[cfg(test)]
pub(crate) const DRIVE_SYNC: &str = "Start a one way copy of the linked Drive folder into the project in the background, refused while one is running; read the result with admin.drive_status.";

/// `<public_base_url>/app/drive/callback`: a tool call has no request host to trust.
fn redirect(state: &AppState) -> Result<String> {
    let base = state.config.server.public_base_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err(ToolError::invalid_argument(
            "server.public_base_url must be set so Google knows where to return",
        ));
    }
    Ok(format!("{base}/app/drive/callback"))
}

pub(crate) async fn drive_status(state: &AppState, person: &str) -> Result<Value> {
    service::ensure_enabled(state)?;
    crate::drive_screen::status(state, person, redirect(state).ok()).await
}

pub(crate) async fn drive_connect(state: &AppState, person: &str) -> Result<Value> {
    let uri = redirect(state)?;
    let url = service::begin_connect(state, person, &uri, true)?;
    Ok(json!({"url": url, "expires_in_seconds": 600, "redirect_uri": uri}))
}

pub(crate) async fn drive_disconnect(state: &AppState, person: &str) -> Result<Value> {
    Ok(json!({"disconnected": service::disconnect(state, person).await?}))
}

pub(crate) async fn drive_link(
    state: &AppState,
    person: &str,
    project_id: &str,
    folder: &str,
    target_dir: &str,
) -> Result<Value> {
    let l = service::link(state, person, project_id, folder, target_dir).await?;
    Ok(
        json!({"project_id": l.project_id, "folder_name": l.folder_name, "target_dir": l.target_dir, "state": l.state}),
    )
}

pub(crate) async fn drive_unlink(
    state: &AppState,
    person: &str,
    project_id: &str,
) -> Result<Value> {
    Ok(json!({"unlinked": service::unlink(state, person, project_id).await?}))
}

pub(crate) async fn drive_sync(
    state: &Arc<AppState>,
    person: &str,
    project_id: &str,
) -> Result<Value> {
    let l = service::start_sync(state, person, project_id).await?;
    Ok(json!({"project_id": l.project_id, "running": true}))
}

#[cfg(test)]
pub(crate) fn register(reg: &mut ToolRegistry) {
    reg.add(
        ToolSchema::new("admin.drive_status", DRIVE_STATUS)
            .read_only(true)
            .idempotent(true)
            .open_world(true),
        handler(|ctx, _a| async move { drive_status(&ctx.state, &ctx.person).await }),
    );
    reg.add(
        ToolSchema::new("admin.drive_connect", DRIVE_CONNECT)
            .read_only(false)
            .destructive(false)
            .idempotent(false)
            .open_world(true),
        handler(|ctx, _a| async move { drive_connect(&ctx.state, &ctx.person).await }),
    );
    reg.add(
        ToolSchema::new("admin.drive_disconnect", DRIVE_DISCONNECT)
            .read_only(false)
            .destructive(true)
            .idempotent(true)
            .open_world(false),
        handler(|ctx, _a| async move { drive_disconnect(&ctx.state, &ctx.person).await }),
    );
    reg.add(
        ToolSchema::new("admin.drive_link", DRIVE_LINK)
            .req_str("project_id", "Id of the project.")
            .req_str("folder", "URL of the Google Drive folder, or its identifier.")
            .opt_str(
                "target_dir",
                "",
                "Folder of the project that receives the copy; empty means /drive.",
            )
            .read_only(false)
            .destructive(false)
            .idempotent(true)
            .open_world(true),
        handler(|ctx, a| async move {
            let target = a.opt_str("target_dir").unwrap_or_default();
            drive_link(&ctx.state, &ctx.person, &a.str("project_id")?, &a.str("folder")?, &target)
                .await
        }),
    );
    reg.add(
        ToolSchema::new("admin.drive_unlink", DRIVE_UNLINK)
            .req_str("project_id", "Id of the project.")
            .read_only(false)
            .destructive(false)
            .idempotent(true)
            .open_world(false),
        handler(|ctx, a| async move {
            drive_unlink(&ctx.state, &ctx.person, &a.str("project_id")?).await
        }),
    );
    reg.add(
        ToolSchema::new("admin.drive_sync", DRIVE_SYNC)
            .req_str("project_id", "Id of the project.")
            .read_only(false)
            .destructive(false)
            .idempotent(false)
            .open_world(true),
        handler(|ctx, a| async move {
            drive_sync(&ctx.state, &ctx.person, &a.str("project_id")?).await
        }),
    );
}
