//! HTTP embedding call to an OpenAI-compatible `/v1/embeddings` endpoint.
//!
//! The endpoint contract:
//! - POST `{"model": "...", "input": ["text"]}`
//! - Response `{"data": [{"embedding": [float, ...], "index": 0}], ...}`
//!
//! Where to call is resolved at call time through [`EmbedTargets`] (SPEC-0102
//! DEC-007): the registry's default text embedding model when one is set, else
//! the YAML block. Secrets travel as [`SecretText`], never in a struct that
//! could be logged. Embedding vectors are never logged.
//!
//! Compiled in every build because `build_backend` and the settings registry
//! name the trait; only the vector engines of feature `rag` call [`embed`].

use crate::config::EmbeddingConfig;
use crate::errors::{Result, ToolError};
use crate::settings::SecretText;
use reqwest::Client;
use serde_json::Value;

/// Where one embedding call goes: the full URL, the model name, an optional
/// static bearer token, and optional OAuth 2.0 `client_credentials`.
#[derive(Debug, Clone)]
pub struct EmbedTarget {
    pub url: String,
    pub model: String,
    pub bearer: Option<SecretText>,
    pub oauth: Option<crate::accounts::oidc::transport::OAuthClientCredentials>,
}

/// Where one project embeds and at which width (SPEC-0108 FR-NEW-001).
#[derive(Debug, Clone)]
pub struct ProjectTarget {
    pub target: EmbedTarget,
    /// The width the model declares; `None` is the platform setting
    /// (`search.embedding.dimensions`), which the backend knows.
    pub dimension: Option<u32>,
}

/// The source of the embedding target, asked once per index or query call so a
/// registry change applies at once (DEC-007: no cache).
#[async_trait::async_trait]
pub trait EmbedTargets: Send + Sync {
    async fn target(&self) -> Result<EmbedTarget>;

    /// The text target of one project: its profile model, else [`Self::target`]
    /// at the platform width. The default keeps every source that knows no
    /// profile as it was.
    async fn target_for(&self, _project: &str) -> Result<ProjectTarget> {
        Ok(ProjectTarget { target: self.target().await?, dimension: None })
    }

    /// The image target of one project: its image model, `None` when the profile
    /// names none (an image has no fallback).
    async fn image_target_for(&self, _project: &str) -> Result<Option<ProjectTarget>> {
        Ok(None)
    }
}

/// The YAML block as the target: the endpoint is the full URL, as before the
/// registry existed, and the key is read from `api_key_env` at call time.
pub struct StaticTargets(pub EmbeddingConfig);

impl StaticTargets {
    pub fn target_of(config: &EmbeddingConfig) -> Result<EmbedTarget> {
        let name = &config.api_key_env;
        if crate::config::is_master_name(name) {
            return Err(ToolError::invalid_argument(format!(
                "Embedding key variable '{name}' is not allowed: the server reserves it"
            )));
        }
        let bearer =
            if name.is_empty() { None } else { std::env::var(name).ok().map(SecretText::new) };
        Ok(EmbedTarget {
            url: config.endpoint.clone(),
            model: config.model.clone(),
            bearer,
            oauth: None,
        })
    }
}

#[async_trait::async_trait]
impl EmbedTargets for StaticTargets {
    async fn target(&self) -> Result<EmbedTarget> {
        Self::target_of(&self.0)
    }
}

/// Call the embedding endpoint and return the embedding for `text`.
///
/// `client` is the shared `reqwest::Client`; build it once at boot.
/// An image is handed over as a data URI. Gateways that follow the multimodal embeddings shape
/// (the inference proxy, Gemini) refuse such a string as a text input and want the item as an
/// array of parts, so the image goes as one `image_url` part and everything else as a string.
fn is_image_uri(input: &str) -> bool {
    input.starts_with("data:image/")
}

