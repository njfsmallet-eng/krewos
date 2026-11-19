//! MCP transport client: stdio connect/list/call (Python fixtures) and streamable HTTP
//! connect/list against the spec-compliant rmcp fixture (`support/rmcp_http_fixture.rs`).
//!
//! **Regression:** `invoke_without_grant_returns_not_granted` lives in the `mcp_transport` unit tests.
//!
//! No new `RuntimeEvent` discriminants; gateway grant-miss `tool.refused` stays in `gateway.rs`.

use crate::rmcp_http_fixture;

use std::path::PathBuf;

use krewos_events::RuntimeEvent;
use krewos_runtime::{
    McpGrantTable, McpInvokeOutcome, McpServerEndpoint, McpServerSecret, McpToolTarget,
    McpTransportClient, StdioWakeToken, ToolCallRequest,
};
use rmcp_http_fixture::spawn_rmcp_http_fixture;
use serde_json::{Value, json};

/// Sentinel mimicking a stored MCP server secret — must never leak to bus JSON or Debug.
const TEST_MCP_SERVER_SECRET: &str = "krewos-red-mcp-transport-secret-not-on-bus";

/// Tool name advertised by `tests/fixtures/mcp_list_tools_stdio.py`.
const FIXTURE_TOOL_NAME: &str = "fixture_echo";

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn python_bin() -> String {
    if cfg!(windows) { "python" } else { "python3" }.into()
}

fn stdio_fixture_endpoint(script: &str) -> McpServerEndpoint {
    let path = fixture_path(script);
    McpServerEndpoint::Stdio {
        command: python_bin(),
        args: vec![path.to_string_lossy().into_owned()],
        env: std::collections::HashMap::new(),
    }
}

fn sample_mcp_request(call_id: &str) -> ToolCallRequest {
    ToolCallRequest {
        call_id: call_id.into(),
        tool_name: FIXTURE_TOOL_NAME.into(),
        arguments: json!({ "message": "hello-mcp" }),
    }
}

fn sample_mcp_target() -> McpToolTarget {
    McpToolTarget {
        agent_id: "agent-transport-red".into(),
        server_id: "fixture-server".into(),
    }
}

fn assert_no_secret_material(events: &[RuntimeEvent], secret: &str) {
    for event in events {
        let wire = serde_json::to_string(event).expect("RuntimeEvent JSON");
        assert!(
            !wire.contains(secret),
            "bus event must not contain MCP server secret material, got wire: {wire}"
        );
        let debug = format!("{event:?}");
        assert!(
            !debug.contains(secret),
            "Debug of bus event must not contain MCP server secret, got: {debug}"
        );
    }
}

async fn invoke_granted_outcome(
    client: &McpTransportClient,
    grants: &McpGrantTable,
    target: &McpToolTarget,
    request: &ToolCallRequest,
    stdio_wake: Option<StdioWakeToken>,
) -> McpInvokeOutcome {
    client
        .invoke_granted(grants, target, request, stdio_wake)
        .await
        .expect("invoke granted")
}

fn assert_outcome_carries_end_only(outcome: &McpInvokeOutcome, call_id: &str) {
    assert_eq!(
        outcome.bus_events.len(),
        1,
        "transport outcome must carry tool.end only, got: {:?}",
        outcome.bus_events
    );
    match &outcome.bus_events[0] {
        RuntimeEvent::ToolEnd(end) => assert_eq!(end.call_id, call_id),
        other => panic!("expected tool.end in outcome, got {other:?}"),
    }
}

fn assert_failed_tool_end_in_outcome(outcome: &McpInvokeOutcome, call_id: &str) {
    assert_outcome_carries_end_only(outcome, call_id);
    let end = match &outcome.bus_events[0] {
        RuntimeEvent::ToolEnd(end) => end,
        other => panic!("expected tool.end, got {other:?}"),
    };
    assert!(!end.ok);
    let wire: Value = serde_json::to_value(RuntimeEvent::ToolEnd(end.clone())).expect("serde");
    assert_eq!(wire.get("type").and_then(|v| v.as_str()), Some("tool.end"));
}

