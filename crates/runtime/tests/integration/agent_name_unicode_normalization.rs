//! Agent display names: NFC normalization, slug transliteration, and length limits.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use krewos_runtime::store::SqliteStore;
use krewos_runtime::{RuntimeApiState, RuntimeEventBus, store_api_test_router};
use serde_json::{Value, json};
use std::path::PathBuf;
use tower::ServiceExt;

const AGENTS_PATH: &str = "/api/agents";

fn temp_db_path(label: &str) -> PathBuf {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-agent-unicode-{label}-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir.join("store.sqlite")
}

fn app(label: &str) -> axum::Router {
    let path = temp_db_path(label);
    let store = SqliteStore::open(&path).expect("open");
    store.migrate().expect("migrate");
    store_api_test_router(RuntimeApiState::with_sqlite_store(
        RuntimeEventBus::new(),
        store,
    ))
}

async fn post_agent(app: &axum::Router, body: Value) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(AGENTS_PATH)
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .expect("request"),
        )
        .await
        .expect("response");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let wire =
        serde_json::from_slice(&bytes).unwrap_or(json!({ "raw": String::from_utf8_lossy(&bytes) }));
    (status, wire)
}

#[tokio::test]
async fn nfd_and_nfc_elodie_collide_with_409() {
    let app = app("nfd-nfc");
    let nfc = "Élodie";
    let nfd = "E\u{0301}lodie";

    let (status, body) = post_agent(&app, json!({ "name": nfc })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["id"].as_str(), Some("elodie"));

    let (status, dup) = post_agent(&app, json!({ "name": nfd })).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(dup["error"].as_str(), Some("agent_name_taken"));
}

#[tokio::test]
async fn diacritic_folded_agent_names_collide_with_409() {
    let app = app("diacritic-fold");

    let (status, body) = post_agent(&app, json!({ "name": "Élodie" })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["id"].as_str(), Some("elodie"));

    for duplicate in ["elodie", "ELODIE", "Elodie", "E\u{0301}lodie", "ÉLODIE"] {
        let (status, dup) = post_agent(&app, json!({ "name": duplicate })).await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "expected 409 for duplicate {duplicate:?}, got {status} {dup}"
        );
        assert_eq!(dup["error"].as_str(), Some("agent_name_taken"));
    }

    // Reverse direction: unaccented first, then accented variant collides.
    let (status, francois) = post_agent(&app, json!({ "name": "Francois" })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(francois["id"].as_str(), Some("francois"));

    let (status, dup) = post_agent(&app, json!({ "name": "François" })).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(dup["error"].as_str(), Some("agent_name_taken"));
}

#[tokio::test]
async fn empty_or_whitespace_name_is_invalid_name_not_json_error() {
    let app = app("empty");
    for name in ["", "   ", "\t"] {
        let (status, body) = post_agent(&app, json!({ "name": name })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"].as_str(), Some("invalid_name"));
        assert!(
            body.get("detail").and_then(|v| v.as_str()).is_some(),
            "expected detail for empty name, got {body}"
        );
        assert_ne!(
            body["detail"].as_str(),
            Some("request body is not valid JSON")
        );
    }
}

#[tokio::test]
async fn name_over_64_chars_after_trim_is_invalid_name() {
    let app = app("long-name");
    let long = "a".repeat(65);
    let (status, body) = post_agent(&app, json!({ "name": long })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"].as_str(), Some("invalid_name"));
}

#[tokio::test]
async fn cjk_fullwidth_and_emoji_names_create_agents_with_generated_or_transliterated_ids() {
    let app = app("cjk");

    let (status, li) = post_agent(&app, json!({ "name": "李" })).await;
    assert_eq!(status, StatusCode::OK);
    let li_id = li["id"].as_str().expect("id");
    assert!(
        li_id.starts_with("agent-") || li_id == "li",
        "李 must not slug to empty/lodie; got {li_id}"
    );

    let (status, jack) = post_agent(&app, json!({ "name": "Ｊａｃｋ" })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(jack["id"].as_str(), Some("jack"));

    let (status, mask) = post_agent(&app, json!({ "name": "🎭" })).await;
    assert_eq!(status, StatusCode::OK);
    let mask_id = mask["id"].as_str().expect("emoji id");
    assert!(
        !mask_id.is_empty() && mask_id != "lodie",
        "emoji name must not produce an empty or mojibake slug, got {mask_id}"
    );
}
