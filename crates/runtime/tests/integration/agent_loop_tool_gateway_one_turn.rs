//! One-turn agent loop routes stub provider tool calls through [`Gateway`].
//!
//! After BYOK text + `message.delta`, call `handle_tool_call` / `handle_mcp_tool_call`
//! and publish `gateway.bus_events()` on [`RuntimeEventBus`] (never BYOK secrets).

use std::time::Duration;

use futures::StreamExt;
use krewos_events::RuntimeEvent;
use krewos_runtime::ToolLoopMax;
use krewos_runtime::{
    Gateway, IsolationConfig, McpGrantTable, McpToolTarget, RuntimeEventBus,
    TOOL_REFUSED_RULE_MCP_NOT_GRANTED, TOOL_REFUSED_RULE_POLICY_DENIED, ToolCallRequest,
    ToolDecision,
    agent_loop::{
        ByokCredentials, OneTurnLlmBackend, OneTurnOutcome, OneTurnRequest, OneTurnToolGateway,
        StubByokProvider, idle_agent_status, running_agent_status,
    },
    compile_turn_messages, run_one_turn, tool_refused_mcp_not_granted, tool_refused_policy_denied,
};
use serde_json::json;

const TEST_BYOK_SECRET: &str = "krewos-red-tool-gateway-byok-secret-not-on-bus";

fn allowed_decision(audit_token: &str) -> ToolDecision {
    ToolDecision {
        allowed: true,
        audit_token: audit_token.into(),
    }
}

fn denied_decision(audit_token: &str) -> ToolDecision {
    ToolDecision {
        allowed: false,
        audit_token: audit_token.into(),
    }
}

fn tool_call(call_id: &str, tool_name: &str) -> ToolCallRequest {
    ToolCallRequest {
        call_id: call_id.into(),
        tool_name: tool_name.into(),
        arguments: json!({ "query": "krewos" }),
    }
}

async fn run_turn_collect(
    bus: &RuntimeEventBus,
    gateway: Option<&mut Gateway>,
    request: OneTurnRequest,
) -> (OneTurnOutcome, Vec<RuntimeEvent>) {
    let mut sub = Box::pin(bus.subscribe());
    let outcome = run_one_turn(bus, gateway, request).await;

    let mut events = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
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

fn assert_no_secret_material(events: &[RuntimeEvent], secret: &str) {
    for event in events {
        let wire = serde_json::to_string(event).expect("RuntimeEvent JSON");
        assert!(
            !wire.contains(secret),
            "bus event must not contain BYOK secret material, got wire: {wire}"
        );
        let debug = format!("{event:?}");
        assert!(
            !debug.contains(secret),
            "Debug of bus event must not contain BYOK secret, got: {debug}"
        );
    }
}

fn assert_tool_refused_on_bus(
    events: &[RuntimeEvent],
    agent_id: &str,
    request: &ToolCallRequest,
    reason: &str,
    rule_id: &str,
) {
    let expected = RuntimeEvent::ToolRefused(match reason {
        "mcp_not_granted" => tool_refused_mcp_not_granted(request),
        "policy_denied" => tool_refused_policy_denied(request),
        other => panic!("unexpected refuse reason in test helper: {other}"),
    })
    .with_agent_scope(agent_id, None);
    assert!(
        events.iter().any(|e| e == &expected),
        "bus must include tool.refused ({reason} / {rule_id}), got: {events:?}"
    );
    let wire: serde_json::Value =
        serde_json::to_value(&expected).expect("tool.refused must serialize");
    assert_eq!(
        wire.get("type").and_then(|v| v.as_str()),
        Some("tool.refused")
    );
    assert_eq!(wire.get("rule_id").and_then(|v| v.as_str()), Some(rule_id));
}

/// Grant-hit allow path: `tool.start` → (audit/execute) → `tool.end` for one `call_id`, never `tool.refused`.
fn assert_tool_start_then_end_in_order(events: &[RuntimeEvent], call_id: &str, tool_name: &str) {
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, RuntimeEvent::ToolRefused(_))),
        "grant hit must not emit tool.refused on bus, got: {events:?}"
    );

    let start_idx = events.iter().position(|e| {
        matches!(
            e,
            RuntimeEvent::ToolStart(start)
                if start.call_id == call_id && start.tool_name == tool_name
        )
    });
    let end_idx = events
        .iter()
        .position(|e| matches!(e, RuntimeEvent::ToolEnd(end) if end.call_id == call_id));

    assert!(
        start_idx.is_some(),
        "bus must include tool.start for {call_id} / {tool_name}, got: {events:?}"
    );
    assert!(
        end_idx.is_some(),
        "bus must include tool.end for {call_id}, got: {events:?}"
    );
    assert!(
        start_idx.expect("start") < end_idx.expect("end"),
        "bus order must be tool.start → (audit/execute) → tool.end, got: {events:?}"
    );

    let start_wire: serde_json::Value =
        serde_json::to_value(&events[start_idx.unwrap()]).expect("tool.start must serialize");
    assert_eq!(
        start_wire.get("type").and_then(|v| v.as_str()),
        Some("tool.start")
    );
    let end_wire: serde_json::Value =
        serde_json::to_value(&events[end_idx.unwrap()]).expect("tool.end must serialize");
    assert_eq!(
        end_wire.get("type").and_then(|v| v.as_str()),
        Some("tool.end")
    );
}

