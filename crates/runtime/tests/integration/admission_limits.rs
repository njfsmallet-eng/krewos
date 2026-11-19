//! Global admission and concurrency limits: bounded per-thread group queues (`429
//! turn_queue_full`), a global turn slot pool (`503 runtime_busy` for DMs, bounded waiting for
//! group workers) and a global tool-execution pool.

use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use futures::StreamExt;
use krewos_events::RuntimeEvent;
use krewos_runtime::agent_loop::{
    ByokCredentials, OneTurnLlmBackend, OneTurnRequest, StubByokProvider,
};
use krewos_runtime::group_turn_post_helpers::post_turn_json;
use krewos_runtime::store::SqliteStore;
use krewos_runtime::{
    AgentToolTimeBudgetSecs, Gateway, GroupQueueMax, MaxConcurrentTurns, RuntimeApiState,
    RuntimeEventBus, SEND_TO_AGENT_TOOL_NAME, ToolCallRequest, ToolLoopMax, TurnLimits,
    compile_turn_messages, run_one_turn, store_api_test_router,
};
use serde_json::json;

fn migrated_store(label: &str) -> SqliteStore {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-admission-{label}-{}-{}",
        std::process::id(),
        krewos_runtime::attachments::new_attachment_id().expect("id")
    ));
    std::fs::create_dir_all(&dir).expect("dir");
    let store = SqliteStore::open(dir.join("store.sqlite")).expect("open");
    store.migrate().expect("migrate");
    store
}

fn state_with(store: SqliteStore, limits: TurnLimits) -> RuntimeApiState {
    RuntimeApiState::with_server_byok_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("openrouter", "admission-secret"),
        store,
    )
    .with_turn_limits(limits)
}

#[tokio::test]
async fn group_queue_beyond_its_bound_is_refused_with_429_before_persisting() {
    let store = migrated_store("queue");
    let ada = store.create_agent("Ada").expect("ada");
    let bob = store.create_agent("Bob").expect("bob");
    let (thread, _) = store
        .create_group_thread(&[ada.id.clone(), bob.id])
        .expect("group");
    let path = store.path().to_path_buf();
    let limits = TurnLimits {
        group_queue_max: GroupQueueMax::new(2).expect("in range"),
        max_concurrent_turns: MaxConcurrentTurns::new(1).expect("in range"),
        ..TurnLimits::default()
    };
    let state = state_with(store, limits);
    let app = store_api_test_router(state.clone());
    // Hold the only turn slot: the group worker waits and turns stay queued.
    let slot = state.try_acquire_turn_permit().expect("free slot");

    for message in ["one", "two"] {
        let (status, body) =
            post_turn_json(&app, json!({ "message": message, "thread_id": thread.id })).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{message}: {body}");
    }
    let (status, body) =
        post_turn_json(&app, json!({ "message": "three", "thread_id": thread.id })).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!(body["error"], "turn_queue_full");

    let audit = SqliteStore::open(&path).expect("reopen");
    let bodies: Vec<String> = audit
        .list_messages_for_thread(&thread.id)
        .expect("messages")
        .into_iter()
        .map(|m| m.body)
        .collect();
    assert!(
        !bodies.iter().any(|b| b == "three"),
        "a refused turn persists nothing: {bodies:?}"
    );

    drop(slot);
    state.flush_group_turn_queues().await;
    let (status, _) =
        post_turn_json(&app, json!({ "message": "four", "thread_id": thread.id })).await;
    assert_eq!(
        status,
        StatusCode::ACCEPTED,
        "capacity is back once the queue drains"
    );
    state.flush_group_turn_queues().await;
}

