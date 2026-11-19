//! Public event contract consumed by the Leptos UI (SSE / bus).
//! Variants and their `type` discriminators are stable wire names.
//!
//! **TDD:** add or un-ignore serde round-trip tests under `crates/events/tests/` before
//! changing JSON shapes here.
//!
//! Gateway refusal uses the single wire discriminant **`tool.refused`** only (no `gateway.refuse`).
#![forbid(unsafe_code)]

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Maximum serialized JSON payload byte length accepted by [`RuntimeEvent::from_json_str`] (`1 MiB`).
pub const MAX_RUNTIME_EVENT_JSON_BYTES: usize = 1_048_576;

/// Maximum UTF-8 byte length of an event identifier or protocol token on the wire.
pub const EVENT_ID_MAX_BYTES: usize = 512;

/// Maximum number of attachments carried by a single [`UserMessage`] envelope.
pub const MAX_USER_MESSAGE_ATTACHMENTS: usize = 16;

fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

fn has_forbidden_id_chars(value: &str) -> bool {
    value.chars().any(|c| c.is_control() || is_bidi_control(c))
}

fn deserialize_bounded_id<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    if raw.len() > EVENT_ID_MAX_BYTES {
        return Err(serde::de::Error::custom(format!(
            "event identifier exceeds {EVENT_ID_MAX_BYTES} bytes"
        )));
    }
    if has_forbidden_id_chars(&raw) {
        return Err(serde::de::Error::custom(
            "event identifier must not contain control or bidirectional override characters",
        ));
    }
    Ok(raw)
}

fn deserialize_opt_id<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let Some(raw) = Option::<String>::deserialize(deserializer)? else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > EVENT_ID_MAX_BYTES {
        return Err(serde::de::Error::custom(format!(
            "event identifier exceeds {EVENT_ID_MAX_BYTES} bytes"
        )));
    }
    if has_forbidden_id_chars(trimmed) {
        return Err(serde::de::Error::custom(
            "event identifier must not contain control or bidirectional override characters",
        ));
    }
    if trimmed.len() == raw.len() {
        Ok(Some(raw))
    } else {
        Ok(Some(trimmed.to_string()))
    }
}

fn deserialize_bounded_attachments<'de, D>(
    deserializer: D,
) -> Result<Vec<MessageAttachment>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let items = Vec::<MessageAttachment>::deserialize(deserializer)?;
    if items.len() > MAX_USER_MESSAGE_ATTACHMENTS {
        return Err(serde::de::Error::custom(format!(
            "user message attachments exceed {MAX_USER_MESSAGE_ATTACHMENTS}"
        )));
    }
    Ok(items)
}

fn option_str_is_blank(value: &Option<String>) -> bool {
    value.as_deref().is_none_or(|s| s.trim().is_empty())
}

