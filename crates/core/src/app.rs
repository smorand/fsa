//! Server assembly: shared state, the `/health` probe and the MCP endpoint.
//!
//! The MCP endpoint (US-0008) is `rmcp`'s own `StreamableHttpService`, wired
//! with `LocalSessionManager` and `legacy_session_mode: true` (the pairing
//! recorded in
//! `specs/SPEC-0013_.../drift/2026-10-03_00-38-28.md`, corrected again in
//! `drift/2026-10-03_02-50-09.md`): under that configuration `initialize` is
//! mandatory, a bare pre-`initialize` call gets HTTP 400 (422 up to rmcp 3.5) with a plain-text
//! body `"Bad Request: Session ID is required"` (it contained `"initialize"` up to 3.5) (not the hand-rolled transport's JSON-RPC
//! envelope), and an established session answers a plain tool call with
//! `text/event-stream`, same framing as before. Identity verification still
//! happens in front of `rmcp`, as an axum middleware guarding only the MCP
//! route, so the 401 shape is unchanged and `rmcp` never sees an
//! unauthenticated request. The resolved person is threaded into the
//! `McpServer` built for each new session through a task-local, because
//! `rmcp`'s session factory (`Fn() -> Result<S, io::Error>`) takes no
//! arguments: the middleware runs the whole request, including session
//! creation, inside `CURRENT_PERSON.scope(..)`.
//!
//! `rmcp`'s DNS-rebinding guard requires a `Host` header (or URI authority)
//! on every request reaching the service, including loopback-only test
//! traffic; `app::build` leaves the default (`localhost`, `127.0.0.1`,
//! `::1`) in place, so a caller/test without a real `Host` header must set
//! one explicitly.
//!
//! Unauthenticated 401 shape, unchanged:
//! `application/json`, `{"error":"ERR_UNAUTHENTICATED","detail":"..."}`

use crate::config::ServerConfig;
use crate::errors::ToolError;
use crate::identity::IdentityResolver;
use crate::logging;
use crate::safety::SafetyManager;
use crate::state::AppState;
use crate::storage::StoreManager;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde_json::{Value, json};
use std::sync::Arc;

tokio::task_local! {
    /// The bearer-verified identity for the in-flight MCP request, set by
    /// [`mcp_auth`] around the whole request (including `rmcp` session
    /// creation), read by the `McpServer` session factory below. `rmcp`'s
    /// service factory takes no arguments, so this is how the identity this
    /// crate already verified reaches the `McpServer` it builds per session.
    static CURRENT_PERSON: String;
}

/// Version reported by `/health` and by `initialize`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Assemble the shared state and the router.
///
/// The admin store is connected here (the C# does it on `ApplicationStarted`) so
/// that a bad database path fails the boot rather than the first request.
pub async fn build(config: ServerConfig) -> anyhow::Result<Router> {
    let (router, _state) = build_with_state(config).await?;
    Ok(router)
}

/// Same as [`build`], but also returns the shared [`AppState`] so [`serve`] can
/// spawn the purge background loop (SPEC-0014 FR-NEW-009) against the exact
/// stores/admin/safety the router itself uses, without a second connection pool.
pub(crate) async fn build_with_state(
    config: ServerConfig,
) -> anyhow::Result<(Router, Arc<AppState>)> {
    build_with_env(config, &|name| std::env::var(name).ok()).await
}

/// The master key of the registry secrets (SPEC-0102 DEC-003). A key that is
/// present but malformed stops the start with the cipher's own words, so the
/// operator reads `FSA_TOKEN_KEY must be valid base64.` rather than an error
/// code, whether or not the git token store is enabled.
pub(crate) fn boot_master_key(
    env: &dyn Fn(&str) -> Option<String>,
) -> anyhow::Result<Option<[u8; 32]>> {
    crate::settings::secrets::master_key_with(env).map_err(|e| anyhow::anyhow!(e.message))
}

/// Opens the administration database. A failure says which database could not be reached and
/// where, never the password (SPEC-0119 FR-NEW-012); the driver's own text stays out of it.
async fn open_admin(
    config: &ServerConfig,
    relational: &crate::storage::RelationalRegistry,
) -> anyhow::Result<Arc<dyn crate::storage::traits::AdminBackend>> {
    let opened = async {
        let admin = crate::storage::build_admin_store(config, relational).await?;
        admin.connect().await?;
        Ok::<_, crate::errors::ToolError>(admin)
    }
    .await;
    opened.map_err(|e| {
        let a = &config.infra.admin;
        if a.backend == crate::config::backend::POSTGRES {
            let place = url::Url::parse(a.dsn.expose()).ok().and_then(|u| {
                let host = u.host_str()?.to_string();
                Some(format!("{host}:{}", u.port().unwrap_or(5432)))
            });
            match place {
                Some(p) => anyhow::anyhow!("cannot reach the postgres database at {p}"),
                None => anyhow::anyhow!("cannot reach the postgres database"),
            }
        } else {
            tracing::warn!(error = %e.message, "the admin database could not be opened");
            anyhow::anyhow!("cannot open the sqlite database {}", config.admin_db_path().display())
        }
    })
}

/// [`build_with_state`] reading the environment through `env`, so a test can
/// give the master key without touching the process environment.
pub(crate) async fn build_with_env(
    config: ServerConfig,
    env: &(dyn Fn(&str) -> Option<String> + Sync),
) -> anyhow::Result<(Router, Arc<AppState>)> {
    build_with_install(config, env, None, None).await
}

