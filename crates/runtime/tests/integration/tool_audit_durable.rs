//! Durable tool audit: every tool decision is committed to SQLite before the tool runs, and the
//! final outcome completes the same row. A failed audit write refuses the tool (fail-closed).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::StatusCode;
use futures::StreamExt;
use krewos_events::RuntimeEvent;
use krewos_runtime::agent_loop::{
    ByokCredentials, OneTurnLlmBackend, OneTurnRequest, StubByokProvider,
};
use krewos_runtime::store::{SqliteStore, ToolAuditDecision, ToolAuditOutcome};
use krewos_runtime::tool_policy::ToolAuditSink;
use krewos_runtime::{
    AgentToolTimeBudgetSecs, Gateway, QueueCapacity, RuntimeApiState, RuntimeEventBus,
    SEND_DM_TO_USER_TOOL_NAME, SEND_TO_AGENT_TOOL_NAME, SqliteService, ToolCallRequest,
    ToolLoopMax, compile_turn_messages, group_turn_post_helpers::post_group_turn_and_flush,
    run_one_turn, store_api_test_router,
};
use serde_json::json;

fn migrated_store(label: &str) -> SqliteStore {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-tool-audit-{label}-{}-{}",
        std::process::id(),
        krewos_runtime::attachments::new_attachment_id().expect("id")
    ));
    std::fs::create_dir_all(&dir).expect("dir");
    let store = SqliteStore::open(dir.join("store.sqlite")).expect("open");
    store.migrate().expect("migrate");
    store
}

fn service_for(store: SqliteStore) -> SqliteService {
    SqliteService::start(Arc::new(Mutex::new(store)), QueueCapacity::default()).expect("service")
}

fn dm_call(call_id: &str) -> ToolCallRequest {
    ToolCallRequest {
        call_id: call_id.into(),
        tool_name: SEND_DM_TO_USER_TOOL_NAME.into(),
        arguments: json!({ "message": "audited note" }),
    }
}

fn request(agent_id: &str, stub: StubByokProvider, store: SqliteService) -> OneTurnRequest {
    OneTurnRequest {
        conversation_id: agent_id.into(),
        parent_message_id: "msg-user".into(),
        user_text: "go".into(),
        skill_instructions: None,
        compiled_chat_messages: compile_turn_messages(None, None, &[], "go"),
        byok: Some(ByokCredentials::new("stub", "audit-secret")),
        llm: OneTurnLlmBackend::Stub(stub),
        tool_gateway: None,
        offer_send_dm_to_user_tool: true,
        offer_send_to_agent_tool: false,
        offer_stay_silent_tool: false,
        dm_persist_store: Some(store),
        group_canal_thread_id: None,
        thread_id: Some("thr-audit".into()),
        group_canal_reply_sanitize: None,
        assistant_message_id: None,
        assistant_message_created_at: None,
        tool_loop_max: ToolLoopMax::DEFAULT,
        tool_time_budget_secs: AgentToolTimeBudgetSecs::DEFAULT,
        test_seams: krewos_runtime::OneTurnTestSeams::default(),
        mcp_openai_tools: None,
        mcp_tool_result_max_chars: None,
        debug_turn_id: Some("turn-audit".into()),
        shell_exec: None,
    }
}

async fn run(request: OneTurnRequest, gateway: &mut Gateway) -> Vec<RuntimeEvent> {
    let bus = RuntimeEventBus::new();
    let mut sub = Box::pin(bus.subscribe());
    let _ = run_one_turn(&bus, Some(gateway), request).await;
    let mut events = Vec::new();
    while let Ok(Some(event)) =
        tokio::time::timeout(Duration::from_millis(150), sub.as_mut().next()).await
    {
        events.push(event);
    }
    events
}

#[tokio::test]
async fn allowed_and_refused_calls_are_committed_with_their_outcome() {
    let store = migrated_store("outcomes");
    let agent = store.create_agent("Ada").expect("agent");
    let service = service_for(store);
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec![String::new(), "done".into()],
        vec![vec![
            dm_call("dm-ok"),
            ToolCallRequest {
                call_id: "peer-no".into(),
                tool_name: SEND_TO_AGENT_TOOL_NAME.into(),
                arguments: json!({ "target": "Bob", "message": "x", "priority": false }),
            },
        ]],
    );
    let mut gateway = Gateway::new().with_tool_audit(ToolAuditSink::new(
        service.clone(),
        Some("turn-audit".into()),
        Some("thr-audit".into()),
    ));
    run(request(&agent.id, stub, service.clone()), &mut gateway).await;

    let rows = service
        .submit(|store| store.list_tool_audit_for_turn("turn-audit"))
        .expect("submit")
        .await
        .expect("rows");
    assert_eq!(rows.len(), 2, "one durable row per tool call: {rows:?}");
    let ok = rows.iter().find(|r| r.call_id == "dm-ok").expect("dm row");
    assert_eq!(ok.decision, ToolAuditDecision::Allowed);
    assert_eq!(ok.outcome, ToolAuditOutcome::Executed);
    assert_eq!(ok.ok, Some(true));
    assert_eq!(ok.agent_id, agent.id);
    assert_eq!(ok.thread_id.as_deref(), Some("thr-audit"));
    assert_eq!(ok.tool_name, SEND_DM_TO_USER_TOOL_NAME);
    assert!(ok.finished_at.is_some());
    assert!(ok.arguments_json.contains("audited note"));

    let refused = rows
        .iter()
        .find(|r| r.call_id == "peer-no")
        .expect("peer row");
    assert_eq!(refused.decision, ToolAuditDecision::Refused);
    assert_eq!(refused.outcome, ToolAuditOutcome::Refused);
    assert_eq!(refused.refuse_reason.as_deref(), Some("tool_not_offered"));
    assert_eq!(refused.rule_id.as_deref(), Some("gateway.tool_not_offered"));
}