/// Top-level runtime event envelope (discriminated JSON on `type`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum RuntimeEvent {
    #[serde(rename = "message.delta")]
    MessageDelta(MessageDelta),
    #[serde(rename = "tool.start")]
    ToolStart(ToolStart),
    #[serde(rename = "tool.end")]
    ToolEnd(ToolEnd),
    #[serde(rename = "tool.refused")]
    ToolRefused(ToolRefused),
    #[serde(rename = "agent.status")]
    AgentStatus(AgentStatus),
    #[serde(rename = "thread.updated")]
    ThreadUpdated(ThreadUpdated),
    #[serde(rename = "thread.deleted")]
    ThreadDeleted(ThreadDeleted),
    /// Private `send_dm_to_user` from a group canal turn (not a canal row).
    #[serde(rename = "dm.sent")]
    DmSent(DmSent),
    /// Group `POST /api/turns` accepted; agent ingress may still be queued or running.
    #[serde(rename = "turn.accepted")]
    TurnAccepted(TurnAccepted),
    /// Turn ingress finished (DM or group; success or refusal).
    #[serde(rename = "turn.completed")]
    TurnCompleted(TurnCompleted),
    /// Server-computed agent presence (the only presence input the UI applies).
    #[serde(rename = "presence.changed")]
    PresenceChanged(PresenceChanged),
    /// A human user row was committed (DM or group); `attachments` omitted when empty.
    #[serde(rename = "message.user")]
    UserMessage(UserMessage),
    /// A committed user row was deleted (DM refused turn); always after its `message.user`.
    #[serde(rename = "message.user_removed")]
    UserMessageRemoved(UserMessageRemoved),
    /// Detectable SSE / broadcast loss or outbox cursor gap requiring snapshot resynchronization.
    #[serde(rename = "events.resync_required")]
    EventsResyncRequired(EventsResyncRequired),
    /// A routine was created, modified, run, or deleted (`type`: `routine.updated`).
    #[serde(rename = "routine.updated")]
    RoutineUpdated(RoutineUpdated),
    /// A vault secret or secret request was created, modified, fulfilled, or deleted (`type`: `vault.updated`).
    #[serde(rename = "vault.updated")]
    VaultUpdated(VaultUpdated),
    /// A terminal PTY tab or live `shell_exec` run changed state (`type`: `terminal.updated`).
    #[serde(rename = "terminal.updated")]
    TerminalUpdated(TerminalUpdated),
    /// A permission rule, posture, or approval request changed state (`type`: `permissions.updated`).
    #[serde(rename = "permissions.updated")]
    PermissionsUpdated(PermissionsUpdated),
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageDelta {
    #[serde(deserialize_with = "deserialize_bounded_id")]
    pub conversation_id: String,
    #[serde(deserialize_with = "deserialize_bounded_id")]
    pub message_id: String,
    #[serde(deserialize_with = "deserialize_bounded_id")]
    pub parent_message_id: String,
    pub delta: String,
    #[serde(
        default,
        deserialize_with = "deserialize_opt_id",
        skip_serializing_if = "option_str_is_blank"
    )]
    pub thread_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolStart {
    #[serde(deserialize_with = "deserialize_bounded_id")]
    pub call_id: String,
    #[serde(deserialize_with = "deserialize_bounded_id")]
    pub tool_name: String,
    pub arguments: Value,
    #[serde(
        default,
        deserialize_with = "deserialize_opt_id",
        skip_serializing_if = "option_str_is_blank"
    )]
    pub agent_id: Option<String>,
    #[serde(
        default,
        deserialize_with = "deserialize_opt_id",
        skip_serializing_if = "option_str_is_blank"
    )]
    pub thread_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolEnd {
    #[serde(deserialize_with = "deserialize_bounded_id")]
    pub call_id: String,
    pub ok: bool,
    pub result: Value,
    #[serde(
        default,
        deserialize_with = "deserialize_opt_id",
        skip_serializing_if = "option_str_is_blank"
    )]
    pub agent_id: Option<String>,
    #[serde(
        default,
        deserialize_with = "deserialize_opt_id",
        skip_serializing_if = "option_str_is_blank"
    )]
    pub thread_id: Option<String>,
}

/// Policy rule id when the gateway refuses without an explicit decision.
pub const TOOL_REFUSED_RULE_FAIL_CLOSED: &str = "gateway.fail_closed";

/// Gateway/policy refusal on the public bus (`type`: `tool.refused`).
///
/// Wire fields: `call_id`, `tool_name`, `reason`, `rule_id`, plus optional `agent_id` /
/// `thread_id` scope (omitted when unset).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolRefused {
    #[serde(deserialize_with = "deserialize_bounded_id")]
    pub call_id: String,
    #[serde(deserialize_with = "deserialize_bounded_id")]
    pub tool_name: String,
    pub reason: String,
    #[serde(deserialize_with = "deserialize_bounded_id")]
    pub rule_id: String,
    #[serde(
        default,
        deserialize_with = "deserialize_opt_id",
        skip_serializing_if = "option_str_is_blank"
    )]
    pub agent_id: Option<String>,
    #[serde(
        default,
        deserialize_with = "deserialize_opt_id",
        skip_serializing_if = "option_str_is_blank"
    )]
    pub thread_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentStatus {
    pub state: AgentState,
    pub detail: String,
    #[serde(
        default,
        deserialize_with = "deserialize_opt_id",
        skip_serializing_if = "option_str_is_blank"
    )]
    pub agent_id: Option<String>,
    #[serde(
        default,
        deserialize_with = "deserialize_opt_id",
        skip_serializing_if = "option_str_is_blank"
    )]
    pub thread_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentState {
    #[default]
    Idle,
    Running,
    Error,
    /// Background memory consolidation (dream worker).
    Dreaming,
    /// Waiting for a group wake slot in the current turn.
    Queued,
}

