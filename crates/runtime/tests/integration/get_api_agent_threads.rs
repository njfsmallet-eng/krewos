//! `GET /api/agents/{agent_id}/threads` (SQLite store list).
//!
//! Path freeze: `/api/agents/{agent_id}/threads`. Ordering matches
//! [`krewos_runtime::store::SqliteStore::list_group_threads_for_agent`]. Unknown agent → 404 (not `[]`).
//! JSON shape aligns with web seam (`threads` array of `id`, `agent_id`, `created_at`, `title`).
//!
//! Challenge path, ordering, empty state, and unknown-agent fail-closed before GREEN.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use krewos_runtime::store::SqliteStore;
use krewos_runtime::{RuntimeApiState, RuntimeEventBus, store_api_test_router};
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use tower::ServiceExt;

const THREADS_PATH_TEMPLATE: &str = "/api/agents/{agent_id}/threads";

fn agent_threads_path(agent_id: &str) -> String {
    THREADS_PATH_TEMPLATE.replace("{agent_id}", agent_id)
}

fn temp_db_path(label: &str) -> PathBuf {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-red-get-threads-{label}-{}",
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

async fn get_threads(app: &axum::Router, agent_id: &str) -> axum::http::Response<Body> {
    app.clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(agent_threads_path(agent_id))
                .body(Body::empty())
                .expect("get request"),
        )
        .await
        .expect("get response")
}

async fn response_json(response: axum::http::Response<Body>) -> Value {
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body collect")
        .to_bytes();
    let text = String::from_utf8_lossy(&bytes);
    serde_json::from_str(&text).unwrap_or_else(|e| {
        panic!("GET threads must return JSON (status {status}): {e}; body={text:?}")
    })
}

fn parse_threads_array(body: &Value) -> Vec<Value> {
    body.get("threads")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_else(|| panic!("GET threads JSON must expose a `threads` array, got: {body}"))
}

fn assert_thread_row_shape(row: &Value, expected_agent_id: &str) {
    let obj = row.as_object().expect("thread row must be an object");
    for key in ["id", "agent_id", "created_at", "title"] {
        assert!(
            obj.get(key).and_then(|v| v.as_str()).is_some(),
            "thread row must include string `{key}`, got: {row}"
        );
    }
    assert_eq!(
        obj.get("agent_id").and_then(|v| v.as_str()),
        Some(expected_agent_id)
    );
    for forbidden in [
        "api_key",
        "byok",
        "authorization",
        "secret",
        "stored_sentinel",
    ] {
        assert!(
            !obj.contains_key(forbidden),
            "thread list JSON must not include `{forbidden}`, got: {row}"
        );
    }
}

#[tokio::test]
async fn get_agent_threads_path_and_list_shape_match_ui_seam() {
    let store = open_migrated_store("list-shape");
    let a = store.create_agent("List Agent").expect("agent");
    let b = store.create_agent("Peer").expect("peer");
    let _dm = store.create_thread(&a.id).expect("private dm");
    store
        .create_group_thread(&[a.id.clone(), b.id.clone()])
        .expect("group a");
    store
        .create_group_thread(&[a.id.clone(), b.id.clone()])
        .expect("group b");

    let bus = RuntimeEventBus::new();
    let app = store_api_test_router(RuntimeApiState::with_sqlite_store(bus, store));

    let response = get_threads(&app, &a.id).await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "GET {} must succeed when agent exists",
        agent_threads_path(&a.id)
    );

    let body = response_json(response).await;
    let rows = parse_threads_array(&body);
    assert_eq!(
        rows.len(),
        2,
        "must list group threads only (no private DM)"
    );
    for row in &rows {
        assert_thread_row_shape(row, &a.id);
        assert_eq!(row.get("kind").and_then(|v| v.as_str()), Some("group"));
    }
}

#[tokio::test]
async fn get_agent_threads_returns_store_order_created_at_then_id() {
    let store = open_migrated_store("list-order");
    let a = store.create_agent("Order Agent").expect("agent");
    let b = store.create_agent("Peer").expect("peer");
    let (g1, _) = store
        .create_group_thread(&[a.id.clone(), b.id.clone()])
        .expect("group 1");
    let (g2, _) = store
        .create_group_thread(&[a.id.clone(), b.id.clone()])
        .expect("group 2");

    let listed = store
        .list_group_threads_for_agent(&a.id)
        .expect("store ordering reference");
    let expected_ids: Vec<String> = listed.iter().map(|t| t.id.clone()).collect();
    assert_eq!(expected_ids, vec![g1.id, g2.id]);

    let bus = RuntimeEventBus::new();
    let app = store_api_test_router(RuntimeApiState::with_sqlite_store(bus, store));

    let response = get_threads(&app, &a.id).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response_json(response).await;
    let rows = parse_threads_array(&body);
    let api_ids: Vec<String> = rows
        .iter()
        .map(|row| {
            row.get("id")
                .and_then(|v| v.as_str())
                .expect("id")
                .to_string()
        })
        .collect();
    assert_eq!(
        api_ids, expected_ids,
        "GET list must match SqliteStore::list_group_threads_for_agent order (created_at, id)"
    );
}

#[tokio::test]
async fn get_agent_threads_empty_array_when_agent_has_no_threads() {
    let store = open_migrated_store("empty-threads");
    let agent = store
        .create_agent("Empty Threads Agent")
        .expect("create agent");
    assert_eq!(
        store
            .count_threads_for_agent(&agent.id)
            .expect("count threads"),
        0
    );

    let bus = RuntimeEventBus::new();
    let app = store_api_test_router(RuntimeApiState::with_sqlite_store(bus, store));

    let response = get_threads(&app, &agent.id).await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "known agent with zero threads must not 404"
    );
    let body = response_json(response).await;
    assert_eq!(
        body,
        json!({ "threads": [] }),
        "known agent, no threads → 200 + empty threads array"
    );
    let rows = parse_threads_array(&body);
    assert!(rows.is_empty());
}

#[tokio::test]
async fn get_agent_threads_unknown_agent_is_not_found_fail_closed() {
    let store = open_migrated_store("unknown-agent");
    let bus = RuntimeEventBus::new();
    let app = store_api_test_router(RuntimeApiState::with_sqlite_store(bus, store));

    let unknown = "agent-does-not-exist-get-threads";
    let response = get_threads(&app, unknown).await;
    assert_eq!(
        response.status(),
        StatusCode::NOT_FOUND,
        "unknown agent_id must fail-closed with 404, not an empty list"
    );

    let body = response_json(response).await;
    assert!(
        body.get("threads").is_none(),
        "404 must not masquerade as empty list JSON, got: {body}"
    );
}

#[tokio::test]
async fn get_agent_threads_documents_frozen_path_template() {
    assert_eq!(THREADS_PATH_TEMPLATE, "/api/agents/{agent_id}/threads");
    assert_eq!(
        agent_threads_path("research-bot"),
        "/api/agents/research-bot/threads"
    );
    let _ = json!({ "threads": [] });
}
