//! The storage backend operations of SPEC-0138, shared by the `/app/storage` screen, the
//! `/api/storage/backends` routes and the `admin.*_storage_backend*` tools.

use crate::errors::{Result, ToolError};
use crate::state::AppState;
use crate::storage::backends::build::{self, SECRET_KEYS};
use crate::storage::backends::store::{BackendRow, BackendStore, EVERYONE, now};
use serde_json::{Map, Value, json};

fn registry(state: &AppState) -> Result<BackendStore> {
    state
        .stores
        .relational()
        .backends()
        .ok_or_else(|| ToolError::not_supported("storage backends are not supported by this store"))
}

fn key(state: &AppState) -> Option<[u8; 32]> {
    state.stores.relational().master_key()
}

fn secrets_view(kind: &str, secrets: &Value) -> Value {
    let mut out = Map::new();
    for k in build::secret_keys_of(kind) {
        let v = secrets.get(k).and_then(Value::as_str).unwrap_or_default();
        let last4: String = v.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
        out.insert((*k).into(), json!({"has_value": !v.is_empty(), "last4": if v.chars().count() > 4 { last4 } else { String::new() }}));
    }
    Value::Object(out)
}

/// The view of one backend: the administrator sees everything but the secrets, anyone else
/// only what she needs to choose it.
async fn view(
    state: &AppState,
    store: &BackendStore,
    row: &BackendRow,
    admin: bool,
) -> Result<Value> {
    if !admin {
        return Ok(json!({"id": row.id, "name": row.name, "kind": row.kind}));
    }
    let secrets = if row.has_secret {
        store.secrets(&row.id, key(state)).await.unwrap_or(json!({}))
    } else {
        json!({})
    };
    Ok(json!({
        "id": row.id, "name": row.name, "kind": row.kind, "config": row.config,
        "secrets": secrets_view(&row.kind, &secrets), "access": store.access(&row.id).await?,
        "projects": store.count_projects(&row.id).await?, "created_at": row.created_at,
        "created_by": row.created_by,
    }))
}

/// Every backend the caller may use.
pub(crate) async fn list_backends(state: &AppState, person: &str) -> Result<Value> {
    let store = registry(state)?;
    let admin = state.is_admin(person);
    let mut out = Vec::new();
    for row in store.usable_by(person, admin).await? {
        out.push(view(state, &store, &row, admin).await?);
    }
    Ok(json!({"backends": out}))
}

fn secrets_from(input: &Value) -> Value {
    let mut out = Map::new();
    // The Google token is never given by hand: it comes back from Google.
    for k in &SECRET_KEYS[..2] {
        if let Some(v) = input.get(k).and_then(Value::as_str) {
            out.insert((*k).into(), Value::String(v.trim().to_string()));
        }
    }
    Value::Object(out)
}

fn need_secrets(kind: &str, secrets: &Value) -> Result<()> {
    if kind == build::S3 {
        for k in build::secret_keys_of(kind) {
            if secrets.get(k).and_then(Value::as_str).is_none_or(str::is_empty) {
                return Err(ToolError::invalid_argument(format!(
                    "{k} is required for an s3 backend"
                )));
            }
        }
    }
    Ok(())
}