impl AgentState {
    pub const ALL: [AgentState; 5] = [
        AgentState::Idle,
        AgentState::Running,
        AgentState::Error,
        AgentState::Dreaming,
        AgentState::Queued,
    ];

    /// Wire name of this state.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            AgentState::Idle => "idle",
            AgentState::Running => "running",
            AgentState::Error => "error",
            AgentState::Dreaming => "dreaming",
            AgentState::Queued => "queued",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThreadUpdated {
    #[serde(deserialize_with = "deserialize_bounded_id")]
    pub id: String,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThreadDeleted {
    #[serde(deserialize_with = "deserialize_bounded_id")]
    pub id: String,
}

/// One image on a message: `GET /api/attachments/{id}` serves its bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageAttachment {
    #[serde(deserialize_with = "deserialize_bounded_id")]
    pub id: String,
    #[serde(deserialize_with = "deserialize_bounded_id")]
    pub mime: String,
}

/// Persisted user row as seen by the UI (same shape as the thread messages API row).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserMessage {
    #[serde(deserialize_with = "deserialize_bounded_id")]
    pub thread_id: String,
    #[serde(deserialize_with = "deserialize_bounded_id")]
    pub message_id: String,
    pub body: String,
    #[serde(deserialize_with = "deserialize_bounded_id")]
    pub created_at: String,
    /// Ordered by position; omitted when empty.
    #[serde(
        default,
        deserialize_with = "deserialize_bounded_attachments",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub attachments: Vec<MessageAttachment>,
}

/// Deleted user row: the UI drops the line it rendered from `message.user`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserMessageRemoved {
    #[serde(deserialize_with = "deserialize_bounded_id")]
    pub thread_id: String,
    #[serde(deserialize_with = "deserialize_bounded_id")]
    pub message_id: String,
}

/// User-visible notice: an agent stored a private DM while the user was in a group thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DmSent {
    #[serde(deserialize_with = "deserialize_bounded_id")]
    pub group_thread_id: String,
    #[serde(deserialize_with = "deserialize_bounded_id")]
    pub agent_id: String,
    pub agent_name: String,
    #[serde(deserialize_with = "deserialize_bounded_id")]
    pub dm_thread_id: String,
    pub preview: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnAccepted {
    #[serde(deserialize_with = "deserialize_bounded_id")]
    pub thread_id: String,
    #[serde(deserialize_with = "deserialize_bounded_id")]
    pub turn_id: String,
    pub queue_position: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnCompleted {
    #[serde(deserialize_with = "deserialize_bounded_id")]
    pub thread_id: String,
    #[serde(deserialize_with = "deserialize_bounded_id")]
    pub turn_id: String,
    #[serde(deserialize_with = "deserialize_bounded_id")]
    pub http_outcome: String,
}

/// `agent.status` detail: an LLM pass is in flight for this agent.
pub const AGENT_DETAIL_LLM_CALL: &str = "llm_call";
/// `agent.status` detail: the agent finished its turn.
pub const AGENT_DETAIL_TURN_DONE: &str = "turn_done";
/// `agent.status` detail: the dream worker is consolidating this agent's memory.
pub const AGENT_DETAIL_DREAMING: &str = "memory_consolidation";
/// `agent.status` detail: the agent waits for its wake in the current group turn.
pub const AGENT_DETAIL_WAKE_QUEUED: &str = "wake_queued";

/// Visible agent presence, computed by the server from lifecycle events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Presence {
    #[default]
    Idle,
    Queued,
    Thinking,
    Speaking,
    Tool,
    AwaitingApproval,
    Dreaming,
    Error,
}

