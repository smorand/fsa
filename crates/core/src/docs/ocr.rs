//! Image to text seam of the extractor.
//!
//! Reading an image is the job of the document converter since SPEC-0141 (the image is converted
//! like any document and its description and text are stored with it). The multimodal provider
//! of the C# port (`extract.ocr.provider: multimodal`) is gone: the seam stays, so the extractor
//! and its tests keep one shape, and [`provider_from_config`] always answers the no-op provider.

use crate::config::OcrConfig;
use crate::errors::Result;
use async_trait::async_trait;
use std::sync::Arc;

/// A source of text for an image. Object safe so the extractor can hold a
/// `&dyn OcrProvider` chosen at composition root time.
#[async_trait]
pub trait OcrProvider: Send + Sync {
    /// False when no provider is configured: the extractor then emits a note
    /// instead of attempting a call.
    fn enabled(&self) -> bool;

    /// Recovered text, or an empty string when nothing could be read.
    async fn extract_text(&self, image: &[u8], mime_type: &str) -> Result<String>;
}

/// No OCR configured: image extraction yields an empty result plus a note.
/// Mirrors the C# `NullOcrProvider` (empty string, never an error).
#[derive(Debug, Default, Clone, Copy)]
pub struct NullOcrProvider;

#[async_trait]
impl OcrProvider for NullOcrProvider {
    fn enabled(&self) -> bool {
        false
    }

    async fn extract_text(&self, _image: &[u8], _mime_type: &str) -> Result<String> {
        Ok(String::new())
    }
}

/// The provider of the extractor: always the no-op one. `extract.ocr` is still read from files and
/// databases written before SPEC-0141 and has no effect (the start says so).
pub fn provider_from_config(_config: &OcrConfig) -> Arc<dyn OcrProvider> {
    Arc::new(NullOcrProvider)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn null_provider_is_disabled_and_returns_empty() {
        let p = NullOcrProvider;
        assert!(!p.enabled());
        assert_eq!(p.extract_text(b"\x89PNG", "image/png").await.unwrap(), "");
    }

    #[test]
    fn whatever_the_config_says_the_provider_is_the_null_one() {
        let named = OcrConfig {
            provider: "multimodal".into(),
            endpoint: "http://x".into(),
            ..OcrConfig::default()
        };
        assert!(!provider_from_config(&named).enabled());
        assert!(!provider_from_config(&OcrConfig::default()).enabled());
    }
}
