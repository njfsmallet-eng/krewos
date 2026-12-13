//! `POST /api/turns` real-turn smoke with catalog stdio MCP transport.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use krewos_events::RuntimeEvent;
use krewos_runtime::{
    McpClientSettings, McpServerEndpoint, McpTransportClient, PostTurnBody, ResolvedMcpServer,
    RuntimeApiState, RuntimeEventBus, RuntimeSettings, TOOL_REFUSED_RULE_TOOL_NOT_OFFERED,
    ToolCallRequest, TurnIngressResult,
    agent_loop::{ByokCredentials, StubByokProvider},
    app_router, events_test_router_state, run_turn_ingress, runtime_api_state_from_settings,
    store_api_test_router,
};
use leptos::config::get_configuration;
use serde_json::json;
use tower::ServiceExt;

const TURNS_PATH: &str = "/api/turns";
const SSE_PATH: &str = "/api/events";

const TEST_SERVER_BYOK_SECRET: &str = "krewos-red-byok-secret-not-real-openrouter-key";
const TEST_MCP_SERVER_SECRET: &str = "krewos-red-mcp-ingress-secret-not-on-bus";

const AGENT_ID: &str = "agent-ingress-mcp-red";
const FIXTURE_TOOL_NAME: &str = "fixture_echo";

const FORBIDDEN_PARALLEL_MCP_HTTP_PATHS: &[&str] = &[
    "/api/mcp",
    "/api/mcp/invoke",
    "/api/mcp/tools/call",
    "/api/mcp/tools/list",
    "/api/tools/mcp",
];

const PLAIN_BYOK_TURN_MESSAGE: &str = "hello byok turn without mcp fixture";

fn fixture_script_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn connect_stdio_catalog_for_script(
    script: &str,
    approved_tools: Option<Vec<String>>,
    extra_env: HashMap<String, String>,
) -> Arc<McpTransportClient> {
    let path = fixture_script_path(script);
    let endpoint = McpServerEndpoint::Stdio {
        command: if cfg!(windows) { "python" } else { "python3" }.into(),
        args: vec![path.to_string_lossy().into_owned()],
        env: extra_env,
    };
    Arc::new(
        McpTransportClient::connect_catalog(
            vec![ResolvedMcpServer {
                name: "local-fixtures".into(),
                approved_tools,
                endpoint,
            }],
            McpClientSettings::default(),
        )
        .expect("connect stdio catalog"),
    )
}

fn mcp_catalog_test_state(client: Arc<McpTransportClient>, tool_name: &str) -> RuntimeApiState {
    let stub = StubByokProvider::with_sequential_replies_and_tool_batches(
        vec!["calling mcp".into(), "assistant-red-reply".into()],
        vec![
            vec![ToolCallRequest {
                call_id: "call-ingress-mcp-stdio".into(),
                tool_name: tool_name.into(),
                arguments: json!({ "message": "hello-mcp-ingress" }),
            }],
            vec![],
        ],
    );
    RuntimeApiState::with_server_byok_stub_llm(
        RuntimeEventBus::new(),
        ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET),
    )
    .with_ingress_stub_sequential_provider(stub)
    .with_mcp_transport_client(Some(client))
}

fn turn_body(agent_id: &str, message: &str) -> serde_json::Value {
    json!({
        "agent_id": agent_id,
        "message": message,
    })
}

fn wire_type(event: &RuntimeEvent) -> &'static str {
    event.wire_type()
}

fn assert_post_turn_body_contract(body: &serde_json::Value) {
    let parsed: PostTurnBody = serde_json::from_value(body.clone())
        .expect("PostTurnBody must deserialize agent_id + message");
    assert_eq!(parsed.agent_id.as_deref(), Some(AGENT_ID));
    assert!(
        !body.as_object().expect("object").contains_key("mcp")
            && !body.as_object().unwrap().contains_key("api_key"),
        "POST /api/turns must not accept MCP secrets or BYOK in JSON body"
    );
}

fn assert_no_secret_material(text: &str, secret: &str, context: &str) {
    assert!(
        !text.contains(secret),
        "{context} must not contain MCP/BYOK sentinel {:?}",
        secret
    );
    let lower = text.to_ascii_lowercase();
    assert!(
        !lower.contains("authorization") && !lower.contains("bearer"),
        "{context} must not leak credential-shaped headers, got: {text}"
    );
}

