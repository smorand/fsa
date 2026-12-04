//! SPEC-0127 FR-1 tests: the `doco` converter form through the admin tools and
//! the REST plane, on the SPEC-0102 fixture [`Fx`] (Alice is the platform
//! administrator). `cargo test -p fsa-core --lib -- e2e_0127_` runs the spec.

use super::e2e::Fx;
use serde_json::{Value, json};

const ALICE: &str = "admin@example.com";
const URL: &str = "http://127.0.0.1:5003/api/v1";

fn doco(name: &str, extra: Value) -> Value {
    let mut a = json!({"name": name, "form": "doco", "url": URL});
    for (k, v) in extra.as_object().unwrap() {
        a[k] = v.clone();
    }
    a
}

fn id_of(c: &Value) -> &str {
    c["converter_id"].as_str().unwrap()
}

#[tokio::test]
async fn e2e_0127_050_a_doco_converter_defaults_to_async_five_seconds_twenty_errors() {
    let fx = Fx::new().await;
    let c = fx.create_converter(doco("Doco", json!({}))).await.unwrap();
    assert_eq!(c["form"], "doco");
    assert_eq!(c["url"], URL);
    assert_eq!(c["mode"], "async");
    assert_eq!(c["poll_interval_seconds"], 5);
    assert_eq!(c["max_poll_errors"], 20);
    assert_eq!(c["timeout_seconds"], 900);
    assert_eq!(c["auth_header"], "Authorization");
    assert!(c["command"].is_null() && c["file_field"].is_null() && c["response_field"].is_null());
    assert_eq!(c["has_secret"], false);
}

#[tokio::test]
async fn e2e_0127_051_every_doco_field_is_taken_as_given() {
    let fx = Fx::new().await;
    let c = fx
        .create_converter(doco(
            "Doco",
            json!({"mode": "sync", "poll_interval_seconds": 2, "max_poll_errors": 3,
                "timeout_seconds": 60, "auth_header": "X-Doco-Key", "secret": "k-1",
                "extensions": ["pdf"]}),
        ))
        .await
        .unwrap();
    assert_eq!(
        (c["mode"].as_str(), c["poll_interval_seconds"].as_i64(), c["max_poll_errors"].as_i64()),
        (Some("sync"), Some(2), Some(3))
    );
    assert_eq!(
        (c["auth_header"].as_str(), c["has_secret"].as_bool()),
        (Some("X-Doco-Key"), Some(true))
    );
    assert_eq!(c["extensions"], json!(["pdf"]));
    assert!(!c.to_string().contains("k-1"));
}

#[tokio::test]
async fn e2e_0127_052_a_mode_other_than_async_or_sync_is_refused() {
    let fx = Fx::new().await;
    for bad in [json!("fast"), json!(1), json!("ASYNC")] {
        let e = fx.create_converter(doco("Doco", json!({"mode": bad}))).await.unwrap_err();
        assert_eq!(e, "ERR_INVALID_ARGUMENT: mode must be 'async' or 'sync'");
    }
    assert!(fx.converters().await.is_empty());
}

#[tokio::test]
async fn e2e_0127_053_the_poll_interval_is_one_to_3600() {
    let fx = Fx::new().await;
    for bad in [json!(0), json!(3601), json!("5"), json!(1.5)] {
        let e = fx.create_converter(doco("Doco", json!({"poll_interval_seconds": bad}))).await;
        assert_eq!(
            e.unwrap_err(),
            "ERR_INVALID_ARGUMENT: poll_interval_seconds must be between 1 and 3600"
        );
    }
    fx.create_converter(doco("Edge", json!({"poll_interval_seconds": 3600}))).await.unwrap();
}

#[tokio::test]
async fn e2e_0127_054_the_poll_error_limit_is_one_to_1000() {
    let fx = Fx::new().await;
    for bad in [json!(0), json!(1001), json!(true)] {
        let e = fx.create_converter(doco("Doco", json!({"max_poll_errors": bad}))).await;
        assert_eq!(
            e.unwrap_err(),
            "ERR_INVALID_ARGUMENT: max_poll_errors must be between 1 and 1000"
        );
    }
}