/// The audit row is committed before execution: when it cannot be written, the tool never runs.
#[tokio::test]
async fn audit_write_failure_refuses_the_tool_fail_closed() {
    let store = migrated_store("fail-closed");
    let agent = store.create_agent("Ada").expect("agent");
    let shared = Arc::new(Mutex::new(store));
    let tool_store =
        SqliteService::start(shared.clone(), QueueCapacity::default()).expect("tool store");
    // A second executor over the same store with a one-slot queue, saturated before the turn.
    let audit = SqliteService::start(shared.clone(), QueueCapacity::new(1).expect("cap"))
        .expect("audit store");
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let blocker = audit
        .submit(move |_| {
            let _ = started_tx.send(());
            let _ = release_rx.recv();
            Ok(())
        })
        .expect("blocker");
    started_rx.await.expect("blocker started");
    let queued = audit.submit(|_| Ok(())).expect("fill queue");

    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec![String::new(), "done".into()],
        vec![vec![dm_call("dm-blocked")]],
    );
    let mut gateway = Gateway::new().with_tool_audit(ToolAuditSink::new(
        audit.clone(),
        Some("turn-audit".into()),
        Some("thr-audit".into()),
    ));
    let events = run(request(&agent.id, stub, tool_store.clone()), &mut gateway).await;
    release_tx.send(()).expect("release");
    blocker.await.expect("blocker");
    queued.await.expect("queued");

    assert!(
        events.iter().any(|event| matches!(
            event,
            RuntimeEvent::ToolRefused(r) if r.call_id == "dm-blocked" && r.reason == "audit_unavailable"
        )),
        "unauditable call must be refused: {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, RuntimeEvent::ToolStart(_))),
        "no tool.start without a committed audit row: {events:?}"
    );
    assert!(!gateway.trace().executed);
    let dm = tool_store
        .submit(move |store| store.agent_dm_thread(&agent.id))
        .expect("submit")
        .await
        .expect("lookup");
    assert!(dm.is_none(), "the DM must not have been persisted");
}

/// Production ingress wires the sink: a group turn leaves audit rows keyed by its turn id.
#[tokio::test]
async fn group_turn_ingress_writes_audit_rows_for_its_turn() {
    let store = migrated_store("ingress");
    let morgan = store.create_agent("Morgan").expect("morgan");
    let jordan = store.create_agent("Jordan").expect("jordan");
    let (thread, _) = store
        .create_group_thread(&[morgan.id.clone(), jordan.id.clone()])
        .expect("group");
    let path = store.path().to_path_buf();
    let call = ToolCallRequest {
        call_id: "call-audit-peer".into(),
        tool_name: SEND_TO_AGENT_TOOL_NAME.into(),
        arguments: json!({ "target": jordan.id, "message": "hello", "priority": false }),
    };
    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("openrouter", "audit-ingress-secret"),
        store,
    )
    .with_ingress_stub_sequential_replies_and_tools(
        vec![String::new(), String::new()],
        vec![Some(call), None],
    );
    let app = store_api_test_router(state.clone());
    let (status, body) = post_group_turn_and_flush(
        &app,
        &state,
        json!({ "message": "@Morgan ping Jordan", "thread_id": thread.id }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let turn_id = body["accepted"]["turn_id"]
        .as_str()
        .unwrap_or_else(|| panic!("turn_id in {body}"))
        .to_string();

    let audit = SqliteStore::open(&path).expect("reopen");
    let rows = audit.list_tool_audit_for_turn(&turn_id).expect("rows");
    let row = rows
        .iter()
        .find(|r| r.call_id == "call-audit-peer")
        .unwrap_or_else(|| panic!("audit row for the peer PM: {rows:?}"));
    assert_eq!(row.decision, ToolAuditDecision::Allowed);
    assert_eq!(row.outcome, ToolAuditOutcome::Executed);
    assert_eq!(row.agent_id, morgan.id);
    assert_eq!(row.thread_id.as_deref(), Some(thread.id.as_str()));
}