async fn open_sse_stream(app: &axum::Router) -> axum::http::Response<Body> {
    app.clone()
        .oneshot(
            Request::builder()
                .uri(SSE_PATH)
                .body(Body::empty())
                .expect("sse request"),
        )
        .await
        .expect("sse response")
}

async fn request_path(
    app: &axum::Router,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> axum::http::Response<Body> {
    let mut builder = Request::builder().method(method).uri(path);
    if body.is_some() {
        builder = builder.header(axum::http::header::CONTENT_TYPE, "application/json");
    }
    let body = match body {
        Some(text) => Body::from(text.to_string()),
        None => Body::empty(),
    };
    app.clone()
        .oneshot(builder.body(body).expect("request"))
        .await
        .expect("response")
}

async fn post_turn(app: &axum::Router, body: serde_json::Value) -> axum::http::Response<Body> {
    app.clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(TURNS_PATH)
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .expect("post /api/turns request"),
        )
        .await
        .expect("post /api/turns response")
}

async fn read_sse_events(
    response: &mut axum::http::Response<Body>,
    max_events: usize,
    timeout: Duration,
) -> Vec<RuntimeEvent> {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut raw = String::new();
    let mut events = Vec::new();
    while events.len() < max_events && tokio::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let next = tokio::time::timeout(
            remaining.min(Duration::from_millis(250)),
            response.body_mut().frame(),
        )
        .await;
        match next {
            Ok(Some(Ok(frame))) => {
                if let Ok(data) = frame.into_data() {
                    raw.push_str(&String::from_utf8_lossy(&data));
                    while let Some(data_line) = pop_next_sse_data(&mut raw) {
                        if let Ok(ev) = serde_json::from_str::<RuntimeEvent>(&data_line) {
                            events.push(ev);
                        }
                    }
                }
            }
            Ok(Some(Err(_))) | Ok(None) => break,
            Err(_) if !events.is_empty() => break,
            Err(_) => continue,
        }
    }
    events
}

fn pop_next_sse_data(buffer: &mut String) -> Option<String> {
    while let Some(sep) = buffer.find("\n\n") {
        let block = buffer[..sep].to_string();
        buffer.drain(..sep + 2);
        for line in block.lines() {
            if let Some(data) = line.strip_prefix("data: ") {
                return Some(data.to_string());
            }
        }
    }
    None
}

fn post_turn_body_struct(message: &str) -> PostTurnBody {
    PostTurnBody {
        agent_id: Some(AGENT_ID.into()),
        message: message.into(),
        thread_id: None,
        skill_id: None,
        attachment_ids: Vec::new(),
    }
}

fn assert_default_one_turn_sse_preamble(events: &[RuntimeEvent]) {
    assert!(
        events.iter().any(|e| wire_type(e) == "agent.status"),
        "default ingress must still publish agent.status on SSE before MCP tool events, got: {events:?}"
    );
    assert!(
        events.iter().any(|e| wire_type(e) == "message.delta"),
        "default ingress must still publish assistant message.delta on the same turn/SSE stream, got: {events:?}"
    );
}

fn assert_standard_completed_post_turn_response(body_text: &str) {
    let parsed: serde_json::Value =
        serde_json::from_str(body_text).expect("POST /api/turns JSON body");
    let assistant_id = parsed
        .get("assistant_message_id")
        .and_then(|v| v.as_str())
        .or_else(|| {
            parsed
                .get("completed")
                .and_then(|c| c.get("assistant_message_id"))
                .and_then(|v| v.as_str())
        });
    let assistant_id = assistant_id.expect("completed.assistant_message_id");
    assert!(
        assistant_id.starts_with("msg-") || assistant_id.starts_with("turn-msg-"),
        "MCP real turn must return a generated assistant message id, got: {assistant_id}"
    );
}

fn assert_no_tool_bus_events(events: &[RuntimeEvent]) {
    for event in events {
        let ty = wire_type(event);
        assert!(
            ty != "tool.refused" && ty != "tool.start" && ty != "tool.end",
            "non-MCP BYOK turn must not emit phantom tool bus events, got: {events:?}"
        );
    }
}

async fn assert_parallel_mcp_routes_are_not_registered(app: &axum::Router) {
    for path in FORBIDDEN_PARALLEL_MCP_HTTP_PATHS {
        for method in ["GET", "POST"] {
            let response = request_path(app, method, path, Some("{}")).await;
            assert_eq!(
                response.status(),
                StatusCode::NOT_FOUND,
                "{method} {path} must not be a registered parallel MCP HTTP route (expected 404), got {}",
                response.status()
            );
        }
    }
}

