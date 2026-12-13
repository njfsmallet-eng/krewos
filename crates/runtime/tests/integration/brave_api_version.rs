//! Brave transport controls stay deployment-managed, including stale model tool calls.
use crate::rmcp_http_fixture as fixture;

use krewos_events::RuntimeEvent;
use krewos_runtime::{
    ResolvedMcpServer, ToolCallRequest,
    mcp_config::McpServerEndpoint,
    mcp_transport::{McpClientSettings, McpTransportClient},
};
use serde_json::json;
use std::collections::HashMap;

#[tokio::test]
async fn model_offer_and_real_mcp_wire_omit_model_api_version() {
    let server = fixture::spawn_rmcp_http_fixture("brave", &["brave_llm_context"], &[]);
    let client = McpTransportClient::connect_catalog(
        vec![ResolvedMcpServer {
            name: "brave".into(),
            approved_tools: None,
            endpoint: McpServerEndpoint::Remote {
                url: server.url.clone(),
                headers: HashMap::new(),
            },
        }],
        McpClientSettings::default(),
    )
    .expect("client");
    let wire = client.openai_tools_wire().expect("tool offer");
    let tool = wire
        .as_array()
        .expect("tools")
        .iter()
        .find(|tool| tool["function"]["name"] == "brave_llm_context")
        .expect("Brave");
    assert!(
        tool["function"]["parameters"]["properties"]
            .get("api-version")
            .is_none()
    );
    assert_eq!(
        tool["function"]["parameters"]["properties"]["query"],
        json!({"type":"string"})
    );
    let request = ToolCallRequest {
        call_id: "brave-stale".into(),
        tool_name: "brave_llm_context".into(),
        arguments: json!({"query":"iphone specifications", "api-version":"2026-10-16", "count":2}),
    };
    let result = client
        .invoke_tool(&request, None, None)
        .await
        .expect("MCP invocation");
    let end = result
        .bus_events
        .iter()
        .find_map(|event| match event {
            RuntimeEvent::ToolEnd(end) => Some(end),
            _ => None,
        })
        .expect("end");
    assert!(
        end.ok,
        "the fixture rejects any forwarded api-version: {:?}",
        end.result
    );
    let echoed: serde_json::Value =
        serde_json::from_str(end.result["text"].as_str().expect("text")).expect("echoed arguments");
    assert_eq!(echoed, json!({"query":"iphone specifications", "count":2}));
    assert_eq!(
        request.arguments["api-version"], "2026-10-16",
        "caller-owned arguments stay unchanged"
    );
}
