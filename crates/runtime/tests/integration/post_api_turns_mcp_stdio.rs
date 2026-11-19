//! `POST /api/turns` real-turn smoke with stdio MCP fixture (MVP).
//!
//! **Default turn path only:** `post_turn` → [`run_turn_ingress`] → [`run_one_turn`] with
//! `Some(OneTurnToolGateway { … })` and `Some(&mut Gateway)` — not a parallel MCP HTTP route.
//! Same JSON ingress as BYOK turns (`agent_id` + `message`; server BYOK + stdio/grants on state).
//!
//! GREEN wires MCP inside `run_turn_ingress` (see [`turn_ingress_mcp_tool_gateway_wired`]) and
//! Publishes frozen bus discriminants on the existing `GET /api/events` SSE stream.
//!
//! Expected failures while production still passes `tool_gateway: None` / `run_one_turn(..., None, …)`.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use krewos_events::{RuntimeEvent, TOOL_REFUSED_RULE_FAIL_CLOSED};
use krewos_runtime::McpServerSecret;
use krewos_runtime::{
    INGRESS_MCP_FIXTURE_TOOL_NAME, INGRESS_MCP_SERVER_DOWN_TURN_MESSAGE,
    INGRESS_MCP_TOOL_TURN_MESSAGE, IngressMcpStdioFixture, PostTurnBody, RuntimeApiState,
    RuntimeEventBus, RuntimeSettings, TOOL_REFUSED_RULE_MCP_NOT_GRANTED, TurnIngressResult,
    agent_loop::ByokCredentials, app_router, events_test_router_state, run_turn_ingress,
    runtime_api_state_from_settings, store_api_test_router, turn_ingress_mcp_tool_gateway_wired,
};
use leptos::config::get_configuration;
use serde_json::json;
use std::time::Duration;
use tower::ServiceExt;

const TURNS_PATH: &str = "/api/turns";
const SSE_PATH: &str = "/api/events";

const TEST_SERVER_BYOK_SECRET: &str = "krewos-red-byok-secret-not-real-openrouter-key";
const TEST_MCP_SERVER_SECRET: &str = "krewos-red-mcp-ingress-secret-not-on-bus";

const AGENT_ID: &str = "agent-ingress-mcp-red";

/// MCP must not get a separate invoke route in MVP (stdio via default turn only).
const FORBIDDEN_PARALLEL_MCP_HTTP_PATHS: &[&str] = &[
    "/api/mcp",
    "/api/mcp/invoke",
    "/api/mcp/tools/call",
    "/api/mcp/tools/list",
    "/api/tools/mcp",
];

const PLAIN_BYOK_TURN_MESSAGE: &str = "hello byok turn without mcp fixture";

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
                .expect("post request"),
        )
        .await
        .expect("post response")
}

async fn read_sse_events(
    response: &mut axum::http::Response<Body>,
    max_events: usize,
    timeout: Duration,
) -> Vec<RuntimeEvent> {
    let mut body = std::mem::replace(response.body_mut(), Body::empty());
    let mut buffer = String::new();
    let mut events = Vec::new();
    let deadline = tokio::time::Instant::now() + timeout;

    while events.len() < max_events && tokio::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let frame_result = tokio::time::timeout(remaining, body.frame()).await;
        match frame_result {
            Ok(Some(Ok(frame))) => {
                if let Some(chunk) = frame.data_ref() {
                    buffer.push_str(&String::from_utf8_lossy(chunk));
                    while let Some(data) = take_next_sse_data_payload(&mut buffer) {
                        let event: RuntimeEvent = serde_json::from_str(&data).unwrap_or_else(|e| {
                            panic!("SSE data must be RuntimeEvent JSON: {e}; data={data:?}")
                        });
                        events.push(event);
                        if events.len() >= max_events {
                            break;
                        }
                    }
                }
            }
            Ok(Some(Err(_))) => break,
            Ok(None) => break,
            Err(_) => break,
        }
    }
    events
}