#[tokio::test]
async fn e2e_0127_055_a_doco_converter_needs_an_http_address_and_refuses_http_only_fields() {
    let fx = Fx::new().await;
    let e = fx.create_converter(json!({"name": "d", "form": "doco"})).await.unwrap_err();
    assert_eq!(e, "ERR_INVALID_ARGUMENT: url is required for an http converter");
    let e = fx.create_converter(doco("d", json!({"url": "ftp://x/y"}))).await.unwrap_err();
    assert_eq!(e, "ERR_INVALID_ARGUMENT: url must be an http or https URL");
    let e = fx.create_converter(doco("d", json!({"file_field": "f"}))).await.unwrap_err();
    assert_eq!(e, "ERR_INVALID_ARGUMENT: file_field is not valid for a doco converter");
    let e = fx.create_converter(doco("d", json!({"response_field": "md"}))).await.unwrap_err();
    assert_eq!(e, "ERR_INVALID_ARGUMENT: response_field is not valid for a doco converter");
    let e = fx.create_converter(doco("d", json!({"command": ["x", "{document}"]}))).await;
    assert_eq!(e.unwrap_err(), "ERR_INVALID_ARGUMENT: command is not valid for an http converter");
}

#[tokio::test]
async fn e2e_0127_056_the_doco_fields_are_refused_on_the_other_forms() {
    let fx = Fx::new().await;
    let http = json!({"name": "h", "form": "http", "url": "http://x/y", "mode": "sync"});
    let e = fx.create_converter(http).await.unwrap_err();
    assert_eq!(e, "ERR_INVALID_ARGUMENT: mode is not valid for a http converter");
    let prog = json!({"name": "p", "form": "program", "command": ["c", "{document}"],
        "max_poll_errors": 3});
    let e = fx.create_converter(prog).await.unwrap_err();
    assert_eq!(e, "ERR_INVALID_ARGUMENT: max_poll_errors is not valid for a program converter");
}

#[tokio::test]
async fn e2e_0127_057_the_older_forms_answer_without_the_doco_fields() {
    let fx = Fx::new().await;
    let p = fx.program("Pandoc").await;
    let h = fx
        .create_converter(json!({"name": "H", "form": "http", "url": "http://x/y"}))
        .await
        .unwrap();
    for c in [p, h] {
        for k in ["mode", "poll_interval_seconds", "max_poll_errors"] {
            assert!(c.get(k).is_none(), "{k} must not appear");
        }
    }
}

#[tokio::test]
async fn e2e_0127_058_an_update_changes_the_doco_fields_and_keeps_the_others() {
    let fx = Fx::new().await;
    let c = fx.create_converter(doco("Doco", json!({"secret": "k-1"}))).await.unwrap();
    let u = fx
        .update_converter(
            id_of(&c),
            json!({"mode": "sync", "poll_interval_seconds": 9, "max_poll_errors": 4}),
        )
        .await
        .unwrap();
    assert_eq!((u["mode"].as_str(), u["poll_interval_seconds"].as_i64()), (Some("sync"), Some(9)));
    assert_eq!(u["max_poll_errors"], 4);
    assert_eq!((u["url"].as_str(), u["has_secret"].as_bool()), (Some(URL), Some(true)));
    let u = fx.update_converter(id_of(&c), json!({"timeout_seconds": 30})).await.unwrap();
    assert_eq!((u["mode"].as_str(), u["max_poll_errors"].as_i64()), (Some("sync"), Some(4)));
}

#[tokio::test]
async fn e2e_0127_059_an_update_refuses_what_a_creation_refuses() {
    let fx = Fx::new().await;
    let c = fx.create_converter(doco("Doco", json!({}))).await.unwrap();
    let e = fx.update_converter(id_of(&c), json!({"mode": "never"})).await.unwrap_err();
    assert_eq!(e, "ERR_INVALID_ARGUMENT: mode must be 'async' or 'sync'");
    let e = fx.update_converter(id_of(&c), json!({"form": "http"})).await.unwrap_err();
    assert_eq!(e, "ERR_INVALID_ARGUMENT: form cannot be changed");
    let e = fx.update_converter(id_of(&c), json!({"file_field": "f"})).await.unwrap_err();
    assert_eq!(e, "ERR_INVALID_ARGUMENT: file_field is not valid for a doco converter");
    let h = fx
        .create_converter(json!({"name": "H", "form": "http", "url": "http://x/y"}))
        .await
        .unwrap();
    let e = fx.update_converter(id_of(&h), json!({"mode": "sync"})).await.unwrap_err();
    assert_eq!(e, "ERR_INVALID_ARGUMENT: mode is not valid for a http converter");
}

