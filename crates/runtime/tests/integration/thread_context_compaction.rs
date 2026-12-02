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
use futures::StreamExt;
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
        krewos_runtime::OpenAiCompatConfig::new("http://127.0.0.1:1", "bad").with_max_retries(0),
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

#[derive(Clone)]
struct GatedMockLlmState {
    request_count: Arc<AtomicUsize>,
    summary_started: Arc<tokio::sync::Notify>,
    summary_release: Arc<tokio::sync::Notify>,
    summary_released: Arc<std::sync::atomic::AtomicBool>,
}

async fn gated_mock_chat_completions(
    State(state): State<GatedMockLlmState>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    state.request_count.fetch_add(1, Ordering::SeqCst);
    let is_summary = wire_messages(&body).iter().any(|m| {
        m["role"] == "system"
            && m["content"]
                .as_str()
                .is_some_and(|c| c.contains("compress chat transcripts"))
    });
    if is_summary {
        state.summary_started.notify_waiters();
        while !state.summary_released.load(Ordering::SeqCst) {
            let notified = state.summary_release.notified();
            if state.summary_released.load(Ordering::SeqCst) {
                break;
            }
            notified.await;
        }
    }
    let reply = if is_summary {
        "detached-summary"
    } else {
        "fast-dm-reply"
    };
    let sse_body = format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({ "choices": [{ "delta": { "content": reply } }] })
    );
    (
        StatusCode::OK,
        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
        sse_body,
    )
        .into_response()
}

#[tokio::test]
async fn dm_post_turn_compaction_does_not_block_http_response_and_skips_next_turn() {
    let request_count = Arc::new(AtomicUsize::new(0));
    let summary_started = Arc::new(tokio::sync::Notify::new());
    let summary_release = Arc::new(tokio::sync::Notify::new());
    let summary_released = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let mock_state = GatedMockLlmState {
        request_count: Arc::clone(&request_count),
        summary_started: Arc::clone(&summary_started),
        summary_release: Arc::clone(&summary_release),
        summary_released: Arc::clone(&summary_released),
    };
    let mock_app = Router::new()
        .route("/v1/chat/completions", post(gated_mock_chat_completions))
        .with_state(mock_state);
    let (shutdown, shutdown_rx) = oneshot::channel();
    let server = std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().expect("rt");
        rt.block_on(async {
            let server = axum::serve(
                tokio::net::TcpListener::from_std(listener).expect("listener"),
                mock_app,
            );
            let _ = server
                .with_graceful_shutdown(async {
                    let _ = shutdown_rx.await;
                })
                .await;
        });
    });
    sleep(Duration::from_millis(50));

    let path = temp_db("dm-post-turn-nonblocking");
    let agent_id = "agent-post-turn-nb";
    seed_agent(&path, agent_id);
    let store = SqliteStore::open(&path).expect("store");
    store.migrate().expect("migrate");
    let thread = store.create_thread(agent_id).expect("thread");
    // 31 rows: pre-turn (31 + 1 = 32) stays under cap; post-turn (31 + 2 = 33) triggers compaction.
    insert_long_thread_history(&store, &thread.id, 15);
    store
        .append_message(
            &thread.id,
            krewos_runtime::store::MessageRole::Assistant,
            "row-31",
        )
        .expect("row 31");

    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok_openai_compat_and_sqlite_store(
        bus,
        ByokCredentials::new("llm", TEST_BYOK_SECRET),
        format!("http://127.0.0.1:{port}/v1"),
        TEST_LLM_MODEL,
        store,
    );
    let app = store_api_test_router(state.clone());

    let turn_result = tokio::time::timeout(
        Duration::from_secs(2),
        post_turn(
            &app,
            json!({
                "agent_id": agent_id,
                "thread_id": thread.id,
                "message": "hello fast reply",
            }),
        ),
    )
    .await;

    let response = match turn_result {
        Ok(resp) => resp,
        Err(_) => {
            summary_released.store(true, Ordering::SeqCst);
            summary_release.notify_waiters();
            let _ = shutdown.send(());
            let _ = server.join();
            panic!(
                "POST /api/turns blocked waiting for post-turn compaction LLM call instead of returning immediately"
            );
        }
    };
    assert_eq!(response.status(), StatusCode::OK);

    // Wait for the detached background compaction to hit the mock LLM, then release it.
    let _ = tokio::time::timeout(Duration::from_secs(3), summary_started.notified()).await;
    summary_released.store(true, Ordering::SeqCst);
    summary_release.notify_waiters();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let tid = thread.id.clone();
        let summary = state
            .call_store(move |s| Ok(s.get_thread_compaction(&tid)?.summary))
            .await
            .expect("read compaction");
        if summary == "detached-summary" {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "detached post-turn compaction did not persist summary in time; got {summary:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Second turn on the now-compacted thread (18 msgs after watermark < 32):
    // must issue ONLY 1 LLM request (the reply itself), NOT another compaction summary!
    let count_before = request_count.load(Ordering::SeqCst);
    let second = post_turn(
        &app,
        json!({
            "agent_id": agent_id,
            "thread_id": thread.id,
            "message": "second follow-up",
        }),
    )
    .await;
    assert_eq!(second.status(), StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(150)).await;
    let count_after = request_count.load(Ordering::SeqCst);
    assert_eq!(
        count_after - count_before,
        1,
        "already-compacted thread below active-window cap must not trigger another compaction LLM call"
    );

    let _ = shutdown.send(());
    server.join().expect("join");
}

