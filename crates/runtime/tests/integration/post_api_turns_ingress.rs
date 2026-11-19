//! HTTP ingress for one agent turn (`POST /api/turns`).
//!
//! BYOK is **server settings only** — POST body is `agent_id` + `message` + optional `thread_id` + optional `skill_id`.
//! User message → [`krewos_runtime::run_one_turn`] (with server-configured BYOK) → [`RuntimeEventBus`]
//! (observable on `GET /api/events` SSE). No new [`krewos_events::RuntimeEvent`] discriminants.
//!
//! Contract: server-settings BYOK via [`RuntimeApiState`]; POST body `agent_id` + `message` (+ optional `thread_id`).

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use krewos_events::{AgentState, RuntimeEvent};
use krewos_runtime::{
    ByokCredentials, INGRESS_PARENT_MESSAGE_ID, PostTurnBody, RuntimeApiState, RuntimeEventBus,
    agent_loop::{assistant_message_delta, missing_byok_agent_status, running_agent_status},
    events_test_router, events_test_router_state,
};
use serde_json::json;
use std::time::Duration;
use tower::ServiceExt;

const TURNS_PATH: &str = "/api/turns";
const SSE_PATH: &str = "/api/events";

/// Sentinel for server-configured BYOK — must never leak to HTTP or bus JSON.
const TEST_SERVER_BYOK_SECRET: &str = "krewos-red-byok-secret-not-real-openrouter-key";

const AGENT_ID: &str = "agent-ingress-red";

/// Credential-shaped substrings that must not appear in HTTP responses or bus/SSE (not generic words like `byok`).
const CREDENTIAL_LEAK_PATTERNS: &[&str] = &["api_key", "api-key", "authorization", "bearer", "sk-"];

fn turn_body(message: &str) -> serde_json::Value {
    json!({
        "agent_id": AGENT_ID,
        "message": message,
    })
}

fn assert_post_body_agent_id_message_and_optional_thread_id(body: &serde_json::Value) {
    let obj = body.as_object().expect("POST body must be a JSON object");
    let allowed = ["agent_id", "message", "thread_id", "skill_id"];
    assert!(
        obj.len() >= 2 && obj.len() <= 4,
        "POST /api/turns must contain agent_id + message (+ optional thread_id, skill_id), got keys: {:?}",
        obj.keys().collect::<Vec<_>>()
    );
    for key in obj.keys() {
        assert!(
            allowed.contains(&key.as_str()),
            "POST /api/turns must not include unknown keys, got: {:?}",
            obj.keys().collect::<Vec<_>>()
        );
    }
    assert_eq!(
        obj.get("agent_id").and_then(|v| v.as_str()),
        Some(AGENT_ID),
        "POST /api/turns contract requires agent_id"
    );
    assert!(
        obj.get("message").and_then(|v| v.as_str()).is_some(),
        "POST /api/turns contract requires message"
    );
    assert!(
        !obj.contains_key("byok") && !obj.contains_key("api_key"),
        "POST body must never include BYOK/api_key (server settings only)"
    );
}

fn assert_post_turn_body_deserializes(body: &serde_json::Value) {
    let parsed: PostTurnBody = serde_json::from_value(body.clone())
        .expect("PostTurnBody must deserialize agent_id + message (handler JSON contract)");
    assert_eq!(parsed.agent_id.as_deref(), Some(AGENT_ID));
    assert!(!parsed.message.is_empty() || body["message"].as_str() == Some(""));
}

fn assert_no_credential_leak(text: &str, sentinel: &str, context: &str) {
    assert!(
        !text.contains(sentinel),
        "{context} must not contain configured BYOK sentinel, got: {text}"
    );
    let lower = text.to_ascii_lowercase();
    let sentinel_lower = sentinel.to_ascii_lowercase();
    assert!(
        !lower.contains(&sentinel_lower),
        "{context} must not contain configured BYOK sentinel (case-insensitive)"
    );
    for pattern in CREDENTIAL_LEAK_PATTERNS {
        assert!(
            !lower.contains(pattern),
            "{context} must not leak credential-shaped pattern {pattern:?}, got: {text}"
        );
    }
}

fn assert_no_secret_in_headers(headers: &axum::http::HeaderMap, sentinel: &str) {
    for (name, value) in headers.iter() {
        let value = value.to_str().unwrap_or("<non-utf8>");
        assert_no_credential_leak(value, sentinel, &format!("response header {name}"));
    }
}

fn assert_no_secret_material(events: &[RuntimeEvent], sentinel: &str) {
    for event in events {
        let wire = serde_json::to_string(event).expect("RuntimeEvent JSON");
        assert_no_credential_leak(&wire, sentinel, "bus/SSE RuntimeEvent wire");
    }
}

fn wire_type(event: &RuntimeEvent) -> &'static str {
    event.wire_type()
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