#[tokio::test]
async fn e2e_0127_060_the_secret_is_write_only_and_clear_secret_removes_it() {
    let fx = Fx::new().await;
    let c = fx.create_converter(doco("Doco", json!({"secret": "tok-AAA"}))).await.unwrap();
    assert_eq!(c["has_secret"], true);
    let u = fx.update_converter(id_of(&c), json!({"mode": "sync"})).await.unwrap();
    assert_eq!(u["has_secret"], true);
    let u = fx.update_converter(id_of(&c), json!({"clear_secret": true})).await.unwrap();
    assert_eq!(u["has_secret"], false);
    let list = fx.list_converters_as(ALICE, Value::Null).await.unwrap();
    assert!(!list.to_string().contains("tok-AAA"));
}

#[tokio::test]
async fn e2e_0127_061_the_change_record_names_the_doco_fields_never_a_value() {
    let fx = Fx::new().await;
    let c = fx.create_converter(doco("Doco", json!({"secret": "tok-BBB"}))).await.unwrap();
    fx.update_converter(id_of(&c), json!({"mode": "sync", "max_poll_errors": 2})).await.unwrap();
    let changes = fx.changes().await;
    let last = &changes[0];
    assert_eq!(last["action"], "update_converter");
    assert_eq!(last["fields"], json!(["mode", "max_poll_errors"]));
    assert!(!changes.iter().any(|c| c.to_string().contains("tok-BBB")));
}

#[tokio::test]
async fn e2e_0127_062_a_doco_converter_is_listed_defaulted_and_deleted_like_the_others() {
    let fx = Fx::new().await;
    let c = fx.create_converter(doco("Doco", json!({}))).await.unwrap();
    let list = fx.list_converters_as(ALICE, Value::Null).await.unwrap();
    assert_eq!(list["converters"][0]["mode"], "async");
    fx.set_default_converter_as(ALICE, id_of(&c)).await.unwrap();
    let e = fx.delete_converter_as(ALICE, id_of(&c)).await.unwrap_err();
    assert!(e.contains("is the platform default"), "{e}");
    fx.clear_default_converter_as(ALICE).await.unwrap();
    fx.delete_converter_as(ALICE, id_of(&c)).await.unwrap();
    assert!(fx.converters().await.is_empty());
}

#[tokio::test]
async fn e2e_0127_063_rest_creates_and_updates_a_doco_converter_like_the_tools() {
    let fx = Fx::new().await;
    let body = doco("Doco", json!({"mode": "sync", "poll_interval_seconds": 3}));
    let (s, made) = fx.rest(ALICE, "POST", "/api/admin/converters", Some(body)).await;
    assert_eq!(s, axum::http::StatusCode::OK, "{made}");
    assert_eq!((made["form"].as_str(), made["mode"].as_str()), (Some("doco"), Some("sync")));
    let path = format!("/api/admin/converters/{}", id_of(&made));
    let (s, upd) = fx.rest(ALICE, "PATCH", &path, Some(json!({"max_poll_errors": 7}))).await;
    assert_eq!(s, axum::http::StatusCode::OK, "{upd}");
    assert_eq!(upd["max_poll_errors"], 7);
    let (s, bad) = fx
        .rest(ALICE, "POST", "/api/admin/converters", Some(doco("Bad", json!({"mode": "x"}))))
        .await;
    assert_eq!(s, axum::http::StatusCode::BAD_REQUEST, "{bad}");
}

#[tokio::test]
async fn e2e_0127_064_a_converter_resolves_to_a_doco_service_with_its_own_mode() {
    let fx = Fx::new().await;
    let c = fx.create_converter(doco("Doco", json!({"mode": "sync"}))).await.unwrap();
    fx.set_default_converter_as(ALICE, id_of(&c)).await.unwrap();
    // A sync doco service never defers: `submit` is the answer of `None`.
    let svc = fx.state.doc_service_for("proj").await.unwrap().expect("a service");
    let src =
        crate::docs::service::SourceRef { project: "proj", path: "/a.pdf", sha256: "x".into() };
    assert!(svc.submit(b"x", "a.pdf", &src).await.unwrap().is_none());
    assert!(svc.accepted_extensions().iter().any(|e| e == ".pdf"));
}

