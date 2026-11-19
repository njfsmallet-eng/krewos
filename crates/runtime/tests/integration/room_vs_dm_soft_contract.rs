//! Room-vs-DM Soft bar 1–5: private `send_dm_to_user` + room/DM compile framing.

use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{JoinHandle, sleep};
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode};
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use krewos_runtime::clock::ManualClock;
use krewos_runtime::store::{MessageRole, SqliteStore};
use krewos_runtime::{
    AGENT_PRIVATE_DM_SOFT_SYSTEM_HINT, ByokCredentials, GROUP_ROOM_CANAL_SOFT_SYSTEM_HINT,
    RuntimeApiState, RuntimeEventBus, SEND_DM_TO_USER_TOOL_NAME, ToolCallRequest,
    group_turn_post_helpers::post_group_turn_and_flush, store_api_test_router,
};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tower::ServiceExt;

const TURNS_PATH: &str = "/api/turns";
const TEST_BYOK_SECRET: &str = "krewos-red-byok-secret-not-real-openrouter-key";
const TEST_LLM_MODEL: &str = "krewos-fixture-llm-model";
const MOCK_REPLY: &str = "mock-room-dm-reply";

const DM_FROM_MORGAN: &str = "private note from Morgan";
const DM_FROM_JORDAN: &str = "private note from Jordan";

type OpenRouterMockHandle = (
    String,
    Arc<AtomicUsize>,
    Arc<Mutex<Vec<Value>>>,
    oneshot::Sender<()>,
    JoinHandle<()>,
);

#[derive(Clone)]
struct MockOpenAiState {
    request_count: Arc<AtomicUsize>,
    bodies: Arc<Mutex<Vec<Value>>>,
}

async fn mock_chat_completions(
    State(state): State<MockOpenAiState>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    state.request_count.fetch_add(1, Ordering::SeqCst);
    state.bodies.lock().expect("lock").push(body);

    let sse_body = format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({
            "choices": [{ "delta": { "content": MOCK_REPLY } }]
        })
    );
    (
        StatusCode::OK,
        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
        sse_body,
    )
        .into_response()
}

fn spawn_openrouter_mock() -> OpenRouterMockHandle {
    let request_count = Arc::new(AtomicUsize::new(0));
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let state = MockOpenAiState {
        request_count: Arc::clone(&request_count),
        bodies: Arc::clone(&bodies),
    };
    let app = Router::new()
        .route("/v1/chat/completions", post(mock_chat_completions))
        .with_state(state);
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let server = std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().expect("mock runtime");
        rt.block_on(async {
            let server = axum::serve(
                tokio::net::TcpListener::from_std(listener).expect("listener"),
                app,
            );
            let graceful = server.with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            });
            if let Err(err) = graceful.await {
                eprintln!("mock openrouter: {err}");
            }
        });
    });
    sleep(Duration::from_millis(50));
    (
        format!("http://127.0.0.1:{port}/v1"),
        request_count,
        bodies,
        shutdown_tx,
        server,
    )
}

fn temp_db_path(label: &str) -> PathBuf {
    let dir =
        crate::test_temp_dir().join(format!("krewos-room-vs-dm-{label}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir.join("store.sqlite")
}

fn open_migrated_store(label: &str) -> SqliteStore {
    let path = temp_db_path(label);
    let store = SqliteStore::open(&path).expect("open sqlite");
    store.migrate().expect("migrate");
    store
}

fn app_with_mock(base_url: &str, store: SqliteStore) -> (axum::Router, RuntimeApiState, PathBuf) {
    let path = store.path().to_path_buf();
    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        bus,
        ByokCredentials::new("openrouter", TEST_BYOK_SECRET),
        store,
    )
    .with_openai_compat_base_url(base_url, TEST_LLM_MODEL);
    (store_api_test_router(state.clone()), state, path)
}

fn app_with_stub_dm(
    store: SqliteStore,
    replies: Vec<String>,
    tool_calls: Vec<Option<ToolCallRequest>>,
) -> (axum::Router, RuntimeApiState, PathBuf) {
    let path = store.path().to_path_buf();
    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        bus,
        ByokCredentials::new("openrouter", TEST_BYOK_SECRET),
        store,
    )
    .with_ingress_stub_sequential_replies_and_tools(replies, tool_calls);
    (store_api_test_router(state.clone()), state, path)
}

