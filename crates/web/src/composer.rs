//! Chat composer ingress (`POST /api/turns`).
//!
//! Request body is **`agent_id` + `message` + optional `thread_id` + optional `skill_id`** (BYOK stays in settings).
//! Assistant output arrives on existing SSE `GET /api/events` after a successful POST.

use serde::{Deserialize, Serialize};

use crate::agents_model::AgentListItem;
use crate::bootstrap::{CircleSummary, CosmosView, ShellBootstrap};
use crate::cosmos::cosmos_html;
use crate::persona::Persona;

/// Path the composer must POST to (matches `crates/runtime` `post_turn` route).
pub const POST_TURNS_API_PATH: &str = "/api/turns";

/// Path the composer stop button must POST to (matches `crates/runtime` `post_turn_stop` route).
pub const POST_TURNS_STOP_API_PATH: &str = "/api/turns/stop";

/// Live skill catalog lookup (`GET /api/skills?agent=<id>` or `?circle=<thread_id>`).
pub const GET_SKILLS_API_PATH: &str = "/api/skills";

/// Image upload ingress (`POST` raw bytes + `Content-Type`).
pub const POST_ATTACHMENTS_API_PATH: &str = "/api/attachments";

/// Per-image size limit (5 MiB).
pub const IMAGE_ATTACHMENT_MAX_BYTES: u64 = 5_242_880;

/// Maximum images per composer send.
pub const IMAGE_ATTACHMENT_MAX_COUNT: usize = 6;

/// The images of one send may weigh this much together (20 MiB).
pub const IMAGE_ATTACHMENT_MAX_TOTAL_BYTES: u64 = 20 * 1024 * 1024;

/// Stored images are resized so that their longest side is at most this many pixels.
pub const IMAGE_ATTACHMENT_MAX_EDGE_PX: u32 = 1568;

/// Uploads announcing a wider or taller image are refused before decoding.
pub const IMAGE_ATTACHMENT_MAX_DECODE_PX: u32 = 12_000;

pub const IMAGE_ATTACHMENT_UNSUPPORTED_NOTICE: &str =
    "Only PNG, JPEG, GIF and WebP images are supported.";
pub const IMAGE_ATTACHMENT_TOO_LARGE_NOTICE: &str = "Images must be 5 MiB or smaller.";
pub const IMAGE_ATTACHMENT_TOO_MANY_NOTICE: &str = "You can attach up to 6 images per message.";
pub const IMAGE_ATTACHMENT_UNKNOWN_NOTICE: &str =
    "An image could not be found. Remove it and add it again.";
pub const IMAGE_ATTACHMENT_UPLOAD_FAILED_NOTICE: &str =
    "The image could not be uploaded. Try again.";
pub const IMAGE_ATTACHMENT_UNREADABLE_NOTICE: &str =
    "The image could not be read. Try another file.";
pub const IMAGE_ATTACHMENT_BUSY_NOTICE: &str = "Images can be added once the reply arrives.";
pub const IMAGE_ATTACHMENT_TOO_HEAVY_NOTICE: &str =
    "Images in one message must total 20 MiB or less.";
pub const IMAGE_ATTACHMENT_COMMAND_NOTICE: &str =
    "A skill command cannot carry images. Remove them or send without the command.";

/// Accessible names of a staged image and of its remove button; the script appends the number.
pub const IMAGE_ATTACHMENT_ALT_LABEL: &str = "Attached image";
pub const IMAGE_ATTACHMENT_REMOVE_LABEL: &str = "Remove image";

/// Announced while the composer works (`role="status"`).
pub const COMPOSER_SENDING_STATUS: &str = "Sending…";
pub const COMPOSER_UPLOADING_STATUS: &str = "Uploading image…";