#[derive(Clone)]
struct RecordingMockState {
    turn_bodies: Arc<Mutex<Vec<Value>>>,
    summary_bodies: Arc<Mutex<Vec<Value>>>,
    summary_seq: Arc<AtomicUsize>,
    turn_seq: Arc<AtomicUsize>,
}

async fn recording_mock_chat_completions(
    State(state): State<RecordingMockState>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let is_summary = wire_messages(&body).iter().any(|m| {
        m["role"] == "system"
            && m["content"]
                .as_str()
                .is_some_and(|c| c.contains("compress chat transcripts"))
    });
    let reply = if is_summary {
        let n = state.summary_seq.fetch_add(1, Ordering::SeqCst) + 1;
        state.summary_bodies.lock().expect("lock").push(body);
        format!("summary-cycle-{n}")
    } else {
        let n = state.turn_seq.fetch_add(1, Ordering::SeqCst) + 1;
        state.turn_bodies.lock().expect("lock").push(body);
        format!("reply-turn-{n}")
    };
    let sse_body = format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({ "choices": [{ "delta": { "content": reply } }] })
    );
    (
        StatusCode::OK,
        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
        sse_body,
    )
        .into_response()
}

fn spawn_recording_mock() -> (
    String,
    RecordingMockState,
    oneshot::Sender<()>,
    JoinHandle<()>,
) {
    let state = RecordingMockState {
        turn_bodies: Arc::new(Mutex::new(Vec::new())),
        summary_bodies: Arc::new(Mutex::new(Vec::new())),
        summary_seq: Arc::new(AtomicUsize::new(0)),
        turn_seq: Arc::new(AtomicUsize::new(0)),
    };
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(recording_mock_chat_completions),
        )
        .with_state(state.clone());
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
    (
        format!("http://127.0.0.1:{port}/v1"),
        state,
        shutdown,
        server,
    )
}

