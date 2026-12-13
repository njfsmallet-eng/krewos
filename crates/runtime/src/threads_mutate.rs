//! `PATCH` / `DELETE /api/threads/{thread_id}` — rename override and hard delete.

use axum::body::Bytes;
use axum::extract::State;

use crate::api_http_errors::ApiPath;
use axum::Json;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use serde::{Deserialize, Serialize};

use crate::api_http_errors::{api_error, parse_json_body, store_error_response};
use crate::api_state::RuntimeApiState;
use crate::store::{StoreError, ThreadKind};
use crate::turns::{normalize_stored_thread_title_override, thread_list_display_title};

/// JSON body for `PATCH /api/threads/{thread_id}` (`deny_unknown_fields`).
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PatchThreadBody {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub members: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ThreadPatchResponse {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub members: Vec<String>,
}

/// `PATCH /api/threads/{thread_id}`
pub async fn patch_thread(
    State(state): State<RuntimeApiState>,
    ApiPath(thread_id): ApiPath<String>,
    body: Bytes,
) -> impl IntoResponse {
    let parsed: PatchThreadBody = match parse_json_body(&body) {
        Ok(body) => body,
        Err(response) => return *response,
    };

    if parsed.title.is_none() && parsed.members.is_none() {
        return api_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "unprocessable_entity",
            "expected at least one of title or members",
        );
    }

    let stored_title = match parsed.title.as_deref() {
        Some(raw) => match normalize_stored_thread_title_override(raw) {
            Ok(title) => Some(title),
            Err(detail) => {
                return api_error(StatusCode::BAD_REQUEST, "bad_request", detail);
            }
        },
        None => None,
    };
    let members = parsed.members;

    let now_ms = crate::clock::unix_millis(state.clock().now());
    let (thread, updated_members, superseded_events, outbox) = match state
        .call_store(move |store| {
            let (thread, updated_members, _display_title, outbox) = store
                .update_group_thread_with_outbox(
                    &thread_id,
                    stored_title.as_deref(),
                    members.as_deref(),
                    thread_list_display_title,
                )?;
            let superseded_events = store.supersede_pending_approvals_for_excluded_members(
                &thread.id,
                &updated_members,
                now_ms,
            )?;
            Ok((thread, updated_members, superseded_events, outbox))
        })
        .await
    {
        Ok(result) => result,
        Err(error) => return store_thread_error_response(error),
    };

    for ev in superseded_events {
        state.event_bus().publish_with_seq(ev.seq, ev.event);
    }
    state.event_bus().publish_with_seq(outbox.seq, outbox.event);

    (
        StatusCode::OK,
        Json(ThreadPatchResponse {
            id: thread.id,
            kind: thread.kind.as_str().to_string(),
            title: thread.title,
            members: updated_members,
        }),
    )
        .into_response()
}

/// `DELETE /api/threads/{thread_id}`
pub async fn delete_thread(
    State(state): State<RuntimeApiState>,
    ApiPath(thread_id): ApiPath<String>,
) -> impl IntoResponse {
    let deleting_id = thread_id.clone();
    let now_ms = crate::clock::unix_millis(state.clock().now());
    let (superseded_events, outbox) = match state
        .call_store(move |store| {
            if store.get_thread(&deleting_id)?.kind == ThreadKind::Agent {
                return Err(StoreError::NotFound {
                    entity: format!("thread:{deleting_id}"),
                });
            }
            let superseded = store.supersede_pending_approvals_for_thread(&deleting_id, now_ms)?;
            let outbox = store.delete_thread_with_outbox(&deleting_id)?;
            Ok((superseded, outbox))
        })
        .await
    {
        Ok(pair) => pair,
        Err(error) => return store_thread_error_response(error),
    };

    state.cancel_dm_turns(Some(&thread_id), None);
    let (_, drained) = state
        .group_turn_queues()
        .cancel_and_drain_thread(&thread_id);
    drop(drained);

    for ev in superseded_events {
        state.event_bus().publish_with_seq(ev.seq, ev.event);
    }
    state.event_bus().publish_with_seq(outbox.seq, outbox.event);

    StatusCode::NO_CONTENT.into_response()
}

fn store_thread_error_response(err: StoreError) -> axum::response::Response {
    store_error_response(err)
}
