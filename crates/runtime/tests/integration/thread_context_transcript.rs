//! Thread transcript reload into OpenAI `messages[]` before completion.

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
use krewos_runtime::store::{Message, MessageRole, SqliteStore, schema_sql};
use krewos_runtime::{
    AGENT_IDENTITY_SYSTEM_PREFIX, AGENT_PRIVATE_DM_SOFT_SYSTEM_HINT, ByokCredentials,
    COMPILED_MESSAGES_MAX_CHARS, PostTurnBody, RuntimeApiState, RuntimeEventBus,
    THREAD_HISTORY_MAX_MESSAGES, compile_turn_messages, store_api_test_router,
};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tower::ServiceExt;

const TEST_BYOK_SECRET: &str = "krewos-thread-context-byok-not-real";
const TEST_LLM_MODEL: &str = "krewos-thread-context-model";

#[derive(Clone)]
struct MockLlmState {
    last_body: Arc<Mutex<Option<Value>>>,
    request_count: Arc<AtomicUsize>,
}

async fn mock_chat_completions(
    State(state): State<MockLlmState>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    state.request_count.fetch_add(1, Ordering::SeqCst);
    *state.last_body.lock().expect("lock") = Some(body);
    let sse_body = format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({ "choices": [{ "delta": { "content": "mock-reply" } }] })
    );
    (
        StatusCode::OK,
        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
        sse_body,
    )
        .into_response()
}

struct MockHandle {
    base_url: String,
    last_body: Arc<Mutex<Option<Value>>>,
    request_count: Arc<AtomicUsize>,
    shutdown: oneshot::Sender<()>,
    server: JoinHandle<()>,
}

fn spawn_mock() -> MockHandle {
    let last_body = Arc::new(Mutex::new(None));
    let request_count = Arc::new(AtomicUsize::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let state = MockLlmState {
        last_body: Arc::clone(&last_body),
        request_count: Arc::clone(&request_count),
    };
    let app = Router::new()
        .route("/v1/chat/completions", post(mock_chat_completions))
        .with_state(state);
    let (shutdown, shutdown_rx) = oneshot::channel();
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
        last_body,
        request_count,
        shutdown,
        server,
    }
}