impl Presence {
    pub const ALL: [Presence; 8] = [
        Presence::Idle,
        Presence::Queued,
        Presence::Thinking,
        Presence::Speaking,
        Presence::Tool,
        Presence::AwaitingApproval,
        Presence::Dreaming,
        Presence::Error,
    ];

    /// Wire / `data-agent-state` name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Presence::Idle => "idle",
            Presence::Queued => "queued",
            Presence::Thinking => "thinking",
            Presence::Speaking => "speaking",
            Presence::Tool => "tool",
            Presence::AwaitingApproval => "awaiting_approval",
            Presence::Dreaming => "dreaming",
            Presence::Error => "error",
        }
    }
}

/// Why an SSE subscriber must resynchronize from a server snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResyncReason {
    BroadcastLagged,
    CursorExpired,
    CursorAhead,
}

impl ResyncReason {
    pub const ALL: [ResyncReason; 3] = [
        ResyncReason::BroadcastLagged,
        ResyncReason::CursorExpired,
        ResyncReason::CursorAhead,
    ];

    /// Wire name of this resync reason.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            ResyncReason::BroadcastLagged => "broadcast_lagged",
            ResyncReason::CursorExpired => "cursor_expired",
            ResyncReason::CursorAhead => "cursor_ahead",
        }
    }
}

/// Detectable loss / cursor gap notification on the event stream (`type`: `events.resync_required`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventsResyncRequired {
    pub reason: ResyncReason,
    pub skipped: u64,
    pub latest_cursor: u64,
}

/// Closed status vocabulary for [`RoutineUpdated`] (`type`: `routine.updated`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutineEventStatus {
    Active,
    Paused,
    Parked,
    Completed,
    Running,
    Deleted,
}

impl RoutineEventStatus {
    pub const ALL: [RoutineEventStatus; 6] = [
        RoutineEventStatus::Active,
        RoutineEventStatus::Paused,
        RoutineEventStatus::Parked,
        RoutineEventStatus::Completed,
        RoutineEventStatus::Running,
        RoutineEventStatus::Deleted,
    ];

    /// Wire name of this routine event status.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            RoutineEventStatus::Active => "active",
            RoutineEventStatus::Paused => "paused",
            RoutineEventStatus::Parked => "parked",
            RoutineEventStatus::Completed => "completed",
            RoutineEventStatus::Running => "running",
            RoutineEventStatus::Deleted => "deleted",
        }
    }

    /// Parse a wire status string into [`RoutineEventStatus`].
    #[must_use]
    pub fn from_wire_str(raw: &str) -> Option<Self> {
        match raw.trim() {
            "active" => Some(Self::Active),
            "paused" => Some(Self::Paused),
            "parked" => Some(Self::Parked),
            "completed" => Some(Self::Completed),
            "running" => Some(Self::Running),
            "deleted" => Some(Self::Deleted),
            _ => None,
        }
    }
}

/// Routine state change notification on the event stream (`type`: `routine.updated`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutineUpdated {
    #[serde(deserialize_with = "deserialize_bounded_id")]
    pub routine_id: String,
    pub status: RoutineEventStatus,
}

/// Closed status vocabulary for [`VaultUpdated`] (`type`: `vault.updated`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VaultEventStatus {
    Stored,
    Deleted,
    Requested,
    Pending,
    Submitted,
    Declined,
    Cancelled,
}

impl VaultEventStatus {
    pub const ALL: [VaultEventStatus; 7] = [
        VaultEventStatus::Stored,
        VaultEventStatus::Deleted,
        VaultEventStatus::Requested,
        VaultEventStatus::Pending,
        VaultEventStatus::Submitted,
        VaultEventStatus::Declined,
        VaultEventStatus::Cancelled,
    ];