/// The data URI of an image kept as `bytes` in `format` (the extension the converter wrote).
/// Gateways name the types they take (`image/jpeg`, never `image/jpg`), so the common aliases are
/// spelled as media types here.
pub(crate) fn image_data_uri(format: &str, bytes: &[u8]) -> String {
    let format = format.trim().trim_start_matches('.').to_ascii_lowercase();
    let subtype = match format.as_str() {
        "jpg" | "jpe" | "jfif" => "jpeg",
        "tif" => "tiff",
        other => other,
    };
    format!(
        "data:image/{subtype};base64,{}",
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, bytes)
    )
}

pub(crate) fn request_input(input: &str) -> Value {
    if is_image_uri(input) {
        serde_json::json!([[{"type": "image_url", "image_url": {"url": input}}]])
    } else {
        serde_json::json!([input])
    }
}

pub async fn embed(client: &Client, target: &EmbedTarget, text: &str) -> Result<Vec<f32>> {
    let body = serde_json::json!({
        "model": target.model,
        "input": request_input(text),
    });

    let resp = if let Some(creds) = &target.oauth {
        let provider = crate::accounts::oidc::transport::token_provider(creds)
            .map_err(|e| ToolError::internal(format!("embedding oauth2 setup failed: {e}")))?;
        let tok = provider
            .token()
            .await
            .map_err(|e| ToolError::internal(format!("embedding oauth2 token failed: {e}")))?;
        let first = client
            .post(&target.url)
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {}", tok.expose()))
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                ToolError::internal(format!("embedding request failed: {}", e.without_url()))
            })?;
        if first.status().as_u16() == 401 {
            let fresh = provider.force_refresh(tok.expose()).await.map_err(|e| {
                ToolError::internal(format!("embedding oauth2 refresh failed: {e}"))
            })?;
            client
                .post(&target.url)
                .header("Content-Type", "application/json")
                .header("Authorization", format!("Bearer {}", fresh.expose()))
                .json(&body)
                .send()
                .await
                .map_err(|e| {
                    ToolError::internal(format!("embedding request failed: {}", e.without_url()))
                })?
        } else {
            first
        }
    } else {
        let mut req = client.post(&target.url).header("Content-Type", "application/json");
        if let Some(key) = &target.bearer {
            req = req.header("Authorization", format!("Bearer {}", key.expose()));
        }
        req.json(&body).send().await.map_err(|e| {
            ToolError::internal(format!("embedding request failed: {}", e.without_url()))
        })?
    };

    if !resp.status().is_success() {
        let status = resp.status().as_u16();
        return Err(ToolError::internal(format!("embedding endpoint returned HTTP {status}")));
    }

    let json: Value = resp.json().await.map_err(|e| {
        ToolError::internal(format!("parse embedding response: {}", e.without_url()))
    })?;

    let embedding = json
        .get("data")
        .and_then(|d| d.get(0))
        .and_then(|e| e.get("embedding"))
        .and_then(|e| e.as_array())
        .ok_or_else(|| ToolError::internal("embedding response missing data[0].embedding array"))?;

    let floats: Vec<f32> = embedding.iter().map(|v| v.as_f64().unwrap_or(0.0) as f32).collect();

    Ok(floats)
}

/// The refusal of an embedding the stores cannot hold (SPEC-0108 FR-NEW-003):
/// a length other than the width in force, a zero vector (its cosine distance is
/// undefined) or a value that is not finite. Nothing is stored for the file.
pub fn check_vector(v: &[f32], dimension: u32) -> Result<()> {
    if v.len() != dimension as usize {
        return Err(ToolError::internal(format!(
            "embedding has {} values, the model declares {dimension}",
            v.len()
        )));
    }
    if v.iter().any(|x| !x.is_finite()) {
        return Err(ToolError::internal("embedding holds a value that is not a finite number"));
    }
    if v.iter().all(|x| *x == 0.0) {
        return Err(ToolError::internal("embedding is a zero vector"));
    }
    Ok(())
}

