//! `GET /api/agents/{agent_id}/threads` — list threads for one agent (SQLite store).

use axum::extract::State;

use crate::api_http_errors::ApiPath;
use axum::Json;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use serde::Serialize;

use crate::api_http_errors::store_error_response;
use crate::api_state::RuntimeApiState;
use crate::store::{SqliteStore, StoreError, Thread, ThreadKind};
use crate::turns::thread_list_display_title;

#[derive(Debug, Clone, Serialize)]
pub struct ListAgentThreadsResponse {
    pub threads: Vec<AgentThreadListItem>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentThreadListItem {
    pub id: String,
    pub agent_id: String,
    pub created_at: String,
    pub title: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub members: Option<Vec<String>>,
}

/// `GET /api/agents/{agent_id}/threads`
pub async fn list_agent_threads(
    State(state): State<RuntimeApiState>,
    ApiPath(agent_id): ApiPath<String>,
) -> impl IntoResponse {
    let items = match state
        .call_store(move |store| {
            store.get_agent(&agent_id)?;
            store
                .list_group_threads_for_agent(&agent_id)?
                .into_iter()
                .map(|thread| thread_list_item(store, &agent_id, thread))
                .collect::<Result<Vec<_>, _>>()
        })
        .await
    {
        Ok(items) => items,
        Err(err) => return store_list_error_response(err),
    };

    (
        StatusCode::OK,
        Json(ListAgentThreadsResponse { threads: items }),
    )
        .into_response()
}

fn thread_list_item(
    store: &SqliteStore,
    listing_agent_id: &str,
    thread: Thread,
) -> Result<AgentThreadListItem, StoreError> {
    let first_user = store.first_user_message_body_for_thread(&thread.id)?;
    let title = thread_list_display_title(&thread.title, first_user.as_deref(), &thread.id);

    let list_agent_id = match thread.kind {
        ThreadKind::Agent => thread
            .agent_id
            .clone()
            .unwrap_or_else(|| listing_agent_id.to_string()),
        ThreadKind::Group => listing_agent_id.to_string(),
    };
    let members = if thread.kind == ThreadKind::Group {
        Some(store.list_thread_members(&thread.id)?)
    } else {
        None
    };

    Ok(AgentThreadListItem {
        id: thread.id,
        agent_id: list_agent_id,
        created_at: thread.created_at,
        title,
        kind: thread.kind.as_str().to_string(),
        members,
    })
}

fn store_list_error_response(err: StoreError) -> axum::response::Response {
    store_error_response(err)
}
