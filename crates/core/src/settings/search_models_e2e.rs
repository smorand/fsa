//! SPEC-0140: Search no longer asks for models; it shows the defaults of Models.

use super::e2e::{ALICE, Fx, Via};
use serde_json::json;

/// The HTML of the `search` panel of Settings.
async fn page(fx: &Fx) -> String {
    let router = crate::settings_screen::router(fx.state.clone());
    let (st, html) = fx.page(&router, Via::Cookie(ALICE), "GET", "/app/settings", None).await;
    assert_eq!(st, 200);
    let start = html.find("data-section=\"search\"").expect("the search panel");
    let rest = &html[start..];
    rest[..rest.find("</section>").unwrap_or(rest.len())].to_string()
}

#[tokio::test]
async fn e2e_0140_r2_001_the_search_panel_has_no_embedding_or_reranking_model_field() {
    let fx = Fx::new().await;
    let panel = page(&fx).await;
    for gone in [
        "f.embedding.endpoint",
        "f.embedding.model",
        "f.embedding.api_key_env",
        "f.embedding.dimensions",
        "f.reranking.enabled",
        "f.reranking.endpoint",
        "f.reranking.model",
        "f.reranking.api_key_env",
    ] {
        assert!(!panel.contains(gone), "{gone} is still on the screen");
    }
    assert!(panel.contains("f.reranking.top_n"), "top N is a behaviour of the search and stays");
    assert!(panel.contains("f.settle_delay_seconds") && panel.contains("f.enabled"));
}

#[tokio::test]
async fn e2e_0140_r2_002_saving_the_panel_keeps_the_legacy_values_that_are_stored() {
    let fx = Fx::new().await;
    let legacy = json!({"embedding": {"endpoint": "http://old.example/v1/embeddings", "model": "old-model", "dimensions": 1024}});
    let (st, out) =
        fx.rest(ALICE, "PUT", "/api/admin/settings/search", Some(json!({"value": legacy}))).await;
    assert_eq!(st, 200, "{out}");
    let patch = crate::settings::field_meta::build_patch_from_form(
        "search",
        &[("f.settle_delay_seconds", "5"), ("f.reranking.top_n", "10")]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    )
    .unwrap();
    let text = patch.to_string();
    assert!(!text.contains("embedding") && !text.contains("reranking.endpoint"), "{text}");
    assert!(!text.contains("\"endpoint\""), "{text}");
    let (_, now) = fx.rest(ALICE, "GET", "/api/admin/settings/search", None).await;
    assert_eq!(now["value"]["embedding"]["endpoint"], "http://old.example/v1/embeddings");
}

#[tokio::test]
async fn e2e_0140_r3_001_the_models_card_names_the_defaults_and_says_what_is_missing() {
    let fx = Fx::new().await;
    let empty = page(&fx).await;
    assert!(empty.contains("Models used by search") && empty.contains("href=\"/app/models\""));
    for gap in [
        "No default model: vector search needs one",
        "images are not vectorized",
        "results are not reranked",
    ] {
        assert!(empty.contains(gap), "{gap}");
    }
    let provider =
        fx.create(json!({"name": "Local GPU", "endpoint": "http://127.0.0.1:1/v1"})).await.unwrap();
    let pid = provider["provider_id"]
        .as_str()
        .or(provider["provider"]["provider_id"].as_str())
        .unwrap()
        .to_string();
    let model = fx.model_of(&pid, "qwen3-embedding-0.6b", "text_embedding").await;
    let mid =
        model["model_id"].as_str().or(model["model"]["model_id"].as_str()).unwrap().to_string();
    fx.set_default("text_embedding", &mid).await.unwrap();
    let with = page(&fx).await;
    assert!(with.contains("<strong>qwen3-embedding-0.6b</strong>"), "{with}");
    assert!(with.contains("data-tip="), "the link carries its tip");
}

/// SPEC-0141 R7: the Extract panel held only the OCR keys; it is gone from the screen, the old
/// values stay readable and valid, and nothing reads them.
#[tokio::test]
async fn e2e_0141_r7_001_the_extract_panel_is_gone_and_the_old_values_stay() {
    let fx = Fx::new().await;
    let old = json!({"ocr": {"provider": "multimodal", "endpoint": "http://old.example/v1", "model": "vision"}});
    let (st, out) =
        fx.rest(ALICE, "PUT", "/api/admin/settings/extract", Some(json!({"value": old}))).await;
    assert_eq!(st, 200, "{out}");
    let router = crate::settings_screen::router(fx.state.clone());
    let (st, html) = fx.page(&router, Via::Cookie(ALICE), "GET", "/app/settings", None).await;
    assert_eq!(st, 200);
    assert!(!html.contains("data-section=\"extract\""), "no empty panel");
    assert!(!html.contains("f.ocr.provider") && !html.contains("multimodal"));
    let (_, now) = fx.rest(ALICE, "GET", "/api/admin/settings/extract", None).await;
    assert_eq!(now["value"]["ocr"]["provider"], "multimodal", "the stored value is kept");
    assert!(!crate::docs::provider_from_config(&fx.state.config.extract.ocr).enabled());
}

#[tokio::test]
async fn e2e_0141_r7_002_a_provider_named_in_the_config_is_still_the_null_one() {
    let named = crate::config::OcrConfig {
        provider: "multimodal".into(),
        endpoint: "http://x".into(),
        ..Default::default()
    };
    assert!(!crate::docs::provider_from_config(&named).enabled());
}