/// [`embed`] then [`check_vector`] at `dimension`.
pub async fn embed_checked(
    client: &Client,
    target: &EmbedTarget,
    text: &str,
    dimension: u32,
) -> Result<Vec<f32>> {
    let v = embed(client, target, text).await?;
    check_vector(&v, dimension)?;
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_image_extension_becomes_its_media_type() {
        for (format, subtype) in [
            ("png", "png"),
            ("jpg", "jpeg"),
            (".JPG", "jpeg"),
            ("jpeg", "jpeg"),
            ("webp", "webp"),
            ("tif", "tiff"),
        ] {
            assert!(
                image_data_uri(format, b"x").starts_with(&format!("data:image/{subtype};base64,")),
                "{format}"
            );
        }
        assert!(image_data_uri("png", b"hello").ends_with("aGVsbG8="));
    }

    #[test]
    fn an_image_is_sent_as_a_part_and_a_text_as_a_string() {
        assert_eq!(request_input("ocelot"), serde_json::json!(["ocelot"]));
        assert_eq!(
            request_input("data:image/png;base64,AAAA"),
            serde_json::json!([[{"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}}]])
        );
        // A text that merely mentions an image is still a text.
        assert_eq!(request_input("see data:image/png"), serde_json::json!(["see data:image/png"]));
    }

    /// Opt in, against a real gateway: `FSA_TEST_EMBED_URL` (the `/embeddings` address),
    /// `FSA_TEST_EMBED_MODEL` and `FSA_TEST_EMBED_KEY`. A text and an image come back as vectors of
    /// one width, and the red image sits nearer "a red square" than "a blue square".
    #[tokio::test]
    async fn real_gateway_embeds_a_text_and_an_image() {
        let (Ok(url), Ok(model), Ok(key)) = (
            std::env::var("FSA_TEST_EMBED_URL"),
            std::env::var("FSA_TEST_EMBED_MODEL"),
            std::env::var("FSA_TEST_EMBED_KEY"),
        ) else {
            eprintln!("skipped: FSA_TEST_EMBED_URL, _MODEL and _KEY are not set");
            return;
        };
        let target = EmbedTarget { url, model, bearer: Some(SecretText::new(key)), oauth: None };
        let client = Client::new();
        // A 2x2 red PNG.
        let red = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAEElEQVR4nGO4IycHRAwQCgAhpgRhTxp8CQAAAABJRU5ErkJggg==";
        let text = embed(&client, &target, "a red square").await.unwrap();
        let other = embed(&client, &target, "a blue square").await.unwrap();
        let image = embed(&client, &target, red).await.unwrap();
        assert_eq!(text.len(), image.len());
        let cos = |a: &[f32], b: &[f32]| {
            let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
            let n = |v: &[f32]| v.iter().map(|x| x * x).sum::<f32>().sqrt();
            dot / (n(a) * n(b))
        };
        assert!(
            cos(&image, &text) > cos(&image, &other),
            "{} vs {}",
            cos(&image, &text),
            cos(&image, &other)
        );
    }

    #[test]
    fn check_vector_refuses_the_unusable() {
        assert!(check_vector(&[0.1, 0.2], 2).is_ok());
        for (v, text) in [
            (vec![0.1], "embedding has 1 values, the model declares 2"),
            (vec![0.0, 0.0], "embedding is a zero vector"),
            (vec![f32::NAN, 1.0], "embedding holds a value that is not a finite number"),
            (vec![f32::INFINITY, 1.0], "embedding holds a value that is not a finite number"),
        ] {
            assert!(check_vector(&v, 2).unwrap_err().to_string().contains(text), "{text}");
        }
    }

    /// A token in the query string of an endpoint must not reach the error text.
    #[tokio::test]
    async fn a_failed_call_does_not_echo_the_endpoint_query() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let target = EmbedTarget {
            url: format!("http://127.0.0.1:{port}/v1?token=abc123"),
            model: "m".into(),
            bearer: None,
            oauth: None,
        };
        let err = embed(&Client::new(), &target, "x").await.unwrap_err();
        assert!(!err.to_string().contains("abc123"), "{err}");
    }
}
