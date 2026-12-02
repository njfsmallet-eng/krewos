//! OpenAI-compatible HTTP BYOK LLM — server settings only.
//!
//! Contract:
//! 1. LLM configured → one turn E2E: `agent.status` running + `message.delta` + persist User then Assistant.
//! 2. No key → `agent.status` `byok_required` only; zero `message.delta`; zero store writes.
//! 3. Provider HTTP 401 → `agent.status` only (`provider_unauthorized`); zero persist; no secrets on bus/HTTP.
//! 4. `POST /api/turns` body remains `agent_id` + `message` + optional `thread_id` (`deny_unknown_fields`).

use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::{JoinHandle, sleep};
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode};
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use http_body_util::BodyExt;
use krewos_events::{AgentState, RuntimeEvent};
use krewos_runtime::store::{MessageRole, SqliteStore, schema_sql};
use krewos_runtime::{
    ByokCredentials, INGRESS_PARENT_MESSAGE_ID, PROVIDER_UNAUTHORIZED_DETAIL,
    PROVIDER_UPSTREAM_FAILED_DETAIL, PostTurnBody, RuntimeApiState, RuntimeEventBus,
    agent_loop::{assistant_message_delta, missing_byok_agent_status, running_agent_status},
    events_test_router_state,
    group_turn_post_helpers::post_group_turn_and_flush,
    store_api_test_router,
};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tower::ServiceExt;

const TURNS_PATH: &str = "/api/turns";
const SSE_PATH: &str = "/api/events";
const TEST_BYOK_SECRET: &str = "krewos-red-byok-secret-not-real-llm-key";
const TEST_LLM_MODEL: &str = "krewos-fixture-llm-model";
const MOCK_ASSISTANT_REPLY: &str = "mock-openai-compat-assistant-reply";

#[derive(Clone)]
#[allow(dead_code)]
enum MockLlmMode {
    Success,
    Unauthorized,
    EmptyStream,
    SuccessThenEmptyStream,
    UpstreamError,
    /// Success after a delay, so concurrent turns overlap unless serialized.
    SlowSuccess,
    /// Success held until the test releases [`OpenAiCompatMockHandle::gate`].
    Gated,
    /// HTTP 429 with `Retry-After: 0`, then success.
    RateLimitThenSuccess,
    /// HTTP 429 on every attempt (exhaust retries).
    RateLimitAlways,
    /// First response 429 with `Retry-After: 1`, then success.
    RateLimitRetryAfterOneSecond,
    /// First response 429 with `Retry-After` as an HTTP-date ~1s ahead, then success.
    RateLimitRetryAfterHttpDate,
}

#[derive(Clone)]
struct MockOpenAiState {
    mode: MockLlmMode,
    expected_model: String,
    seen_authorization: Arc<std::sync::Mutex<Option<String>>>,
    request_count: Arc<AtomicUsize>,
    seen_bodies: Arc<std::sync::Mutex<Vec<Value>>>,
    gate: Arc<tokio::sync::Notify>,
    retry_after_header: Option<String>,
}

struct OpenAiCompatMockHandle {
    gate: Arc<tokio::sync::Notify>,
    base_url: String,
    request_count: Arc<AtomicUsize>,
    #[allow(dead_code)]
    seen_bodies: Arc<std::sync::Mutex<Vec<Value>>>,
    seen_authorization: Arc<std::sync::Mutex<Option<String>>>,
    shutdown: oneshot::Sender<()>,
    server: JoinHandle<()>,
}

async fn mock_chat_completions(
    State(state): State<MockOpenAiState>,
    headers: axum::http::HeaderMap,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let notified = state.gate.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();
    state.request_count.fetch_add(1, Ordering::SeqCst);
    if let Some(auth) = headers.get(axum::http::header::AUTHORIZATION) {
        let value = auth.to_str().unwrap_or_default();
        *state.seen_authorization.lock().expect("auth lock") = Some(value.to_string());
    }

    assert_eq!(
        body.get("stream").and_then(|v| v.as_bool()),
        Some(true),
        "provider must request streaming chat completions"
    );
    assert_eq!(
        body.get("model").and_then(|v| v.as_str()),
        Some(state.expected_model.as_str()),
        "request must use model from server LLM config"
    );
    state
        .seen_bodies
        .lock()
        .expect("bodies lock")
        .push(body.clone());

    match state.mode {
        MockLlmMode::Unauthorized => (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "invalid key" })),
        )
            .into_response(),
        MockLlmMode::UpstreamError => (
            StatusCode::INTERNAL_SERVER_ERROR,
            [(axum::http::header::RETRY_AFTER, "0")],
            Json(json!({ "error": "upstream exploded" })),
        )
            .into_response(),
        MockLlmMode::EmptyStream => empty_stream_sse_response(),
        MockLlmMode::SuccessThenEmptyStream => {
            if state.request_count.load(Ordering::SeqCst) == 1 {
                success_sse_response(MOCK_ASSISTANT_REPLY)
            } else {
                empty_stream_sse_response()
            }
        }
        MockLlmMode::Success => success_sse_response(MOCK_ASSISTANT_REPLY),
        MockLlmMode::SlowSuccess => {
            tokio::time::sleep(Duration::from_millis(300)).await;
            success_sse_response(MOCK_ASSISTANT_REPLY)
        }
        MockLlmMode::Gated => {
            notified.await;
            success_sse_response(MOCK_ASSISTANT_REPLY)
        }
        MockLlmMode::RateLimitThenSuccess => {
            if state.request_count.load(Ordering::SeqCst) == 1 {
                (
                    StatusCode::TOO_MANY_REQUESTS,
                    [(axum::http::header::RETRY_AFTER, "0")],
                    axum::body::Body::from("rate limited"),
                )
                    .into_response()
            } else {
                success_sse_response(MOCK_ASSISTANT_REPLY)
            }
        }
        MockLlmMode::RateLimitAlways => (
            StatusCode::TOO_MANY_REQUESTS,
            [(axum::http::header::RETRY_AFTER, "0")],
            axum::body::Body::from("rate limited"),
        )
            .into_response(),
        MockLlmMode::RateLimitRetryAfterOneSecond => {
            if state.request_count.load(Ordering::SeqCst) == 1 {
                let retry = state.retry_after_header.as_deref().unwrap_or("1");
                (
                    StatusCode::TOO_MANY_REQUESTS,
                    [(axum::http::header::RETRY_AFTER, retry)],
                    axum::body::Body::from("rate limited"),
                )
                    .into_response()
            } else {
                success_sse_response(MOCK_ASSISTANT_REPLY)
            }
        }
        MockLlmMode::RateLimitRetryAfterHttpDate => {
            if state.request_count.load(Ordering::SeqCst) == 1 {
                // HTTP-date has second resolution; pad so the parsed delta is clearly ≥1s.
                let until = std::time::SystemTime::now() + Duration::from_secs(2);
                let retry = httpdate::fmt_http_date(until);
                (
                    StatusCode::TOO_MANY_REQUESTS,
                    [(axum::http::header::RETRY_AFTER, retry.as_str())],
                    axum::body::Body::from("rate limited"),
                )
                    .into_response()
            } else {
                success_sse_response(MOCK_ASSISTANT_REPLY)
            }
        }
    }
}

