//! Per-thread FIFO: two rapid group POSTs run serially after flush.

use axum::http::StatusCode;
use axum::{body::Body, http::Request};
use krewos_runtime::store::{MessageRole, SqliteStore};
use krewos_runtime::{
    RuntimeApiState, RuntimeEventBus, agent_loop::ByokCredentials, store_api_test_router,
};
use serde_json::json;
use std::path::PathBuf;
use tower::ServiceExt;

async fn enqueue(app: &axum::Router, body: serde_json::Value) -> StatusCode {
    app.clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .expect("request"),
        )
        .await
        .expect("response")
        .status()
}

fn temp_db_path(label: &str) -> PathBuf {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-thread-turn-queue-{label}-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir.join("store.sqlite")
}

fn open_migrated_store(label: &str) -> SqliteStore {
    let path = temp_db_path(label);
    let store = SqliteStore::open(&path).expect("open sqlite");
    store.migrate().expect("migrate");
    store
}

#[tokio::test]
async fn two_group_turns_on_same_thread_enqueue_then_run_in_order() {
    let store = open_migrated_store("fifo-two");
    let a = store.create_agent("Alpha").expect("a");
    let b = store.create_agent("Beta").expect("b");
    let (thread, _) = store
        .create_group_thread(&[a.id.clone(), b.id.clone()])
        .expect("group");
    let path = store.path().to_path_buf();
    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        bus,
        ByokCredentials::new(
            "openrouter",
            "krewos-red-byok-secret-not-real-openrouter-key",
        ),
        store,
    )
    .with_ingress_stub_sequential_replies(vec![
        "first".into(),
        String::new(),
        String::new(),
        String::new(),
        "second".into(),
        String::new(),
        String::new(),
    ]);
    let app = store_api_test_router(state.clone());

    let s1 = enqueue(&app, json!({ "message": "one", "thread_id": thread.id })).await;
    assert_eq!(s1, StatusCode::ACCEPTED);

    let s2 = enqueue(&app, json!({ "message": "two", "thread_id": thread.id })).await;
    assert_eq!(s2, StatusCode::ACCEPTED);
    state.flush_group_turn_queues().await;

    let audit = SqliteStore::open(&path).expect("audit");
    let users = audit
        .list_messages_for_thread(&thread.id)
        .expect("messages")
        .into_iter()
        .filter(|m| m.role == MessageRole::User)
        .map(|m| m.body)
        .collect::<Vec<_>>();
    assert_eq!(users, vec!["one".to_string(), "two".to_string()]);
}

