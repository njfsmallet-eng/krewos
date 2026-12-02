//! `turn.end` at info must carry bounded `upstream_detail` on `failed_upstream`.

use std::io::Write;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread::{JoinHandle, sleep};
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode};
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use http_body_util::BodyExt;
use krewos_runtime::store::{SqliteStore, schema_sql};
use krewos_runtime::{
    ByokCredentials, PostTurnBody, RuntimeApiState, RuntimeEventBus, store_api_test_router,
};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tower::ServiceExt;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;

const TURNS_PATH: &str = "/api/turns";
const TEST_BYOK_SECRET: &str = "krewos-red-byok-secret-not-real-llm-key";
const TEST_LLM_MODEL: &str = "krewos-fixture-llm-model";

#[derive(Clone)]
enum MockMode {
    Http503WithBody(String),
    BadSseMidStream,
}

#[derive(Clone)]
struct MockState {
    mode: MockMode,
}

async fn mock_chat_completions(
    State(state): State<MockState>,
    _headers: axum::http::HeaderMap,
    Json(_body): Json<Value>,
) -> impl IntoResponse {
    match &state.mode {
        MockMode::Http503WithBody(body) => (
            StatusCode::SERVICE_UNAVAILABLE,
            [
                (axum::http::header::CONTENT_TYPE, "application/json"),
                (axum::http::header::RETRY_AFTER, "0"),
            ],
            body.clone(),
        )
            .into_response(),
        MockMode::BadSseMidStream => (
            StatusCode::OK,
            [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
            format!(
                "data: {}\n\ndata: {{not valid json at all\n\n",
                json!({ "choices": [{ "delta": { "content": "partial" } }] })
            ),
        )
            .into_response(),
    }
}

struct MockHandle {
    base_url: String,
    shutdown: oneshot::Sender<()>,
    server: JoinHandle<()>,
}

fn spawn_mock(mode: MockMode) -> MockHandle {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let app = Router::new()
        .route("/v1/chat/completions", post(mock_chat_completions))
        .with_state(MockState { mode });
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let server = std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().expect("rt");
        rt.block_on(async {
            let server = axum::serve(
                tokio::net::TcpListener::from_std(listener).expect("listener"),
                app,
            );
            let _ = server
                .with_graceful_shutdown(async {
                    let _ = shutdown_rx.await;
                })
                .await;
        });
    });
    sleep(Duration::from_millis(50));
    MockHandle {
        base_url: format!("http://127.0.0.1:{port}/v1"),
        shutdown: shutdown_tx,
        server,
    }
}

fn temp_db_path(label: &str) -> PathBuf {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-turn-end-upstream-{label}-{}",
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

fn app_with_store(path: &PathBuf, base_url: &str) -> axum::Router {
    let store = SqliteStore::open(path).expect("open");
    store.migrate().expect("migrate");
    let state = RuntimeApiState::with_server_byok_openai_compat_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", TEST_BYOK_SECRET),
        base_url,
        TEST_LLM_MODEL,
        store,
    );
    store_api_test_router(state)
}

async fn post_turn(app: &axum::Router, agent_id: &str, message: &str) -> (StatusCode, Value) {
    let body = json!({ "agent_id": agent_id, "message": message });
    let _: PostTurnBody = serde_json::from_value(body.clone()).expect("body");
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
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let wire = serde_json::from_slice(&bytes).expect("json");
    (status, wire)
}

#[derive(Clone)]
struct SharedLog(Arc<std::sync::Mutex<Vec<u8>>>);

struct LogWriter {
    buf: Arc<std::sync::Mutex<Vec<u8>>>,
}

impl Write for LogWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.buf.lock().expect("lock").extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for SharedLog {
    type Writer = LogWriter;

    fn make_writer(&'a self) -> Self::Writer {
        LogWriter {
            buf: self.0.clone(),
        }
    }
}