    /// Wire name of this vault event status.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            VaultEventStatus::Stored => "stored",
            VaultEventStatus::Deleted => "deleted",
            VaultEventStatus::Requested => "requested",
            VaultEventStatus::Pending => "pending",
            VaultEventStatus::Submitted => "submitted",
            VaultEventStatus::Declined => "declined",
            VaultEventStatus::Cancelled => "cancelled",
        }
    }

    /// Parse a wire status string into [`VaultEventStatus`].
    #[must_use]
    pub fn from_wire_str(raw: &str) -> Option<Self> {
        match raw.trim() {
            "stored" => Some(Self::Stored),
            "deleted" => Some(Self::Deleted),
            "requested" => Some(Self::Requested),
            "pending" => Some(Self::Pending),
            "submitted" => Some(Self::Submitted),
            "declined" => Some(Self::Declined),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }
}

/// Vault secret or request state change notification on the event stream (`type`: `vault.updated`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VaultUpdated {
    #[serde(deserialize_with = "deserialize_bounded_id")]
    pub scope: String,
    pub status: VaultEventStatus,
    #[serde(
        default,
        deserialize_with = "deserialize_opt_id",
        skip_serializing_if = "option_str_is_blank"
    )]
    pub thread_id: Option<String>,
}

/// Closed status vocabulary for [`TerminalUpdated`] (`type`: `terminal.updated`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalEventStatus {
    TabOpened,
    TabClosed,
    TabExited,
    PtyOutput,
    ExecStarted,
    ExecOutput,
    ExecFinished,
}

impl TerminalEventStatus {
    pub const ALL: [TerminalEventStatus; 7] = [
        TerminalEventStatus::TabOpened,
        TerminalEventStatus::TabClosed,
        TerminalEventStatus::TabExited,
        TerminalEventStatus::PtyOutput,
        TerminalEventStatus::ExecStarted,
        TerminalEventStatus::ExecOutput,
        TerminalEventStatus::ExecFinished,
    ];

    /// Wire name of this terminal event status.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            TerminalEventStatus::TabOpened => "tab_opened",
            TerminalEventStatus::TabClosed => "tab_closed",
            TerminalEventStatus::TabExited => "tab_exited",
            TerminalEventStatus::PtyOutput => "pty_output",
            TerminalEventStatus::ExecStarted => "exec_started",
            TerminalEventStatus::ExecOutput => "exec_output",
            TerminalEventStatus::ExecFinished => "exec_finished",
        }
    }
}

/// Terminal PTY tab or live `shell_exec` activity state change notification on the event stream (`type`: `terminal.updated`).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalUpdated {
    #[serde(deserialize_with = "deserialize_bounded_id")]
    pub agent_id: String,
    pub status: TerminalEventStatus,
    #[serde(
        default,
        deserialize_with = "deserialize_opt_id",
        skip_serializing_if = "option_str_is_blank"
    )]
    pub tab_id: Option<String>,
    #[serde(
        default,
        deserialize_with = "deserialize_opt_id",
        skip_serializing_if = "option_str_is_blank"
    )]
    pub exec_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    #[serde(default, skip_serializing_if = "option_str_is_blank")]
    pub chunk_b64: Option<String>,
}

impl fmt::Debug for TerminalUpdated {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_chunk = self
            .chunk_b64
            .as_ref()
            .map(|b64| format!("<redacted {} chars>", b64.len()));
        f.debug_struct("TerminalUpdated")
            .field("agent_id", &self.agent_id)
            .field("status", &self.status)
            .field("tab_id", &self.tab_id)
            .field("exec_id", &self.exec_id)
            .field("seq", &self.seq)
            .field("chunk_b64", &redacted_chunk)
            .finish()
    }
}

/// Closed status vocabulary for [`PermissionsUpdated`] (`type`: `permissions.updated`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionsEventStatus {
    RuleSaved,
    RuleDeleted,
    ApprovalRequested,
    ApprovalApproved,
    ApprovalEdited,
    ApprovalRejected,
    ApprovalSuperseded,
    WorkspaceEditReverted,
}

impl PermissionsEventStatus {
    pub const ALL: [PermissionsEventStatus; 8] = [
        PermissionsEventStatus::RuleSaved,
        PermissionsEventStatus::RuleDeleted,
        PermissionsEventStatus::ApprovalRequested,
        PermissionsEventStatus::ApprovalApproved,
        PermissionsEventStatus::ApprovalEdited,
        PermissionsEventStatus::ApprovalRejected,
        PermissionsEventStatus::ApprovalSuperseded,
        PermissionsEventStatus::WorkspaceEditReverted,
    ];