fn success_sse_response(content: &str) -> axum::response::Response {
    let sse_body = format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({
            "choices": [{ "delta": { "content": content } }]
        })
    );
    (
        StatusCode::OK,
        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
        sse_body,
    )
        .into_response()
}

fn empty_stream_sse_response() -> axum::response::Response {
    (
        StatusCode::OK,
        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
        "data: [DONE]\n\n",
    )
        .into_response()
}

fn spawn_openai_compat_mock(mode: MockLlmMode, expected_model: &str) -> OpenAiCompatMockHandle {
    let request_count = Arc::new(AtomicUsize::new(0));
    let seen_authorization = Arc::new(std::sync::Mutex::new(None));
    let gate = Arc::new(tokio::sync::Notify::new());
    let seen_bodies = Arc::new(std::sync::Mutex::new(Vec::new()));
    let retry_after_header = match mode {
        MockLlmMode::RateLimitRetryAfterOneSecond => Some("1".to_string()),
        _ => None,
    };
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock llm");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let state = MockOpenAiState {
        mode,
        expected_model: expected_model.to_string(),
        seen_authorization: Arc::clone(&seen_authorization),
        request_count: Arc::clone(&request_count),
        seen_bodies: Arc::clone(&seen_bodies),
        gate: Arc::clone(&gate),
        retry_after_header,
    };
    let app = Router::new()
        .route("/v1/chat/completions", post(mock_chat_completions))
        .with_state(state);
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let server_thread = std::thread::spawn(move || {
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
                eprintln!("mock openai server error: {err}");
            }
        });
    });
    sleep(Duration::from_millis(50));
    OpenAiCompatMockHandle {
        base_url: format!("http://127.0.0.1:{port}/v1"),
        gate,
        request_count,
        seen_authorization,
        seen_bodies,
        shutdown: shutdown_tx,
        server: server_thread,
    }
}