/// #1 RED: stdio connect + `tools/list` against the Python MCP fixture.
#[test]
fn connect_stdio_lists_fixture_tools() {
    let client =
        McpTransportClient::connect(stdio_fixture_endpoint("mcp_list_tools_stdio.py"), None)
            .expect("stdio MCP connect should succeed against the list-tools fixture");

    let tools = client.list_tools();

    assert!(
        tools.iter().any(|t| t.name == FIXTURE_TOOL_NAME),
        "list_tools must include fixture tool {FIXTURE_TOOL_NAME}, got: {tools:?}"
    );
}

#[test]
fn openai_tools_wire_forwards_mcp_input_schema() {
    let client =
        McpTransportClient::connect(stdio_fixture_endpoint("mcp_read_page_stdio.py"), None)
            .expect("connect read_page fixture");
    let wire = client.openai_tools_wire().expect("openai tools wire");
    let tools = wire.as_array().expect("tools array");
    let read_page = tools
        .iter()
        .find(|t| t.pointer("/function/name").and_then(|v| v.as_str()) == Some("read_page"))
        .expect("read_page tool");
    assert_eq!(
        read_page
            .pointer("/function/parameters/properties/url/type")
            .and_then(|v| v.as_str()),
        Some("string")
    );
}

/// #1 HTTP connect + `tools/list` against the rmcp streamable HTTP fixture (session + SSE).
#[test]
fn connect_http_lists_fixture_tools() {
    let fixture = spawn_rmcp_http_fixture("http", &[], &[]);

    let client = McpTransportClient::connect(
        McpServerEndpoint::Remote {
            url: fixture.url.clone(),
            headers: std::collections::HashMap::new(),
        },
        Some(McpServerSecret::new(TEST_MCP_SERVER_SECRET)),
    )
    .expect("HTTP MCP connect should succeed against the rmcp fixture");

    let tools = client.list_tools();

    assert!(
        tools.iter().any(|t| t.name == FIXTURE_TOOL_NAME),
        "HTTP list_tools must include {FIXTURE_TOOL_NAME}, got: {tools:?}"
    );
}

/// #2 RED: grant-hit invoke publishes `tool.start` → `tool.end` on the transport bus path.
#[tokio::test]
async fn grant_hit_invoke_emits_tool_start_then_end_via_transport() {
    let client = McpTransportClient::connect(
        stdio_fixture_endpoint("mcp_list_tools_stdio.py"),
        Some(McpServerSecret::new(TEST_MCP_SERVER_SECRET)),
    )
    .expect("connect for grant-hit invoke");

    let mut grants = McpGrantTable::new();
    let target = sample_mcp_target();
    grants.grant(
        target.agent_id.as_str(),
        target.server_id.as_str(),
        FIXTURE_TOOL_NAME,
    );

    let request = sample_mcp_request("call-mcp-transport-grant-hit");
    let outcome = invoke_granted_outcome(&client, &grants, &target, &request, None).await;

    assert_outcome_carries_end_only(&outcome, &request.call_id);
    let end = outcome
        .bus_events
        .iter()
        .find_map(|e| match e {
            RuntimeEvent::ToolEnd(end) if end.call_id == request.call_id => Some(end),
            _ => None,
        })
        .expect("tool.end");
    assert!(
        end.ok,
        "healthy fixture invoke should end with ok: true, got: {end:?}"
    );
}