    /// Wire name of this permissions event status.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            PermissionsEventStatus::RuleSaved => "rule_saved",
            PermissionsEventStatus::RuleDeleted => "rule_deleted",
            PermissionsEventStatus::ApprovalRequested => "approval_requested",
            PermissionsEventStatus::ApprovalApproved => "approval_approved",
            PermissionsEventStatus::ApprovalEdited => "approval_edited",
            PermissionsEventStatus::ApprovalRejected => "approval_rejected",
            PermissionsEventStatus::ApprovalSuperseded => "approval_superseded",
            PermissionsEventStatus::WorkspaceEditReverted => "workspace_edit_reverted",
        }
    }

    /// Parse a wire status string into [`PermissionsEventStatus`].
    #[must_use]
    pub fn from_wire_str(raw: &str) -> Option<Self> {
        match raw.trim() {
            "rule_saved" => Some(Self::RuleSaved),
            "rule_deleted" => Some(Self::RuleDeleted),
            "approval_requested" => Some(Self::ApprovalRequested),
            "approval_approved" => Some(Self::ApprovalApproved),
            "approval_edited" => Some(Self::ApprovalEdited),
            "approval_rejected" => Some(Self::ApprovalRejected),
            "approval_superseded" => Some(Self::ApprovalSuperseded),
            "workspace_edit_reverted" => Some(Self::WorkspaceEditReverted),
            _ => None,
        }
    }
}

/// Permissions policy or approval state change notification on the event stream (`type`: `permissions.updated`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PermissionsUpdated {
    #[serde(deserialize_with = "deserialize_bounded_id")]
    pub scope: String,
    pub status: PermissionsEventStatus,
    #[serde(
        default,
        deserialize_with = "deserialize_opt_id",
        skip_serializing_if = "option_str_is_blank"
    )]
    pub thread_id: Option<String>,
    #[serde(
        default,
        deserialize_with = "deserialize_opt_id",
        skip_serializing_if = "option_str_is_blank"
    )]
    pub approval_id: Option<String>,
}

/// One server-side presence transition for one agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresenceChanged {
    #[serde(deserialize_with = "deserialize_bounded_id")]
    pub agent_id: String,
    #[serde(
        default,
        deserialize_with = "deserialize_opt_id",
        skip_serializing_if = "option_str_is_blank"
    )]
    pub thread_id: Option<String>,
    pub presence: Presence,
    #[serde(
        default,
        deserialize_with = "deserialize_opt_id",
        skip_serializing_if = "option_str_is_blank"
    )]
    pub tool_name: Option<String>,
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

fn normalize_opt_slot(slot: &mut Option<String>) {
    if let Some(existing) = slot {
        let trimmed = existing.trim();
        if trimmed.is_empty() {
            *slot = None;
        } else if trimmed.len() != existing.len() {
            *slot = Some(trimmed.to_string());
        }
    }
}

fn set_scope(
    slot_agent: &mut Option<String>,
    slot_thread: &mut Option<String>,
    agent_id: &str,
    thread_id: Option<&str>,
) {
    normalize_opt_slot(slot_agent);
    normalize_opt_slot(slot_thread);
    if let Some(agent_id) = non_empty(Some(agent_id)) {
        *slot_agent = Some(agent_id.to_string());
    }
    if let Some(thread_id) = non_empty(thread_id) {
        *slot_thread = Some(thread_id.to_string());
    }
}

impl RuntimeEvent {
    /// Parse a [`RuntimeEvent`] from JSON while enforcing [`MAX_RUNTIME_EVENT_JSON_BYTES`] upfront.
    pub fn from_json_str(raw: &str) -> Result<Self, serde_json::Error> {
        if raw.len() > MAX_RUNTIME_EVENT_JSON_BYTES {
            return Err(serde::de::Error::custom(format!(
                "runtime event JSON exceeds {MAX_RUNTIME_EVENT_JSON_BYTES} bytes"
            )));
        }
        serde_json::from_str(raw)
    }

