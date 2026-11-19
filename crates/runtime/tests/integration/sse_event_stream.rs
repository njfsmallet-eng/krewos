//! Integration tests: Axum SSE fan-out of [`krewos_events::RuntimeEvent`] on `GET /api/events`.
//!
//! OpenMaus-style single stream — no new bus discriminants; ≥2 subscribers must receive the same publish.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use krewos_events::{AgentState, AgentStatus, MessageDelta, RuntimeEvent};
use krewos_runtime::{RuntimeEventBus, events_test_router};
use std::time::Duration;
use tower::ServiceExt;

const SSE_PATH: &str = "/api/events";

#[tokio::test]
async fn get_api_events_returns_text_event_stream() {
    let app = events_test_router(RuntimeEventBus::new());
    let response = app
        .oneshot(
            Request::builder()
                .uri(SSE_PATH)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let content_type = response
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert!(
        content_type.starts_with("text/event-stream"),
        "SSE endpoint must use text/event-stream, got: {content_type:?}"
    );
}

#[tokio::test]
async fn published_runtime_event_reaches_sse_client_with_wire_type() {
    let bus = RuntimeEventBus::new();
    let app = events_test_router(bus.clone());

    let sample = RuntimeEvent::MessageDelta(MessageDelta {
        conversation_id: "conv-red".into(),
        message_id: "msg-red".into(),
        parent_message_id: "msg-parent".into(),
        delta: "hi".into(),
        ..Default::default()
    });

    let mut response = app
        .oneshot(
            Request::builder()
                .uri(SSE_PATH)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);

    bus.publish(sample.clone());

    let frame = tokio::time::timeout(Duration::from_secs(2), read_first_sse_data(&mut response))
        .await
        .expect("timed out waiting for SSE data frame — bus must fan out to subscribers")
        .expect("SSE body read");

    let wire: serde_json::Value = serde_json::from_str(&frame)
        .unwrap_or_else(|e| panic!("SSE data must be RuntimeEvent JSON: {e}; frame={frame:?}"));
    assert_eq!(
        wire.get("type").and_then(|v| v.as_str()),
        Some("message.delta"),
        "wire `type` discriminant must stay intact, got: {wire}"
    );
    assert_eq!(
        wire,
        serde_json::to_value(sample).expect("sample event json")
    );
}

#[tokio::test]
async fn runtime_event_bus_fans_out_same_runtime_event_to_two_sse_subscribers() {
    let bus = RuntimeEventBus::new();
    let app = events_test_router(bus.clone());

    let mut first = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(SSE_PATH)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("first subscriber response");
    let mut second = app
        .oneshot(
            Request::builder()
                .uri(SSE_PATH)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("second subscriber response");

    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(second.status(), StatusCode::OK);

    let published = RuntimeEvent::AgentStatus(AgentStatus {
        state: AgentState::Running,
        detail: "thinking".into(),
        ..Default::default()
    });
    let expected = serde_json::to_value(&published).expect("published event json");

    bus.publish(published);

    let read_both = async {
        let a = read_first_sse_data(&mut first).await;
        let b = read_first_sse_data(&mut second).await;
        (a, b)
    };

    let (frame_a, frame_b) = tokio::time::timeout(Duration::from_secs(2), read_both)
        .await
        .expect("both SSE subscribers must receive the same published RuntimeEvent");

    let wire_a: serde_json::Value = serde_json::from_str(
        frame_a
            .as_deref()
            .expect("subscriber A must get an SSE data frame"),
    )
    .expect("subscriber A data must be RuntimeEvent JSON");
    let wire_b: serde_json::Value = serde_json::from_str(
        frame_b
            .as_deref()
            .expect("subscriber B must get an SSE data frame"),
    )
    .expect("subscriber B data must be RuntimeEvent JSON");

    assert_eq!(
        wire_a.get("type").and_then(|v| v.as_str()),
        Some("agent.status"),
        "wire `type` must stay intact on subscriber A, got: {wire_a}"
    );
    assert_eq!(wire_a, expected, "subscriber A must match published event");
    assert_eq!(wire_b, expected, "subscriber B must match published event");
}

#[tokio::test]
async fn sse_payload_does_not_contain_secret_fields() {
    let bus = RuntimeEventBus::new();
    let app = events_test_router(bus.clone());

    let mut response = app
        .oneshot(
            Request::builder()
                .uri(SSE_PATH)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    bus.publish(RuntimeEvent::MessageDelta(MessageDelta {
        conversation_id: "conv-safe".into(),
        message_id: "msg-safe".into(),
        parent_message_id: "msg-0".into(),
        delta: "public token only".into(),
        ..Default::default()
    }));

    let frame = tokio::time::timeout(Duration::from_secs(2), read_first_sse_data(&mut response))
        .await
        .expect("expected an SSE payload to inspect for secrets")
        .expect("SSE body");

    let forbidden = [
        "api_key",
        "api-key",
        "authorization",
        "bearer",
        "byok",
        "openrouter",
        "secret",
        "sk-or-",
        "password",
    ];
    let lower = frame.to_ascii_lowercase();
    for needle in forbidden {
        assert!(
            !lower.contains(needle),
            "SSE bus payload must not leak secret-shaped fields (found {needle:?}): {frame}"
        );
    }
}

async fn read_first_sse_data(response: &mut axum::http::Response<Body>) -> Option<String> {
    let mut body = std::mem::replace(response.body_mut(), Body::empty());
    let mut buffer = String::new();

    while let Some(frame_result) = body.frame().await {
        let frame = frame_result.ok()?;
        if let Some(chunk) = frame.data_ref() {
            buffer.push_str(&String::from_utf8_lossy(chunk));
            if let Some(data) = parse_sse_data_payload(&buffer) {
                return Some(data);
            }
        }
    }
    None
}

fn parse_sse_data_payload(buffer: &str) -> Option<String> {
    for block in buffer.split("\n\n") {
        for line in block.lines() {
            if let Some(data) = line.strip_prefix("data: ") {
                return Some(data.to_string());
            }
        }
    }
    None
}