// ── the /app/converters screen ──────────────────────────────────────────────

#[tokio::test]
async fn e2e_0127_140_the_new_converter_form_has_a_doco_tab_with_its_fields() {
    let fx = Fx::new().await;
    let r = fx.conv_screen();
    let (s, html) = fx.open_conv(&r, ALICE).await;
    assert_eq!(s, axum::http::StatusCode::OK, "{html}");
    assert!(html.contains("data-tab=\"nc-doco\"") && html.contains("id=\"nc-doco\""));
    for field in ["name=\"mode\"", "name=\"poll_interval_seconds\"", "name=\"max_poll_errors\""] {
        assert!(html.contains(field), "the page lacks {field}");
    }
    assert!(html.contains("value=\"doco\""));
}

#[tokio::test]
async fn e2e_0127_141_a_doco_converter_is_created_from_the_screen_and_listed() {
    let fx = Fx::new().await;
    let r = fx.conv_screen();
    let (s, body) = fx
        .submit_conv(
            &r,
            "converter/create",
            &[
                ("form", "doco"),
                ("name", "Doco screen"),
                ("url", URL),
                ("mode", "sync"),
                ("poll_interval_seconds", "2"),
                ("max_poll_errors", ""),
                ("secret", "tok-screen"),
                ("extensions", "pdf"),
            ],
        )
        .await;
    assert_eq!(s, axum::http::StatusCode::SEE_OTHER, "{body}");
    let made = &fx.converters().await[0];
    assert_eq!(
        (made["form"].as_str(), made["mode"].as_str(), made["poll_interval_seconds"].as_i64()),
        (Some("doco"), Some("sync"), Some(2))
    );
    assert_eq!(made["max_poll_errors"], 20);
    assert_eq!(made["has_secret"], true);
    let (_, html) = fx.open_conv(&r, ALICE).await;
    assert!(html.contains("Doco service (sync)") && html.contains(URL));
    assert!(!html.contains("tok-screen"), "the token is never rendered");
}

#[tokio::test]
async fn e2e_0127_142_the_edit_form_of_a_doco_converter_keeps_its_mode_and_has_no_http_fields() {
    let fx = Fx::new().await;
    let c = fx.create_converter(doco("Doco", json!({"mode": "sync"}))).await.unwrap();
    let r = fx.conv_screen();
    let (_, html) = fx.open_conv(&r, ALICE).await;
    let edit = html.split(&format!("id=\"m-edit-{}\"", id_of(&c))).nth(1).expect("edit modal");
    let edit = edit.split("</form>").next().unwrap();
    assert!(edit.contains("<option value=\"sync\" selected>"), "{edit}");
    assert!(!edit.contains("name=\"file_field\"") && !edit.contains("name=\"response_field\""));
    assert!(edit.contains("name=\"clear_secret\""));
}

#[tokio::test]
async fn e2e_0127_143_a_bad_doco_value_from_the_screen_is_worded_by_the_rules() {
    let fx = Fx::new().await;
    let r = fx.conv_screen();
    let (s, body) = fx
        .submit_conv(
            &r,
            "converter/create",
            &[("form", "doco"), ("name", "Doco"), ("url", URL), ("poll_interval_seconds", "0")],
        )
        .await;
    assert_eq!(s, axum::http::StatusCode::BAD_REQUEST, "{body}");
    assert!(body.contains("poll_interval_seconds must be between 1 and 3600"));
    assert!(fx.converters().await.is_empty());
}

#[tokio::test]
async fn e2e_0127_144_the_test_button_asks_the_job_list_of_the_service() {
    let fake = crate::docs::doco_testkit::FakeDoco::start().await;
    let fx = Fx::new().await;
    let c = fx.create_converter(doco("Doco", json!({"url": fake.base}))).await.unwrap();
    let r = fx.conv_screen();
    let (s, body) = fx.submit_conv(&r, "converter/test", &[("converter_id", id_of(&c))]).await;
    assert_eq!(s, axum::http::StatusCode::OK, "{body}");
    assert_eq!(fake.count("GET /jobs"), 1);
}
