//! `GET /api/agents/{agent_id}/messages` — canonical DM transcript.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use krewos_runtime::store::{MessageRole, SqliteStore};
use krewos_runtime::{RuntimeApiState, RuntimeEventBus, store_api_test_router};
use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use tower::ServiceExt;

fn agent_messages_path(agent_id: &str) -> String {
    format!("/api/agents/{agent_id}/messages")
}

fn temp_db_path(label: &str) -> PathBuf {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-get-agent-messages-{label}-{}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("temp dir");
    dir.join("store.sqlite")
}

fn open_migrated_store(label: &str) -> SqliteStore {
    let path = temp_db_path(label);
    let store = SqliteStore::open(&path).expect("open sqlite");
    store.migrate().expect("migrate");
    store
}

async fn get_messages(app: &axum::Router, agent_id: &str) -> axum::http::Response<Body> {
    app.clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(agent_messages_path(agent_id))
                .body(Body::empty())
                .expect("get request"),
        )
        .await
        .expect("get response")
}

async fn response_json(response: axum::http::Response<Body>) -> Value {
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body collect")
        .to_bytes();
    serde_json::from_slice(&bytes).unwrap_or_else(|e| {
        panic!("GET agent messages must return JSON: {e}");
    })
}

#[tokio::test]
async fn get_agent_messages_unknown_agent_is_404() {
    let store = open_migrated_store("unknown-agent");
    let app = store_api_test_router(RuntimeApiState::with_sqlite_store(
        RuntimeEventBus::new(),
        store,
    ));

    let response = get_messages(&app, "missing-agent").await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn get_agent_messages_empty_when_no_dm_thread() {
    let store = open_migrated_store("no-dm");
    let agent = store.create_agent("Solo").expect("agent");
    let app = store_api_test_router(RuntimeApiState::with_sqlite_store(
        RuntimeEventBus::new(),
        store,
    ));

    let response = get_messages(&app, &agent.id).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response_json(response).await;
    let rows = body
        .get("messages")
        .and_then(|v| v.as_array())
        .expect("messages array");
    assert!(rows.is_empty());
}

#[tokio::test]
async fn get_agent_messages_returns_dm_transcript() {
    let store = open_migrated_store("dm-transcript");
    let agent = store.create_agent("Chat").expect("agent");
    let thread = store.create_thread(&agent.id).expect("dm");
    store
        .append_message(&thread.id, MessageRole::User, "hello")
        .expect("user");
    store
        .append_message(&thread.id, MessageRole::Assistant, "hi")
        .expect("assistant");

    let app = store_api_test_router(RuntimeApiState::with_sqlite_store(
        RuntimeEventBus::new(),
        store,
    ));

    let response = get_messages(&app, &agent.id).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response_json(response).await;
    let rows = body
        .get("messages")
        .and_then(|v| v.as_array())
        .expect("messages array");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].get("role").and_then(|v| v.as_str()), Some("user"));
    assert_eq!(
        rows[1].get("role").and_then(|v| v.as_str()),
        Some("assistant")
    );
    assert_eq!(body.get("has_more").and_then(|v| v.as_bool()), Some(false));
    assert!(body["next_cursor"].is_null());
}

#[tokio::test]
async fn get_agent_messages_paginates_backwards_and_validates_query() {
    let store = open_migrated_store("dm-pagination");
    let agent = store.create_agent("Chat").expect("agent");
    let thread = store.create_thread(&agent.id).expect("dm");
    let mut ids = Vec::new();
    for i in 1..=55 {
        let m = store
            .append_message(&thread.id, MessageRole::User, &format!("msg-{i}"))
            .expect("msg");
        ids.push(m.id);
    }

    let app = store_api_test_router(RuntimeApiState::with_sqlite_store(
        RuntimeEventBus::new(),
        store,
    ));

    // Default limit is 50 (returns msg-6 .. msg-55).
    let response = get_messages(&app, &agent.id).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response_json(response).await;
    let rows = body["messages"].as_array().expect("messages");
    assert_eq!(rows.len(), 50);
    assert_eq!(rows[0]["id"].as_str(), Some(ids[5].as_str()));
    assert_eq!(rows[49]["id"].as_str(), Some(ids[54].as_str()));
    assert_eq!(body["has_more"].as_bool(), Some(true));
    assert_eq!(body["next_cursor"].as_str(), Some(ids[5].as_str()));

    // Walk older page with ?before=<next_cursor>&limit=10 -> returns msg-1 .. msg-5.
    let older_uri = format!(
        "{}?before={}&limit=10",
        agent_messages_path(&agent.id),
        ids[5]
    );
    let older_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(older_uri)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(older_resp.status(), StatusCode::OK);
    let older_body = response_json(older_resp).await;
    let older_rows = older_body["messages"].as_array().expect("older messages");
    assert_eq!(older_rows.len(), 5);
    assert_eq!(older_rows[0]["id"].as_str(), Some(ids[0].as_str()));
    assert_eq!(older_rows[4]["id"].as_str(), Some(ids[4].as_str()));
    assert_eq!(older_body["has_more"].as_bool(), Some(false));
    assert!(older_body["next_cursor"].is_null());

    // Invalid limit (0 or > 200) -> 400 invalid_limit.
    for bad_limit in ["0", "201"] {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!(
                        "{}?limit={bad_limit}",
                        agent_messages_path(&agent.id)
                    ))
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("resp");
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let err = response_json(resp).await;
        assert_eq!(err["error"].as_str(), Some("invalid_limit"));
    }

    // Invalid cursor -> 400 invalid_cursor.
    let bad_cursor_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!(
                    "{}?before=msg-nonexistent",
                    agent_messages_path(&agent.id)
                ))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(bad_cursor_resp.status(), StatusCode::BAD_REQUEST);
    let err = response_json(bad_cursor_resp).await;
    assert_eq!(err["error"].as_str(), Some("invalid_cursor"));
}