fn temp_db_path(label: &str) -> PathBuf {
    let dir =
        crate::test_temp_dir().join(format!("krewos-red-openai-{label}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir.join("store.sqlite")
}

fn seed_agent(path: &PathBuf, agent_id: &str) {
    let conn = rusqlite::Connection::open(path).expect("seed");
    conn.execute_batch(schema_sql()).expect("schema");
    conn.execute(
        "INSERT INTO agents (id, name, created_at) VALUES (?1, ?2, ?3)",
        rusqlite::params![agent_id, "OpenAI Agent", "2026-01-01T00:00:00Z"],
    )
    .expect("agent");
}

fn count_all_messages_at(path: &PathBuf) -> u32 {
    let conn = rusqlite::Connection::open(path).expect("count");
    conn.query_row("SELECT COUNT(*) FROM messages", [], |row| {
        row.get::<_, i64>(0)
    })
    .map(|n| n.max(0) as u32)
    .expect("count")
}

async fn post_turn(app: &axum::Router, body: Value) -> axum::http::Response<Body> {
    let _: PostTurnBody = serde_json::from_value(body.clone()).expect("PostTurnBody");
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

async fn open_sse(app: &axum::Router) -> axum::http::Response<Body> {
    app.clone()
        .oneshot(
            Request::builder()
                .uri(SSE_PATH)
                .body(Body::empty())
                .expect("sse"),
        )
        .await
        .expect("sse")
}

fn take_next_sse_data(buffer: &mut String) -> Option<String> {
    if let Some(pos) = buffer.find("\n\n") {
        let block = buffer[..pos].to_string();
        buffer.drain(..pos + 2);
        for line in block.lines() {
            if let Some(data) = line.strip_prefix("data: ") {
                return Some(data.to_string());
            }
        }
    }
    None
}

async fn read_sse_events(
    response: &mut axum::http::Response<Body>,
    max_events: usize,
    timeout: Duration,
) -> Vec<RuntimeEvent> {
    let mut body = std::mem::replace(response.body_mut(), Body::empty());
    let mut buffer = String::new();
    let mut events = Vec::new();
    let deadline = tokio::time::Instant::now() + timeout;
    while events.len() < max_events && tokio::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, body.frame()).await {
            Ok(Some(Ok(frame))) => {
                if let Some(chunk) = frame.data_ref() {
                    buffer.push_str(&String::from_utf8_lossy(chunk));
                    while let Some(data) = take_next_sse_data(&mut buffer) {
                        let event: RuntimeEvent =
                            serde_json::from_str(&data).expect("RuntimeEvent JSON");
                        events.push(event);
                        if events.len() >= max_events {
                            break;
                        }
                    }
                }
            }
            Ok(Some(Err(_))) | Ok(None) => break,
            Err(_) => break,
        }
    }
    events
}

fn assert_no_secret_leak(text: &str, secret: &str, context: &str) {
    assert!(
        !text.contains(secret),
        "{context} must not leak BYOK secret, got: {text}"
    );
}

fn openai_app_and_state(path: &PathBuf, base_url: &str) -> (axum::Router, RuntimeApiState) {
    let store = SqliteStore::open(path).expect("open store");
    store.migrate().expect("migrate");
    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok_openai_compat_and_sqlite_store(
        bus,
        ByokCredentials::new("llm", TEST_BYOK_SECRET),
        base_url,
        TEST_LLM_MODEL,
        store,
    );
    (store_api_test_router(state.clone()), state)
}

fn app_openai_with_store(path: &PathBuf, base_url: &str) -> axum::Router {
    openai_app_and_state(path, base_url).0
}

/// #1 RED: BYOK + mock OpenAI-compatible server → running + delta + User→Assistant persist.
#[tokio::test]
async fn openai_compat_byok_one_turn_e2e_sse_and_persist() {
    let mock = spawn_openai_compat_mock(MockLlmMode::Success, TEST_LLM_MODEL);
    let path = temp_db_path("e2e-success");
    let agent_id = "agent-openai-e2e-red";
    seed_agent(&path, agent_id);

    let app = app_openai_with_store(&path, &mock.base_url);
    let mut sse = open_sse(&app).await;
    assert_eq!(sse.status(), StatusCode::OK);

    let user_message = "  hello openai compat provider  ";
    let response = post_turn(
        &app,
        json!({
            "agent_id": agent_id,
            "message": user_message,
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let response_body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let completed: serde_json::Value =
        serde_json::from_slice(&response_body).expect("POST /api/turns JSON");
    let assistant_message_id = completed
        .get("completed")
        .and_then(|c| c.get("assistant_message_id"))
        .and_then(|v| v.as_str())
        .expect("completed.assistant_message_id");

    let audit = SqliteStore::open(&path).expect("audit");
    let dm = audit
        .agent_dm_thread(agent_id)
        .expect("dm")
        .expect("canonical dm");
    let running = running_agent_status().with_agent_scope(agent_id, Some(&dm.id));
    let expected_delta = assistant_message_delta(
        agent_id,
        INGRESS_PARENT_MESSAGE_ID,
        assistant_message_id,
        MOCK_ASSISTANT_REPLY,
    )
    .with_agent_scope(agent_id, Some(&dm.id));
    // `message.user` (every accepted user row), `agent.status` running, then the delta.
    let events = read_sse_events(&mut sse, 3, Duration::from_secs(3)).await;
    assert!(
        events.iter().any(|e| e == &running),
        "must publish agent.status running, got: {events:?}"
    );
    assert!(
        events.iter().any(|e| e == &expected_delta),
        "must publish assistant message.delta from provider, got: {events:?}"
    );

    let messages = audit.list_messages_for_thread(&dm.id).expect("messages");
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].role, MessageRole::User);
    assert_eq!(messages[0].body.trim(), user_message.trim());
    assert_eq!(messages[1].role, MessageRole::Assistant);
    assert_eq!(messages[1].body, MOCK_ASSISTANT_REPLY);

    let list_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/agents/{agent_id}/threads"))
                .body(Body::empty())
                .expect("get threads"),
        )
        .await
        .expect("get");
    assert_eq!(list_response.status(), StatusCode::OK);
    let list_bytes = list_response
        .into_body()
        .collect()
        .await
        .expect("collect")
        .to_bytes();
    let list_json: Value = serde_json::from_slice(&list_bytes).expect("json");
    assert!(
        list_json["threads"]
            .as_array()
            .is_some_and(|rows| rows.is_empty()),
        "private DM must not appear in sidebar thread list"
    );

    for event in &events {
        let wire = serde_json::to_string(event).expect("wire");
        assert_no_secret_leak(&wire, TEST_BYOK_SECRET, "SSE bus");
    }
    assert_eq!(
        mock.request_count.load(Ordering::SeqCst),
        1,
        "BYOK default path must perform exactly one LLM HTTP call"
    );
    let auth = mock.seen_authorization.lock().expect("auth lock").clone();
    assert_eq!(
        auth.as_deref(),
        Some(format!("Bearer {TEST_BYOK_SECRET}").as_str())
    );

    let _ = mock.shutdown.send(());
    mock.server.join().expect("join mock");
}

/// Custom model id from config is sent on the wire (no allowlist).
#[tokio::test]
async fn openai_compat_sends_configured_model_on_chat_completions() {
    const CUSTOM_MODEL: &str = "openai/gpt-4o-mini";
    let mock = spawn_openai_compat_mock(MockLlmMode::Success, CUSTOM_MODEL);
    let path = temp_db_path("custom-model");
    let agent_id = "agent-custom-model";
    seed_agent(&path, agent_id);

    let store = SqliteStore::open(&path).expect("store");
    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok_openai_compat_and_sqlite_store(
        bus,
        ByokCredentials::new("llm", TEST_BYOK_SECRET),
        mock.base_url,
        CUSTOM_MODEL,
        store,
    );

    let app = store_api_test_router(state);
    let response = post_turn(
        &app,
        json!({
            "agent_id": agent_id,
            "message": "use custom model",
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(mock.request_count.load(Ordering::SeqCst), 1);

    let _ = mock.shutdown.send(());
    mock.server.join().expect("join mock");
}

/// #2 RED: no server BYOK → byok_required only; no delta; no store writes.
#[tokio::test]
async fn openai_compat_missing_byok_fail_closed_no_persist() {
    let path = temp_db_path("no-byok");
    let agent_id = "agent-openai-no-byok-red";
    seed_agent(&path, agent_id);

    let store = SqliteStore::open(&path).expect("store");
    let bus = RuntimeEventBus::new();
    let app = store_api_test_router(RuntimeApiState::with_sqlite_store(bus, store));

    let mut sse = open_sse(&app).await;
    let response = post_turn(
        &app,
        json!({
            "agent_id": agent_id,
            "message": "should not persist",
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let wire: Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(
        wire.get("error").and_then(|v| v.as_str()),
        Some("missing_byok")
    );

    let events = read_sse_events(&mut sse, 1, Duration::from_secs(2)).await;
    assert_eq!(events.len(), 1, "exactly one fail-closed event: {events:?}");
    assert_eq!(
        events,
        vec![missing_byok_agent_status().with_agent_scope(agent_id, None)],
        "the refusal is scoped to the acting agent without a thread id"
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, RuntimeEvent::MessageDelta(_))),
        "missing BYOK must not emit message.delta"
    );
    if let RuntimeEvent::AgentStatus(status) = &events[0] {
        assert_eq!(status.state, AgentState::Error);
        assert_eq!(status.detail, "byok_required");
    } else {
        panic!("expected agent.status only");
    }

    assert_eq!(count_all_messages_at(&path), 0);
    let audit = SqliteStore::open(&path).expect("audit");
    assert_eq!(
        audit.count_threads_for_agent(agent_id).expect("threads"),
        0,
        "missing BYOK must refuse before any thread row is created"
    );
}

/// #3 RED: provider HTTP 401 → provider_unauthorized only; no delta; no persist; no secret leak.
#[tokio::test]
async fn openai_compat_provider_401_fail_closed_no_persist() {
    let mock = spawn_openai_compat_mock(MockLlmMode::Unauthorized, TEST_LLM_MODEL);
    let path = temp_db_path("provider-401");
    let agent_id = "agent-openai-401-red";
    seed_agent(&path, agent_id);
    // Full migration so the dream job table exists and an erroneous enqueue would be visible.
    SqliteStore::open(&path)
        .expect("open")
        .migrate()
        .expect("migrate");

    let app = app_openai_with_store(&path, &mock.base_url);
    let mut sse = open_sse(&app).await;

    let response = post_turn(
        &app,
        json!({
            "agent_id": agent_id,
            "message": "trigger 401",
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);

    let body = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let body_json: Value = serde_json::from_slice(&body).expect("json body");
    assert_eq!(
        body_json.get("error").and_then(|v| v.as_str()),
        Some("upstream_unauthorized")
    );
    assert!(
        body_json.get("detail").and_then(|v| v.as_str()).is_some(),
        "expected detail, got: {body_json}"
    );
    let body_text = String::from_utf8_lossy(&body);
    assert_no_secret_leak(&body_text, TEST_BYOK_SECRET, "POST response");

    let events = read_sse_events(&mut sse, 3, Duration::from_secs(2)).await;
    let unauthorized = events
        .iter()
        .find(|event| {
            matches!(
                event,
                RuntimeEvent::AgentStatus(status)
                    if status.detail == PROVIDER_UNAUTHORIZED_DETAIL
            )
        })
        .expect("401 must publish agent.status provider_unauthorized");
    if let RuntimeEvent::AgentStatus(status) = unauthorized {
        assert_eq!(status.state, AgentState::Error);
    }
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, RuntimeEvent::MessageDelta(_))),
        "401 must not emit message.delta"
    );
    for event in &events {
        assert_no_secret_leak(
            &serde_json::to_string(event).expect("wire"),
            TEST_BYOK_SECRET,
            "SSE after 401",
        );
    }

    let store = SqliteStore::open(&path).expect("audit");
    let thread = store
        .list_threads_for_agent(agent_id)
        .expect("threads")
        .into_iter()
        .next()
        .expect("dm thread");
    let rows = store.list_messages_for_thread(&thread.id).expect("rows");
    assert_eq!(rows.len(), 1, "user row kept with failure marker: {rows:?}");
    assert_eq!(rows[0].role, MessageRole::User);
    assert_eq!(
        rows[0].turn_status.as_deref(),
        Some("upstream_unauthorized"),
        "401 must mark user row turn_status"
    );
    assert_eq!(
        mock.request_count.load(Ordering::SeqCst),
        1,
        "401 must perform exactly one LLM HTTP call before fail-closed"
    );

    let _ = mock.shutdown.send(());
    mock.server.join().expect("join mock");
}

/// #4 RED: POST body contract unchanged — BYOK never in JSON (`deny_unknown_fields`).
#[test]
fn openai_compat_post_turn_body_rejects_byok_fields() {
    let body = json!({
        "agent_id": "a",
        "message": "hi",
        "openrouter_api_key": TEST_BYOK_SECRET,
    });
    assert!(
        serde_json::from_value::<PostTurnBody>(body).is_err(),
        "BYOK must stay in server settings only"
    );
}

/// Default `with_server_byok` selects OpenAI-compatible LLM (not stub) when BYOK is present.
#[tokio::test]
async fn with_server_byok_defaults_to_openai_compat_not_stub() {
    let mock = spawn_openai_compat_mock(MockLlmMode::Success, TEST_LLM_MODEL);
    let bus = RuntimeEventBus::new();
    let state =
        RuntimeApiState::with_server_byok(bus, ByokCredentials::new("llm", TEST_BYOK_SECRET))
            .with_openai_compat_base_url(mock.base_url, TEST_LLM_MODEL);
    let app = events_test_router_state(state);

    let mut sse = open_sse(&app).await;
    let response = post_turn(
        &app,
        json!({
            "agent_id": "agent-default-openai",
            "message": "default provider path",
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let response_body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let completed: serde_json::Value =
        serde_json::from_slice(&response_body).expect("POST /api/turns JSON");
    let assistant_message_id = completed
        .get("completed")
        .and_then(|c| c.get("assistant_message_id"))
        .and_then(|v| v.as_str())
        .expect("completed.assistant_message_id");

    let expected_delta = assistant_message_delta(
        "agent-default-openai",
        INGRESS_PARENT_MESSAGE_ID,
        assistant_message_id,
        MOCK_ASSISTANT_REPLY,
    );
    let events = read_sse_events(&mut sse, 2, Duration::from_secs(3)).await;
    assert!(
        events.iter().any(|e| e == &expected_delta),
        "with_server_byok must use OpenAI-compatible provider by default, got: {events:?}"
    );

    assert_eq!(
        mock.request_count.load(Ordering::SeqCst),
        1,
        "with_server_byok must hit LLM mock exactly once (not stub)"
    );

    let _ = mock.shutdown.send(());
    mock.server.join().expect("join");
}

/// Empty SSE (HTTP 200, no deltas) → silent 1:1 turn: completed, user row only.
#[tokio::test]
async fn openai_compat_empty_stream_is_silent_one_to_one_turn() {
    let mock = spawn_openai_compat_mock(MockLlmMode::EmptyStream, TEST_LLM_MODEL);
    let path = temp_db_path("empty-stream-1to1");
    let agent_id = "agent-empty-stream";
    seed_agent(&path, agent_id);

    let app = app_openai_with_store(&path, &mock.base_url);
    let response = post_turn(
        &app,
        json!({
            "agent_id": agent_id,
            "message": "silent please",
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    let body = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let body_json: Value = serde_json::from_slice(&body).expect("json");
    assert!(
        body_json.get("completed").is_some(),
        "empty stream must complete (silent), got: {body_json}"
    );
    assert!(
        body_json.get("refused_provider_unauthorized").is_none(),
        "empty stream must not refuse provider, got: {body_json}"
    );

    let audit = SqliteStore::open(&path).expect("audit");
    let dm = audit
        .agent_dm_thread(agent_id)
        .expect("dm")
        .expect("canonical dm");
    let messages = audit.list_messages_for_thread(&dm.id).expect("messages");
    assert_eq!(
        messages.len(),
        1,
        "silent turn persists user only: {messages:?}"
    );
    assert_eq!(messages[0].role, MessageRole::User);

    assert_eq!(mock.request_count.load(Ordering::SeqCst), 1);
    let _ = mock.shutdown.send(());
    mock.server.join().expect("join mock");
}

fn seed_two_agent_group(path: &PathBuf) -> (String, String, String) {
    let store = SqliteStore::open(path).expect("open");
    store.migrate().expect("migrate");
    let alpha = store.create_agent("Alpha").expect("alpha");
    let beta = store.create_agent("Beta").expect("beta");
    let (thread, _) = store
        .create_group_thread(&[alpha.id.clone(), beta.id.clone()])
        .expect("group");
    (thread.id, alpha.id, beta.id)
}

/// First LLM returns text, later empty SSE → silent wakes; async outcome stays completed.
#[tokio::test]
async fn openai_compat_empty_stream_on_group_continuation_does_not_refuse() {
    use futures::StreamExt;

    let mock = spawn_openai_compat_mock(MockLlmMode::SuccessThenEmptyStream, TEST_LLM_MODEL);
    let path = temp_db_path("empty-stream-group");
    let (thread_id, _alpha, _beta) = seed_two_agent_group(&path);

    let store = SqliteStore::open(&path).expect("open store");
    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok_openai_compat_and_sqlite_store(
        bus,
        ByokCredentials::new("llm", TEST_BYOK_SECRET),
        &mock.base_url,
        TEST_LLM_MODEL,
        store,
    );
    let app = store_api_test_router(state.clone());
    let events = state.event_bus().subscribe();
    tokio::pin!(events);

    let (status, _) = post_group_turn_and_flush(
        &app,
        &state,
        json!({
            "message": "hello everyone",
            "thread_id": thread_id,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let completed = tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(event) = events.next().await {
            if let RuntimeEvent::TurnCompleted(done) = event {
                return Some(done);
            }
        }
        None
    })
    .await
    .expect("turn.completed within timeout")
    .expect("turn.completed event");
    assert_eq!(
        completed.http_outcome, "completed",
        "group canal must complete when at least one assistant posted; empty continuation \
         stream must not map to refused_provider_unauthorized"
    );

    let assistants = SqliteStore::open(&path)
        .expect("audit")
        .list_messages_for_thread(&thread_id)
        .expect("messages")
        .into_iter()
        .filter(|m| m.role == MessageRole::Assistant)
        .collect::<Vec<_>>();
    assert_eq!(
        assistants.len(),
        1,
        "first member should post once before silent empty streams: {assistants:?}"
    );
    assert_eq!(assistants[0].body, MOCK_ASSISTANT_REPLY);
    assert!(
        mock.request_count.load(Ordering::SeqCst) >= 2,
        "group fan-out must invoke LLM for more than one member"
    );

    let _ = mock.shutdown.send(());
    mock.server.join().expect("join mock");
}

/// Provider HTTP 500 → HTTP 502 `upstream_failed`; user row kept with a failure marker.
#[tokio::test]
async fn openai_compat_provider_500_reports_failed_upstream_and_keeps_user_row() {
    let mock = spawn_openai_compat_mock(MockLlmMode::UpstreamError, TEST_LLM_MODEL);
    let path = temp_db_path("provider-500");
    let agent_id = "agent-openai-500";
    seed_agent(&path, agent_id);

    let app = app_openai_with_store(&path, &mock.base_url);
    let mut sse = open_sse(&app).await;

    let response = post_turn(
        &app,
        json!({ "agent_id": agent_id, "message": "trigger 500" }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let body_json: Value = serde_json::from_slice(&body).expect("json body");
    assert_eq!(
        body_json.get("error").and_then(|v| v.as_str()),
        Some("upstream_failed")
    );
    assert!(
        body_json.get("detail").and_then(|v| v.as_str()).is_some(),
        "expected short detail string, got: {body_json}"
    );
    assert!(
        body_json.get("assistant_message_id").is_none(),
        "must not return a phantom assistant id: {body_json}"
    );

    let events = read_sse_events(&mut sse, 3, Duration::from_secs(2)).await;
    assert!(
        events.iter().any(|event| matches!(
            event,
            RuntimeEvent::AgentStatus(status)
                if status.state == AgentState::Error
                    && status.detail == PROVIDER_UPSTREAM_FAILED_DETAIL
        )),
        "500 must publish agent.status provider_upstream_failed: {events:?}"
    );
    assert!(
        !events.iter().any(|event| matches!(
            event,
            RuntimeEvent::AgentStatus(status) if status.detail == PROVIDER_UNAUTHORIZED_DETAIL
        )),
        "500 is not an authorization failure"
    );

    let store = SqliteStore::open(&path).expect("reopen");
    let thread = store
        .list_threads_for_agent(agent_id)
        .expect("threads")
        .into_iter()
        .next()
        .expect("dm thread");
    let rows = store.list_messages_for_thread(&thread.id).expect("rows");
    assert_eq!(rows.len(), 1, "only the user row is persisted: {rows:?}");
    assert_eq!(rows[0].role, MessageRole::User);
    assert_eq!(rows[0].body, "trigger 500");
    assert_eq!(
        rows[0].turn_status.as_deref(),
        Some("upstream_failed"),
        "user row must carry upstream failure marker"
    );

    let ok_mock = spawn_openai_compat_mock(MockLlmMode::Success, TEST_LLM_MODEL);
    let app = app_openai_with_store(&path, &ok_mock.base_url);
    let retry = post_turn(
        &app,
        json!({ "agent_id": agent_id, "message": "after failure" }),
    )
    .await;
    assert_eq!(
        retry.status(),
        StatusCode::OK,
        "thread must accept a new turn after upstream failure"
    );

    let _ = mock.shutdown.send(());
    mock.server.join().expect("join mock");
    let _ = ok_mock.shutdown.send(());
    ok_mock.server.join().expect("join ok mock");
}

/// Late DM persist (no early user row: an injected test seam skips it) on an upstream failure:
/// The user row alone is stored with its failure marker, its id is returned at the JSON root, and
/// `message.user` precedes `turn.completed`.
#[tokio::test]
async fn late_dm_persist_on_upstream_failure_keeps_marked_user_row() {
    let mock = spawn_openai_compat_mock(MockLlmMode::UpstreamError, TEST_LLM_MODEL);
    let path = temp_db_path("late-persist-500");
    let agent_id = "agent-late-persist-500";
    seed_agent(&path, agent_id);

    let (app, state) = openai_app_and_state(&path, &mock.base_url);
    state
        .sqlite_store()
        .expect("store")
        .lock()
        .expect("lock")
        .test_seam_defer_dm_user_persist();
    let mut sse = open_sse(&app).await;

    let response = post_turn(
        &app,
        json!({ "agent_id": agent_id, "message": "late persistence fixture" }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let body_json: Value = serde_json::from_slice(&body).expect("json body");
    assert_eq!(body_json["error"], "upstream_failed", "{body_json}");

    let store = SqliteStore::open(&path).expect("reopen");
    let thread = store
        .agent_dm_thread(agent_id)
        .expect("dm lookup")
        .expect("dm thread");
    let rows = store.list_messages_for_thread(&thread.id).expect("rows");
    assert_eq!(rows.len(), 1, "only the user row is persisted: {rows:?}");
    assert_eq!(rows[0].role, MessageRole::User);
    assert_eq!(rows[0].turn_status.as_deref(), Some("upstream_failed"));
    assert_eq!(
        body_json["user_message_id"].as_str(),
        Some(rows[0].id.as_str()),
        "{body_json}"
    );

    let events = read_sse_events(&mut sse, 32, Duration::from_millis(500)).await;
    let order: Vec<String> = events
        .iter()
        .filter_map(|event| match event {
            RuntimeEvent::UserMessage(m) => Some(format!("message.user:{}", m.message_id)),
            RuntimeEvent::UserMessageRemoved(_) => Some("message.user_removed".into()),
            RuntimeEvent::TurnCompleted(t) => Some(format!("turn.completed:{}", t.http_outcome)),
            _ => None,
        })
        .collect();
    assert_eq!(
        order,
        vec![
            format!("message.user:{}", rows[0].id),
            "turn.completed:failed_upstream".to_string(),
        ]
    );

    let _ = mock.shutdown.send(());
    mock.server.join().expect("join mock");
}

/// While a DM turn is in flight on a thread, a second POST for that thread is rejected with 409.
#[tokio::test]
async fn concurrent_dm_turn_on_same_thread_rejects_second_with_409() {
    let mock = spawn_openai_compat_mock(MockLlmMode::SlowSuccess, TEST_LLM_MODEL);
    let path = temp_db_path("dm-thread-409");
    let agent_id = "agent-openai-dm-409";
    seed_agent(&path, agent_id);
    let app = app_openai_with_store(&path, &mock.base_url);

    let first = tokio::spawn({
        let app = app.clone();
        async move { post_turn(&app, json!({ "agent_id": agent_id, "message": "dm-one" })).await }
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while mock.request_count.load(Ordering::SeqCst) < 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("first turn must reach the provider before the second POST");
    let second = post_turn(&app, json!({ "agent_id": agent_id, "message": "dm-two" })).await;
    assert_eq!(
        second.status(),
        StatusCode::CONFLICT,
        "second turn on the same DM thread must be rejected while the first runs"
    );
    let body = axum::body::to_bytes(second.into_body(), usize::MAX)
        .await
        .expect("body");
    let wire: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(
        wire.get("error").and_then(|v| v.as_str()),
        Some("turn_in_progress")
    );
    assert!(
        wire.get("detail")
            .and_then(|v| v.as_str())
            .is_some_and(|d| !d.is_empty())
    );
    assert_eq!(
        mock.request_count.load(Ordering::SeqCst),
        1,
        "only the first turn may call the provider"
    );

    let first_response = first.await.expect("first turn task");
    assert_eq!(first_response.status(), StatusCode::OK);

    let third = post_turn(&app, json!({ "agent_id": agent_id, "message": "dm-three" })).await;
    assert_eq!(
        third.status(),
        StatusCode::OK,
        "after the first turn completes, a new turn on the thread is accepted"
    );

    let _ = mock.shutdown.send(());
    mock.server.join().expect("join mock");
}

/// Running must reach the wire while the provider is still computing, not after it answered.
#[tokio::test]
async fn openai_running_is_published_before_the_provider_responds() {
    let mock = spawn_openai_compat_mock(MockLlmMode::Gated, TEST_LLM_MODEL);
    let path = temp_db_path("running-before-response");
    let agent_id = "agent-openai-running-first";
    seed_agent(&path, agent_id);
    let app = app_openai_with_store(&path, &mock.base_url);
    let mut sse = open_sse(&app).await;

    let turn = tokio::spawn({
        let app = app.clone();
        async move { post_turn(&app, json!({ "agent_id": agent_id, "message": "hi" })).await }
    });
    let while_gated = read_sse_events(&mut sse, 4, Duration::from_secs(1)).await;
    assert!(
        !turn.is_finished(),
        "the provider is gated, so the turn cannot have completed"
    );
    assert!(
        while_gated.iter().any(|e| matches!(
            e,
            RuntimeEvent::AgentStatus(status)
                if status.state == krewos_events::AgentState::Running
                    && status.agent_id.as_deref() == Some(agent_id)
        )),
        "Running must be published before the provider responds, got: {while_gated:?}"
    );
    assert!(
        !while_gated
            .iter()
            .any(|e| matches!(e, RuntimeEvent::MessageDelta(_))),
        "no delta can exist before the provider responds: {while_gated:?}"
    );

    mock.gate.notify_one();
    let response = turn.await.expect("turn task");
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn openai_compat_retries_after_http_429_then_succeeds() {
    let mock = spawn_openai_compat_mock(MockLlmMode::RateLimitThenSuccess, TEST_LLM_MODEL);
    let path = temp_db_path("429-then-success");
    let agent_id = "agent-429-retry";
    seed_agent(&path, agent_id);
    let app = app_openai_with_store(&path, &mock.base_url);
    let response = post_turn(
        &app,
        json!({
            "agent_id": agent_id,
            "message": "retry me",
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        mock.request_count.load(Ordering::SeqCst),
        2,
        "must retry once after 429 then succeed"
    );
    let _ = mock.shutdown.send(());
    mock.server.join().expect("join mock");
}

#[tokio::test]
async fn openai_compat_exhausts_retries_on_repeated_http_429() {
    let mock = spawn_openai_compat_mock(MockLlmMode::RateLimitAlways, TEST_LLM_MODEL);
    let path = temp_db_path("429-exhaust");
    let agent_id = "agent-429-exhaust";
    seed_agent(&path, agent_id);
    let app = app_openai_with_store(&path, &mock.base_url);
    let response = post_turn(
        &app,
        json!({
            "agent_id": agent_id,
            "message": "keep rate limiting",
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let wire: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(
        wire.get("error").and_then(|v| v.as_str()),
        Some("upstream_rate_limited"),
        "expected upstream_rate_limited after retry exhaustion, got: {wire}"
    );
    assert_eq!(
        mock.request_count.load(Ordering::SeqCst),
        11,
        "initial attempt plus 10 retries"
    );
    let _ = mock.shutdown.send(());
    mock.server.join().expect("join mock");
}

#[tokio::test]
async fn openai_compat_honors_retry_after_seconds_before_success() {
    let mock = spawn_openai_compat_mock(MockLlmMode::RateLimitRetryAfterOneSecond, TEST_LLM_MODEL);
    let path = temp_db_path("429-retry-after-1s");
    let agent_id = "agent-429-retry-after-sec";
    seed_agent(&path, agent_id);
    let app = app_openai_with_store(&path, &mock.base_url);

    let started = std::time::Instant::now();
    let response = post_turn(
        &app,
        json!({
            "agent_id": agent_id,
            "message": "wait one second",
        }),
    )
    .await;
    let elapsed = started.elapsed();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        mock.request_count.load(Ordering::SeqCst),
        2,
        "must retry once after 429 then succeed"
    );
    assert!(
        elapsed >= Duration::from_millis(900),
        "Retry-After: 1 must delay the retry by about one second, elapsed={elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(30),
        "per-wait cap is 30s; elapsed={elapsed:?}"
    );

    let _ = mock.shutdown.send(());
    mock.server.join().expect("join mock");
}

#[tokio::test]
async fn openai_compat_honors_retry_after_http_date_before_success() {
    let mock = spawn_openai_compat_mock(MockLlmMode::RateLimitRetryAfterHttpDate, TEST_LLM_MODEL);
    let path = temp_db_path("429-retry-after-http-date");
    let agent_id = "agent-429-retry-after-date";
    seed_agent(&path, agent_id);
    let app = app_openai_with_store(&path, &mock.base_url);

    let started = std::time::Instant::now();
    let response = post_turn(
        &app,
        json!({
            "agent_id": agent_id,
            "message": "wait until http date",
        }),
    )
    .await;
    let elapsed = started.elapsed();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        mock.request_count.load(Ordering::SeqCst),
        2,
        "must retry once after 429 then succeed"
    );
    assert!(
        elapsed >= Duration::from_millis(900),
        "Retry-After HTTP-date must delay the retry by about one second, elapsed={elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(30),
        "per-wait cap is 30s; elapsed={elapsed:?}"
    );

    let _ = mock.shutdown.send(());
    mock.server.join().expect("join mock");
}

/// A gated turn on agent A's DM thread must not block a concurrent turn on agent B's thread.
#[tokio::test]
async fn concurrent_dm_turns_on_different_agent_threads_both_accepted() {
    let mock = spawn_openai_compat_mock(MockLlmMode::Gated, TEST_LLM_MODEL);
    let path = temp_db_path("dm-thread-ab");
    let agent_a = "agent-openai-dm-a";
    let agent_b = "agent-openai-dm-b";
    seed_agent(&path, agent_a);
    let conn = rusqlite::Connection::open(&path).expect("seed b");
    conn.execute(
        "INSERT INTO agents (id, name, created_at) VALUES (?1, ?2, ?3)",
        rusqlite::params![agent_b, "Agent B", "2026-01-01T00:00:00Z"],
    )
    .expect("agent b");

    let app = app_openai_with_store(&path, &mock.base_url);

    let first = tokio::spawn({
        let app = app.clone();
        async move { post_turn(&app, json!({ "agent_id": agent_a, "message": "dm-a" })).await }
    });
    let second = tokio::spawn({
        let app = app.clone();
        async move { post_turn(&app, json!({ "agent_id": agent_b, "message": "dm-b" })).await }
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while mock.request_count.load(Ordering::SeqCst) < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("both agents must reach the provider while gated");

    mock.gate.notify_one();
    mock.gate.notify_one();
    let first_response = first.await.expect("first turn task");
    let second_response = second.await.expect("second turn task");
    assert_eq!(first_response.status(), StatusCode::OK);
    assert_eq!(
        second_response.status(),
        StatusCode::OK,
        "a turn on another agent's DM thread must not wait on the first thread's lock"
    );

    let _ = mock.shutdown.send(());
    mock.server.join().expect("join mock");
}

/// After a failed upstream turn, the per-thread lock is released and a new turn is accepted.
#[tokio::test]
async fn dm_thread_accepts_new_turn_after_upstream_error() {
    let fail_mock = spawn_openai_compat_mock(MockLlmMode::UpstreamError, TEST_LLM_MODEL);
    let path = temp_db_path("dm-thread-after-err");
    let agent_id = "agent-openai-dm-retry";
    seed_agent(&path, agent_id);
    let (app, state) = openai_app_and_state(&path, &fail_mock.base_url);
    use krewos_runtime::test_seams::dm_thread_turn_lock_map_len;
    assert_eq!(dm_thread_turn_lock_map_len(&state), 0);

    let first = post_turn(
        &app,
        json!({ "agent_id": agent_id, "message": "fail once" }),
    )
    .await;
    assert_eq!(first.status(), StatusCode::BAD_GATEWAY);
    let body = axum::body::to_bytes(first.into_body(), usize::MAX)
        .await
        .expect("body");
    let wire: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(
        wire.get("error").and_then(|v| v.as_str()),
        Some("upstream_failed")
    );
    assert_eq!(
        dm_thread_turn_lock_map_len(&state),
        0,
        "lock map must be empty after the errored turn ends"
    );

    let _ = fail_mock.shutdown.send(());
    fail_mock.server.join().expect("join fail mock");

    let ok_mock = spawn_openai_compat_mock(MockLlmMode::Success, TEST_LLM_MODEL);
    let app = app_openai_with_store(&path, &ok_mock.base_url);
    let second = post_turn(
        &app,
        json!({ "agent_id": agent_id, "message": "try again" }),
    )
    .await;
    assert_eq!(
        second.status(),
        StatusCode::OK,
        "after an errored turn completes, the same DM thread must accept a new turn"
    );

    let _ = ok_mock.shutdown.send(());
    ok_mock.server.join().expect("join ok mock");
}

/// After ingress abort, once the detached turn finishes, the thread lock is free for a new POST.
#[tokio::test]
async fn dm_thread_accepts_new_turn_after_client_disconnect_and_detached_completion() {
    use futures::StreamExt;
    use krewos_events::{AGENT_DETAIL_TURN_DONE, AgentState, RuntimeEvent};
    use krewos_runtime::{PostTurnBody, run_turn_ingress, test_seams::dm_thread_turn_lock_map_len};

    let mock = spawn_openai_compat_mock(MockLlmMode::Success, TEST_LLM_MODEL);
    let path = temp_db_path("dm-after-disconnect-post");
    let agent_id = "agent-dm-disconnect-post";
    seed_agent(&path, agent_id);
    let (app, state) = openai_app_and_state(&path, &mock.base_url);
    assert_eq!(dm_thread_turn_lock_map_len(&state), 0);

    let bus = state.event_bus().clone();
    let events = bus.subscribe();
    tokio::pin!(events);

    let body = PostTurnBody {
        agent_id: Some(agent_id.into()),
        message: "abort then follow up".into(),
        thread_id: None,
        skill_id: None,
        attachment_ids: Vec::new(),
    };
    let state_for_ingress = state.clone();
    let handle = tokio::spawn(async move { run_turn_ingress(&state_for_ingress, body).await });
    tokio::time::timeout(Duration::from_secs(5), async {
        while mock.request_count.load(Ordering::SeqCst) < 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("detached turn must reach the provider before abort");
    handle.abort();

    tokio::time::timeout(Duration::from_secs(5), async {
        let mut turn_done = false;
        while let Some(event) = events.next().await {
            match event {
                RuntimeEvent::TurnCompleted(_) => turn_done = true,
                RuntimeEvent::AgentStatus(status)
                    if status.state == AgentState::Idle
                        && status.detail == AGENT_DETAIL_TURN_DONE =>
                {
                    turn_done = true;
                }
                _ => {}
            }
            if turn_done {
                break;
            }
        }
        assert!(turn_done, "detached turn must finish after ingress abort");
    })
    .await
    .expect("detached turn completion");

    tokio::time::timeout(Duration::from_secs(5), async {
        while dm_thread_turn_lock_map_len(&state) != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("per-thread lock map must be empty after the detached turn completes");

    let follow_up = post_turn(
        &app,
        json!({ "agent_id": agent_id, "message": "after disconnect" }),
    )
    .await;
    assert_eq!(
        follow_up.status(),
        StatusCode::OK,
        "a new turn on the same DM thread must be accepted after the detached turn ends"
    );
    assert_eq!(dm_thread_turn_lock_map_len(&state), 0);

    let _ = mock.shutdown.send(());
    mock.server.join().expect("join mock");
}

#[tokio::test]
async fn dm_thread_turn_lock_map_is_empty_after_turns_finish() {
    use krewos_runtime::test_seams::dm_thread_turn_lock_map_len;

    let mock = spawn_openai_compat_mock(MockLlmMode::Success, TEST_LLM_MODEL);
    let path = temp_db_path("dm-lock-map-prune");
    let agent_id = "agent-dm-lock-map";
    seed_agent(&path, agent_id);
    let (app, state) = openai_app_and_state(&path, &mock.base_url);
    assert_eq!(dm_thread_turn_lock_map_len(&state), 0);

    let response = post_turn(&app, json!({ "agent_id": agent_id, "message": "one turn" })).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        dm_thread_turn_lock_map_len(&state),
        0,
        "finished turns must remove their per-thread lock map entries"
    );

    let _ = mock.shutdown.send(());
    mock.server.join().expect("join mock");
}
