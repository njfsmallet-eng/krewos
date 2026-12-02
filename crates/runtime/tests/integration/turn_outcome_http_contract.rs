//! `POST /api/turns` maps every non-success outcome to JSON errors and `turn_status` on the user row.

use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode};
use axum::response::IntoResponse;
use http_body_util::BodyExt;
use krewos_runtime::store::{MessageRole, SqliteStore, schema_sql};
use krewos_runtime::{ByokCredentials, RuntimeApiState, RuntimeEventBus, store_api_test_router};
use serde_json::{Value, json};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::{JoinHandle, sleep};
use std::time::Duration;
use tokio::sync::oneshot;
use tower::ServiceExt;

const TURNS_PATH: &str = "/api/turns";
const TEST_BYOK: &str = "krewos-red-byok-secret-not-real-llm-key";
const TEST_MODEL: &str = "krewos-fixture-llm-model";

fn temp_db_path(label: &str) -> PathBuf {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-turn-outcome-{label}-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir.join("store.sqlite")
}

fn seed_agent(path: &PathBuf, agent_id: &str) {
    let conn = rusqlite::Connection::open(path).expect("seed");
    conn.execute_batch(schema_sql()).expect("schema");
    conn.execute(
        "INSERT INTO agents (id, name, created_at) VALUES (?1, ?2, ?3)",
        rusqlite::params![agent_id, "Agent", "2026-01-01T00:00:00Z"],
    )
    .expect("agent");
}

async fn response_json(response: axum::http::Response<Body>) -> (StatusCode, Value) {
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let wire = serde_json::from_slice(&bytes).unwrap_or(json!({}));
    (status, wire)
}

async fn post_turn(app: &axum::Router, body: Value) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(TURNS_PATH)
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .expect("request"),
        )
        .await
        .expect("response");
    response_json(response).await
}

async fn list_thread_messages(app: &axum::Router, agent_id: &str, thread_id: &str) -> Vec<Value> {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!(
                    "/api/agents/{agent_id}/threads/{thread_id}/messages"
                ))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let wire: Value = serde_json::from_slice(&bytes).expect("json");
    wire["messages"]
        .as_array()
        .cloned()
        .expect("messages array")
}

fn assert_agent_store_empty(store: &SqliteStore, agent_id: &str) {
    assert_eq!(
        store
            .count_threads_for_agent(agent_id)
            .expect("thread count"),
        0,
        "refusal must not create threads for {agent_id}"
    );
    assert!(
        store
            .list_threads_for_agent(agent_id)
            .expect("list threads")
            .iter()
            .all(|thread| {
                store
                    .count_messages_for_thread(&thread.id)
                    .expect("message count")
                    == 0
            }),
        "refusal must not create messages for {agent_id}"
    );
}

fn assert_agent_store_messages_empty(store: &SqliteStore, agent_id: &str) {
    for thread in store
        .list_threads_for_agent(agent_id)
        .expect("list threads")
    {
        assert_eq!(
            store
                .count_messages_for_thread(&thread.id)
                .expect("message count"),
            0,
            "refusal must not leave messages in thread {}",
            thread.id
        );
    }
}

fn assert_error_contract(
    status: StatusCode,
    wire: &Value,
    expected_status: StatusCode,
    error: &str,
) {
    assert_eq!(status, expected_status, "status for {error}");
    assert_eq!(wire.get("error").and_then(|v| v.as_str()), Some(error));
    assert!(
        wire.get("detail").and_then(|v| v.as_str()).is_some(),
        "detail required: {wire}"
    );
    assert!(wire.get("assistant_message_id").is_none());
}