fn take_next_sse_data_payload(buffer: &mut String) -> Option<String> {
    if let Some(pos) = buffer.find("\n\n") {
        let block = buffer[..pos].to_string();
        buffer.drain(..pos + 2);
        for line in block.lines() {
            if let Some(data) = line.strip_prefix("data: ") {
                return Some(data.to_string());
            }
        }
    }
    None
}

fn mcp_test_state(fixture: IngressMcpStdioFixture) -> RuntimeApiState {
    RuntimeApiState::with_server_byok_stub_llm(
        RuntimeEventBus::new(),
        ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET),
    )
    .with_ingress_mcp_stdio_fixture(fixture)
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

fn assert_only_default_turn_http_surface_used() {
    for path in FORBIDDEN_PARALLEL_MCP_HTTP_PATHS {
        assert!(
            *path != TURNS_PATH,
            "MCP must not replace default turn ingress path"
        );
    }
}

fn assert_default_turn_ingress_wiring_contract() {
    assert_only_default_turn_http_surface_used();
    assert!(
        turn_ingress_mcp_tool_gateway_wired(),
        "run_turn_ingress must wire tool_gateway + Gateway on the default BYOK turn path \
         (stdio + grants); today production leaves tool_gateway: None and run_one_turn(..., None, …)"
    );
}

/// Proves the MCP turn still ran the normal one-turn preamble on SSE (not a parallel MCP-only bus).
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
    assert_ne!(
        assistant_id, "msg-assistant-red",
        "assistant message id must not be the legacy placeholder"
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

fn assert_grant_hit_ingress_order_and_transport_probe(
    events: &[RuntimeEvent],
    tool_name: &str,
    transport_invoke_probe: &std::sync::Arc<std::sync::atomic::AtomicUsize>,
) {
    assert_default_one_turn_sse_preamble(events);
    let delta_idx = events
        .iter()
        .position(|e| wire_type(e) == "message.delta")
        .expect("message.delta on grant-hit turn");
    assert_tool_start_then_end(events, tool_name);
    let start_idx = events
        .iter()
        .position(|e| {
            matches!(
                e,
                RuntimeEvent::ToolStart(s) if s.tool_name == tool_name
            )
        })
        .expect("tool.start");
    assert!(
        delta_idx < start_idx,
        "default ingress order must be assistant message.delta before MCP tool.start \
         (decide → audit → execute on same turn), got: {events:?}"
    );
    assert!(
        transport_invoke_probe.load(std::sync::atomic::Ordering::SeqCst) >= 1,
        "grant-hit must perform at least one real stdio transport tools/call after allow + audit"
    );
}

fn assert_tool_start_then_end(events: &[RuntimeEvent], tool_name: &str) {
    let start = events.iter().find(|e| {
        matches!(
            e,
            RuntimeEvent::ToolStart(s) if s.tool_name == tool_name
        )
    });
    let end = events
        .iter()
        .find(|e| matches!(e, RuntimeEvent::ToolEnd(e) if e.ok));
    assert!(
        start.is_some(),
        "grant-hit POST /api/turns must emit tool.start for {tool_name} on SSE, got: {events:?}"
    );
    assert!(
        end.is_some(),
        "grant-hit POST /api/turns must emit successful tool.end on SSE, got: {events:?}"
    );
    let start_idx = events.iter().position(|e| e == start.unwrap()).unwrap();
    let end_idx = events.iter().position(|e| e == end.unwrap()).unwrap();
    assert!(
        start_idx < end_idx,
        "bus order must be tool.start → tool.end on ingress MCP path, got: {events:?}"
    );
    assert!(
        !events.iter().any(|e| wire_type(e) == "tool.refused"),
        "granted MCP invoke must not emit tool.refused, got: {events:?}"
    );
}

/// BYOK turn without `ingress_mcp_stdio` fixture — Completed + deltas; no phantom tools.
#[tokio::test]
async fn post_turn_without_mcp_fixture_byok_turn_regresses_no_tool_bus_events() {
    let state = RuntimeApiState::with_server_byok_stub_llm(
        RuntimeEventBus::new(),
        ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET),
    );
    assert!(
        state.ingress_mcp_stdio_fixture().is_none(),
        "regression turn must not attach IngressMcpStdioFixture"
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

/// Integration test router must not expose parallel `/api/mcp*` HTTP API.
#[tokio::test]
async fn store_api_test_router_has_no_parallel_mcp_http_routes() {
    let state = RuntimeApiState::with_server_byok_stub_llm(
        RuntimeEventBus::new(),
        ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET),
    );
    let app = store_api_test_router(state);
    assert_parallel_mcp_routes_are_not_registered(&app).await;
}

/// Production [`app_router`] must not expose parallel `/api/mcp*` HTTP API.
#[tokio::test]
async fn app_router_has_no_parallel_mcp_http_routes() {
    let leptos_options = get_configuration(None)
        .expect("leptos configuration")
        .leptos_options;
    let app = app_router(leptos_options, RuntimeApiState::new(RuntimeEventBus::new()));
    assert_parallel_mcp_routes_are_not_registered(&app).await;
}

/// Capable ≠ active — production factory has no fixture; plain turn has 0 tool events.
#[tokio::test]
async fn runtime_api_state_for_app_without_fixture_has_no_involuntary_mcp_ingress() {
    let state = runtime_api_state_from_settings(RuntimeEventBus::new(), RuntimeSettings::default());
    assert!(
        state.ingress_mcp_stdio_fixture().is_none(),
        "runtime_api_state_for_app must not attach IngressMcpStdioFixture by default"
    );
    assert!(
        turn_ingress_mcp_tool_gateway_wired(),
        "ingress must be capable of wiring MCP tool_gateway on the default path (opt-in per turn)"
    );

    let capable_without_fixture = RuntimeApiState::with_server_byok_stub_llm(
        RuntimeEventBus::new(),
        ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET),
    );
    assert!(
        capable_without_fixture
            .ingress_mcp_stdio_fixture()
            .is_none()
    );

    let app = events_test_router_state(capable_without_fixture);
    let mut sse = open_sse_stream(&app).await;
    let post_response = post_turn(&app, turn_body(AGENT_ID, PLAIN_BYOK_TURN_MESSAGE)).await;
    assert_eq!(post_response.status(), StatusCode::OK);
    assert_standard_completed_post_turn_response(&read_body_string(post_response).await);
    let events = read_sse_events(&mut sse, 4, Duration::from_secs(2)).await;
    assert_default_one_turn_sse_preamble(&events);
    assert_no_tool_bus_events(&events);
}