fn install_info_log_capture() -> (
    Arc<std::sync::Mutex<Vec<u8>>>,
    tracing::subscriber::DefaultGuard,
) {
    let buf = Arc::new(std::sync::Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_target(false)
        .with_env_filter(EnvFilter::new("krewos_runtime=info,info"))
        .with_writer(SharedLog(buf.clone()))
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    (buf, guard)
}

fn turn_end_upstream_detail_field(log_text: &str) -> Option<String> {
    for line in log_text.lines() {
        if !line.contains("turn.end") {
            continue;
        }
        if let Some(start) = line.find("upstream_detail=") {
            let rest = &line[start + "upstream_detail=".len()..];
            let value = rest.trim_matches('"');
            return Some(value.to_string());
        }
    }
    None
}

#[tokio::test]
async fn turn_end_logs_http_status_on_failed_upstream() {
    let (buf, _guard) = install_info_log_capture();
    let mock = spawn_mock(MockMode::Http503WithBody(
        json!({ "error": "overloaded" }).to_string(),
    ));
    let path = temp_db_path("http-503");
    let agent_id = "agent-upstream-503";
    seed_agent(&path, agent_id);
    let app = app_with_store(&path, &mock.base_url);

    let (status, wire) = post_turn(&app, agent_id, "hi").await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(
        wire.get("error").and_then(|v| v.as_str()),
        Some("upstream_failed")
    );

    let bytes = buf.lock().expect("lock").clone();
    let text = String::from_utf8_lossy(&bytes);
    let detail = turn_end_upstream_detail_field(&text).expect("upstream_detail on turn.end");
    assert!(
        detail.contains("http 503"),
        "expected http 503 in upstream_detail, logs:\n{text}"
    );
    assert!(
        detail.contains("overloaded"),
        "expected body excerpt in upstream_detail, got: {detail}"
    );

    let _ = mock.shutdown.send(());
    mock.server.join().expect("join");
}

#[tokio::test]
async fn turn_end_limits_unicode_body_excerpt_to_512_e() {
    let (buf, _guard) = install_info_log_capture();
    let body = "é".repeat(513);
    let mock = spawn_mock(MockMode::Http503WithBody(body));
    let path = temp_db_path("body-e");
    let agent_id = "agent-body-e";
    seed_agent(&path, agent_id);
    let app = app_with_store(&path, &mock.base_url);

    let _ = post_turn(&app, agent_id, "hi").await;

    let bytes = buf.lock().expect("lock").clone();
    let text = String::from_utf8_lossy(&bytes);
    let detail = turn_end_upstream_detail_field(&text).expect("upstream_detail");
    let after = detail.strip_prefix("http 503 ").expect("prefix");
    assert_eq!(after.chars().count(), 512);
    assert_eq!(after, "é".repeat(512));

    let _ = mock.shutdown.send(());
    mock.server.join().expect("join");
}

#[tokio::test]
async fn turn_end_invalid_sse_line_truncated_not_serde_message() {
    let (buf, _guard) = install_info_log_capture();
    let mock = spawn_mock(MockMode::BadSseMidStream);
    let path = temp_db_path("bad-sse");
    let agent_id = "agent-bad-sse";
    seed_agent(&path, agent_id);
    let app = app_with_store(&path, &mock.base_url);

    let _ = post_turn(&app, agent_id, "hi").await;

    let bytes = buf.lock().expect("lock").clone();
    let text = String::from_utf8_lossy(&bytes);
    let detail = turn_end_upstream_detail_field(&text).expect("upstream_detail");
    assert!(
        detail.contains("not valid json"),
        "expected raw SSE line in detail, got: {detail}"
    );
    assert!(
        !detail.contains("expected value"),
        "serde message must not replace SSE line: {detail}"
    );
    assert!(detail.chars().count() <= 512, "detail too long: {detail}");

    let _ = mock.shutdown.send(());
    mock.server.join().expect("join");
}

#[tokio::test]
async fn turn_end_connection_error_fills_upstream_detail() {
    let (buf, _guard) = install_info_log_capture();
    let path = temp_db_path("conn-refused");
    let agent_id = "agent-conn";
    seed_agent(&path, agent_id);
    let store = SqliteStore::open(&path).expect("open");
    store.migrate().expect("migrate");
    let state = RuntimeApiState::with_server_byok(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", TEST_BYOK_SECRET),
    )
    .with_openai_compat_config(
        krewos_runtime::OpenAiCompatConfig::new("http://127.0.0.1:1/v1", TEST_LLM_MODEL)
            .with_max_retries(0),
    )
    .with_attached_sqlite_store(store);
    let app = store_api_test_router(state);

    let _ = post_turn(&app, agent_id, "hi").await;

    let bytes = buf.lock().expect("lock").clone();
    let text = String::from_utf8_lossy(&bytes);
    let detail = turn_end_upstream_detail_field(&text).expect("upstream_detail");
    assert!(
        !detail.is_empty(),
        "connection failure must produce non-empty upstream_detail, logs:\n{text}"
    );
    assert!(
        !detail.contains("http 503"),
        "connection error should not fake HTTP status: {detail}"
    );
}

#[tokio::test]
async fn turn_end_redacts_secrets_in_upstream_detail() {
    let (buf, _guard) = install_info_log_capture();
    let body = "rate limit sk-secretkey1234567890 Bearer abcdef tail".to_string();
    let mock = spawn_mock(MockMode::Http503WithBody(body));
    let path = temp_db_path("redact");
    let agent_id = "agent-redact";
    seed_agent(&path, agent_id);
    let app = app_with_store(&path, &mock.base_url);

    let _ = post_turn(&app, agent_id, "hi").await;

    let bytes = buf.lock().expect("lock").clone();
    let text = String::from_utf8_lossy(&bytes);
    assert!(
        !text.contains("secretkey"),
        "logs must not contain sk- secret: {text}"
    );
    assert!(
        !text.contains("abcdef"),
        "logs must not contain bearer token: {text}"
    );
    assert!(
        !text.contains("Authorization"),
        "must not log request Authorization header: {text}"
    );
    let detail = turn_end_upstream_detail_field(&text).expect("upstream_detail");
    assert!(detail.contains("[redacted]"));
    assert!(detail.contains("Bearer [redacted]"));

    let _ = mock.shutdown.send(());
    mock.server.join().expect("join");
}

#[tokio::test]
async fn turn_end_completed_has_empty_upstream_detail() {
    let (buf, _guard) = install_info_log_capture();
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let server = std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().expect("rt");
        rt.block_on(async {
            async fn ok_sse() -> impl IntoResponse {
                (
                    StatusCode::OK,
                    [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                    format!(
                        "data: {}\n\ndata: [DONE]\n\n",
                        json!({ "choices": [{ "delta": { "content": "ok" } }] })
                    ),
                )
                    .into_response()
            }
            let app = Router::new().route("/v1/chat/completions", post(ok_sse));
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
    let base_url = format!("http://127.0.0.1:{port}/v1");

    let path = temp_db_path("completed");
    let agent_id = "agent-ok";
    seed_agent(&path, agent_id);
    let app = app_with_store(&path, &base_url);

    let (status, wire) = post_turn(&app, agent_id, "hello").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        wire.get("completed")
            .and_then(|v| v.get("assistant_message_id"))
            .is_some(),
        "expected completed turn JSON, got: {wire}"
    );

    let bytes = buf.lock().expect("lock").clone();
    let text = String::from_utf8_lossy(&bytes);
    let detail = turn_end_upstream_detail_field(&text).unwrap_or_default();
    assert_eq!(
        detail, "",
        "completed turn.end must have empty upstream_detail"
    );

    let _ = shutdown_tx.send(());
    server.join().expect("join");
}
