//! Default production ingress must wire OpenAI-compatible LLM HTTP (not offline stub).
//!
//! RED criteria 1, 2, 5 — exercised through the production composition root with fixture dependencies.

use std::fs;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, MutexGuard};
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
    INGRESS_PARENT_MESSAGE_ID, KREWOS_DATA_DIR_ENV, KREWOS_LLM_API_KEY_ENV,
    KREWOS_LLM_BASE_URL_ENV, KREWOS_LLM_MODEL_ENV, PROVIDER_UNAUTHORIZED_DETAIL, PostTurnBody,
    RuntimeApiState, RuntimeEventBus, RuntimeSettings,
    agent_loop::{assistant_message_delta, missing_byok_agent_status, running_agent_status},
    llm_env_test_serial_guard, llm_settings_from_env, runtime_api_state_for_app_with_settings,
    runtime_api_state_with_settings, store_api_test_router,
};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tower::ServiceExt;

const TURNS_PATH: &str = "/api/turns";
const SSE_PATH: &str = "/api/events";
const PRODUCTION_BYOK_FIXTURE: &str = "krewos-production-wire-byok-not-real";
/// Offline ingress stub reply — must never appear when production path lacks BYOK or uses OpenRouter HTTP.
const FORBIDDEN_STUB_ASSISTANT_REPLY: &str = "assistant-red-reply";
const FIXTURE_LLM_MODEL: &str = "krewos-production-wire-model";
const MOCK_LLM_ASSISTANT: &str = "mock-production-llm-assistant";
const PLACEHOLDER_LLM_BASE: &str = "https://placeholder.example/v1";

enum SqliteDataDirMode {
    /// Writable isolated dir so [`runtime_api_state_for_app`] attaches SQLite like `cargo run`.
    IsolatedTemp,
    /// Parent missing — production state must not attach a store (503 / skip persist preconditions).
    Unavailable,
}

struct LlmEnvGuard {
    previous_api_key: Option<String>,
    previous_base_url: Option<String>,
    previous_model: Option<String>,
    previous_data_dir: Option<String>,
    _serial: MutexGuard<'static, ()>,
}

impl LlmEnvGuard {
    fn set(api_key: Option<&str>, data_dir: SqliteDataDirMode) -> Self {
        let serial = llm_env_test_serial_guard();
        let previous_api_key = std::env::var(KREWOS_LLM_API_KEY_ENV).ok();
        let previous_base_url = std::env::var(KREWOS_LLM_BASE_URL_ENV).ok();
        let previous_model = std::env::var(KREWOS_LLM_MODEL_ENV).ok();
        let previous_data_dir = std::env::var(KREWOS_DATA_DIR_ENV).ok();
        match api_key {
            Some(key) => {
                unsafe { std::env::set_var(KREWOS_LLM_API_KEY_ENV, key) };
                unsafe { std::env::set_var(KREWOS_LLM_BASE_URL_ENV, PLACEHOLDER_LLM_BASE) };
                unsafe { std::env::set_var(KREWOS_LLM_MODEL_ENV, FIXTURE_LLM_MODEL) };
            }
            None => {
                unsafe { std::env::remove_var(KREWOS_LLM_API_KEY_ENV) };
                unsafe { std::env::remove_var(KREWOS_LLM_BASE_URL_ENV) };
                unsafe { std::env::remove_var(KREWOS_LLM_MODEL_ENV) };
            }
        }
        match data_dir {
            SqliteDataDirMode::IsolatedTemp => {
                let dir = crate::test_temp_dir().join(format!(
                    "krewos-openrouter-wire-data-{}",
                    std::process::id()
                ));
                fs::create_dir_all(&dir).expect("temp data dir");
                unsafe {
                    std::env::set_var(KREWOS_DATA_DIR_ENV, dir.to_string_lossy().as_ref());
                }
            }
            SqliteDataDirMode::Unavailable => {
                let parent_file = crate::test_temp_dir().join(format!(
                    "krewos-openrouter-wire-parent-file-{}",
                    std::process::id()
                ));
                let _ = fs::remove_file(&parent_file);
                fs::write(&parent_file, "not a directory").expect("write file");
                let bad = parent_file.join("nested");
                unsafe {
                    std::env::set_var(KREWOS_DATA_DIR_ENV, bad.to_string_lossy().as_ref());
                }
            }
        }
        Self {
            previous_api_key,
            previous_base_url,
            previous_model,
            previous_data_dir,
            _serial: serial,
        }
    }
}

