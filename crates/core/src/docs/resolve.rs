//! The document service of a registry converter (SPEC-0106 FR-NEW-010, FR-NEW-013):
//! a stored row becomes the same `CliDocService` or `ApiDocService` the
//! configuration file builds, so the answer cap, the sandbox, the failure report
//! and the refusal order stay the ones of the file converter.
//!
//! Built from the row at every conversion, never cached, so a change applies to
//! the next conversion without a restart (FR-NEW-011).

use super::doco::DocoClient;
use super::doco_service::{DocoDocService, DocoSettings, Mode};
use super::service::{ApiDocService, CliDocService, Conversion, DocService, resolve_extensions};
use crate::config::{DocServiceApiConfig, DocServiceCliConfig, Secret};
use crate::errors::{Result, ToolError};
use crate::settings::SecretText;
use crate::settings::SettingsStore;
use crate::settings::converter::{Converter, FORM_DOCO, FORM_HTTP, MODE_SYNC};
use async_trait::async_trait;
use std::sync::Arc;
use std::time::Duration;

/// The service of `converter`. `secret` is the decrypted secret, `None` when the
/// converter has none or when it cannot be read; the second case answers every
/// conversion with the refusal of the spec rather than failing the lookup.
pub(crate) fn build(
    converter: &Converter,
    secret: Option<SecretText>,
    jobs: Option<SettingsStore>,
) -> Result<Arc<dyn DocService>> {
    let extensions = resolve_extensions(&converter.extensions);
    // The registry keeps both limits positive; a negative value read back from a
    // damaged row refuses every input rather than lifting the cap.
    let max_input_bytes = u64::try_from(converter.max_input_bytes).unwrap_or(0);
    let timeout_secs = u64::try_from(converter.timeout_seconds).unwrap_or(0);
    if converter.has_secret && secret.is_none() {
        return Ok(Arc::new(BrokenSecretService {
            name: converter.name.clone(),
            extensions,
            max_input_bytes,
        }));
    }
    if converter.form == FORM_DOCO {
        let client = doco_client(converter, secret.as_ref())?;
        let mode =
            if converter.mode.as_deref() == Some(MODE_SYNC) { Mode::Sync } else { Mode::Async };
        let positive = |n: Option<i64>, d: u64| n.and_then(|n| u64::try_from(n).ok()).unwrap_or(d);
        let settings = DocoSettings {
            converter_id: converter.converter_id.clone(),
            mode,
            poll_interval: Duration::from_secs(positive(converter.poll_interval_seconds, 5)),
            max_poll_errors: u32::try_from(positive(converter.max_poll_errors, 20)).unwrap_or(20),
            timeout: Duration::from_secs(timeout_secs),
            extensions,
            max_input_bytes,
        };
        return Ok(Arc::new(DocoDocService::new(client, settings, jobs)));
    }
    if converter.form == FORM_HTTP {
        let defaults = DocServiceApiConfig::default();
        let config = DocServiceApiConfig {
            url: converter.url.clone().unwrap_or_default(),
            auth_header: converter.auth_header.clone().unwrap_or(defaults.auth_header),
            auth_token: Secret::new(secret.map(|s| s.expose().to_string()).unwrap_or_default()),
            file_field: converter.file_field.clone().unwrap_or(defaults.file_field),
            response_field: converter.response_field.clone().unwrap_or_default(),
            timeout_secs,
        };
        let service = ApiDocService::new(&config, extensions, max_input_bytes)?;
        return Ok(Arc::new(service));
    }
    let config = DocServiceCliConfig {
        command: converter.command.clone().unwrap_or_default(),
        timeout_secs,
    };
    Ok(Arc::new(CliDocService::new(config, extensions, max_input_bytes)))
}

/// The client of a doco converter, also built by the poller for its walks.
pub(crate) fn doco_client(
    converter: &Converter,
    secret: Option<&SecretText>,
) -> Result<DocoClient> {
    let max_input_bytes = u64::try_from(converter.max_input_bytes).unwrap_or(0);
    let timeout = Duration::from_secs(u64::try_from(converter.timeout_seconds).unwrap_or(0).max(1));
    let oauth_creds = converter_oauth_creds(converter, secret);
    let static_token = if oauth_creds.is_some() {
        Secret::default()
    } else {
        Secret::new(secret.map(|s| s.expose().to_string()).unwrap_or_default())
    };
    let mut client = DocoClient::new(
        converter.url.as_deref().unwrap_or_default(),
        converter.auth_header.as_deref().unwrap_or("Authorization"),
        static_token,
        max_input_bytes,
        timeout,
    )?;
    if let Some(creds) = oauth_creds {
        let provider = crate::accounts::oidc::transport::token_provider(&creds).map_err(|e| {
            ToolError::internal(format!("document service oauth2 setup failed: {e}"))
        })?;
        client = client.with_oauth(provider);
    }
    Ok(client)
}

/// Extracts outbound OAuth 2.0 `client_credentials` when configured on a `doco` converter.
pub(crate) fn converter_oauth_creds(
    converter: &Converter,
    secret: Option<&SecretText>,
) -> Option<crate::accounts::oidc::transport::OAuthClientCredentials> {
    let token_url =
        converter.oauth_token_url.as_deref().map(str::trim).filter(|s| !s.is_empty())?;
    let client_id =
        converter.oauth_client_id.as_deref().map(str::trim).filter(|s| !s.is_empty())?;
    let client_secret = secret.filter(|s| !s.is_empty())?.clone();
    Some(crate::accounts::oidc::transport::OAuthClientCredentials {
        token_url: token_url.to_string(),
        client_id: client_id.to_string(),
        client_secret,
        scope: converter.oauth_scope.clone(),
        resource: converter.oauth_resource.clone(),
    })
}

/// A converter whose secret cannot be read: the eligibility and size checks run
/// as for any converter, the conversion itself is refused by the converter name.
struct BrokenSecretService {
    name: String,
    extensions: Vec<String>,
    max_input_bytes: u64,
}

impl BrokenSecretService {
    /// The one text of both entry points; it names the converter, never a secret.
    fn refusal(&self) -> ToolError {
        ToolError::internal(format!("the secret of converter '{}' cannot be read", self.name))
    }
}

#[async_trait]
impl DocService for BrokenSecretService {
    async fn convert(&self, _bytes: &[u8], _file_name: &str) -> Result<Conversion> {
        Err(self.refusal())
    }

    fn preflight(&self) -> Result<()> {
        Err(self.refusal())
    }

    fn accepted_extensions(&self) -> &[String] {
        &self.extensions
    }

    fn max_input_bytes(&self) -> u64 {
        self.max_input_bytes
    }
}