/// Wiring site is `run_turn_ingress` default path (not a parallel MCP API).
#[test]
fn run_turn_ingress_default_path_must_wire_tool_gateway_for_mcp_stdio() {
    assert_default_turn_ingress_wiring_contract();
}

/// Same contract via direct `run_turn_ingress` (handler `post_turn` delegates here).
#[tokio::test]
async fn run_turn_ingress_direct_call_must_attach_tool_gateway_for_mcp_fixture() {
    let fixture = IngressMcpStdioFixture::healthy_stdio_list_tools(AGENT_ID, None);
    let state = mcp_test_state(fixture);
    let body = post_turn_body_struct(INGRESS_MCP_TOOL_TURN_MESSAGE);

    let result = run_turn_ingress(&state, body).await;
    assert!(
        matches!(result, TurnIngressResult::Ok(_)),
        "MCP must use run_turn_ingress default path (not a parallel MCP handler)"
    );
    assert_default_turn_ingress_wiring_contract();
}

/// Granted stdio MCP tool → `tool.start` / `tool.end` on SSE via `POST /api/turns`.
#[tokio::test]
async fn post_turn_mcp_granted_stdio_emits_tool_start_then_end_on_sse() {
    let fixture = IngressMcpStdioFixture::healthy_stdio_list_tools(
        AGENT_ID,
        Some(McpServerSecret::new(TEST_MCP_SERVER_SECRET)),
    );
    let transport_probe = fixture.transport_invoke_probe.clone();
    let app = events_test_router_state(mcp_test_state(fixture));

    let mut sse = open_sse_stream(&app).await;
    assert_eq!(sse.status(), StatusCode::OK);

    let post_body = turn_body(AGENT_ID, INGRESS_MCP_TOOL_TURN_MESSAGE);
    assert_post_turn_body_contract(&post_body);

    let post_response = post_turn(&app, post_body).await;
    assert_eq!(post_response.status(), StatusCode::OK);
    assert_standard_completed_post_turn_response(&read_body_string(post_response).await);

    let events = read_sse_events(&mut sse, 8, Duration::from_secs(3)).await;
    assert_default_turn_ingress_wiring_contract();
    assert_grant_hit_ingress_order_and_transport_probe(
        &events,
        INGRESS_MCP_FIXTURE_TOOL_NAME,
        &transport_probe,
    );
}