fn temp_db(label: &str) -> PathBuf {
    let dir = crate::test_temp_dir().join(format!("krewos-slice1-{label}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    dir.join("store.sqlite")
}

fn seed_agent(path: &PathBuf, agent_id: &str) {
    let conn = rusqlite::Connection::open(path).expect("open");
    conn.execute_batch(schema_sql()).expect("schema");
    conn.execute(
        "INSERT INTO agents (id, name, created_at) VALUES (?1, ?2, ?3)",
        rusqlite::params![agent_id, "Agent", "2026-01-01T00:00:00Z"],
    )
    .expect("agent");
}

fn wire_messages(body: &Value) -> Vec<Value> {
    body.get("messages")
        .and_then(|m| m.as_array())
        .cloned()
        .unwrap_or_default()
}

fn assert_current_date_section(content: &str) {
    assert!(
        content.starts_with("Current Date: "),
        "expected current date hint, got {content}"
    );
    let label = content.strip_prefix("Current Date: ").expect("prefix");
    assert!(
        label.split(", ").count() >= 3,
        "current date label must be weekday + long month + year, got {label}"
    );
}

#[test]
fn compile_respects_public_budget_constants() {
    let mut history = Vec::new();
    for i in 0..50 {
        history.push(Message {
            id: format!("m{i}"),
            thread_id: "t".into(),
            role: if i % 2 == 0 {
                MessageRole::User
            } else {
                MessageRole::Assistant
            },
            body: format!("chunk-{i}"),
            created_at: format!("2026-01-01T00:00:{i:02}.000000000Z"),
            agent_id: None,
            turn_status: None,
        });
    }
    let compiled = compile_turn_messages(None, None, &history, "final-user");
    let transcript_msgs = compiled.len();
    assert!(transcript_msgs <= THREAD_HISTORY_MAX_MESSAGES);
    let chars: usize = compiled.iter().map(|m| m.content.len()).sum();
    assert!(chars <= COMPILED_MESSAGES_MAX_CHARS || compiled.len() <= 1);
    assert_eq!(compiled.last().unwrap().content, "final-user");
}

/// Second turn on an existing thread must reload prior user/assistant rows into provider messages.
#[tokio::test]
async fn second_turn_on_thread_sends_prior_transcript_to_llm() {
    let mock = spawn_mock();
    let path = temp_db("second-turn");
    let agent_id = "agent-slice1-reload";
    seed_agent(&path, agent_id);

    let store = SqliteStore::open(&path).expect("store");
    store.migrate().expect("migrate");
    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok_openai_compat_and_sqlite_store(
        bus,
        ByokCredentials::new("llm", TEST_BYOK_SECRET),
        &mock.base_url,
        TEST_LLM_MODEL,
        store,
    );
    let app = store_api_test_router(state);

    let first = post_turn(
        &app,
        json!({ "agent_id": agent_id, "message": "first user turn" }),
    )
    .await;
    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(mock.request_count.load(Ordering::SeqCst), 1);

    let audit = SqliteStore::open(&path).expect("audit");
    audit.migrate().expect("migrate audit");
    let thread_id = audit
        .agent_dm_thread(agent_id)
        .expect("dm")
        .expect("canonical dm")
        .id;

    let first_wire = wire_messages(mock.last_body.lock().expect("lock").as_ref().expect("body"));
    assert_eq!(
        first_wire.len(),
        2,
        "first turn must send merged system message + user message"
    );
    assert_eq!(first_wire[0]["role"], "system");
    let first_system = first_wire[0]
        .get("content")
        .and_then(|c| c.as_str())
        .expect("system");
    let first_sections: Vec<&str> = first_system.split("\n\n").collect();
    assert_eq!(first_sections.len(), 3);
    assert!(first_sections[0].starts_with(AGENT_IDENTITY_SYSTEM_PREFIX));
    assert_current_date_section(first_sections[1]);
    assert_eq!(first_sections[2], AGENT_PRIVATE_DM_SOFT_SYSTEM_HINT);
    assert_eq!(
        first_wire[1].get("content").and_then(|c| c.as_str()),
        Some("first user turn")
    );

    let second = post_turn(
        &app,
        json!({
            "agent_id": agent_id,
            "thread_id": thread_id,
            "message": "second user turn",
        }),
    )
    .await;
    assert_eq!(second.status(), StatusCode::OK);
    assert_eq!(mock.request_count.load(Ordering::SeqCst), 2);

    let messages = wire_messages(
        mock.last_body
            .lock()
            .expect("lock")
            .as_ref()
            .expect("second body"),
    );
    assert_eq!(
        messages.len(),
        4,
        "expected merged system + prior user+assistant + current user"
    );
    assert_eq!(messages[0]["role"], "system");
    let second_sections: Vec<&str> = messages[0]["content"]
        .as_str()
        .expect("system")
        .split("\n\n")
        .collect();
    assert_eq!(second_sections.len(), 3);
    assert_current_date_section(second_sections[1]);
    assert_eq!(messages[1]["role"], "user");
    assert_eq!(messages[1]["content"], "first user turn");
    assert_eq!(messages[2]["role"], "assistant");
    assert_eq!(messages[2]["content"], "mock-reply");
    assert_eq!(messages[3]["role"], "user");
    assert_eq!(messages[3]["content"], "second user turn");

    let _ = mock.shutdown.send(());
    mock.server.join().expect("join");
}

async fn post_turn(app: &Router, body: Value) -> axum::http::Response<Body> {
    let _: PostTurnBody = serde_json::from_value(body.clone()).expect("body");
    app.clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .expect("request"),
        )
        .await
        .expect("response")
}
