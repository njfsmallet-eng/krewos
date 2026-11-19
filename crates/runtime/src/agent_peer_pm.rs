//! Agent↔agent private PM (`send_to_agent`) from group canal turns — hors canal (Soft bar Choice A).

use std::collections::HashMap;

use serde_json::{Value, json};

use crate::store::{SqliteStore, StoreError, Whisper};

/// Gateway tool: deliver text to one peer agent (never written to group canal `messages`).
pub const SEND_TO_AGENT_TOOL_NAME: &str = "send_to_agent";

/// Stable audit token before gateway `send_to_agent` execute.
pub const SEND_TO_AGENT_AUDIT_TOKEN: &str = "audit-send-to-agent";

/// System hint on group canal compile so the model can reach peer agents privately.
pub const SEND_TO_AGENT_TOOL_SYSTEM_HINT: &str = "You are in a shared group canal with members whose roles, memories, and tools differ from yours. Coordinate with them privately through send_to_agent instead of in the canal, on your own initiative: ask the member best placed for a fact, check, or action their role, memory, or tools cover better than yours; hand off a sub-task with the details the user does not need to read; or pass on information only one member needs. Keep the canal for what the user should read: answers, decisions, and results. Call send_to_agent with \"target\" (the member's name from Group members), \"message\" (a self-contained request or fact), and \"priority\" (true when they must act during this turn, for example to answer you or to post in the canal; false when it can wait for their next turn). A priority recipient only wakes after you finish your current response—never while your tool loop is still running—so finish your turn to let them act and never send follow-up reminders waiting on their reply. Never send acknowledgments, thanks, or anything already in the canal. One target per call; call it again for each recipient. Never post private message bodies in the canal unless the user explicitly asks you to.";

/// Tool result `note` when `priority_wake` is true (`complete_send_to_agent`).
pub const SEND_TO_AGENT_PRIORITY_WAKE_NOTE: &str = "Recipient will wake only after your current response finishes; they cannot run or reply during your tool loop—do not wait or send follow-up reminders.";

/// Tool result `note` when `priority_wake` is false (`complete_send_to_agent`).
pub const SEND_TO_AGENT_HELD_WAKE_NOTE: &str =
    "Held in recipient inbox until their next group turn.";

/// Tool result `note` when `priority: true` targets a member currently paused on a human card.
pub const SEND_TO_AGENT_PARKED_RECIPIENT_NOTE: &str = "Recipient is currently paused awaiting human approval in this circle and cannot wake right now; your message is held in their inbox and will be read once the user responds.";

/// Soft hint when a peer PM wake turn runs (async follow-up, not the user message).
pub const PEER_PM_WAKE_ADDRESSING_HINT: &str = "Another member sent you a private message (not visible in the canal) and woke you to act on it now. Do what it asks during this wake. When it asks you a question, answer the sender privately with send_to_agent (priority true when they wait on your answer to post). When it asks you to pass something on to another member, send it with send_to_agent and priority true if they must act during this turn. Post in the canal only when the user should see the result. Never send acknowledgments or repeat what the sender already knows. Do not repeat lines already posted in the canal. If nothing is required, call stay_silent.";

/// User-role text on peer PM wakes: must not replay the original `@Mention` user message (avoids duplicate canal lines).
pub const PEER_PM_WAKE_USER_MESSAGE_SYNTHETIC: &str = "Private peer-message wake for this group thread (not a new user message). Act on peer inbox and system hints only.";