#[tokio::test]
async fn a_long_queue_does_not_move_compaction_ahead_of_the_running_turn() {
    let dir = tempfile::tempdir().expect("fixture");
    let store = SqliteStore::open(dir.path().join("test.sqlite")).expect("store");
    store.migrate().expect("migrate");
    let a = store.create_agent("Alpha").expect("agent");
    let b = store.create_agent("Beta").expect("agent");
    let (thread, _) = store.create_group_thread(&[a.id, b.id]).expect("group");
    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("fixture", "fixture-not-a-key"),
        store,
    )
    .with_ingress_stub_sequential_replies(vec![String::new(); 40])
    .with_ingress_stub_prompt_capture();
    let app = store_api_test_router(state.clone());
    for i in 0..40 {
        assert_eq!(
            enqueue(
                &app,
                json!({"thread_id": thread.id, "message": format!("@Alpha queued_{i:03}")})
            )
            .await,
            StatusCode::ACCEPTED
        );
    }
    state.flush_group_turn_queues().await;
    let prompts = state
        .ingress_stub_sequential_provider()
        .expect("provider")
        .captured_prompts();
    assert_eq!(prompts.len(), 40);
    for (index, prompt) in prompts.iter().enumerate() {
        for message in prompt {
            for future in index + 1..40 {
                assert!(
                    !message.content.contains(&format!("queued_{future:03}")),
                    "turn {index} saw future turn {future}"
                );
            }
            if let Some((_, size)) = message.content.split_once("krewos-stub-thread-summary:") {
                assert!(
                    size.trim().parse::<usize>().expect("summary count") <= index,
                    "turn {index} received a summary with future inputs: {}",
                    message.content
                );
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_group_admission_keeps_execution_in_persisted_user_order() {
    for _ in 0..6 {
        let dir = tempfile::tempdir().expect("fixture");
        let store = SqliteStore::open(dir.path().join("test.sqlite")).expect("store");
        store.migrate().expect("migrate");
        let a = store.create_agent("Alpha").expect("agent");
        let b = store.create_agent("Beta").expect("agent");
        let (thread, _) = store.create_group_thread(&[a.id, b.id]).expect("group");
        let state = RuntimeApiState::with_server_byok_and_sqlite_store(
            RuntimeEventBus::new(),
            ByokCredentials::new("fixture", "fixture-not-a-key"),
            store,
        )
        .with_ingress_stub_sequential_replies(vec![String::new(); 40])
        .with_ingress_stub_prompt_capture();
        let app = store_api_test_router(state.clone());
        let statuses = futures::future::join_all((0..40).map(|i| {
            let app = app.clone();
            let thread_id = thread.id.clone();
            tokio::spawn(async move { enqueue(&app, json!({ "thread_id": thread_id, "message": format!("@Alpha concurrent_{i:03}") })).await })
        })).await;
        for status in statuses {
            assert_eq!(status.expect("request task"), StatusCode::ACCEPTED);
        }
        state.flush_group_turn_queues().await;
        let messages = state
            .sqlite_store()
            .expect("store")
            .lock()
            .expect("lock")
            .list_messages_for_thread(&thread.id)
            .expect("messages");
        let users: Vec<_> = messages
            .iter()
            .filter(|row| row.role == MessageRole::User)
            .collect();
        let prompts = state
            .ingress_stub_sequential_provider()
            .expect("provider")
            .captured_prompts();
        assert_eq!(users.len(), 40);
        assert_eq!(prompts.len(), 40);
        for (user, prompt) in users.iter().zip(prompts) {
            let current = prompt
                .iter()
                .rev()
                .find(|message| message.role == "user")
                .expect("current input");
            assert!(
                current.content.contains(&user.body),
                "persisted input {} executed out of order: {}",
                user.body,
                current.content
            );
        }
    }
}

#[derive(Clone)]
struct PreemptTestProvider {
    hits: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    first_arrived: std::sync::Arc<tokio::sync::Notify>,
    release_first: std::sync::Arc<tokio::sync::Notify>,
    captured_bodies: std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
    first_returns_tool_call: bool,
}

async fn preempt_test_chat(
    axum::extract::State(provider): axum::extract::State<PreemptTestProvider>,
    body: axum::body::Bytes,
) -> axum::response::Response {
    use axum::http::header;
    use axum::response::IntoResponse;
    use std::sync::atomic::Ordering;

    if let Ok(parsed) = serde_json::from_slice::<serde_json::Value>(&body) {
        provider
            .captured_bodies
            .lock()
            .expect("lock captured_bodies")
            .push(parsed);
    }
    let call_idx = provider.hits.fetch_add(1, Ordering::SeqCst);
    if call_idx == 0 {
        provider.first_arrived.notify_waiters();
        provider.release_first.notified().await;
        if provider.first_returns_tool_call {
            let sse = format!(
                "data: {}\n\ndata: [DONE]\n\n",
                json!({
                    "choices": [{
                        "delta": {
                            "tool_calls": [{
                                "index": 0,
                                "id": "call-pm-1",
                                "type": "function",
                                "function": {
                                    "name": "send_to_agent",
                                    "arguments": "{\"target\":\"Beta\",\"message\":\"urgent handoff\",\"priority\":true}"
                                }
                            }]
                        },
                        "finish_reason": "tool_calls"
                    }]
                })
            );
            return (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "text/event-stream")],
                sse,
            )
                .into_response();
        }
        let sse = format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({ "choices": [{ "delta": { "content": "residual-alpha-from-turn-1" } }] })
        );
        return (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/event-stream")],
            sse,
        )
            .into_response();
    }

    // Subsequent calls return silent when >= 2 so any non-preempted continuation wakes drain without hanging.
    let reply = if call_idx == 1 {
        format!("ack-turn-2-call-{call_idx}")
    } else {
        String::new()
    };
    let sse = format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({ "choices": [{ "delta": { "content": reply } }] })
    );
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/event-stream")],
        sse,
    )
        .into_response()
}

