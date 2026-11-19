//! Group canal `stay_silent` tool — explicit silence without posting to the canal.

use serde_json::{Value, json};

/// Gateway tool: end this group wake without posting (canal silence).
pub const STAY_SILENT_TOOL_NAME: &str = "stay_silent";

/// Stable audit token before gateway `stay_silent` execute.
pub const STAY_SILENT_AUDIT_TOKEN: &str = "audit-stay-silent";

/// Tool result JSON when the model calls `stay_silent` on a wake where it was not offered (DM).
pub const STAY_SILENT_NOT_OFFERED_TOOL_RESULT: &str = r#"{"error":"tool_not_offered"}"#;

/// Soft system hint on group canal compile so the model can decline to post explicitly.
pub const STAY_SILENT_TOOL_SYSTEM_HINT: &str = "When you have nothing new to add to the group canal, call stay_silent instead of posting. \
Never repeat what was just said or restate what another member already posted. Optional \"reason\" \
is for your own notes only (not shown in the canal).";

/// OpenAI-compatible `tools[]` entry for [`STAY_SILENT_TOOL_NAME`].
pub fn stay_silent_openai_tool_wire() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": STAY_SILENT_TOOL_NAME,
            "description": "End this group wake without posting anything to the canal (you have nothing new to add).",
            "parameters": {
                "type": "object",
                "properties": {
                    "reason": {
                        "type": "string",
                        "description": "Optional private note (logged for debugging only, never shown)."
                    }
                },
                "additionalProperties": false
            }
        }
    })
}

/// Optional `reason` from `stay_silent` arguments (debug logging only).
pub fn stay_silent_reason_from_arguments(arguments: &Value) -> Option<String> {
    arguments
        .get("reason")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}