#[tokio::test]
async fn post_turn_without_mcp_byok_turn_regresses_no_tool_bus_events() {
    let state = RuntimeApiState::with_server_byok_stub_llm(
        RuntimeEventBus::new(),
        ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET),
    );
    let app = events_test_router_state(state);

    let mut sse = open_sse_stream(&app).await;
    assert_eq!(sse.status(), StatusCode::OK);

    let post_response = post_turn(&app, turn_body(AGENT_ID, PLAIN_BYOK_TURN_MESSAGE)).await;
    assert_eq!(post_response.status(), StatusCode::OK);
    assert_standard_completed_post_turn_response(&read_body_string(post_response).await);

    let events = read_sse_events(&mut sse, 4, Duration::from_secs(2)).await;
    assert_default_one_turn_sse_preamble(&events);
    assert_no_tool_bus_events(&events);
}

#[tokio::test]
async fn store_api_test_router_has_no_parallel_mcp_http_routes() {
    let state = RuntimeApiState::with_server_byok_stub_llm(
        RuntimeEventBus::new(),
        ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET),
    );
    let app = store_api_test_router(state);
    assert_parallel_mcp_routes_are_not_registered(&app).await;
}

#[tokio::test]
async fn app_router_has_no_parallel_mcp_http_routes() {
    let leptos_options = get_configuration(None)
        .expect("leptos configuration")
        .leptos_options;
    let app = app_router(leptos_options, RuntimeApiState::new(RuntimeEventBus::new()));
    assert_parallel_mcp_routes_are_not_registered(&app).await;
}

#[tokio::test]
async fn runtime_api_state_without_catalog_has_no_involuntary_mcp_ingress() {
    let state = runtime_api_state_from_settings(RuntimeEventBus::new(), RuntimeSettings::default());
    assert!(state.mcp_transport_client().is_none());

    let plain = RuntimeApiState::with_server_byok_stub_llm(
        RuntimeEventBus::new(),
        ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET),
    );
    let app = events_test_router_state(plain);
    let mut sse = open_sse_stream(&app).await;
    let post_response = post_turn(&app, turn_body(AGENT_ID, PLAIN_BYOK_TURN_MESSAGE)).await;
    assert_eq!(post_response.status(), StatusCode::OK);
    assert_standard_completed_post_turn_response(&read_body_string(post_response).await);
    let events = read_sse_events(&mut sse, 4, Duration::from_secs(2)).await;
    assert_default_one_turn_sse_preamble(&events);
    assert_no_tool_bus_events(&events);
}

#[tokio::test]
async fn run_turn_ingress_direct_call_executes_catalog_mcp_tool() {
    let client = connect_stdio_catalog_for_script("mcp_list_tools_stdio.py", None, HashMap::new());
    let state = mcp_catalog_test_state(client, FIXTURE_TOOL_NAME);
    let body = post_turn_body_struct("run catalog tool");

    let result = run_turn_ingress(&state, body).await;
    assert!(
        matches!(result, TurnIngressResult::Ok(_)),
        "MCP must use run_turn_ingress default path"
    );
}

#[tokio::test]
async fn post_turn_mcp_catalog_stdio_emits_tool_start_then_end_on_sse() {
    let client = connect_stdio_catalog_for_script("mcp_list_tools_stdio.py", None, HashMap::new());
    let app = events_test_router_state(mcp_catalog_test_state(client, FIXTURE_TOOL_NAME));

    let mut sse = open_sse_stream(&app).await;
    assert_eq!(sse.status(), StatusCode::OK);

    let post_body = turn_body(AGENT_ID, "run catalog tool");
    assert_post_turn_body_contract(&post_body);

    let post_response = post_turn(&app, post_body).await;
    assert_eq!(post_response.status(), StatusCode::OK);
    assert_standard_completed_post_turn_response(&read_body_string(post_response).await);

    let events = read_sse_events(&mut sse, 8, Duration::from_secs(3)).await;
    assert_default_one_turn_sse_preamble(&events);
    let start_idx = events
        .iter()
        .position(|e| matches!(e, RuntimeEvent::ToolStart(s) if s.tool_name == FIXTURE_TOOL_NAME))
        .expect("tool.start");
    let end_idx = events
        .iter()
        .position(|e| matches!(e, RuntimeEvent::ToolEnd(e) if e.ok))
        .expect("tool.end");
    assert!(start_idx < end_idx);
    assert!(!events.iter().any(|e| wire_type(e) == "tool.refused"));
}