impl Drop for LlmEnvGuard {
    fn drop(&mut self) {
        restore_env(KREWOS_LLM_API_KEY_ENV, &self.previous_api_key);
        restore_env(KREWOS_LLM_BASE_URL_ENV, &self.previous_base_url);
        restore_env(KREWOS_LLM_MODEL_ENV, &self.previous_model);
        match &self.previous_data_dir {
            Some(prev) => unsafe { std::env::set_var(KREWOS_DATA_DIR_ENV, prev) },
            None => unsafe { std::env::remove_var(KREWOS_DATA_DIR_ENV) },
        }
    }
}

fn restore_env(name: &str, previous: &Option<String>) {
    match previous {
        Some(prev) => unsafe { std::env::set_var(name, prev) },
        None => unsafe { std::env::remove_var(name) },
    }
}

async fn with_llm_env_async<F, Fut>(api_key: Option<&str>, data_dir: SqliteDataDirMode, f: F)
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let _env = LlmEnvGuard::set(api_key, data_dir);
    f().await;
}

#[derive(Clone)]
enum MockLlmMode {
    Success,
    Unauthorized,
}

#[derive(Clone)]
struct MockOpenAiState {
    mode: MockLlmMode,
    request_count: Arc<AtomicUsize>,
}

async fn mock_chat_completions(
    State(state): State<MockOpenAiState>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    state.request_count.fetch_add(1, Ordering::SeqCst);
    assert_eq!(
        body.get("model").and_then(|v| v.as_str()),
        Some(FIXTURE_LLM_MODEL),
        "production wire must send model from KREWOS_LLM_MODEL env"
    );
    match state.mode {
        MockLlmMode::Unauthorized => (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "invalid key" })),
        )
            .into_response(),
        MockLlmMode::Success => {
            let sse_body = format!(
                "data: {}\n\ndata: [DONE]\n\n",
                json!({
                    "choices": [{ "delta": { "content": MOCK_LLM_ASSISTANT } }]
                })
            );
            (
                StatusCode::OK,
                [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                sse_body,
            )
                .into_response()
        }
    }
}

fn spawn_openrouter_mock(
    mode: MockLlmMode,
) -> (
    String,
    Arc<AtomicUsize>,
    oneshot::Sender<()>,
    JoinHandle<()>,
) {
    let request_count = Arc::new(AtomicUsize::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let state = MockOpenAiState {
        mode,
        request_count: Arc::clone(&request_count),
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
        shutdown_tx,
        server,
    )
}

fn temp_db_path(label: &str) -> PathBuf {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-production-wire-{label}-{}",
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
        rusqlite::params![agent_id, "Production Agent", "2026-01-01T00:00:00Z"],
    )
    .expect("agent");
}

fn count_messages(path: &PathBuf) -> u32 {
    let conn = rusqlite::Connection::open(path).expect("count");
    conn.query_row("SELECT COUNT(*) FROM messages", [], |row| {
        row.get::<_, i64>(0)
    })
    .map(|n| n.max(0) as u32)
    .expect("count")
}

fn production_router_bare(store: Option<SqliteStore>) -> axum::Router {
    let bus = RuntimeEventBus::new();
    let state = match store {
        Some(store) => runtime_api_state_with_settings(
            bus,
            store,
            RuntimeSettings {
                llm: llm_settings_from_env(),
                ..Default::default()
            },
        ),
        None => RuntimeApiState::new(bus),
    };
    store_api_test_router(state)
}

fn production_router_with_mock(base_url: &str, store: Option<SqliteStore>) -> axum::Router {
    let bus = RuntimeEventBus::new();
    let settings = RuntimeSettings {
        llm: llm_settings_from_env(),
        ..Default::default()
    };
    let mut state = match store {
        Some(store) => runtime_api_state_with_settings(bus, store, settings),
        None => runtime_api_state_for_app_with_settings(bus, settings).expect("api state"),
    };
    state = state.with_openai_compat_base_url(base_url, FIXTURE_LLM_MODEL);
    store_api_test_router(state)
}

fn production_router_with_mock_without_sqlite(base_url: &str) -> axum::Router {
    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::new(bus).with_openai_compat_base_url(base_url, FIXTURE_LLM_MODEL);
    store_api_test_router(state)
}

async fn post_agent(app: &axum::Router, name: &str) -> String {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/agents")
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "name": name }).to_string()))
                .expect("post agent"),
        )
        .await
        .expect("post agent response");
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let body: Value = serde_json::from_slice(&bytes).expect("agent json");
    body["id"].as_str().expect("agent id").to_string()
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

fn assert_no_stub_reply(events: &[RuntimeEvent], context: &str) {
    for event in events {
        if let RuntimeEvent::MessageDelta(delta) = event {
            assert_ne!(
                delta.delta.as_str(),
                FORBIDDEN_STUB_ASSISTANT_REPLY,
                "{context} must not use offline StubByokProvider fake assistant"
            );
        }
    }
}

fn assert_no_secret_leak(text: &str, secret: &str, context: &str) {
    assert!(
        !text.contains(secret),
        "{context} must not leak BYOK secret"
    );
}