/// [`build_with_env`] for an install start (SPEC-0119): `install` carries the default key file,
/// `port` replaces the port once the stored settings are applied.
pub(crate) async fn build_with_install(
    config: ServerConfig,
    env: &(dyn Fn(&str) -> Option<String> + Sync),
    install: Option<&crate::install::Install>,
    port: Option<u16>,
) -> anyhow::Result<(Router, Arc<AppState>)> {
    let config = Arc::new(config);

    // One registry for the whole process, so the ACL store, every volume and the
    // git index reuse one connection pool per DSN. It is threaded explicitly into
    // every consumer: a second registry would open `max_connections` again, so the
    // process would exceed the single number the operator configured.
    let relational = Arc::new(crate::storage::RelationalRegistry::new());
    // The key file is looked at before the database opens (a refused file stops here and
    // nothing is created), and a missing one is created after it (SPEC-0119 DEC-003).
    let default_key = install.map(crate::install::Install::key_path);
    let key_file = crate::install::key::pending(env, default_key.as_deref())?;
    let admin = open_admin(&config, &relational).await?;
    let master_key = match key_file {
        None => boot_master_key(env)?,
        Some(pending) => {
            let opened = pending.finish(admin.as_ref(), env).await?;
            for note in &opened.notes {
                eprintln!("{note}");
            }
            Some(opened.key)
        }
    };
    admin.set_master_key(master_key);
    relational.set_master_key(master_key);
    // The stored settings replace their sections, and a YAML start seeds what
    // is not stored yet (SPEC-0114); everything below reads the result.
    let mut applied =
        crate::settings::server_settings_boot::apply((*config).clone(), admin.as_ref(), master_key)
            .await?;
    // The option wins over a stored or configured port (SPEC-0119 DEC-006).
    if let Some(port) = port {
        applied.server.port = port;
    }
    let config = Arc::new(applied);

    let stores = Arc::new(StoreManager::new(config.clone(), relational.clone()));
    // Reported once per start, before the first purge cycle (SPEC-0119 FR-NEW-014).
    for line in crate::install::volumes::warn_old(&config, admin.as_ref(), &stores).await {
        eprintln!("{line}");
    }
    let safety = Arc::new(SafetyManager::new(config.safety.clone()));
    // Every write admission reads the project's storage limit here (SPEC-0020).
    safety.attach_limits(admin.clone());
    // Every audit entry also reaches the persistent activity log (SPEC-0133 FR-1); the
    // writer is flushed after the server drains, below.
    if let Some(store) = admin.activity() {
        let writer = crate::activity::ActivityWriter::new(store, crate::activity::QUEUE_CAP);
        // Detached on purpose: it ends with the runtime, and the stop path flushes.
        drop(writer.spawn());
        safety.attach_activity(writer);
    }
    let identity = Arc::new(IdentityResolver::new(&config.auth));
    // A configured algorithm this build cannot verify would otherwise be ignored in
    // silence, leaving the operator believing a policy is in force when it is not.
    if !identity.unsupported_algorithms().is_empty() {
        tracing::warn!(
            unsupported = ?identity.unsupported_algorithms(),
            accepted = ?identity.accepted_algorithms(),
            "auth.jwt.algorithms lists entries this build cannot verify, they are ignored"
        );
    }

    let mcp_path = config.server.mcp_path.clone();
    // Also judged for a configuration given directly, so no path reaches the router
    // that would make it panic (SPEC-0116 FR-NEW-046).
    config.check_mcp_path().map_err(|e| anyhow::anyhow!(e.message))?;

    // Built once, here, so the api mode's HTTP client and its connection pool are
    // reused across conversions instead of rebuilt per call.
    let doc_service = crate::docs::service::from_config(&config.doc_service)?;

    // Build the search backend when enabled. None when search.enabled = false.
    // A dedicated HTTP client for embedding calls is built once here so its
    // connection pool is reused across all index and query operations.
    let search_http_client = Arc::new(reqwest::Client::new());
    // The default text embedding model of the registry, else the YAML block, read
    // on every embedding call (SPEC-0102 DEC-007).
    let targets = Arc::new(crate::settings::RegistryTargets {
        admin: admin.clone(),
        fallback: config.search.embedding.clone(),
    });
    let search = crate::search::build_backend(&config, &relational, search_http_client, targets)
        .await
        .map_err(|e| anyhow::anyhow!("search backend failed to start: {e}"))?;
    // The write hooks reach the rebuild scheduler through this decorator
    // (SPEC-0100 DEC-014); an admin store without a job table keeps the engine bare.
    let search = match (search, admin.derived_jobs()) {
        (Some(engine), Some(jobs)) => Some(Arc::new(crate::search::ScheduledBackend::new(
            engine,
            jobs,
            stores.clone(),
            config.search.settle_delay(),
            config.search.chunking(),
        )) as Arc<dyn crate::search::SearchBackend>),
        (search, _) => search,
    };
    // Waiting rebuilds survive the restart and interrupted ones are ended and
    // queued again (SPEC-0100 DEC-020); a failure stops the boot.
    if let Some(scheduler) = search.as_ref().and_then(|s| s.scheduler()) {
        admin.set_project_gone_hook(scheduler.project_hook());
    }

    // The sets of a soft deleted project go whatever the index mode and even
    // without a scheduler (SPEC-0101 FR-NEW-025).
    admin.set_project_deleted_hook(crate::chunking::ChunkStore::project_deleted_hook(
        stores.clone(),
    ));

    let state = Arc::new(AppState {
        config,
        admin,
        stores,
        safety,
        identity,
        editors: Arc::new(crate::tools::editor::EditorRegistry::new()),
        doc_service,
        search,
    });

    if let Some(runs) = state.admin.backup_runs() {
        runs.fail_interrupted().await.map_err(|e| anyhow::anyhow!(e.message))?;
    }

    // SPEC-0138 R5: an install made before the registry keeps its projects on a backend called
    // `default`, built once from `infra.blob`.
    if let Some(backends) = state.stores.relational().backends() {
        let moved = crate::storage::backends::legacy::migrate_legacy(
            &state.config,
            &backends,
            state.stores.relational().master_key(),
        )
        .await
        .map_err(|e| anyhow::anyhow!(e.message))?;
        if moved.projects > 0 {
            tracing::info!(
                projects = moved.projects,
                "projects attached to the default storage backend"
            );
        }
    }

    // The conversion host first, then the recovery: a recovered job that is due
    // at once finds its host (SPEC-0113 AUTO-035). A failure stops the boot.
    crate::search::derived::conversion::attach(&state);
    // SPEC-0130 FR-7: converted text lives in the metadata, the old `.md` files
    // go once. The records are the work list, so a rerun finds nothing.
    crate::companion_migration::run(&state).await;
    // Runs only while a doco conversion is pending (SPEC-0127 FR-6).
    crate::conversion_poller::spawn(&state);
    if let Some(scheduler) = state.search.as_ref().and_then(|s| s.scheduler()) {
        scheduler.recover().await.map_err(|e| anyhow::anyhow!("rebuild recovery failed: {e}"))?;
        // A recalculation the restart cut short starts again (SPEC-0108 FR-NEW-016).
        scheduler.resume_vectors().await;
    }

    let mcp_service = build_mcp_service(state.clone());
    let mcp_router = Router::new()
        .nest_service(&mcp_path, mcp_service)
        .layer(middleware::from_fn_with_state(state.clone(), mcp_auth));

    let mut router = Router::new()
        .route("/health", get(health))
        .merge(mcp_router)
        .with_state(state.clone())
        .merge(crate::app_shell::assets::router())
        .merge(crate::deleted_projects_screen::router(state.clone()))
        .merge(crate::drive_screen::router(state.clone()))
        .merge(crate::sharepoint_screen::router(state.clone()))
        .merge(crate::storage_screen::router(state.clone()))
        .merge(crate::models_screen::router(state.clone()))
        .merge(crate::settings_screen::router(state.clone()))
        .merge(crate::file_metadata_screen::router(state.clone()))
        .merge(crate::converters_screen::router(state.clone()))
        .merge(crate::trash_screen::router(state.clone()))
        .merge(crate::projects_screen::router(state.clone()))
        .merge(crate::accounts::pages::router(state.clone()))
        // Outside the api.enabled gate: a link minted over MCP must stay
        // downloadable on an MCP only deployment (SPEC-0012 FR-NEW-009b).
        .merge(crate::exports::router(state.clone()));

    // SPEC-0146 FR-3: RFC 9728 Protected Resource Metadata when OIDC is enabled.
    if state.config.auth.oidc.enabled {
        let meta = protected_resource_metadata(&state.config);
        router = router.merge(scm_auth::protected_resource_router(meta.clone()));
        let shared = Arc::new(meta);
        let serve_scoped = {
            let shared = Arc::clone(&shared);
            move || {
                let shared = Arc::clone(&shared);
                async move {
                    let mut headers = HeaderMap::new();
                    headers.insert(
                        header::CACHE_CONTROL,
                        axum::http::HeaderValue::from_static("public, max-age=300"),
                    );
                    (StatusCode::OK, headers, Json((*shared).clone()))
                }
            }
        };
        let mcp_scoped = format!(
            "{}{}",
            scm_auth::PROTECTED_RESOURCE_WELL_KNOWN_PATH,
            state.config.server.mcp_path
        );
        router = router.route(&mcp_scoped, get(serve_scoped.clone()));
        let default_scoped = format!("{}/mcp", scm_auth::PROTECTED_RESOURCE_WELL_KNOWN_PATH);
        if mcp_scoped != default_scoped {
            router = router.route(&default_scoped, get(serve_scoped));
        }
    }

    // The REST data plane and its OpenAPI surface are opt-out via config, matching
    // the C#: with `api.enabled: false` the server is MCP only and both 404.
    if state.config.api.enabled {
        router = router
            .merge(crate::api::router(state.clone()))
            .merge(crate::api::openapi_router(state.clone()));
    }

    // Git HTTP smart protocol, only when the subsystem is enabled. The tools and
    // these routes must share one repository store so they share the write locks.
    if state.config.git.enabled {
        // Same registry as the metadata and ACL stores, so enabling git does not
        // silently double the connection count.
        let git_store = crate::git::GitRepoStore::shared(
            state.config.clone(),
            state.stores.relational().clone(),
        );
        router = router.merge(crate::git::http::router(state.clone(), git_store));

        // The token screen (FR-NEW-046): registered only when git is enabled, so a
        // server without the subsystem does not expose a screen for it.
        router = router.merge(crate::token_screen::router(state.clone()));
    }

    // The local accounts: the list of active administrators the synchronous checks read,
    // then the layer that turns a session cookie into a person on every door (SPEC-0120).
    if let Some(accounts) = crate::accounts::engine::Accounts::for_state(&state) {
        accounts.refresh_admins().await.map_err(|e| anyhow::anyhow!(e.message))?;
        state.identity.local().set_require_mfa(state.config.auth.require_mfa);
    }
    let router = router.layer(middleware::from_fn_with_state(
        state.clone(),
        crate::accounts::layer::session_layer,
    ));
    Ok((router, state))
}