async fn assert_user_row_marker(
    app: &axum::Router,
    path: &PathBuf,
    agent_id: &str,
    turn_status: &str,
) {
    let store = SqliteStore::open(path).expect("reopen");
    store.migrate().expect("migrate");
    let thread = store
        .list_threads_for_agent(agent_id)
        .expect("threads")
        .into_iter()
        .next()
        .expect("dm thread");
    let rows = list_thread_messages(app, agent_id, &thread.id).await;
    let user = rows
        .iter()
        .find(|m| m.get("role").and_then(|r| r.as_str()) == Some("user"))
        .expect("user row in transcript API");
    assert_eq!(
        user.get("turn_status").and_then(|v| v.as_str()),
        Some(turn_status),
        "transcript must expose turn_status: {user}"
    );
    let sqlite_rows = store
        .list_messages_for_thread(&thread.id)
        .expect("sqlite rows");
    assert_eq!(sqlite_rows.len(), 1);
    assert_eq!(sqlite_rows[0].role, MessageRole::User);
    assert_eq!(sqlite_rows[0].turn_status.as_deref(), Some(turn_status));
    assert!(
        sqlite_rows.iter().all(|m| m.role != MessageRole::Assistant),
        "no assistant row on failure"
    );
}

#[derive(Clone)]
enum MockMode {
    Unauthorized,
    Forbidden,
    Upstream500,
    RateLimitAlways,
}

#[derive(Clone)]
struct MockState {
    mode: MockMode,
    request_count: Arc<AtomicUsize>,
}

async fn mock_chat(State(state): State<MockState>) -> impl axum::response::IntoResponse {
    state.request_count.fetch_add(1, Ordering::SeqCst);
    match state.mode {
        MockMode::Unauthorized => (
            StatusCode::UNAUTHORIZED,
            axum::Json(json!({ "error": "invalid key" })),
        )
            .into_response(),
        MockMode::Forbidden => (
            StatusCode::FORBIDDEN,
            axum::Json(json!({ "error": "forbidden key" })),
        )
            .into_response(),
        MockMode::Upstream500 => (
            StatusCode::INTERNAL_SERVER_ERROR,
            [(axum::http::header::RETRY_AFTER, "0")],
            axum::Json(json!({ "error": "boom" })),
        )
            .into_response(),
        MockMode::RateLimitAlways => (
            StatusCode::TOO_MANY_REQUESTS,
            [(axum::http::header::RETRY_AFTER, "0")],
            axum::Json(json!({ "error": "rate limited" })),
        )
            .into_response(),
    }
}

struct MockHandle {
    base_url: String,
    request_count: Arc<AtomicUsize>,
    shutdown: oneshot::Sender<()>,
    server: JoinHandle<()>,
}

fn spawn_mock(mode: MockMode) -> MockHandle {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let request_count = Arc::new(AtomicUsize::new(0));
    let app = axum::Router::new()
        .route("/v1/chat/completions", axum::routing::post(mock_chat))
        .with_state(MockState {
            mode,
            request_count: request_count.clone(),
        });
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let server = std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().expect("rt");
        rt.block_on(async {
            let _ = axum::serve(
                tokio::net::TcpListener::from_std(listener).expect("listener"),
                app,
            )
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await;
        });
    });
    sleep(Duration::from_millis(50));
    MockHandle {
        base_url: format!("http://127.0.0.1:{port}/v1"),
        request_count,
        shutdown: shutdown_tx,
        server,
    }
}

fn app_with_llm_url(path: &PathBuf, base_url: &str, agent_id: &str) -> axum::Router {
    seed_agent(path, agent_id);
    let store = SqliteStore::open(path).expect("open");
    store.migrate().expect("migrate");
    let state = RuntimeApiState::with_server_byok_openai_compat_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", TEST_BYOK),
        base_url,
        TEST_MODEL,
        store,
    );
    store_api_test_router(state)
}

#[tokio::test]
async fn turn_upstream_forbidden_403_maps_to_unauthorized_marker() {
    let mock = spawn_mock(MockMode::Forbidden);
    let path = temp_db_path("403");
    let agent_id = "agent-403-contract";
    let app = app_with_llm_url(&path, &mock.base_url, agent_id);

    let (status, wire) = post_turn(&app, json!({ "agent_id": agent_id, "message": "nope" })).await;
    assert_error_contract(
        status,
        &wire,
        StatusCode::BAD_GATEWAY,
        "upstream_unauthorized",
    );
    assert_user_row_marker(&app, &path, agent_id, "upstream_unauthorized").await;

    let _ = mock.shutdown.send(());
    mock.server.join().expect("join");
}