/// Creates a backend after testing it. `settings` carries the kind's fields and, for s3, the keys.
pub(crate) async fn create_backend(
    state: &AppState,
    person: &str,
    name: &str,
    kind: &str,
    settings: &Value,
    access: &[String],
) -> Result<Value> {
    state.require_admin(person)?;
    let store = registry(state)?;
    let name = build::valid_name(name)?;
    let kind = build::kind_of(kind)?;
    if kind == build::GDRIVE {
        if store.find(&name).await?.is_some() {
            return Err(ToolError::no_clobber(format!(
                "a storage backend named '{name}' already exists"
            )));
        }
        return begin_gdrive(state, person, &name, access, None).await;
    }
    let config = build::normalize(kind, settings)?;
    let secrets = secrets_from(settings);
    need_secrets(kind, &secrets)?;
    let row = BackendRow {
        id: format!("sb-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]),
        name,
        kind: kind.into(),
        config,
        created_at: now(),
        created_by: person.into(),
        has_secret: false,
    };
    build::probe(&row, &secrets, &state.config.drive).await?;
    store.insert(&row, &secrets, key(state)).await?;
    store.set_access(&row.id, access).await?;
    state.safety.record_activity(person, "storage.create", &row.name);
    let row =
        store.by_id(&row.id).await?.ok_or_else(|| ToolError::internal("backend not saved"))?;
    view(state, &store, &row, true).await
}

async fn found(store: &BackendStore, id_or_name: &str) -> Result<BackendRow> {
    store
        .find(id_or_name)
        .await?
        .ok_or_else(|| ToolError::not_found(format!("no storage backend '{id_or_name}'")))
}

/// Changes name and settings; blank secrets keep the stored ones. The result is tested again.
pub(crate) async fn update_backend(
    state: &AppState,
    person: &str,
    id_or_name: &str,
    name: Option<&str>,
    settings: &Value,
) -> Result<Value> {
    state.require_admin(person)?;
    let store = registry(state)?;
    let row = found(&store, id_or_name).await?;
    let name = match name {
        Some(n) => build::valid_name(n)?,
        None => row.name.clone(),
    };
    let mut merged = row.config.clone();
    if let (Some(m), Some(n)) = (merged.as_object_mut(), settings.as_object()) {
        for (k, v) in n {
            if !SECRET_KEYS.contains(&k.as_str()) {
                m.insert(k.clone(), v.clone());
            }
        }
    }
    let config = build::normalize(&row.kind, &merged)?;
    let new_secrets = secrets_from(settings);
    let mut all = store.secrets(&row.id, key(state)).await?;
    if let (Some(a), Some(n)) = (all.as_object_mut(), new_secrets.as_object()) {
        for (k, v) in n {
            if v.as_str().is_some_and(|s| !s.is_empty()) {
                a.insert(k.clone(), v.clone());
            }
        }
    }
    let probe_row = BackendRow { name: name.clone(), config: config.clone(), ..row.clone() };
    build::probe(&probe_row, &all, &state.config.drive).await?;
    store.update(&row.id, &name, &config, &new_secrets, key(state)).await?;
    state.safety.record_activity(person, "storage.update", &name);
    let row = found(&store, &row.id).await?;
    view(state, &store, &row, true).await
}

pub(crate) async fn delete_backend(
    state: &AppState,
    person: &str,
    id_or_name: &str,
) -> Result<Value> {
    state.require_admin(person)?;
    let store = registry(state)?;
    let row = found(&store, id_or_name).await?;
    let gone = store.delete(&row.id).await?;
    state.safety.record_activity(person, "storage.delete", &row.name);
    Ok(json!({"deleted": gone}))
}

/// Replaces the access list: person emails, or `*` for everyone.
pub(crate) async fn set_backend_access(
    state: &AppState,
    person: &str,
    id_or_name: &str,
    persons: &[String],
) -> Result<Value> {
    state.require_admin(person)?;
    let store = registry(state)?;
    let row = found(&store, id_or_name).await?;
    let list = store.set_access(&row.id, persons).await?;
    state.safety.record_activity(
        person,
        "storage.access",
        &format!("{}: {}", row.name, list.join(",")),
    );
    Ok(json!({"id": row.id, "name": row.name, "access": list}))
}

/// The backend a new project goes to. `requested` is a name or an identifier; with none, the
/// only backend the person may use is taken. Never returns a backend she may not use, and an
/// unlisted one answers exactly as a missing one.
pub(crate) async fn choose_backend(
    state: &AppState,
    person: &str,
    requested: Option<&str>,
) -> Result<Option<String>> {
    let Some(store) = state.stores.relational().backends() else { return Ok(None) };
    let admin = state.is_admin(person);
    let usable = store.usable_by(person, admin).await?;
    let wants = requested.map(str::trim).filter(|r| !r.is_empty());
    if wants.is_none()
        && !state.stores.relational().strict_backends()
        && store.list().await?.is_empty()
    {
        return Ok(None);
    }
    match requested.map(str::trim).filter(|r| !r.is_empty()) {
        Some(r) => usable
            .iter()
            .find(|b| b.id == r || b.name.eq_ignore_ascii_case(r))
            .map(|b| Some(b.id.clone()))
            .ok_or_else(|| {
                ToolError::not_found(format!("no storage backend '{r}' available to you"))
            }),
        None => match usable.as_slice() {
            [one] => Ok(Some(one.id.clone())),
            [] => Err(ToolError::invalid_argument(
                "no storage backend is available to you; ask an administrator to create one or to give you access",
            )),
            many => Err(ToolError::invalid_argument(format!(
                "choose a storage backend: {}",
                many.iter().map(|b| b.name.as_str()).collect::<Vec<_>>().join(", ")
            ))),
        },
    }
}

#[allow(dead_code)]
const _: &str = EVERYONE;

/// The flat fields of a tool call as the settings object the operations take; blank is absent.
pub(crate) fn settings_of(fields: &[(&str, &str)]) -> Value {
    let mut out = Map::new();
    for (k, v) in fields {
        if !v.trim().is_empty() {
            out.insert((*k).into(), Value::String((*v).trim().into()));
        }
    }
    Value::Object(out)
}

/// `a@x.io, b@y.io, *` as a list.
pub(crate) fn split_access(text: &str) -> Vec<String> {
    text.split([',', ';', '\n']).map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect()
}

/// Must equal the `#[tool]` descriptions in `mcp::server`, literals there.
#[cfg(test)]
pub(crate) const CREATE_STORAGE_BACKEND: &str = "Create a storage backend, kind local (dir), s3 (endpoint, access_key, secret_key; MinIO is an s3 endpoint) or gdrive, test it with a throwaway object, and give access to the listed people or * for everyone; a gdrive backend answers with a Google URL to open in a browser and is saved when Google returns; secrets are stored encrypted and never returned (platform admin only).";
#[cfg(test)]
pub(crate) const LIST_STORAGE_BACKENDS: &str = "List the storage backends the caller may use; a platform admin also sees settings, secret state, access list and project count.";
#[cfg(test)]
pub(crate) const UPDATE_STORAGE_BACKEND: &str = "Change a storage backend by name or id: rename it or change its settings; a blank field keeps the stored value and the result is tested again (platform admin only).";
#[cfg(test)]
pub(crate) const DELETE_STORAGE_BACKEND: &str = "Delete a storage backend by name or id, refused while a project uses it (platform admin only).";
#[cfg(test)]
pub(crate) const SET_STORAGE_BACKEND_ACCESS: &str = "Replace the access list of a storage backend: people emails separated by commas, or * for everyone; an empty list leaves it to the platform admin (platform admin only).";

#[cfg(test)]
pub(crate) fn register(reg: &mut crate::tools::registry_support::ToolRegistry) {
    use crate::tools::registry_support::{ToolSchema, handler};
    reg.add(
        ToolSchema::new("admin.create_storage_backend", CREATE_STORAGE_BACKEND)
            .req_str("name", "Name of the backend, unique without regard to case.")
            .req_str("kind", "local, s3 (minio is accepted as s3) or gdrive.")
            .opt_str("dir", "", "Local kind: folder that holds the files.")
            .opt_str("endpoint", "", "S3 kind: http or https address of the store.")
            .opt_str("region", "", "S3 kind: region; empty means us-east-1.")
            .opt_str(
                "bucket_prefix",
                "",
                "Prefix of the bucket of each project; empty keeps the default prefix.",
            )
            .opt_str("access_key", "", "S3 kind: access key, write only.")
            .opt_str("secret_key", "", "S3 kind: secret key, write only.")
            .opt_str(
                "access",
                "",
                "People allowed to use it: emails separated by commas, or * for everyone.",
            )
            .read_only(false)
            .destructive(false)
            .idempotent(false)
            .open_world(true),
        handler(|ctx, a| async move {
            let s = settings_of(&[
                ("dir", &a.opt_str("dir").unwrap_or_default()),
                ("endpoint", &a.opt_str("endpoint").unwrap_or_default()),
                ("region", &a.opt_str("region").unwrap_or_default()),
                ("bucket_prefix", &a.opt_str("bucket_prefix").unwrap_or_default()),
                ("access_key", &a.opt_str("access_key").unwrap_or_default()),
                ("secret_key", &a.opt_str("secret_key").unwrap_or_default()),
            ]);
            let access = split_access(&a.opt_str("access").unwrap_or_default());
            create_backend(&ctx.state, &ctx.person, &a.str("name")?, &a.str("kind")?, &s, &access)
                .await
        }),
    );
    reg.add(
        ToolSchema::new("admin.list_storage_backends", LIST_STORAGE_BACKENDS)
            .read_only(true)
            .idempotent(true)
            .open_world(false),
        handler(|ctx, _a| async move { list_backends(&ctx.state, &ctx.person).await }),
    );
    reg.add(
        ToolSchema::new("admin.update_storage_backend", UPDATE_STORAGE_BACKEND)
            .req_str("backend", "Name or id of the backend.")
            .opt_str("name", "", "New name; empty keeps it.")
            .opt_str("dir", "", "Local kind: folder; empty keeps it.")
            .opt_str("endpoint", "", "S3 kind: address; empty keeps it.")
            .opt_str("region", "", "S3 kind: region; empty keeps it.")
            .opt_str("bucket_prefix", "", "Bucket prefix; empty keeps it.")
            .opt_str("access_key", "", "S3 kind: new access key; empty keeps the stored one.")
            .opt_str("secret_key", "", "S3 kind: new secret key; empty keeps the stored one.")
            .read_only(false)
            .destructive(false)
            .idempotent(true)
            .open_world(true),
        handler(|ctx, a| async move {
            let s = settings_of(&[
                ("dir", &a.opt_str("dir").unwrap_or_default()),
                ("endpoint", &a.opt_str("endpoint").unwrap_or_default()),
                ("region", &a.opt_str("region").unwrap_or_default()),
                ("bucket_prefix", &a.opt_str("bucket_prefix").unwrap_or_default()),
                ("access_key", &a.opt_str("access_key").unwrap_or_default()),
                ("secret_key", &a.opt_str("secret_key").unwrap_or_default()),
            ]);
            let name = a.opt_str("name").unwrap_or_default();
            let name = Some(name.as_str()).filter(|n| !n.trim().is_empty());
            update_backend(&ctx.state, &ctx.person, &a.str("backend")?, name, &s).await
        }),
    );
    reg.add(
        ToolSchema::new("admin.delete_storage_backend", DELETE_STORAGE_BACKEND)
            .req_str("backend", "Name or id of the backend.")
            .read_only(false)
            .destructive(true)
            .idempotent(true)
            .open_world(true),
        handler(|ctx, a| async move {
            delete_backend(&ctx.state, &ctx.person, &a.str("backend")?).await
        }),
    );
    reg.add(
        ToolSchema::new("admin.set_storage_backend_access", SET_STORAGE_BACKEND_ACCESS)
            .req_str("backend", "Name or id of the backend.")
            .req_str(
                "access",
                "Emails separated by commas, or * for everyone; empty clears the list.",
            )
            .read_only(false)
            .destructive(false)
            .idempotent(true)
            .open_world(false),
        handler(|ctx, a| async move {
            set_backend_access(
                &ctx.state,
                &ctx.person,
                &a.str("backend")?,
                &split_access(&a.str("access")?),
            )
            .await
        }),
    );
}

/// `<public_base_url>/app/storage/gdrive/callback`: a tool call has no request host to trust.
fn gdrive_redirect(state: &AppState) -> Result<String> {
    let base = state.config.server.public_base_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err(ToolError::invalid_argument(
            "server.public_base_url must be set so Google knows where to return",
        ));
    }
    Ok(format!("{base}/app/storage/gdrive/callback"))
}