async fn post_group_turn(app: &axum::Router, state: &RuntimeApiState, body: Value) -> StatusCode {
    let (status, _) = post_group_turn_and_flush(app, state, body).await;
    status
}

async fn post_json(app: &axum::Router, body: Value) -> axum::http::Response<Body> {
    app.clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(TURNS_PATH)
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .expect("request"),
        )
        .await
        .expect("response")
}

fn system_contents(body: &Value) -> Vec<String> {
    body.get("messages")
        .and_then(|v| v.as_array())
        .map(|messages| {
            messages
                .iter()
                .filter(|m| m.get("role").and_then(|r| r.as_str()) == Some("system"))
                .filter_map(|m| m.get("content").and_then(|c| c.as_str()))
                .flat_map(|c| c.split("\n\n").map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn dm_tool_call(message: &str) -> ToolCallRequest {
    ToolCallRequest {
        call_id: format!("call-dm-{}", message.len()),
        tool_name: SEND_DM_TO_USER_TOOL_NAME.into(),
        arguments: json!({ "message": message }),
    }
}

fn assistant_bodies_on_agent_thread(store: &SqliteStore, agent_id: &str) -> Vec<String> {
    let Some(agent_thread) = store.agent_dm_thread(agent_id).expect("dm lookup") else {
        return Vec::new();
    };
    store
        .list_messages_for_thread(&agent_thread.id)
        .expect("messages")
        .into_iter()
        .filter(|m| m.role == MessageRole::Assistant)
        .map(|m| m.body)
        .collect()
}

fn canal_bodies(store: &SqliteStore, canal_thread_id: &str) -> Vec<String> {
    store
        .list_messages_for_thread(canal_thread_id)
        .expect("canal messages")
        .into_iter()
        .map(|m| m.body)
        .collect()
}

#[tokio::test]
async fn group_member_a_dm_from_group_turn_on_a_1_1_not_canal() {
    let store = open_migrated_store("morgan-dm");
    let morgan = store.create_agent("Morgan").expect("morgan");
    let jordan = store.create_agent("Jordan").expect("jordan");
    let (thread, _) = store
        .create_group_thread(&[morgan.id.clone(), jordan.id.clone()])
        .expect("group");
    let canal_id = thread.id.clone();
    let (app, state, db_path) = app_with_stub_dm(
        store,
        vec![String::new()],
        vec![Some(dm_tool_call(DM_FROM_MORGAN))],
    );

    let status = post_group_turn(
        &app,
        &state,
        json!({
            "message": "@Morgan canal ping",
            "thread_id": canal_id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let store = SqliteStore::open(&db_path).expect("reopen");
    let canal = canal_bodies(&store, &canal_id);
    assert!(
        !canal.iter().any(|b| b.contains(DM_FROM_MORGAN)),
        "canal must not contain DM body, got {canal:?}"
    );
    let morgan_dm = assistant_bodies_on_agent_thread(&store, &morgan.id);
    assert!(
        morgan_dm.iter().any(|b| b == DM_FROM_MORGAN),
        "Morgan 1:1 must contain DM, got {morgan_dm:?}"
    );
}

#[tokio::test]
async fn group_member_b_can_dm_on_own_1_1_thread() {
    let store = open_migrated_store("jordan-dm");
    let morgan = store.create_agent("Morgan").expect("morgan");
    let jordan = store.create_agent("Jordan").expect("jordan");
    let (thread, _) = store
        .create_group_thread(&[morgan.id.clone(), jordan.id.clone()])
        .expect("group");
    let canal_id = thread.id.clone();
    let (app, state, db_path) = app_with_stub_dm(
        store,
        vec![String::new()],
        vec![Some(dm_tool_call(DM_FROM_JORDAN))],
    );

    let status = post_group_turn(
        &app,
        &state,
        json!({
            "message": "@Jordan canal ping",
            "thread_id": canal_id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let store = SqliteStore::open(&db_path).expect("reopen");
    let jordan_dm = assistant_bodies_on_agent_thread(&store, &jordan.id);
    assert!(
        jordan_dm.iter().any(|b| b == DM_FROM_JORDAN),
        "Jordan 1:1 must contain DM, got {jordan_dm:?}"
    );
    let morgan_dm = assistant_bodies_on_agent_thread(&store, &morgan.id);
    assert!(
        morgan_dm.is_empty(),
        "Morgan 1:1 must stay empty, got {morgan_dm:?}"
    );
}

#[tokio::test]
async fn group_compile_includes_room_framing_not_private_dm_hint() {
    let store = open_migrated_store("group-framing");
    let morgan = store.create_agent("Morgan").expect("morgan");
    let jordan = store.create_agent("Jordan").expect("jordan");
    let (thread, _) = store
        .create_group_thread(&[morgan.id.clone(), jordan.id.clone()])
        .expect("group");
    let (base_url, _count, bodies, shutdown, server) = spawn_openrouter_mock();
    let (app, state, _path) = app_with_mock(&base_url, store);

    let status = post_group_turn(
        &app,
        &state,
        json!({
            "message": "@Morgan compile check",
            "thread_id": thread.id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let body = bodies
        .lock()
        .expect("lock")
        .first()
        .cloned()
        .expect("one body");
    let systems = system_contents(&body);
    assert!(
        systems
            .iter()
            .any(|line| line == GROUP_ROOM_CANAL_SOFT_SYSTEM_HINT),
        "group compile must include room/canal framing, got {systems:?}"
    );
    assert!(
        !systems
            .iter()
            .any(|line| line == AGENT_PRIVATE_DM_SOFT_SYSTEM_HINT),
        "group compile must not include private 1:1 framing, got {systems:?}"
    );

    let _ = shutdown.send(());
    server.join().expect("join mock");
}

#[tokio::test]
async fn agent_1_1_compile_includes_dm_framing_not_room_hint() {
    let store = open_migrated_store("agent-framing");
    let agent = store.create_agent("Solo").expect("agent");
    let thread = store.create_thread(&agent.id).expect("thread");
    let (base_url, _count, bodies, shutdown, server) = spawn_openrouter_mock();
    let (app, _state, _path) = app_with_mock(&base_url, store);

    let response = post_json(
        &app,
        json!({
            "agent_id": agent.id,
            "message": "solo compile",
            "thread_id": thread.id
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    let body = bodies
        .lock()
        .expect("lock")
        .first()
        .cloned()
        .expect("one body");
    let systems = system_contents(&body);
    assert!(
        systems
            .iter()
            .any(|line| line == AGENT_PRIVATE_DM_SOFT_SYSTEM_HINT),
        "1:1 compile must include private DM framing, got {systems:?}"
    );
    assert!(
        !systems
            .iter()
            .any(|line| line == GROUP_ROOM_CANAL_SOFT_SYSTEM_HINT),
        "1:1 compile must not include room/canal framing, got {systems:?}"
    );

    let _ = shutdown.send(());
    server.join().expect("join mock");
}

#[tokio::test]
async fn compile_includes_current_date_from_injected_clock() {
    let store = open_migrated_store("current-date");
    let agent = store.create_agent("Solo").expect("agent");
    let thread = store.create_thread(&agent.id).expect("thread");
    let (base_url, _count, bodies, shutdown, server) = spawn_openrouter_mock();
    let (_app, state, _path) = app_with_mock(&base_url, store);
    // 2026-10-14T12:00:00Z, a Wednesday.
    let state = state.with_clock(Arc::new(ManualClock::at_unix_secs(1_791_979_200)));
    let app = store_api_test_router(state);

    let response = post_json(
        &app,
        json!({
            "agent_id": agent.id,
            "message": "what day is it",
            "thread_id": thread.id
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    let body = bodies
        .lock()
        .expect("lock")
        .first()
        .cloned()
        .expect("one body");
    let systems = system_contents(&body);
    assert!(
        systems
            .iter()
            .any(|line| line == "Current Date: Wednesday, October 14, 2026"),
        "compile must include the current date, got {systems:?}"
    );

    let _ = shutdown.send(());
    server.join().expect("join mock");
}
