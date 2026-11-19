//! Integration tests for `POST /api/turns/stop` (1:1 DM and Circle conversations).

use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode};
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use futures::StreamExt;
use http_body_util::BodyExt;
use krewos_events::{AgentState, RuntimeEvent};
use krewos_runtime::store::{MessageRole, SqliteStore, TurnStatus};
use krewos_runtime::{
    ByokCredentials, GROUP_USER_PRIORITY_INTERRUPTION_SYSTEM_HINT, RuntimeApiState,
    RuntimeEventBus, store_api_test_router,
};
use serde_json::{Value, json};
use tokio::sync::{Notify, oneshot};
use tower::ServiceExt;

const TEST_BYOK_SECRET: &str = "krewos-stop-test-byok-secret";
const TEST_LLM_MODEL: &str = "krewos-stop-test-model";

#[derive(Clone)]
enum MockStep {
    /// Stream one delta, notify `started`, then hold the HTTP body open until `hold` is notified.
    StreamPartialAndStall {
        partial_delta: String,
        started: Arc<Notify>,
        hold: Arc<Notify>,
    },
    /// Normal immediate SSE completion.
    Complete(String),
}

#[derive(Clone)]
struct SequencedLlmState {
    steps: Arc<Mutex<std::collections::VecDeque<MockStep>>>,
    seen_bodies: Arc<Mutex<Vec<Value>>>,
    call_count: Arc<AtomicUsize>,
}

struct SequencedLlmHandle {
    base_url: String,
    seen_bodies: Arc<Mutex<Vec<Value>>>,
    call_count: Arc<AtomicUsize>,
    shutdown: Option<oneshot::Sender<()>>,
    server: Option<std::thread::JoinHandle<()>>,
}

impl Drop for SequencedLlmHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.server.take() {
            let _ = handle.join();
        }
    }
}

fn sse_delta_chunk(delta: &str) -> String {
    let payload = json!({
        "choices": [{
            "index": 0,
            "delta": { "content": delta },
            "finish_reason": Value::Null
        }]
    });
    format!("data: {payload}\n\n")
}

fn sse_complete_body(text: &str) -> String {
    let mut out = sse_delta_chunk(text);
    let stop = json!({
        "choices": [{
            "index": 0,
            "delta": {},
            "finish_reason": "stop"
        }]
    });
    out.push_str(&format!("data: {stop}\n\ndata: [DONE]\n\n"));
    out
}

async fn mock_sequenced_chat_completions(
    State(state): State<SequencedLlmState>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    state.call_count.fetch_add(1, Ordering::SeqCst);
    state.seen_bodies.lock().expect("seen_bodies").push(body);
    let step = state
        .steps
        .lock()
        .expect("steps")
        .pop_front()
        .unwrap_or_else(|| MockStep::Complete("fallback reply".into()));

    match step {
        MockStep::Complete(reply) => (
            StatusCode::OK,
            [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
            Body::from(sse_complete_body(&reply)),
        )
            .into_response(),
        MockStep::StreamPartialAndStall {
            partial_delta,
            started,
            hold,
        } => {
            let first_chunk = sse_delta_chunk(&partial_delta);
            let stream = async_stream_body(first_chunk, started, hold);
            (
                StatusCode::OK,
                [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                stream,
            )
                .into_response()
        }
    }
}

fn async_stream_body(first_chunk: String, started: Arc<Notify>, hold: Arc<Notify>) -> Body {
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<axum::body::Bytes, std::io::Error>>(4);
    tokio::spawn(async move {
        let _ = tx.send(Ok(axum::body::Bytes::from(first_chunk))).await;
        started.notify_waiters();
        hold.notified().await;
        let _ = tx
            .send(Ok(axum::body::Bytes::from(sse_complete_body("never-seen"))))
            .await;
    });
    let stream = futures::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    Body::from_stream(stream)
}

fn spawn_sequenced_llm(steps: Vec<MockStep>) -> SequencedLlmHandle {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock llm");
    let addr = listener.local_addr().expect("local addr");
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let seen_bodies = Arc::new(Mutex::new(Vec::new()));
    let call_count = Arc::new(AtomicUsize::new(0));
    let state = SequencedLlmState {
        steps: Arc::new(Mutex::new(steps.into())),
        seen_bodies: Arc::clone(&seen_bodies),
        call_count: Arc::clone(&call_count),
    };
    let server = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("mock llm runtime");
        rt.block_on(async move {
            listener.set_nonblocking(true).expect("nonblocking");
            let tokio_listener = tokio::net::TcpListener::from_std(listener).expect("tokio");
            let app = Router::new()
                .route(
                    "/v1/chat/completions",
                    post(mock_sequenced_chat_completions),
                )
                .with_state(state);
            tokio::select! {
                res = axum::serve(tokio_listener, app) => {
                    res.expect("serve mock llm");
                }
                _ = shutdown_rx => {}
            }
        });
    });
    SequencedLlmHandle {
        base_url: format!("http://{addr}/v1"),
        seen_bodies,
        call_count,
        shutdown: Some(shutdown_tx),
        server: Some(server),
    }
}