/// #1 Production factory + BYOK env → exactly one OpenRouter HTTP call; MVP model gate; not stub reply.
#[tokio::test]
async fn production_byok_post_turn_hits_openrouter_once_with_model_gate() {
    with_llm_env_async(
        Some(PRODUCTION_BYOK_FIXTURE),
        SqliteDataDirMode::IsolatedTemp,
        || async {
            let (base_url, request_count, shutdown, server) =
                spawn_openrouter_mock(MockLlmMode::Success);
            let app = production_router_with_mock(&base_url, None);
            let mut sse = open_sse(&app).await;
            assert_eq!(sse.status(), StatusCode::OK);

            let agent_id = post_agent(&app, "Production Wire Bot").await;
            let response = post_turn(
                &app,
                json!({
                    "agent_id": agent_id,
                    "message": "production openrouter wire",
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
            let thread_id = completed
                .get("completed")
                .and_then(|c| c.get("thread_id"))
                .and_then(|v| v.as_str())
                .map(str::to_string);

            let running = running_agent_status().with_agent_scope(&agent_id, thread_id.as_deref());
            let expected_delta = assistant_message_delta(
                &agent_id,
                INGRESS_PARENT_MESSAGE_ID,
                assistant_message_id,
                MOCK_LLM_ASSISTANT,
            )
            .with_agent_scope(&agent_id, thread_id.as_deref());
            // `message.user` (accepted user row), `agent.status` running, then the delta.
            let events = read_sse_events(&mut sse, 3, Duration::from_secs(3)).await;
            assert!(events.iter().any(|e| e == &running));
            assert!(
                events.iter().any(|e| e == &expected_delta),
                "must use OpenAiCompatible provider, got: {events:?}"
            );
            assert_no_stub_reply(&events, "BYOK production turn");
            assert_eq!(
                request_count.load(Ordering::SeqCst),
                1,
                "production path must perform exactly one OpenRouter HTTP completion"
            );
            for event in &events {
                assert_no_secret_leak(
                    &serde_json::to_string(event).expect("wire"),
                    PRODUCTION_BYOK_FIXTURE,
                    "SSE bus",
                );
            }

            let _ = shutdown.send(());
            server.join().expect("join mock");
        },
    )
    .await;
}

/// #2 Bare production factory (no mock base URL override) → fail-closed at ingress.
#[tokio::test]
async fn production_bare_factory_without_mock_url_fail_closed_at_ingress() {
    with_llm_env_async(None, SqliteDataDirMode::Unavailable, || async {
        let app = production_router_bare(None);
        let mut sse = open_sse(&app).await;

        let response = post_turn(
            &app,
            json!({
                "agent_id": "agent-production-bare-no-byok",
                "message": "must not hit openrouter.ai",
            }),
        )
        .await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);

        let events = read_sse_events(&mut sse, 1, Duration::from_secs(2)).await;
        assert_eq!(
            events,
            vec![
                missing_byok_agent_status().with_agent_scope("agent-production-bare-no-byok", None)
            ]
        );
        if let RuntimeEvent::AgentStatus(status) = &events[0] {
            assert_eq!(status.state, AgentState::Error);
            assert_eq!(status.detail, "byok_required");
        }
        assert_no_stub_reply(&events, "bare factory missing BYOK");
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, RuntimeEvent::MessageDelta(_))),
            "missing BYOK must not emit message.delta"
        );
    })
    .await;
}

/// Soft-empty `KREWOS_LLM_API_KEY` env → same fail-closed as unset; zero outbound HTTP.
#[tokio::test]
async fn production_soft_empty_llm_api_key_env_fail_closed_at_ingress_zero_http() {
    for soft_value in ["", "   ", "\t\n"] {
        with_llm_env_async(Some(soft_value), SqliteDataDirMode::Unavailable, || async {
            let (base_url, request_count, shutdown, server) =
                spawn_openrouter_mock(MockLlmMode::Success);
            let app = production_router_with_mock_without_sqlite(&base_url);
            let mut sse = open_sse(&app).await;

            let response = post_turn(
                &app,
                json!({
                    "agent_id": "agent-production-soft-empty-env",
                    "message": "empty env must not call provider",
                }),
            )
            .await;
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);

            let events = read_sse_events(&mut sse, 1, Duration::from_secs(2)).await;
            assert_eq!(
                events,
                vec![
                    missing_byok_agent_status()
                        .with_agent_scope("agent-production-soft-empty-env", None)
                ],
                "soft-empty KREWOS_LLM_API_KEY={soft_value:?} must fail-closed like missing"
            );
            assert_eq!(
                request_count.load(Ordering::SeqCst),
                0,
                "soft-empty env must not call LLM HTTP"
            );

            let _ = shutdown.send(());
            server.join().expect("join mock");
        })
        .await;
    }
}

