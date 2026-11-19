//! Helpers for integration tests: async group `POST /api/turns` (202 + flush).

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::Value;
use tower::ServiceExt;

use crate::api_state::RuntimeApiState;

/// `POST /api/turns` with JSON body.
pub async fn post_turn_json(app: &Router, body: Value) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .expect("request"),
        )
        .await
        .expect("response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

/// Post a group canal turn, then wait for the per-thread background worker.
pub async fn post_group_turn_and_flush(
    app: &Router,
    state: &RuntimeApiState,
    body: Value,
) -> (StatusCode, Value) {
    let (status, value) = post_turn_json(app, body).await;
    state.flush_group_turn_queues().await;
    (status, value)
}
