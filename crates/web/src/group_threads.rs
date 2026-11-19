//! Group thread (circle) wire contract. API: `POST /api/threads`, `PATCH`/`DELETE /api/threads/{id}`.

use crate::bootstrap::query_escape;

/// Create group thread route (not under `/api/agents/{id}`).
pub const POST_THREADS_API_PATH: &str = "/api/threads";

/// Frozen PATCH/DELETE path template for thread rename/delete (progressive shell).
pub const THREADS_ITEM_PATH_TEMPLATE: &str = "/api/threads/{thread_id}";

/// Longest circle title the server keeps (characters); the rename field's `maxlength`.
pub const CIRCLE_TITLE_MAX_CHARS: usize = 60;

pub fn thread_item_api_path(thread_id: &str) -> String {
    THREADS_ITEM_PATH_TEMPLATE.replace("{thread_id}", &query_escape(thread_id))
}

/// JSON body for `POST /api/threads` group create (frozen contract).
pub fn group_create_request_json(members: &[String]) -> serde_json::Value {
    serde_json::json!({
        "kind": "group",
        "members": members,
    })
}

/// Group composer submit: non-empty message + selected thread (no `@` / picker targeting).
pub fn group_composer_submit_enabled(draft: &str, thread_id: &str) -> bool {
    !thread_id.trim().is_empty() && !draft.trim().is_empty()
}

/// Frozen group turn ingress — `agent_id` must not be sent from the shell.
pub fn group_turn_request_json(thread_id: &str, message: &str) -> serde_json::Value {
    serde_json::json!({
        "thread_id": thread_id,
        "message": message,
    })
}

pub const GROUP_MEMBERS_MIN: usize = 2;
pub const GROUP_MEMBERS_MAX: usize = 6;

/// Whether a member count satisfies the frozen group create contract.
pub fn group_create_member_count_valid(count: usize) -> bool {
    (GROUP_MEMBERS_MIN..=GROUP_MEMBERS_MAX).contains(&count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thread_item_api_path_percent_encodes_reserved_characters() {
        assert_eq!(thread_item_api_path("t-1"), "/api/threads/t-1");
        assert_eq!(
            thread_item_api_path("t/1?foo=bar"),
            "/api/threads/t%2F1%3Ffoo%3Dbar"
        );
    }
}
