//! `GET /api/agents/{agent_id}/threads/{thread_id}/messages` — transcript with roles.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use krewos_runtime::store::SqliteStore;
use krewos_runtime::{
    RuntimeApiState, RuntimeEventBus, agent_loop::ByokCredentials, store_api_test_router,
};
use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use tower::ServiceExt;

const TEST_SERVER_BYOK_SECRET: &str = "krewos-red-byok-secret-not-real-openrouter-key";

fn temp_db_path(label: &str) -> PathBuf {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-thread-messages-{label}-{}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("temp dir");
    dir.join("store.sqlite")
}

fn app_with_store(store: SqliteStore) -> axum::Router {
    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        bus,
        ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET),
        store,
    );
    store_api_test_router(state)
}

async fn json_body(response: axum::response::Response) -> Value {
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    serde_json::from_slice(&bytes).expect("json")
}

#[tokio::test]
async fn get_thread_messages_returns_user_and_assistant_roles() {
    let store = SqliteStore::open(temp_db_path("roles")).expect("open");
    store.migrate().expect("migrate");
    let agent = store.create_agent("Research").expect("agent");
    let (thread, user, assistant) = store
        .create_thread_and_append_turn_messages(&agent.id, "hello crew", "assistant reply")
        .expect("turn");

    let app = app_with_store(store);
    let uri = format!("/api/agents/{}/threads/{}/messages", agent.id, thread.id);
    let response = app
        .oneshot(
            Request::builder()
                .uri(&uri)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = json_body(response).await;
    let messages = body
        .get("messages")
        .and_then(|v| v.as_array())
        .expect("messages array");
    assert_eq!(messages.len(), 2);
    assert_eq!(
        messages[0].get("role").and_then(|v| v.as_str()),
        Some("user")
    );
    assert_eq!(
        messages[0].get("body").and_then(|v| v.as_str()),
        Some("hello crew")
    );
    assert_eq!(
        messages[1].get("role").and_then(|v| v.as_str()),
        Some("assistant")
    );
    assert_eq!(
        messages[1].get("agent_id").and_then(|v| v.as_str()),
        Some(agent.id.as_str()),
        "1:1 assistant rows must attribute agent_id while role stays assistant"
    );
    assert_eq!(
        messages[1].get("id").and_then(|v| v.as_str()),
        Some(assistant.id.as_str())
    );
    assert_eq!(
        messages[0].get("id").and_then(|v| v.as_str()),
        Some(user.id.as_str())
    );
}

#[tokio::test]
async fn get_thread_messages_unknown_thread_is_404() {
    let store = SqliteStore::open(temp_db_path("404")).expect("open");
    store.migrate().expect("migrate");
    let agent = store.create_agent("A").expect("agent");

    let app = app_with_store(store);
    let response = app
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/agents/{}/threads/missing-thread/messages",
                    agent.id
                ))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn get_thread_messages_paginates_circle_and_dm_threads_with_cursor() {
    let store = SqliteStore::open(temp_db_path("circle-pagination")).expect("open");
    store.migrate().expect("migrate");
    let a = store.create_agent("Alpha").expect("a");
    let b = store.create_agent("Beta").expect("b");
    let (circle, _) = store
        .create_group_thread(&[a.id.clone(), b.id.clone()])
        .expect("circle");

    let mut ids = Vec::new();
    for i in 1..=6 {
        let m = if i % 2 == 1 {
            store
                .append_message(
                    &circle.id,
                    krewos_runtime::store::MessageRole::User,
                    &format!("u-{i}"),
                )
                .expect("user")
        } else {
            store
                .append_group_assistant_message(&circle.id, &a.id, &format!("a-{i}"))
                .expect("assistant")
        };
        ids.push(m.id);
    }

    let app = app_with_store(store);

    // Latest 3 messages on the circle thread.
    let page1_uri = format!(
        "/api/agents/{}/threads/{}/messages?limit=3",
        a.id, circle.id
    );
    let resp1 = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(&page1_uri)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(resp1.status(), StatusCode::OK);
    let body1 = json_body(resp1).await;
    let msgs1 = body1["messages"].as_array().expect("msgs1");
    assert_eq!(msgs1.len(), 3);
    assert_eq!(msgs1[0]["id"].as_str(), Some(ids[3].as_str()));
    assert_eq!(msgs1[2]["id"].as_str(), Some(ids[5].as_str()));
    assert_eq!(body1["has_more"].as_bool(), Some(true));
    assert_eq!(body1["next_cursor"].as_str(), Some(ids[3].as_str()));

    // Older 3 messages before cursor.
    let page2_uri = format!(
        "/api/agents/{}/threads/{}/messages?limit=3&before={}",
        a.id, circle.id, ids[3]
    );
    let resp2 = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(&page2_uri)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(resp2.status(), StatusCode::OK);
    let body2 = json_body(resp2).await;
    let msgs2 = body2["messages"].as_array().expect("msgs2");
    assert_eq!(msgs2.len(), 3);
    assert_eq!(msgs2[0]["id"].as_str(), Some(ids[0].as_str()));
    assert_eq!(msgs2[2]["id"].as_str(), Some(ids[2].as_str()));
    assert_eq!(body2["has_more"].as_bool(), Some(false));
    assert!(body2["next_cursor"].is_null());
}