#[tokio::test]
async fn multi_cycle_dm_compaction_preserves_continuity_skips_quiet_turns_and_advances_watermark() {
    let (base_url, mock, shutdown, server) = spawn_recording_mock();
    let path = temp_db("multi-cycle-dm");
    let agent_id = "agent-multi-cycle";
    seed_agent(&path, agent_id);
    let store = SqliteStore::open(&path).expect("store");
    store.migrate().expect("migrate");
    let thread = store.create_thread(agent_id).expect("thread");
    // Seed 31 rows so Turn 1 crosses 32 on post-turn compaction (Cycle 1).
    insert_long_thread_history(&store, &thread.id, 15);
    store
        .append_message(
            &thread.id,
            krewos_runtime::store::MessageRole::Assistant,
            "seed-row-31",
        )
        .expect("row 31");

    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok_openai_compat_and_sqlite_store(
        bus,
        ByokCredentials::new("llm", TEST_BYOK_SECRET),
        base_url,
        TEST_LLM_MODEL,
        store,
    );
    let app = store_api_test_router(state.clone());

    // Turn 1: pushes thread to 33 rows -> triggers Cycle 1 detached compaction.
    let resp1 = post_turn(
        &app,
        json!({ "agent_id": agent_id, "thread_id": thread.id, "message": "cycle1-trigger" }),
    )
    .await;
    assert_eq!(resp1.status(), StatusCode::OK);

    // Wait for Cycle 1 detached compaction to commit.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let comp1 = loop {
        let tid = thread.id.clone();
        let c = state
            .call_store(move |s| s.get_thread_compaction(&tid))
            .await
            .expect("compaction");
        if c.summary == "summary-cycle-1" {
            break c;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "Cycle 1 summary missing: {c:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let wm1 = comp1.summary_through_id.clone().expect("wm1");
    assert_eq!(mock.summary_seq.load(Ordering::SeqCst), 1);

    // Next 7 exchanges (+14 messages -> active window 16 + 14 = 30 <= 32):
    // ZERO additional compaction LLM calls, and every turn sees summary-cycle-1!
    for i in 0..7 {
        let msg = format!("quiet-turn-{i}");
        let resp = post_turn(
            &app,
            json!({ "agent_id": agent_id, "thread_id": thread.id, "message": msg }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
    }
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        mock.summary_seq.load(Ordering::SeqCst),
        1,
        "quiet turns within the 32-message active window must trigger ZERO compaction calls"
    );
    let last_quiet_turn = mock
        .turn_bodies
        .lock()
        .expect("lock")
        .last()
        .cloned()
        .expect("body");
    let last_quiet_wire = wire_messages(&last_quiet_turn);
    let expected_s1 = thread_summary_system_content("summary-cycle-1");
    assert!(
        last_quiet_wire.iter().any(|m| {
            m["role"] == "system"
                && m["content"]
                    .as_str()
                    .is_some_and(|c| c.contains(&expected_s1))
        }),
        "quiet turns must carry summary-cycle-1 in compiled system prompt"
    );
    assert!(
        last_quiet_wire
            .iter()
            .any(|m| m["content"].as_str() == Some("quiet-turn-0")),
        "quiet turns must still include the earliest uncompacted message after wm1"
    );

    // Turn 9 (+2 rows -> active window reaches 32 + current = 33 > 32): triggers Cycle 2!
    let resp_c2 = post_turn(
        &app,
        json!({ "agent_id": agent_id, "thread_id": thread.id, "message": "cycle2-trigger" }),
    )
    .await;
    assert_eq!(resp_c2.status(), StatusCode::OK);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let comp2 = loop {
        let tid = thread.id.clone();
        let c = state
            .call_store(move |s| s.get_thread_compaction(&tid))
            .await
            .expect("compaction");
        if c.summary == "summary-cycle-2" {
            break c;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "Cycle 2 summary missing: {c:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let wm2 = comp2.summary_through_id.clone().expect("wm2");
    assert_ne!(wm2, wm1, "Cycle 2 must advance watermark strictly forward");
    assert_eq!(
        mock.summary_seq.load(Ordering::SeqCst),
        2,
        "Cycle 2 must fire exactly once"
    );

    // Inspect Cycle 2's summary prompt: must include Prior summary (summary-cycle-1),
    // must NOT re-summarize early Cycle 1 messages (user-turn-0), and MUST include messages
    // from the Cycle 1 tail (seed-row-31 / cycle1-trigger).
    let summary2_body = mock.summary_bodies.lock().expect("lock")[1].clone();
    let summary2_prompt = wire_messages(&summary2_body)
        .last()
        .and_then(|m| m["content"].as_str())
        .unwrap_or("")
        .to_string();
    assert!(
        summary2_prompt.contains("Prior summary:\nsummary-cycle-1"),
        "Cycle 2 must fold prior summary: {summary2_prompt}"
    );
    assert!(
        !summary2_prompt.contains("user-turn-0"),
        "Cycle 2 must not re-summarize messages already behind wm1: {summary2_prompt}"
    );
    assert!(
        summary2_prompt.contains("seed-row-31") && summary2_prompt.contains("cycle1-trigger"),
        "Cycle 2 must summarize the aged tail without dropping any messages: {summary2_prompt}"
    );

    // Raw messages in SQLite must never be deleted (31 seed + 9 turns * 2 = 49).
    let tid = thread.id.clone();
    let total_rows = state
        .call_store(move |s| s.count_messages_for_thread(&tid))
        .await
        .expect("count");
    assert_eq!(total_rows, 49, "compaction must never delete raw messages");

    // Next turn after Cycle 2 receives summary-cycle-2 and does NOT re-compact!
    let resp_after = post_turn(
        &app,
        json!({ "agent_id": agent_id, "thread_id": thread.id, "message": "post-cycle2" }),
    )
    .await;
    assert_eq!(resp_after.status(), StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(mock.summary_seq.load(Ordering::SeqCst), 2);
    let post_c2_wire = wire_messages(
        &mock
            .turn_bodies
            .lock()
            .expect("lock")
            .last()
            .cloned()
            .expect("last body"),
    );
    let expected_s2 = thread_summary_system_content("summary-cycle-2");
    assert!(
        post_c2_wire.iter().any(|m| {
            m["role"] == "system"
                && m["content"]
                    .as_str()
                    .is_some_and(|c| c.contains(&expected_s2))
        }),
        "turn after Cycle 2 must carry summary-cycle-2"
    );

    let _ = shutdown.send(());
    server.join().expect("join");
}

#[derive(Clone)]
struct FirstSummaryGatedState {
    summary_calls: Arc<AtomicUsize>,
    first_summary_started: Arc<tokio::sync::Notify>,
    first_summary_release: Arc<tokio::sync::Notify>,
    first_summary_released: Arc<std::sync::atomic::AtomicBool>,
    summary_prompts: Arc<Mutex<Vec<String>>>,
}

async fn first_summary_gated_handler(
    State(state): State<FirstSummaryGatedState>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let is_summary = wire_messages(&body).iter().any(|m| {
        m["role"] == "system"
            && m["content"]
                .as_str()
                .is_some_and(|c| c.contains("compress chat transcripts"))
    });
    let reply = if is_summary {
        let idx = state.summary_calls.fetch_add(1, Ordering::SeqCst);
        let prompt = wire_messages(&body)
            .last()
            .and_then(|m| m["content"].as_str())
            .unwrap_or("")
            .to_string();
        state.summary_prompts.lock().expect("lock").push(prompt);
        if idx == 0 {
            state.first_summary_started.notify_waiters();
            while !state.first_summary_released.load(Ordering::SeqCst) {
                let notified = state.first_summary_release.notified();
                if state.first_summary_released.load(Ordering::SeqCst) {
                    break;
                }
                notified.await;
            }
            "stale-detached-summary-1"
        } else {
            "fresh-preturn-summary-2"
        }
    } else {
        "fast-turn-reply"
    };
    let sse_body = format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({ "choices": [{ "delta": { "content": reply } }] })
    );
    (
        StatusCode::OK,
        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
        sse_body,
    )
        .into_response()
}

fn spawn_first_summary_gated_mock() -> (
    String,
    FirstSummaryGatedState,
    oneshot::Sender<()>,
    JoinHandle<()>,
) {
    let state = FirstSummaryGatedState {
        summary_calls: Arc::new(AtomicUsize::new(0)),
        first_summary_started: Arc::new(tokio::sync::Notify::new()),
        first_summary_release: Arc::new(tokio::sync::Notify::new()),
        first_summary_released: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        summary_prompts: Arc::new(Mutex::new(Vec::new())),
    };
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let app = Router::new()
        .route("/v1/chat/completions", post(first_summary_gated_handler))
        .with_state(state.clone());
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
    (
        format!("http://127.0.0.1:{port}/v1"),
        state,
        shutdown,
        server,
    )
}

#[tokio::test]
async fn rapid_follow_up_dm_turn_during_slow_detached_compaction_never_overwrites_newer_summary() {
    let (base_url, mock, shutdown, server) = spawn_first_summary_gated_mock();
    let path = temp_db("rapid-followup-cas");
    let agent_id = "agent-rapid-cas";
    seed_agent(&path, agent_id);
    let store = SqliteStore::open(&path).expect("store");
    store.migrate().expect("migrate");
    let thread = store.create_thread(agent_id).expect("thread");
    insert_long_thread_history(&store, &thread.id, 15);
    store
        .append_message(
            &thread.id,
            krewos_runtime::store::MessageRole::Assistant,
            "row-31",
        )
        .expect("row 31");

    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok_openai_compat_and_sqlite_store(
        bus,
        ByokCredentials::new("llm", TEST_BYOK_SECRET),
        base_url,
        TEST_LLM_MODEL,
        store,
    );
    let app = store_api_test_router(state.clone());

    // Turn 1 returns immediately while its detached compaction (summary #0) blocks on the gate.
    let r1 = post_turn(
        &app,
        json!({ "agent_id": agent_id, "thread_id": thread.id, "message": "turn-1" }),
    )
    .await;
    assert_eq!(r1.status(), StatusCode::OK);
    tokio::time::timeout(
        Duration::from_secs(3),
        mock.first_summary_started.notified(),
    )
    .await
    .expect("detached summary #0 must start");

    // Immediately fire Turn 2 while summary #0 is STILL blocked!
    // Turn 2 runs synchronous pre-turn compaction (summary #1) and commits "fresh-preturn-summary-2".
    let r2 = tokio::time::timeout(
        Duration::from_secs(3),
        post_turn(
            &app,
            json!({ "agent_id": agent_id, "thread_id": thread.id, "message": "turn-2" }),
        ),
    )
    .await
    .expect("Turn 2 must not be blocked by Turn 1 detached compaction");
    assert_eq!(r2.status(), StatusCode::OK);

    let tid = thread.id.clone();
    let after_turn2 = state
        .call_store(move |s| s.get_thread_compaction(&tid))
        .await
        .expect("compaction");
    assert_eq!(after_turn2.summary, "fresh-preturn-summary-2");
    let wm_after_turn2 = after_turn2.summary_through_id.clone().expect("wm2");

    // Now release Turn 1's stale blocked detached summary -> CAS + monotonic guard must reject it!
    mock.first_summary_released.store(true, Ordering::SeqCst);
    mock.first_summary_release.notify_waiters();
    tokio::time::sleep(Duration::from_millis(150)).await;

    let tid = thread.id.clone();
    let final_comp = state
        .call_store(move |s| s.get_thread_compaction(&tid))
        .await
        .expect("final compaction");
    assert_eq!(
        final_comp.summary, "fresh-preturn-summary-2",
        "stale detached summary must never overwrite newer pre-turn summary"
    );
    assert_eq!(
        final_comp.summary_through_id.as_deref(),
        Some(wm_after_turn2.as_str()),
        "watermark must never regress"
    );

    let _ = shutdown.send(());
    server.join().expect("join");
}

#[tokio::test]
async fn circle_detached_post_turn_compaction_does_not_block_queued_turn_and_keeps_causal_boundary()
{
    let (base_url, mock, shutdown, server) = spawn_first_summary_gated_mock();
    let path = temp_db("circle-detached-causal");
    let store = SqliteStore::open(&path).expect("store");
    store.migrate().expect("migrate");
    let helios = store.create_agent("Helios").expect("helios");
    let nova = store.create_agent("Nova").expect("nova");
    let (group, _) = store
        .create_group_thread(&[helios.id.clone(), nova.id.clone()])
        .expect("group");
    // Seed 31 rows so Turn A triggers post-turn compaction after replying.
    insert_long_thread_history(&store, &group.id, 15);
    store
        .append_message(
            &group.id,
            krewos_runtime::store::MessageRole::Assistant,
            "circle-row-31",
        )
        .expect("row 31");

    let bus = RuntimeEventBus::new();
    let mut rx = Box::pin(bus.subscribe());
    let state = RuntimeApiState::with_server_byok_openai_compat_and_sqlite_store(
        bus,
        ByokCredentials::new("llm", TEST_BYOK_SECRET),
        base_url,
        TEST_LLM_MODEL,
        store,
    );
    let app = store_api_test_router(state.clone());

    // Post Turn A addressed to @Helios so it completes in 1 wake and spawns detached compaction.
    let resp_a = post_turn(
        &app,
        json!({ "thread_id": group.id, "message": "@Helios circle-turn-A" }),
    )
    .await;
    assert_eq!(resp_a.status(), StatusCode::ACCEPTED);
    let body_a: Value = serde_json::from_slice(
        &axum::body::to_bytes(resp_a.into_body(), usize::MAX)
            .await
            .expect("bytes"),
    )
    .expect("json");
    let turn_a_id = body_a["accepted"]["turn_id"]
        .as_str()
        .expect("turn_a_id")
        .to_string();

    // Wait for Turn A's detached compaction to hit the mock LLM gate (and Turn A to finish).
    tokio::time::timeout(
        Duration::from_secs(5),
        mock.first_summary_started.notified(),
    )
    .await
    .expect("Turn A detached post-turn compaction must start");

    // While Turn A's detached compaction is STILL BLOCKED, post Turn B!
    let resp_b = post_turn(
        &app,
        json!({ "thread_id": group.id, "message": "@Helios circle-turn-B-secret-marker" }),
    )
    .await;
    assert_eq!(resp_b.status(), StatusCode::ACCEPTED);
    let body_b: Value = serde_json::from_slice(
        &axum::body::to_bytes(resp_b.into_body(), usize::MAX)
            .await
            .expect("bytes"),
    )
    .expect("json");
    let turn_b_id = body_b["accepted"]["turn_id"]
        .as_str()
        .expect("turn_b_id")
        .to_string();

    // Turn B MUST complete even while Turn A's detached compaction is still blocked!
    let mut saw_turn_a = false;
    let mut saw_turn_b = false;
    let wait_b = tokio::time::timeout(Duration::from_secs(5), async {
        while !saw_turn_b {
            if let Some(krewos_events::RuntimeEvent::TurnCompleted(done)) = rx.next().await {
                if done.turn_id == turn_a_id {
                    saw_turn_a = true;
                }
                if done.turn_id == turn_b_id {
                    saw_turn_b = true;
                }
            }
        }
    })
    .await;
    if wait_b.is_err() {
        mock.first_summary_released.store(true, Ordering::SeqCst);
        mock.first_summary_release.notify_waiters();
        let _ = shutdown.send(());
        let _ = server.join();
        panic!(
            "Turn B blocked behind Turn A's detached compaction (saw_turn_a={saw_turn_a}, saw_turn_b={saw_turn_b})"
        );
    }

    // Release Turn A's detached compaction and verify causal boundary: Turn B's message was NEVER
    // summarized by Turn A's compaction!
    mock.first_summary_released.store(true, Ordering::SeqCst);
    mock.first_summary_release.notify_waiters();
    tokio::time::sleep(Duration::from_millis(150)).await;

    let first_summary_prompt = mock.summary_prompts.lock().expect("lock")[0].clone();
    assert!(
        !first_summary_prompt.contains("circle-turn-B-secret-marker"),
        "Turn A's compaction must never include later queued Turn B: {first_summary_prompt}"
    );
    assert!(
        !first_summary_prompt.contains("circle-turn-A"),
        "Turn A's causal compaction must not summarize Turn A's own user input: {first_summary_prompt}"
    );

    let _ = shutdown.send(());
    server.join().expect("join");
}

#[tokio::test]
async fn graceful_shutdown_aborts_stuck_detached_post_turn_compaction_without_hanging() {
    let (base_url, mock, shutdown, server) = spawn_first_summary_gated_mock();
    let path = temp_db("shutdown-abort-detached-compaction");
    let agent_id = "agent-shutdown-abort";
    seed_agent(&path, agent_id);
    let store = SqliteStore::open(&path).expect("store");
    store.migrate().expect("migrate");
    let thread = store.create_thread(agent_id).expect("thread");
    insert_long_thread_history(&store, &thread.id, 15);
    store
        .append_message(
            &thread.id,
            krewos_runtime::store::MessageRole::Assistant,
            "row-31",
        )
        .expect("row 31");

    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok_openai_compat_and_sqlite_store(
        bus,
        ByokCredentials::new("llm", TEST_BYOK_SECRET),
        base_url,
        TEST_LLM_MODEL,
        store,
    );
    let app = store_api_test_router(state.clone());

    let resp = post_turn(
        &app,
        json!({ "agent_id": agent_id, "thread_id": thread.id, "message": "shutdown-abort-turn" }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    tokio::time::timeout(
        Duration::from_secs(3),
        mock.first_summary_started.notified(),
    )
    .await
    .expect("detached compaction must start");
    assert!(
        state.lifecycle().in_flight_count() >= 1,
        "detached compaction must be tracked by RuntimeLifecycle"
    );

    // Trigger graceful shutdown with a short drain timeout while summary LLM remains stuck.
    let report = tokio::time::timeout(
        Duration::from_secs(3),
        state.shutdown_with_timeout(Duration::from_millis(150)),
    )
    .await
    .expect("shutdown_with_timeout must abort stuck detached compaction instead of hanging");
    assert!(!report.drained_in_time);
    assert!(report.aborted_in_flight_tasks >= 1);

    // Release mock so its HTTP server thread joins cleanly, then verify SQLite is uncorrupted.
    mock.first_summary_released.store(true, Ordering::SeqCst);
    mock.first_summary_release.notify_waiters();
    let _ = shutdown.send(());
    server.join().expect("join");

    let audit = SqliteStore::open(&path).expect("reopen sqlite");
    let comp = audit
        .get_thread_compaction(&thread.id)
        .expect("read compaction");
    assert!(
        comp.summary.is_empty(),
        "aborted detached compaction must not leave partial/corrupted summary: {comp:?}"
    );
}

#[tokio::test]
async fn graceful_shutdown_drains_detached_post_turn_compaction_when_within_timeout() {
    let (base_url, mock, shutdown, server) = spawn_first_summary_gated_mock();
    let path = temp_db("shutdown-drain-detached-compaction");
    let agent_id = "agent-shutdown-drain";
    seed_agent(&path, agent_id);
    let store = SqliteStore::open(&path).expect("store");
    store.migrate().expect("migrate");
    let thread = store.create_thread(agent_id).expect("thread");
    insert_long_thread_history(&store, &thread.id, 15);
    store
        .append_message(
            &thread.id,
            krewos_runtime::store::MessageRole::Assistant,
            "row-31",
        )
        .expect("row 31");

    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok_openai_compat_and_sqlite_store(
        bus,
        ByokCredentials::new("llm", TEST_BYOK_SECRET),
        base_url,
        TEST_LLM_MODEL,
        store,
    );
    let app = store_api_test_router(state.clone());

    let resp = post_turn(
        &app,
        json!({ "agent_id": agent_id, "thread_id": thread.id, "message": "shutdown-drain-turn" }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    tokio::time::timeout(
        Duration::from_secs(3),
        mock.first_summary_started.notified(),
    )
    .await
    .expect("detached compaction must start");

    // Release the summary 80ms into graceful shutdown so it drains cleanly within timeout.
    let rel_flag = Arc::clone(&mock.first_summary_released);
    let rel_notify = Arc::clone(&mock.first_summary_release);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(80)).await;
        rel_flag.store(true, Ordering::SeqCst);
        rel_notify.notify_waiters();
    });

    let report = state.shutdown_with_timeout(Duration::from_secs(3)).await;
    assert!(
        report.drained_in_time,
        "detached compaction should drain cleanly"
    );
    assert_eq!(report.aborted_in_flight_tasks, 0);

    let _ = shutdown.send(());
    server.join().expect("join");

    let audit = SqliteStore::open(&path).expect("reopen sqlite");
    let comp = audit
        .get_thread_compaction(&thread.id)
        .expect("read compaction");
    assert_eq!(
        comp.summary, "stale-detached-summary-1",
        "drained detached compaction must durably persist its summary before shutdown completes"
    );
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