#[tokio::test]
async fn turn_upstream_unauthorized_502_marks_user_and_transcript() {
    let mock = spawn_mock(MockMode::Unauthorized);
    let path = temp_db_path("401");
    let agent_id = "agent-401-contract";
    let app = app_with_llm_url(&path, &mock.base_url, agent_id);

    let (status, wire) = post_turn(&app, json!({ "agent_id": agent_id, "message": "hello" })).await;
    assert_error_contract(
        status,
        &wire,
        StatusCode::BAD_GATEWAY,
        "upstream_unauthorized",
    );
    assert_user_row_marker(&app, &path, agent_id, "upstream_unauthorized").await;

    let (retry_status, _) = post_turn(
        &app,
        json!({ "agent_id": agent_id, "message": "after 401" }),
    )
    .await;
    assert_ne!(
        retry_status,
        StatusCode::CONFLICT,
        "thread must accept another turn after 401 (not turn_in_progress)"
    );

    let _ = mock.shutdown.send(());
    mock.server.join().expect("join");
}

#[tokio::test]
async fn turn_upstream_failed_500_marks_user_and_transcript() {
    let mock = spawn_mock(MockMode::Upstream500);
    let path = temp_db_path("500");
    let agent_id = "agent-500-contract";
    let app = app_with_llm_url(&path, &mock.base_url, agent_id);

    let (status, wire) = post_turn(&app, json!({ "agent_id": agent_id, "message": "boom" })).await;
    assert_error_contract(status, &wire, StatusCode::BAD_GATEWAY, "upstream_failed");
    assert_user_row_marker(&app, &path, agent_id, "upstream_failed").await;

    let _ = mock.shutdown.send(());
    mock.server.join().expect("join");
}

#[tokio::test]
async fn turn_upstream_rate_limited_502_marks_user_and_transcript() {
    let mock = spawn_mock(MockMode::RateLimitAlways);
    let path = temp_db_path("429");
    let agent_id = "agent-429-contract";
    let app = app_with_llm_url(&path, &mock.base_url, agent_id);

    let (status, wire) =
        post_turn(&app, json!({ "agent_id": agent_id, "message": "rate me" })).await;
    assert_error_contract(
        status,
        &wire,
        StatusCode::BAD_GATEWAY,
        "upstream_rate_limited",
    );
    assert_user_row_marker(&app, &path, agent_id, "upstream_rate_limited").await;
    assert!(
        mock.request_count.load(Ordering::SeqCst) >= 2,
        "must exhaust rate-limit retries"
    );

    let _ = mock.shutdown.send(());
    mock.server.join().expect("join");
}

#[tokio::test]
async fn turn_upstream_unreachable_502_marks_user_and_transcript() {
    let path = temp_db_path("unreachable");
    let agent_id = "agent-unreach-contract";
    seed_agent(&path, agent_id);
    let store = SqliteStore::open(&path).expect("open");
    store.migrate().expect("migrate");
    let state = RuntimeApiState::with_server_byok(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", TEST_BYOK),
    )
    .with_openai_compat_config(
        krewos_runtime::OpenAiCompatConfig::new("http://127.0.0.1:9/v1", TEST_MODEL)
            .with_max_retries(0),
    )
    .with_attached_sqlite_store(store);
    let app = store_api_test_router(state);

    let (status, wire) =
        post_turn(&app, json!({ "agent_id": agent_id, "message": "no host" })).await;
    assert_error_contract(
        status,
        &wire,
        StatusCode::BAD_GATEWAY,
        "upstream_unreachable",
    );
    assert_user_row_marker(&app, &path, agent_id, "upstream_unreachable").await;
}

