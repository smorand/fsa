//! Remote connection probes for `/app/models`, `/app/converters` and `/app/settings`.
//!
//! Platform admin only. Sends a small bounded request (10 s timeout, no HTTP redirects)
//! and redacts any secret from error texts so operators can verify endpoints before relying
//! on them.

use super::registry::{Registry, RegistryTargets};
use super::secrets;
use super::server_settings::ServerSettings;
use super::store::SettingsStore;
use crate::errors::{Result, ToolError};
use crate::search::embedding::EmbedTargets;
use crate::state::AppState;
use reqwest::Client;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Debug)]
pub struct ProbeResult {
    pub ok: bool,
    pub message: String,
}

impl ProbeResult {
    fn ok(msg: impl Into<String>) -> Self {
        Self { ok: true, message: msg.into() }
    }

    fn fail(msg: impl Into<String>) -> Self {
        Self { ok: false, message: msg.into() }
    }
}

fn http_client() -> Result<Client> {
    Client::builder()
        .timeout(PROBE_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| ToolError::internal(format!("http client: {e}")))
}

fn redact(text: &str, secret: Option<&str>) -> String {
    match secret.filter(|s| !s.is_empty()) {
        Some(s) => text.replace(s, "[REDACTED]"),
        None => text.to_string(),
    }
}

fn join_url(base: &str, suffix: &str) -> String {
    let trimmed = base.trim().trim_end_matches('/');
    if trimmed.ends_with(suffix) { trimmed.to_string() } else { format!("{trimmed}{suffix}") }
}

async fn resolve_probe_bearer(
    static_bearer: Option<&str>,
    oauth: Option<&crate::accounts::oidc::transport::OAuthClientCredentials>,
) -> Result<Option<String>> {
    if let Some(creds) = oauth {
        let provider = crate::accounts::oidc::transport::token_provider(creds)
            .map_err(|e| ToolError::internal(format!("oauth2 setup failed: {e}")))?;
        let tok = provider
            .token()
            .await
            .map_err(|e| ToolError::internal(format!("oauth2 token acquisition failed: {e}")))?;
        return Ok(Some(tok.expose().to_string()));
    }
    Ok(static_bearer.filter(|s| !s.is_empty()).map(String::from))
}

/// The width of the vectors `model` returns, measured with one real request. The dimension of a model
/// is a fact of the model, so registering it never asks the administrator to declare one.
pub(crate) async fn measure_embedding_dimension(
    url: &str,
    model: &str,
    bearer: Option<&str>,
    oauth: Option<&crate::accounts::oidc::transport::OAuthClientCredentials>,
) -> Result<i64> {
    let resolved = resolve_probe_bearer(bearer, oauth).await?;
    let bearer = resolved.as_deref();
    let client = http_client()?;
    let full_url = join_url(url, "/embeddings");
    let mut req = client.post(&full_url).json(&json!({"model": model, "input": ["ping"]}));
    if let Some(tok) = bearer.filter(|s| !s.is_empty()) {
        req = req.header("Authorization", format!("Bearer {tok}"));
    }
    let fail = |why: String| {
        ToolError::invalid_argument(redact(
            &format!("could not measure the dimension of '{model}': {why}"),
            bearer,
        ))
    };
    let resp = req
        .send()
        .await
        .map_err(|e| fail(format!("request to {full_url} failed: {}", e.without_url())))?;
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let preview: String = body.chars().take(200).collect();
        return Err(fail(format!("HTTP {}: {preview}", status.as_u16())));
    }
    let parsed: Value =
        serde_json::from_str(&body).map_err(|e| fail(format!("invalid JSON: {e}")))?;
    let n = parsed
        .pointer("/data/0/embedding")
        .and_then(Value::as_array)
        .map(Vec::len)
        .filter(|n| (1..=8192).contains(n))
        .ok_or_else(|| fail("the answer holds no vector of 1 to 8192 numbers".into()))?;
    Ok(n as i64)
}