fn assert_no_tool_start_or_end(events: &[RuntimeEvent]) {
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, RuntimeEvent::ToolStart(_) | RuntimeEvent::ToolEnd(_))),
        "refuse path must emit tool.refused only (no tool.start / tool.end), got: {events:?}"
    );
}

/// #1 BYOK + stub tool request + allow + MCP grant hit → tool.start → audit/execute → tool.end.
#[tokio::test]
async fn byok_grant_hit_publishes_tool_start_then_end_for_call_id() {
    let bus = RuntimeEventBus::new();
    let mut gateway = Gateway::new();
    let call_id = "call-loop-mcp-hit";
    let tool_name = "search_code";
    let audit_token = "audit-tok-loop-hit";

    let mut grants = McpGrantTable::new();
    grants.grant("agent-loop", "github", tool_name);

    let request = OneTurnRequest {
        conversation_id: "conv-tool-hit".into(),
        parent_message_id: "msg-user-tool".into(),
        user_text: "search krewos".into(),
        skill_instructions: None,
        compiled_chat_messages: compile_turn_messages(None, None, &[], "search krewos"),
        byok: Some(ByokCredentials::new("openrouter", TEST_BYOK_SECRET)),
        llm: OneTurnLlmBackend::Stub(StubByokProvider::with_reply_and_tool(
            "will call tool",
            tool_call(call_id, tool_name),
        )),
        tool_gateway: Some(OneTurnToolGateway {
            decision: Some(allowed_decision(audit_token)),
            isolation: Some(IsolationConfig::child_panics()),
            mcp_target: Some(McpToolTarget {
                agent_id: "agent-loop".into(),
                server_id: "github".into(),
            }),
            mcp_grants: Some(grants),
            mcp_transport: None,
            transport_invoke_probe: None,
            dm_persist_store: None,
            group_canal_thread_id: None,
            stdio_wake_token: None,
        }),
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
        mcp_tool_result_max_chars: None,
        debug_turn_id: None,
        shell_exec: None,
    };

    let (outcome, events) = run_turn_collect(&bus, Some(&mut gateway), request).await;

    let OneTurnOutcome::Completed {
        assistant_message_id,
        assistant_text,
        assistant_message_created_at,
    } = outcome
    else {
        panic!("expected completed turn, got: {outcome:?}");
    };
    assert_eq!(assistant_text, "will call tool");
    assert_eq!(assistant_message_created_at, None);
    assert!(assistant_message_id.starts_with("msg-"));
    assert!(
        events
            .iter()
            .any(|e| e == &running_agent_status().with_agent_scope("conv-tool-hit", None)),
        "turn must still publish running status before tool path, got: {events:?}"
    );
    assert_tool_start_then_end_in_order(&events, call_id, tool_name);
    for event in &events {
        assert_eq!(
            event.agent_scope(),
            Some(("conv-tool-hit", None)),
            "every turn event is scoped to the acting agent: {event:?}"
        );
    }
    assert_eq!(
        events.last(),
        Some(&idle_agent_status().with_agent_scope("conv-tool-hit", None)),
        "the turn ends idle after its tool events"
    );
    assert!(
        gateway.trace().audit_recorded,
        "grant hit must record audit before isolated execute"
    );
    assert_eq!(
        gateway.trace().last_audit_token.as_deref(),
        Some(audit_token)
    );
    assert!(
        gateway.trace().worker_isolation_attempted,
        "grant hit must run isolation worker after audit"
    );
    assert_no_secret_material(&events, TEST_BYOK_SECRET);
}

