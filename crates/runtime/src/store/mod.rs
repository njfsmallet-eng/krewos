//! SQLite persistence for agents, threads, and messages (MVP).
//!
//! BYOK / MCP server secrets / grant material must never be persisted as plaintext in this schema.

mod sqlite;

pub use sqlite::{
    AGENT_DISPLAY_NAME_MAX_LEN, ATTACHMENTS_DIR_NAME, AcceptDmTurnInput, AcceptDmTurnOutcome,
    AcceptGroupTurnInput, AcceptGroupTurnOutcome, Agent, AgentProfilePatch, AttachmentPurgeReport,
    AttachmentRef, AttachmentRow, DEFAULT_AGENT_SANDBOX_UID_BASE, DEFAULT_TRANSCRIPT_PAGE_LIMIT,
    DreamPeerRow, DreamThreadRow, DurableTurn, LATEST_SCHEMA_VERSION, MAX_BOOTSTRAP_WHISPERS,
    MAX_LLM_CONTEXT_MESSAGES, MAX_PERMISSION_MATCHER_CHARS, MAX_TRANSCRIPT_PAGE_LIMIT,
    MAX_WORKSPACE_EDIT_JOURNAL_PER_AGENT, Message, MessagePage, MessageRole, NewAgentProfile,
    NewToolAudit, OUTBOX_MAX_ROWS, OutboxEvent, OutboxReplay, PeerInboxCompactionState,
    PeerInboxRow, RetryTurnOutcome, SqliteStore, StoreError, TOOL_AUDIT_ARGUMENTS_MAX_CHARS,
    Thread, ThreadCompactionState, ThreadHistoryMessageHit, ThreadHistoryToolHit, ThreadKind,
    ToolAuditDecision, ToolAuditOutcome, ToolAuditRow, TurnStatus, UNAVAILABLE_FAIL_CLOSED_DETAIL,
    USER_MESSAGE_TURN_STATUS_AGENT_NOT_FOUND, USER_MESSAGE_TURN_STATUS_INTERRUPTED,
    USER_MESSAGE_TURN_STATUS_MISSING_BYOK, USER_MESSAGE_TURN_STATUS_SKILL_NOT_FOUND,
    USER_MESSAGE_TURN_STATUS_UPSTREAM_FAILED, USER_MESSAGE_TURN_STATUS_UPSTREAM_RATE_LIMITED,
    USER_MESSAGE_TURN_STATUS_UPSTREAM_REJECTED_IMAGES,
    USER_MESSAGE_TURN_STATUS_UPSTREAM_UNAUTHORIZED, USER_MESSAGE_TURN_STATUS_UPSTREAM_UNREACHABLE,
    Whisper, WhisperPage, agent_slug_from_name, compute_turn_request_hash,
    is_agent_name_combining_diacritic, normalize_agent_name, normalize_agent_name_no_trim,
    prepare_agent_display_name, store_timestamp_now,
};

/// Bundled DDL for tests and migration (no secret columns).
pub fn schema_sql() -> &'static str {
    include_str!("schema.sql")
}