async fn probe_embedding_url(
    url: &str,
    model: &str,
    bearer: Option<&str>,
    expected_dim: Option<u32>,
) -> ProbeResult {
    let client = match http_client() {
        Ok(c) => c,
        Err(e) => return ProbeResult::fail(e.message),
    };
    let full_url = join_url(url, "/embeddings");
    let start = Instant::now();
    let mut req = client.post(&full_url).json(&json!({
        "model": model,
        "input": ["ping"],
    }));
    if let Some(tok) = bearer.filter(|s| !s.is_empty()) {
        req = req.header("Authorization", format!("Bearer {tok}"));
    }
    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            return ProbeResult::fail(redact(
                &format!("Embedding request to {full_url} failed: {}", e.without_url()),
                bearer,
            ));
        }
    };
    let ms = start.elapsed().as_millis();
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let preview: String = body.chars().take(200).collect();
        return ProbeResult::fail(redact(
            &format!("Embedding endpoint returned HTTP {} ({ms} ms): {preview}", status.as_u16()),
            bearer,
        ));
    }
    let parsed: Value = match serde_json::from_str(&body) {
        Ok(v) => v,
        Err(e) => {
            return ProbeResult::fail(format!(
                "Invalid JSON from embedding endpoint ({ms} ms): {e}"
            ));
        }
    };
    let dim = parsed.pointer("/data/0/embedding").and_then(Value::as_array).map(Vec::len);
    let Some(got_dim) = dim else {
        return ProbeResult::fail(format!(
            "Embedding response ({ms} ms) did not contain data[0].embedding array"
        ));
    };
    if let Some(want) = expected_dim
        && want > 0
        && got_dim != want as usize
    {
        return ProbeResult::fail(format!(
            "Dimension mismatch ({ms} ms): endpoint returned {got_dim} floats, model declares {want}"
        ));
    }
    ProbeResult::ok(format!(
        "Embedding OK ({ms} ms): model '{model}' returned a {got_dim} dimensional vector."
    ))
}

async fn probe_rerank_url(url: &str, model: &str, bearer: Option<&str>) -> ProbeResult {
    let client = match http_client() {
        Ok(c) => c,
        Err(e) => return ProbeResult::fail(e.message),
    };
    let full_url = join_url(url, "/rerank");
    let start = Instant::now();
    let mut req = client.post(&full_url).json(&json!({
        "model": model,
        "query": "ping",
        "documents": ["ping document"],
        "top_n": 1,
    }));
    if let Some(tok) = bearer.filter(|s| !s.is_empty()) {
        req = req.header("Authorization", format!("Bearer {tok}"));
    }
    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            return ProbeResult::fail(redact(
                &format!("Rerank request to {full_url} failed: {}", e.without_url()),
                bearer,
            ));
        }
    };
    let ms = start.elapsed().as_millis();
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let preview: String = body.chars().take(200).collect();
        return ProbeResult::fail(redact(
            &format!("Rerank endpoint returned HTTP {} ({ms} ms): {preview}", status.as_u16()),
            bearer,
        ));
    }
    let parsed: Value = match serde_json::from_str(&body) {
        Ok(v) => v,
        Err(e) => {
            return ProbeResult::fail(format!("Invalid JSON from rerank endpoint ({ms} ms): {e}"));
        }
    };
    let count = parsed.get("results").and_then(Value::as_array).map(Vec::len);
    match count {
        Some(n) => ProbeResult::ok(format!(
            "Rerank OK ({ms} ms): model '{model}' returned {n} scored result(s)."
        )),
        None => ProbeResult::fail(format!(
            "Rerank response ({ms} ms) missing 'results' array (expected Cohere/Jina /rerank format)."
        )),
    }
}

async fn probe_http_reach(
    label: &str,
    url: &str,
    auth_header: Option<&str>,
    secret: Option<&str>,
) -> ProbeResult {
    if url.trim().is_empty() {
        return ProbeResult::fail(format!("{label}: URL is empty."));
    }
    let client = match http_client() {
        Ok(c) => c,
        Err(e) => return ProbeResult::fail(e.message),
    };
    let start = Instant::now();
    let send = |method: reqwest::Method| {
        let mut r = client.request(method, url.trim());
        if let (Some(h), Some(s)) = (auth_header, secret.filter(|v| !v.is_empty())) {
            let val = if h.eq_ignore_ascii_case("authorization") && !s.contains(' ') {
                format!("Bearer {s}")
            } else {
                s.to_string()
            };
            r = r.header(h, val);
        }
        r.send()
    };
    let resp = match send(reqwest::Method::HEAD).await {
        Ok(r) if r.status().as_u16() == 405 => match send(reqwest::Method::GET).await {
            Ok(r2) => r2,
            Err(e) => {
                return ProbeResult::fail(redact(
                    &format!("{label} request failed: {}", e.without_url()),
                    secret,
                ));
            }
        },
        Ok(r) => r,
        Err(e) => {
            return ProbeResult::fail(redact(
                &format!("{label} request failed: {}", e.without_url()),
                secret,
            ));
        }
    };
    let ms = start.elapsed().as_millis();
    let code = resp.status().as_u16();
    if resp.status().is_redirection() {
        return ProbeResult::fail(format!(
            "{label} returned redirect HTTP {code} ({ms} ms); redirects are not followed."
        ));
    }
    if code == 401 || code == 403 {
        return ProbeResult::fail(format!(
            "{label} rejected credentials with HTTP {code} ({ms} ms)."
        ));
    }
    if code >= 500 {
        return ProbeResult::fail(format!("{label} returned server error HTTP {code} ({ms} ms)."));
    }
    ProbeResult::ok(format!("{label} reachable: HTTP {code} ({ms} ms)."))
}

