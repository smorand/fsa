//! The five users tools of SPEC-0120 (FR-NEW-019): `admin.create_user`, `admin.list_users`,
//! `admin.set_user_disabled`, `admin.set_user_admin`, `admin.reset_user_password`.
//!
//! Typed functions only: the `#[tool]` methods in `mcp::server` call them, and they add
//! nothing to `accounts::engine::Accounts` but the administrator check and the JSON shape,
//! so the screen and the tools follow one set of rules and texts.

use crate::accounts::engine::{Accounts, UserView};
use crate::errors::{Result, ToolError};
use crate::state::AppState;
#[cfg(test)]
use crate::tools::registry_support::{ToolRegistry, ToolSchema, handler};
use serde_json::{Value, json};

/// Must equal the `#[tool]` descriptions in `mcp::server`, literals there.
#[cfg(test)]
pub(crate) const CREATE_USER: &str = "Create a local user with a random one time password, returned once; the user must change it at the first sign in (platform admin only).";
#[cfg(test)]
pub(crate) const LIST_USERS: &str = "List the local users ordered by email: role, state, whether a password change is pending and the creation time, never a password (platform admin only).";
#[cfg(test)]
pub(crate) const SET_USER_DISABLED: &str = "Disable or enable a local user; disabling ends every session of the user at once (platform admin only).";
#[cfg(test)]
pub(crate) const SET_USER_ADMIN: &str = "Give or take the administrator flag of a local user; the last active administrator cannot be demoted (platform admin only).";
#[cfg(test)]
pub(crate) const RESET_USER_PASSWORD: &str = "Set a new random one time password for a local user, returned once, and end every session of the user (platform admin only).";

#[cfg(test)]
pub(crate) const RESET_USER_MFA: &str = "Turn the second factor of a local user off: secret, recovery codes and every session of the user go (platform admin only).";
#[cfg(test)]
pub(crate) const GET_REQUIRE_MFA: &str = "Read auth.require_mfa: the running value and whether the stored value differs and waits for a restart (platform admin only).";
#[cfg(test)]
pub(crate) const SET_REQUIRE_MFA: &str =
    "Set auth.require_mfa, applied at the next start (platform admin only).";

#[cfg(test)]
pub(crate) fn register(reg: &mut ToolRegistry) {
    reg.add(
        ToolSchema::new("admin.create_user", CREATE_USER)
            .req_str("email", "Email of the new user, the sign in name; case does not matter.")
            .opt_bool("is_admin", false, "Whether the new user is a platform administrator.")
            .read_only(false)
            .destructive(false)
            .idempotent(false)
            .open_world(false),
        handler(|ctx, a| async move {
            create_user(&ctx.state, &ctx.person, &a.str("email")?, a.bool_or("is_admin", false))
                .await
        }),
    );
    reg.add(
        ToolSchema::new("admin.list_users", LIST_USERS)
            .read_only(true)
            .idempotent(true)
            .open_world(false),
        handler(|ctx, _a| async move { list_users(&ctx.state, &ctx.person).await }),
    );
    reg.add(
        ToolSchema::new("admin.set_user_disabled", SET_USER_DISABLED)
            .req_str("email", "Email of the user.")
            .req_bool("disabled", "True to disable the user, false to enable.")
            .read_only(false)
            .destructive(false)
            .idempotent(true)
            .open_world(false),
        handler(|ctx, a| async move {
            set_user_disabled(&ctx.state, &ctx.person, &a.str("email")?, a.bool("disabled")?).await
        }),
    );
    reg.add(
        ToolSchema::new("admin.set_user_admin", SET_USER_ADMIN)
            .req_str("email", "Email of the user.")
            .req_bool("is_admin", "True to make the user an administrator, false to remove it.")
            .read_only(false)
            .destructive(false)
            .idempotent(true)
            .open_world(false),
        handler(|ctx, a| async move {
            set_user_admin(&ctx.state, &ctx.person, &a.str("email")?, a.bool("is_admin")?).await
        }),
    );
    reg.add(
        ToolSchema::new("admin.reset_user_password", RESET_USER_PASSWORD)
            .req_str("email", "Email of the user.")
            .read_only(false)
            .destructive(false)
            .idempotent(false)
            .open_world(false),
        handler(|ctx, a| async move {
            reset_user_password(&ctx.state, &ctx.person, &a.str("email")?).await
        }),
    );
    reg.add(
        ToolSchema::new("admin.reset_user_mfa", RESET_USER_MFA)
            .req_str("email", "Email of the user.")
            .read_only(false)
            .destructive(true)
            .idempotent(true)
            .open_world(false),
        handler(
            |ctx, a| async move { reset_user_mfa(&ctx.state, &ctx.person, &a.str("email")?).await },
        ),
    );
    reg.add(
        ToolSchema::new("admin.get_require_mfa", GET_REQUIRE_MFA)
            .read_only(true)
            .idempotent(true)
            .open_world(false),
        handler(|ctx, _a| async move { get_require_mfa(&ctx.state, &ctx.person).await }),
    );
    reg.add(
        ToolSchema::new("admin.set_require_mfa", SET_REQUIRE_MFA)
            .req_bool("require_mfa", "True to require the second factor.")
            .read_only(false)
            .destructive(false)
            .idempotent(true)
            .open_world(false),
        handler(|ctx, a| async move {
            set_require_mfa(&ctx.state, &ctx.person, a.bool("require_mfa")?).await
        }),
    );
}

