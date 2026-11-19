//! POST /api/turns returns the persisted assistant row id (not a placeholder).

use axum::body::Body;
use axum::http::{Request, StatusCode};
use krewos_runtime::store::{MessageRole, SqliteStore, schema_sql};
use krewos_runtime::{
    RuntimeApiState, RuntimeEventBus, agent_loop::ByokCredentials, events_test_router_state,
};
use serde_json::json;
use std::fs;
use std::path::PathBuf;
use tower::ServiceExt;

const TURNS_PATH: &str = "/api/turns";
const TEST_SERVER_BYOK_SECRET: &str = "krewos-red-byok-secret-not-real-openrouter-key";

fn temp_db_path(label: &str) -> PathBuf {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-assistant-id-{label}-{}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("temp dir");
    dir.join("store.sqlite")
}

fn seed_agent(path: &PathBuf, agent_id: &str) {
    let conn = rusqlite::Connection::open(path).expect("seed open");
    conn.execute_batch(schema_sql()).expect("seed schema");
    conn.execute(
        "INSERT INTO agents (id, name, created_at) VALUES (?1, ?2, ?3)",
        rusqlite::params![agent_id, "Turn Agent", "2026-01-01T00:00:00Z"],
    )
    .expect("seed agent");
}

fn app_with_store(path: &PathBuf) -> axum::Router {
    let store = SqliteStore::open(path).expect("open store");
    let state = RuntimeApiState::with_server_byok_stub_llm(
        RuntimeEventBus::new(),
        ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET),
    )
    .with_attached_sqlite_store(store);
    events_test_router_state(state)
}

async fn post_turn_valid(
    app: &axum::Router,
    body: serde_json::Value,
) -> axum::http::Response<Body> {
    app.clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(TURNS_PATH)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .expect("request"),
        )
        .await
        .expect("response")
}

#[tokio::test]
async fn post_turn_completed_assistant_message_id_matches_sqlite_row() {
    let path = temp_db_path("assistant-id-wire");
    let agent_id = "agent-assistant-id-wire";
    seed_agent(&path, agent_id);
    let app = app_with_store(&path);

    let response = post_turn_valid(
        &app,
        json!({
            "agent_id": agent_id,
            "message": "hello persistence",
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let wire: serde_json::Value = serde_json::from_slice(&body).expect("json");
    let assistant_message_id = wire
        .get("completed")
        .and_then(|c| c.get("assistant_message_id"))
        .and_then(|v| v.as_str())
        .expect("completed.assistant_message_id");
    assert_ne!(assistant_message_id, "msg-assistant-red");

    let thread_id = wire
        .get("completed")
        .and_then(|c| c.get("thread_id"))
        .and_then(|v| v.as_str())
        .expect("completed.thread_id");

    let audit = SqliteStore::open(&path).expect("audit");
    let assistant = audit
        .list_messages_for_thread(thread_id)
        .expect("messages")
        .into_iter()
        .find(|m| m.role == MessageRole::Assistant)
        .expect("assistant row");
    assert_eq!(assistant.id, assistant_message_id);
}