fn probe_cli_binary(label: &str, command: &[String]) -> ProbeResult {
    let Some(bin) = command.first().map(|s| s.trim()).filter(|s| !s.is_empty()) else {
        return ProbeResult::fail(format!("{label}: command is empty."));
    };
    let p = std::path::Path::new(bin);
    if p.is_absolute() || bin.contains('/') {
        if p.is_file() {
            ProbeResult::ok(format!("{label}: executable found at '{}'.", p.display()))
        } else {
            ProbeResult::fail(format!("{label}: executable '{}' not found on disk.", p.display()))
        }
    } else {
        match which::which(bin) {
            Ok(found) => {
                ProbeResult::ok(format!("{label}: '{}' resolved to '{}'.", bin, found.display()))
            }
            Err(_) => ProbeResult::fail(format!("{label}: command '{bin}' was not found on PATH.")),
        }
    }
}

/// Tests a registered model by calling its provider endpoint with a real minimal request.
pub async fn probe_model(state: &AppState, person: &str, model_id: &str) -> Result<ProbeResult> {
    state.require_admin(person)?;
    let store = state
        .admin
        .settings()
        .ok_or_else(|| ToolError::not_supported("the platform settings store is not available"))?;
    let Some((model, provider)) = store.model_with_provider(model_id.trim()).await? else {
        return Err(ToolError::not_found(format!("no such model '{model_id}'")));
    };
    let secret = match &provider.secret_enc {
        Some(blob) => secrets::decrypt(store.key(), blob),
        None => None,
    };
    let oauth = super::registry::provider_oauth_creds(&provider.provider, secret.as_ref());
    let resolved_bearer = match resolve_probe_bearer(
        if oauth.is_some() { None } else { secret.as_ref().map(|s| s.expose()) },
        oauth.as_ref(),
    )
    .await
    {
        Ok(b) => b,
        Err(e) => return Ok(ProbeResult::fail(e.message)),
    };
    let bearer = resolved_bearer.as_deref();
    let endpoint = &provider.provider.endpoint;
    let dim = model.dimension.and_then(|d| u32::try_from(d).ok());
    let out = match model.kind.as_str() {
        "text_embedding" | "image_embedding" => {
            probe_embedding_url(endpoint, &model.name, bearer, dim).await
        }
        "reranker" => probe_rerank_url(endpoint, &model.name, bearer).await,
        _ => {
            let models_url = join_url(endpoint, "/models");
            probe_http_reach(
                &format!("Model '{}' ({})", model.name, model.kind),
                &models_url,
                Some("Authorization"),
                bearer,
            )
            .await
        }
    };
    Ok(out)
}

/// Tests a registered document converter (executable check for CLI, HTTP reachability for API).
pub async fn probe_converter(
    state: &AppState,
    person: &str,
    converter_id: &str,
) -> Result<ProbeResult> {
    state.require_admin(person)?;
    let store = state
        .admin
        .settings()
        .ok_or_else(|| ToolError::not_supported("the platform settings store is not available"))?;
    let mut tx = store.begin().await?;
    let Some(row) = SettingsStore::converter_by_id(&mut tx, converter_id.trim()).await? else {
        return Err(ToolError::not_found(format!("no such converter '{converter_id}'")));
    };
    drop(tx);
    let out = if row.converter.form == "program" {
        let cmd = row.converter.command.as_deref().unwrap_or(&[]);
        probe_cli_binary(&format!("Converter '{}'", row.converter.name), cmd)
    } else {
        let secret = match &row.secret_enc {
            Some(blob) => secrets::decrypt(store.key(), blob),
            None => None,
        };
        let oauth = if row.converter.form == crate::settings::converter::FORM_DOCO {
            crate::docs::resolve::converter_oauth_creds(&row.converter, secret.as_ref())
        } else {
            None
        };
        let (auth_hdr, resolved_secret) = if let Some(creds) = oauth.as_ref() {
            match resolve_probe_bearer(None, Some(creds)).await {
                Ok(tok) => ("Authorization", tok),
                Err(e) => return Ok(ProbeResult::fail(e.message)),
            }
        } else {
            (
                row.converter.auth_header.as_deref().unwrap_or("Authorization"),
                secret.as_ref().map(|s| s.expose().to_string()),
            )
        };
        let base = row.converter.url.as_deref().unwrap_or("");
        // A doco service answers on its job list, not on its base address.
        let target = if row.converter.form == crate::settings::converter::FORM_DOCO {
            format!("{}/jobs?page_size=1", base.trim_end_matches('/'))
        } else {
            base.to_string()
        };
        probe_http_reach(
            &format!("Converter '{}'", row.converter.name),
            &target,
            Some(auth_hdr),
            resolved_secret.as_deref(),
        )
        .await
    };
    Ok(out)
}

