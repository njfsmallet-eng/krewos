//! Multi-round canal Soft bar 1–5: one user message → members post across rounds until a silent round (Mode A).

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use krewos_runtime::store::{MessageRole, SqliteStore};
use krewos_runtime::{
    GROUP_BROADCAST_SOFT_SYSTEM_HINT, GROUP_CANAL_CONTINUATION_ROUND_SYSTEM_HINT, RuntimeApiState,
    RuntimeEventBus, WakesPerMemberMax, agent_loop::ByokCredentials,
    group_turn_post_helpers::post_group_turn_and_flush, store_api_test_router,
};
use serde_json::{Value, json};
use std::fs;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{JoinHandle, sleep};
use std::time::Duration;
const TEST_SERVER_BYOK_SECRET: &str = "krewos-red-byok-secret-not-real-openrouter-key";
const TEST_LLM_MODEL: &str = "krewos-fixture-llm-model";

fn temp_db_path(label: &str) -> PathBuf {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-canal-multi-round-{label}-{}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("temp dir");
    dir.join("store.sqlite")
}

fn open_migrated_store(label: &str) -> SqliteStore {
    let path = temp_db_path(label);
    let store = SqliteStore::open(&path).expect("open sqlite");
    store.migrate().expect("migrate");
    store
}

fn app_with_sequential_replies(
    store: SqliteStore,
    replies: Vec<String>,
) -> (axum::Router, PathBuf, RuntimeApiState) {
    let path = store.path().to_path_buf();
    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        bus,
        ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET),
        store,
    )
    .with_ingress_stub_sequential_replies(replies);
    (store_api_test_router(state.clone()), path, state)
}

type OpenRouterMockHandle = (
    String,
    Arc<AtomicUsize>,
    Arc<Mutex<Vec<Value>>>,
    tokio::sync::oneshot::Sender<()>,
    JoinHandle<()>,
);

#[derive(Clone)]
struct MockOpenAiState {
    request_count: Arc<AtomicUsize>,
    bodies: Arc<Mutex<Vec<Value>>>,
}

