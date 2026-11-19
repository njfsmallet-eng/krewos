//! Private `send_dm_to_user` tool from group canal turns → agent 1:1 thread (Room-vs-DM Soft).

use crate::agent_peer_pm::send_to_agent_openai_tool_wire;
use crate::agent_silence::stay_silent_openai_tool_wire;
use serde_json::{Value, json};

use crate::store::{SqliteStore, StoreError};

/// Soft system hint on 1:1 agent thread compile (not group canal).
pub const AGENT_PRIVATE_DM_SOFT_SYSTEM_HINT: &str = "This is a private 1:1 conversation with the user (not the shared group canal). Answer the user directly in plain language.";

/// Gateway tool: deliver text only on this agent's 1:1 thread with the user.
pub const SEND_DM_TO_USER_TOOL_NAME: &str = "send_dm_to_user";

/// Stable audit token before gateway `send_dm_to_user` execute.
pub const SEND_DM_TO_USER_AUDIT_TOKEN: &str = "audit-send-dm-to-user";

/// System hint on group canal compile so the model can reach the user privately.
pub const SEND_DM_TO_USER_TOOL_SYSTEM_HINT: &str = "You are in a shared group canal. \
To speak privately with the user, call send_dm_to_user with a \"message\" string. \
That text is stored only on your private 1:1 thread with the user and must not appear in the canal.";

/// OpenAI-compatible `tools[]` entry for [`SEND_DM_TO_USER_TOOL_NAME`].
pub fn send_dm_to_user_openai_tool_wire() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": SEND_DM_TO_USER_TOOL_NAME,
            "description": "Send a private message to the user on this agent's 1:1 thread (not visible in the group canal).",
            "parameters": {
                "type": "object",
                "properties": {
                    "message": {
                        "type": "string",
                        "description": "Private message body for the user."
                    }
                },
                "required": ["message"],
                "additionalProperties": false
            }
        }
    })
}

/// Merge optional ingress agent tools for one completion.
pub fn ingress_agent_tools_openai_wire(
    offer_send_dm: bool,
    offer_send_to_agent: bool,
    offer_stay_silent: bool,
    offer_shell_exec: bool,
) -> Option<Value> {
    let mut tools = Vec::new();
    if offer_send_dm {
        tools.push(send_dm_to_user_openai_tool_wire());
    }
    if offer_send_to_agent {
        tools.push(send_to_agent_openai_tool_wire());
    }
    if offer_stay_silent {
        tools.push(stay_silent_openai_tool_wire());
    }
    if offer_shell_exec {
        tools.push(crate::shell_exec::shell_exec_openai_tool_wire());
    }
    if tools.is_empty() {
        None
    } else {
        Some(Value::Array(tools))
    }
}

/// Parse `message` from `send_dm_to_user` arguments.
pub fn send_dm_message_from_arguments(arguments: &Value) -> Result<String, &'static str> {
    let message = arguments
        .get("message")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("missing_message")?;
    Ok(message.to_string())
}

/// Max characters in [`dm_sent_message_preview`] (UTF-8 safe truncation).
pub const DM_SENT_PREVIEW_MAX_LEN: usize = 120;

/// Short preview for `dm.sent` SSE (group canal → private DM).
pub fn dm_sent_message_preview(message: &str) -> String {
    let trimmed = message.trim();
    if trimmed.len() <= DM_SENT_PREVIEW_MAX_LEN {
        return trimmed.to_string();
    }
    let mut end = DM_SENT_PREVIEW_MAX_LEN;
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    let head = trimmed.get(..end).unwrap_or(trimmed);
    format!("{head}…")
}

/// Persist DM on the acting agent's oldest 1:1 thread (create if missing).
pub fn persist_send_dm_to_user(
    store: &SqliteStore,
    acting_agent_id: &str,
    message: &str,
) -> Result<String, StoreError> {
    store.persist_send_dm_to_user_thread(acting_agent_id, message)
}

/// Persisted DM thread id and resolved display name of the acting agent.
pub struct PersistedDmToUser {
    pub thread_id: String,
    pub agent_name: String,
}

/// Persist DM and look up the acting agent's display name in a single store operation.
pub fn persist_send_dm_to_user_with_agent_name(
    store: &SqliteStore,
    acting_agent_id: &str,
    message: &str,
) -> Result<PersistedDmToUser, StoreError> {
    let thread_id = persist_send_dm_to_user(store, acting_agent_id, message)?;
    let agent_name = store
        .get_agent(acting_agent_id)
        .ok()
        .map(|agent| agent.name)
        .unwrap_or_else(|| acting_agent_id.to_string());
    Ok(PersistedDmToUser {
        thread_id,
        agent_name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dm_sent_preview_truncates_on_char_boundary() {
        let long = "a".repeat(DM_SENT_PREVIEW_MAX_LEN + 10);
        let preview = dm_sent_message_preview(&long);
        assert!(preview.ends_with('…'));
        assert!(preview.len() <= DM_SENT_PREVIEW_MAX_LEN + '…'.len_utf8());
    }

    #[test]
    fn ingress_tools_wire_group_dm_only() {
        let tools = ingress_agent_tools_openai_wire(true, false, false, false).expect("tools");
        let names = tools
            .as_array()
            .expect("array")
            .iter()
            .map(|t| {
                t.pointer("/function/name")
                    .and_then(|v| v.as_str())
                    .expect("name")
            })
            .collect::<Vec<_>>();
        assert_eq!(names, vec![SEND_DM_TO_USER_TOOL_NAME]);
    }
}
