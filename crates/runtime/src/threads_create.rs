//! `POST /api/threads` — create group threads (multi-agent).

use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use serde::{Deserialize, Serialize};

use crate::api_http_errors::{api_error, parse_json_body, store_error_response};
use crate::api_state::RuntimeApiState;

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PostThreadBody {
    pub kind: String,
    #[serde(default)]
    pub title: Option<String>,
    pub members: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CreateGroupThreadResponse {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub members: Vec<String>,
}

/// `POST /api/threads`
pub async fn post_thread(State(state): State<RuntimeApiState>, body: Bytes) -> impl IntoResponse {
    let body: PostThreadBody = match parse_json_body(&body) {
        Ok(body) => body,
        Err(response) => return *response,
    };
    if body.kind != "group" {
        return api_error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "only group threads can be created via POST /api/threads",
        );
    }

    match crate::application_services::create_group_with_title(&state, body.title, body.members)
        .await
    {
        Ok((thread, members)) => (
            StatusCode::CREATED,
            Json(CreateGroupThreadResponse {
                id: thread.id,
                kind: "group".into(),
                title: thread.title,
                members,
            }),
        )
            .into_response(),
        Err(err) => store_create_error_response(err),
    }
}

fn store_create_error_response(err: crate::store::StoreError) -> axum::response::Response {
    store_error_response(err)
}