/// Starts connecting a Google Drive backend from a tool: the answer carries the Google URL.
pub(crate) async fn begin_gdrive(
    state: &AppState,
    person: &str,
    name: &str,
    access: &[String],
    reconnect: Option<String>,
) -> Result<Value> {
    let redirect = gdrive_redirect(state)?;
    let url = begin_gdrive_at(state, person, name, access, reconnect, &redirect, true)?;
    Ok(json!({"pending": true, "url": url, "expires_in_seconds": 600, "redirect_uri": redirect}))
}

/// The same from a browser, with the redirect address of the request.
pub(crate) fn begin_gdrive_at(
    state: &AppState,
    person: &str,
    name: &str,
    access: &[String],
    reconnect: Option<String>,
    redirect: &str,
    via_api: bool,
) -> Result<String> {
    state.require_admin(person)?;
    if !state.config.drive.enabled {
        return Err(ToolError::not_supported(
            "Google Drive is not enabled: set the Google client in Settings, section Google Drive",
        ));
    }
    let google = crate::drive::google::Google::new(&state.config.drive)
        .map_err(|f| ToolError::invalid_argument(f.text()))?;
    let token = crate::storage::backends::connect::begin(person, name, access, reconnect, via_api)
        .ok_or_else(|| ToolError::invalid_argument("too many Google connections in progress"))?;
    Ok(google.authorize_url_scope(redirect, &token, crate::drive::google::STORAGE_SCOPE))
}

