//! MCP grant model fail-closed via gateway (`mcp_grants` + `handle_mcp_tool_call`).

use krewos_events::RuntimeEvent;
use krewos_runtime::{
    Gateway, GatewayOutcome, IsolationConfig, McpGrantTable, McpToolTarget,
    TOOL_REFUSED_RULE_MCP_NOT_GRANTED, ToolCallRequest, ToolDecision, tool_refused_mcp_not_granted,
};
use serde_json::json;

fn mcp_request(call_id: &str, tool_name: &str) -> ToolCallRequest {
    ToolCallRequest {
        call_id: call_id.into(),
        tool_name: tool_name.into(),
        arguments: json!({ "query": "krewos" }),
    }
}

fn mcp_target(agent_id: &str, server_id: &str) -> McpToolTarget {
    McpToolTarget {
        agent_id: agent_id.into(),
        server_id: server_id.into(),
    }
}

fn allowed_decision(audit_token: &str) -> ToolDecision {
    ToolDecision {
        allowed: true,
        audit_token: audit_token.into(),
    }
}

fn assert_tool_refused_wire_shape(
    event: &RuntimeEvent,
    request: &ToolCallRequest,
    reason: &str,
    rule_id: &str,
) {
    let wire: serde_json::Value =
        serde_json::to_value(event).expect("tool.refused must serialize for SSE");
    assert_eq!(
        wire.get("type").and_then(|v| v.as_str()),
        Some("tool.refused"),
        "refuse must surface RuntimeEvent with wire type tool.refused"
    );
    assert_eq!(wire.get("reason").and_then(|v| v.as_str()), Some(reason));
    assert_eq!(wire.get("rule_id").and_then(|v| v.as_str()), Some(rule_id));
    assert_eq!(
        wire.get("call_id").and_then(|v| v.as_str()),
        Some(request.call_id.as_str())
    );
    assert_eq!(
        wire.get("tool_name").and_then(|v| v.as_str()),
        Some(request.tool_name.as_str())
    );
}

/// #1 Grant miss → full `tool.refused` wire, audit before refuse, no worker/isolation.
#[tokio::test]
async fn grant_miss_emits_tool_refused_without_worker() {
    let mut gateway = Gateway::new();
    let request = mcp_request("call-mcp-miss", "search_code");
    let target = mcp_target("agent-quinn", "github");
    let mut grants = McpGrantTable::new();
    grants.grant("agent-quinn", "github", "list_issues");
    let audit_token = "audit-tok-mcp-miss";
    let isolation = IsolationConfig::child_panics();

    let expected_event = RuntimeEvent::ToolRefused(tool_refused_mcp_not_granted(&request));

    let outcome = gateway
        .handle_mcp_tool_call(
            request.clone(),
            &target,
            &grants,
            Some(allowed_decision(audit_token)),
            Some(&isolation),
            None,
            None,
            None,
            None,
        )
        .await;

    assert_eq!(
        outcome,
        GatewayOutcome::Refused {
            reason: "mcp_not_granted",
            bus_event: expected_event.clone(),
        },
        "ungranted MCP tool must refuse via gateway with mcp.not_granted (fail-closed)"
    );
    assert!(
        gateway.trace().audit_recorded,
        "grant miss must follow deny-path ordering: decide → audit → refuse"
    );
    assert_eq!(
        gateway.trace().last_audit_token.as_deref(),
        Some(audit_token),
        "audit trail must store the decision audit_token before refuse"
    );
    assert!(
        gateway.trace().audit_before_refuse,
        "audit must complete before tool.refused on MCP grant miss"
    );
    assert!(
        !gateway.trace().audit_before_execute,
        "grant miss must not mark audit-before-execute"
    );
    assert!(
        !gateway.trace().executed,
        "execute must not run when grant is missing"
    );
    assert!(
        !gateway.trace().worker_isolation_attempted,
        "ungranted MCP tool must not spawn or run the isolation worker"
    );
    assert!(
        !gateway.trace().child_process_isolated,
        "grant miss must not call worker/isolation"
    );
    assert_eq!(
        gateway.bus_events(),
        std::slice::from_ref(&expected_event),
        "grant miss must emit tool.refused on the public bus"
    );
    assert_tool_refused_wire_shape(
        &expected_event,
        &request,
        "mcp_not_granted",
        TOOL_REFUSED_RULE_MCP_NOT_GRANTED,
    );
}

