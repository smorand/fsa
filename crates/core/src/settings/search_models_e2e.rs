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

/// SPEC-0141 R7: the `extract` section held only the OCR keys and is gone: the API refuses it, the
/// screen has no panel, a YAML file that still has it loads, and a stored row is dropped at the start.
#[tokio::test]
async fn e2e_0141_r7_001_the_extract_section_is_gone() {
    let fx = Fx::new().await;
    assert!(!crate::settings::server_settings::SECTIONS.contains(&"extract"));
    let (st, out) = fx
        .rest(ALICE, "PUT", "/api/admin/settings/extract", Some(json!({"value": {"ocr": {}}})))
        .await;
    assert_eq!(st, 400, "{out}");
    let router = crate::settings_screen::router(fx.state.clone());
    let (_, html) = fx.page(&router, Via::Cookie(ALICE), "GET", "/app/settings", None).await;
    assert!(!html.contains("data-section=\"extract\"") && !html.contains("f.ocr."));
}

#[test]
fn e2e_0141_r7_002_a_yaml_file_that_still_names_extract_ocr_loads() {
    let c = crate::config::ServerConfig::from_yaml(
        "extract:\n  ocr:\n    provider: multimodal\n    endpoint: http://x\napi:\n  enabled: true\n",
    )
    .expect("an old file still loads");
    assert!(c.api.enabled);
}

#[tokio::test]
async fn e2e_0141_r7_003_a_stored_extract_row_is_dropped_at_the_start() {
    let fx = Fx::new().await;
    let store = fx.state.admin.settings().unwrap();
    let mut tx = store.begin().await.unwrap();
    let row = super::server_settings_store::ServerSettingRow {
        section: "extract".into(),
        value: r#"{"ocr":{"provider":"multimodal"}}"#.into(),
        secret_enc: None,
        updated_at: "2026-12-18T00:00:00Z".into(),
        updated_by: "system:yaml".into(),
    };
    super::store::SettingsStore::put_server_setting(&mut tx, &row, false).await.unwrap();
    tx.commit().await.unwrap();
    assert!(store.all_server_settings().await.unwrap().iter().any(|r| r.section == "extract"));
    let config = (*fx.state.config).clone();
    super::server_settings_boot::apply(config, fx.state.admin.as_ref(), None).await.unwrap();
    assert!(!store.all_server_settings().await.unwrap().iter().any(|r| r.section == "extract"));
}

/// A `search` row written before the reranking keys went away still starts the server.
#[tokio::test]
async fn e2e_0141_r8_001_a_stored_search_row_with_the_old_reranking_keys_still_starts() {
    let fx = Fx::new().await;
    let store = fx.state.admin.settings().unwrap();
    let mut tx = store.begin().await.unwrap();
    let row = super::server_settings_store::ServerSettingRow {
        section: "search".into(),
        value: r#"{"reranking":{"enabled":true,"endpoint":"http://x","model":"m","api_key_env":"","top_n":7}}"#
            .into(),
        secret_enc: None,
        updated_at: "2026-12-18T00:00:00Z".into(),
        updated_by: "system:yaml".into(),
    };
    super::store::SettingsStore::put_server_setting(&mut tx, &row, false).await.unwrap();
    tx.commit().await.unwrap();
    let config = (*fx.state.config).clone();
    let out = super::server_settings_boot::apply(config, fx.state.admin.as_ref(), None)
        .await
        .expect("the old keys are dropped, not refused");
    assert_eq!(out.search.reranking.top_n, 7);
}