/// The return from Google: trades the code, makes the root folder, tests the store and saves
/// the backend (or replaces the token of the one being reconnected).
pub(crate) async fn finish_gdrive(
    state: &AppState,
    session: Option<&str>,
    code: &str,
    st: &str,
    redirect: &str,
) -> Result<Value> {
    use crate::drive::google::{Failure, Google};
    let pending = crate::storage::backends::connect::take(st, session).ok_or_else(|| {
        ToolError::forbidden("the Google connection expired or was not started here")
    })?;
    state.require_admin(&pending.person)?;
    let store = registry(state)?;
    let fail = |f: Failure| ToolError::invalid_argument(f.text());
    let google = Google::new(&state.config.drive).map_err(fail)?;
    let tokens = google.exchange(code, redirect).await.map_err(fail)?;
    let refresh = tokens.refresh.ok_or_else(|| {
        ToolError::invalid_argument(
            "Google gave no refresh token; remove the app in your Google account permissions and connect again",
        )
    })?;
    let secrets = json!({"refresh_token": refresh});
    let existing = match &pending.reconnect {
        Some(id) => Some(found(&store, id).await?),
        None => None,
    };
    let (root, fresh_root) = match existing
        .as_ref()
        .and_then(|r| r.config["root_id"].as_str())
        .filter(|r| !r.is_empty())
    {
        Some(r) => (r.to_string(), false),
        None => {
            (google.create_folder(&tokens.access, "fsa blobs", "root").await.map_err(fail)?, true)
        }
    };
    let base = BackendRow {
        id: existing.as_ref().map_or_else(
            || format!("sb-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]),
            |r| r.id.clone(),
        ),
        name: existing.as_ref().map_or_else(|| pending.name.clone(), |r| r.name.clone()),
        kind: build::GDRIVE.into(),
        config: build::normalize(build::GDRIVE, &json!({"root_id": root}))?,
        created_at: now(),
        created_by: pending.person.clone(),
        has_secret: false,
    };
    if let Err(e) = build::probe(&base, &secrets, &state.config.drive).await {
        if fresh_root {
            google.delete(&tokens.access, &root).await;
        }
        return Err(e);
    }
    match existing {
        Some(old) => {
            store.update(&old.id, &old.name, &base.config, &secrets, key(state)).await?;
            state.safety.record_activity(&pending.person, "storage.reconnect", &old.name);
        }
        None => {
            if let Err(e) = store.insert(&base, &secrets, key(state)).await {
                if fresh_root {
                    google.delete(&tokens.access, &root).await;
                }
                return Err(e);
            }
            store.set_access(&base.id, &pending.access).await?;
            state.safety.record_activity(&pending.person, "storage.create", &base.name);
        }
    }
    let row = found(&store, &base.id).await?;
    view(state, &store, &row, true).await
}

/// Starts connecting an existing Google Drive backend again (a revoked or replaced token).
pub(crate) async fn reconnect_backend(
    state: &AppState,
    person: &str,
    id_or_name: &str,
) -> Result<Value> {
    state.require_admin(person)?;
    let store = registry(state)?;
    let row = found(&store, id_or_name).await?;
    if row.kind != build::GDRIVE {
        return Err(ToolError::invalid_argument(
            "only a Google Drive backend is connected to an account",
        ));
    }
    begin_gdrive(state, person, &row.name, &[], Some(row.id)).await
}

#[cfg(test)]
pub(crate) const RECONNECT_STORAGE_BACKEND: &str = "Start connecting a Google Drive storage backend again, after its token was revoked: returns the Google consent URL to open in a browser, valid ten minutes (platform admin only).";

#[cfg(test)]
pub(crate) fn register_reconnect(reg: &mut crate::tools::registry_support::ToolRegistry) {
    use crate::tools::registry_support::{ToolSchema, handler};
    reg.add(
        ToolSchema::new("admin.reconnect_storage_backend", RECONNECT_STORAGE_BACKEND)
            .req_str("backend", "Name or id of the backend.")
            .read_only(false)
            .destructive(false)
            .idempotent(false)
            .open_world(true),
        handler(|ctx, a| async move {
            reconnect_backend(&ctx.state, &ctx.person, &a.str("backend")?).await
        }),
    );
}