#[tokio::test]
async fn dm_turn_without_a_free_slot_is_refused_with_503_before_persisting() {
    let store = migrated_store("dm-busy");
    let ada = store.create_agent("Ada").expect("ada");
    let path = store.path().to_path_buf();
    let limits = TurnLimits {
        max_concurrent_turns: MaxConcurrentTurns::new(1).expect("in range"),
        ..TurnLimits::default()
    };
    let state = state_with(store, limits);
    let app = store_api_test_router(state.clone());
    let slot = state.try_acquire_turn_permit().expect("free slot");

    let (status, body) =
        post_turn_json(&app, json!({ "agent_id": ada.id, "message": "hello" })).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["error"], "runtime_busy");
    let audit = SqliteStore::open(&path).expect("reopen");
    if let Some(dm) = audit.agent_dm_thread(&ada.id).expect("lookup") {
        assert!(
            audit
                .list_messages_for_thread(&dm.id)
                .expect("messages")
                .is_empty(),
            "no user row for a refused turn"
        );
    }

    drop(slot);
    let (status, body) = post_turn_json(
        &app,
        json!({ "agent_id": ada.id, "message": "hello again" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn tool_execution_waits_for_a_global_tool_slot() {
    let permits = Arc::new(tokio::sync::Semaphore::new(1));
    let held = permits
        .clone()
        .acquire_owned()
        .await
        .expect("hold the only slot");
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec![String::new(), "done".into()],
        vec![vec![ToolCallRequest {
            call_id: "slot-1".into(),
            tool_name: SEND_TO_AGENT_TOOL_NAME.into(),
            arguments: json!({ "target": "Bob", "message": "x", "priority": false }),
        }]],
    );
    let request = OneTurnRequest {
        conversation_id: "agent-slot".into(),
        parent_message_id: "msg-user".into(),
        user_text: "go".into(),
        skill_instructions: None,
        compiled_chat_messages: compile_turn_messages(None, None, &[], "go"),
        byok: Some(ByokCredentials::new("stub", "slot-secret")),
        llm: OneTurnLlmBackend::Stub(stub),
        tool_gateway: None,
        offer_send_dm_to_user_tool: false,
        offer_send_to_agent_tool: true,
        offer_stay_silent_tool: false,
        dm_persist_store: None,
        group_canal_thread_id: None,
        thread_id: None,
        group_canal_reply_sanitize: None,
        assistant_message_id: None,
        assistant_message_created_at: None,
        tool_loop_max: ToolLoopMax::DEFAULT,
        tool_time_budget_secs: AgentToolTimeBudgetSecs::DEFAULT,
        test_seams: krewos_runtime::OneTurnTestSeams::default(),
        mcp_openai_tools: None,
        mcp_tool_result_max_chars: None,
        debug_turn_id: None,
        shell_exec: None,
    };
    let bus = RuntimeEventBus::new();
    let mut sub = Box::pin(bus.subscribe());
    let turn_bus = bus.clone();
    let turn_permits = permits.clone();
    let turn = tokio::spawn(async move {
        let mut gateway = Gateway::new().with_tool_concurrency(turn_permits);
        run_one_turn(&turn_bus, Some(&mut gateway), request).await
    });

    let reached_tool = |events: &[RuntimeEvent]| {
        events.iter().any(|event| {
            matches!(event, RuntimeEvent::ToolRefused(r) if r.call_id == "slot-1")
                || matches!(event, RuntimeEvent::ToolStart(s) if s.call_id == "slot-1")
        })
    };
    let mut events = Vec::new();
    while let Ok(Some(event)) =
        tokio::time::timeout(Duration::from_millis(300), sub.as_mut().next()).await
    {
        events.push(event);
    }
    assert!(
        !reached_tool(&events),
        "the tool must not run while every tool slot is taken: {events:?}"
    );
    drop(held);
    turn.await.expect("turn");
    while let Ok(Some(event)) =
        tokio::time::timeout(Duration::from_millis(200), sub.as_mut().next()).await
    {
        events.push(event);
    }
    assert!(
        reached_tool(&events),
        "the tool runs once a slot frees: {events:?}"
    );
}
