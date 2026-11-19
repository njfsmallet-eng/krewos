//! `GET /api/agents/{agent_id}/threads/{thread_id}/messages` — transcript for one thread.

use axum::extract::State;

use crate::api_http_errors::{ApiPath, ApiQuery, api_error, store_error_response};
use axum::Json;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use serde::{Deserialize, Serialize};

use crate::api_state::RuntimeApiState;
use crate::store::{
    AttachmentRef, DEFAULT_TRANSCRIPT_PAGE_LIMIT, Message, SqliteStore, StoreError,
};

#[derive(Debug, Clone, Default, Deserialize)]
pub struct TranscriptPageQuery {
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub before: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ListThreadMessagesResponse {
    pub messages: Vec<MessageView>,
    pub has_more: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// One transcript row: the stored message plus its images (`attachments` omitted when none).
#[derive(Debug, Clone, Serialize)]
pub struct MessageView {
    #[serde(flatten)]
    pub message: Message,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<AttachmentRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
}

/// One cursor-bounded page of `thread_id` messages with their attachments and turn ids.
pub(crate) fn message_views_for_thread_page(
    store: &SqliteStore,
    thread_id: &str,
    before_id: Option<&str>,
    limit: usize,
) -> Result<ListThreadMessagesResponse, StoreError> {
    let page = store.list_messages_for_thread_page(thread_id, before_id, limit, false)?;
    let message_ids: Vec<String> = page.messages.iter().map(|m| m.id.clone()).collect();
    let mut by_message = store.attachments_by_message_for_ids(&message_ids)?;
    let mut turns_by_message = store.turn_ids_by_user_message_for_ids(thread_id, &message_ids)?;
    let messages = page
        .messages
        .into_iter()
        .map(|message| {
            let turn_id = turns_by_message.remove(&message.id);
            MessageView {
                attachments: by_message.remove(&message.id).unwrap_or_default(),
                message,
                turn_id,
            }
        })
        .collect();
    Ok(ListThreadMessagesResponse {
        messages,
        has_more: page.has_more,
        next_cursor: page.next_cursor,
    })
}

/// `GET /api/agents/{agent_id}/threads/{thread_id}/messages`
pub async fn list_thread_messages(
    State(state): State<RuntimeApiState>,
    ApiPath((agent_id, thread_id)): ApiPath<(String, String)>,
    ApiQuery(query): ApiQuery<TranscriptPageQuery>,
) -> impl IntoResponse {
    let limit = query.limit.unwrap_or(DEFAULT_TRANSCRIPT_PAGE_LIMIT);
    let before = query.before;
    let page = match state
        .call_store(move |store| {
            store.get_agent(&agent_id)?;
            store.validate_thread_for_agent(&agent_id, &thread_id)?;
            message_views_for_thread_page(store, &thread_id, before.as_deref(), limit)
        })
        .await
    {
        Ok(page) => page,
        Err(err) => return store_list_error_response(err),
    };

    (StatusCode::OK, Json(page)).into_response()
}

pub(crate) fn store_list_error_response(err: StoreError) -> axum::response::Response {
    match err {
        StoreError::BadRequest { ref detail }
            if detail == "invalid_cursor" || detail == "invalid_limit" =>
        {
            api_error(StatusCode::BAD_REQUEST, detail, detail)
        }
        other => store_error_response(other),
    }
}
