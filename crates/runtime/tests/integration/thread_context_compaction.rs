//! Thread compaction (summary + watermark), compile order, fail-soft.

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
use krewos_runtime::store::{SqliteStore, ThreadCompactionState, schema_sql};
use krewos_runtime::{
    ByokCredentials, OneTurnLlmBackend, PostTurnBody, RuntimeApiState, RuntimeEventBus,
    STUB_COMPACTION_SUMMARY_PREFIX, StubByokProvider, THREAD_COMPACTION_TAIL_MESSAGES,
    THREAD_HISTORY_MAX_MESSAGES, compile_turn_messages_with_compaction, plan_thread_compaction,
    store_api_test_router, summarize_for_compaction, thread_summary_system_content,
    thread_would_exceed_soft_caps, try_compact_thread_in_store,
};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tower::ServiceExt;

const TEST_BYOK_SECRET: &str = "krewos-slice2-byok-not-real";
const TEST_LLM_MODEL: &str = "krewos-slice2-model";

#[derive(Clone)]
struct MockLlmState {
    last_body: Arc<Mutex<Option<Value>>>,
    bodies: Arc<Mutex<Vec<Value>>>,
    request_count: Arc<AtomicUsize>,
}

async fn mock_chat_completions(
    State(state): State<MockLlmState>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    state.request_count.fetch_add(1, Ordering::SeqCst);
    state.bodies.lock().expect("lock").push(body.clone());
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
    bodies: Arc<Mutex<Vec<Value>>>,
    shutdown: oneshot::Sender<()>,
    server: JoinHandle<()>,
}

