//! `POST /api/turns` MCP stdio fixture seam (stdio MVP only).
//!
//! GREEN must attach [`crate::agent_loop::OneTurnToolGateway`] on the **default** turn path inside
//! [`crate::turns::run_turn_ingress`] and call [`crate::run_one_turn`] with `Some(&mut Gateway)` —
//! Same ingress as BYOK turns (`post_turn` → `run_turn_ingress` → `run_one_turn`). No parallel MCP
//! HTTP route. Stdio [`McpTransportClient`] + grant table are server-settings/fixture inputs only.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;

use crate::agent_loop::{OneTurnToolGateway, StubByokProvider};
use crate::gateway::{ToolCallRequest, ToolDecision};
use crate::mcp_config::McpServerEndpoint;
use crate::mcp_grants::{McpGrantTable, McpToolTarget};
use crate::mcp_transport::{McpServerSecret, McpTransportClient, McpTransportError};

/// User message that requests one MCP tool call on the ingress path (stub LLM contract).
pub const INGRESS_MCP_TOOL_TURN_MESSAGE: &str = "krewos-red-ingress-mcp-tool-turn";

/// User message for server-down stdio fixture on the ingress MCP path.
pub const INGRESS_MCP_SERVER_DOWN_TURN_MESSAGE: &str = "krewos-red-ingress-mcp-server-down-turn";

/// Tool name advertised by `tests/fixtures/mcp_list_tools_stdio.py`.
pub const INGRESS_MCP_FIXTURE_TOOL_NAME: &str = "fixture_echo";

/// Default `server_id` aligned with web MCP server fixtures (`local-fixtures`).
pub const INGRESS_MCP_FIXTURE_SERVER_ID: &str = "local-fixtures";

/// Stable `call_id` for ingress MCP integration tests.
pub const INGRESS_MCP_TOOL_CALL_ID: &str = "call-ingress-mcp-stdio";

const INGRESS_STUB_ASSISTANT_REPLY: &str = "assistant-red-reply";

fn fixture_script_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn stdio_endpoint_for_script(script: &str) -> McpServerEndpoint {
    let path = fixture_script_path(script);
    McpServerEndpoint::Stdio {
        command: if cfg!(windows) { "python" } else { "python3" }.into(),
        args: vec![path.to_string_lossy().into_owned()],
        env: std::collections::HashMap::new(),
    }
}

/// Server-settings MCP stdio wiring for ingress integration tests (secrets never on bus).
#[derive(Clone)]
pub struct IngressMcpStdioFixture {
    pub trigger_message: String,
    pub agent_id: String,
    pub server_id: String,
    pub endpoint: McpServerEndpoint,
    pub secret: Option<McpServerSecret>,
    pub grants: McpGrantTable,
    pub tool_name: String,
    pub audit_token: String,
    /// Incremented only when ingress performs a real transport `tools/call` (GREEN).
    pub transport_invoke_probe: Arc<AtomicUsize>,
}

impl IngressMcpStdioFixture {
    pub fn transport_invoke_count(&self) -> usize {
        self.transport_invoke_probe.load(Ordering::SeqCst)
    }

    pub fn healthy_stdio_list_tools(
        agent_id: impl Into<String>,
        secret: Option<McpServerSecret>,
    ) -> Self {
        let agent_id = agent_id.into();
        let mut grants = McpGrantTable::new();
        grants.grant(
            agent_id.as_str(),
            INGRESS_MCP_FIXTURE_SERVER_ID,
            INGRESS_MCP_FIXTURE_TOOL_NAME,
        );
        Self {
            trigger_message: INGRESS_MCP_TOOL_TURN_MESSAGE.into(),
            agent_id,
            server_id: INGRESS_MCP_FIXTURE_SERVER_ID.into(),
            endpoint: stdio_endpoint_for_script("mcp_list_tools_stdio.py"),
            secret,
            grants,
            tool_name: INGRESS_MCP_FIXTURE_TOOL_NAME.into(),
            audit_token: "audit-tok-ingress-mcp-stdio".into(),
            transport_invoke_probe: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn server_down_stdio(agent_id: impl Into<String>) -> Self {
        let agent_id = agent_id.into();
        let mut grants = McpGrantTable::new();
        grants.grant(
            agent_id.as_str(),
            INGRESS_MCP_FIXTURE_SERVER_ID,
            INGRESS_MCP_FIXTURE_TOOL_NAME,
        );
        Self {
            trigger_message: INGRESS_MCP_SERVER_DOWN_TURN_MESSAGE.into(),
            agent_id,
            server_id: INGRESS_MCP_FIXTURE_SERVER_ID.into(),
            endpoint: stdio_endpoint_for_script("mcp_server_down_on_call_stdio.py"),
            secret: None,
            grants,
            tool_name: INGRESS_MCP_FIXTURE_TOOL_NAME.into(),
            audit_token: "audit-tok-ingress-mcp-server-down".into(),
            transport_invoke_probe: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Same as healthy fixture but grant table intentionally misses the tool (fail-closed).
    pub fn ungranted_stdio(agent_id: impl Into<String>) -> Self {
        let mut fixture = Self::healthy_stdio_list_tools(agent_id, None);
        fixture.grants = McpGrantTable::new();
        fixture.grants.grant(
            fixture.agent_id.as_str(),
            fixture.server_id.as_str(),
            "other_tool_not_fixture_echo",
        );
        fixture
    }
}

/// Whether this turn should opt into MCP tool handling on the default ingress path.
pub fn ingress_mcp_matches_turn(
    fixture: &IngressMcpStdioFixture,
    agent_id: &str,
    message: &str,
) -> bool {
    fixture.agent_id == agent_id && message.trim() == fixture.trigger_message
}

fn ingress_mcp_tool_call(tool_name: &str) -> ToolCallRequest {
    ToolCallRequest {
        call_id: INGRESS_MCP_TOOL_CALL_ID.into(),
        tool_name: tool_name.into(),
        arguments: json!({ "message": "hello-mcp-ingress" }),
    }
}

/// Build stub LLM + tool gateway + connected stdio transport for one ingress MCP turn.
pub fn build_ingress_mcp_turn(
    fixture: &IngressMcpStdioFixture,
) -> Result<(StubByokProvider, OneTurnToolGateway), McpTransportError> {
    let client = McpTransportClient::connect(fixture.endpoint.clone(), fixture.secret.clone())?;
    let tool_gateway = OneTurnToolGateway {
        decision: Some(ToolDecision {
            allowed: true,
            audit_token: fixture.audit_token.clone(),
        }),
        isolation: None,
        mcp_target: Some(McpToolTarget {
            agent_id: fixture.agent_id.clone(),
            server_id: fixture.server_id.clone(),
        }),
        mcp_grants: Some(fixture.grants.clone()),
        mcp_transport: Some(Arc::new(client)),
        transport_invoke_probe: Some(fixture.transport_invoke_probe.clone()),
        dm_persist_store: None,
        group_canal_thread_id: None,
        stdio_wake_token: None,
    };
    let llm = StubByokProvider::with_reply_and_tool(
        INGRESS_STUB_ASSISTANT_REPLY,
        ingress_mcp_tool_call(&fixture.tool_name),
    );
    Ok((llm, tool_gateway))
}