/// Tests remote connectivity for a supported `/app/settings` section (`doc_service`,
/// `search`, `context7`).
pub async fn probe_setting(state: &AppState, person: &str, section: &str) -> Result<ProbeResult> {
    state.require_admin(person)?;
    let ss = ServerSettings::of(state.admin.as_ref(), state.config.clone())?;
    let sec = ss.get(section).await?;
    let v = &sec["value"];
    let res = match section {
        "doc_service" => {
            let mode = v.get("mode").and_then(Value::as_str).unwrap_or("cli");
            if mode == "cli" {
                let cmd: Vec<String> = v
                    .pointer("/cli/command")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect())
                    .unwrap_or_default();
                probe_cli_binary("Legacy doc_service CLI", &cmd)
            } else {
                let url = v.pointer("/api/url").and_then(Value::as_str).unwrap_or("");
                let hdr = v
                    .pointer("/api/auth_header")
                    .and_then(Value::as_str)
                    .unwrap_or("Authorization");
                let secret = read_stored_setting_secret(state, "doc_service", "api.auth_token")
                    .await
                    .or_else(|| {
                        let s = state.config.doc_service.api.auth_token.expose();
                        (!s.is_empty()).then(|| s.to_string())
                    });
                probe_http_reach("Legacy doc_service API", url, Some(hdr), secret.as_deref()).await
            }
        }
        "context7" => {
            let url = v.get("api_url").and_then(Value::as_str).unwrap_or("");
            probe_http_reach("Context7 API", url, None, None).await
        }
        "search" => {
            // Try registry default text_embedding first, else fallback to search.embedding.
            let mut notes = Vec::new();
            let mut all_ok = true;
            let targets = RegistryTargets {
                admin: state.admin.clone(),
                fallback: state.config.search.embedding.clone(),
            };
            if let Ok(t) = targets.target().await
                && (t.url.starts_with("http://") || t.url.starts_with("https://"))
            {
                let ep_url = t.url.trim_end_matches("/embeddings");
                let resolved = match resolve_probe_bearer(
                    t.bearer.as_ref().map(|s| s.expose()),
                    t.oauth.as_ref(),
                )
                .await
                {
                    Ok(b) => b,
                    Err(e) => {
                        all_ok = false;
                        notes.push(e.message);
                        None
                    }
                };
                if all_ok {
                    let r = probe_embedding_url(ep_url, &t.model, resolved.as_deref(), None).await;
                    if !r.ok {
                        all_ok = false;
                    }
                    notes.push(r.message);
                }
            } else {
                let ep = v.pointer("/embedding/endpoint").and_then(Value::as_str).unwrap_or("");
                let model = v.pointer("/embedding/model").and_then(Value::as_str).unwrap_or("");
                if ep.is_empty() {
                    all_ok = false;
                    notes.push(
                        "No embedding endpoint configured (set a default text_embedding model in /app/models or fill search.embedding.endpoint).".to_string(),
                    );
                } else {
                    let env_key = v
                        .pointer("/embedding/api_key_env")
                        .and_then(Value::as_str)
                        .and_then(|k| std::env::var(k).ok());
                    let r = probe_embedding_url(ep, model, env_key.as_deref(), None).await;
                    if !r.ok {
                        all_ok = false;
                    }
                    notes.push(r.message);
                }
            }
            let reg = Registry::of(state.admin.as_ref(), state.config.search.embedding.dimensions)?;
            if let Some(rm) = reg.default_models().await?.reranker {
                let rr = probe_model(state, person, &rm.model_id).await?;
                if !rr.ok {
                    all_ok = false;
                }
                notes.push(rr.message);
            }
            ProbeResult { ok: all_ok, message: notes.join(" ") }
        }
        other => {
            return Err(ToolError::invalid_argument(format!(
                "section '{other}' does not have a remote connection test"
            )));
        }
    };
    Ok(res)
}

async fn read_stored_setting_secret(state: &AppState, section: &str, path: &str) -> Option<String> {
    let store = state.admin.settings()?;
    let mut tx = store.begin().await.ok()?;
    let row = super::store::SettingsStore::server_setting_in(&mut tx, section).await.ok()??;
    let blob = row.secret_enc.as_deref()?;
    let map = super::server_settings::decrypt_all(store.key(), blob)?;
    map.get(path).cloned()
}