async fn mock_chat_completions_multi_round(
    State(state): State<MockOpenAiState>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let call_index = state.request_count.fetch_add(1, Ordering::SeqCst);
    state.bodies.lock().expect("lock").push(body);
    let content = match call_index {
        0 => "posted",
        _ => "",
    };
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
        .route(
            "/v1/chat/completions",
            post(mock_chat_completions_multi_round),
        )
        .with_state(state);
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let server = std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().expect("mock runtime");
        rt.block_on(async {
            let listener = tokio::net::TcpListener::from_std(listener).expect("tokio listener");
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = shutdown_rx.await;
                })
                .await
                .expect("serve");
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

fn system_contents(body: &Value) -> Vec<String> {
    body["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .filter_map(|m| m["content"].as_str())
        .map(str::to_string)
        .collect()
}

#[tokio::test]
async fn one_user_message_shared_task_posts_across_passes_until_quiescence() {
    let store = open_migrated_store("shared-task-passes");
    let alpha = store.create_agent("Alpha").expect("alpha");
    let beta = store.create_agent("Beta").expect("beta");
    let (thread, _) = store
        .create_group_thread(&[alpha.id.clone(), beta.id.clone()])
        .expect("group");
    let members = store.list_thread_members(&thread.id).expect("members");

    // User fan-out then peer-wake chain: A → wake B → B → wake A → C → wake B → silent stop.
    let replies = vec![
        "A".into(),
        String::new(),
        "B".into(),
        "C".into(),
        String::new(),
    ];
    let (app, path, state) = app_with_sequential_replies(store, replies);

    let (status, _) = post_group_turn_and_flush(
        &app,
        &state,
        json!({
            "message": "Continue the shared canal task across passes; one short post per member when it is your turn.",
            "thread_id": thread.id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let audit = SqliteStore::open(&path).expect("audit");
    let messages = audit
        .list_messages_for_thread(&thread.id)
        .expect("messages");
    assert_eq!(
        messages
            .iter()
            .filter(|m| m.role == MessageRole::User)
            .count(),
        1,
        "exactly one user canal message"
    );
    let assistants: Vec<_> = messages
        .iter()
        .filter(|m| m.role == MessageRole::Assistant)
        .collect();
    assert_eq!(
        assistants.len(),
        3,
        "A then B then C across peer wakes; silent wake pass must not add rows: {assistants:?}"
    );
    assert_eq!(assistants[0].body, "A");
    assert_eq!(assistants[0].agent_id.as_deref(), Some(members[0].as_str()));
    assert_eq!(assistants[1].body, "B");
    assert_eq!(assistants[1].agent_id.as_deref(), Some(members[1].as_str()));
    assert_eq!(assistants[2].body, "C");
    assert_eq!(assistants[2].agent_id.as_deref(), Some(members[0].as_str()));
}

#[tokio::test]
async fn mentioned_member_alone_continues_canal_rounds_without_new_user_message() {
    let store = open_migrated_store("mention-multi-round");
    let morgan = store.create_agent("Morgan").expect("morgan");
    let jordan = store.create_agent("Jordan").expect("jordan");
    let (thread, _) = store
        .create_group_thread(&[morgan.id.clone(), jordan.id.clone()])
        .expect("group");

    let replies = vec!["X".into(), "Y".into(), String::new(), String::new()];
    let (app, path, state) = app_with_sequential_replies(store, replies);

    let (status, _) = post_group_turn_and_flush(
        &app,
        &state,
        json!({
            "message": "@Morgan @Jordan continue the shared task across rounds",
            "thread_id": thread.id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let audit = SqliteStore::open(&path).expect("audit");
    let assistants = audit
        .list_messages_for_thread(&thread.id)
        .expect("messages")
        .into_iter()
        .filter(|m| m.role == MessageRole::Assistant)
        .map(|m| m.body)
        .collect::<Vec<_>>();
    assert_eq!(
        assistants,
        vec!["X".to_string(), "Y".to_string()],
        "only @mentioned member runs across rounds"
    );
    assert_eq!(
        audit.count_messages_for_thread(&thread.id).expect("count"),
        3,
        "one user + two assistant rows (Jordan never invoked)"
    );
}

#[tokio::test]
async fn continuation_round_compile_includes_multi_round_soft_hint() {
    let store = open_migrated_store("compile-continuation-hint");
    let a = store.create_agent("Alpha").expect("a");
    let b = store.create_agent("Beta").expect("b");
    let (thread, _) = store
        .create_group_thread(&[a.id.clone(), b.id.clone()])
        .expect("group");

    let (mock_base, request_count, bodies, shutdown_tx, server) = spawn_openrouter_mock();
    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        bus,
        ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET),
        store,
    )
    .with_openai_compat_base_url(mock_base, TEST_LLM_MODEL);
    let app = store_api_test_router(state.clone());

    let (status, _) = post_group_turn_and_flush(
        &app,
        &state,
        json!({
            "message": "shared canal task",
            "thread_id": thread.id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert!(
        request_count.load(Ordering::SeqCst) >= 3,
        "expected at least 3 LLM calls (2 rounds)"
    );

    let captured = bodies.lock().expect("lock");
    let round2_systems = system_contents(&captured[2]);
    assert!(
        round2_systems
            .iter()
            .any(|s| s.contains(GROUP_CANAL_CONTINUATION_ROUND_SYSTEM_HINT)),
        "round-2 compile must include canal continuation soft hint, got {round2_systems:?}"
    );
    assert!(
        !round2_systems
            .iter()
            .any(|s| s.contains(GROUP_BROADCAST_SOFT_SYSTEM_HINT)),
        "continuation round must not reuse first-round broadcast-only hint as the addressing hint"
    );
    shutdown_tx.send(()).expect("shutdown");
    server.join().expect("join");
}

#[tokio::test]
async fn group_canal_multi_round_hard_cap_without_silent_stop() {
    let store = open_migrated_store("multi-round-cap");
    let alpha = store.create_agent("Alpha").expect("alpha");
    let beta = store.create_agent("Beta").expect("beta");
    let (thread, _) = store
        .create_group_thread(&[alpha.id.clone(), beta.id.clone()])
        .expect("group");

    let mut replies = Vec::new();
    for i in 0..(2 * WakesPerMemberMax::DEFAULT.get()) {
        replies.push(format!("still-posting-{i}"));
    }
    replies.push("overflow".into());
    let (app, path, state) = app_with_sequential_replies(store, replies);

    let (status, _) = post_group_turn_and_flush(
        &app,
        &state,
        json!({
            "message": "@Alpha @Beta keep posting every canal round",
            "thread_id": thread.id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let audit = SqliteStore::open(&path).expect("audit");
    let assistant_count = audit
        .list_messages_for_thread(&thread.id)
        .expect("messages")
        .into_iter()
        .filter(|m| m.role == MessageRole::Assistant)
        .count();
    assert_eq!(
        assistant_count,
        2 * WakesPerMemberMax::DEFAULT.get(),
        "canal must stop at the per-active-member wake cap even without a silent round (only Alpha is active)"
    );
}

#[tokio::test]
async fn group_canal_continuation_rounds_use_distinct_assistant_message_ids() {
    let store = open_migrated_store("distinct-canal-msg-ids");
    let alpha = store.create_agent("Alpha").expect("alpha");
    let beta = store.create_agent("Beta").expect("beta");
    let (thread, _) = store
        .create_group_thread(&[alpha.id.clone(), beta.id.clone()])
        .expect("group");

    let replies = vec!["round-one".into(), "round-two".into(), String::new()];
    let (app, path, state) = app_with_sequential_replies(store, replies);

    let (status, _) = post_group_turn_and_flush(
        &app,
        &state,
        json!({
            "message": "@Alpha @Beta two canal posts across rounds",
            "thread_id": thread.id
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let audit = SqliteStore::open(&path).expect("audit");
    let ids: Vec<String> = audit
        .list_messages_for_thread(&thread.id)
        .expect("messages")
        .into_iter()
        .filter(|m| m.role == MessageRole::Assistant)
        .map(|m| m.id)
        .collect();
    assert_eq!(ids.len(), 2, "two continuation posts → two rows");
    assert_ne!(
        ids[0], ids[1],
        "continuation must not reuse one assistant message id"
    );
    assert!(
        !ids.iter().any(|id| id == "msg-assistant-red"),
        "group canal must not persist the 1:1 placeholder id"
    );
}