#[tokio::test]
async fn post_turn_without_server_byok_fail_closed_on_sse_bus() {
    let bus = RuntimeEventBus::new();
    let app = events_test_router(bus.clone());

    let mut sse = open_sse_stream(&app).await;
    assert_eq!(sse.status(), StatusCode::OK);

    let post_body = turn_body("hello without server byok");
    assert_post_body_agent_id_message_and_optional_thread_id(&post_body);
    assert_post_turn_body_deserializes(&post_body);

    let post_response = post_turn(&app, post_body).await;

    assert_ne!(
        post_response.status(),
        StatusCode::UNPROCESSABLE_ENTITY,
        "handler must accept agent_id + message on PostTurnBody"
    );
    assert_eq!(
        post_response.status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "missing server BYOK is a handled refuse (not 501); body={}",
        read_body_string(post_response).await
    );

    let expected = missing_byok_agent_status().with_agent_scope(AGENT_ID, None);
    let events = read_sse_events(&mut sse, 1, Duration::from_secs(2)).await;

    assert_eq!(
        events,
        vec![expected],
        "no server BYOK must publish exactly one agent.status (byok_required) on SSE, no message.delta"
    );
    if let RuntimeEvent::AgentStatus(status) = &events[0] {
        assert_eq!(status.state, AgentState::Error);
        assert_eq!(status.detail, "byok_required");
    } else {
        panic!("fail-closed SSE payload must be agent.status only, got: {events:?}");
    }
    assert!(
        !events.iter().any(|e| wire_type(e) == "message.delta"),
        "missing server BYOK must not emit message.delta on SSE, got: {events:?}"
    );
}

#[tokio::test]
async fn post_turn_with_server_byok_publishes_running_and_message_delta_on_sse() {
    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok_stub_llm(
        bus.clone(),
        ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET),
    );
    let app = events_test_router_state(state);

    let mut sse = open_sse_stream(&app).await;
    assert_eq!(sse.status(), StatusCode::OK);

    let post_body = turn_body("hello with server byok");
    assert_post_body_agent_id_message_and_optional_thread_id(&post_body);
    assert_post_turn_body_deserializes(&post_body);

    let post_response = post_turn(&app, post_body).await;
    let status = post_response.status();
    let post_body_text = read_body_string(post_response).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "server-configured BYOK turn must succeed over HTTP; body={post_body_text}"
    );
    let completed: serde_json::Value =
        serde_json::from_str(&post_body_text).expect("POST /api/turns JSON");
    let assistant_message_id = completed
        .get("completed")
        .and_then(|c| c.get("assistant_message_id"))
        .and_then(|v| v.as_str())
        .expect("completed.assistant_message_id");

    // No store: the turn has no thread, so events are scoped to the agent only.
    let running = running_agent_status().with_agent_scope(AGENT_ID, None);
    let expected_delta = assistant_message_delta(
        AGENT_ID,
        INGRESS_PARENT_MESSAGE_ID,
        assistant_message_id,
        "assistant-red-reply",
    )
    .with_agent_scope(AGENT_ID, None);

    let events = read_sse_events(&mut sse, 2, Duration::from_secs(2)).await;

    assert!(
        events.iter().any(|e| e == &running),
        "POST with server BYOK must publish agent.status running on SSE, got: {events:?}"
    );
    assert!(
        events.iter().any(|e| e == &expected_delta),
        "POST with server BYOK must publish assistant message.delta on SSE, got: {events:?}"
    );

    let running_idx = events
        .iter()
        .position(|e| e == &running)
        .expect("running status on SSE");
    let delta_idx = events
        .iter()
        .position(|e| e == &expected_delta)
        .expect("message.delta on SSE");
    assert!(
        running_idx < delta_idx,
        "agent.status running must precede message.delta on SSE, order: {events:?}"
    );
}

#[tokio::test]
async fn post_turn_server_byok_secret_never_in_response_headers_or_sse_bus() {
    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok_stub_llm(
        bus.clone(),
        ByokCredentials::new("openrouter", TEST_SERVER_BYOK_SECRET),
    );
    let app = events_test_router_state(state);

    let mut sse = open_sse_stream(&app).await;
    assert_eq!(sse.status(), StatusCode::OK);

    let post_body = turn_body("probe secret leakage");
    assert_post_body_agent_id_message_and_optional_thread_id(&post_body);

    let post_response = post_turn(&app, post_body).await;

    assert_eq!(
        post_response.status(),
        StatusCode::OK,
        "server BYOK turn must be accepted"
    );
    assert_no_secret_in_headers(post_response.headers(), TEST_SERVER_BYOK_SECRET);

    let body_text = read_body_string(post_response).await;
    assert_no_credential_leak(
        &body_text,
        TEST_SERVER_BYOK_SECRET,
        "POST /api/turns response body",
    );

    let events = read_sse_events(&mut sse, 2, Duration::from_secs(2)).await;
    assert_no_secret_material(&events, TEST_SERVER_BYOK_SECRET);
}

#[tokio::test]
async fn post_turn_with_empty_server_byok_fail_closed_like_missing() {
    let bus = RuntimeEventBus::new();
    let state =
        RuntimeApiState::with_server_byok(bus.clone(), ByokCredentials::new("openrouter", ""));
    let app = events_test_router_state(state);

    let mut sse = open_sse_stream(&app).await;
    assert_eq!(sse.status(), StatusCode::OK);

    let post_body = turn_body("empty server key should refuse");
    assert_post_body_agent_id_message_and_optional_thread_id(&post_body);

    let post_response = post_turn(&app, post_body).await;

    assert_eq!(
        post_response.status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "empty server BYOK is handled refuse (not 501); body={}",
        read_body_string(post_response).await
    );

    let expected = missing_byok_agent_status().with_agent_scope(AGENT_ID, None);
    let events = read_sse_events(&mut sse, 1, Duration::from_secs(2)).await;

    assert_eq!(
        events,
        vec![expected],
        "empty server BYOK must fail-closed like missing: one agent.status byok_required only"
    );
    assert!(
        !events.iter().any(|e| wire_type(e) == "message.delta"),
        "empty server BYOK must not emit message.delta on SSE, got: {events:?}"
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
