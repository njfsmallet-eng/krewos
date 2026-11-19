//! `/api/*` client errors must return `{"error","detail"}` JSON (no empty bodies).

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use krewos_runtime::store::SqliteStore;
use krewos_runtime::{
    RuntimeApiState, RuntimeEventBus, store_api_test_router, store_api_test_router_with_body_limit,
};
use serde_json::{Value, json};
use std::path::PathBuf;
use tower::ServiceExt;

fn temp_db_path(label: &str) -> PathBuf {
    let dir =
        crate::test_temp_dir().join(format!("krewos-api-errors-{label}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir.join("store.sqlite")
}

fn migrated_store(label: &str) -> SqliteStore {
    let path = temp_db_path(label);
    let store = SqliteStore::open(&path).expect("open");
    store.migrate().expect("migrate");
    store
}

fn app(store: SqliteStore) -> axum::Router {
    store_api_test_router(RuntimeApiState::with_sqlite_store(
        RuntimeEventBus::new(),
        store,
    ))
}

fn app_small_body_limit(store: SqliteStore) -> axum::Router {
    store_api_test_router_with_body_limit(
        RuntimeApiState::with_sqlite_store(RuntimeEventBus::new(), store),
        64,
    )
}

async fn request(
    app: &axum::Router,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(path);
    let req = if let Some(text) = body {
        builder = builder.header(axum::http::header::CONTENT_TYPE, "application/json");
        builder.body(Body::from(text.to_string())).expect("body")
    } else {
        builder.body(Body::empty()).expect("body")
    };
    let response = app.clone().oneshot(req).await.expect("response");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("collect")
        .to_bytes();
    let wire: Value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({ "non_json_body": String::from_utf8_lossy(&bytes) }));
    (status, wire)
}

fn assert_api_error(wire: &Value, error: &str) {
    assert_eq!(
        wire.get("error").and_then(|v| v.as_str()),
        Some(error),
        "body: {wire}"
    );
    assert!(
        wire.get("detail").and_then(|v| v.as_str()).is_some(),
        "detail required, body: {wire}"
    );
}

#[tokio::test]
async fn post_agents_invalid_json_and_unknown_field_and_not_found() {
    let store = migrated_store("agents");
    let app = app(store);

    let (status, wire) = request(&app, "POST", "/api/agents", Some("{not json")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_api_error(&wire, "invalid_json");

    let (status, wire) = request(
        &app,
        "POST",
        "/api/agents",
        Some(r#"{"name":"A","extra":1}"#),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_api_error(&wire, "unprocessable_entity");

    let (status, wire) = request(&app, "DELETE", "/api/agents/no-such-agent", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_api_error(&wire, "not_found");
}

#[tokio::test]
async fn post_threads_bad_kind_not_found_and_unprocessable() {
    let store = migrated_store("threads");
    let agent = store.create_agent("Ada").expect("agent");
    let beta = store.create_agent("Beta").expect("beta");
    let app = app(store);

    let (status, wire) = request(
        &app,
        "POST",
        "/api/threads",
        Some(r#"{"kind":"dm","members":[]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_api_error(&wire, "bad_request");

    let (status, wire) = request(
        &app,
        "POST",
        "/api/threads",
        Some(r#"{"kind":"group","members":["ghost-a","ghost-b"]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_api_error(&wire, "not_found");

    let (status, wire) = request(
        &app,
        "POST",
        "/api/threads",
        Some(&format!(
            r#"{{"kind":"group","members":["{}","{}"],"oops":true}}"#,
            agent.id, beta.id
        )),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_api_error(&wire, "unprocessable_entity");
}

#[tokio::test]
async fn patch_thread_not_found_returns_json_error() {
    let store = migrated_store("patch-thread");
    let app = app(store);
    let (status, wire) = request(
        &app,
        "PATCH",
        "/api/threads/missing-thread",
        Some(r#"{"title":"x"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_api_error(&wire, "not_found");
}

#[tokio::test]
async fn post_turns_invalid_json_not_found_and_unprocessable() {
    let store = migrated_store("turns");
    let app = app(store);

    let (status, wire) = request(&app, "POST", "/api/turns", Some("{")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_api_error(&wire, "invalid_json");

    let (status, wire) = request(
        &app,
        "POST",
        "/api/turns",
        Some(r#"{"agent_id":"ghost","message":"hi"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_api_error(&wire, "not_found");

    let (status, wire) = request(
        &app,
        "POST",
        "/api/turns",
        Some(r#"{"agent_id":"a","message":"m","nope":1}"#),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_api_error(&wire, "unprocessable_entity");
}

#[tokio::test]
async fn agent_subresource_list_routes_not_found_json() {
    let store = migrated_store("subroutes");
    let app = app(store);

    for path in [
        "/api/agents/ghost-agent/threads",
        "/api/agents/ghost-agent/messages",
        "/api/agents/ghost-agent/threads/t1/messages",
    ] {
        let (status, wire) = request(&app, "GET", path, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "path {path}");
        assert_api_error(&wire, "not_found");
    }
}

#[tokio::test]
async fn unknown_api_route_returns_404_json_not_found() {
    let store = migrated_store("unknown-route");
    let app = app(store);
    let (status, wire) = request(&app, "GET", "/api/no-such-endpoint", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_api_error(&wire, "not_found");
}

#[tokio::test]
async fn patch_agent_invalid_path_percent_returns_400_json() {
    let store = migrated_store("patch-percent");
    let agent = store.create_agent("Ada").expect("agent");
    let app = app(store);
    let (status, wire) = request(&app, "PATCH", "/api/agents/%FF", Some(r#"{"title":"x"}"#)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_api_error(&wire, "bad_request");

    let (status, wire) = request(
        &app,
        "PATCH",
        &format!("/api/agents/{}", agent.id),
        Some(r#"{"title":"ok"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        wire.get("title").and_then(|v| v.as_str()),
        Some("ok"),
        "valid patch still works: {wire}"
    );
}

#[tokio::test]
async fn parameterized_api_paths_invalid_utf8_return_400_json() {
    let store = migrated_store("path-percent-all");
    let app = app(store);

    let cases: Vec<(&str, &str, Option<&str>)> = vec![
        ("PATCH", "/api/agents/%FF", Some(r#"{"title":"x"}"#)),
        ("DELETE", "/api/agents/%FF", None),
        ("GET", "/api/agents/%FF/threads", None),
        ("GET", "/api/agents/%FF/messages", None),
        ("GET", "/api/agents/%FF/threads/%FF/messages", None),
        ("PATCH", "/api/threads/%FF", Some(r#"{"title":"x"}"#)),
        ("DELETE", "/api/threads/%FF", None),
        ("GET", "/api/threads/%FF/whispers", None),
    ];
    for (method, path, body) in cases {
        let (status, wire) = request(&app, method, path, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{method} {path}");
        assert_eq!(
            wire.get("error").and_then(|v| v.as_str()),
            Some("bad_request"),
            "{method} {path} body={wire}"
        );
    }
}

#[tokio::test]
async fn list_agents_without_store_returns_503_json() {
    let app = store_api_test_router(RuntimeApiState::new(RuntimeEventBus::new()));
    let (status, wire) = request(&app, "GET", "/api/agents", None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_api_error(&wire, "service_unavailable");
}

#[tokio::test]
async fn oversized_request_body_returns_413_json() {
    let store = migrated_store("413");
    let app = app_small_body_limit(store);
    let huge = "x".repeat(256);
    let (status, wire) = request(
        &app,
        "POST",
        "/api/agents",
        Some(&format!(r#"{{"name":"{huge}"}}"#)),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_api_error(&wire, "payload_too_large");
}