fn spawn_mock() -> MockHandle {
    let last_body = Arc::new(Mutex::new(None));
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let request_count = Arc::new(AtomicUsize::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let state = MockLlmState {
        last_body: Arc::clone(&last_body),
        bodies: Arc::clone(&bodies),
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
        bodies,
        shutdown,
        server,
    }
}

fn temp_db(label: &str) -> PathBuf {
    let dir = crate::test_temp_dir().join(format!("krewos-slice2-{label}-{}", std::process::id()));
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

fn insert_long_thread_history(store: &SqliteStore, thread_id: &str, pairs: usize) {
    for i in 0..pairs {
        let user_body = format!("user-turn-{i}");
        let assistant_body = format!("assistant-turn-{i}");
        store
            .append_turn_messages(thread_id, &user_body, &assistant_body)
            .expect("append");
    }
}

#[test]
fn compaction_writes_summary_and_watermark_without_deleting_messages() {
    let path = temp_db("compact-store");
    seed_agent(&path, "agent-compact");
    let store = SqliteStore::open(&path).expect("open");
    store.migrate().expect("migrate");
    let agent = store.create_agent("Compact").expect("agent");
    let thread = store.create_thread(&agent.id).expect("thread");
    insert_long_thread_history(&store, &thread.id, 20);
    let before_count = store.count_messages_for_thread(&thread.id).expect("count");
    assert!(before_count > THREAD_HISTORY_MAX_MESSAGES as u32);

    let history = store.list_messages_for_thread(&thread.id).expect("list");
    assert!(thread_would_exceed_soft_caps(
        None,
        None,
        &history,
        "next-user"
    ));

    let byok = ByokCredentials::new("llm", TEST_BYOK_SECRET);
    let llm = OneTurnLlmBackend::Stub(StubByokProvider::with_reply("turn-reply"));
    let store = std::sync::Mutex::new(store);
    try_compact_thread_in_store(&store, &thread.id, None, None, "next-user", &llm, &byok);
    let store = store.into_inner().expect("store");

    let compaction = store.get_thread_compaction(&thread.id).expect("compaction");
    assert!(
        compaction
            .summary
            .starts_with(STUB_COMPACTION_SUMMARY_PREFIX),
        "expected stub summary, got {:?}",
        compaction.summary
    );
    assert!(compaction.summary_through_id.is_some());
    assert_eq!(
        store.count_messages_for_thread(&thread.id).expect("count"),
        before_count,
        "raw messages must remain intact"
    );
}

#[test]
fn fail_soft_summarization_leaves_compaction_unchanged() {
    let path = temp_db("fail-soft");
    seed_agent(&path, "agent-fail");
    let store = SqliteStore::open(&path).expect("open");
    store.migrate().expect("migrate");
    let agent = store.create_agent("Fail").expect("agent");
    let thread = store.create_thread(&agent.id).expect("thread");
    insert_long_thread_history(&store, &thread.id, 20);

    let history = store.list_messages_for_thread(&thread.id).expect("list");
    let compaction = ThreadCompactionState::default();
    let plan = plan_thread_compaction(&history, &compaction).expect("plan");
    let byok = ByokCredentials::new("llm", TEST_BYOK_SECRET);
    let llm = OneTurnLlmBackend::OpenAiCompatible(krewos_runtime::OpenAiCompatProvider::new(
        krewos_runtime::OpenAiCompatConfig::new("http://127.0.0.1:1", "bad"),
    ));
    assert!(summarize_for_compaction(&llm, &byok, &plan).is_none());

    let after = store.get_thread_compaction(&thread.id).expect("compaction");
    assert!(after.summary.is_empty());
    assert!(after.summary_through_id.is_none());

    let compiled = compile_turn_messages_with_compaction(
        None,
        None,
        &history,
        "tail-user",
        None,
        None,
        None,
        None,
    );
    assert_eq!(compiled.last().unwrap().content, "tail-user");
    assert!(compiled.len() <= THREAD_HISTORY_MAX_MESSAGES);
}

#[tokio::test]
async fn turn_compile_includes_summary_system_and_tail_after_compaction() {
    let mock = spawn_mock();
    let path = temp_db("ingress-compact");
    let agent_id = "agent-slice2-wire";
    seed_agent(&path, agent_id);

    let store = SqliteStore::open(&path).expect("store");
    store.migrate().expect("migrate");
    let thread = store.create_thread(agent_id).expect("thread");
    insert_long_thread_history(&store, &thread.id, 20);

    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok_openai_compat_and_sqlite_store(
        bus,
        ByokCredentials::new("llm", TEST_BYOK_SECRET),
        &mock.base_url,
        TEST_LLM_MODEL,
        store,
    );
    let app = store_api_test_router(state);

    let response = post_turn(
        &app,
        json!({
            "agent_id": agent_id,
            "thread_id": thread.id,
            "message": "wire user",
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    let audit = SqliteStore::open(&path).expect("audit");
    let compaction = audit.get_thread_compaction(&thread.id).expect("compaction");
    assert!(!compaction.summary.trim().is_empty());

    let captured_bodies = mock.bodies.lock().expect("lock").clone();
    let turn_body = captured_bodies
        .iter()
        .find(|body| {
            wire_messages(body)
                .last()
                .and_then(|m| m["content"].as_str())
                == Some("wire user")
        })
        .expect("turn completion wire body");
    let turn_wire = wire_messages(turn_body);
    assert!(
        turn_wire.iter().any(|m| m["role"] == "system"),
        "compiled wire must include summary system message"
    );
    let expected_summary_wire = thread_summary_system_content(&compaction.summary);
    let summary_system = turn_wire
        .iter()
        .filter(|m| m["role"] == "system")
        .filter_map(|m| m["content"].as_str())
        .flat_map(|c| c.split("\n\n"))
        .find(|section| *section == expected_summary_wire.as_str());
    assert!(
        summary_system.is_some(),
        "summary system missing in turn wire {turn_wire:?}"
    );
    assert!(
        turn_wire.len() <= THREAD_COMPACTION_TAIL_MESSAGES + 5,
        "expected trimmed tail + summary + identity/framing, got {} messages",
        turn_wire.len()
    );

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