/// JSON body for `POST /api/turns` — mirrors runtime [`PostTurnBody`]; no BYOK fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PostTurnRequestBody {
    pub agent_id: String,
    pub message: String,
    /// Group turns only; agent DM omits `thread_id` (canonical private channel per agent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    /// Server loads skill instructions from catalog; clients send id only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_id: Option<String>,
    /// Uploaded attachment ids in thumbnail order (max [`IMAGE_ATTACHMENT_MAX_COUNT`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_ids: Option<Vec<String>>,
}

/// Credential-shaped keys that must never appear in a composer-built POST body.
pub const FORBIDDEN_POST_TURN_BODY_KEYS: &[&str] = &[
    "api_key",
    "api-key",
    "byok",
    "authorization",
    "openrouter_api_key",
    "secret",
];

/// Instruction blob keys clients must never send (runtime `deny_unknown_fields`).
pub const SKILL_BLOB_FORBIDDEN_POST_TURN_BODY_KEYS: &[&str] = &[
    "skill_instructions",
    "skill_body",
    "instructions",
    "skill_text",
];

/// Build the sole allowed ingress JSON object for one user turn.
pub fn build_post_turn_request_body(
    agent_id: &str,
    message: &str,
    thread_id: Option<&str>,
    skill_id: Option<&str>,
    attachment_ids: Option<Vec<String>>,
) -> PostTurnRequestBody {
    let attachment_ids = attachment_ids.filter(|ids| !ids.is_empty());
    PostTurnRequestBody {
        agent_id: agent_id.to_string(),
        message: message.to_string(),
        thread_id: thread_id.filter(|id| !id.is_empty()).map(str::to_string),
        skill_id: skill_id.filter(|id| !id.is_empty()).map(str::to_string),
        attachment_ids,
    }
}

/// Serialize [`PostTurnRequestBody`] for `fetch`/HTTP clients (tests assert shape here).
pub fn post_turn_request_json(body: &PostTurnRequestBody) -> serde_json::Value {
    serde_json::to_value(body).unwrap_or(serde_json::Value::Null)
}

const ALLOWED_POST_TURN_BODY_KEYS: &[&str] = &[
    "agent_id",
    "message",
    "thread_id",
    "skill_id",
    "attachment_ids",
];

/// Returns true when the JSON object contains **only** `agent_id` and `message` (no secrets).
pub fn post_turn_request_json_is_agent_id_and_message_only(value: &serde_json::Value) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    if obj.len() != 2 {
        return false;
    }
    if !obj.contains_key("agent_id") || !obj.contains_key("message") {
        return false;
    }
    FORBIDDEN_POST_TURN_BODY_KEYS
        .iter()
        .all(|key| !obj.contains_key(*key))
}

/// Returns true when the JSON object uses only allowed ingress keys (optional `thread_id`).
pub fn post_turn_request_json_has_allowed_keys_only(value: &serde_json::Value) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    if obj.is_empty() || obj.len() > ALLOWED_POST_TURN_BODY_KEYS.len() {
        return false;
    }
    if !obj.contains_key("agent_id") || !obj.contains_key("message") {
        return false;
    }
    if !obj
        .keys()
        .all(|key| ALLOWED_POST_TURN_BODY_KEYS.contains(&key.as_str()))
    {
        return false;
    }
    FORBIDDEN_POST_TURN_BODY_KEYS
        .iter()
        .all(|key| !obj.contains_key(*key))
}

/// Returns true when the JSON object does not contain client-forged skill instruction blobs.
pub fn post_turn_request_json_has_no_skill_blob_keys(value: &serde_json::Value) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    SKILL_BLOB_FORBIDDEN_POST_TURN_BODY_KEYS
        .iter()
        .all(|key| !obj.contains_key(*key))
}

/// Composer command prefix that picks a workspace skill for one message: `/<id>` or `/<id> <message>`.
pub const SKILL_COMMAND_PREFIX: &str = "/";

/// Maximum length of a valid skill slug (`[a-zA-Z0-9_-]{1,64}`).
pub const SKILL_SLUG_MAX_LEN: usize = 64;

