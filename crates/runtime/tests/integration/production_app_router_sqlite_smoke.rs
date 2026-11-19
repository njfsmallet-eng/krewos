//! Production router and composition root with isolated data and explicitly supplied fixture dependencies.
//!
//! Happy-path E2E runs on **`app_router`** (same stack as `cargo run`), not only test routers.

use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::MutexGuard;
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
use krewos_runtime::store::{MessageRole, SqliteStore, schema_sql};
use krewos_runtime::{
    KREWOS_DATA_DIR_ENV, KREWOS_LLM_API_KEY_ENV, KREWOS_LLM_BASE_URL_ENV, KREWOS_LLM_MODEL_ENV,
    RuntimeEventBus, RuntimeSettings, app_router, llm_env_test_serial_guard, llm_settings_from_env,
    runtime_api_state_for_app_with_settings,
};
use leptos::config::get_configuration;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tower::ServiceExt;

const PRODUCTION_BYOK_FIXTURE: &str = "krewos-production-smoke-byok-not-real";
const FIXTURE_LLM_MODEL: &str = "krewos-production-smoke-model";
const MOCK_ASSISTANT: &str = "mock-production-smoke-assistant";
const USER_MESSAGE: &str = "production smoke turn message";

struct EnvGuard {
    data_dir_previous: Option<String>,
    llm_base_previous: Option<String>,
    llm_key_previous: Option<String>,
    llm_model_previous: Option<String>,
    _serial: MutexGuard<'static, ()>,
}

impl EnvGuard {
    /// `llm` is `(base_url, api_key, model)` when configuring server LLM env.
    fn set(data_dir: &Path, llm: Option<(&str, &str, &str)>) -> Self {
        let _serial = llm_env_test_serial_guard();
        let data_dir_previous = std::env::var(KREWOS_DATA_DIR_ENV).ok();
        let llm_base_previous = std::env::var(KREWOS_LLM_BASE_URL_ENV).ok();
        let llm_key_previous = std::env::var(KREWOS_LLM_API_KEY_ENV).ok();
        let llm_model_previous = std::env::var(KREWOS_LLM_MODEL_ENV).ok();
        unsafe { std::env::set_var(KREWOS_DATA_DIR_ENV, data_dir.to_string_lossy().as_ref()) };
        match llm {
            Some((base_url, api_key, model)) => {
                unsafe { std::env::set_var(KREWOS_LLM_BASE_URL_ENV, base_url) };
                unsafe { std::env::set_var(KREWOS_LLM_API_KEY_ENV, api_key) };
                unsafe { std::env::set_var(KREWOS_LLM_MODEL_ENV, model) };
            }
            None => {
                unsafe { std::env::remove_var(KREWOS_LLM_BASE_URL_ENV) };
                unsafe { std::env::remove_var(KREWOS_LLM_API_KEY_ENV) };
                unsafe { std::env::remove_var(KREWOS_LLM_MODEL_ENV) };
            }
        }
        Self {
            data_dir_previous,
            llm_base_previous,
            llm_key_previous,
            llm_model_previous,
            _serial,
        }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.data_dir_previous {
            Some(prev) => unsafe { std::env::set_var(KREWOS_DATA_DIR_ENV, prev) },
            None => unsafe { std::env::remove_var(KREWOS_DATA_DIR_ENV) },
        }
        restore_env(KREWOS_LLM_BASE_URL_ENV, &self.llm_base_previous);
        restore_env(KREWOS_LLM_API_KEY_ENV, &self.llm_key_previous);
        restore_env(KREWOS_LLM_MODEL_ENV, &self.llm_model_previous);
    }
}

fn restore_env(name: &str, previous: &Option<String>) {
    match previous {
        Some(prev) => unsafe { std::env::set_var(name, prev) },
        None => unsafe { std::env::remove_var(name) },
    }
}

#[derive(Clone)]
struct MockOpenAiState {
    request_count: std::sync::Arc<AtomicUsize>,
}