/// #3 RED: server dies on `tools/call` → failed `tool.end` only (never `tool.refused`).
#[tokio::test]
async fn invoke_server_down_emits_tool_end_failure_not_refused() {
    let client = McpTransportClient::connect(
        stdio_fixture_endpoint("mcp_server_down_on_call_stdio.py"),
        None,
    )
    .expect("connect for server-down invoke fixture");

    let mut grants = McpGrantTable::new();
    let target = sample_mcp_target();
    grants.grant(
        target.agent_id.as_str(),
        target.server_id.as_str(),
        FIXTURE_TOOL_NAME,
    );

    let request = sample_mcp_request("call-mcp-transport-server-down");
    let outcome = invoke_granted_outcome(&client, &grants, &target, &request, None).await;

    assert_failed_tool_end_in_outcome(&outcome, &request.call_id);
}

/// #4 RED: MCP server secret never appears on transport bus events (grant-hit path).
#[tokio::test]
async fn mcp_server_secret_never_on_transport_bus_events() {
    let secret = McpServerSecret::new(TEST_MCP_SERVER_SECRET);
    let debug = format!("{secret:?}");
    assert!(
        !debug.contains(TEST_MCP_SERVER_SECRET),
        "McpServerSecret Debug must redact, got: {debug}"
    );

    let client = McpTransportClient::connect(
        stdio_fixture_endpoint("mcp_list_tools_stdio.py"),
        Some(secret),
    )
    .expect("connect with secret");

    let mut grants = McpGrantTable::new();
    let target = sample_mcp_target();
    grants.grant(
        target.agent_id.as_str(),
        target.server_id.as_str(),
        FIXTURE_TOOL_NAME,
    );

    let request = sample_mcp_request("call-mcp-secret-redaction");
    let outcome = invoke_granted_outcome(&client, &grants, &target, &request, None).await;

    assert_no_secret_material(&outcome.bus_events, TEST_MCP_SERVER_SECRET);
}

/// Stdio MCP server dies on `tools/call`; the next call respawns and succeeds.
#[tokio::test]
async fn stdio_restarts_after_server_dies_on_call() {
    let counter = crate::test_temp_dir().join(format!(
        "krewos_die_first_call_client_{}",
        std::process::id()
    ));
    let _ = std::fs::write(&counter, "0");
    let script = fixture_path("mcp_die_first_call_stdio.py");
    let endpoint = McpServerEndpoint::Stdio {
        command: python_bin(),
        args: vec![
            script.to_string_lossy().into_owned(),
            counter.to_string_lossy().into_owned(),
        ],
        env: std::collections::HashMap::new(),
    };
    let client =
        McpTransportClient::connect(endpoint, None).expect("connect die-first-call fixture");

    let mut grants = McpGrantTable::new();
    let target = sample_mcp_target();
    grants.grant(
        target.agent_id.as_str(),
        target.server_id.as_str(),
        FIXTURE_TOOL_NAME,
    );

    let request = sample_mcp_request("call-mcp-stdio-restart-first");
    let first = invoke_granted_outcome(&client, &grants, &target, &request, None).await;
    assert_failed_tool_end_in_outcome(&first, &request.call_id);
    let first_end = first
        .bus_events
        .iter()
        .find_map(|e| match e {
            RuntimeEvent::ToolEnd(end) if end.call_id == request.call_id => Some(end),
            _ => None,
        })
        .expect("tool.end");
    assert_eq!(
        first_end.result.get("detail"),
        Some(&json!("transport_closed"))
    );

    let request2 = sample_mcp_request("call-mcp-stdio-restart-second");
    let wake = client.begin_stdio_wake();
    let second = invoke_granted_outcome(&client, &grants, &target, &request2, Some(wake)).await;
    assert_outcome_carries_end_only(&second, &request2.call_id);
    let second_end = second
        .bus_events
        .iter()
        .find_map(|e| match e {
            RuntimeEvent::ToolEnd(end) if end.call_id == request2.call_id => Some(end),
            _ => None,
        })
        .expect("tool.end");
    assert!(
        second_end.ok,
        "second call should succeed after stdio restart, got: {second_end:?}"
    );
    let _ = std::fs::remove_file(counter);
}
