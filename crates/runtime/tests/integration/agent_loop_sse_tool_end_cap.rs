//! Agent-loop integration: `publish_capped_gateway_tool_events` bounds SSE `tool.end` payloads.

use std::time::Duration;

use futures::StreamExt;
use krewos_events::RuntimeEvent;
use krewos_runtime::{
    Gateway, IsolationConfig, RuntimeEventBus, ToolCallRequest, ToolDecision, ToolLoopMax,
    agent_loop::{
        ByokCredentials, OneTurnLlmBackend, OneTurnOutcome, OneTurnRequest, OneTurnToolGateway,
        StubByokProvider,
    },
    compile_turn_messages,
    mcp_transport::sse_result_wire_budget,
    run_one_turn,
    test_seams::connect_scripted_mcp_transport_for_tests,
};
use serde_json::json;

const TEST_BYOK_SECRET: &str = "krewos-red-sse-cap-byok-secret-not-on-bus";
const FIXTURE_TOOL: &str = "fixture_sse_result";

fn allowed_decision() -> ToolDecision {
    ToolDecision {
        allowed: true,
        audit_token: "audit-sse-cap".into(),
    }
}

fn huge_mcp_inject() -> serde_json::Value {
    json!({
        "text": "H".repeat(120_000),
        "structuredContent": { "block": "s".repeat(80_000) },
    })
}

fn fixture_sse_call(call_id: &str) -> ToolCallRequest {
    ToolCallRequest {
        call_id: call_id.into(),
        tool_name: FIXTURE_TOOL.into(),
        arguments: json!({ "inject": huge_mcp_inject() }),
    }
}

fn shared_scripted_tool_gateway(max_chars: usize) -> OneTurnToolGateway {
    OneTurnToolGateway {
        decision: Some(allowed_decision()),
        isolation: Some(IsolationConfig::child_panics()),
        mcp_target: None,
        mcp_grants: None,
        mcp_transport: Some(connect_scripted_mcp_transport_for_tests(max_chars)),
        transport_invoke_probe: None,
        dm_persist_store: None,
        group_canal_thread_id: None,
        stdio_wake_token: None,
    }
}

async fn run_turn_collect(
    bus: &RuntimeEventBus,
    gateway: &mut Gateway,
    request: OneTurnRequest,
) -> (OneTurnOutcome, Vec<RuntimeEvent>) {
    let mut sub = Box::pin(bus.subscribe());
    let outcome = run_one_turn(bus, Some(gateway), request).await;
    let mut events = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(100), sub.as_mut().next()).await {
            Ok(Some(ev)) => events.push(ev),
            Ok(None) => break,
            Err(_) if events.is_empty() => continue,
            Err(_) => break,
        }
    }
    (outcome, events)
}

fn assert_tool_end_results_within_budget(events: &[RuntimeEvent], max_chars: usize) {
    let budget = sse_result_wire_budget(max_chars);
    let ends: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            RuntimeEvent::ToolEnd(end) => Some(end),
            _ => None,
        })
        .collect();
    assert!(
        !ends.is_empty(),
        "expected at least one tool.end on the bus"
    );
    for end in ends {
        assert!(end.ok, "tool.end must succeed: {:?}", end.result);
        let wire = serde_json::to_string(&end.result).expect("serialize tool.end result");
        assert!(
            wire.len() <= budget,
            "tool.end result must be <= {} bytes, got {} for call_id {}",
            budget,
            wire.len(),
            end.call_id
        );
    }
}

#[tokio::test]
async fn single_tool_path_publishes_capped_tool_end_on_bus() {
    let max_chars = 1000;
    let bus = RuntimeEventBus::new();
    let mut gateway = Gateway::new();
    let call = fixture_sse_call("sse-cap-single");

    let request = OneTurnRequest {
        conversation_id: "conv-sse-cap-single".into(),
        parent_message_id: "msg-user".into(),
        user_text: "run tool".into(),
        skill_instructions: None,
        compiled_chat_messages: compile_turn_messages(None, None, &[], "run tool"),
        byok: Some(ByokCredentials::new("stub", TEST_BYOK_SECRET)),
        llm: OneTurnLlmBackend::Stub(StubByokProvider::with_reply_and_tool("done", call)),
        tool_gateway: Some(shared_scripted_tool_gateway(max_chars)),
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
        tool_time_budget_secs: krewos_runtime::AgentToolTimeBudgetSecs::DEFAULT,
        test_seams: krewos_runtime::OneTurnTestSeams::default(),
        mcp_openai_tools: None,
        mcp_tool_result_max_chars: Some(max_chars),
        debug_turn_id: None,
        shell_exec: None,
    };

    let (outcome, events) = run_turn_collect(&bus, &mut gateway, request).await;
    assert!(matches!(outcome, OneTurnOutcome::Completed { .. }));
    assert_tool_end_results_within_budget(&events, max_chars);
}

#[tokio::test]
async fn multi_tool_loop_path_publishes_capped_tool_end_on_bus() {
    let max_chars = 1000;
    let bus = RuntimeEventBus::new();
    let mut gateway = Gateway::new();
    let call_a = fixture_sse_call("sse-cap-multi-a");
    let call_b = fixture_sse_call("sse-cap-multi-b");

    let request = OneTurnRequest {
        conversation_id: "conv-sse-cap-multi".into(),
        parent_message_id: "msg-user".into(),
        user_text: "run tools".into(),
        skill_instructions: None,
        compiled_chat_messages: compile_turn_messages(None, None, &[], "run tools"),
        byok: Some(ByokCredentials::new("stub", TEST_BYOK_SECRET)),
        llm: OneTurnLlmBackend::Stub(StubByokProvider::with_sequential_replies_and_tool_batches(
            vec!["batch".into(), "done".into()],
            vec![vec![call_a, call_b], vec![]],
        )),
        tool_gateway: Some(shared_scripted_tool_gateway(max_chars)),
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
        tool_time_budget_secs: krewos_runtime::AgentToolTimeBudgetSecs::DEFAULT,
        test_seams: krewos_runtime::OneTurnTestSeams::default(),
        mcp_openai_tools: Some(json!([])),
        mcp_tool_result_max_chars: Some(max_chars),
        debug_turn_id: None,
        shell_exec: None,
    };

    let (outcome, events) = run_turn_collect(&bus, &mut gateway, request).await;
    assert!(matches!(outcome, OneTurnOutcome::Completed { .. }));
    let end_count = events
        .iter()
        .filter(|e| matches!(e, RuntimeEvent::ToolEnd(_)))
        .count();
    assert_eq!(
        end_count, 2,
        "multi-tool loop must publish two tool.end events"
    );
    assert_tool_end_results_within_budget(&events, max_chars);
}