/// Bind and serve until Ctrl+C, running the purge background loop (FR-NEW-009)
/// alongside it for the whole lifetime of the process.
pub async fn serve(config: ServerConfig) -> anyhow::Result<()> {
    serve_with_env(config, Arc::new(|name| std::env::var(name).ok()), None).await
}

/// The start banner (SPEC-0116 FR-NEW-021): the address in force once the stored
/// settings are applied, and where the configuration came from.
pub fn banner_line(version: &str, config: &ServerConfig, origin: Option<&str>) -> String {
    format!(
        "Serving fsa {version} on {}:{} (config={})",
        config.server.host,
        config.server.port,
        origin.unwrap_or("none, settings from the database")
    )
}

/// The refusal to serve with no key anywhere (SPEC-0116 FR-NEW-011).
pub const NO_AUTH_KEY: &str = "no auth key is configured: store auth.jwt.public_keys or set auth.jwt.public_key_path (a first start from a YAML file imports them)";

/// The environment a start reads through, shared with the task that serves.
pub type EnvFn = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// [`serve`] reading the environment through `env` and naming where the configuration
/// came from. The address, the banner and the key check come from the configuration
/// the stored settings produced, so a stored address is the one listened on.
pub async fn serve_with_env(
    config: ServerConfig,
    env: EnvFn,
    origin: Option<String>,
) -> anyhow::Result<()> {
    serve_with_install(config, env, origin, None, None).await
}