/// #3 Empty grant table → same fail-closed refuse as explicit miss.
#[tokio::test]
async fn empty_grants_table_is_grant_miss() {
    let mut gateway = Gateway::new();
    let request = mcp_request("call-mcp-empty-grants", "get_me");
    let target = mcp_target("agent-riley", "github");
    let grants = McpGrantTable::new();
    let audit_token = "audit-tok-empty-grants";
    let expected_event = RuntimeEvent::ToolRefused(tool_refused_mcp_not_granted(&request));

    let outcome = gateway
        .handle_mcp_tool_call(
            request.clone(),
            &target,
            &grants,
            Some(allowed_decision(audit_token)),
            Some(&IsolationConfig::child_panics()),
            None,
            None,
            None,
            None,
        )
        .await;

    assert_eq!(
        outcome,
        GatewayOutcome::Refused {
            reason: "mcp_not_granted",
            bus_event: expected_event.clone(),
        },
        "empty grant table must refuse via gateway with mcp.not_granted (fail-closed)"
    );
    assert!(
        gateway.trace().audit_recorded,
        "empty grants table must follow deny-path ordering: decide → audit → refuse"
    );
    assert_eq!(
        gateway.trace().last_audit_token.as_deref(),
        Some(audit_token),
        "audit trail must store the decision audit_token before refuse"
    );
    assert!(
        gateway.trace().audit_before_refuse,
        "audit must complete before tool.refused on empty grant table"
    );
    assert!(
        !gateway.trace().audit_before_execute,
        "empty grant table must not mark audit-before-execute"
    );
    assert!(
        !gateway.trace().executed,
        "execute must not run when grant table is empty"
    );
    assert!(
        !gateway.trace().worker_isolation_attempted,
        "empty grant table must not spawn or run the isolation worker"
    );
    assert!(
        !gateway.trace().child_process_isolated,
        "empty grant table must not call worker/isolation"
    );
    assert_eq!(
        gateway.bus_events(),
        std::slice::from_ref(&expected_event),
        "empty grant table must emit tool.refused on the public bus"
    );
    assert_tool_refused_wire_shape(
        &expected_event,
        &request,
        "mcp_not_granted",
        TOOL_REFUSED_RULE_MCP_NOT_GRANTED,
    );
}

/// #2 Grant hit → existing allow path: audit before isolated execute (unchanged from gateway today).
#[cfg(unix)]
#[tokio::test]
async fn grant_hit_allows_audit_before_isolated_execute() {
    let mut gateway = Gateway::new();
    let tool_name = "search_code";
    let request = mcp_request("call-mcp-hit", tool_name);
    let target = mcp_target("agent-hit", "github");
    let mut grants = McpGrantTable::new();
    grants.grant("agent-hit", "github", tool_name);
    let audit_token = "audit-tok-mcp-hit";

    let outcome = gateway
        .handle_mcp_tool_call(
            request.clone(),
            &target,
            &grants,
            Some(allowed_decision(audit_token)),
            Some(&IsolationConfig::child_panics()),
            None,
            None,
            None,
            None,
        )
        .await;

    assert!(
        matches!(outcome, GatewayOutcome::Executed { .. }),
        "granted MCP tool must execute after audit on allow path, got {outcome:?}"
    );
    assert!(
        gateway.trace().audit_recorded,
        "grant hit must record audit before execute"
    );
    assert_eq!(
        gateway.trace().last_audit_token.as_deref(),
        Some(audit_token)
    );
    assert!(
        gateway.trace().audit_before_worker_isolation,
        "grant hit must audit before isolated worker attempt"
    );
    assert!(
        gateway.trace().worker_isolation_attempted,
        "grant hit must run isolation worker after audit"
    );
    assert!(
        gateway.trace().audit_before_execute,
        "decide → audit → execute ordering must hold for grant hit"
    );
    assert!(
        gateway.trace().child_process_isolated,
        "grant hit with isolation config must run tool in child process"
    );
    assert!(
        gateway
            .bus_events()
            .iter()
            .all(|ev| { !matches!(ev, RuntimeEvent::ToolRefused(_)) }),
        "grant hit allow path must not emit tool.refused"
    );
}
