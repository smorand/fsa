//! SPEC-0120 US-0370: the setup code is opened and printed once at start (FR-NEW-001).

use super::testkit::{HTML, Kit};
use axum::http::StatusCode;

#[tokio::test]
async fn e2e_0120_start_prints_the_setup_code_once() {
    let kit = Kit::new(&[], None).await;
    let mut out: Vec<u8> = Vec::new();
    let printed = super::announce_setup(&kit.state, &mut out, "http://127.0.0.1:5999").await;
    assert!(printed);
    let text = String::from_utf8(out).unwrap();
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(text.contains("http://127.0.0.1:5999/setup"), "{text}");
    let code = text.split("setup code: ").nth(1).unwrap().split_whitespace().next().unwrap();
    assert_eq!(code.len(), 39, "{code}");

    // The printed code is the one that opens setup.
    let page = kit.get("/setup", &[HTML]).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(kit.state.identity.local().check_setup_code(code));
}

#[tokio::test]
async fn e2e_0120_start_prints_nothing_when_setup_is_not_needed() {
    // An administrator listed in the configuration: setup is not allowed.
    let kit = Kit::new(&["a@x.io"], None).await;
    let mut out: Vec<u8> = Vec::new();
    assert!(!super::announce_setup(&kit.state, &mut out, "http://x").await);
    assert!(out.is_empty());

    // An administrator already stored: setup is over.
    let kit = Kit::new(&[], None).await;
    kit.signed_in("boss@x.io", true).await;
    let mut out: Vec<u8> = Vec::new();
    assert!(!super::announce_setup(&kit.state, &mut out, "http://x").await);
    assert!(out.is_empty());
}