/// Ungranted → `tool.refused` fail-closed; transport probe must stay at zero invokes.
#[tokio::test]
async fn post_turn_mcp_ungranted_emits_tool_refused_without_transport_invoke() {
    let fixture = IngressMcpStdioFixture::ungranted_stdio(AGENT_ID);
    let probe = fixture.transport_invoke_probe.clone();
    let app = events_test_router_state(mcp_test_state(fixture));

    let mut sse = open_sse_stream(&app).await;
    assert_eq!(sse.status(), StatusCode::OK);

    let post_response = post_turn(&app, turn_body(AGENT_ID, INGRESS_MCP_TOOL_TURN_MESSAGE)).await;
    assert_eq!(post_response.status(), StatusCode::OK);
    assert_standard_completed_post_turn_response(&read_body_string(post_response).await);

    let events = read_sse_events(&mut sse, 8, Duration::from_secs(3)).await;
    assert_default_one_turn_sse_preamble(&events);
    assert_default_turn_ingress_wiring_contract();

    let refused = events.iter().find(|e| {
        matches!(
            e,
            RuntimeEvent::ToolRefused(r)
                if r.reason == "mcp_not_granted"
                    && r.rule_id == TOOL_REFUSED_RULE_MCP_NOT_GRANTED
        )
    });
    assert!(
        refused.is_some(),
        "ungranted MCP on ingress must emit tool.refused (mcp.not_granted), got: {events:?}"
    );
    assert!(
        !events.iter().any(|e| wire_type(e) == "tool.start"),
        "ungranted path must not emit tool.start, got: {events:?}"
    );
    assert_eq!(
        probe.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "ungranted path must perform zero stdio transport tools/call invokes"
    );
}

/// Stdio server dies on `tools/call` → failed `tool.end` (no process crash / no `tool.refused`).
#[tokio::test]
async fn post_turn_mcp_stdio_server_down_emits_failed_tool_end_on_sse() {
    let fixture = IngressMcpStdioFixture::server_down_stdio(AGENT_ID);
    let app = events_test_router_state(mcp_test_state(fixture));

    let mut sse = open_sse_stream(&app).await;
    assert_eq!(sse.status(), StatusCode::OK);

    let post_response = post_turn(
        &app,
        turn_body(AGENT_ID, INGRESS_MCP_SERVER_DOWN_TURN_MESSAGE),
    )
    .await;
    assert_eq!(post_response.status(), StatusCode::OK);
    assert_standard_completed_post_turn_response(&read_body_string(post_response).await);

    let events = read_sse_events(&mut sse, 8, Duration::from_secs(3)).await;
    assert_default_one_turn_sse_preamble(&events);
    assert_default_turn_ingress_wiring_contract();

    assert!(
        events
            .iter()
            .any(|e| matches!(e, RuntimeEvent::ToolStart(_))),
        "server-down path must still emit tool.start before failed tool.end, got: {events:?}"
    );
    let failed_end = events.iter().find_map(|e| match e {
        RuntimeEvent::ToolEnd(end) if !end.ok => Some(end),
        _ => None,
    });
    assert!(
        failed_end.is_some(),
        "server-down stdio fixture must surface tool.end with ok: false on SSE, got: {events:?}"
    );
    assert!(
        !events.iter().any(|e| wire_type(e) == "tool.refused"),
        "transport/server fault must not emit tool.refused, got: {events:?}"
    );
}