fn spawn_preempt_test_provider(provider: PreemptTestProvider) -> String {
    use axum::routing::post;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let app = axum::Router::new()
        .route("/v1/chat/completions", post(preempt_test_chat))
        .with_state(provider);
    std::thread::spawn(move || {
        tokio::runtime::Runtime::new().expect("rt").block_on(async {
            let _ = axum::serve(
                tokio::net::TcpListener::from_std(listener).expect("tokio listener"),
                app,
            )
            .await;
        });
    });
    format!("http://127.0.0.1:{port}/v1")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn user_message_preempts_in_flight_group_turn_discards_residual_reply_and_runs_immediately() {
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    let provider = PreemptTestProvider {
        hits: Default::default(),
        first_arrived: Default::default(),
        release_first: Default::default(),
        captured_bodies: Default::default(),
        first_returns_tool_call: false,
    };
    let base_url = spawn_preempt_test_provider(provider.clone());
    let store = open_migrated_store("preempt-group-stop");
    let path = store.path().to_path_buf();
    let alpha = store.create_agent("Alpha").expect("alpha");
    let beta = store.create_agent("Beta").expect("beta");
    let gamma = store.create_agent("Gamma").expect("gamma");
    let (thread, _) = store
        .create_group_thread(&[alpha.id.clone(), beta.id.clone(), gamma.id.clone()])
        .expect("group");

    let state = RuntimeApiState::with_server_byok_openai_compat_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", "test-byok-key"),
        base_url.as_str(),
        "fixture-model",
        store,
    );
    let app = store_api_test_router(state.clone());

    // Turn 1: broadcast to Alpha, Beta, Gamma (would normally run all 3 opening wakes + continuations).
    let s1 = enqueue(
        &app,
        json!({ "thread_id": thread.id, "message": "Débattez entre vous" }),
    )
    .await;
    assert_eq!(s1, StatusCode::ACCEPTED);

    tokio::time::timeout(Duration::from_secs(5), provider.first_arrived.notified())
        .await
        .expect("Alpha opening wake of Turn 1 reached provider");

    // While Alpha is mid-wake in Turn 1, the user sends a priority "@Beta STOP" message (Turn 2).
    let s2 = enqueue(
        &app,
        json!({ "thread_id": thread.id, "message": "@Beta STOP" }),
    )
    .await;
    assert_eq!(s2, StatusCode::ACCEPTED);

    // Release Alpha's in-flight LLM call from Turn 1.
    provider.release_first.notify_waiters();
    state.flush_group_turn_queues().await;

    // Only 2 LLM calls should have happened:
    // - Call 0: Alpha's already-in-flight opening wake of Turn 1 (whose reply is discarded).
    // - Call 1: Beta's opening wake of Turn 2 ("@Beta STOP"), which posts "ack-turn-2-call-1"
    //   (no lone-member self-continuation).
    // Beta and Gamma's opening wakes of Turn 1 and all continuations of Turn 1 were preempted!
    assert_eq!(
        provider.hits.load(Ordering::SeqCst),
        2,
        "Turn 1 must stop immediately after the in-flight wake without waking Beta/Gamma on Turn 1"
    );

    let audit = SqliteStore::open(&path).expect("audit");
    let messages = audit
        .list_messages_for_thread(&thread.id)
        .expect("messages");
    let transcript: Vec<(MessageRole, Option<String>, String)> = messages
        .into_iter()
        .map(|m| (m.role, m.agent_id, m.body))
        .collect();
    assert_eq!(
        transcript,
        vec![
            (MessageRole::User, None, "Débattez entre vous".to_string()),
            (MessageRole::User, None, "@Beta STOP".to_string()),
            (
                MessageRole::Assistant,
                Some(beta.id.clone()),
                "ack-turn-2-call-1".to_string()
            ),
        ],
        "Residual reply of Turn 1 must be discarded and Turn 2's reply must appear after '@Beta STOP'"
    );

    let captured = provider.captured_bodies.lock().expect("lock").clone();
    assert_eq!(captured.len(), 2);
    let turn2_messages = captured[1]["messages"]
        .as_array()
        .expect("turn 2 messages array");
    assert!(
        turn2_messages.iter().any(|m| {
            m["content"]
                .as_str()
                .is_some_and(|c| c.contains("preempting the previous turn"))
        }),
        "Turn 2 must carry the user priority preemption system hint: {turn2_messages:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn user_message_during_tool_loop_aborts_before_next_llm_pass_and_switches_to_new_turn() {
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    let provider = PreemptTestProvider {
        hits: Default::default(),
        first_arrived: Default::default(),
        release_first: Default::default(),
        captured_bodies: Default::default(),
        first_returns_tool_call: true,
    };
    let base_url = spawn_preempt_test_provider(provider.clone());
    let store = open_migrated_store("preempt-tool-loop");
    let path = store.path().to_path_buf();
    let alpha = store.create_agent("Alpha").expect("alpha");
    let beta = store.create_agent("Beta").expect("beta");
    let (thread, _) = store
        .create_group_thread(&[alpha.id.clone(), beta.id.clone()])
        .expect("group");

    let state = RuntimeApiState::with_server_byok_openai_compat_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", "test-byok-key"),
        base_url.as_str(),
        "fixture-model",
        store,
    );
    let app = store_api_test_router(state.clone());

    // Turn 1: @Alpha calls `send_to_agent` (priority=true) in step 0 of the tool loop.
    let s1 = enqueue(
        &app,
        json!({ "thread_id": thread.id, "message": "@Alpha coordonne avec Beta" }),
    )
    .await;
    assert_eq!(s1, StatusCode::ACCEPTED);

    tokio::time::timeout(Duration::from_secs(5), provider.first_arrived.notified())
        .await
        .expect("Alpha step 0 of Turn 1 reached provider");

    // User sends "@Alpha STOP" while Alpha is in Turn 1.
    let s2 = enqueue(
        &app,
        json!({ "thread_id": thread.id, "message": "@Alpha STOP" }),
    )
    .await;
    assert_eq!(s2, StatusCode::ACCEPTED);

    // Release Alpha's step 0 tool-call response.
    // Alpha executes `send_to_agent`, then must abort the tool loop BEFORE step 1's LLM call,
    // and must NOT wake Beta on the priority PM from Turn 1!
    provider.release_first.notify_waiters();
    state.flush_group_turn_queues().await;

    assert_eq!(
        provider.hits.load(Ordering::SeqCst),
        2,
        "Expected only Call 0 (Turn 1 step 0) and Call 1 (Turn 2 '@Alpha STOP'); Turn 1 step 1 and Beta PeerPm wake must be skipped"
    );

    let audit = SqliteStore::open(&path).expect("audit");
    let messages = audit
        .list_messages_for_thread(&thread.id)
        .expect("messages");
    let transcript: Vec<(MessageRole, Option<String>, String)> = messages
        .into_iter()
        .map(|m| (m.role, m.agent_id, m.body))
        .collect();
    assert_eq!(
        transcript,
        vec![
            (
                MessageRole::User,
                None,
                "@Alpha coordonne avec Beta".to_string()
            ),
            (MessageRole::User, None, "@Alpha STOP".to_string()),
            (
                MessageRole::Assistant,
                Some(alpha.id.clone()),
                "ack-turn-2-call-1".to_string()
            ),
        ]
    );
}