#[tokio::test]
async fn turn_missing_byok_503_json_no_user_row() {
    let path = temp_db_path("no-byok");
    seed_agent(&path, "agent-no-byok");
    let store = SqliteStore::open(&path).expect("open");
    store.migrate().expect("migrate");
    let app = store_api_test_router(RuntimeApiState::with_sqlite_store(
        RuntimeEventBus::new(),
        store,
    ));

    let (status, wire) = post_turn(
        &app,
        json!({ "agent_id": "agent-no-byok", "message": "hi" }),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        wire.get("error").and_then(|v| v.as_str()),
        Some("missing_byok")
    );
    assert!(
        wire.get("detail").and_then(|v| v.as_str()).is_some(),
        "detail required: {wire}"
    );

    let store = SqliteStore::open(&path).expect("audit");
    assert_agent_store_empty(&store, "agent-no-byok");
}

/// BYOK present but no usable provider: the refusal surfaces after the user row was saved early.
/// Refusals fail closed, so that row must be dropped again (no history, no dream input).
#[tokio::test]
async fn turn_missing_provider_after_early_persist_drops_user_row() {
    let path = temp_db_path("byok-no-provider");
    seed_agent(&path, "agent-byok-no-provider");
    let store = SqliteStore::open(&path).expect("open");
    store.migrate().expect("migrate");
    let app = store_api_test_router(
        RuntimeApiState::with_server_byok(
            RuntimeEventBus::new(),
            ByokCredentials::new("openrouter", TEST_BYOK),
        )
        .with_attached_sqlite_store(store),
    );

    let (status, wire) = post_turn(
        &app,
        json!({ "agent_id": "agent-byok-no-provider", "message": "hi" }),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "wire: {wire}");
    assert_eq!(
        wire.get("error").and_then(|v| v.as_str()),
        Some("missing_byok")
    );

    let store = SqliteStore::open(&path).expect("audit");
    assert_agent_store_messages_empty(&store, "agent-byok-no-provider");
}

#[tokio::test]
async fn turn_skill_not_found_400_json() {
    let path = temp_db_path("skill");
    seed_agent(&path, "agent-skill");
    let store = SqliteStore::open(&path).expect("open");
    store.migrate().expect("migrate");
    let app = store_api_test_router(RuntimeApiState::with_server_byok_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("openrouter", TEST_BYOK),
        store,
    ));

    let (status, wire) = post_turn(
        &app,
        json!({
            "agent_id": "agent-skill",
            "message": "hi",
            "skill_id": "no-such-skill-id"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        wire.get("error").and_then(|v| v.as_str()),
        Some("skill_not_found")
    );
    assert!(
        wire.get("detail").and_then(|v| v.as_str()).is_some(),
        "detail required: {wire}"
    );

    let store = SqliteStore::open(&path).expect("audit");
    assert_agent_store_empty(&store, "agent-skill");

    let retry = post_turn(
        &app,
        json!({ "agent_id": "agent-skill", "message": "retry after skill error" }),
    )
    .await;
    assert_eq!(
        retry.0,
        StatusCode::OK,
        "thread reusable after skill refusal"
    );
}

#[tokio::test]
async fn turn_unknown_agent_id_404_json_not_found() {
    let path = temp_db_path("no-agent");
    seed_agent(&path, "other-agent");
    let store = SqliteStore::open(&path).expect("open");
    store.migrate().expect("migrate");
    let app = store_api_test_router(RuntimeApiState::with_sqlite_store(
        RuntimeEventBus::new(),
        store,
    ));

    let (status, wire) = post_turn(
        &app,
        json!({ "agent_id": "missing-agent-id", "message": "hi" }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        wire.get("error").and_then(|v| v.as_str()),
        Some("not_found")
    );
    assert!(
        wire.get("detail").and_then(|v| v.as_str()).is_some(),
        "detail required: {wire}"
    );

    let store = SqliteStore::open(&path).expect("audit");
    assert_eq!(store.count_all_threads().expect("threads"), 0);
    assert_eq!(store.count_all_messages().expect("messages"), 0);
}