/// [`serve_with_env`] for a start that may be an install start (SPEC-0119): `install` is set
/// when no configuration file was found (the data folder is held, created private, and the
/// start may serve with no administrator yet), `port` is the `--port` option.
pub async fn serve_with_install(
    config: ServerConfig,
    env: EnvFn,
    origin: Option<String>,
    install: Option<crate::install::Install>,
    port: Option<u16>,
) -> anyhow::Result<()> {
    // Held for the whole life of the server; dropped (and released) when this function ends.
    let _hold = install.as_ref().map(crate::install::Install::take_hold).transpose()?;
    let (app, state) = build_with_install(config, &*env, install.as_ref(), port).await?;
    eprintln!("{}", banner_line(VERSION, &state.config, origin.as_deref()));
    if let Some(install) = &install {
        eprintln!("data folder: {}", install.data_dir.display());
        match crate::install::key::plan(&*env, Some(&install.key_path())) {
            Some(plan) => eprintln!("key file: {}", plan.path.display()),
            None => eprintln!("key file: none (FSA_TOKEN_KEY is used)"),
        }
    }
    if !state.config.auth.holds_key() && !state.config.auth.oidc.enabled {
        if install.is_none() {
            anyhow::bail!(NO_AUTH_KEY);
        }
        eprintln!("setup pending: no administrator exists yet");
    }
    let addr = format!("{}:{}", state.config.server.host, state.config.server.port);
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .map_err(|e| anyhow::anyhow!("cannot bind {addr}: {e}"))?;
    // The one line that carries the setup code, after the bind so the page address is real.
    crate::accounts::announce_setup(&state, &mut std::io::stdout(), &format!("http://{addr}"))
        .await;

    let (purge_stop, purge_stop_rx) = tokio::sync::oneshot::channel();
    let state_for_stop = state.clone();
    let (backup_stop, backup_stop_rx) = tokio::sync::oneshot::channel();
    let backup_handle = crate::backup::service::spawn_loop(state.clone(), backup_stop_rx);
    let (drive_stop, drive_stop_rx) = tokio::sync::oneshot::channel();
    let drive_handle = crate::drive::service::spawn_loop(state.clone(), drive_stop_rx);
    let purge_handle = spawn_purge_loop(state, purge_stop_rx);

    axum::serve(listener, app.into_make_service_with_connect_info::<std::net::SocketAddr>())
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    // Same cancellation intent as `shutdown_signal` above: tell the loop to stop,
    // then wait for it, bounded, so the process never exits with the task still
    // mid-cycle. A send failure means the loop already exited on its own.
    // The rebuild dispatcher stops with the server; job rows stay for the next start.
    if let Some(scheduler) = state_for_stop.search.as_ref().and_then(|s| s.scheduler()) {
        scheduler.stop();
    }
    let _ = purge_stop.send(());
    // A backup cut short here is recorded as failed at the next start.
    let _ = backup_stop.send(());
    backup_handle.abort();
    let _ = drive_stop.send(());
    drive_handle.abort();
    state_for_stop.safety.flush_activity().await;
    if tokio::time::timeout(std::time::Duration::from_secs(10), purge_handle).await.is_err() {
        tracing::warn!("purge loop did not stop within the shutdown grace period");
    }
    Ok(())
}

/// Detached background task (FR-NEW-009): wakes every `safety.purge_interval_secs`
/// (floored to 1s, matching `tokio::time::interval`'s own requirement that its
/// period be non-zero) and runs the FR-NEW-007/FR-NEW-008 sweep across every
/// project, then the FR-NEW-012 grace sweep (US-0008's hook, see `purge.rs`).
/// A cycle failure is logged and never stops the loop; the next tick tries again.
fn spawn_purge_loop(
    state: Arc<AppState>,
    mut stop: tokio::sync::oneshot::Receiver<()>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let secs = state.config.safety.purge_interval_secs.max(1) as u64;
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(secs));
        loop {
            tokio::select! {
                _ = &mut stop => {
                    tracing::info!("purge loop: shutdown signal received, exiting");
                    break;
                }
                _ = ticker.tick() => {
                    match crate::purge::run_cycle(
                        &state.stores,
                        state.admin.as_ref(),
                        &state.safety,
                        state.search.as_ref(),
                    )
                    .await
                    {
                        Ok(summary) => tracing::info!(
                            files_purged = summary.files_purged,
                            projects_soft_deleted = summary.projects_soft_deleted,
                            orphan_blobs_swept = summary.orphan_blobs_swept,
                            orphan_bytes_swept = summary.orphan_bytes_swept,
                            orphan_breakers_tripped = summary.orphan_breakers_tripped,
                            "purge loop: cycle complete"
                        ),
                        Err(e) => tracing::warn!(error = %e, "purge loop: cycle failed"),
                    }
                    if let Err(e) =
                        crate::purge::sweep_grace_period(&state.stores, state.admin.as_ref(), &state.config, state.search.as_ref())
                            .await
                    {
                        tracing::warn!(error = %e, "purge loop: grace sweep failed");
                    }
                }
            }
        }
    })
}

/// Resolve on Ctrl+C or SIGTERM so in flight requests finish before the process
/// exits. SIGTERM matters because that is what a container runtime sends, and the
/// C# host drains on it too.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            // Without a SIGTERM handler, Ctrl+C is still honoured.
            Err(e) => {
                tracing::warn!("cannot install the SIGTERM handler: {e}");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
    tracing::info!("shutdown signal received, draining");
}

