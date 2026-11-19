//! `GET /api/agents/{agent_id}/messages` — transcript for the canonical private DM thread.

use axum::extract::State;

use crate::api_http_errors::{ApiPath, ApiQuery};
use axum::Json;
use axum::http::StatusCode;
use axum::response::IntoResponse;

use crate::api_state::RuntimeApiState;
use crate::store::{DEFAULT_TRANSCRIPT_PAGE_LIMIT, MAX_TRANSCRIPT_PAGE_LIMIT, StoreError};
use crate::thread_messages::{
    ListThreadMessagesResponse, TranscriptPageQuery, message_views_for_thread_page,
    store_list_error_response,
};

/// `GET /api/agents/{agent_id}/messages`
pub async fn list_agent_messages(
    State(state): State<RuntimeApiState>,
    ApiPath(agent_id): ApiPath<String>,
    ApiQuery(query): ApiQuery<TranscriptPageQuery>,
) -> impl IntoResponse {
    let limit = query.limit.unwrap_or(DEFAULT_TRANSCRIPT_PAGE_LIMIT);
    let before = query.before;
    let page = match state
        .call_store(move |store| {
            store.get_agent(&agent_id)?;
            if limit == 0 || limit > MAX_TRANSCRIPT_PAGE_LIMIT {
                return Err(StoreError::BadRequest {
                    detail: "invalid_limit".into(),
                });
            }
            match store.agent_dm_thread(&agent_id)? {
                None => {
                    if before.is_some() {
                        return Err(StoreError::BadRequest {
                            detail: "invalid_cursor".into(),
                        });
                    }
                    Ok(ListThreadMessagesResponse {
                        messages: Vec::new(),
                        has_more: false,
                        next_cursor: None,
                    })
                }
                Some(thread) => {
                    message_views_for_thread_page(store, &thread.id, before.as_deref(), limit)
                }
            }
        })
        .await
    {
        Ok(page) => page,
        Err(error) => return store_list_error_response(error),
    };

    (StatusCode::OK, Json(page)).into_response()
}