/// #2 Allow + MCP grant miss → tool.refused mcp.not_granted on bus, no worker.
#[tokio::test]
async fn tool_request_grant_miss_publishes_mcp_not_granted_without_worker() {
    let bus = RuntimeEventBus::new();
    let mut gateway = Gateway::new();
    let request_tool = tool_call("call-loop-miss", "search_code");
    let audit_token = "audit-tok-loop-miss";

    let mut grants = McpGrantTable::new();
    grants.grant("agent-loop", "github", "other_tool");

    let request = OneTurnRequest {
        conversation_id: "conv-tool-miss".into(),
        parent_message_id: "msg-user-miss".into(),
        user_text: "search".into(),
        skill_instructions: None,
        compiled_chat_messages: compile_turn_messages(None, None, &[], "search"),
        byok: Some(ByokCredentials::new("openrouter", TEST_BYOK_SECRET)),
        llm: OneTurnLlmBackend::Stub(StubByokProvider::with_reply_and_tool(
            "tool miss",
            request_tool.clone(),
        )),
        tool_gateway: Some(OneTurnToolGateway {
            decision: Some(allowed_decision(audit_token)),
            isolation: Some(IsolationConfig::child_panics()),
            mcp_target: Some(McpToolTarget {
                agent_id: "agent-loop".into(),
                server_id: "github".into(),
            }),
            mcp_grants: Some(grants),
            mcp_transport: None,
            transport_invoke_probe: None,
            dm_persist_store: None,
            group_canal_thread_id: None,
            stdio_wake_token: None,
        }),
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
        mcp_tool_result_max_chars: None,
        debug_turn_id: None,
        shell_exec: None,
    };

    let (_outcome, events) = run_turn_collect(&bus, Some(&mut gateway), request).await;

    assert_tool_refused_on_bus(
        &events,
        "conv-tool-miss",
        &request_tool,
        "mcp_not_granted",
        TOOL_REFUSED_RULE_MCP_NOT_GRANTED,
    );
    assert!(
        gateway.trace().audit_recorded,
        "grant miss must audit before refuse"
    );
    assert_eq!(
        gateway.trace().last_audit_token.as_deref(),
        Some(audit_token)
    );
    assert!(
        gateway.trace().audit_before_refuse,
        "grant miss must complete audit before tool.refused"
    );
    assert!(
        !gateway.trace().worker_isolation_attempted,
        "grant miss must not spawn isolation worker"
    );
    assert!(
        !gateway.trace().executed,
        "grant miss must not execute tool body"
    );
    assert_no_tool_start_or_end(&events);
    assert_no_secret_material(&events, TEST_BYOK_SECRET);
}

