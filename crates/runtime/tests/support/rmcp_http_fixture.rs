//! Spec-compliant streamable HTTP MCP fixture built on the official rmcp server SDK.
//!
//! Sessions (`Mcp-Session-Id`) and SSE-framed POST responses come from rmcp itself, so the
//! client under test cannot pass by relying on a lenient hand-written fixture.
//!
//! Tools: `clock` (`"<label>-<timezone>"`), `fixture_echo` (echoes `message`), `slow` (sleeps 30 s),
//! plus any extra names passed to [`spawn_rmcp_http_fixture`].

#![allow(dead_code)]

use std::net::TcpListener;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ListToolsResult,
    PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler};
use serde_json::{Map, Value, json};
use tokio::sync::oneshot;

#[derive(Clone)]
struct FixtureServer {
    label: Arc<str>,
    extra_tools: Arc<Vec<String>>,
}

fn object_schema() -> Arc<Map<String, Value>> {
    let Value::Object(map) = json!({ "type": "object" }) else {
        unreachable!("literal is an object")
    };
    Arc::new(map)
}

fn text_result(text: impl Into<String>) -> CallToolResponse {
    CallToolResult::success(vec![ContentBlock::text(text.into())]).into()
}

impl ServerHandler for FixtureServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        let mut tools = vec![
            Tool::new("clock", "fixture clock", object_schema()),
            Tool::new("fixture_echo", "fixture echo", object_schema()),
            Tool::new("slow", "never answers in time", object_schema()),
        ];
        for name in self.extra_tools.iter() {
            let schema = if name == "brave_llm_context" {
                let Value::Object(schema) = json!({ "type":"object", "properties": { "query":{"type":"string"}, "api-version":{"type":"string"}, "count":{"type":"integer"} }, "required":["query"] })
                else {
                    unreachable!("literal object")
                };
                Arc::new(schema)
            } else {
                object_schema()
            };
            tools.push(Tool::new(name.clone(), "extra fixture tool", schema));
        }
        Ok(ListToolsResult {
            tools,
            ..Default::default()
        })
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let arg = |key: &str| {
            request
                .arguments
                .as_ref()
                .and_then(|args| args.get(key))
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string()
        };
        match request.name.as_ref() {
            "clock" => Ok(text_result(format!("{}-{}", self.label, arg("timezone")))),
            "fixture_echo" => Ok(text_result(arg("message"))),
            "brave_llm_context" => {
                let arguments = request.arguments.unwrap_or_default();
                if arguments.contains_key("api-version") {
                    Ok(
                        CallToolResult::error(vec![ContentBlock::text(
                            "404 API_VERSION_NOT_FOUND",
                        )])
                        .into(),
                    )
                } else {
                    Ok(text_result(Value::Object(arguments).to_string()))
                }
            }
            "slow" => {
                tokio::time::sleep(Duration::from_secs(30)).await;
                Ok(text_result("too late"))
            }
            other => Ok(text_result(format!("{}-{other}", self.label))),
        }
    }
}

/// Running fixture; dropping it shuts the server down.
pub struct RmcpHttpFixture {
    pub url: String,
    pub port: u16,
    shutdown: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for RmcpHttpFixture {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Serve the fixture on `127.0.0.1:<ephemeral>/mcp`. `extra_hosts` extends the rmcp
/// DNS-rebinding allowlist (e.g. a fake hostname reached through an HTTP proxy).
pub fn spawn_rmcp_http_fixture(
    label: &str,
    extra_tools: &[&str],
    extra_hosts: &[&str],
) -> RmcpHttpFixture {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.set_nonblocking(true).expect("set_nonblocking");
    let port = listener.local_addr().expect("local_addr").port();
    let server = FixtureServer {
        label: label.into(),
        extra_tools: Arc::new(extra_tools.iter().map(|s| s.to_string()).collect()),
    };
    let mut hosts: Vec<String> = vec!["localhost".into(), "127.0.0.1".into()];
    hosts.extend(extra_hosts.iter().map(|h| h.to_string()));
    let config = StreamableHttpServerConfig::default().with_allowed_hosts(hosts);
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let thread = std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().expect("fixture runtime");
        rt.block_on(async move {
            let service = StreamableHttpService::new(
                move || Ok(server.clone()),
                Arc::new(LocalSessionManager::default()),
                config,
            );
            let app = axum::Router::new().nest_service("/mcp", service);
            let listener = tokio::net::TcpListener::from_std(listener).expect("tokio listener");
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = shutdown_rx.await;
                })
                .await;
        });
    });
    std::thread::sleep(Duration::from_millis(50));
    RmcpHttpFixture {
        url: format!("http://127.0.0.1:{port}/mcp"),
        port,
        shutdown: Some(shutdown_tx),
        thread: Some(thread),
    }
}