/// The accounts engine, after the administrator check and before any read.
fn accounts(state: &AppState, person: &str) -> Result<Accounts> {
    state.require_admin(person)?;
    Accounts::for_state(state)
        .ok_or_else(|| ToolError::internal("local accounts are not available"))
}

fn flags(u: &UserView) -> Value {
    json!({"email": u.email, "is_admin": u.is_admin, "disabled": u.disabled})
}

pub(crate) async fn create_user(
    state: &AppState,
    person: &str,
    email: &str,
    is_admin: bool,
) -> Result<Value> {
    let (u, otp) = accounts(state, person)?.create_user(email, is_admin).await?;
    Ok(json!({"email": u.email, "one_time_password": otp}))
}

pub(crate) async fn list_users(state: &AppState, person: &str) -> Result<Value> {
    let users: Vec<Value> = accounts(state, person)?
        .list_users()
        .await?
        .iter()
        .map(|u| {
            json!({
                "email": u.email,
                "role": if u.is_admin { "administrator" } else { "user" },
                "state": if u.disabled { "disabled" } else { "active" },
                "must_change_password": u.must_change,
                "created_at": u.created_at,
            })
        })
        .collect();
    Ok(json!({"users": users}))
}

pub(crate) async fn set_user_disabled(
    state: &AppState,
    person: &str,
    email: &str,
    disabled: bool,
) -> Result<Value> {
    Ok(flags(&accounts(state, person)?.set_disabled(email, disabled).await?))
}

pub(crate) async fn set_user_admin(
    state: &AppState,
    person: &str,
    email: &str,
    is_admin: bool,
) -> Result<Value> {
    Ok(flags(&accounts(state, person)?.set_admin(email, is_admin).await?))
}

pub(crate) async fn reset_user_password(
    state: &AppState,
    person: &str,
    email: &str,
) -> Result<Value> {
    let (u, otp) = accounts(state, person)?.reset_password(email).await?;
    Ok(json!({"email": u.email, "one_time_password": otp}))
}

pub(crate) async fn reset_user_mfa(state: &AppState, person: &str, email: &str) -> Result<Value> {
    let u = accounts(state, person)?.reset_mfa(email).await?;
    Ok(json!({"email": u.email}))
}

/// The running value, and whether the stored one differs (it applies at the next start).
fn require_answer(state: &AppState, stored: Option<bool>) -> Value {
    let running = state.identity.local().require_mfa();
    json!({"require_mfa": running, "restart_required": stored.is_some_and(|s| s != running)})
}

pub(crate) async fn get_require_mfa(state: &AppState, person: &str) -> Result<Value> {
    let sec = crate::tools::settings::get_setting(state, person, "auth").await?;
    Ok(require_answer(state, sec["value"]["require_mfa"].as_bool()))
}

pub(crate) async fn set_require_mfa(state: &AppState, person: &str, on: bool) -> Result<Value> {
    crate::tools::settings::set_setting(state, person, "auth", json!({"require_mfa": on})).await?;
    Ok(require_answer(state, Some(on)))
}