async fn mock_chat_completions(
    State(state): State<MockOpenAiState>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    state.request_count.fetch_add(1, Ordering::SeqCst);
    assert_eq!(
        body.get("model").and_then(|v| v.as_str()),
        Some(FIXTURE_LLM_MODEL)
    );
    let sse_body = format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({
            "choices": [{ "delta": { "content": MOCK_ASSISTANT } }]
        })
    );
    (
        StatusCode::OK,
        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
        sse_body,
    )
        .into_response()
}

fn spawn_openrouter_mock() -> (
    String,
    std::sync::Arc<AtomicUsize>,
    oneshot::Sender<()>,
    JoinHandle<()>,
) {
    let request_count = std::sync::Arc::new(AtomicUsize::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let state = MockOpenAiState {
        request_count: std::sync::Arc::clone(&request_count),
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

fn temp_data_dir(label: &str) -> PathBuf {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-production-smoke-{label}-{}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("temp data dir");
    dir
}

fn production_app_router_from_env() -> axum::Router {
    let leptos_options = get_configuration(None)
        .expect("leptos configuration")
        .leptos_options;
    app_router(
        leptos_options,
        runtime_api_state_for_app_with_settings(
            RuntimeEventBus::new(),
            RuntimeSettings {
                llm: llm_settings_from_env(),
                ..Default::default()
            },
        )
        .expect("api state"),
    )
}

async fn json_response(response: axum::http::Response<Body>) -> (StatusCode, Value) {
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let text = String::from_utf8_lossy(&bytes);
    let body = serde_json::from_str(&text)
        .unwrap_or_else(|_| json!({ "_non_json_body": text.to_string() }));
    (status, body)
}

/// B2/B4 happy path: create → turn (mock) → threads + User→Assistant persist.
async fn run_production_smoke_happy_path(
    app: &axum::Router,
    request_count: &std::sync::Arc<AtomicUsize>,
) {
    let (status, created) = json_response(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/agents")
                    .header(axum::http::header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"name":"Smoke Bot"}"#))
                    .expect("post agents"),
            )
            .await
            .expect("response"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "POST /api/agents: {created}");
    let agent_id = created["id"].as_str().expect("agent id");

    let (status, list) = json_response(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/agents")
                    .body(Body::empty())
                    .expect("get agents"),
            )
            .await
            .expect("response"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let agents = list.as_array().expect("agents array");
    assert!(
        agents
            .iter()
            .any(|row| row["id"].as_str() == Some(agent_id)),
        "GET /api/agents must include created agent, got: {list}"
    );

    let (status, turn_body) = json_response(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/turns")
                    .header(axum::http::header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "agent_id": agent_id,
                            "message": USER_MESSAGE,
                        })
                        .to_string(),
                    ))
                    .expect("post turn"),
            )
            .await
            .expect("response"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "POST /api/turns: {turn_body}");
    assert_eq!(
        request_count.load(Ordering::SeqCst),
        1,
        "production BYOK path must call LLM HTTP once"
    );

    let (status, threads_body) = json_response(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/api/agents/{agent_id}/threads"))
                    .body(Body::empty())
                    .expect("get threads"),
            )
            .await
            .expect("response"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "GET threads: {threads_body}");
    let threads = threads_body["threads"].as_array().expect("threads array");
    assert!(
        threads.is_empty(),
        "private DM must not appear in sidebar thread list after first turn"
    );

    let db_path = krewos_runtime::app_sqlite_path();
    let store = SqliteStore::open(&db_path).expect("open persisted db");
    let dm = store
        .agent_dm_thread(agent_id)
        .expect("dm lookup")
        .expect("canonical DM after first turn");
    let messages = store
        .list_messages_for_thread(&dm.id)
        .expect("list messages");
    let roles: Vec<MessageRole> = messages.iter().map(|m| m.role).collect();
    assert_eq!(
        roles,
        vec![MessageRole::User, MessageRole::Assistant],
        "B4: turn must persist User then Assistant in store"
    );
}

#[test]
fn runtime_api_state_for_app_attaches_sqlite_when_data_dir_available() {
    let data_dir = temp_data_dir("state-attach");
    let _env = EnvGuard::set(&data_dir, None);
    let state = runtime_api_state_for_app_with_settings(
        RuntimeEventBus::new(),
        RuntimeSettings {
            llm: llm_settings_from_env(),
            ..Default::default()
        },
    )
    .expect("api state");
    assert!(
        state.sqlite_store().is_some(),
        "production state must attach SQLite when data dir is available"
    );
}

#[test]
fn validate_startup_config_fails_when_data_dir_cannot_be_created() {
    let parent_file =
        crate::test_temp_dir().join(format!("krewos-data-parent-file-{}", std::process::id()));
    let _ = fs::remove_file(&parent_file);
    fs::write(&parent_file, "not a directory").expect("write file");
    let bad_data_dir = parent_file.join("nested");
    let _env = EnvGuard::set(&bad_data_dir, None);
    let err = krewos_runtime::validate_startup_config()
        .expect_err("startup must refuse when KREWOS_DATA_DIR cannot be created");
    assert!(
        err.contains("data") || err.contains("directory") || err.contains("sqlite"),
        "error must mention the data path or sqlite, got: {err}"
    );
}

#[tokio::test]
async fn app_router_smoke_create_agent_list_turn_threads() {
    let data_dir = temp_data_dir("app-router-smoke");
    let (mock_base, request_count, shutdown, server) = spawn_openrouter_mock();
    let _env = EnvGuard::set(
        &data_dir,
        Some((&mock_base, PRODUCTION_BYOK_FIXTURE, FIXTURE_LLM_MODEL)),
    );

    let app = production_app_router_from_env();
    run_production_smoke_happy_path(&app, &request_count).await;

    let _ = shutdown.send(());
    server.join().expect("join mock");
}

#[test]
fn production_startup_refuses_invalid_data_dir_instead_of_serving_without_sqlite() {
    let parent_file =
        crate::test_temp_dir().join(format!("krewos-503-parent-file-{}", std::process::id()));
    let _ = fs::remove_file(&parent_file);
    fs::write(&parent_file, "not a directory").expect("write file");
    let bad_data_dir = parent_file.join("nested");
    let _env = EnvGuard::set(&bad_data_dir, None);
    assert!(
        krewos_runtime::validate_startup_config().is_err(),
        "invalid KREWOS_DATA_DIR must fail startup validation"
    );
}

#[test]
fn app_sqlite_schema_has_no_plaintext_byok_columns() {
    for line in schema_sql().lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("--") || trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        for forbidden in ["api_key", "openrouter_api_key", "authorization", "bearer"] {
            assert!(
                !lower.contains(forbidden),
                "SQLite DDL must not define plaintext secret column `{forbidden}`, got line: {trimmed}"
            );
        }
    }
}

#[test]
fn runtime_api_state_for_app_never_logs_byok_key() {
    let data_dir = temp_data_dir("no-log-byok");
    let _env = EnvGuard::set(
        &data_dir,
        Some((
            "https://api.openai.com/v1",
            PRODUCTION_BYOK_FIXTURE,
            FIXTURE_LLM_MODEL,
        )),
    );
    let state = runtime_api_state_for_app_with_settings(
        RuntimeEventBus::new(),
        RuntimeSettings {
            llm: llm_settings_from_env(),
            ..Default::default()
        },
    )
    .expect("api state");
    let creds = state.server_byok().expect("BYOK configured in test");
    let debug = format!("{creds:?}");
    assert!(
        !debug.contains(PRODUCTION_BYOK_FIXTURE),
        "BYOK credentials debug must redact key at boot wiring time, got: {debug}"
    );
}