/// OpenAI-compatible `tools[]` entry for [`SEND_TO_AGENT_TOOL_NAME`].
pub fn send_to_agent_openai_tool_wire() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": SEND_TO_AGENT_TOOL_NAME,
            "description": "Privately message one other member of this circle: ask for what their role, memory, or tools cover, hand off a sub-task, or pass on a fact only they need. Never shown in the group canal.",
            "parameters": {
                "type": "object",
                "properties": {
                    "target": {
                        "type": "string",
                        "description": "Recipient member name (as listed in Group members) or agent id; one peer only."
                    },
                    "message": {
                        "type": "string",
                        "description": "Private message body for the peer agent."
                    },
                    "priority": {
                        "type": "boolean",
                        "description": "When true, schedule the recipient to wake right after your current response finishes (they cannot run or reply while your tool loop is still active); when false, hold until their next group turn."
                    }
                },
                "required": ["target", "message", "priority"],
                "additionalProperties": false
            }
        }
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendToAgentParsed {
    pub target_agent_id: String,
    pub message: String,
    pub priority_wake: bool,
}

/// Parse and validate `send_to_agent` arguments (one target, non-empty message).
pub fn send_to_agent_from_arguments(arguments: &Value) -> Result<SendToAgentParsed, &'static str> {
    if arguments.get("targets").is_some() {
        return Err("one_target_per_call");
    }
    let target_value = arguments.get("target").ok_or("missing_target")?;
    if target_value.is_array() {
        return Err("one_target_per_call");
    }
    let target_raw = target_value
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("missing_target")?;
    let message = arguments
        .get("message")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("missing_message")?;
    let priority_wake = arguments
        .get("priority")
        .and_then(|v| v.as_bool())
        .ok_or("missing_priority")?;
    Ok(SendToAgentParsed {
        target_agent_id: target_raw.to_string(),
        message: message.to_string(),
        priority_wake,
    })
}

/// System prefix listing the PMs the acting agent already sent during the current user turn.
pub const PEER_SENT_THIS_TURN_SYSTEM_PREFIX: &str =
    "Private messages you already sent during this turn (not in the canal; do not resend them):\n";

/// One `- to {name}: {body}` line per PM sent this turn; `None` when nothing was sent.
pub fn sent_peer_messages_system_content(
    sent: &[Whisper],
    agent_names: &HashMap<String, String>,
) -> Option<String> {
    if sent.is_empty() {
        return None;
    }
    let lines: Vec<String> = sent
        .iter()
        .map(|pm| {
            let to = agent_names
                .get(&pm.to_agent_id)
                .map_or(pm.to_agent_id.as_str(), String::as_str);
            format!("- to {to}: {}", pm.body)
        })
        .collect();
    Some(format!(
        "{PEER_SENT_THIS_TURN_SYSTEM_PREFIX}{}",
        lines.join("\n")
    ))
}

/// System prefix for compacted peer inbox summary.
pub const PEER_INBOX_SUMMARY_SYSTEM_PREFIX: &str = "Private peer messages (summary):\n";

pub fn peer_inbox_summary_system_content(summary: &str) -> String {
    format!("{}{}", PEER_INBOX_SUMMARY_SYSTEM_PREFIX, summary.trim())
}

pub(crate) fn peer_inbox_summary_active(state: &crate::store::PeerInboxCompactionState) -> bool {
    !state.summary.trim().is_empty()
}

/// Which compile block a peer row lands in: `delivered = 1` rows were already rendered as new.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerLane {
    Seen,
    New,
}

impl PeerLane {
    pub fn of(row: &crate::store::PeerInboxRow) -> Self {
        if row.delivered {
            PeerLane::Seen
        } else {
            PeerLane::New
        }
    }
}

/// One peer row as a compile-time system line (hors canal).
pub fn peer_inbox_system_line(
    lane: PeerLane,
    from_name: &str,
    age: Option<&str>,
    body: &str,
) -> String {
    let lead = match lane {
        PeerLane::Seen => "Already seen private peer message",
        PeerLane::New => "New private peer message",
    };
    match age {
        Some(age) => format!("{lead} from {from_name} ({age}; not in the canal): {body}"),
        None => format!("{lead} from {from_name} (not in the canal): {body}"),
    }
}