/// #3 Deny decision → tool.refused policy_denied on bus with audit recorded.
#[tokio::test]
async fn tool_request_policy_denied_publishes_refusal_with_audit() {
    let bus = RuntimeEventBus::new();
    let mut gateway = Gateway::new();
    let request_tool = tool_call("call-loop-deny", "web_search");
    let audit_token = "audit-tok-loop-deny";

    let request = OneTurnRequest {
        conversation_id: "conv-tool-deny".into(),
        parent_message_id: "msg-user-deny".into(),
        user_text: "denied tool".into(),
        skill_instructions: None,
        compiled_chat_messages: compile_turn_messages(None, None, &[], "denied tool"),
        byok: Some(ByokCredentials::new("openrouter", TEST_BYOK_SECRET)),
        llm: OneTurnLlmBackend::Stub(StubByokProvider::with_reply_and_tool(
            "denied",
            request_tool.clone(),
        )),
        tool_gateway: Some(OneTurnToolGateway {
            decision: Some(denied_decision(audit_token)),
            isolation: Some(IsolationConfig::child_panics()),
            mcp_target: None,
            mcp_grants: None,
            mcp_transport: None,
            transport_invoke_probe: None,
            dm_persist_store: None,
            group_canal_thread_id: None,
            stdio_wake_token: None,
        }),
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
        mcp_tool_result_max_chars: None,
        debug_turn_id: None,
        shell_exec: None,
    };

    let (_outcome, events) = run_turn_collect(&bus, Some(&mut gateway), request).await;

    assert_tool_refused_on_bus(
        &events,
        "conv-tool-deny",
        &request_tool,
        "policy_denied",
        TOOL_REFUSED_RULE_POLICY_DENIED,
    );
    assert!(
        gateway.trace().audit_recorded,
        "deny path must record audit before refuse"
    );
    assert_eq!(
        gateway.trace().last_audit_token.as_deref(),
        Some(audit_token)
    );
    assert!(
        gateway.trace().audit_before_refuse,
        "deny path must audit before tool.refused"
    );
    assert!(!gateway.trace().executed, "deny path must not execute");
    assert!(
        !gateway.trace().worker_isolation_attempted,
        "deny path must not run worker"
    );
    assert_no_tool_start_or_end(&events);
    assert_no_secret_material(&events, TEST_BYOK_SECRET);
}

/// #4 BYOK secret never appears on bus events when a tool is requested.
#[tokio::test]
async fn byok_secret_never_on_bus_when_tool_gateway_runs() {
    let bus = RuntimeEventBus::new();
    let mut gateway = Gateway::new();
    let request_tool = tool_call("call-loop-secret", "bash");

    let request = OneTurnRequest {
        conversation_id: "conv-tool-secret".into(),
        parent_message_id: "msg-user-secret".into(),
        user_text: "run".into(),
        skill_instructions: None,
        compiled_chat_messages: compile_turn_messages(None, None, &[], "run"),
        byok: Some(ByokCredentials::new("openrouter", TEST_BYOK_SECRET)),
        llm: OneTurnLlmBackend::Stub(StubByokProvider::with_reply_and_tool("ok", request_tool)),
        tool_gateway: Some(OneTurnToolGateway {
            decision: Some(allowed_decision("audit-tok-secret")),
            isolation: None,
            mcp_target: None,
            mcp_grants: None,
            mcp_transport: None,
            transport_invoke_probe: None,
            dm_persist_store: None,
            group_canal_thread_id: None,
            stdio_wake_token: None,
        }),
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
        mcp_tool_result_max_chars: None,
        debug_turn_id: None,
        shell_exec: None,
    };

    let (_outcome, events) = run_turn_collect(&bus, Some(&mut gateway), request).await;

    assert_no_secret_material(&events, TEST_BYOK_SECRET);
    assert!(
        gateway.trace().audit_recorded,
        "tool gateway path must still audit on allow"
    );
}