/// Whether `slug` is a valid skill directory / command identifier (`[a-zA-Z0-9_-]{1,64}`).
pub fn is_valid_skill_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= SKILL_SLUG_MAX_LEN
        && slug
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// UI sugar: `/<id>` or `/<id> <message>` → (`Some((id, full_trimmed_message))`).
/// Bare `/` returns `Some(("", ""))` so submit stays disabled while picking a skill.
/// Paths with internal slashes (e.g. `/workspace/bob/foo.txt`) are not skill commands (`None`).
fn parse_skill_slash_command(draft: &str) -> Option<(String, String)> {
    let trimmed = draft.trim();
    let after_slash = trimmed.strip_prefix(SKILL_COMMAND_PREFIX)?;
    if after_slash.is_empty() {
        return Some((String::new(), String::new()));
    }
    let first_token = after_slash.split_whitespace().next()?;
    if !is_valid_skill_slug(first_token) {
        return None;
    }
    Some((first_token.to_string(), trimmed.to_string()))
}

/// Resolve optional `skill_id` and user-visible message for one composer POST.
pub fn composer_turn_skill_id_and_message(
    draft: &str,
    selected_skill_id: Option<&str>,
) -> (Option<String>, String) {
    if let Some((slash_skill, full_message)) = parse_skill_slash_command(draft) {
        return (
            (!slash_skill.is_empty()).then_some(slash_skill),
            full_message,
        );
    }
    (
        selected_skill_id
            .filter(|id| !id.trim().is_empty())
            .map(str::to_string),
        draft.to_string(),
    )
}

/// Whether submit should be enabled for the current draft (slash remainder or plain message).
pub fn composer_submit_enabled_for_draft(
    draft: &str,
    selected_skill_id: Option<&str>,
    attachment_count: usize,
) -> bool {
    let (_, message) = composer_turn_skill_id_and_message(draft, selected_skill_id);
    composer_submit_enabled_with_attachments(&message, attachment_count)
}

/// Whether the composer should allow submitting the current draft (empty message blocked).
pub fn composer_submit_enabled(message: &str) -> bool {
    composer_submit_enabled_with_attachments(message, 0)
}

/// Submit when the draft has text and/or at least one uploaded attachment.
pub fn composer_submit_enabled_with_attachments(message: &str, attachment_count: usize) -> bool {
    !message.trim().is_empty() || attachment_count > 0
}

/// Client-side guard before attempting a seventh upload.
pub fn composer_refuses_another_attachment(pending_count: usize) -> bool {
    pending_count >= IMAGE_ATTACHMENT_MAX_COUNT
}

fn agent_row(id: &str, name: &str) -> AgentListItem {
    AgentListItem {
        id: id.to_string(),
        name: name.to_string(),
        title: String::new(),
        description: String::new(),
        persona: Persona::derived_from_seed(id),
    }
}

/// SSR test seam: production cosmos composer (`data-souffle`) for one agent DM.
pub fn cosmos_souffle_html_intimate(agent_id: &str) -> String {
    let bootstrap = ShellBootstrap {
        view: CosmosView::Intimate(agent_id.to_string()),
        agents: vec![agent_row(agent_id, agent_id)],
        ..Default::default()
    };
    cosmos_html(&bootstrap)
}

/// SSR test seam: production cosmos composer for a circle.
pub fn cosmos_souffle_html_circle(thread_id: &str, member_ids: &[&str]) -> String {
    let bootstrap = ShellBootstrap {
        view: CosmosView::Circle(thread_id.to_string()),
        agents: member_ids.iter().map(|id| agent_row(id, id)).collect(),
        circles: vec![CircleSummary {
            id: thread_id.to_string(),
            title: String::new(),
            member_ids: member_ids.iter().map(|id| id.to_string()).collect(),
        }],
        ..Default::default()
    };
    cosmos_html(&bootstrap)
}