/// MCP server secret + BYOK never on HTTP response or SSE bus.
#[tokio::test]
async fn post_turn_mcp_stdio_secrets_never_on_response_or_sse_bus() {
    let fixture = IngressMcpStdioFixture::healthy_stdio_list_tools(
        AGENT_ID,
        Some(McpServerSecret::new(TEST_MCP_SERVER_SECRET)),
    );
    let app = events_test_router_state(mcp_test_state(fixture));

    let mut sse = open_sse_stream(&app).await;
    assert_eq!(sse.status(), StatusCode::OK);

    let post_response = post_turn(&app, turn_body(AGENT_ID, INGRESS_MCP_TOOL_TURN_MESSAGE)).await;
    assert_eq!(post_response.status(), StatusCode::OK);

    for (name, value) in post_response.headers().iter() {
        let value = value.to_str().unwrap_or("<non-utf8>");
        assert_no_secret_material(value, TEST_MCP_SERVER_SECRET, &format!("header {name}"));
        assert_no_secret_material(value, TEST_SERVER_BYOK_SECRET, &format!("header {name}"));
    }

    let body_text = read_body_string(post_response).await;
    assert_standard_completed_post_turn_response(&body_text);
    assert_no_secret_material(
        &body_text,
        TEST_MCP_SERVER_SECRET,
        "POST /api/turns response body",
    );
    assert_no_secret_material(
        &body_text,
        TEST_SERVER_BYOK_SECRET,
        "POST /api/turns response body",
    );

    let events = read_sse_events(&mut sse, 8, Duration::from_secs(3)).await;
    assert_default_one_turn_sse_preamble(&events);
    assert_default_turn_ingress_wiring_contract();
    for event in &events {
        let wire = serde_json::to_string(event).expect("RuntimeEvent JSON");
        assert_no_secret_material(&wire, TEST_MCP_SERVER_SECRET, "SSE RuntimeEvent wire");
        assert_no_secret_material(&wire, TEST_SERVER_BYOK_SECRET, "SSE RuntimeEvent wire");
        let debug = format!("{event:?}");
        assert_no_secret_material(&debug, TEST_MCP_SERVER_SECRET, "RuntimeEvent Debug");
        assert_no_secret_material(&debug, TEST_SERVER_BYOK_SECRET, "RuntimeEvent Debug");
    }

    assert!(
        events.iter().any(|e| wire_type(e) == "tool.end"),
        "secret probe turn must exercise MCP tool bus path (tool.end), got: {events:?}"
    );
}

/// Regression: ingress MCP must not weaken fail-closed gateway rule ids on refuse paths.
#[tokio::test]
async fn post_turn_mcp_ungranted_uses_frozen_tool_refused_rule_id() {
    let fixture = IngressMcpStdioFixture::ungranted_stdio(AGENT_ID);
    let app = events_test_router_state(mcp_test_state(fixture));

    let mut sse = open_sse_stream(&app).await;
    let post_response = post_turn(&app, turn_body(AGENT_ID, INGRESS_MCP_TOOL_TURN_MESSAGE)).await;
    assert_eq!(post_response.status(), StatusCode::OK);
    assert_standard_completed_post_turn_response(&read_body_string(post_response).await);

    let events = read_sse_events(&mut sse, 6, Duration::from_secs(2)).await;
    assert_default_one_turn_sse_preamble(&events);
    assert_default_turn_ingress_wiring_contract();
    let wire: Vec<serde_json::Value> = events
        .iter()
        .map(|e| serde_json::to_value(e).expect("wire"))
        .collect();
    assert!(
        wire.iter().any(|w| {
            w.get("type").and_then(|t| t.as_str()) == Some("tool.refused")
                && w.get("rule_id").and_then(|r| r.as_str())
                    == Some(TOOL_REFUSED_RULE_MCP_NOT_GRANTED)
        }),
        "frozen mcp.not_granted rule_id must appear on SSE, got: {wire:?}"
    );
    assert!(
        !wire.iter().any(|w| {
            w.get("rule_id").and_then(|r| r.as_str()) == Some(TOOL_REFUSED_RULE_FAIL_CLOSED)
                && w.get("reason").and_then(|r| r.as_str()) == Some("mcp_not_granted")
        }),
        "mcp_not_granted must not reuse gateway.fail_closed rule_id, got: {wire:?}"
    );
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