/// RFC 9728 Protected Resource Metadata advertised when `auth.oidc.enabled` is true.
fn protected_resource_metadata(config: &ServerConfig) -> scm_auth::ProtectedResourceMetadata {
    let base = config.server.public_base_url.trim().trim_end_matches('/');
    let mcp = config.server.mcp_path.trim();
    let resource = if !base.is_empty() {
        format!("{base}{mcp}")
    } else if !config.auth.oidc.audience.trim().is_empty() {
        config.auth.oidc.audience.trim().to_string()
    } else {
        mcp.to_string()
    };
    let issuer = config.auth.oidc.issuer_url.trim().trim_end_matches('/').to_string();
    let mut scopes: Vec<String> = ["openid", "email", "fsa:read", "fsa:write", "fsa:admin"]
        .into_iter()
        .map(String::from)
        .collect();
    for s in &config.auth.oidc.required_scopes {
        let trimmed = s.trim();
        if !trimmed.is_empty() && !scopes.iter().any(|x| x == trimmed) {
            scopes.push(trimmed.to_string());
        }
    }
    scm_auth::ProtectedResourceMetadata::new(resource, vec![issuer]).with_scopes(scopes)
}

/// Unauthenticated liveness probe. Shape matches the C# `/health` exactly.
async fn health() -> Json<Value> {
    Json(json!({"status": "ok", "version": VERSION}))
}

/// Build the `rmcp` streamable HTTP service that answers the MCP route.
///
/// `LocalSessionManager` + `legacy_session_mode: true` is the pairing that
/// actually makes `initialize` mandatory in `rmcp` 3.5.0 (see the module
/// doc); the service factory reads the identity [`mcp_auth`] stashed in
/// [`CURRENT_PERSON`] for the request that is creating this session.
fn build_mcp_service(
    state: Arc<AppState>,
) -> StreamableHttpService<crate::mcp::server::McpServer, LocalSessionManager> {
    let state_public_base = state.config.server.public_base_url.clone();
    let factory = move || {
        let person = CURRENT_PERSON.with(Clone::clone);
        Ok(crate::mcp::server::McpServer::new(state.clone(), person))
    };
    let mut config = StreamableHttpServerConfig::default();
    config.legacy_session_mode = true;
    config.allowed_hosts = mcp_allowed_hosts(&state_public_base);
    StreamableHttpService::new(factory, Arc::new(LocalSessionManager::default()), config)
}

/// The `Host` values the MCP route accepts. `rmcp` knows only the loopback names by default, which
/// refuses every call that reaches the server under its public address ("Forbidden: Host header
/// is not allowed"); the host of `server.public_base_url` is added, with and without its port.
/// The bearer token is the access control, this list is the guard against DNS rebinding.
pub(crate) fn mcp_allowed_hosts(public_base_url: &str) -> Vec<String> {
    let mut hosts: Vec<String> = ["localhost", "127.0.0.1", "::1"].map(String::from).to_vec();
    if let Ok(url) = url::Url::parse(public_base_url.trim())
        && let Some(host) = url.host_str()
    {
        hosts.push(host.to_string());
        if let Some(port) = url.port() {
            hosts.push(format!("{host}:{port}"));
        }
    }
    hosts
}

/// Identity gate in front of the `rmcp` MCP route.
///
/// `rmcp`'s session factory takes no request data, so the person this
/// middleware resolves is handed to the rest of the request (including a
/// fresh session's `McpServer::new`) through the [`CURRENT_PERSON`] task
/// local, scoped around `next.run(..)`.
async fn mcp_auth(State(state): State<Arc<AppState>>, request: Request, next: Next) -> Response {
    let person = match resolve_person(&state.identity, request.headers()) {
        Ok(p) => p,
        Err(e) => {
            logging::log_unauthenticated(&state.config.server.mcp_path, &e);
            return unauthorized(&e);
        }
    };
    CURRENT_PERSON.scope(person, next.run(request)).await
}

/// Verify the bearer using the axum header map.
fn resolve_person(resolver: &IdentityResolver, headers: &HeaderMap) -> crate::Result<String> {
    resolver
        .resolve(|name| headers.get(name).and_then(|v| v.to_str().ok()).map(str::to_string))
        // The token wins; a valid local session is the next rung (SPEC-0120).
        .or_else(|e| crate::accounts::layer::local_person(headers).ok_or(e))
}