fn build_test_state(base_url: &str) -> (tempfile::TempDir, RuntimeApiState, RuntimeEventBus) {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = SqliteStore::open(dir.path().join("stop_test.sqlite")).expect("open sqlite");
    store.migrate().expect("migrate");
    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok_openai_compat_and_sqlite_store(
        bus.clone(),
        ByokCredentials::new("llm", TEST_BYOK_SECRET),
        base_url,
        TEST_LLM_MODEL,
        store,
    );
    (dir, state, bus)
}

async fn post_json(app: &Router, uri: &str, payload: Value) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(uri)
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(payload.to_string()))
                .expect("request"),
        )
        .await
        .expect("oneshot");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dm_turn_stop_cancels_in_flight_stream_discards_draft_and_allows_immediate_next_turn() {
    let started = Arc::new(Notify::new());
    let hold = Arc::new(Notify::new());
    let llm = spawn_sequenced_llm(vec![
        MockStep::StreamPartialAndStall {
            partial_delta: "Partial draft that must be discarded...".into(),
            started: Arc::clone(&started),
            hold: Arc::clone(&hold),
        },
        MockStep::Complete("Second turn complete reply.".into()),
    ]);
    let (_dir, state, mut rx) = {
        let (dir, state, bus) = build_test_state(&llm.base_url);
        let rx = Box::pin(bus.subscribe());
        (dir, state, rx)
    };
    let app = store_api_test_router(state.clone());

    let (status, agent_json) = post_json(&app, "/api/agents", json!({ "name": "Nova" })).await;
    assert_eq!(status, StatusCode::OK);
    let agent_id = agent_json["id"].as_str().expect("agent id").to_string();

    // Launch first 1:1 turn in background (it will stream one delta and stall).
    let app_for_turn1 = app.clone();
    let agent_for_turn1 = agent_id.clone();
    let turn1_handle = tokio::spawn(async move {
        post_json(
            &app_for_turn1,
            "/api/turns",
            json!({
                "agent_id": agent_for_turn1,
                "message": "First question in 1:1"
            }),
        )
        .await
    });

    // Wait until the partial delta is published on the event bus.
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(ev) = rx.next().await {
            if matches!(ev, RuntimeEvent::MessageDelta(_)) {
                break;
            }
        }
    })
    .await
    .expect("partial delta must arrive before stop");

    // Stop the 1:1 turn via POST /api/turns/stop (note: `hold` is NEVER notified!).
    let (stop_status, stop_json) = tokio::time::timeout(
        Duration::from_secs(3),
        post_json(&app, "/api/turns/stop", json!({ "agent_id": agent_id })),
    )
    .await
    .expect("stop request must complete promptly without waiting for stalled upstream");
    assert_eq!(stop_status, StatusCode::OK);
    assert_eq!(stop_json["stopped"], Value::Bool(true));

    // The in-flight first turn HTTP call must also resolve cleanly with 200 OK.
    let (turn1_status, _turn1_json) = tokio::time::timeout(Duration::from_secs(3), turn1_handle)
        .await
        .expect("turn 1 task must finish after stop")
        .expect("turn 1 join");
    assert_eq!(turn1_status, StatusCode::OK);

    // Check SQLite: user message kept without failure status, NO partial assistant message stored.
    let (msgs, turn_row) = state
        .call_store({
            let agent_id = agent_id.clone();
            move |store| {
                let dm = store.agent_dm_thread(&agent_id)?.expect("dm thread");
                let msgs = store.list_messages_for_thread(&dm.id)?;
                let turn_row = store
                    .get_turn(&msgs[0].id)?
                    .expect("durable turn for user msg");
                Ok((msgs, turn_row))
            }
        })
        .await
        .expect("read store after stop");
    assert_eq!(msgs.len(), 1, "only the user message must remain");
    assert_eq!(msgs[0].role, MessageRole::User);
    assert_eq!(msgs[0].body, "First question in 1:1");
    assert_eq!(
        msgs[0].turn_status, None,
        "stopped user message must not have a failure status"
    );
    assert_eq!(turn_row.status, TurnStatus::Completed);
    assert_eq!(turn_row.assistant_message_id, None);

    // Chain immediately onto a second 1:1 turn: must succeed and include the interruption system hint.
    let (turn2_status, _turn2_json) = post_json(
        &app,
        "/api/turns",
        json!({
            "agent_id": agent_id,
            "message": "Second question right after stop"
        }),
    )
    .await;
    assert_eq!(turn2_status, StatusCode::OK);

    let after_turn2 = state
        .call_store({
            let agent_id = agent_id.clone();
            move |store| {
                let dm = store.agent_dm_thread(&agent_id)?.expect("dm thread");
                store.list_messages_for_thread(&dm.id)
            }
        })
        .await
        .expect("read store after turn 2");
    assert_eq!(after_turn2.len(), 3, "user1 + user2 + assistant2");
    assert_eq!(after_turn2[1].role, MessageRole::User);
    assert_eq!(after_turn2[1].body, "Second question right after stop");
    assert_eq!(after_turn2[2].role, MessageRole::Assistant);
    assert_eq!(after_turn2[2].body, "Second turn complete reply.");

    // Verify the second LLM call received GROUP_USER_PRIORITY_INTERRUPTION_SYSTEM_HINT at the tail.
    let seen = llm.seen_bodies.lock().expect("seen_bodies").clone();
    assert_eq!(seen.len(), 2);
    let second_messages = seen[1]["messages"].as_array().expect("messages array");
    let has_interruption_hint = second_messages.iter().any(|m| {
        m["content"]
            .as_str()
            .is_some_and(|c| c.contains(GROUP_USER_PRIORITY_INTERRUPTION_SYSTEM_HINT))
    });
    assert!(
        has_interruption_hint,
        "next 1:1 turn after stop must receive GROUP_USER_PRIORITY_INTERRUPTION_SYSTEM_HINT"
    );
    hold.notify_waiters();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn circle_turn_stop_preserves_completed_wakes_discards_active_draft_and_drains_queue() {
    let rook_started = Arc::new(Notify::new());
    let rook_hold = Arc::new(Notify::new());
    let llm = spawn_sequenced_llm(vec![
        // Wake 1 (Helios): completes normally.
        MockStep::Complete("Helios completed reply.".into()),
        // Wake 2 (Rook): streams partial text and stalls.
        MockStep::StreamPartialAndStall {
            partial_delta: "Rook partial draft...".into(),
            started: Arc::clone(&rook_started),
            hold: Arc::clone(&rook_hold),
        },
        // Fallback if a third wake ever ran (must NOT run!).
        MockStep::Complete("Should never run after stop.".into()),
    ]);
    let (_dir, state, mut rx) = {
        let (dir, state, bus) = build_test_state(&llm.base_url);
        let rx = Box::pin(bus.subscribe());
        (dir, state, rx)
    };
    let app = store_api_test_router(state.clone());

    let (_, helios) = post_json(&app, "/api/agents", json!({ "name": "Helios" })).await;
    let (_, rook) = post_json(&app, "/api/agents", json!({ "name": "Rook" })).await;
    let helios_id = helios["id"].as_str().expect("helios id").to_string();
    let rook_id = rook["id"].as_str().expect("rook id").to_string();

    let (circle_status, circle_json) = post_json(
        &app,
        "/api/threads",
        json!({ "kind": "group", "members": [helios_id, rook_id] }),
    )
    .await;
    assert_eq!(circle_status, StatusCode::CREATED);
    let thread_id = circle_json["id"].as_str().expect("thread id").to_string();

    // Post first circle turn (broadcast to Helios and Rook).
    let (t1_status, _) = post_json(
        &app,
        "/api/turns",
        json!({
            "thread_id": thread_id,
            "message": "@Helios @Rook status report please"
        }),
    )
    .await;
    assert_eq!(t1_status, StatusCode::ACCEPTED);

    // Wait until Rook starts streaming its partial draft.
    tokio::time::timeout(Duration::from_secs(5), rook_started.notified())
        .await
        .expect("Rook must start streaming");

    // Stop the circle conversation!
    let (stop_status, stop_json) = tokio::time::timeout(
        Duration::from_secs(3),
        post_json(&app, "/api/turns/stop", json!({ "thread_id": thread_id })),
    )
    .await
    .expect("circle stop must complete promptly");
    assert_eq!(stop_status, StatusCode::OK);
    assert_eq!(stop_json["stopped"], Value::Bool(true));

    // Wait for `turn.completed` event on the bus while tracking agent status transitions.
    let mut latest_state: std::collections::HashMap<String, AgentState> =
        std::collections::HashMap::new();
    tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(ev) = rx.next().await {
            match ev {
                RuntimeEvent::AgentStatus(status) => {
                    if let Some(id) = status.agent_id {
                        latest_state.insert(id, status.state);
                    }
                }
                RuntimeEvent::TurnCompleted(done) if done.thread_id == thread_id => {
                    break;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("turn.completed must be emitted when circle turn is stopped");

    // Verify only 2 LLM calls were made (Helios completed + Rook cancelled; no extra wake ran).
    assert_eq!(llm.call_count.load(Ordering::SeqCst), 2);

    // Check SQLite: user message + Helios reply kept; Rook partial draft discarded; turn completed.
    let (msgs, turn_row) = state
        .call_store({
            let thread_id = thread_id.clone();
            move |store| {
                let msgs = store.list_messages_for_thread(&thread_id)?;
                let turn_row = store
                    .get_turn(&msgs[0].id)?
                    .expect("durable turn for circle user msg");
                Ok((msgs, turn_row))
            }
        })
        .await
        .expect("read circle store after stop");

    assert_eq!(
        msgs.len(),
        2,
        "user message and Helios's completed reply must be kept, Rook's partial draft discarded: {msgs:?}"
    );
    assert_eq!(msgs[0].role, MessageRole::User);
    assert_eq!(msgs[0].turn_status, None);
    assert_eq!(msgs[1].role, MessageRole::Assistant);
    assert_eq!(msgs[1].agent_id.as_deref(), Some(helios_id.as_str()));
    assert_eq!(msgs[1].body, "Helios completed reply.");
    assert_eq!(turn_row.status, TurnStatus::Completed);

    assert_eq!(latest_state.get(&helios_id), Some(&AgentState::Idle));
    assert_eq!(latest_state.get(&rook_id), Some(&AgentState::Idle));
    rook_hold.notify_waiters();
}