/// #5 Completed production turn → User then Assistant rows; missing BYOK → zero persist.
#[tokio::test]
async fn production_byok_persists_user_then_assistant() {
    with_llm_env_async(
        Some(PRODUCTION_BYOK_FIXTURE),
        SqliteDataDirMode::IsolatedTemp,
        || async {
            let (base_url, _request_count, shutdown, server) =
                spawn_openrouter_mock(MockLlmMode::Success);
            let path = temp_db_path("persist-success");
            let agent_id = "agent-production-persist";
            seed_agent(&path, agent_id);
            let store = SqliteStore::open(&path).expect("store");
            let app = production_router_with_mock(&base_url, Some(store));

            let mut sse = open_sse(&app).await;
            let user_message = "  persist via production factory  ";
            let response = post_turn(
                &app,
                json!({
                    "agent_id": agent_id,
                    "message": user_message,
                }),
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            let _events = read_sse_events(&mut sse, 2, Duration::from_secs(3)).await;

            let audit = SqliteStore::open(&path).expect("audit");
            let dm = audit
                .agent_dm_thread(agent_id)
                .expect("dm")
                .expect("canonical dm");
            let messages = audit.list_messages_for_thread(&dm.id).expect("messages");
            assert_eq!(messages.len(), 2);
            assert_eq!(messages[0].role, MessageRole::User);
            assert_eq!(messages[1].role, MessageRole::Assistant);
            assert_eq!(messages[1].body, MOCK_LLM_ASSISTANT);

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
            let list_json: Value = serde_json::from_slice(
                &list_response
                    .into_body()
                    .collect()
                    .await
                    .expect("collect")
                    .to_bytes(),
            )
            .expect("json");
            assert!(
                list_json["threads"]
                    .as_array()
                    .is_some_and(|rows| rows.is_empty()),
                "private DM must not appear in sidebar thread list"
            );

            let _ = shutdown.send(());
            server.join().expect("join mock");
        },
    )
    .await;
}

#[tokio::test]
async fn production_missing_byok_and_provider_401_zero_persist() {
    with_llm_env_async(None, SqliteDataDirMode::IsolatedTemp, || async {
        let path = temp_db_path("no-byok-persist");
        let agent_id = "agent-production-no-byok-persist";
        seed_agent(&path, agent_id);
        let store = SqliteStore::open(&path).expect("store");
        let (base_url, _, shutdown, server) = spawn_openrouter_mock(MockLlmMode::Success);
        let app = production_router_with_mock(&base_url, Some(store));

        let mut sse = open_sse(&app).await;
        let response = post_turn(
            &app,
            json!({
                "agent_id": agent_id,
                "message": "no persist without byok",
            }),
        )
        .await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let _ = read_sse_events(&mut sse, 1, Duration::from_secs(2)).await;
        assert_eq!(count_messages(&path), 0);

        let _ = shutdown.send(());
        server.join().expect("join mock");
    })
    .await;

    with_llm_env_async(
        Some(PRODUCTION_BYOK_FIXTURE),
        SqliteDataDirMode::IsolatedTemp,
        || async {
            let (base_url, _, shutdown, server) = spawn_openrouter_mock(MockLlmMode::Unauthorized);
            let path = temp_db_path("401-persist");
            let agent_id = "agent-production-401-persist";
            seed_agent(&path, agent_id);
            let store = SqliteStore::open(&path).expect("store");
            let app = production_router_with_mock(&base_url, Some(store));

            let mut sse = open_sse(&app).await;
            let response = post_turn(
                &app,
                json!({
                    "agent_id": agent_id,
                    "message": "401 must not persist",
                }),
            )
            .await;
            assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
            let events = read_sse_events(&mut sse, 3, Duration::from_secs(3)).await;
            let unauthorized = events
                .iter()
                .find(|event| {
                    matches!(
                        event,
                        RuntimeEvent::AgentStatus(status)
                            if status.detail == PROVIDER_UNAUTHORIZED_DETAIL
                    )
                })
                .expect("401 must publish provider_unauthorized");
            if let RuntimeEvent::AgentStatus(status) = unauthorized {
                assert_eq!(status.detail, PROVIDER_UNAUTHORIZED_DETAIL);
            }
            assert_eq!(
                count_messages(&path),
                1,
                "401 keeps the user row with turn_status upstream_unauthorized"
            );
            for event in &events {
                assert_no_secret_leak(
                    &serde_json::to_string(event).expect("wire"),
                    PRODUCTION_BYOK_FIXTURE,
                    "SSE after 401",
                );
            }

            let _ = shutdown.send(());
            server.join().expect("join mock");
        },
    )
    .await;
}
