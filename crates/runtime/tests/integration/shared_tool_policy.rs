//! Shared tool policy: only tools offered on this turn (built-ins enabled for the turn kind plus
//! the approved shared MCP catalog) may execute; anything else is refused before execution.

use std::time::Duration;

use futures::StreamExt;
use krewos_events::RuntimeEvent;
use krewos_runtime::agent_loop::{
    ByokCredentials, OneTurnLlmBackend, OneTurnOutcome, OneTurnRequest, OneTurnToolGateway,
    StubByokProvider,
};
use krewos_runtime::{
    AgentToolTimeBudgetSecs, Gateway, RuntimeEventBus, SEND_DM_TO_USER_TOOL_NAME,
    SEND_TO_AGENT_TOOL_NAME, TOOL_REFUSED_RULE_TOOL_NOT_OFFERED, ToolCallRequest, ToolDecision,
    ToolLoopMax, compile_turn_messages, run_one_turn,
};
use serde_json::json;

fn gateway_allowing_everything() -> OneTurnToolGateway {
    OneTurnToolGateway {
        decision: Some(ToolDecision {
            allowed: true,
            audit_token: "audit-policy".into(),
        }),
        isolation: None,
        mcp_target: None,
        mcp_grants: None,
        mcp_transport: None,
        transport_invoke_probe: None,
        dm_persist_store: None,
        group_canal_thread_id: None,
        stdio_wake_token: None,
    }
}

fn request(stub: StubByokProvider) -> OneTurnRequest {
    OneTurnRequest {
        conversation_id: "agent-policy".into(),
        parent_message_id: "msg-user".into(),
        user_text: "go".into(),
        skill_instructions: None,
        compiled_chat_messages: compile_turn_messages(None, None, &[], "go"),
        byok: Some(ByokCredentials::new("stub", "policy-secret")),
        llm: OneTurnLlmBackend::Stub(stub),
        tool_gateway: Some(gateway_allowing_everything()),
        offer_send_dm_to_user_tool: false,
        offer_send_to_agent_tool: false,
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
    }
}

async fn run_collect(request: OneTurnRequest) -> (OneTurnOutcome, Vec<RuntimeEvent>, Gateway) {
    let bus = RuntimeEventBus::new();
    let mut sub = Box::pin(bus.subscribe());
    let mut gateway = Gateway::new();
    let outcome = run_one_turn(&bus, Some(&mut gateway), request).await;
    let mut events = Vec::new();
    while let Ok(Some(event)) =
        tokio::time::timeout(Duration::from_millis(150), sub.as_mut().next()).await
    {
        events.push(event);
    }
    (outcome, events, gateway)
}

fn call(call_id: &str, tool_name: &str) -> ToolCallRequest {
    ToolCallRequest {
        call_id: call_id.into(),
        tool_name: tool_name.into(),
        arguments: json!({ "message": "hi", "target": "Jordan", "priority": false }),
    }
}

fn assert_refused_not_offered(events: &[RuntimeEvent], call_id: &str) {
    let refused = events
        .iter()
        .find_map(|event| match event {
            RuntimeEvent::ToolRefused(refused) if refused.call_id == call_id => Some(refused),
            _ => None,
        })
        .unwrap_or_else(|| panic!("expected tool.refused for {call_id}, got {events:?}"));
    assert_eq!(refused.reason, "tool_not_offered");
    assert_eq!(refused.rule_id, TOOL_REFUSED_RULE_TOOL_NOT_OFFERED);
    assert!(
        !events.iter().any(|event| matches!(
            event,
            RuntimeEvent::ToolStart(start) if start.call_id == call_id
        )),
        "a refused tool must never start: {events:?}"
    );
}

/// A DM turn (no peer tools offered) cannot reach `send_to_agent` even if the model calls it.
#[tokio::test]
async fn builtin_tool_not_offered_on_this_turn_is_refused_before_execution() {
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec![String::new(), "done".into()],
        vec![vec![call("peer-1", SEND_TO_AGENT_TOOL_NAME)]],
    )
    .with_prompt_capture();
    let probe = stub.clone();
    let mut turn = request(stub);
    // The loop is active through another offered built-in; send_to_agent is not offered.
    turn.offer_stay_silent_tool = true;
    let (outcome, events, gateway) = run_collect(turn).await;

    assert!(matches!(outcome, OneTurnOutcome::Completed { .. }));
    assert_refused_not_offered(&events, "peer-1");
    assert!(gateway.trace().audit_recorded, "decide → audit → refuse");
    assert!(gateway.trace().audit_before_refuse);
    assert!(!gateway.trace().executed);
    let prompts = probe.captured_prompts();
    let tool_reply = prompts
        .last()
        .and_then(|prompt| prompt.iter().find(|m| m.role == "tool"))
        .expect("the model receives a tool result");
    assert!(
        tool_reply.content.contains("tool_not_offered"),
        "model sees the refusal: {}",
        tool_reply.content
    );
}

#[tokio::test]
async fn send_dm_to_user_not_offered_is_refused() {
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec![String::new(), "done".into()],
        vec![vec![call("dm-1", SEND_DM_TO_USER_TOOL_NAME)]],
    );
    let mut turn = request(stub);
    // The loop is active because another built-in is offered; send_dm_to_user is not.
    turn.offer_send_to_agent_tool = true;
    let (_, events, _) = run_collect(turn).await;
    assert_refused_not_offered(&events, "dm-1");
}

/// A tool that is neither a built-in offered on this turn nor in the approved shared MCP
/// catalog is refused (it used to run the generic allow path and end with `unknown_tool`).
#[tokio::test]
async fn unknown_tool_is_refused_as_not_offered() {
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec![String::new(), "done".into()],
        vec![vec![call(
            "unknown-1",
            "not_an_offered_builtin_or_mcp_tool",
        )]],
    );
    let mut turn = request(stub);
    turn.offer_send_to_agent_tool = true;
    let (_, events, _) = run_collect(turn).await;
    assert_refused_not_offered(&events, "unknown-1");
}

/// Offered built-ins keep their normal path (here: refused for a missing store, not policy).
#[tokio::test]
async fn offered_builtin_is_not_refused_by_policy() {
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec![String::new(), "done".into()],
        vec![vec![call("peer-ok", SEND_TO_AGENT_TOOL_NAME)]],
    );
    let mut turn = request(stub);
    turn.offer_send_to_agent_tool = true;
    let (_, events, _) = run_collect(turn).await;
    assert!(
        !events.iter().any(|event| matches!(
            event,
            RuntimeEvent::ToolRefused(refused) if refused.reason == "tool_not_offered"
        )),
        "an offered built-in must pass the policy: {events:?}"
    );
}