#[tokio::test]
async fn post_turn_mcp_unapproved_tool_emits_tool_refused_not_offered() {
    let client = connect_stdio_catalog_for_script(
        "mcp_list_tools_stdio.py",
        Some(vec!["other_allowed_tool".into()]),
        HashMap::new(),
    );
    let app = events_test_router_state(mcp_catalog_test_state(client, FIXTURE_TOOL_NAME));

    let mut sse = open_sse_stream(&app).await;
    assert_eq!(sse.status(), StatusCode::OK);

    let post_response = post_turn(&app, turn_body(AGENT_ID, "run unapproved tool")).await;
    assert_eq!(post_response.status(), StatusCode::OK);
    assert_standard_completed_post_turn_response(&read_body_string(post_response).await);

    let events = read_sse_events(&mut sse, 8, Duration::from_secs(3)).await;
    assert_default_one_turn_sse_preamble(&events);
    let refused = events.iter().find(|e| {
        matches!(
            e,
            RuntimeEvent::ToolRefused(r)
                if r.reason == "tool_not_offered"
                    && r.rule_id == TOOL_REFUSED_RULE_TOOL_NOT_OFFERED
        )
    });
    assert!(
        refused.is_some(),
        "unapproved MCP tool must emit tool.refused (gateway.tool_not_offered), got: {events:?}"
    );
    assert!(!events.iter().any(|e| wire_type(e) == "tool.start"));
}

#[tokio::test]
async fn post_turn_mcp_stdio_server_down_emits_failed_tool_end_on_sse() {
    let client =
        connect_stdio_catalog_for_script("mcp_server_down_on_call_stdio.py", None, HashMap::new());
    let app = events_test_router_state(mcp_catalog_test_state(client, FIXTURE_TOOL_NAME));

    let mut sse = open_sse_stream(&app).await;
    assert_eq!(sse.status(), StatusCode::OK);

    let post_response = post_turn(&app, turn_body(AGENT_ID, "server down")).await;
    assert_eq!(post_response.status(), StatusCode::OK);
    assert_standard_completed_post_turn_response(&read_body_string(post_response).await);

    let events = read_sse_events(&mut sse, 8, Duration::from_secs(3)).await;
    assert_default_one_turn_sse_preamble(&events);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, RuntimeEvent::ToolStart(_)))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, RuntimeEvent::ToolEnd(end) if !end.ok))
    );
    assert!(!events.iter().any(|e| wire_type(e) == "tool.refused"));
}

#[tokio::test]
async fn post_turn_mcp_stdio_secrets_never_on_response_or_sse_bus() {
    let client = connect_stdio_catalog_for_script(
        "mcp_list_tools_stdio.py",
        None,
        HashMap::from([("MCP_TEST_SECRET".into(), TEST_MCP_SERVER_SECRET.into())]),
    );
    let app = events_test_router_state(mcp_catalog_test_state(client, FIXTURE_TOOL_NAME));

    let mut sse = open_sse_stream(&app).await;
    assert_eq!(sse.status(), StatusCode::OK);

    let post_response = post_turn(&app, turn_body(AGENT_ID, "secret probe")).await;
    assert_eq!(post_response.status(), StatusCode::OK);

    for (name, value) in post_response.headers().iter() {
        let value = value.to_str().unwrap_or("<non-utf8>");
        assert_no_secret_material(value, TEST_MCP_SERVER_SECRET, &format!("header {name}"));
        assert_no_secret_material(value, TEST_SERVER_BYOK_SECRET, &format!("header {name}"));
    }

    let body_text = read_body_string(post_response).await;
    assert_standard_completed_post_turn_response(&body_text);
    assert_no_secret_material(&body_text, TEST_MCP_SERVER_SECRET, "response body");
    assert_no_secret_material(&body_text, TEST_SERVER_BYOK_SECRET, "response body");

    let events = read_sse_events(&mut sse, 8, Duration::from_secs(3)).await;
    for event in &events {
        let wire = serde_json::to_string(event).expect("RuntimeEvent JSON");
        assert_no_secret_material(&wire, TEST_MCP_SERVER_SECRET, "SSE wire");
        assert_no_secret_material(&wire, TEST_SERVER_BYOK_SECRET, "SSE wire");
    }
    assert!(events.iter().any(|e| wire_type(e) == "tool.end"));
}

async fn read_body_string(response: axum::http::Response<Body>) -> String {
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body collect")
        .to_bytes();
    String::from_utf8_lossy(&bytes).into_owned()
}