/// The C# 401 body: `{"error":"ERR_UNAUTHENTICATED","detail":"<message>"}`.
fn unauthorized(err: &ToolError) -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(header::CONTENT_TYPE, "application/json")],
        serde_json::to_string(&json!({"error": err.code, "detail": err.message}))
            .unwrap_or_else(|_| r#"{"error":"ERR_UNAUTHENTICATED"}"#.to_string()),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys;
    use axum::body::to_bytes;
    use axum::http::Request;
    use tower::ServiceExt;

    /// A config wired to a throwaway state root plus a fresh keypair.
    fn test_setup(root: &std::path::Path) -> (ServerConfig, String) {
        let (key_path, pub_path) = keys::write_keypair(root.join("keys")).unwrap();
        let token = keys::mint_token_from_file(
            &key_path,
            "me@test.com",
            keys::DEFAULT_ISSUER,
            keys::DEFAULT_CLAIM,
            3600,
        )
        .unwrap();
        let mut c = ServerConfig::default();
        c.auth.jwt.public_key_path = pub_path.display().to_string();
        c.infra.meta.dir = root.join("volumes").display().to_string();
        c.infra.blob.dir = root.join("blobs").display().to_string();
        c.infra.admin.path = root.join("admin.db").display().to_string();
        (c, token)
    }

    async fn body_string(r: Response) -> String {
        let b = to_bytes(r.into_body(), usize::MAX).await.unwrap();
        String::from_utf8(b.to_vec()).unwrap()
    }

    /// Opens the same admin db `state.stores`'s pool cache already points at,
    /// as the concrete store, rather than minting a second registry (a text-grep
    /// composition-root guard in `storage::tests` would flag that as a second
    /// pool). Needed only because `admin.set_purge_config` is US-0009, not
    /// implemented yet, so seeding a purge config has no path through
    /// `AdminBackend`.
    async fn seeded_admin(state: &AppState) -> crate::storage::admin::RelationalAdminStore {
        let db =
            crate::storage::open_admin_db(&state.config, state.stores.relational()).await.unwrap();
        crate::storage::admin::RelationalAdminStore::new(db)
    }

    #[tokio::test]
    async fn e2e_new_077_the_loop_performs_real_work_on_its_own_timer() {
        let d = tempfile::tempdir().unwrap();
        let (mut c, _t) = test_setup(d.path());
        c.safety.purge_interval_secs = 1;

        let (_router, state) = build_with_state(c).await.unwrap();
        let seed = seeded_admin(&state).await;
        crate::storage::traits::AdminBackend::create_project(&seed, "stale-proj", "owner@t.c")
            .await
            .unwrap();
        seed.seed_purge_config_for_test("stale-proj", true, true, Some(0), Some(0)).await.unwrap();

        let client = state.stores.client("stale-proj").await.unwrap();
        client.write_text_atomic("/old.txt", "data").await.unwrap();

        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
        let handle = spawn_purge_loop(state.clone(), stop_rx);

        tokio::time::sleep(std::time::Duration::from_millis(2500)).await;

        assert!(
            !client.exists("/old.txt").await.unwrap(),
            "the loop's own timer must have trashed the stale file by now"
        );
        assert!(
            seed.deleted_at_for_test("stale-proj").await.unwrap().is_some(),
            "the loop's own timer must have soft-deleted the stale project by now"
        );

        let _ = stop_tx.send(());
        tokio::time::timeout(std::time::Duration::from_secs(5), handle).await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn e2e_new_078_graceful_shutdown_joins_within_a_bounded_timeout() {
        let d = tempfile::tempdir().unwrap();
        let (mut c, _t) = test_setup(d.path());
        c.safety.purge_interval_secs = 1;
        let (_router, state) = build_with_state(c).await.unwrap();

        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
        let handle = spawn_purge_loop(state, stop_rx);
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let _ = stop_tx.send(());

        let result = tokio::time::timeout(std::time::Duration::from_secs(5), handle).await;
        assert!(result.is_ok(), "the loop task must join within the bounded timeout");
        assert!(result.unwrap().is_ok(), "the loop task must not panic");
    }

    /// `rmcp`'s SSE stream can carry a priming event (`data:\nid: ...\nretry:
    /// ...`) ahead of the real one; this returns the JSON-RPC envelope of
    /// the LAST `data:` line that parses as JSON, which is the response to
    /// the request just made (mirrors `crates/agent/src/mcp.rs::parse_body`).
    fn sse_json(body: &str) -> Value {
        body.lines()
            .filter_map(|l| l.strip_prefix("data:"))
            .filter_map(|p| serde_json::from_str::<Value>(p.trim()).ok())
            .next_back()
            .unwrap_or_else(|| panic!("no JSON data frame in SSE body: {body}"))
    }

    /// Build a `/mcp` POST request. `rmcp`'s DNS-rebinding guard requires a
    /// `Host` header on every request it serves (see the module doc), so
    /// every request built here carries one, matching the default allowlist
    /// (`localhost`, `127.0.0.1`, `::1`).
    fn rpc(token: Option<&str>, session: Option<&str>, payload: &str) -> Request<axum::body::Body> {
        let mut b = Request::builder()
            .method("POST")
            .uri("/mcp")
            .header("Host", "localhost")
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json");
        if let Some(t) = token {
            b = b.header("X-Forwarded-Authorization", format!("Bearer {t}"));
        }
        if let Some(s) = session {
            b = b.header("Mcp-Session-Id", s);
        }
        b.body(axum::body::Body::from(payload.to_string())).unwrap()
    }

    const INITIALIZE_BODY: &str = r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"0.1"}}}"#;

    /// Perform the `initialize` + `notifications/initialized` handshake
    /// `LocalSessionManager` + `legacy_session_mode: true` now requires
    /// (DR-010), returning the session id `rmcp` issued so a later call can
    /// reuse it. Mirrors what `crates/agent/src/mcp.rs`'s client now does.
    async fn establish_session(app: &Router, token: &str) -> String {
        let r = app.clone().oneshot(rpc(Some(token), None, INITIALIZE_BODY)).await.unwrap();
        assert_eq!(r.status(), StatusCode::OK, "initialize must succeed");
        let session_id = r
            .headers()
            .get("Mcp-Session-Id")
            .expect("initialize must return a session id")
            .to_str()
            .unwrap()
            .to_string();
        let r2 = app
            .clone()
            .oneshot(rpc(
                Some(token),
                Some(&session_id),
                r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(r2.status(), StatusCode::ACCEPTED);
        session_id
    }

    #[tokio::test]
    async fn health_is_public_and_matches_csharp_shape() {
        let d = tempfile::tempdir().unwrap();
        let (c, _t) = test_setup(d.path());
        let app = build(c).await.unwrap();
        let r = app
            .oneshot(Request::builder().uri("/health").body(axum::body::Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let v: Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["status"], "ok");
        assert_eq!(v["version"], VERSION);
    }

    #[tokio::test]
    async fn mcp_without_a_token_is_401_json() {
        let d = tempfile::tempdir().unwrap();
        let (c, _t) = test_setup(d.path());
        let app = build(c).await.unwrap();
        let r = app
            .oneshot(rpc(None, None, r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(r.headers()[header::CONTENT_TYPE], "application/json");
        let v: Value = serde_json::from_str(&body_string(r).await).unwrap();
        assert_eq!(v["error"], crate::errors::code::UNAUTHENTICATED);
        assert!(v["detail"].is_string());
    }

    #[tokio::test]
    async fn mcp_with_a_bad_token_is_401() {
        let d = tempfile::tempdir().unwrap();
        let (c, _t) = test_setup(d.path());
        let app = build(c).await.unwrap();
        let r = app
            .oneshot(rpc(
                Some("not.a.jwt"),
                None,
                r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    }

    // ── DT-001 (corrected, drift/2026-10-03_02-50-09.md): a bare tools/call
    // with no prior initialize gets a 4xx response whose body contains
    // "initialize", not a JSON-RPC -32600 envelope. ─────────────────────────
    #[tokio::test]
    async fn mcp_bare_tools_call_without_initialize_is_rejected_mentioning_initialize() {
        let d = tempfile::tempdir().unwrap();
        let (c, t) = test_setup(d.path());
        let app = build(c).await.unwrap();
        let r = app
            .oneshot(rpc(
                Some(&t),
                None,
                r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"fs.glob","arguments":{}}}"#,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
        let body = body_string(r).await;
        // rmcp 3.9 asks for the session id first; before 3.9 the body said "initialize".
        assert!(body.contains("Session ID is required"), "unexpected body: {body}");
    }

    #[tokio::test]
    async fn mcp_bare_tools_list_without_initialize_is_rejected_mentioning_initialize() {
        let d = tempfile::tempdir().unwrap();
        let (c, t) = test_setup(d.path());
        let app = build(c).await.unwrap();
        let r = app
            .oneshot(rpc(Some(&t), None, r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
        let body = body_string(r).await;
        // rmcp 3.9 asks for the session id first; before 3.9 the body said "initialize".
        assert!(body.contains("Session ID is required"), "unexpected body: {body}");
    }

    #[tokio::test]
    async fn initialize_establishes_a_session_and_returns_server_identity() {
        let d = tempfile::tempdir().unwrap();
        let (c, t) = test_setup(d.path());
        let app = build(c).await.unwrap();
        let r = app.clone().oneshot(rpc(Some(&t), None, INITIALIZE_BODY)).await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        assert!(r.headers().contains_key("Mcp-Session-Id"), "initialize must issue a session id");
        let v = sse_json(&body_string(r).await);
        assert_eq!(v["result"]["serverInfo"]["name"], "fsa");
        assert_eq!(v["result"]["serverInfo"]["version"], VERSION);
    }

    #[tokio::test]
    async fn notifications_after_initialize_are_accepted_with_an_empty_body() {
        let d = tempfile::tempdir().unwrap();
        let (c, t) = test_setup(d.path());
        let app = build(c).await.unwrap();
        // `establish_session` already performs and asserts the exact sequence
        // this test is about (initialize, then an empty-body 202 for
        // notifications/initialized); re-asserted here by name for DR-010
        // traceability.
        establish_session(&app, &t).await;
    }

    // ── DT-003 (corrected, drift/2026-10-03_02-50-09.md): once a session is
    // established, a plain tool call's Content-Type is text/event-stream,
    // same as before this migration — not JSON, as the spec originally
    // planned before the session-manager correction. ───────────────────────
    #[tokio::test]
    async fn mcp_plain_tool_call_after_initialize_is_sse_framed() {
        let d = tempfile::tempdir().unwrap();
        let (c, t) = test_setup(d.path());
        let app = build(c).await.unwrap();
        let session = establish_session(&app, &t).await;
        let r = app
            .oneshot(rpc(
                Some(&t),
                Some(&session),
                r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"admin.list_projects","arguments":{}}}"#,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers()[header::CONTENT_TYPE], "text/event-stream");
        let v = sse_json(&body_string(r).await);
        assert_eq!(v["id"], 1);
        assert_eq!(v["jsonrpc"], "2.0");
        assert!(v["result"].is_object(), "expected a CallToolResult object: {v}");
    }

    #[tokio::test]
    async fn tools_list_over_an_established_session_is_sse_framed() {
        let d = tempfile::tempdir().unwrap();
        let (c, t) = test_setup(d.path());
        let app = build(c).await.unwrap();
        let session = establish_session(&app, &t).await;
        let r = app
            .oneshot(rpc(
                Some(&t),
                Some(&session),
                r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers()[header::CONTENT_TYPE], "text/event-stream");
        let v = sse_json(&body_string(r).await);
        assert_eq!(v["id"], 1);
        assert_eq!(v["jsonrpc"], "2.0");
        assert!(v["result"]["tools"].is_array());
    }

    // ── DT-004: a notification before the final response still goes through
    // SSE, with at least two `data:` frames (the notification, then the
    // response). The tool is `#[cfg(test)]`-only (US-0008). ────────────────
    #[tokio::test]
    async fn mcp_tool_notification_before_response_yields_multiple_sse_frames() {
        let d = tempfile::tempdir().unwrap();
        let (c, t) = test_setup(d.path());
        let app = build(c).await.unwrap();
        let session = establish_session(&app, &t).await;
        let r = app
            .oneshot(rpc(
                Some(&t),
                Some(&session),
                r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"t.notifies_then_returns","arguments":{}}}"#,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers()[header::CONTENT_TYPE], "text/event-stream");
        let body = body_string(r).await;
        let frame_count = body.matches("data: ").count();
        assert!(frame_count >= 2, "expected >= 2 SSE data frames, body was {body}");
    }

    #[tokio::test]
    async fn unknown_tool_is_invalid_params() {
        let d = tempfile::tempdir().unwrap();
        let (c, t) = test_setup(d.path());
        let app = build(c).await.unwrap();
        let session = establish_session(&app, &t).await;
        let r = app
            .oneshot(rpc(
                Some(&t),
                Some(&session),
                r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"fs.nope","arguments":{}}}"#,
            ))
            .await
            .unwrap();
        let v = sse_json(&body_string(r).await);
        // `rmcp`'s own `ToolRouter::call` hard-codes this message for an
        // unmapped tool name (handler/server/router/tool.rs:566/571); the
        // old hand-rolled transport said "Unknown tool: '<name>'" instead.
        // Reusing `rmcp`'s own dispatch (rather than re-implementing "is this
        // name known" ourselves) means this exact text is not under this
        // crate's control. Recorded as a discovered, not-pre-declared,
        // deviation (see this story's final report) — the error *code*
        // (-32602 / INVALID_PARAMS) is unchanged.
        assert_eq!(v["error"]["code"], -32602); // JSON-RPC INVALID_PARAMS
        assert_eq!(v["error"]["message"], "tool not found");
    }

    /// SPEC-0028/FR-012 (SPEC-0031 DR-001): names resolve by exact match only.
    /// A separator variant of a served tool is a tool the server does not
    /// serve; the old transport's tolerant resolution was dropped on purpose.
    #[tokio::test]
    async fn a_separator_variant_of_a_served_tool_is_not_served() {
        let d = tempfile::tempdir().unwrap();
        let (c, t) = test_setup(d.path());
        let app = build(c).await.unwrap();
        let session = establish_session(&app, &t).await;
        for name in ["fs_read", "fs-read"] {
            let payload = format!(
                r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"{name}","arguments":{{"mount_id":"p","path":"/x"}}}}}}"#
            );
            let r = app.clone().oneshot(rpc(Some(&t), Some(&session), &payload)).await.unwrap();
            let v = sse_json(&body_string(r).await);
            assert_eq!(v["error"]["code"], -32602, "{name}: {v}");
            assert_eq!(v["error"]["message"], "tool not found", "{name}");
        }
    }

    /// SPEC-0028/FR-016 (SPEC-0031 DR-002): sessions live in the memory of the
    /// process that issued them. A second instance built from the same
    /// configuration (a restart, or another replica) does not know the id.
    #[tokio::test]
    async fn a_session_id_from_another_instance_is_not_found() {
        let d = tempfile::tempdir().unwrap();
        let (c, t) = test_setup(d.path());
        let issuer = build(c.clone()).await.unwrap();
        let other = build(c).await.unwrap();
        let session = establish_session(&issuer, &t).await;
        let r = other
            .oneshot(rpc(
                Some(&t),
                Some(&session),
                r#"{"jsonrpc":"2.0","id":5,"method":"tools/list"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::NOT_FOUND);
        let body = body_string(r).await;
        assert!(body.contains("Session not found"), "body was {body}");
    }

    /// SPEC-0028/FR-004 (SPEC-0031 DR-003): the handshake answers the requested
    /// protocol version (supported, so echoed) and the tools capability.
    #[tokio::test]
    async fn initialize_answers_the_requested_protocol_version_and_the_tools_capability() {
        let d = tempfile::tempdir().unwrap();
        let (c, t) = test_setup(d.path());
        let app = build(c).await.unwrap();
        let r = app.oneshot(rpc(Some(&t), None, INITIALIZE_BODY)).await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let v = sse_json(&body_string(r).await);
        assert_eq!(v["result"]["protocolVersion"], "2025-03-26");
        assert!(v["result"]["capabilities"]["tools"].is_object(), "{v}");
    }

    /// `resources/list` is a method the MCP spec itself defines, so `rmcp`
    /// answers it from its own protocol-level dispatch rather than treating
    /// it as unknown: this `ServerHandler` never calls `enable_resources()`,
    /// so `rmcp`'s default handler returns an empty list rather than a
    /// method-not-found error (the old hand-rolled transport, which only
    /// understood `initialize`/`tools/list`/`tools/call`, answered -32601
    /// for anything else). A genuinely unrecognized method is covered by
    /// `malformed_json_is_rejected_at_the_json_rpc_decode_step` instead
    /// (deserializing the method name itself fails there). Recorded as a
    /// discovered deviation: this project advertises no resources, so this
    /// is an won't-be-called protocol corner rather than a behavior the
    /// product surface depends on.
    #[tokio::test]
    async fn a_spec_defined_method_outside_tools_gets_rmcps_own_empty_default() {
        let d = tempfile::tempdir().unwrap();
        let (c, t) = test_setup(d.path());
        let app = build(c).await.unwrap();
        let session = establish_session(&app, &t).await;
        let r = app
            .oneshot(rpc(
                Some(&t),
                Some(&session),
                r#"{"jsonrpc":"2.0","id":4,"method":"resources/list"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let v = sse_json(&body_string(r).await);
        assert_eq!(v["result"]["resources"], serde_json::json!([]));
    }

    /// `rmcp` rejects a body that is not valid JSON-RPC at the same
    /// `expect_json` decode step (HTTP 415, plain text), not with the old
    /// hand-rolled transport's HTTP 500 JSON error. Discovered deviation,
    /// not one of the two Section 5 declared breaks, but unavoidable without
    /// re-implementing `rmcp`'s own request decoding.
    #[tokio::test]
    async fn malformed_json_is_rejected_at_the_json_rpc_decode_step() {
        let d = tempfile::tempdir().unwrap();
        let (c, t) = test_setup(d.path());
        let app = build(c).await.unwrap();
        let r = app.oneshot(rpc(Some(&t), None, "{not json")).await.unwrap();
        assert_eq!(r.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
        let body = body_string(r).await;
        assert!(body.contains("deserialize"), "body was {body}");
    }

    #[tokio::test]
    async fn the_mcp_path_is_configurable() {
        let d = tempfile::tempdir().unwrap();
        let (mut c, t) = test_setup(d.path());
        c.server.mcp_path = "/rpc".into();
        let app = build(c).await.unwrap();
        let req = Request::builder()
            .method("POST")
            .uri("/rpc")
            .header("Host", "localhost")
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json")
            .header("X-Forwarded-Authorization", format!("Bearer {t}"))
            .body(axum::body::Body::from(INITIALIZE_BODY))
            .unwrap();
        let r = app.oneshot(req).await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn a_relative_mcp_path_fails_the_boot() {
        let d = tempfile::tempdir().unwrap();
        let (mut c, _t) = test_setup(d.path());
        c.server.mcp_path = "mcp".into();
        assert!(build(c).await.is_err());
    }
}