/// Tail peer rows as system lines without ages (compaction budget estimates).
pub fn peer_inbox_tail_system_lines(
    tail_rows: &[crate::store::PeerInboxRow],
    from_name: impl Fn(&str) -> String,
) -> Vec<String> {
    tail_rows
        .iter()
        .map(|row| {
            peer_inbox_system_line(
                PeerLane::of(row),
                &from_name(&row.from_agent_id),
                None,
                &row.body,
            )
        })
        .collect()
}

/// Unix seconds of a store timestamp (`{secs}.{nanos}Z`); `None` for other formats.
pub fn store_timestamp_unix_secs(created_at: &str) -> Option<u64> {
    let (secs, rest) = created_at.split_once('.')?;
    if !rest.ends_with('Z') {
        return None;
    }
    secs.parse().ok()
}

/// Outcome of persisting a peer PM when checking recipient park status on the circle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistPeerPmOutcome {
    pub to_agent_id: String,
    pub recipient_parked: bool,
}

/// Persist a peer PM while downgrading `priority_wake` to held when the recipient currently has
/// an unresolved `pending` approval or Vault secret card on `group_thread_id`.
pub fn persist_send_to_agent_checked(
    store: &SqliteStore,
    group_thread_id: &str,
    from_agent_id: &str,
    parsed: &SendToAgentParsed,
    priority_wake: bool,
    created_at: Option<&str>,
) -> Result<PersistPeerPmOutcome, StoreError> {
    let target_id = store.resolve_agent_id(&parsed.target_agent_id)?;
    if from_agent_id == target_id {
        return Err(StoreError::BadRequest {
            detail: "send_to_agent target must not be self".into(),
        });
    }
    if !store.is_thread_member(group_thread_id, &target_id)? {
        return Err(StoreError::BadRequest {
            detail: "send_to_agent target must be a member of this group thread".into(),
        });
    }
    let recipient_parked =
        store.has_pending_interactive_card_on_thread(group_thread_id, &target_id)?;
    let effective_priority = priority_wake && !recipient_parked;
    store.insert_agent_peer_message_at(
        group_thread_id,
        from_agent_id,
        &target_id,
        &parsed.message,
        effective_priority,
        created_at,
    )?;
    Ok(PersistPeerPmOutcome {
        to_agent_id: target_id,
        recipient_parked,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::SqliteStore;

    fn temp_store() -> SqliteStore {
        let path = std::env::temp_dir().join(format!("krewos-peer-pm-unit-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let store = SqliteStore::open(&path).expect("open");
        store.migrate().expect("migrate");
        store
    }

    #[test]
    fn persist_send_to_agent_rejects_self_after_case_insensitive_resolve() {
        let store = temp_store();
        let jack = store.create_agent("jack").expect("jack");
        let jordan = store.create_agent("Jordan").expect("jordan");
        let (thread, _) = store
            .create_group_thread(&[jack.id.clone(), jordan.id.clone()])
            .expect("group");
        let parsed = SendToAgentParsed {
            target_agent_id: "Jack".into(),
            message: "hi".into(),
            priority_wake: false,
        };
        let err = persist_send_to_agent_checked(&store, &thread.id, &jack.id, &parsed, false, None)
            .expect_err("self");
        assert!(matches!(
            err,
            StoreError::BadRequest { detail } if detail == "send_to_agent target must not be self"
        ));
    }

    #[test]
    fn rejects_multiple_targets_field() {
        let err = send_to_agent_from_arguments(&json!({
            "targets": ["a", "b"],
            "target": "a",
            "message": "hi",
            "priority": false
        }))
        .expect_err("targets");
        assert_eq!(err, "one_target_per_call");
    }

    #[test]
    fn rejects_target_array() {
        let err = send_to_agent_from_arguments(&json!({
            "target": ["a", "b"],
            "message": "hi",
            "priority": true
        }))
        .expect_err("array");
        assert_eq!(err, "one_target_per_call");
    }
}