    /// Stable wire discriminant (`"type"` JSON tag) for this event variant.
    #[must_use]
    pub const fn wire_type(&self) -> &'static str {
        match self {
            RuntimeEvent::MessageDelta(_) => "message.delta",
            RuntimeEvent::ToolStart(_) => "tool.start",
            RuntimeEvent::ToolEnd(_) => "tool.end",
            RuntimeEvent::ToolRefused(_) => "tool.refused",
            RuntimeEvent::AgentStatus(_) => "agent.status",
            RuntimeEvent::ThreadUpdated(_) => "thread.updated",
            RuntimeEvent::ThreadDeleted(_) => "thread.deleted",
            RuntimeEvent::DmSent(_) => "dm.sent",
            RuntimeEvent::TurnAccepted(_) => "turn.accepted",
            RuntimeEvent::TurnCompleted(_) => "turn.completed",
            RuntimeEvent::PresenceChanged(_) => "presence.changed",
            RuntimeEvent::UserMessage(_) => "message.user",
            RuntimeEvent::UserMessageRemoved(_) => "message.user_removed",
            RuntimeEvent::EventsResyncRequired(_) => "events.resync_required",
            RuntimeEvent::RoutineUpdated(_) => "routine.updated",
            RuntimeEvent::VaultUpdated(_) => "vault.updated",
            RuntimeEvent::TerminalUpdated(_) => "terminal.updated",
            RuntimeEvent::PermissionsUpdated(_) => "permissions.updated",
        }
    }

    /// Outbox indexing metadata `(event_type, thread_id, agent_id)` with empty identifiers normalized to `None`.
    #[must_use]
    pub fn outbox_metadata(&self) -> (&'static str, Option<&str>, Option<&str>) {
        let (thread_id, agent_id) = match self {
            RuntimeEvent::UserMessage(m) => (Some(m.thread_id.as_str()), None),
            RuntimeEvent::UserMessageRemoved(m) => (Some(m.thread_id.as_str()), None),
            RuntimeEvent::TurnAccepted(t) => (Some(t.thread_id.as_str()), None),
            RuntimeEvent::TurnCompleted(t) => (Some(t.thread_id.as_str()), None),
            RuntimeEvent::ThreadUpdated(t) => (Some(t.id.as_str()), None),
            RuntimeEvent::ThreadDeleted(t) => (Some(t.id.as_str()), None),
            RuntimeEvent::DmSent(d) => {
                (Some(d.group_thread_id.as_str()), Some(d.agent_id.as_str()))
            }
            RuntimeEvent::MessageDelta(d) => {
                (d.thread_id.as_deref(), Some(d.conversation_id.as_str()))
            }
            RuntimeEvent::ToolStart(t) => (t.thread_id.as_deref(), t.agent_id.as_deref()),
            RuntimeEvent::ToolEnd(t) => (t.thread_id.as_deref(), t.agent_id.as_deref()),
            RuntimeEvent::ToolRefused(t) => (t.thread_id.as_deref(), t.agent_id.as_deref()),
            RuntimeEvent::AgentStatus(s) => (s.thread_id.as_deref(), s.agent_id.as_deref()),
            RuntimeEvent::PresenceChanged(p) => (p.thread_id.as_deref(), Some(p.agent_id.as_str())),
            RuntimeEvent::EventsResyncRequired(_) | RuntimeEvent::RoutineUpdated(_) => (None, None),
            RuntimeEvent::VaultUpdated(v) => (
                v.thread_id.as_deref(),
                v.scope.trim().strip_prefix("agent:").map(str::trim),
            ),
            RuntimeEvent::TerminalUpdated(t) => (None, Some(t.agent_id.as_str())),
            RuntimeEvent::PermissionsUpdated(p) => (
                p.thread_id.as_deref(),
                p.scope.trim().strip_prefix("agent:").map(str::trim),
            ),
        };
        (self.wire_type(), non_empty(thread_id), non_empty(agent_id))
    }

    /// Attach the acting agent (and thread, when given) to lifecycle events.
    /// `message.delta` keeps a non-empty `conversation_id` as its agent (or fills it if empty) and gains the thread.
    #[must_use]
    pub fn with_agent_scope(mut self, agent_id: &str, thread_id: Option<&str>) -> Self {
        match &mut self {
            RuntimeEvent::ToolStart(e) => {
                set_scope(&mut e.agent_id, &mut e.thread_id, agent_id, thread_id)
            }
            RuntimeEvent::ToolEnd(e) => {
                set_scope(&mut e.agent_id, &mut e.thread_id, agent_id, thread_id)
            }
            RuntimeEvent::ToolRefused(e) => {
                set_scope(&mut e.agent_id, &mut e.thread_id, agent_id, thread_id)
            }
            RuntimeEvent::AgentStatus(e) => {
                set_scope(&mut e.agent_id, &mut e.thread_id, agent_id, thread_id)
            }
            RuntimeEvent::MessageDelta(e) => {
                let existing_trimmed = e.conversation_id.trim();
                if existing_trimmed.is_empty() {
                    e.conversation_id.clear();
                    if let Some(agent_id) = non_empty(Some(agent_id)) {
                        e.conversation_id = agent_id.to_string();
                    }
                } else if existing_trimmed.len() != e.conversation_id.len() {
                    e.conversation_id = existing_trimmed.to_string();
                }
                normalize_opt_slot(&mut e.thread_id);
                if let Some(thread_id) = non_empty(thread_id) {
                    e.thread_id = Some(thread_id.to_string());
                }
            }
            RuntimeEvent::ThreadUpdated(_)
            | RuntimeEvent::ThreadDeleted(_)
            | RuntimeEvent::DmSent(_)
            | RuntimeEvent::TurnAccepted(_)
            | RuntimeEvent::TurnCompleted(_)
            | RuntimeEvent::PresenceChanged(_)
            | RuntimeEvent::UserMessage(_)
            | RuntimeEvent::UserMessageRemoved(_)
            | RuntimeEvent::EventsResyncRequired(_)
            | RuntimeEvent::RoutineUpdated(_)
            | RuntimeEvent::VaultUpdated(_)
            | RuntimeEvent::TerminalUpdated(_)
            | RuntimeEvent::PermissionsUpdated(_) => {}
        }
        self
    }

    /// `(agent_id, thread_id)` of a lifecycle event; `None` when unscoped or not agent-bound.
    #[must_use]
    pub fn agent_scope(&self) -> Option<(&str, Option<&str>)> {
        let (agent, thread) = match self {
            RuntimeEvent::ToolStart(e) => (e.agent_id.as_deref(), e.thread_id.as_deref()),
            RuntimeEvent::ToolEnd(e) => (e.agent_id.as_deref(), e.thread_id.as_deref()),
            RuntimeEvent::ToolRefused(e) => (e.agent_id.as_deref(), e.thread_id.as_deref()),
            RuntimeEvent::AgentStatus(e) => (e.agent_id.as_deref(), e.thread_id.as_deref()),
            RuntimeEvent::MessageDelta(e) => {
                (Some(e.conversation_id.as_str()), e.thread_id.as_deref())
            }
            RuntimeEvent::ThreadUpdated(_)
            | RuntimeEvent::ThreadDeleted(_)
            | RuntimeEvent::DmSent(_)
            | RuntimeEvent::TurnAccepted(_)
            | RuntimeEvent::TurnCompleted(_)
            | RuntimeEvent::PresenceChanged(_)
            | RuntimeEvent::UserMessage(_)
            | RuntimeEvent::UserMessageRemoved(_)
            | RuntimeEvent::EventsResyncRequired(_)
            | RuntimeEvent::RoutineUpdated(_)
            | RuntimeEvent::VaultUpdated(_)
            | RuntimeEvent::TerminalUpdated(_)
            | RuntimeEvent::PermissionsUpdated(_) => (None, None),
        };
        non_empty(agent).map(|agent| (agent, non_empty(thread)))
    }
}
