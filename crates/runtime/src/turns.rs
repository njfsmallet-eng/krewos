//! HTTP ingress for one agent turn (`POST /api/turns`).

use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use krewos_events::{RuntimeEvent, TurnCompleted};

use crate::agent_activity::TurnActivityGuard;
use crate::agent_dm::{AGENT_PRIVATE_DM_SOFT_SYSTEM_HINT, SEND_DM_TO_USER_TOOL_SYSTEM_HINT};
use crate::agent_identity::AgentIdentityProfile;
use crate::agent_identity::group_canal_speaking_member_identity_hint;
use crate::agent_loop::AGENT_NOT_FOUND_DETAIL;
use crate::agent_loop::{
    ByokCredentials, OneTurnLlmBackend, OneTurnOutcome, OneTurnRequest, OneTurnTestSeams,
    OneTurnToolGateway, StubByokProvider, idle_agent_status, missing_byok_agent_status,
    queued_agent_status, shared_mcp_tool_gateway,
};
use crate::agent_memory::load_agent_memory;
use crate::agent_peer_pm::{SEND_TO_AGENT_TOOL_SYSTEM_HINT, sent_peer_messages_system_content};
use crate::agent_silence::STAY_SILENT_TOOL_SYSTEM_HINT;
use crate::api_http_errors::api_error;
use crate::api_state::{DmThreadTurnGuard, RuntimeApiState};
use crate::application_services::{TurnSubmission, TurnSubmissionError};
use crate::compile_turn_messages::{
    CompileTranscriptOptions, CompileTurnInput, CompiledTurn, CurrentTurnInput,
    PeerInboxCompileInput, TurnSystemHints, compile_turn_with_report,
};
use crate::dream_jobs::DreamTrigger;
use crate::dream_worker::{enqueue_dream_in_store, log_dream_enqueue};
use crate::gateway::Gateway;
use crate::group_canal_multi_round::{
    group_canal_assistant_reply_duplicates_prior_post, group_canal_assistant_reply_is_silent,
};
use crate::group_mentions::{
    GROUP_ROOM_CANAL_SOFT_SYSTEM_HINT, GROUP_USER_PRIORITY_INTERRUPTION_SYSTEM_HINT,
    GroupAddressingHint, GroupThreadMember, canal_posters_since_user_message,
    format_group_members_roster, group_addressing_system_content, group_canal_already_posted_hint,
    group_circle_lead_hint, group_thread_member_id_names, load_group_thread_members_with_skills,
    resolve_group_turn_targets, with_workspace_skills,
};
use crate::group_turn_orchestrator::{
    GroupWakeScheduler, HopDepth, PriorityPmSent, Wake, WakeKind, WakeReport,
};
use crate::ids::AgentId;
use crate::ingress_mcp::{build_ingress_mcp_turn, ingress_mcp_matches_turn};
use crate::memory_ledger::{MemoryContext, load_rendered_memory_in_store};
use crate::openai_compat::OpenAiCompatProvider;
use crate::peer_inbox_compaction::{
    PeerInboxCompactionContext, apply_peer_inbox_compaction,
    plan_peer_inbox_compaction_in_store_with_workspace_agents_md,
    summarize_peer_inbox_for_compaction,
};
use crate::run_one_turn;
use crate::shell_exec::SHELL_EXEC_TOOL_SYSTEM_HINT;
use crate::skills::{
    SKILL_NOT_FOUND_DETAIL, SkillResolveError, available_skills_system_hint,
    resolve_skill_for_agent_post_turn, resolve_skill_for_group_post_turn,
    skill_instructions_for_agent, skill_not_found_agent_status,
};
use crate::store::ThreadCompactionState;
use crate::store::{
    AcceptDmTurnInput, AcceptDmTurnOutcome, AcceptGroupTurnInput, AcceptGroupTurnOutcome,
    DurableTurn, MAX_LLM_CONTEXT_MESSAGES, Message, RetryTurnOutcome, SqliteStore, StoreError,
    ThreadKind, TurnStatus, USER_MESSAGE_TURN_STATUS_AGENT_NOT_FOUND,
    USER_MESSAGE_TURN_STATUS_MISSING_BYOK, USER_MESSAGE_TURN_STATUS_SKILL_NOT_FOUND,
    USER_MESSAGE_TURN_STATUS_UPSTREAM_FAILED, USER_MESSAGE_TURN_STATUS_UPSTREAM_RATE_LIMITED,
    USER_MESSAGE_TURN_STATUS_UPSTREAM_REJECTED_IMAGES,
    USER_MESSAGE_TURN_STATUS_UPSTREAM_UNAUTHORIZED, USER_MESSAGE_TURN_STATUS_UPSTREAM_UNREACHABLE,
    compute_turn_request_hash,
};

const MISSING_BYOK_HTTP_DETAIL: &str = "byok_required";
use crate::thread_compaction::{
    TurnCompactionRequest, apply_thread_compaction, history_through_current_user_turn,
    plan_thread_compaction_at_turn_in_store, plan_thread_compaction_in_store_with_budget,
    summarize_for_compaction_with_redactor,
};
use crate::turn_trace::{
    GroupCanalStopReason, HttpTurnOutcome, LlmWakePhase, TurnKind, TurnTrace,
    http_outcome_from_one_turn, llm_trace_outcome, one_turn_outcome_code, redact_upstream_detail,
    turn_end_upstream_detail,
};
use std::collections::{BTreeSet, HashMap};
use std::time::Instant;

/// Wall clock in store-timestamp seconds (relative PM ages in group compiles).
fn unix_now_secs() -> u64 {
    crate::agent_peer_pm::store_timestamp_unix_secs(&crate::store::store_timestamp_now())
        .unwrap_or(0)
}

fn configured_server_byok(state: &RuntimeApiState) -> Option<ByokCredentials> {
    state
        .server_byok()
        .cloned()
        .filter(|credentials| !credentials.api_key().is_empty())
}

/// Publish a group refusal `agent.status` once per circle member, scoped to (member, thread), so
/// Presence attributes it; nothing is published when the members cannot be read.
fn publish_group_refusal_status(
    state: &RuntimeApiState,
    store: &SqliteStore,
    thread_id: &str,
    status: RuntimeEvent,
) {
    let members = store.list_thread_members(thread_id).unwrap_or_default();
    for member in members {
        state
            .event_bus()
            .publish(status.clone().with_agent_scope(&member, Some(thread_id)));
    }
}

fn refuse_agent_turn_missing_byok(
    state: &RuntimeApiState,
    agent_id: &str,
    trace: &TurnTrace,
) -> TurnIngressResult {
    state
        .event_bus()
        .publish(missing_byok_agent_status().with_agent_scope(agent_id, None));
    trace.log_end_agent(
        HttpTurnOutcome::RefusedMissingByok,
        "refused_missing_byok",
        0,
        "",
    );
    TurnIngressResult::Ok(TurnIngressSuccess {
        outcome: OneTurnOutcome::RefusedMissingByok,
        persisted_thread_id: None,
        user_message_id: None,
    })
}

/// JSON body for `POST /api/turns` — no BYOK fields (server settings only).
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PostTurnBody {
    /// Required for 1:1 (`kind=agent`) turns; ignored on group thread turns when `thread_id` is set.
    #[serde(default)]
    pub agent_id: Option<String>,
    pub message: String,
    /// Optional canonical DM thread id; when omitted, ingress uses find-or-create private thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    /// Server loads instruction text from the catalog; clients never send the blob.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_id: Option<String>,
    /// Uploaded images (`POST /api/attachments` ids) claimed by this user message, in order.
    /// With at least one image, `message` may be empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachment_ids: Vec<String>,
}

/// Max length for thread list `title` derived from the first user message on create.
pub const INGRESS_THREAD_TITLE_MAX_LEN: usize = 60;

/// Thread `title` for new threads: trimmed user message, truncated to [`INGRESS_THREAD_TITLE_MAX_LEN`] chars.
pub fn ingress_thread_title_from_user_message(message: &str) -> String {
    message
        .trim()
        .chars()
        .take(INGRESS_THREAD_TITLE_MAX_LEN)
        .collect()
}

/// Credential-shaped substrings that must never appear in thread list `title`.
pub const FORBIDDEN_INGRESS_TITLE_SUBSTRINGS: &[&str] = &[
    "api_key",
    "api-key",
    "authorization",
    "bearer",
    "openrouter_api_key",
    "stored_sentinel",
    "sk-",
];

/// List `title` must be exactly [`ingress_thread_title_from_user_message`] and not secret-shaped.
/// Normalize a user-supplied thread title override for `PATCH /api/threads/{id}`.
pub fn normalize_stored_thread_title_override(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.chars().count() > INGRESS_THREAD_TITLE_MAX_LEN {
        return Err("thread title exceeds max length");
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || c == '\n' || c == '\r')
    {
        return Err("thread title contains invalid characters");
    }
    let lower = trimmed.to_ascii_lowercase();
    for pattern in FORBIDDEN_INGRESS_TITLE_SUBSTRINGS {
        if lower.contains(pattern) {
            return Err("thread title contains forbidden substring");
        }
    }
    Ok(trimmed.to_string())
}

/// Display title for thread list: stored override, else derived from first user message, else id.
pub fn thread_list_display_title(
    stored_title: &str,
    first_user_message_body: Option<&str>,
    thread_id: &str,
) -> String {
    if !stored_title.is_empty() {
        return stored_title.to_string();
    }
    first_user_message_body
        .map(ingress_thread_title_from_user_message)
        .unwrap_or_else(|| thread_id.to_string())
}

pub fn ingress_thread_title_red_safe(title: &str, user_message: &str) -> bool {
    if ingress_thread_title_from_user_message(user_message) != title {
        return false;
    }
    let lower = title.to_ascii_lowercase();
    for pattern in FORBIDDEN_INGRESS_TITLE_SUBSTRINGS {
        if lower.contains(pattern) {
            return false;
        }
    }
    true
}

/// Stable parent message id for ingress MVP (all turns map here until thread store exists).
pub const INGRESS_PARENT_MESSAGE_ID: &str = "msg-user-ingress";

const STUB_ASSISTANT_REPLY: &str = "assistant-red-reply";

/// Public HTTP outcome (no secrets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum PostTurnResponse {
    Completed {
        #[serde(skip_serializing_if = "Option::is_none")]
        assistant_message_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        thread_id: Option<String>,
    },
    Accepted {
        turn_id: String,
        thread_id: String,
        queue_position: u32,
    },
}

/// `POST /api/turns` success body: the outcome plus, at the JSON root, the persisted human user
/// Row id (same id as `message.user.message_id`), omitted when no user row was persisted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct PostTurnSuccessBody {
    #[serde(flatten)]
    outcome: PostTurnResponse,
    #[serde(skip_serializing_if = "Option::is_none")]
    user_message_id: Option<String>,
}

impl PostTurnResponse {
    fn try_completed(outcome: OneTurnOutcome, persisted_thread_id: Option<String>) -> Option<Self> {
        let OneTurnOutcome::Completed {
            assistant_message_id,
            assistant_text,
            assistant_message_created_at: _,
        } = outcome
        else {
            return None;
        };
        Some(Self::Completed {
            assistant_message_id: if group_canal_assistant_reply_is_silent(assistant_text.as_str())
            {
                None
            } else {
                Some(assistant_message_id)
            },
            thread_id: persisted_thread_id,
        })
    }
}

fn upstream_error_code(kind: crate::openai_compat::UpstreamFailureKind) -> &'static str {
    use crate::openai_compat::UpstreamFailureKind;
    match kind {
        UpstreamFailureKind::Unauthorized => USER_MESSAGE_TURN_STATUS_UPSTREAM_UNAUTHORIZED,
        UpstreamFailureKind::RateLimited => USER_MESSAGE_TURN_STATUS_UPSTREAM_RATE_LIMITED,
        UpstreamFailureKind::Unreachable => USER_MESSAGE_TURN_STATUS_UPSTREAM_UNREACHABLE,
        UpstreamFailureKind::Other => USER_MESSAGE_TURN_STATUS_UPSTREAM_FAILED,
        UpstreamFailureKind::RejectedImages => USER_MESSAGE_TURN_STATUS_UPSTREAM_REJECTED_IMAGES,
    }
}

/// A provider refusal on a turn that sent images is reported as `upstream_rejected_images` only
/// When it plausibly is about them: a 400 / 415 / 422 whose body names images, and is not about
/// The context window. Anything else (unknown model, bad tool schema…) stays the generic failure.
/// There is no text-only retry.
fn classify_rejected_images(outcome: OneTurnOutcome, turn_has_images: bool) -> OneTurnOutcome {
    match outcome {
        OneTurnOutcome::FailedUpstream {
            kind: crate::openai_compat::UpstreamFailureKind::Other,
            detail,
        } if turn_has_images
            && upstream_detail_refuses_images(&detail)
            && !upstream_detail_is_context_length(&detail) =>
        {
            OneTurnOutcome::FailedUpstream {
                kind: crate::openai_compat::UpstreamFailureKind::RejectedImages,
                detail,
            }
        }
        other => other,
    }
}

/// `http <status> <body>` (see `openai_compat`): a request-shape refusal that mentions images.
fn upstream_detail_refuses_images(detail: &str) -> bool {
    let refusal = ["http 400", "http 415", "http 422"]
        .iter()
        .any(|status| detail.starts_with(status));
    let lower = detail.to_ascii_lowercase();
    refusal
        && ["image", "vision", "multimodal"]
            .iter()
            .any(|needle| lower.contains(needle))
}

/// A 4xx that is about the context window, not the images: keep the generic upstream failure.
fn upstream_detail_is_context_length(detail: &str) -> bool {
    let lower = detail.to_ascii_lowercase();
    [
        "context_length_exceeded",
        "maximum context length",
        "context window",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn turn_status_for_outcome(outcome: &OneTurnOutcome) -> &'static str {
    match outcome {
        OneTurnOutcome::FailedUpstream { kind, .. } => upstream_error_code(*kind),
        OneTurnOutcome::RefusedMissingByok => USER_MESSAGE_TURN_STATUS_MISSING_BYOK,
        OneTurnOutcome::RefusedSkillNotFound => USER_MESSAGE_TURN_STATUS_SKILL_NOT_FOUND,
        OneTurnOutcome::RefusedAgentNotFound => USER_MESSAGE_TURN_STATUS_AGENT_NOT_FOUND,
        OneTurnOutcome::Completed { .. } => USER_MESSAGE_TURN_STATUS_UPSTREAM_FAILED,
    }
}

fn failed_upstream_code_and_detail(
    kind: crate::openai_compat::UpstreamFailureKind,
    detail: &str,
) -> (&'static str, String) {
    let user_detail = match kind {
        crate::openai_compat::UpstreamFailureKind::Unauthorized => {
            "llm provider unauthorized".to_string()
        }
        _ => redact_upstream_detail(detail),
    };
    (upstream_error_code(kind), user_detail)
}

fn turn_ingress_error_response(outcome: &OneTurnOutcome) -> axum::response::Response {
    match outcome {
        OneTurnOutcome::FailedUpstream { kind, detail } => {
            let (code, user_detail) = failed_upstream_code_and_detail(*kind, detail);
            api_error(StatusCode::BAD_GATEWAY, code, user_detail)
        }
        OneTurnOutcome::RefusedMissingByok => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "missing_byok",
            MISSING_BYOK_HTTP_DETAIL,
        ),
        OneTurnOutcome::RefusedSkillNotFound => api_error(
            StatusCode::BAD_REQUEST,
            "skill_not_found",
            SKILL_NOT_FOUND_DETAIL,
        ),
        OneTurnOutcome::RefusedAgentNotFound => api_error(
            StatusCode::NOT_FOUND,
            "agent_not_found",
            AGENT_NOT_FOUND_DETAIL,
        ),
        OneTurnOutcome::Completed { .. } => {
            crate::api_http_errors::internal_api_error("unexpected completed outcome on error path")
        }
    }
}

fn turn_ingress_http_response(success: TurnIngressSuccess) -> axum::response::Response {
    match &success.outcome {
        OneTurnOutcome::Completed { .. } => {
            match PostTurnResponse::try_completed(success.outcome, success.persisted_thread_id) {
                Some(outcome) => (
                    StatusCode::OK,
                    Json(PostTurnSuccessBody {
                        outcome,
                        user_message_id: success.user_message_id,
                    }),
                )
                    .into_response(),
                None => crate::api_http_errors::internal_api_error(
                    "turn ingress completed outcome could not be serialized",
                ),
            }
        }
        // The user row stays persisted (marked with `turn_status`): the root `user_message_id`
        // Lets the front clear its composer. Refusals delete the row and carry no id.
        OneTurnOutcome::FailedUpstream { kind, detail } => match success.user_message_id {
            Some(user_message_id) => {
                let (code, user_detail) = failed_upstream_code_and_detail(*kind, detail);
                (
                    StatusCode::BAD_GATEWAY,
                    Json(serde_json::json!({
                        "error": code,
                        "detail": user_detail,
                        "user_message_id": user_message_id,
                    })),
                )
                    .into_response()
            }
            None => turn_ingress_error_response(&success.outcome),
        },
        _ => turn_ingress_error_response(&success.outcome),
    }
}

fn mark_dm_user_turn_failure(
    store: &SqliteStore,
    thread_id: &str,
    user_message_id: &str,
    outcome: &OneTurnOutcome,
) -> Result<(), StoreError> {
    store.mark_user_message_turn_status(
        thread_id,
        user_message_id,
        turn_status_for_outcome(outcome),
    )
}

/// Group canal user row: set `turn_status` only when every opening/continuation wake failed upstream
/// (at least one `Completed` — reply or stay_silent — leaves status unset).
fn group_canal_user_turn_failure_to_mark(outcomes: &[OneTurnOutcome]) -> Option<&OneTurnOutcome> {
    if outcomes.is_empty() {
        return None;
    }
    if outcomes
        .iter()
        .any(|o| matches!(o, OneTurnOutcome::Completed { .. }))
    {
        return None;
    }
    if outcomes
        .iter()
        .all(|o| matches!(o, OneTurnOutcome::FailedUpstream { .. }))
    {
        return outcomes.first();
    }
    None
}

/// Successful turn ingress (`POST /api/turns`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnIngressSuccess {
    pub outcome: OneTurnOutcome,
    /// Thread that received persisted messages when SQLite is configured.
    pub persisted_thread_id: Option<String>,
    /// Persisted human user row of this turn (`message.user.message_id`), if any.
    pub user_message_id: Option<String>,
}

/// Result of shared turn ingress (`POST /api/turns`).
pub enum TurnIngressResult {
    Ok(TurnIngressSuccess),
    StorePrecondition(StoreError),
    Persist(StoreError),
    TurnInProgress,
    /// Every global turn slot is in use; nothing was persisted.
    RuntimeBusy,
}

const TURN_IN_PROGRESS_DETAIL: &str =
    "a private turn is already running on this conversation thread";

/// Group turn after the user row is persisted, waiting in the per-thread queue.
#[derive(Clone)]
pub struct GroupTurnPrepared {
    pub turn_id: String,
    pub body: PostTurnBody,
    pub thread_id: String,
    pub skill_instructions: Option<String>,
    pub user_message_id: String,
    pub user_message_created_at: String,
    pub members: Vec<String>,
    pub thread_members: Vec<GroupThreadMember>,
    pub members_to_run: Vec<String>,
    pub group_addressing_broadcast: bool,
    pub accepted_outbox_seq: Option<u64>,
    /// `true` for internal `[Permissions: ...]` / `[Vault: ...]` continuations (never trigger mid-task compaction).
    pub is_system_continuation: bool,
}

/// Per-user-turn state shared by the group member wakes.
struct GroupTurnPeerOrchestration {
    /// Persisted user row of this ingress (kept in every member prompt, never re-appended).
    current_user_message_id: String,
    /// `created_at` of that user row: PMs sent at or after it belong to this turn.
    user_message_created_at: String,
    /// Chains monotonic assistant `created_at` for one user ingress (wake start order).
    canal_message_slot_cursor: Option<String>,
    /// Hop depth of the wake being executed (PMs it sends are one hop deeper).
    wake_depth: HopDepth,
    /// Priority PMs the gateway recorded during the last wake (drained into its report).
    priority_pms_sent: Vec<PriorityPmSent>,
    /// Shared per-turn tool time, tool-call count, and MCP stdio restart budget across all wakes.
    turn_budget: crate::agent_loop::SharedTurnBudget,
    /// Whether this user turn preempted an in-flight prior group turn.
    user_preempted_prior_turn: bool,
    /// Stop generation when this group turn began (incremented by `POST /api/turns/stop`).
    turn_start_stop_generation: u64,
    /// Whether the most recently executed wake was preempted while `run_one_turn` was in flight.
    wake_preempted: bool,
    /// Originating peer agent ID when the current wake was triggered by a peer (`PeerPm` or `Continuation`).
    current_wake_origin_agent_id: Option<String>,
    /// Most recent member who posted on the canal during this turn (origin for `Continuation` wakes).
    last_canal_poster_agent_id: Option<String>,
    /// Whether the most recently executed wake parked on `Ask` awaiting human approval.
    wake_approval_paused: bool,
}

/// `true` when default ingress is capable of wiring MCP `tool_gateway` + [`Gateway`] on [`run_one_turn`].
/// Opt-in per turn via server MCP config / test fixture — not active on every turn.
pub fn turn_ingress_mcp_tool_gateway_wired() -> bool {
    true
}

/// One code path for agent (DM) turns.
/// Group threads only run through the per-thread queue of `POST /api/turns` and are rejected here.
pub async fn run_turn_ingress(state: &RuntimeApiState, body: PostTurnBody) -> TurnIngressResult {
    let trace = TurnTrace::new();
    let message_len = body.message.len();
    trace.log_start(TurnKind::Agent, body.thread_id.as_deref(), message_len);
    run_agent_turn_ingress(state, body, &trace).await
}

/// Per-turn inputs shared by every member wake of one group user message.
struct GroupWakeContext<'a> {
    state: &'a RuntimeApiState,
    thread_id: &'a str,
    body: &'a PostTurnBody,
    group_addressing_broadcast: bool,
    thread_members: &'a [GroupThreadMember],
    trace: &'a TurnTrace,
}

/// Run one scheduled wake: LLM call, then persist the canal post **before** reporting the
/// Priority PMs it sent, so PM-woken recipients see the sender's canal line.
async fn run_group_member_wake(
    ctx: &GroupWakeContext<'_>,
    wake: &Wake,
    wake_index: usize,
    peer_orch: &mut GroupTurnPeerOrchestration,
) -> Result<(WakeReport, OneTurnOutcome), TurnIngressResult> {
    let (addressing_hint, phase, continuation_wake) = match &wake.kind {
        WakeKind::Opening if ctx.group_addressing_broadcast => (
            GroupAddressingHint::BroadcastOptional,
            LlmWakePhase::GroupCanalOpening,
            false,
        ),
        WakeKind::Opening => (
            GroupAddressingHint::Mentioned,
            LlmWakePhase::GroupCanalOpening,
            false,
        ),
        WakeKind::Continuation => (
            GroupAddressingHint::CanalContinuationRound,
            LlmWakePhase::GroupCanalContinuation,
            true,
        ),
        WakeKind::PeerPm { .. } => (
            GroupAddressingHint::PeerPmWake,
            LlmWakePhase::GroupPeerPmPriority,
            false,
        ),
    };
    let member_body = PostTurnBody {
        agent_id: Some(wake.member_id.clone()),
        message: ctx.body.message.clone(),
        thread_id: Some(ctx.thread_id.to_string()),
        skill_id: ctx.body.skill_id.clone(),
        attachment_ids: ctx.body.attachment_ids.clone(),
    };
    let member_skill_instructions = (!continuation_wake)
        .then(|| {
            ctx.body.skill_id.as_deref().and_then(|slug| {
                skill_instructions_for_agent(ctx.state.workspace_root(), &wake.member_id, slug)
            })
        })
        .flatten();
    if ctx.state.group_turn_queues().stop_generation(ctx.thread_id)
        <= peer_orch.turn_start_stop_generation
    {
        compact_peer_inbox_for_member(
            ctx.state,
            ctx.thread_id,
            ctx.body,
            member_skill_instructions.as_deref(),
            &wake.member_id,
        )
        .await;
    }
    let member_id = AgentId::parse(&wake.member_id)
        .ok_or_else(|| TurnIngressResult::StorePrecondition(agent_id_required()))?;
    peer_orch.wake_depth = wake.kind.hop_depth();
    peer_orch.wake_preempted = false;
    peer_orch.wake_approval_paused = false;
    peer_orch.current_wake_origin_agent_id = match &wake.kind {
        WakeKind::Opening => None,
        WakeKind::Continuation => peer_orch
            .last_canal_poster_agent_id
            .clone()
            .filter(|id| id != &wake.member_id),
        WakeKind::PeerPm { from_agent_id, .. } => Some(from_agent_id.clone()),
    };
    let outcome = execute_turn_llm(
        ctx.state,
        &member_id,
        &member_body,
        member_skill_instructions,
        Some(addressing_hint),
        Some(ctx.thread_members),
        Some(ctx.thread_id),
        None,
        ExecuteTurnLlmTrace {
            trace: ctx.trace,
            phase,
            group_wake: true,
            continuation_wake,
            peer_orch: Some(&mut *peer_orch),
            routine_context: None,
            dm_preempt_watch: None,
        },
    )
    .await
    .map_err(TurnIngressResult::Persist)?;

    let posted = if peer_orch.wake_preempted {
        peer_orch.priority_pms_sent.clear();
        false
    } else {
        let persist_thread = ctx.thread_id.to_owned();
        let persist_member = wake.member_id.clone();
        let current_user = peer_orch.current_user_message_id.clone();
        let persisted_outcome = outcome.clone();
        let mut slot_cursor = peer_orch.canal_message_slot_cursor.clone();
        let (posted, updated_cursor) = ctx
            .state
            .call_store(move |store| {
                let mut posted = false;
                if let OneTurnOutcome::Completed {
                    assistant_text,
                    assistant_message_id,
                    assistant_message_created_at,
                    ..
                } = &persisted_outcome
                {
                    let history = store.list_messages_for_thread_from_watermark(
                        &persist_thread,
                        Some(current_user.as_str()),
                        MAX_LLM_CONTEXT_MESSAGES,
                    )?;
                    let duplicate = group_canal_assistant_reply_duplicates_prior_post(
                        &history,
                        &current_user,
                        &persist_member,
                        assistant_text,
                    );
                    if !group_canal_assistant_reply_is_silent(assistant_text) && !duplicate {
                        let created_at = assistant_message_created_at.as_deref().map(|slot| {
                            crate::store::SqliteStore::settle_group_canal_message_slot(
                                slot,
                                &mut slot_cursor,
                            )
                        });
                        store.append_group_turn_assistant_message_with_id(
                            &persist_thread,
                            &persist_member,
                            assistant_text,
                            Some(assistant_message_id.as_str()),
                            created_at.as_deref(),
                        )?;
                        posted = true;
                    }
                }
                Ok((posted, slot_cursor))
            })
            .await
            .map_err(TurnIngressResult::Persist)?;
        peer_orch.canal_message_slot_cursor = updated_cursor;
        posted
    };
    match &wake.kind {
        WakeKind::Opening | WakeKind::Continuation => {
            ctx.trace
                .log_group_wake(wake_index, &wake.member_id, posted);
        }
        WakeKind::PeerPm {
            from_agent_id,
            depth,
        } => {
            ctx.trace.log_peer_pm_wake(
                wake_index,
                from_agent_id,
                &wake.member_id,
                depth.get(),
                posted,
            );
        }
    }
    let report = if peer_orch.wake_approval_paused {
        WakeReport {
            posted: false,
            priority_pms: std::mem::take(&mut peer_orch.priority_pms_sent),
        }
    } else {
        if posted {
            peer_orch.last_canal_poster_agent_id = Some(wake.member_id.clone());
        }
        WakeReport {
            posted,
            priority_pms: std::mem::take(&mut peer_orch.priority_pms_sent),
        }
    };
    Ok((report, outcome))
}

fn count_assistant_messages_on_thread(store: &crate::store::SqliteStore, thread_id: &str) -> usize {
    store
        .count_assistant_messages_for_thread(thread_id)
        .unwrap_or(0)
}

/// Group canal fan-out may post assistant rows then fail on a later wake LLM call; HTTP must still
/// Return `completed` when this turn added assistants ( composer stays empty).
fn group_turn_http_outcome(
    last_outcome: OneTurnOutcome,
    thread_id: &str,
    store: &crate::store::SqliteStore,
    assistants_before_turn: usize,
) -> OneTurnOutcome {
    let Ok(assistant_count) = store.count_assistant_messages_for_thread(thread_id) else {
        return last_outcome;
    };
    if assistant_count <= assistants_before_turn {
        return last_outcome;
    }
    let Ok(Some(assistant_message_id)) = store.latest_assistant_message_id_for_thread(thread_id)
    else {
        return last_outcome;
    };
    OneTurnOutcome::Completed {
        assistant_message_id,
        assistant_text: String::new(),
        assistant_message_created_at: None,
    }
}

enum GroupTurnAcceptResult {
    Accepted(Box<GroupTurnPrepared>),
    IdempotentReplay {
        turn_id: String,
        thread_id: String,
        user_message_id: String,
        queue_position: u32,
    },
    IdempotencyConflict,
    /// The thread already holds [`crate::GroupQueueMax`] queued turns; nothing was persisted.
    QueueFull,
}

fn prepare_group_turn_persist(
    state: &RuntimeApiState,
    store: &SqliteStore,
    body: PostTurnBody,
    thread_id: &str,
    idempotency_key: Option<&str>,
    request_hash: Option<&str>,
    publish_user_message_event: bool,
) -> Result<GroupTurnAcceptResult, TurnIngressResult> {
    let trace = TurnTrace::new();
    let members_for_skill = store.list_thread_members(thread_id).unwrap_or_default();
    let skill_slug = match resolve_skill_for_group_post_turn(
        state.workspace_root(),
        &members_for_skill,
        body.skill_id.as_ref(),
    ) {
        Ok(slug) => slug,
        Err(SkillResolveError::NotFound) => {
            publish_group_refusal_status(state, store, thread_id, skill_not_found_agent_status());
            trace.log_end_group(
                HttpTurnOutcome::RefusedSkillNotFound,
                "refused_skill_not_found",
                0,
                0,
                GroupCanalStopReason::Quiescence,
                "",
            );
            return Err(TurnIngressResult::Ok(TurnIngressSuccess {
                outcome: OneTurnOutcome::RefusedSkillNotFound,
                persisted_thread_id: None,
                user_message_id: None,
            }));
        }
    };
    let skill_instructions = skill_slug.as_deref().and_then(|slug| {
        members_for_skill
            .iter()
            .find_map(|member| skill_instructions_for_agent(state.workspace_root(), member, slug))
    });

    if configured_server_byok(state).is_none() {
        publish_group_refusal_status(state, store, thread_id, missing_byok_agent_status());
        trace.log_end_group(
            HttpTurnOutcome::RefusedMissingByok,
            "refused_missing_byok",
            0,
            0,
            GroupCanalStopReason::Quiescence,
            "",
        );
        return Err(TurnIngressResult::Ok(TurnIngressSuccess {
            outcome: OneTurnOutcome::RefusedMissingByok,
            persisted_thread_id: None,
            user_message_id: None,
        }));
    }

    let user_text_for_persist = body.message.trim();
    let candidate_turn_id = trace.id().to_string();
    let (
        turn_id,
        members,
        group_addressing_broadcast,
        members_to_run,
        thread_members,
        user_message_id,
        user_message_created_at,
        accepted_outbox_seq,
    ) = {
        let thread = match store.get_thread(thread_id) {
            Ok(thread) => thread,
            Err(err) => {
                trace.log_end_group(
                    HttpTurnOutcome::StorePrecondition,
                    "store_precondition",
                    0,
                    0,
                    GroupCanalStopReason::Quiescence,
                    "",
                );
                return Err(TurnIngressResult::StorePrecondition(err));
            }
        };
        if thread.kind != ThreadKind::Group {
            trace.log_end_group(
                HttpTurnOutcome::StorePrecondition,
                "store_precondition",
                0,
                0,
                GroupCanalStopReason::Quiescence,
                "",
            );
            return Err(TurnIngressResult::StorePrecondition(
                StoreError::BadRequest {
                    detail: "thread is not a group thread".into(),
                },
            ));
        }
        // Members first: a failed read must not leave a committed user row (and claimed images).
        let loaded = store.list_thread_members(thread_id).and_then(|members| {
            let thread_members =
                load_group_thread_members_with_skills(store, &members, state.workspace_root())?;
            Ok((members, thread_members))
        });
        let (members, thread_members) = match loaded {
            Ok(loaded) => loaded,
            Err(err) => {
                trace.log_end_group(
                    HttpTurnOutcome::StorePrecondition,
                    "store_precondition",
                    0,
                    0,
                    GroupCanalStopReason::Quiescence,
                    "",
                );
                return Err(TurnIngressResult::StorePrecondition(err));
            }
        };
        let queued = match store.count_queued_turns_for_thread(thread_id) {
            Ok(queued) => queued,
            Err(err) => {
                trace.log_end_group(
                    HttpTurnOutcome::StorePrecondition,
                    "store_precondition",
                    0,
                    0,
                    GroupCanalStopReason::Quiescence,
                    "",
                );
                return Err(TurnIngressResult::StorePrecondition(err));
            }
        };
        if queued >= state.turn_limits().group_queue_max.get() {
            trace.log_end_group(
                HttpTurnOutcome::RuntimeBusy,
                "turn_queue_full",
                0,
                0,
                GroupCanalStopReason::Quiescence,
                "",
            );
            return Ok(GroupTurnAcceptResult::QueueFull);
        }
        let (turn, user_message, accepted_outbox_seq) =
            match store.accept_group_turn(AcceptGroupTurnInput {
                turn_id: &candidate_turn_id,
                thread_id,
                user_body: user_text_for_persist,
                skill_id: body.skill_id.as_deref(),
                attachment_ids: &body.attachment_ids,
                idempotency_key,
                request_hash,
                is_system_continuation: false,
                continuation_target_agent_id: None,
            }) {
                Ok(AcceptGroupTurnOutcome::Accepted {
                    turn,
                    user_message,
                    user_message_outbox,
                    turn_accepted_outbox,
                    ..
                }) => {
                    cancel_stale_vault_requests_on_thread(state, store, thread_id);
                    supersede_stale_approvals_on_user_turn(
                        state,
                        store,
                        thread_id,
                        user_text_for_persist,
                    );
                    if publish_user_message_event
                        && let Some(user_message_outbox) = user_message_outbox
                    {
                        state
                            .event_bus()
                            .publish_with_seq(user_message_outbox.seq, user_message_outbox.event);
                    }
                    (turn, user_message, Some(turn_accepted_outbox.seq))
                }
                Ok(AcceptGroupTurnOutcome::IdempotentReplay {
                    turn,
                    queue_position,
                }) => {
                    return Ok(GroupTurnAcceptResult::IdempotentReplay {
                        turn_id: turn.id,
                        thread_id: turn.thread_id,
                        user_message_id: turn.user_message_id,
                        queue_position,
                    });
                }
                Ok(AcceptGroupTurnOutcome::IdempotencyConflict) => {
                    return Ok(GroupTurnAcceptResult::IdempotencyConflict);
                }
                Err(err) => {
                    trace.log_end_group(
                        HttpTurnOutcome::Persist,
                        "persist",
                        0,
                        0,
                        GroupCanalStopReason::Quiescence,
                        "",
                    );
                    return Err(TurnIngressResult::Persist(err));
                }
            };
        let member_id_and_names = group_thread_member_id_names(&thread_members);
        let (group_addressing_broadcast, members_to_run) = resolve_group_turn_targets(
            state.workspace_root(),
            &body.message,
            body.skill_id.as_deref(),
            &members,
            &member_id_and_names,
        );
        (
            turn.id,
            members,
            group_addressing_broadcast,
            members_to_run,
            thread_members,
            user_message.id,
            user_message.created_at,
            accepted_outbox_seq,
        )
    };

    Ok(GroupTurnAcceptResult::Accepted(Box::new(
        GroupTurnPrepared {
            turn_id,
            body,
            thread_id: thread_id.to_string(),
            skill_instructions,
            user_message_id,
            user_message_created_at,
            members,
            thread_members,
            members_to_run,
            group_addressing_broadcast,
            accepted_outbox_seq,
            is_system_continuation: false,
        },
    )))
}

fn build_group_turn_prepared_from_durable_turn(
    store: &SqliteStore,
    workspace_root: &std::path::Path,
    turn: DurableTurn,
    user_message_created_at: String,
    attachment_ids: Vec<String>,
    accepted_outbox_seq: Option<u64>,
) -> Result<GroupTurnPrepared, StoreError> {
    let members = store.list_thread_members(&turn.thread_id)?;
    let thread_members = load_group_thread_members_with_skills(store, &members, workspace_root)?;
    let skill_instructions = None;
    let member_id_and_names = group_thread_member_id_names(&thread_members);
    let is_system_continuation =
        turn.agent_id.is_some() && is_system_continuation_turn_message(&turn.user_body);
    let (group_addressing_broadcast, members_to_run) = match turn.agent_id.as_deref() {
        Some(target_id) => {
            let targets = if members.iter().any(|m| m == target_id) {
                vec![target_id.to_string()]
            } else {
                Vec::new()
            };
            (false, targets)
        }
        None => resolve_group_turn_targets(
            workspace_root,
            &turn.user_body,
            turn.skill_id.as_deref(),
            &members,
            &member_id_and_names,
        ),
    };
    let body = PostTurnBody {
        agent_id: turn.agent_id,
        message: turn.user_body,
        thread_id: Some(turn.thread_id.clone()),
        skill_id: turn.skill_id,
        attachment_ids,
    };
    Ok(GroupTurnPrepared {
        turn_id: turn.id,
        body,
        thread_id: turn.thread_id,
        skill_instructions,
        user_message_id: turn.user_message_id,
        user_message_created_at,
        members,
        thread_members,
        members_to_run,
        group_addressing_broadcast,
        accepted_outbox_seq,
        is_system_continuation,
    })
}

/// Reconstruct `GroupTurnPrepared` jobs for all `queued` group turns in FIFO (`seq ASC`) order.
pub(crate) fn load_recovered_queued_group_turns(
    store: &SqliteStore,
    workspace_root: &std::path::Path,
) -> Vec<GroupTurnPrepared> {
    let Ok(queued) = store.list_queued_group_turns() else {
        return Vec::new();
    };
    let mut prepared = Vec::with_capacity(queued.len());
    for turn in queued {
        let attachment_ids = store
            .attachment_ids_for_message(&turn.user_message_id)
            .unwrap_or_default();
        let user_message_created_at = store
            .get_message_created_at_in_thread(&turn.thread_id, &turn.user_message_id)
            .ok()
            .flatten()
            .unwrap_or_else(|| turn.created_at.clone());
        if let Ok(job) = build_group_turn_prepared_from_durable_turn(
            store,
            workspace_root,
            turn,
            user_message_created_at,
            attachment_ids,
            None,
        ) {
            prepared.push(job);
        }
    }
    prepared
}

pub(crate) async fn execute_prepared_group_turn(
    state: Arc<RuntimeApiState>,
    prepared: GroupTurnPrepared,
    trace: TurnTrace,
) -> TurnIngressResult {
    let thread_id = prepared.thread_id.as_str();
    let turn_start_generation = state.group_turn_queues().enqueue_generation(thread_id);
    let turn_start_stop_generation = state.group_turn_queues().stop_generation(thread_id);
    let body = &prepared.body;
    let skill_instructions = prepared.skill_instructions.clone();
    let user_message_created_at = prepared.user_message_created_at.clone();
    // Counted when the worker starts: earlier queued turns may have posted or membership may have changed since prepare.
    let count_thread = thread_id.to_owned();
    let expected_turn_id = prepared.turn_id.clone();
    let message_for_mentions = body.message.clone();
    let skill_id_for_targets = body.skill_id.clone();
    let workspace_root_for_targets = state.workspace_root().to_path_buf();
    let (
        assistants_before_turn,
        members,
        thread_members,
        group_addressing_broadcast,
        members_to_run,
        initial_frozen,
    ) = match state
        .call_store(move |store| {
            let Some(claimed) = store.claim_next_queued_group_turn(&count_thread)? else {
                return Ok(None);
            };
            if claimed.id != expected_turn_id {
                return Ok(None);
            }
            let fresh_members = store.list_thread_members(&count_thread)?;
            let fresh_thread_members = load_group_thread_members_with_skills(
                store,
                &fresh_members,
                &workspace_root_for_targets,
            )?;
            let member_id_and_names = group_thread_member_id_names(&fresh_thread_members);
            let (group_addressing_broadcast, members_to_run) = match claimed.agent_id.as_deref() {
                Some(target_id) => {
                    let targets = if fresh_members.iter().any(|m| m == target_id) {
                        vec![target_id.to_string()]
                    } else {
                        Vec::new()
                    };
                    (false, targets)
                }
                None => resolve_group_turn_targets(
                    &workspace_root_for_targets,
                    &message_for_mentions,
                    skill_id_for_targets.as_deref(),
                    &fresh_members,
                    &member_id_and_names,
                ),
            };
            let initial_frozen = store
                .parked_interactive_agent_ids_on_thread(&count_thread)
                .unwrap_or_default();
            let count = count_assistant_messages_on_thread(store, &count_thread);
            Ok(Some((
                count,
                fresh_members,
                fresh_thread_members,
                group_addressing_broadcast,
                members_to_run,
                initial_frozen,
            )))
        })
        .await
    {
        Ok(Some((
            count,
            fresh_members,
            fresh_thread_members,
            group_addressing_broadcast,
            members_to_run,
            initial_frozen,
        ))) => (
            count,
            fresh_members,
            fresh_thread_members,
            group_addressing_broadcast,
            members_to_run,
            initial_frozen,
        ),
        Ok(None) => return TurnIngressResult::TurnInProgress,
        Err(error) => return TurnIngressResult::StorePrecondition(error),
    };

    let user_preempted_prior_turn = state.group_turn_queues().take_turn_preempted(thread_id);
    let first_member = members.first().cloned();
    // Any member may be woken (peer PM, continuation): no member dreams until the turn ends.
    let _activity = state
        .agent_activity()
        .begin_turn(members.iter().map(String::as_str));

    if !prepared.is_system_continuation
        && state.group_turn_queues().stop_generation(thread_id) <= turn_start_stop_generation
    {
        compact_thread_for_turn(
            state.as_ref(),
            thread_id,
            body,
            skill_instructions.as_deref(),
            first_member.as_deref(),
            Some(&prepared.user_message_id),
        )
        .await;
    }

    let mut peer_orch = GroupTurnPeerOrchestration {
        current_user_message_id: prepared.user_message_id.clone(),
        user_message_created_at: user_message_created_at.clone(),
        canal_message_slot_cursor: Some(user_message_created_at),
        wake_depth: HopDepth::ZERO,
        priority_pms_sent: Vec::new(),
        turn_budget: crate::agent_loop::SharedTurnBudget::new(
            std::time::Duration::from_secs(state.turn_limits().agent_tool_time_budget_secs.get()),
            state.turn_limits().turn_tool_calls_max,
        ),
        user_preempted_prior_turn,
        turn_start_stop_generation,
        wake_preempted: false,
        current_wake_origin_agent_id: None,
        last_canal_poster_agent_id: None,
        wake_approval_paused: false,
    };
    let wake_ctx = GroupWakeContext {
        state: state.as_ref(),
        thread_id,
        body,
        group_addressing_broadcast,
        thread_members: &thread_members,
        trace: &trace,
    };
    let bus = state.event_bus();
    let mut still_queued: Vec<String> = members_to_run
        .iter()
        .filter(|id| !initial_frozen.contains(id))
        .cloned()
        .collect();
    for member_id in &still_queued {
        bus.publish(queued_agent_status().with_agent_scope(member_id, Some(thread_id)));
    }
    // Members announced as queued but never woken must not stay queued on the wire.
    let release_still_queued = |still_queued: &[String]| {
        for member_id in still_queued {
            bus.publish(idle_agent_status().with_agent_scope(member_id, Some(thread_id)));
        }
    };
    let mut last_outcome = OneTurnOutcome::RefusedMissingByok;
    let mut canal_wake_outcomes: Vec<OneTurnOutcome> = Vec::new();
    let mut scheduler = GroupWakeScheduler::new(
        &members_to_run,
        state.turn_limits().group_wakes_per_member_max,
    )
    .with_frozen_members(initial_frozen);
    // Members who actually took part (ran a wake) learn from this turn; the others catch up the
    // Next time they are woken (or on the cron safety net).
    let mut woken_members: BTreeSet<String> = BTreeSet::new();
    while let Some(wake) = scheduler.next_wake() {
        let stopped_by_user =
            state.group_turn_queues().stop_generation(thread_id) > turn_start_stop_generation;
        if stopped_by_user
            || (scheduler.wakes_run() > 0
                && state.group_turn_queues().enqueue_generation(thread_id) > turn_start_generation)
        {
            if scheduler.wakes_run() == 0 {
                last_outcome = OneTurnOutcome::Completed {
                    assistant_message_id: String::new(),
                    assistant_text: String::new(),
                    assistant_message_created_at: None,
                };
            }
            scheduler.preempt();
            state
                .group_turn_queues()
                .mark_next_turn_preempted(thread_id);
            break;
        }
        still_queued.retain(|id| id != &wake.member_id);
        woken_members.insert(wake.member_id.clone());
        let wake_index = scheduler.wakes_run();
        let (report, outcome) =
            match run_group_member_wake(&wake_ctx, &wake, wake_index, &mut peer_orch).await {
                Ok(done) => done,
                Err(err) => {
                    release_still_queued(&still_queued);
                    let fail_turn_id = prepared.turn_id.clone();
                    let _ = state
                        .call_store(move |store| {
                            store.fail_turn(
                                &fail_turn_id,
                                USER_MESSAGE_TURN_STATUS_UPSTREAM_FAILED,
                                true,
                            )
                        })
                        .await;
                    trace.log_end_group(
                        ingress_err_http_outcome(&err),
                        ingress_err_label(&err),
                        0,
                        scheduler.wakes_run(),
                        scheduler.stop_reason(),
                        "",
                    );
                    return err;
                }
            };
        last_outcome = outcome.clone();
        if matches!(wake.kind, WakeKind::Opening | WakeKind::Continuation) {
            canal_wake_outcomes.push(outcome);
        }
        if peer_orch.wake_preempted
            || state.group_turn_queues().enqueue_generation(thread_id) > turn_start_generation
        {
            scheduler.record(&wake, WakeReport::default());
            scheduler.preempt();
            state
                .group_turn_queues()
                .mark_next_turn_preempted(thread_id);
            break;
        }
        if peer_orch.wake_approval_paused {
            scheduler.freeze_member(&wake.member_id);
        }
        scheduler.record(&wake, report);
    }
    release_still_queued(&still_queued);
    let wake_turns = scheduler.wakes_run();
    let canal_stop = scheduler.stop_reason();

    enqueue_dreams_after_turn(state.as_ref(), woken_members.iter().map(String::as_str)).await;

    let user_message_id = prepared.user_message_id.clone();
    let final_turn_id = prepared.turn_id.clone();
    let final_thread = thread_id.to_owned();
    let final_user_message = user_message_id.clone();
    let finalized = state
        .call_store(move |store| {
            let assistants_after = count_assistant_messages_on_thread(store, &final_thread);
            let outcome =
                group_turn_http_outcome(last_outcome, &final_thread, store, assistants_before_turn);
            if let Some(failure) = group_canal_user_turn_failure_to_mark(&canal_wake_outcomes) {
                mark_dm_user_turn_failure(store, &final_thread, &final_user_message, failure)?;
                store.fail_turn(&final_turn_id, turn_status_for_outcome(failure), false)?;
            } else {
                let assistant_id = match &outcome {
                    OneTurnOutcome::Completed {
                        assistant_message_id,
                        assistant_text,
                        ..
                    } if !assistant_message_id.is_empty()
                        && (!group_canal_assistant_reply_is_silent(assistant_text)
                            || assistants_after > assistants_before_turn) =>
                    {
                        Some(assistant_message_id.as_str())
                    }
                    _ => None,
                };
                store.complete_turn(&final_turn_id, assistant_id, None)?;
            }
            Ok((outcome, assistants_after))
        })
        .await;
    let (http_outcome, assistants_after_turn) = match finalized {
        Ok(result) => result,
        Err(error) => {
            trace.log_end_group(
                HttpTurnOutcome::Persist,
                "persist",
                0,
                wake_turns,
                canal_stop,
                "",
            );
            return TurnIngressResult::Persist(error);
        }
    };

    let http_outcome = if members_to_run.is_empty() {
        OneTurnOutcome::Completed {
            assistant_message_id: user_message_id.clone(),
            assistant_text: String::new(),
            assistant_message_created_at: None,
        }
    } else {
        http_outcome
    };

    let (http_wire, outcome_code) = if members_to_run.is_empty() && wake_turns == 0 {
        (HttpTurnOutcome::Completed, "no_group_wake")
    } else {
        (
            http_outcome_from_one_turn(&http_outcome),
            one_turn_outcome_code(&http_outcome),
        )
    };
    trace.log_end_group(
        http_wire,
        outcome_code,
        assistants_after_turn.saturating_sub(assistants_before_turn),
        wake_turns,
        canal_stop,
        turn_end_upstream_detail(http_wire, Some(&http_outcome)).as_str(),
    );
    if !scheduler.is_preempted() {
        spawn_post_turn_compaction(
            state.as_ref(),
            PostTurnCompactionJob {
                thread_id: thread_id.to_owned(),
                body: body.clone(),
                skill_instructions,
                agent_id_for_llm: first_member,
                current_user_message_id: Some(prepared.user_message_id.clone()),
                skip_if_awaits_resume: false,
            },
        );
    }

    TurnIngressResult::Ok(TurnIngressSuccess {
        outcome: http_outcome,
        persisted_thread_id: Some(thread_id.to_string()),
        user_message_id: None,
    })
}

fn ingress_err_http_outcome(err: &TurnIngressResult) -> HttpTurnOutcome {
    match err {
        TurnIngressResult::StorePrecondition(_) => HttpTurnOutcome::StorePrecondition,
        TurnIngressResult::Persist(_) => HttpTurnOutcome::Persist,
        TurnIngressResult::TurnInProgress => HttpTurnOutcome::TurnInProgress,
        TurnIngressResult::RuntimeBusy => HttpTurnOutcome::RuntimeBusy,
        TurnIngressResult::Ok(_) => HttpTurnOutcome::Completed,
    }
}

fn ingress_err_label(err: &TurnIngressResult) -> &'static str {
    match err {
        TurnIngressResult::StorePrecondition(_) => "store_precondition",
        TurnIngressResult::Persist(_) => "persist",
        TurnIngressResult::TurnInProgress => "turn_in_progress",
        TurnIngressResult::RuntimeBusy => "runtime_busy",
        TurnIngressResult::Ok(_) => "completed",
    }
}

/// What a DM turn stores once the LLM step is over (late persist only).
enum DmPersist<'a> {
    UserAndAssistant(&'a str),
    UserOnly,
    Nothing,
}

/// `message.user` for every just-committed human user row; `attachments` is omitted when empty.
fn publish_user_message(state: &RuntimeApiState, store: &SqliteStore, row: &Message) {
    if row.role == crate::store::MessageRole::System {
        return;
    }
    let attachments = match store.list_attachments_for_message(&row.id) {
        Ok(list) => list,
        Err(err) => {
            tracing::warn!(error = %err, message_id = %row.id, "failed to load message attachments");
            Vec::new()
        }
    };
    let event = RuntimeEvent::UserMessage(krewos_events::UserMessage {
        thread_id: row.thread_id.clone(),
        message_id: row.id.clone(),
        body: row.body.clone(),
        created_at: row.created_at.clone(),
        attachments: attachments
            .into_iter()
            .map(|a| krewos_events::MessageAttachment {
                id: a.id,
                mime: a.mime,
            })
            .collect(),
    });
    match store.record_outbox_event(event.clone()) {
        Ok(outbox) => state.event_bus().publish_with_seq(outbox.seq, outbox.event),
        Err(_) => state.event_bus().publish(event),
    }
}

pub(crate) async fn publish_turn_completed_with_outbox(
    state: &RuntimeApiState,
    thread_id: &str,
    turn_id: &str,
    http_outcome: HttpTurnOutcome,
) {
    let event = RuntimeEvent::TurnCompleted(TurnCompleted {
        thread_id: thread_id.to_string(),
        turn_id: turn_id.to_string(),
        http_outcome: http_outcome.as_str().to_string(),
    });
    if state.has_sqlite_store() {
        let event_for_store = event.clone();
        if let Ok(outbox) = state
            .call_store(move |store| store.record_outbox_event(event_for_store))
            .await
        {
            state.event_bus().publish_with_seq(outbox.seq, outbox.event);
            return;
        }
    }
    state.event_bus().publish(event);
}

fn agent_id_required() -> StoreError {
    StoreError::BadRequest {
        detail: "agent_id required".into(),
    }
}

/// Validated inputs of one DM turn, carried out of [`check_agent_turn_preconditions`].
struct AgentTurnPreconditions {
    agent_id: AgentId,
    skill_instructions: Option<String>,
}

/// Store checks, skill resolution, `agent_id` validation and the missing-BYOK refusal. `Err` is
/// The finished ingress result (nothing persisted).
fn check_agent_turn_preconditions(
    state: &RuntimeApiState,
    store: Option<&SqliteStore>,
    body: &PostTurnBody,
    trace: &TurnTrace,
) -> Result<AgentTurnPreconditions, TurnIngressResult> {
    let log_store_precondition = || {
        trace.log_end_agent(
            HttpTurnOutcome::StorePrecondition,
            "store_precondition",
            0,
            "",
        );
    };
    if let Some(store) = store
        && let Err(err) = validate_agent_turn_store_preconditions(store, body)
    {
        log_store_precondition();
        return Err(TurnIngressResult::StorePrecondition(err));
    }

    let raw_agent_id = body.agent_id.as_deref().map(str::trim).unwrap_or("");
    let skill_instructions = match resolve_skill_for_agent_post_turn(
        state.workspace_root(),
        raw_agent_id,
        body.skill_id.as_ref(),
    ) {
        Ok(instructions) => instructions,
        Err(SkillResolveError::NotFound) => {
            let status = skill_not_found_agent_status();
            let status = if !raw_agent_id.is_empty() {
                status.with_agent_scope(raw_agent_id, None)
            } else {
                status
            };
            state.event_bus().publish(status);
            trace.log_end_agent(
                HttpTurnOutcome::RefusedSkillNotFound,
                "refused_skill_not_found",
                0,
                "",
            );
            return Err(TurnIngressResult::Ok(TurnIngressSuccess {
                outcome: OneTurnOutcome::RefusedSkillNotFound,
                persisted_thread_id: None,
                user_message_id: None,
            }));
        }
    };

    // The store check above already rejects it; a store-less turn is only checked here.
    let Some(agent_id) = body.agent_id.as_deref().and_then(AgentId::parse) else {
        log_store_precondition();
        return Err(TurnIngressResult::StorePrecondition(agent_id_required()));
    };
    if configured_server_byok(state).is_none() {
        return Err(refuse_agent_turn_missing_byok(
            state,
            agent_id.as_str(),
            trace,
        ));
    }
    Ok(AgentTurnPreconditions {
        agent_id,
        skill_instructions,
    })
}

/// Canonical DM thread of the agent (find-or-create) when a store is attached; `None` keeps the
/// Body's `thread_id` (store-less turn).
fn resolve_dm_thread_id(
    store: Option<&SqliteStore>,
    agent_id: &AgentId,
    trace: &TurnTrace,
) -> Result<Option<String>, TurnIngressResult> {
    let Some(store) = store else {
        return Ok(None);
    };
    match store.find_or_create_agent_owned_thread(agent_id.as_str()) {
        Ok(dm) => {
            trace.log_agent_dm_resolved(agent_id.as_str(), &dm.id);
            Ok(Some(dm.id))
        }
        Err(err) => {
            trace.log_end_agent(
                HttpTurnOutcome::StorePrecondition,
                "store_precondition",
                0,
                "",
            );
            Err(TurnIngressResult::StorePrecondition(err))
        }
    }
}

/// Per-thread DM guard, held by the detached task for the whole LLM + persist phase.
fn acquire_dm_turn_guard(
    state: &RuntimeApiState,
    thread_id: Option<&str>,
    agent_id: &str,
    trace: &TurnTrace,
) -> Result<DmThreadTurnGuard, TurnIngressResult> {
    match state.try_lock_dm_thread(thread_id, agent_id) {
        Some(guard) => Ok(guard),
        None => {
            trace.log_end_agent(HttpTurnOutcome::TurnInProgress, "turn_in_progress", 0, "");
            Err(TurnIngressResult::TurnInProgress)
        }
    }
}

/// The human user row of a DM turn.
#[derive(Clone)]
enum DmUserRow {
    /// Not stored before the LLM call (store-less turn or an injected test fault): the late
    /// Persist decides what to store.
    NotPersisted,
    /// Committed and published (`message.user`) before the LLM call.
    PersistedEarly(EarlyDmUserRow),
}

#[derive(Clone)]
struct EarlyDmUserRow {
    turn_id: String,
    thread_id: String,
    user_message_id: String,
    /// Assistant row id paired with the user row (also the streamed wire id).
    assistant_message_id: String,
}

impl DmUserRow {
    fn assistant_message_id(&self) -> Option<String> {
        match self {
            Self::NotPersisted => None,
            Self::PersistedEarly(row) => Some(row.assistant_message_id.clone()),
        }
    }
}

/// Commit the user row (with its attachments) and durable turn record before the LLM call,
/// Then publish `message.user`.
#[allow(clippy::too_many_arguments)]
fn persist_dm_user_early(
    state: &RuntimeApiState,
    store: &SqliteStore,
    turn_id: &str,
    agent_id: &AgentId,
    body: &PostTurnBody,
    user_text: &str,
    idempotency_key: Option<&str>,
    request_hash: Option<&str>,
) -> Result<DmUserRow, StoreError> {
    let Some(thread_id) = body.thread_id.as_deref() else {
        return Ok(DmUserRow::NotPersisted);
    };
    #[cfg(feature = "test-seams")]
    if store.test_seam_dm_user_persist_deferred() {
        return Ok(DmUserRow::NotPersisted);
    }
    match store.accept_dm_turn(AcceptDmTurnInput {
        turn_id,
        agent_id: agent_id.as_str(),
        thread_id,
        user_body: user_text,
        skill_id: body.skill_id.as_deref(),
        attachment_ids: &body.attachment_ids,
        idempotency_key,
        request_hash,
        is_system_continuation: false,
    })? {
        AcceptDmTurnOutcome::Accepted {
            turn,
            user_message,
            assistant_message_id,
            user_message_outbox,
        } => {
            cancel_stale_vault_requests_on_thread(state, store, thread_id);
            supersede_stale_approvals_on_user_turn(state, store, thread_id, user_text);
            if let Some(user_message_outbox) = user_message_outbox {
                state
                    .event_bus()
                    .publish_with_seq(user_message_outbox.seq, user_message_outbox.event);
            }
            Ok(DmUserRow::PersistedEarly(EarlyDmUserRow {
                turn_id: turn.id,
                thread_id: thread_id.to_string(),
                user_message_id: user_message.id,
                assistant_message_id,
            }))
        }
        AcceptDmTurnOutcome::IdempotentReplay { turn } => {
            let assistant_message_id = turn
                .assistant_message_id
                .clone()
                .or_else(|| SqliteStore::dm_assistant_message_id_for_user(&turn.user_message_id))
                .unwrap_or_else(SqliteStore::allocate_message_id);
            Ok(DmUserRow::PersistedEarly(EarlyDmUserRow {
                turn_id: turn.id,
                thread_id: turn.thread_id,
                user_message_id: turn.user_message_id,
                assistant_message_id,
            }))
        }
        AcceptDmTurnOutcome::IdempotencyConflict => Err(StoreError::BadRequest {
            detail: "idempotency_conflict".into(),
        }),
        AcceptDmTurnOutcome::TurnInProgress => Err(StoreError::BadRequest {
            detail: "turn_in_progress".into(),
        }),
    }
}

/// What a DM turn left in the store once its outcome is persisted.
struct DmTurnPersisted {
    outcome: OneTurnOutcome,
    /// At least one row of this turn stays in the thread (gates the dream enqueue).
    persisted_any: bool,
    /// Human user row of this turn (HTTP root `user_message_id`), if any.
    user_message_id: Option<String>,
}

/// Refusals are configuration errors (fail closed, nothing stored): delete the early user row,
/// Then publish `message.user_removed` on the bus that carried `message.user`.
fn drop_refused_dm_user(
    state: &RuntimeApiState,
    store: &SqliteStore,
    agent_id: &AgentId,
    row: &EarlyDmUserRow,
) -> Result<(), StoreError> {
    let outbox = store.delete_user_turn_message_for_agent_with_outbox(
        agent_id.as_str(),
        &row.thread_id,
        &row.user_message_id,
    )?;
    state.event_bus().publish_with_seq(outbox.seq, outbox.event);
    Ok(())
}

/// Append the assistant reply after the early user row; returns the stored assistant row id.
fn append_dm_assistant(
    store: &SqliteStore,
    agent_id: &AgentId,
    row: &EarlyDmUserRow,
    assistant_text: &str,
) -> Result<String, StoreError> {
    store
        .append_assistant_turn_message_for_agent(
            agent_id.as_str(),
            &row.thread_id,
            &row.assistant_message_id,
            assistant_text,
        )
        .map(|assistant_row| assistant_row.id)
}

/// Outcome persist when the user row was stored early: refusals drop it, upstream failures keep
/// It marked for the UI, completions append the (non-silent) assistant reply.
fn persist_dm_outcome_after_early_user(
    state: &RuntimeApiState,
    store: &SqliteStore,
    agent_id: &AgentId,
    row: &EarlyDmUserRow,
    mut outcome: OneTurnOutcome,
) -> Result<DmTurnPersisted, StoreError> {
    let persisted_any = match &mut outcome {
        OneTurnOutcome::RefusedMissingByok
        | OneTurnOutcome::RefusedSkillNotFound
        | OneTurnOutcome::RefusedAgentNotFound => {
            drop_refused_dm_user(state, store, agent_id, row)?;
            false
        }
        OneTurnOutcome::FailedUpstream { .. } => {
            mark_dm_user_turn_failure(store, &row.thread_id, &row.user_message_id, &outcome)?;
            store.fail_turn(&row.turn_id, turn_status_for_outcome(&outcome), false)?;
            true
        }
        OneTurnOutcome::Completed {
            assistant_text,
            assistant_message_id,
            ..
        } => {
            if !group_canal_assistant_reply_is_silent(assistant_text) {
                *assistant_message_id = append_dm_assistant(store, agent_id, row, assistant_text)?;
                store.complete_turn(
                    &row.turn_id,
                    Some(assistant_message_id.as_str()),
                    Some(assistant_text.as_str()),
                )?;
            } else {
                store.complete_turn(&row.turn_id, None, Some(assistant_text.as_str()))?;
            }
            true
        }
    };
    Ok(DmTurnPersisted {
        outcome,
        persisted_any,
        user_message_id: Some(row.user_message_id.clone()),
    })
}

/// Late persist (no early user row): user + assistant in one transaction, or the user row alone
/// (marked failed on an upstream failure), or nothing on a refusal.
fn persist_dm_turn_late(
    state: &RuntimeApiState,
    store: &SqliteStore,
    agent_id: &AgentId,
    thread_id: &str,
    user_text: &str,
    attachment_ids: &[String],
    mut outcome: OneTurnOutcome,
) -> Result<DmTurnPersisted, StoreError> {
    let persist = match &outcome {
        OneTurnOutcome::Completed { assistant_text, .. }
            if !group_canal_assistant_reply_is_silent(assistant_text) =>
        {
            DmPersist::UserAndAssistant(assistant_text.as_str())
        }
        OneTurnOutcome::Completed { .. } => DmPersist::UserOnly,
        OneTurnOutcome::FailedUpstream { .. } => DmPersist::UserOnly,
        OneTurnOutcome::RefusedMissingByok
        | OneTurnOutcome::RefusedSkillNotFound
        | OneTurnOutcome::RefusedAgentNotFound => DmPersist::Nothing,
    };
    let user_message_id = match persist {
        DmPersist::UserAndAssistant(assistant_text) => {
            let (user, assistant) = store.append_turn_messages_for_agent_with_attachments(
                agent_id.as_str(),
                thread_id,
                user_text,
                assistant_text,
                attachment_ids,
            )?;
            publish_user_message(state, store, &user);
            if let OneTurnOutcome::Completed {
                assistant_message_id,
                ..
            } = &mut outcome
            {
                *assistant_message_id = assistant.id;
            }
            Some(user.id)
        }
        DmPersist::UserOnly => {
            let user = store.append_user_turn_message_for_agent_with_attachments(
                agent_id.as_str(),
                thread_id,
                user_text,
                attachment_ids,
            )?;
            publish_user_message(state, store, &user);
            if !matches!(outcome, OneTurnOutcome::Completed { .. }) {
                mark_dm_user_turn_failure(store, thread_id, &user.id, &outcome)?;
            }
            Some(user.id)
        }
        DmPersist::Nothing => None,
    };
    Ok(DmTurnPersisted {
        outcome,
        persisted_any: user_message_id.is_some(),
        user_message_id,
    })
}

/// Outcome persist of a DM turn; without a store (or a thread) nothing is stored.
fn persist_dm_turn_outcome(
    state: &RuntimeApiState,
    store: Option<&SqliteStore>,
    agent_id: &AgentId,
    body: &PostTurnBody,
    user_text: &str,
    user_row: &DmUserRow,
    outcome: OneTurnOutcome,
) -> Result<DmTurnPersisted, StoreError> {
    match (store, body.thread_id.as_deref(), user_row) {
        (Some(store), _, DmUserRow::PersistedEarly(row)) => {
            persist_dm_outcome_after_early_user(state, store, agent_id, row, outcome)
        }
        (Some(store), Some(thread_id), DmUserRow::NotPersisted) => persist_dm_turn_late(
            state,
            store,
            agent_id,
            thread_id,
            user_text,
            &body.attachment_ids,
            outcome,
        ),
        (None, _, _) | (Some(_), None, DmUserRow::NotPersisted) => Ok(DmTurnPersisted {
            outcome,
            persisted_any: false,
            user_message_id: None,
        }),
    }
}

/// Everything the detached DM turn task owns (it outlives an aborted ingress future).
struct DmTurnTask {
    state: RuntimeApiState,
    agent_id: AgentId,
    body: PostTurnBody,
    user_text: String,
    skill_instructions: Option<String>,
    idempotency_key: Option<String>,
    request_hash: Option<String>,
    existing_user_row: Option<EarlyDmUserRow>,
    trace: TurnTrace,
    thread_guard: DmThreadTurnGuard,
    /// Held for the whole LLM + persist phase (dream gating).
    _activity: TurnActivityGuard,
    /// Global turn slot, released when the task ends.
    _turn_slot: crate::api_state::TurnPermit,
    /// Tracks this turn in [` crate::supervision::RuntimeLifecycle`] for graceful drain.
    _in_flight: crate::supervision::InFlightWorkGuard,
}

/// Result of the detached DM turn task.
struct DmTurnTaskOutput {
    outcome: OneTurnOutcome,
    user_message_id: Option<String>,
}

/// LLM call, outcome persist, post-turn compaction and dream enqueue; `turn.completed` is always
/// The last event of the turn on the bus.
async fn run_dm_turn_task(task: DmTurnTask) -> Result<DmTurnTaskOutput, StoreError> {
    let DmTurnTask {
        state,
        agent_id,
        body,
        user_text,
        skill_instructions,
        idempotency_key,
        request_hash,
        existing_user_row,
        trace,
        thread_guard,
        _activity,
        _turn_slot,
        _in_flight,
    } = task;
    let dm_preempt_watch = thread_guard.preempt_watch();
    let _thread_guard = thread_guard;
    let publish_completed = |http_outcome: HttpTurnOutcome| {
        let state = state.clone();
        let thread_id = body.thread_id.clone();
        let turn_id = trace.id().to_string();
        async move {
            if let Some(thread_id) = thread_id.as_deref() {
                publish_turn_completed_with_outbox(&state, thread_id, &turn_id, http_outcome).await;
            }
        }
    };

    let early_user = if let Some(row) = existing_user_row {
        Ok(DmUserRow::PersistedEarly(row))
    } else if state.has_sqlite_store() {
        let state_for_early = state.clone();
        let persistence_turn_id = trace.id().to_string();
        let persistence_agent = agent_id.clone();
        let persistence_body = body.clone();
        let persistence_text = user_text.clone();
        let persistence_idem = idempotency_key.clone();
        let persistence_hash = request_hash.clone();
        state
            .call_store(move |store| {
                persist_dm_user_early(
                    &state_for_early,
                    store,
                    &persistence_turn_id,
                    &persistence_agent,
                    &persistence_body,
                    &persistence_text,
                    persistence_idem.as_deref(),
                    persistence_hash.as_deref(),
                )
            })
            .await
    } else {
        Ok(DmUserRow::NotPersisted)
    };
    let user_row = match early_user {
        Ok(row) => row,
        Err(error) => {
            trace.log_end_agent(HttpTurnOutcome::Persist, "persist", 0, "");
            publish_completed(HttpTurnOutcome::Persist).await;
            return Err(error);
        }
    };

    let outcome = execute_turn_llm(
        &state,
        &agent_id,
        &body,
        skill_instructions.clone(),
        None,
        None,
        None,
        user_row.assistant_message_id(),
        ExecuteTurnLlmTrace {
            trace: &trace,
            phase: LlmWakePhase::AgentDm,
            group_wake: false,
            continuation_wake: false,
            peer_orch: None,
            routine_context: None,
            dm_preempt_watch: Some(dm_preempt_watch.clone()),
        },
    )
    .await;

    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(error) => {
            if let DmUserRow::PersistedEarly(row) = &user_row {
                let fail_id = row.turn_id.clone();
                let _ = state
                    .call_store(move |store| {
                        store.fail_turn(&fail_id, USER_MESSAGE_TURN_STATUS_UPSTREAM_FAILED, true)
                    })
                    .await;
            }
            trace.log_end_agent(HttpTurnOutcome::Persist, "persist", 0, "");
            publish_completed(HttpTurnOutcome::Persist).await;
            return Err(error);
        }
    };
    let persisted = if state.has_sqlite_store() {
        let state_for_outcome = state.clone();
        let outcome_agent = agent_id.clone();
        let outcome_body = body.clone();
        let outcome_text = user_text.clone();
        let outcome_row = user_row.clone();
        state
            .call_store(move |store| {
                persist_dm_turn_outcome(
                    &state_for_outcome,
                    Some(store),
                    &outcome_agent,
                    &outcome_body,
                    &outcome_text,
                    &outcome_row,
                    outcome,
                )
            })
            .await
    } else {
        persist_dm_turn_outcome(
            &state, None, &agent_id, &body, &user_text, &user_row, outcome,
        )
    };
    let DmTurnPersisted {
        outcome,
        persisted_any,
        user_message_id,
    } = match persisted {
        Ok(persisted) => persisted,
        Err(err) => {
            trace.log_end_agent(HttpTurnOutcome::Persist, "persist", 0, "");
            publish_completed(HttpTurnOutcome::Persist).await;
            return Err(err);
        }
    };

    if persisted_any {
        enqueue_dreams_after_turn(&state, Some(agent_id.as_str())).await;
    }

    let assistant_rows_delta = match &outcome {
        OneTurnOutcome::Completed { assistant_text, .. }
            if !group_canal_assistant_reply_is_silent(assistant_text) =>
        {
            1
        }
        _ => 0,
    };
    let http_wire = http_outcome_from_one_turn(&outcome);
    trace.log_end_agent(
        http_wire,
        one_turn_outcome_code(&outcome),
        assistant_rows_delta,
        turn_end_upstream_detail(http_wire, Some(&outcome)).as_str(),
    );
    publish_completed(http_wire).await;
    if !dm_preempt_watch.is_preempted()
        && matches!(outcome, OneTurnOutcome::Completed { .. })
        && let Some(thread_id) = body.thread_id.clone()
    {
        spawn_post_turn_compaction(
            &state,
            PostTurnCompactionJob {
                thread_id,
                body,
                skill_instructions,
                agent_id_for_llm: Some(agent_id.as_str().to_string()),
                current_user_message_id: None,
                skip_if_awaits_resume: true,
            },
        );
    }
    Ok(DmTurnTaskOutput {
        outcome,
        user_message_id,
    })
}

async fn run_agent_turn_ingress(
    state: &RuntimeApiState,
    body: PostTurnBody,
    trace: &TurnTrace,
) -> TurnIngressResult {
    run_agent_turn_ingress_with_idempotency(state, body, None, None, trace).await
}

async fn run_agent_turn_ingress_with_idempotency(
    state: &RuntimeApiState,
    body: PostTurnBody,
    idempotency_key: Option<String>,
    request_hash: Option<String>,
    trace: &TurnTrace,
) -> TurnIngressResult {
    let setup = if state.has_sqlite_store() {
        let state_for_setup = state.clone();
        let setup_body = body.clone();
        let setup_trace = trace.clone_for_detached_task();
        state
            .call_store(move |store| {
                Ok(check_agent_turn_preconditions(
                    &state_for_setup,
                    Some(store),
                    &setup_body,
                    &setup_trace,
                )
                .and_then(|preconditions| {
                    let thread_id =
                        resolve_dm_thread_id(Some(store), &preconditions.agent_id, &setup_trace)?;
                    if let Some(tid) = thread_id.as_deref()
                        && store.has_active_turn_on_thread(tid).unwrap_or(false)
                    {
                        setup_trace.log_end_agent(
                            HttpTurnOutcome::TurnInProgress,
                            "turn_in_progress",
                            0,
                            "",
                        );
                        return Err(TurnIngressResult::TurnInProgress);
                    }
                    Ok((preconditions, thread_id))
                }))
            })
            .await
    } else {
        Ok(
            check_agent_turn_preconditions(state, None, &body, trace).and_then(|preconditions| {
                let thread_id = resolve_dm_thread_id(None, &preconditions.agent_id, trace)?;
                Ok((preconditions, thread_id))
            }),
        )
    };
    let (
        AgentTurnPreconditions {
            agent_id,
            skill_instructions,
        },
        resolved_thread_id,
    ) = match setup {
        Ok(Ok(preconditions)) => preconditions,
        Ok(Err(result)) => return result,
        Err(error) => return TurnIngressResult::StorePrecondition(error),
    };
    let user_text = body.message.trim().to_string();

    let mut turn_body = body;
    if let Some(thread_id) = resolved_thread_id {
        turn_body.thread_id = Some(thread_id);
    }
    let thread_guard = match acquire_dm_turn_guard(
        state,
        turn_body.thread_id.as_deref(),
        agent_id.as_str(),
        trace,
    ) {
        Ok(guard) => guard,
        Err(result) => return result,
    };
    let Some(turn_slot) = state.try_acquire_turn_permit() else {
        trace.log_end_agent(HttpTurnOutcome::RuntimeBusy, "runtime_busy", 0, "");
        return TurnIngressResult::RuntimeBusy;
    };

    if !thread_guard.preempt_watch().is_preempted()
        && let Some(thread_id) = turn_body.thread_id.as_deref()
    {
        compact_thread_for_turn(
            state,
            thread_id,
            &turn_body,
            skill_instructions.as_deref(),
            Some(agent_id.as_str()),
            None,
        )
        .await;
    }

    let persisted_thread_id = turn_body.thread_id.clone();
    let turn_join = {
        // Per-agent slot covers setup; the per-thread guard in the detached task blocks duplicates.
        let _dm_turn_slot = state.lock_dm_turn(agent_id.as_str()).await;
        let activity = state.agent_activity().begin_turn(Some(agent_id.as_str()));
        let in_flight = state.lifecycle().begin_in_flight_work();
        let task_id = in_flight.task_id();
        let join = tokio::spawn(run_dm_turn_task(DmTurnTask {
            state: state.clone(),
            agent_id,
            body: turn_body,
            user_text,
            skill_instructions,
            idempotency_key,
            request_hash,
            existing_user_row: None,
            trace: trace.clone_for_detached_task(),
            thread_guard,
            _activity: activity,
            _turn_slot: turn_slot,
            _in_flight: in_flight,
        }));
        state
            .lifecycle()
            .register_abort_handle_for_task(task_id, join.abort_handle());
        join
    };

    let DmTurnTaskOutput {
        outcome,
        user_message_id,
    } = match turn_join.await {
        Ok(Ok(output)) => output,
        Ok(Err(StoreError::BadRequest { detail })) if detail == "turn_in_progress" => {
            return TurnIngressResult::TurnInProgress;
        }
        Ok(Err(err)) => return TurnIngressResult::Persist(err),
        Err(join_err) => {
            trace.log_end_agent(HttpTurnOutcome::Persist, "persist", 0, "");
            return TurnIngressResult::Persist(StoreError::Internal {
                detail: format!("dm turn task failed: {join_err}"),
            });
        }
    };
    TurnIngressResult::Ok(TurnIngressSuccess {
        outcome,
        persisted_thread_id,
        user_message_id,
    })
}

/// Rendered memory for one turn view: the ledger when a store is attached, else the legacy
/// `MEMORY.md` file (store-less ingress).
fn turn_memory(
    store: Option<&SqliteStore>,
    agent_id: &str,
    context: MemoryContext,
    now: std::time::SystemTime,
) -> String {
    match store {
        Some(store) => load_rendered_memory_in_store(store, agent_id, &context, now),
        None => load_agent_memory(agent_id),
    }
}

/// Memory is automatic: every agent that took part in a turn gets a (debounced) dream job that
/// Reads the new messages after its cursors.
async fn enqueue_dreams_after_turn<'a>(
    state: &RuntimeApiState,
    agent_ids: impl IntoIterator<Item = &'a str>,
) {
    if !state.has_sqlite_store() {
        return;
    }
    let agents: Vec<AgentId> = agent_ids.into_iter().filter_map(AgentId::parse).collect();
    if agents.is_empty() {
        return;
    }
    let runtime = Arc::clone(state.dream_runtime());
    let result = state
        .call_store(move |store| {
            let mut outcomes = Vec::with_capacity(agents.len());
            for agent in &agents {
                match enqueue_dream_in_store(store, &runtime, agent, DreamTrigger::Turn) {
                    Ok((updated, now_ms)) => outcomes.push((agent.clone(), updated, now_ms)),
                    Err(err) => {
                        tracing::warn!(
                            agent_id = %agent,
                            trigger = DreamTrigger::Turn.as_str(),
                            error = %err,
                            "dream.enqueue_failed"
                        );
                    }
                }
            }
            Ok(outcomes)
        })
        .await;
    match result {
        Ok(outcomes) => {
            for (agent, updated, now_ms) in &outcomes {
                log_dream_enqueue(agent, DreamTrigger::Turn, updated.as_ref(), *now_ms);
            }
            state.dream_runtime().notify_wake();
        }
        Err(error) => tracing::warn!(error = %error, "dream.enqueue_task_failed"),
    }
}

/// `true` when the thread waits on a pending approval / Vault card or a queued continuation: the
/// resume turn compacts before it runs, so post-turn compaction would only hold the DM slot.
async fn thread_awaits_resume_turn(state: &RuntimeApiState, thread_id: &str) -> bool {
    if !state.has_sqlite_store() {
        return false;
    }
    let tid = thread_id.to_string();
    state
        .call_store(move |store| {
            Ok(!store
                .parked_interactive_agent_ids_on_thread(&tid)?
                .is_empty()
                || store
                    .list_queued_dm_turns()?
                    .iter()
                    .any(|t| t.thread_id == tid))
        })
        .await
        .unwrap_or(false)
}

struct PostTurnCompactionJob {
    thread_id: String,
    body: PostTurnBody,
    skill_instructions: Option<String>,
    agent_id_for_llm: Option<String>,
    current_user_message_id: Option<String>,
    skip_if_awaits_resume: bool,
}

/// Detach post-turn compaction onto a supervised background task so HTTP responses, `turn.completed`,
/// and group turn queues never wait on a secondary summarization LLM call.
fn spawn_post_turn_compaction(state: &RuntimeApiState, job: PostTurnCompactionJob) {
    if !state.has_sqlite_store()
        || configured_server_byok(state)
            .filter(|c| !c.api_key().is_empty())
            .is_none()
        || state.lifecycle().is_shutting_down()
    {
        return;
    }
    let Some(compaction_guard) = state.try_lock_thread_compaction(&job.thread_id) else {
        return;
    };
    let state_for_task = state.clone();
    let in_flight = state.lifecycle().begin_in_flight_work();
    let task_id = in_flight.task_id();
    let join = tokio::spawn(async move {
        let _in_flight = in_flight;
        let _compaction_guard = compaction_guard;
        if job.skip_if_awaits_resume
            && thread_awaits_resume_turn(&state_for_task, &job.thread_id).await
        {
            return;
        }
        compact_thread_for_turn(
            &state_for_task,
            &job.thread_id,
            &job.body,
            job.skill_instructions.as_deref(),
            job.agent_id_for_llm.as_deref(),
            job.current_user_message_id.as_deref(),
        )
        .await;
    });
    state
        .lifecycle()
        .register_abort_handle_for_task(task_id, join.abort_handle());
}

/// Plans and applies compaction on the SQLite service while running LLM summarization on the
/// Blocking pool (so neither the async runtime nor the SQLite worker is held across the LLM call).
async fn compact_thread_for_turn(
    state: &RuntimeApiState,
    thread_id: &str,
    body: &PostTurnBody,
    skill_instructions: Option<&str>,
    agent_id_for_llm: Option<&str>,
    current_user_message_id: Option<&str>,
) {
    let Some(byok) = configured_server_byok(state).filter(|c| !c.api_key().is_empty()) else {
        return;
    };
    if !state.has_sqlite_store() {
        return;
    }
    let agent_id = agent_id_for_llm
        .or(body.agent_id.as_deref())
        .filter(|id| !id.trim().is_empty());
    let Some(agent_id) = agent_id else {
        return;
    };
    let llm = one_turn_llm_backend(state, agent_id, &body.message);
    let plan_thread_id = thread_id.to_owned();
    let plan_agent_id = agent_id.to_owned();
    let plan_skill = skill_instructions.map(str::to_owned);
    let plan_user_text = body.message.trim().to_owned();
    let plan_current_user_id = current_user_message_id.map(str::to_owned);
    // Group canals are shared: one member's private AGENTS.md must not move the shared threshold.
    let plan_workspace_agents_md = if plan_current_user_id.is_some() {
        None
    } else {
        load_workspace_agents_md_for_turn(state, agent_id, &[])
            .await
            .map(|loaded| loaded.content)
    };
    let context_max_chars = state.turn_limits().context_max_chars.get();
    // Load Vault secrets so compacted tool excerpts & final summary never persist plaintext secrets.
    let compaction_secrets = {
        let vault_agent_id = agent_id.to_owned();
        state
            .call_store(move |store| {
                store.resolve_vault_secrets_for_agent(
                    &vault_agent_id,
                    &crate::vault::VaultKey::from_env(),
                )
            })
            .await
            .unwrap_or_default()
    };
    let compaction_redactor = Arc::new(crate::vault::VaultRedactor::new(&compaction_secrets));
    let redactor_for_plan = Arc::clone(&compaction_redactor);
    let now = state.clock().now();
    // Reserve realistic fixed-system overhead (identity + tool hints + dynamic plan/ledger) so
    // compaction triggers before compile-time soft trim can silently drop uncompacted messages.
    const COMPACTION_STATIC_HINT_OVERHEAD_CHARS: usize = 8_000;
    let plan = match state
        .call_store(move |store| {
            // Group canals are shared: one member's memory must not move the thread threshold.
            let agent_memory_loaded = if plan_current_user_id.is_some() {
                String::new()
            } else {
                turn_memory(Some(store), &plan_agent_id, MemoryContext::Direct, now)
            };
            let agent_memory =
                (!agent_memory_loaded.trim().is_empty()).then_some(agent_memory_loaded.as_str());
            let active_plan_doc = store
                .get_working_plan(&plan_thread_id, &plan_agent_id)
                .ok()
                .flatten();
            let active_facts = store
                .list_verified_facts(&plan_thread_id, &plan_agent_id)
                .unwrap_or_default();
            let active_plan_chars = crate::working_plan::render_working_plan_and_facts_for_context(
                active_plan_doc.as_ref(),
                &active_facts,
                &redactor_for_plan,
            )
            .map(|s| s.len())
            .unwrap_or(0);
            let extra_overhead_chars = COMPACTION_STATIC_HINT_OVERHEAD_CHARS + active_plan_chars;
            let plan = if let Some(message_id) = plan_current_user_id.as_deref() {
                plan_thread_compaction_at_turn_in_store(
                    store,
                    &plan_thread_id,
                    &TurnCompactionRequest {
                        skill_instructions: plan_skill.as_deref(),
                        agent_memory,
                        current_user_text: &plan_user_text,
                        current_user_message_id: message_id,
                        extra_overhead_chars,
                        max_chars: context_max_chars,
                        agent_id: Some(&plan_agent_id),
                    },
                )
            } else {
                plan_thread_compaction_in_store_with_budget(
                    store,
                    &plan_thread_id,
                    Some(&plan_agent_id),
                    plan_skill.as_deref(),
                    plan_workspace_agents_md.as_deref(),
                    agent_memory,
                    extra_overhead_chars,
                    context_max_chars,
                    &plan_user_text,
                    &redactor_for_plan,
                )
            };
            Ok(plan)
        })
        .await
    {
        Ok(Some(plan)) => plan,
        Ok(None) | Err(_) => return,
    };

    let plan_for_summary = plan.clone();
    let redactor_for_summary = Arc::clone(&compaction_redactor);
    let summary = match tokio::task::spawn_blocking(move || {
        summarize_for_compaction_with_redactor(
            &llm,
            &byok,
            &plan_for_summary,
            &redactor_for_summary,
        )
    })
    .await
    {
        Ok(Some(summary)) => summary,
        Ok(None) => return,
        Err(err) => {
            tracing::error!(error = %err, "thread compaction task failed");
            return;
        }
    };

    let apply_thread_id = thread_id.to_owned();
    let _ = state
        .call_store(move |store| {
            apply_thread_compaction(store, &apply_thread_id, &plan, &summary);
            Ok(())
        })
        .await;
}

/// Peer-inbox compaction for the member about to wake: plan and apply on the SQLite service,
/// Summarize on the blocking pool.
async fn compact_peer_inbox_for_member(
    state: &RuntimeApiState,
    group_thread_id: &str,
    body: &PostTurnBody,
    skill_instructions: Option<&str>,
    member_id: &str,
) {
    let Some(byok) = configured_server_byok(state).filter(|c| !c.api_key().is_empty()) else {
        return;
    };
    if !state.has_sqlite_store() {
        return;
    }
    let llm = one_turn_llm_backend(state, member_id, &body.message);
    let plan_group_id = group_thread_id.to_owned();
    let plan_member_id = member_id.to_owned();
    let plan_skill = skill_instructions.map(str::to_owned);
    let plan_user_text = body.message.trim().to_owned();
    let plan_workspace_agents_md = load_workspace_agents_md_for_turn(state, member_id, &[])
        .await
        .map(|loaded| loaded.content);
    let now = state.clock().now();
    let (plan, from_agent_names) = match state
        .call_store(move |store| {
            let agent_memory_loaded = turn_memory(
                Some(store),
                &plan_member_id,
                MemoryContext::for_group_thread(Some(&plan_group_id)),
                now,
            );
            let agent_memory =
                (!agent_memory_loaded.trim().is_empty()).then_some(agent_memory_loaded.as_str());
            Ok(
                plan_peer_inbox_compaction_in_store_with_workspace_agents_md(
                    store,
                    &plan_group_id,
                    &plan_member_id,
                    PeerInboxCompactionContext {
                        skill_instructions: plan_skill.as_deref(),
                        agent_memory,
                        current_user_text: &plan_user_text,
                    },
                    plan_workspace_agents_md.as_deref(),
                ),
            )
        })
        .await
    {
        Ok(Some(planned)) => planned,
        Ok(None) | Err(_) => return,
    };

    let plan_for_summary = plan.clone();
    let summary = match tokio::task::spawn_blocking(move || {
        summarize_peer_inbox_for_compaction(&llm, &byok, &plan_for_summary, &from_agent_names)
    })
    .await
    {
        Ok(Some(summary)) => summary,
        Ok(None) => return,
        Err(err) => {
            tracing::error!(error = %err, "peer inbox compaction task failed");
            return;
        }
    };

    let apply_group_id = group_thread_id.to_owned();
    let apply_member_id = member_id.to_owned();
    let _ = state
        .call_store(move |store| {
            apply_peer_inbox_compaction(store, &apply_group_id, &apply_member_id, &plan, &summary);
            Ok(())
        })
        .await;
}

fn one_turn_llm_backend(
    state: &RuntimeApiState,
    agent_id: &str,
    message: &str,
) -> OneTurnLlmBackend {
    let mcp_fixture = state.ingress_mcp_stdio_fixture();
    let mcp_turn =
        mcp_fixture.filter(|fixture| ingress_mcp_matches_turn(fixture, agent_id, message));
    if let Some(fixture) = mcp_turn
        && build_ingress_mcp_turn(fixture).is_ok()
    {
        return OneTurnLlmBackend::Stub(stub_llm_for_state(state));
    }
    if state.ingress_uses_stub_llm() {
        OneTurnLlmBackend::Stub(stub_llm_for_state(state))
    } else if let Some(config) = state.openai_compat_config() {
        OneTurnLlmBackend::OpenAiCompatible(OpenAiCompatProvider::new(config.clone()))
    } else {
        OneTurnLlmBackend::Stub(stub_llm_for_state(state))
    }
}

struct RoutineTurnContext {
    routine_id: String,
    routine_title: String,
    routine_hint: String,
    stay_silent_reason: Option<String>,
    approval_paused: bool,
}

/// Per-LLM-call tracing flags (keeps [`execute_turn_llm`] arity within Clippy limits).
struct ExecuteTurnLlmTrace<'a> {
    trace: &'a TurnTrace,
    phase: LlmWakePhase,
    group_wake: bool,
    continuation_wake: bool,
    peer_orch: Option<&'a mut GroupTurnPeerOrchestration>,
    routine_context: Option<&'a mut RoutineTurnContext>,
    dm_preempt_watch: Option<crate::gateway::PreemptWatch>,
}

async fn load_workspace_agents_md_for_turn(
    state: &RuntimeApiState,
    agent_id: &str,
    resolved_secrets: &[crate::vault::ResolvedVaultSecret],
) -> Option<crate::workspace_agents_md::LoadedWorkspaceAgentsMd> {
    let workspace_root = state.workspace_root().to_path_buf();
    let agent_id = agent_id.to_owned();
    let redactor =
        (!resolved_secrets.is_empty()).then(|| crate::vault::VaultRedactor::new(resolved_secrets));
    tokio::task::spawn_blocking(move || {
        crate::workspace_agents_md::load_workspace_agents_md(
            &workspace_root,
            &agent_id,
            redactor.as_ref(),
        )
    })
    .await
    .ok()
    .flatten()
}

#[derive(Clone)]
struct IngressCompileContext {
    agent_id: AgentId,
    body: PostTurnBody,
    skill_instructions: Option<String>,
    workspace_agents_md: Option<String>,
    user_text: String,
    group_addressing_hint: Option<GroupAddressingHint>,
    thread_members: Option<Vec<GroupThreadMember>>,
    group_thread_id: Option<String>,
    current_user_message_id: Option<String>,
    user_message_created_at: Option<String>,
    offer_send_dm_to_user_tool: bool,
    offer_stay_silent_tool: bool,
    routine_execution_hint: Option<String>,
    user_preempted_prior_turn: bool,
    reserved_tool_loop_chars: usize,
    max_chars: usize,
    vault_redactor: Arc<crate::vault::VaultRedactor>,
    now: std::time::SystemTime,
    now_unix_secs: u64,
}

struct CompiledIngressContext {
    compiled: CompiledTurn,
    attachments_dir: Option<std::path::PathBuf>,
    reply_sanitize_name: Option<String>,
}

/// Store reads and prompt compilation run on the SQLite executor; network and image hydration do not.
fn compile_ingress_context(
    state: &RuntimeApiState,
    store: Option<&SqliteStore>,
    input: IngressCompileContext,
) -> Result<CompiledIngressContext, StoreError> {
    let agent_id = input.agent_id.as_str();
    let body = &input.body;
    let enriched_thread_members = input
        .thread_members
        .as_deref()
        .map(|members| with_workspace_skills(members, state.workspace_root()));
    let thread_members = enriched_thread_members.as_deref();
    let group_thread_id = input.group_thread_id.as_deref();
    let current_user_message_id = input.current_user_message_id.as_deref();
    let is_group = input.group_addressing_hint.is_some();
    let (history, compaction) =
        load_thread_context_for_llm(store, body.thread_id.as_deref(), current_user_message_id);
    let history = match current_user_message_id {
        Some(message_id) => history_through_current_user_turn(history, message_id),
        None => history,
    };
    let compaction = if current_user_message_id.is_some() {
        compaction.map(|state| crate::thread_compaction::causal_compaction_state(&history, state))
    } else {
        compaction
    };
    let mut attachments = HashMap::new();
    let mut attachments_dir = None;
    let mut peer_inbox = None;
    let mut sent_peer_messages = None;
    let agent_names_with_members: Option<HashMap<String, String>> =
        if group_thread_id.is_some() || thread_members.is_some() {
            let mut names: HashMap<String, String> = store
                .and_then(|s| s.list_agents().ok())
                .unwrap_or_default()
                .into_iter()
                .map(|a| (a.id, a.name))
                .collect();
            if let Some(members) = thread_members {
                names.extend(group_thread_member_id_names(members));
            }
            Some(names)
        } else {
            None
        };
    if let Some(store) = store {
        attachments_dir = Some(store.attachments_dir());
        if let Some(thread_id) = body.thread_id.as_deref() {
            let message_ids: Vec<String> = history.iter().map(|m| m.id.clone()).collect();
            attachments = store
                .attachments_by_message_for_ids(&message_ids)
                .unwrap_or_else(|error| {
                    tracing::warn!(error = %error, thread_id, "failed to load thread attachments");
                    HashMap::new()
                });
        }
        if let Some(group_id) = group_thread_id {
            let names = agent_names_with_members.clone().unwrap_or_default();
            let peer_compaction = store
                .get_peer_inbox_compaction(group_id, agent_id)
                .unwrap_or_default();
            let peer_watermark = (!peer_compaction.summary.trim().is_empty())
                .then_some(peer_compaction.summary_through_peer_id.as_deref())
                .flatten();
            let all_rows = store
                .list_peer_inbox_for_recipient_from_watermark(
                    group_id,
                    agent_id,
                    peer_watermark,
                    MAX_LLM_CONTEXT_MESSAGES,
                )
                .unwrap_or_default();
            peer_inbox = Some(PeerInboxCompileInput {
                compaction: peer_compaction,
                all_rows,
                from_agent_names: names.clone(),
                now_unix_secs: Some(input.now_unix_secs),
            });
            if let Some(since) = input.user_message_created_at.as_deref() {
                let sent = store
                    .list_whispers_sent_since(group_id, agent_id, since)
                    .unwrap_or_default();
                sent_peer_messages = sent_peer_messages_system_content(&sent, &names);
            }
        }
    }
    let now = input.now;
    let memory = turn_memory(
        store,
        agent_id,
        MemoryContext::for_group_thread(group_thread_id),
        now,
    );
    let identity = load_acting_agent_identity(store, agent_id);
    let transcript_options = thread_members.map(|_| CompileTranscriptOptions {
        group_canal_speaker_names: agent_names_with_members,
        acting_agent_id: Some(agent_id.to_owned()),
    });
    let already_posted = match (
        input.group_addressing_hint,
        current_user_message_id,
        thread_members,
    ) {
        (
            Some(GroupAddressingHint::Mentioned | GroupAddressingHint::BroadcastOptional),
            Some(message_id),
            Some(members),
        ) => group_canal_already_posted_hint(&canal_posters_since_user_message(
            &history, message_id, agent_id, members,
        )),
        _ => None,
    };
    let available_skills = available_skills_system_hint(
        state.workspace_root(),
        agent_id,
        input
            .skill_instructions
            .as_ref()
            .and(body.skill_id.as_deref()),
    );
    let vault_inventory = store
        .and_then(|s| s.list_vault_secrets_for_agent(agent_id).ok())
        .and_then(|rows| crate::vault::vault_inventory_system_content(&rows));
    let has_sqlite = state.has_sqlite_store();
    let offer_context_tools =
        state.context_tools_enabled() && has_sqlite && body.thread_id.is_some();
    let hints = turn_system_hints(TurnHintFlags {
        offer_send_dm_to_user_tool: input.offer_send_dm_to_user_tool,
        offer_send_to_agent_tool: is_group,
        offer_stay_silent_tool: input.offer_stay_silent_tool,
        offer_shell_exec_tool: state.shell_exec_config().is_some(),
        offer_routine_tools: state.routine_tools_enabled() && has_sqlite,
        offer_vault_tools: state.vault_tools_enabled() && has_sqlite,
        offer_working_plan_tool: offer_context_tools,
        offer_thread_history_tool: offer_context_tools,
        offer_tool_archive_tool: offer_context_tools,
        vault_inventory,
        routine_execution_hint: input.routine_execution_hint.as_deref(),
        available_skills,
        sent_peer_messages,
        is_group_canal_turn: is_group,
        group_addressing_hint: input.group_addressing_hint,
        thread_members,
        acting_agent_id: agent_id,
        acting_display_name: &identity.name,
        user_preempted_prior_turn: input.user_preempted_prior_turn,
        already_posted,
        now,
    });
    let current_turn = if !is_group {
        CurrentTurnInput::AppendNew(&input.user_text)
    } else if input.group_addressing_hint == Some(GroupAddressingHint::PeerPmWake) {
        CurrentTurnInput::Synthetic(&input.user_text)
    } else if let Some(message_id) = current_user_message_id {
        CurrentTurnInput::InHistory { message_id }
    } else {
        CurrentTurnInput::AppendNew(&input.user_text)
    };
    let mut active_plan = None;
    let mut tool_execution_ledger = None;
    if let (Some(store), Some(thread_id)) = (store, body.thread_id.as_deref()) {
        let plan_doc = store.get_working_plan(thread_id, agent_id).ok().flatten();
        let verified_facts = store
            .list_verified_facts(thread_id, agent_id)
            .unwrap_or_default();
        active_plan = crate::working_plan::render_working_plan_and_facts_for_context(
            plan_doc.as_ref(),
            &verified_facts,
            &input.vault_redactor,
        );
        let watermark_created_at: Option<&str> = compaction
            .as_ref()
            .filter(|c| !c.summary.trim().is_empty())
            .and_then(|c| c.summary_through_id.as_deref())
            .and_then(|wm_id| {
                history
                    .iter()
                    .find(|m| m.id == wm_id)
                    .map(|m| m.created_at.as_str())
            });
        let mut audit_rows = store
            .list_tool_audit_for_thread_agent(thread_id, agent_id, 64)
            .unwrap_or_default();
        if let Some(wm_ts) = watermark_created_at {
            audit_rows.retain(|r| r.created_at.as_str() > wm_ts);
        }
        let all_journal_rows = store
            .list_workspace_edit_journal(Some(agent_id), Some(thread_id), 64)
            .unwrap_or_default();
        let journal_rows = crate::tool_context_ledger::filter_journal_rows_by_timestamp_window(
            &all_journal_rows,
            watermark_created_at,
            None,
        );
        tool_execution_ledger = crate::tool_context_ledger::render_verified_tool_ledger(
            &audit_rows,
            &journal_rows,
            &input.vault_redactor,
            crate::tool_context_ledger::MAX_TOOL_LEDGER_ENTRIES,
            crate::tool_context_ledger::TOOL_LEDGER_MAX_CHARS,
        );
    }
    let compiled = compile_turn_with_report(&CompileTurnInput {
        skill_instructions: input.skill_instructions.as_deref(),
        workspace_agents_md: input.workspace_agents_md.as_deref(),
        agent_memory: (!memory.trim().is_empty()).then_some(memory.as_str()),
        active_plan: active_plan.as_deref(),
        tool_execution_ledger: tool_execution_ledger.as_deref(),
        thread_history: &history,
        current_turn,
        active_turn_user_message_id: current_user_message_id,
        compaction: compaction.as_ref(),
        transcript_options: transcript_options.as_ref(),
        acting_agent_identity: Some(&identity),
        peer_inbox: peer_inbox.as_ref(),
        system_hints: Some(&hints),
        attachments: Some(&attachments),
        reserved_chars: input.reserved_tool_loop_chars,
        max_chars: input.max_chars,
    });
    let reply_sanitize_name = match (is_group, thread_members) {
        (true, Some(members)) => Some(
            members
                .iter()
                .find(|member| member.agent_id == agent_id)
                .map(|member| member.identity.name.clone())
                .unwrap_or(identity.name),
        ),
        _ => None,
    };
    Ok(CompiledIngressContext {
        compiled,
        attachments_dir,
        reply_sanitize_name,
    })
}

#[allow(clippy::too_many_arguments)]
async fn execute_turn_llm(
    state: &RuntimeApiState,
    agent_id: &AgentId,
    body: &PostTurnBody,
    skill_instructions: Option<String>,
    group_addressing_hint: Option<GroupAddressingHint>,
    thread_members: Option<&[GroupThreadMember]>,
    group_canal_thread_id: Option<&str>,
    dm_wire_assistant_message_id: Option<String>,
    mut llm_trace: ExecuteTurnLlmTrace<'_>,
) -> Result<OneTurnOutcome, StoreError> {
    let trace = llm_trace.trace;
    let phase = llm_trace.phase;
    let group_wake = llm_trace.group_wake;
    let continuation_wake = llm_trace.continuation_wake;
    let started = Instant::now();
    let compile_agent = agent_id.clone();
    let agent_id = agent_id.as_str();

    let user_text_for_llm = crate::group_mentions::group_ingress_user_text_for_llm(
        group_addressing_hint,
        &body.message,
        skill_instructions.is_some(),
    );

    if configured_server_byok(state).is_none() {
        state
            .event_bus()
            .publish(missing_byok_agent_status().with_agent_scope(
                agent_id,
                group_canal_thread_id.or(body.thread_id.as_deref()),
            ));
        let outcome = OneTurnOutcome::RefusedMissingByok;
        trace.log_llm(
            agent_id,
            phase,
            group_wake,
            continuation_wake,
            started.elapsed().as_millis() as u64,
            llm_trace_outcome(&outcome, false),
            None,
        );
        return Ok(outcome);
    }

    let byok = configured_server_byok(state);
    let mcp_fixture = state.ingress_mcp_stdio_fixture();
    let mcp_turn =
        mcp_fixture.filter(|fixture| ingress_mcp_matches_turn(fixture, agent_id, &body.message));

    let is_group_canal_turn = group_addressing_hint.is_some();
    let group_thread_id = group_canal_thread_id
        .or(body.thread_id.as_deref())
        .filter(|_| is_group_canal_turn);
    let dm_persist_store = is_group_canal_turn
        .then(|| state.sqlite_service().ok())
        .flatten();

    let (llm, tool_gateway, offer_send_dm_to_user_tool): (
        OneTurnLlmBackend,
        Option<OneTurnToolGateway>,
        bool,
    ) = if let Some(fixture) = mcp_turn {
        match build_ingress_mcp_turn(fixture) {
            Ok((stub, gateway)) => (OneTurnLlmBackend::Stub(stub), Some(gateway), false),
            Err(_) => (
                OneTurnLlmBackend::Stub(stub_llm_for_state(state)),
                None,
                false,
            ),
        }
    } else if state.ingress_uses_stub_llm() {
        (
            OneTurnLlmBackend::Stub(stub_llm_for_state(state)),
            None,
            is_group_canal_turn,
        )
    } else if let Some(config) = state.openai_compat_config() {
        (
            OneTurnLlmBackend::OpenAiCompatible(OpenAiCompatProvider::new(config.clone())),
            None,
            is_group_canal_turn,
        )
    } else {
        state
            .event_bus()
            .publish(missing_byok_agent_status().with_agent_scope(agent_id, group_thread_id));
        let outcome = OneTurnOutcome::RefusedMissingByok;
        trace.log_llm(
            agent_id,
            phase,
            group_wake,
            continuation_wake,
            started.elapsed().as_millis() as u64,
            llm_trace_outcome(&outcome, false),
            None,
        );
        return Ok(outcome);
    };

    let offer_send_to_agent_tool = is_group_canal_turn;
    let offer_stay_silent_tool = is_group_canal_turn || llm_trace.routine_context.is_some();
    let routine_execution_hint = llm_trace
        .routine_context
        .as_ref()
        .map(|ctx| ctx.routine_hint.clone());
    let user_preempted_prior_turn = match llm_trace.peer_orch.as_ref() {
        Some(orch) => orch.user_preempted_prior_turn,
        None if llm_trace.routine_context.is_none() => state.take_dm_turn_preempted(agent_id),
        None => false,
    };
    let resolved_secrets = if state.has_sqlite_store() {
        let vault_agent_id = agent_id.to_string();
        match state
            .call_store(move |store| {
                store.resolve_vault_secrets_for_agent(
                    &vault_agent_id,
                    &crate::vault::VaultKey::from_env(),
                )
            })
            .await
        {
            Ok(secrets) => secrets,
            Err(error) => {
                state.event_bus().publish(
                    idle_agent_status()
                        .with_agent_scope(agent_id, group_thread_id.or(body.thread_id.as_deref())),
                );
                return Err(error);
            }
        }
    } else {
        Vec::new()
    };
    let loaded_workspace_agents_md =
        load_workspace_agents_md_for_turn(state, agent_id, &resolved_secrets).await;
    if let Some(ref loaded) = loaded_workspace_agents_md {
        trace.log_workspace_agents_md(agent_id, loaded.chars, loaded.truncated);
    }
    let vault_redactor = Arc::new(crate::vault::VaultRedactor::new(&resolved_secrets));
    let vault_redactor_for_tools = Arc::clone(&vault_redactor);
    let context_max_chars = state.turn_limits().context_max_chars.get();
    let effective_tool_loop_max_chars = state.turn_limits().effective_tool_loop_max_chars();
    let compile_input = IngressCompileContext {
        agent_id: compile_agent,
        body: body.clone(),
        skill_instructions: skill_instructions.clone(),
        workspace_agents_md: loaded_workspace_agents_md.map(|loaded| loaded.content),
        user_text: user_text_for_llm.clone(),
        group_addressing_hint,
        thread_members: thread_members.map(<[GroupThreadMember]>::to_vec),
        group_thread_id: group_thread_id.map(str::to_owned),
        current_user_message_id: llm_trace
            .peer_orch
            .as_ref()
            .map(|orch| orch.current_user_message_id.clone()),
        user_message_created_at: llm_trace
            .peer_orch
            .as_ref()
            .map(|orch| orch.user_message_created_at.clone()),
        offer_send_dm_to_user_tool,
        offer_stay_silent_tool,
        routine_execution_hint,
        user_preempted_prior_turn,
        reserved_tool_loop_chars: 0,
        max_chars: context_max_chars,
        vault_redactor,
        now: state.clock().now(),
        now_unix_secs: unix_now_secs(),
    };
    let rebuild_compile_input = compile_input.clone();
    let compiled = if state.has_sqlite_store() {
        let state_for_compile = state.clone();
        state
            .call_store(move |store| {
                compile_ingress_context(&state_for_compile, Some(store), compile_input)
            })
            .await
    } else {
        compile_ingress_context(state, None, compile_input)
    };
    let context = match compiled {
        Ok(context) => context,
        Err(error) => {
            state.event_bus().publish(
                idle_agent_status()
                    .with_agent_scope(agent_id, group_thread_id.or(body.thread_id.as_deref())),
            );
            return Err(error);
        }
    };
    let CompiledTurn {
        messages: mut compiled_chat_messages,
        new_peer_row_ids,
        pinned_non_system_tail,
    } = context.compiled;
    if let Some(dir) = context.attachments_dir {
        crate::attachments::hydrate_inline_images(&mut compiled_chat_messages, &dir).await;
    }
    let turn_has_images = compiled_chat_messages
        .iter()
        .any(crate::openai_compat::ChatCompletionMessage::has_inline_images);
    let group_canal_reply_sanitize = context.reply_sanitize_name;

    let (assistant_message_id, assistant_message_created_at) = if is_group_canal_turn {
        if let Some(orch) = llm_trace.peer_orch.as_mut() {
            let (id, created_at) = crate::store::SqliteStore::allocate_group_canal_message_slot(
                &mut orch.canal_message_slot_cursor,
            );
            (Some(id), Some(created_at))
        } else {
            (Some(crate::store::SqliteStore::allocate_message_id()), None)
        }
    } else {
        (dm_wire_assistant_message_id, None)
    };

    let tool_gateway = tool_gateway.or_else(|| {
        state
            .mcp_transport_client()
            .filter(|client| !client.is_empty())
            .map(|client| shared_mcp_tool_gateway(client.clone()))
    });
    let mcp_openai_tools = state
        .mcp_transport_client()
        .and_then(|client| client.openai_tools_wire());
    let request = OneTurnRequest {
        conversation_id: agent_id.to_string(),
        parent_message_id: INGRESS_PARENT_MESSAGE_ID.into(),
        user_text: user_text_for_llm,
        skill_instructions,
        compiled_chat_messages,
        byok,
        llm,
        tool_gateway,
        offer_send_dm_to_user_tool,
        offer_send_to_agent_tool,
        offer_stay_silent_tool,
        dm_persist_store,
        group_canal_thread_id: group_thread_id.map(str::to_string),
        thread_id: body
            .thread_id
            .clone()
            .or_else(|| group_thread_id.map(str::to_string)),
        group_canal_reply_sanitize,
        assistant_message_id,
        assistant_message_created_at,
        tool_loop_max: state.turn_limits().tool_loop_max,
        tool_time_budget_secs: state.turn_limits().agent_tool_time_budget_secs,
        test_seams: OneTurnTestSeams::default(),
        mcp_openai_tools,
        mcp_tool_result_max_chars: Some(state.turn_limits().mcp_tool_result_max_chars),
        debug_turn_id: Some(trace.id().to_string()),
        shell_exec: state.shell_exec_config_for_agent(agent_id).await,
    };

    let wake_depth = llm_trace
        .peer_orch
        .as_ref()
        .map_or(HopDepth::ZERO, |orch| orch.wake_depth);
    let canal_clock = llm_trace
        .peer_orch
        .as_ref()
        .and_then(|orch| orch.canal_message_slot_cursor.clone());
    let turn_budget = llm_trace
        .peer_orch
        .as_ref()
        .map(|orch| orch.turn_budget.clone())
        .unwrap_or_else(|| {
            crate::agent_loop::SharedTurnBudget::new(
                std::time::Duration::from_secs(
                    state.turn_limits().agent_tool_time_budget_secs.get(),
                ),
                state.turn_limits().turn_tool_calls_max,
            )
        });
    let audit_thread_id = request.scope().1.map(str::to_string);
    let mut gateway = Gateway::new()
        .with_peer_pm_hop_depth(wake_depth)
        .with_peer_pm_max_hop_depth(state.turn_limits().peer_pm_max_hop_depth)
        .with_canal_clock(canal_clock)
        .with_tool_concurrency(state.tool_call_permits())
        .with_shared_turn_budget(turn_budget)
        .with_pinned_non_system_tail(pinned_non_system_tail)
        .with_tool_loop_max_chars(effective_tool_loop_max_chars);
    if state.shell_exec_config().is_some() {
        gateway = gateway
            .with_terminal_manager(Arc::clone(state.terminal_manager()))
            .with_workspace_tools();
    }
    if state.has_sqlite_store() {
        let rebuild_state = state.clone();
        gateway = gateway.with_context_rebuilder(std::sync::Arc::new(
            move |reserved_tool_loop_chars: usize| {
                let state_for_rebuild = rebuild_state.clone();
                let mut input = rebuild_compile_input.clone();
                input.reserved_tool_loop_chars = reserved_tool_loop_chars;
                if reserved_tool_loop_chars > 0 {
                    input.max_chars = effective_tool_loop_max_chars;
                }
                Box::pin(async move {
                    let state_for_store = state_for_rebuild.clone();
                    let compiled = state_for_rebuild
                        .call_store(move |store| {
                            compile_ingress_context(&state_for_store, Some(store), input)
                        })
                        .await
                        .ok()?;
                    let mut messages = compiled.compiled.messages;
                    if let Some(dir) = compiled.attachments_dir {
                        crate::attachments::hydrate_inline_images(&mut messages, &dir).await;
                    }
                    Some(messages)
                })
            },
        ));
        let service = state.sqlite_service()?;
        gateway = gateway.with_tool_audit(crate::tool_policy::ToolAuditSink::new(
            service.clone(),
            Some(trace.id().to_string()),
            audit_thread_id.clone(),
        ));
        if state.context_tools_enabled()
            && let Some(ref thread_id_for_tools) = audit_thread_id
        {
            let plan_service = service.clone();
            let plan_thread_id = thread_id_for_tools.clone();
            let plan_redactor = Arc::clone(&vault_redactor_for_tools);
            gateway = gateway.with_working_plan_handler(Arc::new(move |agent_id, args| {
                let svc = plan_service.clone();
                let tid = plan_thread_id.clone();
                let red = Arc::clone(&plan_redactor);
                Box::pin(async move {
                    crate::working_plan::execute_working_plan_tool(
                        &svc, &agent_id, &tid, &args, &red,
                    )
                    .await
                })
            }));
            let history_service = service.clone();
            let history_thread_id = thread_id_for_tools.clone();
            let history_redactor = Arc::clone(&vault_redactor_for_tools);
            gateway = gateway.with_thread_history_handler(Arc::new(move |agent_id, args| {
                let svc = history_service.clone();
                let tid = history_thread_id.clone();
                let red = Arc::clone(&history_redactor);
                Box::pin(async move {
                    crate::thread_history_tool::execute_search_thread_history_tool(
                        &svc, &agent_id, &tid, &args, &red,
                    )
                    .await
                })
            }));
            let archive_service = service.clone();
            let archive_thread_id = thread_id_for_tools.clone();
            let archive_redactor = Arc::clone(&vault_redactor_for_tools);
            gateway = gateway.with_tool_archive_handler(Arc::new(move |agent_id, args| {
                let svc = archive_service.clone();
                let tid = archive_thread_id.clone();
                let red = Arc::clone(&archive_redactor);
                Box::pin(async move {
                    crate::tool_archive_tool::execute_read_tool_archive_tool(
                        &svc, &agent_id, &tid, &args, &red,
                    )
                    .await
                })
            }));
        }
        if !resolved_secrets.is_empty() {
            gateway = gateway.with_vault_secrets(resolved_secrets);
        }
        if state.routine_tools_enabled() {
            gateway = gateway.with_routine_tool_handler(
                crate::routines::build_routine_tool_handler(state.clone()),
            );
        }
        if state.vault_tools_enabled() {
            gateway =
                gateway.with_vault_request_handler(crate::vault::build_vault_request_tool_handler(
                    state.clone(),
                    audit_thread_id.clone(),
                    Some(trace.id().to_string()),
                ));
        }
        let perm_agent_id = agent_id.to_string();
        let perm_thread_id = audit_thread_id.clone();
        let perm_origin_id = llm_trace
            .peer_orch
            .as_ref()
            .and_then(|orch| orch.current_wake_origin_agent_id.clone());
        let perm_routine_id = llm_trace
            .routine_context
            .as_ref()
            .map(|ctx| ctx.routine_id.clone());
        let perm_routine_title = llm_trace
            .routine_context
            .as_ref()
            .map(|ctx| ctx.routine_title.clone());
        let perm_now_ms = crate::clock::unix_millis(state.clock().now());
        let turn_id_str = Some(trace.id().to_string());
        let perm_ctx = state
            .call_store(move |store| {
                let rules = store.list_effective_rules_for_agent(&perm_agent_id, perm_now_ms)?;
                let origin_agent_name = perm_origin_id
                    .as_deref()
                    .and_then(|orig_id| store.get_agent(orig_id).ok().map(|orig| orig.name));
                Ok(crate::gateway::TurnPermissionContext {
                    agent_id: perm_agent_id,
                    thread_id: perm_thread_id,
                    now_ms: perm_now_ms,
                    rules,
                    origin_agent_id: perm_origin_id,
                    origin_agent_name,
                    turn_id: turn_id_str,
                    routine_id: perm_routine_id,
                    routine_title: perm_routine_title,
                    sqlite: Some(service),
                    prior_batch_tools: Vec::new(),
                    remaining_batch_tools: Vec::new(),
                })
            })
            .await?;
        gateway = gateway.with_permission_context(perm_ctx);
    }
    if let Some(group_id) = group_thread_id {
        let start_stop_generation = llm_trace.peer_orch.as_ref().map_or_else(
            || state.group_turn_queues().stop_generation(group_id),
            |orch| orch.turn_start_stop_generation,
        );
        let already_stopped =
            state.group_turn_queues().stop_generation(group_id) > start_stop_generation;
        let wake_start_generation = if already_stopped {
            0
        } else {
            state.group_turn_queues().enqueue_generation(group_id)
        };
        let watch = state
            .group_turn_queues()
            .preempt_watch(group_id, start_stop_generation);
        let state_for_preempt = state.clone();
        let group_id_owned = group_id.to_owned();
        gateway = gateway
            .with_preempt_check(std::sync::Arc::new(move || {
                state_for_preempt
                    .group_turn_queues()
                    .enqueue_generation(&group_id_owned)
                    > wake_start_generation
                    || state_for_preempt
                        .group_turn_queues()
                        .stop_generation(&group_id_owned)
                        > start_stop_generation
            }))
            .with_preempt_watch(watch);
    } else if let Some(watch) = llm_trace.dm_preempt_watch.clone() {
        gateway = gateway.with_preempt_watch(watch);
    }
    let outcome = run_one_turn(state.event_bus(), Some(&mut gateway), request).await;
    let interactive_card_paused =
        gateway.approval_request_paused() || gateway.vault_request_paused();
    if let Some(routine_ctx) = llm_trace.routine_context.as_mut() {
        routine_ctx.stay_silent_reason = gateway.last_stay_silent_reason().map(str::to_string);
        routine_ctx.approval_paused = interactive_card_paused;
    }
    let outcome = classify_rejected_images(outcome, turn_has_images);
    if let Some(orch) = llm_trace.peer_orch.as_mut() {
        orch.wake_approval_paused = interactive_card_paused;
        if gateway.is_preempted() {
            orch.wake_preempted = true;
            orch.priority_pms_sent.clear();
        } else {
            orch.priority_pms_sent = gateway.priority_pms_sent().to_vec();
        }
        orch.canal_message_slot_cursor = gateway.canal_clock().map(str::to_string);
    }
    let silent = matches!(
        &outcome,
        OneTurnOutcome::Completed { assistant_text, .. }
            if group_canal_assistant_reply_is_silent(assistant_text)
    );
    let llm_upstream_detail = match &outcome {
        OneTurnOutcome::FailedUpstream { detail, .. } => Some(detail.as_str()),
        _ => None,
    };
    trace.log_llm(
        agent_id,
        phase,
        group_wake,
        continuation_wake,
        started.elapsed().as_millis() as u64,
        llm_trace_outcome(&outcome, silent),
        llm_upstream_detail,
    );
    let model_saw_prompt = match &outcome {
        OneTurnOutcome::Completed { .. } => true,
        OneTurnOutcome::RefusedMissingByok
        | OneTurnOutcome::FailedUpstream { .. }
        | OneTurnOutcome::RefusedSkillNotFound
        | OneTurnOutcome::RefusedAgentNotFound => false,
    };
    if let (true, Some(gtid)) = (model_saw_prompt, group_thread_id) {
        let delivered_thread = gtid.to_owned();
        let delivered_agent = agent_id.to_owned();
        if let Err(err) = state
            .call_store(move |store| {
                store.mark_peer_inbox_rows_delivered(
                    &delivered_thread,
                    &delivered_agent,
                    &new_peer_row_ids,
                )
            })
            .await
        {
            tracing::warn!(error = %err, agent_id, "failed to mark rendered peer PMs delivered");
        }
    }
    if model_saw_prompt
        && !interactive_card_paused
        && !gateway.is_preempted()
        && state.has_sqlite_store()
        && let Some(tid) = body.thread_id.as_deref().filter(|s| !s.trim().is_empty())
    {
        let plan_tid = tid.to_owned();
        let plan_aid = agent_id.to_owned();
        if let Err(err) = state
            .call_store(move |store| store.delete_working_plan_if_completed(&plan_tid, &plan_aid))
            .await
        {
            tracing::warn!(error = %err, agent_id, "failed to auto-clean completed working plan");
        }
    }
    Ok(outcome)
}

fn load_acting_agent_identity(store: Option<&SqliteStore>, agent_id: &str) -> AgentIdentityProfile {
    let Some(store) = store else {
        return AgentIdentityProfile::from_agent_name(agent_id);
    };
    match store.get_agent(agent_id) {
        Ok(agent) => AgentIdentityProfile::from_store_agent(&agent),
        Err(_) => AgentIdentityProfile::from_agent_name(agent_id),
    }
}

/// Load transcript rows + compaction state for LLM compile (errors → empty history).
fn load_thread_context_for_llm(
    store: Option<&SqliteStore>,
    thread_id: Option<&str>,
    current_user_message_id: Option<&str>,
) -> (Vec<Message>, Option<ThreadCompactionState>) {
    let Some(thread_id) = thread_id.filter(|id| !id.trim().is_empty()) else {
        return (Vec::new(), None);
    };
    let Some(store) = store else {
        return (Vec::new(), None);
    };
    let compaction = store.get_thread_compaction(thread_id).ok();
    let watermark = compaction
        .as_ref()
        .filter(|state| !state.summary.trim().is_empty())
        .and_then(|state| state.summary_through_id.as_deref());
    let mut history = store
        .list_messages_for_thread_from_watermark(thread_id, watermark, MAX_LLM_CONTEXT_MESSAGES)
        .unwrap_or_default();
    if let (Some(_), Some(current_id)) = (watermark, current_user_message_id)
        && !history.iter().any(|m| m.id == current_id)
    {
        history = store
            .list_messages_for_thread_from_watermark(thread_id, None, MAX_LLM_CONTEXT_MESSAGES)
            .unwrap_or_default();
    }
    (history, compaction)
}

fn stub_llm_for_state(state: &RuntimeApiState) -> StubByokProvider {
    if let Some(provider) = state.ingress_stub_sequential_provider() {
        provider.as_ref().clone()
    } else {
        StubByokProvider::with_reply(STUB_ASSISTANT_REPLY)
    }
}

/// Where a turn posted to a group thread goes (`None` for DM turns, and without a store).
fn post_turn_group_target(store: Option<&SqliteStore>, body: &PostTurnBody) -> Option<String> {
    let thread_id = body
        .thread_id
        .as_deref()
        .filter(|id| !id.trim().is_empty())?;
    let store = store?;
    let is_group = store
        .get_thread(thread_id)
        .map(|thread| thread.kind == ThreadKind::Group)
        .unwrap_or(false);
    is_group.then(|| thread_id.to_string())
}

/// `409 turn_in_progress`: this conversation is already answering.
fn turn_in_progress_response() -> axum::response::Response {
    crate::api_http_errors::api_error(
        StatusCode::CONFLICT,
        "turn_in_progress",
        TURN_IN_PROGRESS_DETAIL,
    )
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct PostTurnWireBody {
    #[serde(default)]
    agent_id: Option<String>,
    message: String,
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default)]
    skill_id: Option<String>,
    #[serde(default)]
    attachment_ids: Vec<String>,
    #[serde(default)]
    idempotency_key: Option<String>,
}

/// `POST /api/turns` — one user message, server BYOK, public bus events, optional SQLite persistence.
pub async fn post_turn(
    State(state): State<RuntimeApiState>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> impl IntoResponse {
    let wire: PostTurnWireBody = match crate::api_http_errors::parse_json_body(&body) {
        Ok(wire) => wire,
        Err(response) => return *response,
    };
    let header_key = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let body_key = wire
        .idempotency_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let (Some(h), Some(b)) = (&header_key, &body_key)
        && h != b
    {
        return api_error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "Idempotency-Key header and body idempotency_key must match",
        );
    }
    let idempotency_key = header_key.or(body_key);
    let body = PostTurnBody {
        agent_id: wire.agent_id,
        message: wire.message,
        thread_id: wire.thread_id,
        skill_id: wire.skill_id,
        attachment_ids: wire.attachment_ids,
    };
    turn_submission_response(
        crate::application_services::submit_turn_with_idempotency(&state, body, idempotency_key)
            .await,
    )
}

/// `POST /api/turns/:turn_id/retry` — explicit retry of an `interrupted` or `failed` turn.
pub async fn post_turn_retry(
    State(state): State<RuntimeApiState>,
    crate::api_http_errors::ApiPath(turn_id): crate::api_http_errors::ApiPath<String>,
) -> impl IntoResponse {
    let trimmed = turn_id.trim();
    if trimmed.is_empty() {
        return api_error(StatusCode::BAD_REQUEST, "bad_request", "turn_id required");
    }
    turn_submission_response(
        crate::application_services::retry_turn(&state, trimmed.to_string()).await,
    )
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PostTurnStopBody {
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub thread_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TurnStopOutcome {
    pub stopped: bool,
}

/// `POST /api/turns/stop` — explicitly stop the active 1:1 or circle conversation turn.
pub async fn post_turn_stop(
    State(state): State<RuntimeApiState>,
    body: Bytes,
) -> impl IntoResponse {
    let wire: PostTurnStopBody = match crate::api_http_errors::parse_json_body(&body) {
        Ok(wire) => wire,
        Err(response) => return *response,
    };
    match crate::application_services::stop_turn(&state, wire).await {
        Ok(outcome) => (StatusCode::OK, Json(outcome)).into_response(),
        Err(TurnSubmissionError::ShuttingDown) => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "shutting_down",
            "runtime is shutting down",
        ),
        Err(TurnSubmissionError::Store(error)) => store_persist_error_response(error),
        Err(other) => api_error(StatusCode::BAD_REQUEST, "bad_request", other.to_string()),
    }
}

pub(crate) async fn stop_turn_command(
    state: &RuntimeApiState,
    body: PostTurnStopBody,
) -> Result<TurnStopOutcome, TurnSubmissionError> {
    let raw_agent_id = body
        .agent_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let raw_thread_id = body
        .thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if raw_agent_id.is_none() && raw_thread_id.is_none() {
        return Err(TurnSubmissionError::Store(StoreError::BadRequest {
            detail: "agent_id or thread_id required".into(),
        }));
    }
    let agent_id = match raw_agent_id {
        Some(raw) => {
            let Some(parsed) = AgentId::parse(&raw) else {
                return Err(TurnSubmissionError::Store(StoreError::BadRequest {
                    detail: "invalid agent_id".into(),
                }));
            };
            Some(parsed.as_str().to_string())
        }
        None => None,
    };

    let (resolved_thread_id, is_group_thread) = if state.has_sqlite_store() {
        let lookup_agent = agent_id.clone();
        let lookup_thread = raw_thread_id.clone();
        state
            .call_store(move |store| {
                if let Some(tid) = lookup_thread {
                    let is_group = store
                        .get_thread(&tid)
                        .map(|t| t.kind == ThreadKind::Group)
                        .unwrap_or(false);
                    return Ok((Some(tid), is_group));
                }
                if let Some(aid) = lookup_agent
                    && store.get_agent(&aid).is_ok()
                    && let Ok(dm) = store.find_or_create_agent_owned_thread(&aid)
                {
                    return Ok((Some(dm.id), false));
                }
                Ok((None, false))
            })
            .await?
    } else {
        (raw_thread_id, false)
    };

    let mut group_stopped = false;
    if let Some(tid) = resolved_thread_id.as_deref()
        && (is_group_thread || state.group_turn_queues().is_thread_claimed(tid))
    {
        let (was_active, drained) = state.group_turn_queues().cancel_and_drain_thread(tid);
        group_stopped = was_active || !drained.is_empty();
        for job in drained {
            if state.has_sqlite_store() {
                let turn_id = job.turn_id.clone();
                let _ = state
                    .call_store(move |store| store.complete_turn(&turn_id, None, None))
                    .await;
            }
            publish_turn_completed_with_outbox(
                state,
                &job.thread_id,
                &job.turn_id,
                HttpTurnOutcome::Completed,
            )
            .await;
        }
        if was_active {
            state.group_turn_queues().wait_for_thread_idle(tid).await;
        }
    }

    // Before cancelling the running holder, so its waiting continuation driver claims nothing.
    let mut queued_dm_stopped = false;
    if state.has_sqlite_store()
        && !is_group_thread
        && let Some(tid) = resolved_thread_id.clone()
    {
        queued_dm_stopped = state
            .call_store(move |store| store.interrupt_queued_dm_turns(&tid))
            .await
            .is_ok_and(|count| count > 0);
    }

    let dm_stopped = state.cancel_dm_turns(resolved_thread_id.as_deref(), agent_id.as_deref())
        || queued_dm_stopped;
    state
        .wait_for_dm_turns_idle(resolved_thread_id.as_deref(), agent_id.as_deref())
        .await;

    let mut approvals_stopped = false;
    if state.has_sqlite_store()
        && let Some(tid) = resolved_thread_id.as_deref()
    {
        let stop_tid = tid.to_string();
        let now_ms = crate::clock::unix_millis(state.clock().now());
        if let Ok(events) = state
            .call_store(move |store| {
                let mut out = Vec::new();
                if let Ok(Some(vault_ev)) =
                    store.cancel_pending_vault_requests_for_thread(&stop_tid)
                {
                    out.push(vault_ev);
                }
                out.extend(store.supersede_pending_approvals_for_thread(&stop_tid, now_ms)?);
                Ok(out)
            })
            .await
        {
            approvals_stopped = !events.is_empty();
            for outbox in events {
                state.event_bus().publish_with_seq(outbox.seq, outbox.event);
            }
            if approvals_stopped {
                state.routine_runtime().notify_wake();
                state.dream_runtime().notify_wake();
            }
        }
    }

    Ok(TurnStopOutcome {
        stopped: group_stopped || dm_stopped || approvals_stopped,
    })
}

/// Submit an internal runtime continuation turn (`[Permissions: ...]` or `[Vault: ...]`) without
/// exposing a spoofable HTTP payload, emitting `message.user`, hijacking thread titles, polluting
/// Dream memory consolidation, or preempting active Circle peers.
pub(crate) async fn submit_system_continuation_turn(
    state: &RuntimeApiState,
    thread_id: &str,
    agent_id: &str,
    system_body: String,
) {
    if state.is_shutting_down() || !state.has_sqlite_store() {
        return;
    }
    if configured_server_byok(state).is_none() {
        return;
    }
    let Some(parsed_agent) = AgentId::parse(agent_id) else {
        return;
    };
    let trimmed_body = system_body.trim().to_string();
    if trimmed_body.is_empty() {
        return;
    }
    let tid_lookup = thread_id.trim().to_string();
    if tid_lookup.is_empty() {
        return;
    }
    let Ok(thread) = state
        .call_store({
            let tid = tid_lookup.clone();
            move |store| store.get_thread(&tid)
        })
        .await
    else {
        return;
    };

    match thread.kind {
        ThreadKind::Group => {
            let Ok(runtime) = tokio::runtime::Handle::try_current() else {
                return;
            };
            let trace = TurnTrace::new();
            let candidate_turn_id = trace.id().to_string();
            let workspace_root = state.workspace_root().to_path_buf();
            let target_agent = parsed_agent.as_str().to_string();
            let tid_for_store = thread.id.clone();
            let body_for_store = trimmed_body.clone();
            let state_for_enqueue = state.clone();
            let _ = state
                .call_store(move |store| {
                    let members = store.list_thread_members(&tid_for_store)?;
                    if !members.iter().any(|m| m == &target_agent) {
                        return Ok(None);
                    }
                    let thread_members =
                        load_group_thread_members_with_skills(store, &members, &workspace_root)?;
                    let outcome = store.accept_group_turn(AcceptGroupTurnInput {
                        turn_id: &candidate_turn_id,
                        thread_id: &tid_for_store,
                        user_body: &body_for_store,
                        skill_id: None,
                        attachment_ids: &[],
                        idempotency_key: None,
                        request_hash: None,
                        is_system_continuation: true,
                        continuation_target_agent_id: Some(&target_agent),
                    })?;
                    let AcceptGroupTurnOutcome::Accepted {
                        turn,
                        user_message,
                        turn_accepted_outbox,
                        ..
                    } = outcome
                    else {
                        return Ok(None);
                    };
                    let prepared = GroupTurnPrepared {
                        turn_id: turn.id,
                        body: PostTurnBody {
                            agent_id: Some(target_agent.clone()),
                            message: body_for_store,
                            thread_id: Some(tid_for_store.clone()),
                            skill_id: None,
                            attachment_ids: Vec::new(),
                        },
                        thread_id: tid_for_store,
                        skill_instructions: None,
                        user_message_id: user_message.id,
                        user_message_created_at: user_message.created_at,
                        members,
                        thread_members,
                        members_to_run: vec![target_agent],
                        group_addressing_broadcast: false,
                        accepted_outbox_seq: Some(turn_accepted_outbox.seq),
                        is_system_continuation: true,
                    };
                    state_for_enqueue
                        .group_turn_queues()
                        .enqueue_continuation_on(
                            Arc::new(state_for_enqueue.clone()),
                            prepared,
                            &runtime,
                        );
                    Ok(Some(()))
                })
                .await;
        }
        ThreadKind::Agent => {
            let trace = TurnTrace::new();
            let tid = thread.id;
            if !enqueue_dm_system_continuation(
                state,
                &trace,
                &tid,
                parsed_agent.as_str(),
                trimmed_body,
            )
            .await
            {
                return;
            }
            drive_queued_dm_turns(state, &tid, parsed_agent.as_str()).await;
        }
    }
}

/// Persist the DM continuation as a `queued` turn, retrying while the SQLite queue is saturated.
async fn enqueue_dm_system_continuation(
    state: &RuntimeApiState,
    trace: &TurnTrace,
    thread_id: &str,
    agent_id: &str,
    body: String,
) -> bool {
    const BUSY_RETRIES: u32 = 50;
    for attempt in 0..=BUSY_RETRIES {
        let turn_id = trace.id().to_string();
        let tid = thread_id.to_string();
        let aid = agent_id.to_string();
        let body = body.clone();
        match state
            .call_store(move |store| {
                store.enqueue_dm_system_continuation(&turn_id, &aid, &tid, &body)
            })
            .await
        {
            Ok(_) => return true,
            Err(StoreError::Busy) if attempt < BUSY_RETRIES && !state.is_shutting_down() => {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            Err(error) => {
                tracing::error!(
                    thread_id = %thread_id,
                    agent_id = %agent_id,
                    error = %error,
                    "failed to queue DM system continuation"
                );
                return false;
            }
        }
    }
    false
}

/// Run every `queued` DM continuation on `thread_id` in FIFO order, waiting (no deadline) for the
/// thread slot. Turns left queued at shutdown are resumed by `resume_queued_turns` on restart.
pub(crate) async fn drive_queued_dm_turns(
    state: &RuntimeApiState,
    thread_id: &str,
    agent_id: &str,
) {
    loop {
        if state.is_shutting_down() || !state.has_sqlite_store() {
            return;
        }
        let Some(thread_guard) = state.lock_dm_thread_waiting(thread_id, agent_id).await else {
            return;
        };
        let turn_slot = tokio::select! {
            permit = state.acquire_turn_permit() => permit,
            () = state.lifecycle().wait_for_shutdown() => None,
        };
        let Some(turn_slot) = turn_slot else {
            return;
        };
        let claim_tid = thread_id.to_string();
        let claimed = match state
            .call_store(move |store| store.claim_next_queued_dm_turn(&claim_tid))
            .await
        {
            Ok(Some(turn)) => turn,
            Ok(None) => return,
            Err(error) => {
                tracing::warn!(thread_id = %thread_id, error = %error, "claim queued DM continuation failed");
                return;
            }
        };
        let Some(parsed_agent) = claimed.agent_id.as_deref().and_then(AgentId::parse) else {
            let fail_id = claimed.id.clone();
            let _ = state
                .call_store(move |store| {
                    store.fail_turn(&fail_id, USER_MESSAGE_TURN_STATUS_AGENT_NOT_FOUND, false)
                })
                .await;
            continue;
        };
        let trace = TurnTrace::with_turn_id(claimed.id.clone());
        trace.log_start(
            TurnKind::Agent,
            Some(thread_id),
            claimed.user_body.chars().count(),
        );
        let Some(assistant_message_id) =
            SqliteStore::dm_assistant_message_id_for_user(&claimed.user_message_id)
        else {
            let fail_id = claimed.id.clone();
            let _ = state
                .call_store(move |store| {
                    store.fail_turn(&fail_id, USER_MESSAGE_TURN_STATUS_UPSTREAM_FAILED, false)
                })
                .await;
            continue;
        };
        let turn_body = PostTurnBody {
            agent_id: Some(parsed_agent.as_str().to_string()),
            message: claimed.user_body.clone(),
            thread_id: Some(thread_id.to_string()),
            skill_id: None,
            attachment_ids: Vec::new(),
        };
        // Never trigger thread compaction mid-task during an internal permission/vault resume turn;
        // compaction runs on human turns and post-turn once the active task finishes.
        let early_row = EarlyDmUserRow {
            turn_id: claimed.id.clone(),
            thread_id: thread_id.to_string(),
            user_message_id: claimed.user_message_id.clone(),
            assistant_message_id,
        };
        let _dm_turn_slot = state.lock_dm_turn(parsed_agent.as_str()).await;
        let activity = state
            .agent_activity()
            .begin_turn(Some(parsed_agent.as_str()));
        let in_flight = state.lifecycle().begin_in_flight_work();
        let task_id = in_flight.task_id();
        let join = tokio::spawn(run_dm_turn_task(DmTurnTask {
            state: state.clone(),
            agent_id: parsed_agent,
            body: turn_body,
            user_text: claimed.user_body,
            skill_instructions: None,
            idempotency_key: None,
            request_hash: None,
            existing_user_row: Some(early_row),
            trace: trace.clone_for_detached_task(),
            thread_guard,
            _activity: activity,
            _turn_slot: turn_slot,
            _in_flight: in_flight,
        }));
        state
            .lifecycle()
            .register_abort_handle_for_task(task_id, join.abort_handle());
        let _ = join.await;
    }
}

enum PreparedSubmission {
    Queued(TurnSubmission),
    Agent {
        body: PostTurnBody,
        idempotency_key: Option<String>,
        request_hash: Option<String>,
    },
    Finished(TurnIngressSuccess),
}

fn upstream_kind_from_error_code(code: Option<&str>) -> crate::openai_compat::UpstreamFailureKind {
    use crate::openai_compat::UpstreamFailureKind;
    match code {
        Some(USER_MESSAGE_TURN_STATUS_UPSTREAM_UNAUTHORIZED) => UpstreamFailureKind::Unauthorized,
        Some(USER_MESSAGE_TURN_STATUS_UPSTREAM_RATE_LIMITED) => UpstreamFailureKind::RateLimited,
        Some(USER_MESSAGE_TURN_STATUS_UPSTREAM_UNREACHABLE) => UpstreamFailureKind::Unreachable,
        Some(USER_MESSAGE_TURN_STATUS_UPSTREAM_REJECTED_IMAGES) => {
            UpstreamFailureKind::RejectedImages
        }
        _ => UpstreamFailureKind::Other,
    }
}

fn replay_existing_turn(
    store: &SqliteStore,
    existing: DurableTurn,
) -> Result<PreparedSubmission, TurnSubmissionError> {
    match existing.kind {
        ThreadKind::Group => {
            let queue_position = if existing.status == TurnStatus::Queued {
                store.queue_position_for_turn(&existing.thread_id, existing.seq)?
            } else {
                0
            };
            Ok(PreparedSubmission::Queued(TurnSubmission::Queued {
                turn_id: existing.id,
                thread_id: existing.thread_id,
                user_message_id: existing.user_message_id,
                queue_position,
            }))
        }
        ThreadKind::Agent => match existing.status {
            TurnStatus::Completed => Ok(PreparedSubmission::Finished(TurnIngressSuccess {
                outcome: OneTurnOutcome::Completed {
                    assistant_message_id: existing.assistant_message_id.unwrap_or_default(),
                    assistant_text: existing.assistant_reply.unwrap_or_default(),
                    assistant_message_created_at: None,
                },
                persisted_thread_id: Some(existing.thread_id),
                user_message_id: Some(existing.user_message_id),
            })),
            TurnStatus::Failed => {
                let kind = upstream_kind_from_error_code(existing.error_code.as_deref());
                let detail = existing.error_code.unwrap_or_default();
                Ok(PreparedSubmission::Finished(TurnIngressSuccess {
                    outcome: OneTurnOutcome::FailedUpstream { kind, detail },
                    persisted_thread_id: Some(existing.thread_id),
                    user_message_id: Some(existing.user_message_id),
                }))
            }
            TurnStatus::Queued | TurnStatus::Running => Err(TurnSubmissionError::InProgress),
            TurnStatus::Interrupted => Err(TurnSubmissionError::NotRetryable),
        },
    }
}

fn prepare_submission(
    state: &RuntimeApiState,
    store: Option<&SqliteStore>,
    body: PostTurnBody,
    idempotency_key: Option<String>,
    publish_user_message_event: bool,
    runtime: &tokio::runtime::Handle,
) -> Result<PreparedSubmission, TurnSubmissionError> {
    let request_hash = idempotency_key.as_deref().map(|_| {
        compute_turn_request_hash(
            body.agent_id.as_deref(),
            body.thread_id.as_deref(),
            body.message.trim(),
            body.skill_id.as_deref(),
            &body.attachment_ids,
        )
    });
    if let (Some(store), Some(key), Some(hash)) =
        (store, idempotency_key.as_deref(), request_hash.as_deref())
        && let Some(existing) = store.find_turn_by_idempotency_key(key)?
    {
        if existing.request_hash.as_deref() != Some(hash) {
            return Err(TurnSubmissionError::IdempotencyConflict);
        }
        return replay_existing_turn(store, existing);
    }
    validate_attachment_ids(store, &body)?;
    if let Some(thread_id) = post_turn_group_target(store, &body) {
        let store = store.ok_or(StoreError::Unavailable)?;
        return match prepare_group_turn_persist(
            state,
            store,
            body,
            &thread_id,
            idempotency_key.as_deref(),
            request_hash.as_deref(),
            publish_user_message_event,
        ) {
            Ok(GroupTurnAcceptResult::Accepted(prepared)) => {
                let prepared = *prepared;
                let turn_id = prepared.turn_id.clone();
                let thread_id = prepared.thread_id.clone();
                let user_message_id = prepared.user_message_id.clone();
                // Commit and FIFO admission stay in the same serialized SQLite job. Reply
                // Scheduling on different async workers cannot reorder persisted user inputs.
                let queue_position = state.group_turn_queues().enqueue_on(
                    Arc::new(state.clone()),
                    prepared,
                    runtime,
                );
                Ok(PreparedSubmission::Queued(TurnSubmission::Queued {
                    turn_id,
                    thread_id,
                    user_message_id,
                    queue_position,
                }))
            }
            Ok(GroupTurnAcceptResult::IdempotentReplay {
                turn_id,
                thread_id,
                user_message_id,
                queue_position,
            }) => Ok(PreparedSubmission::Queued(TurnSubmission::Queued {
                turn_id,
                thread_id,
                user_message_id,
                queue_position,
            })),
            Ok(GroupTurnAcceptResult::IdempotencyConflict) => {
                Err(TurnSubmissionError::IdempotencyConflict)
            }
            Ok(GroupTurnAcceptResult::QueueFull) => Err(TurnSubmissionError::QueueFull),
            Err(
                TurnIngressResult::StorePrecondition(error) | TurnIngressResult::Persist(error),
            ) => Err(error.into()),
            Err(TurnIngressResult::TurnInProgress) => Err(TurnSubmissionError::InProgress),
            Err(TurnIngressResult::RuntimeBusy) => Err(TurnSubmissionError::RuntimeBusy),
            Err(TurnIngressResult::Ok(success)) => Ok(PreparedSubmission::Finished(success)),
        };
    }
    Ok(PreparedSubmission::Agent {
        body,
        idempotency_key,
        request_hash,
    })
}

pub(crate) async fn submit_turn_command_with_idempotency(
    state: &RuntimeApiState,
    body: PostTurnBody,
    idempotency_key: Option<String>,
) -> Result<TurnSubmission, TurnSubmissionError> {
    submit_turn_command_internal(state, body, idempotency_key, true).await
}

async fn submit_turn_command_internal(
    state: &RuntimeApiState,
    body: PostTurnBody,
    idempotency_key: Option<String>,
    publish_user_message_event: bool,
) -> Result<TurnSubmission, TurnSubmissionError> {
    let runtime = tokio::runtime::Handle::current();
    let prepared = if state.has_sqlite_store() {
        let state_for_submit = state.clone();
        state
            .call_store(move |store| {
                Ok(prepare_submission(
                    &state_for_submit,
                    Some(store),
                    body,
                    idempotency_key,
                    publish_user_message_event,
                    &runtime,
                ))
            })
            .await??
    } else {
        prepare_submission(
            state,
            None,
            body,
            idempotency_key,
            publish_user_message_event,
            &runtime,
        )?
    };
    match prepared {
        PreparedSubmission::Queued(outcome) => Ok(outcome),
        PreparedSubmission::Finished(success) => Ok(TurnSubmission::Executed(success)),
        PreparedSubmission::Agent {
            body,
            idempotency_key,
            request_hash,
        } => {
            let trace = TurnTrace::new();
            trace.log_start(
                TurnKind::Agent,
                body.thread_id.as_deref(),
                body.message.len(),
            );
            match run_agent_turn_ingress_with_idempotency(
                state,
                body,
                idempotency_key,
                request_hash,
                &trace,
            )
            .await
            {
                TurnIngressResult::StorePrecondition(error) | TurnIngressResult::Persist(error) => {
                    Err(error.into())
                }
                TurnIngressResult::TurnInProgress => Err(TurnSubmissionError::InProgress),
                TurnIngressResult::RuntimeBusy => Err(TurnSubmissionError::RuntimeBusy),
                TurnIngressResult::Ok(success) => Ok(TurnSubmission::Executed(success)),
            }
        }
    }
}

enum PreparedRetry {
    Queued(TurnSubmission),
    ReadyDm {
        turn: Box<DurableTurn>,
        assistant_message_id: String,
        attachment_ids: Vec<String>,
        skill_instructions: Option<String>,
    },
}

pub(crate) async fn retry_turn_command(
    state: &RuntimeApiState,
    turn_id_or_user_message_id: String,
) -> Result<TurnSubmission, TurnSubmissionError> {
    if !state.has_sqlite_store() {
        return Err(StoreError::Unavailable.into());
    }
    if configured_server_byok(state).is_none() {
        return Ok(TurnSubmission::Executed(TurnIngressSuccess {
            outcome: OneTurnOutcome::RefusedMissingByok,
            persisted_thread_id: None,
            user_message_id: None,
        }));
    }
    let runtime = tokio::runtime::Handle::current();
    let state_for_retry = state.clone();
    let prepared = state
        .call_store(
            move |store| match store.prepare_retry_turn(&turn_id_or_user_message_id)? {
                RetryTurnOutcome::NotFound => {
                    Ok(Err(TurnSubmissionError::Store(StoreError::NotFound {
                        entity: format!("turn:{turn_id_or_user_message_id}"),
                    })))
                }
                RetryTurnOutcome::NotRetryable => Ok(Err(TurnSubmissionError::NotRetryable)),
                RetryTurnOutcome::TurnInProgress => Ok(Err(TurnSubmissionError::InProgress)),
                RetryTurnOutcome::QueuedGroup {
                    turn,
                    user_message_created_at,
                    attachment_ids,
                    queue_position: _,
                    turn_accepted_outbox,
                } => {
                    let turn_id = turn.id.clone();
                    let thread_id = turn.thread_id.clone();
                    let user_message_id = turn.user_message_id.clone();
                    let prepared_group = build_group_turn_prepared_from_durable_turn(
                        store,
                        state_for_retry.workspace_root(),
                        turn,
                        user_message_created_at,
                        attachment_ids,
                        Some(turn_accepted_outbox.seq),
                    )?;
                    let queue_position = state_for_retry.group_turn_queues().enqueue_on(
                        Arc::new(state_for_retry.clone()),
                        prepared_group,
                        &runtime,
                    );
                    Ok(Ok(PreparedRetry::Queued(TurnSubmission::Queued {
                        turn_id,
                        thread_id,
                        user_message_id,
                        queue_position,
                    })))
                }
                RetryTurnOutcome::ReadyDm {
                    turn,
                    assistant_message_id,
                    attachment_ids,
                } => {
                    let skill_instructions = turn.agent_id.as_deref().and_then(|agent_id| {
                        resolve_skill_for_agent_post_turn(
                            state_for_retry.workspace_root(),
                            agent_id,
                            turn.skill_id.as_ref(),
                        )
                        .ok()
                        .flatten()
                    });
                    Ok(Ok(PreparedRetry::ReadyDm {
                        turn: Box::new(turn),
                        assistant_message_id,
                        attachment_ids,
                        skill_instructions,
                    }))
                }
            },
        )
        .await??;

    match prepared {
        PreparedRetry::Queued(queued) => Ok(queued),
        PreparedRetry::ReadyDm {
            turn,
            assistant_message_id,
            attachment_ids,
            skill_instructions,
        } => {
            let agent_id_str = turn.agent_id.clone().ok_or_else(agent_id_required)?;
            let agent_id = AgentId::parse(&agent_id_str).ok_or_else(agent_id_required)?;
            let trace = TurnTrace::with_turn_id(turn.id.clone());
            trace.log_start(
                TurnKind::Agent,
                Some(turn.thread_id.as_str()),
                turn.user_body.len(),
            );
            let thread_guard = match acquire_dm_turn_guard(
                state,
                Some(turn.thread_id.as_str()),
                agent_id.as_str(),
                &trace,
            ) {
                Ok(guard) => guard,
                Err(_) => {
                    let fail_id = turn.id.clone();
                    let code = turn
                        .error_code
                        .unwrap_or_else(|| USER_MESSAGE_TURN_STATUS_UPSTREAM_FAILED.into());
                    let _ = state
                        .call_store(move |store| store.fail_turn(&fail_id, &code, true))
                        .await;
                    return Err(TurnSubmissionError::InProgress);
                }
            };
            let Some(turn_slot) = state.try_acquire_turn_permit() else {
                let fail_id = turn.id.clone();
                let code = turn
                    .error_code
                    .unwrap_or_else(|| USER_MESSAGE_TURN_STATUS_UPSTREAM_FAILED.into());
                let _ = state
                    .call_store(move |store| store.fail_turn(&fail_id, &code, true))
                    .await;
                return Err(TurnSubmissionError::RuntimeBusy);
            };
            let turn_body = PostTurnBody {
                agent_id: Some(agent_id_str.clone()),
                message: turn.user_body.clone(),
                thread_id: Some(turn.thread_id.clone()),
                skill_id: turn.skill_id.clone(),
                attachment_ids,
            };
            compact_thread_for_turn(
                state,
                &turn.thread_id,
                &turn_body,
                skill_instructions.as_deref(),
                Some(agent_id.as_str()),
                None,
            )
            .await;

            let existing_row = EarlyDmUserRow {
                turn_id: turn.id.clone(),
                thread_id: turn.thread_id.clone(),
                user_message_id: turn.user_message_id.clone(),
                assistant_message_id,
            };
            let turn_join = {
                let _dm_turn_slot = state.lock_dm_turn(agent_id.as_str()).await;
                let activity = state.agent_activity().begin_turn(Some(agent_id.as_str()));
                let in_flight = state.lifecycle().begin_in_flight_work();
                let task_id = in_flight.task_id();
                let join = tokio::spawn(run_dm_turn_task(DmTurnTask {
                    state: state.clone(),
                    agent_id,
                    body: turn_body,
                    user_text: turn.user_body.trim().to_string(),
                    skill_instructions,
                    idempotency_key: None,
                    request_hash: None,
                    existing_user_row: Some(existing_row),
                    trace: trace.clone_for_detached_task(),
                    thread_guard,
                    _turn_slot: turn_slot,
                    _activity: activity,
                    _in_flight: in_flight,
                }));
                state
                    .lifecycle()
                    .register_abort_handle_for_task(task_id, join.abort_handle());
                join
            };
            let DmTurnTaskOutput {
                outcome,
                user_message_id,
            } = match turn_join.await {
                Ok(Ok(output)) => output,
                Ok(Err(err)) => return Err(err.into()),
                Err(join_err) => {
                    return Err(StoreError::Internal {
                        detail: format!("dm retry task failed: {join_err}"),
                    }
                    .into());
                }
            };
            Ok(TurnSubmission::Executed(TurnIngressSuccess {
                outcome,
                persisted_thread_id: Some(turn.thread_id),
                user_message_id,
            }))
        }
    }
}

fn turn_submission_response(
    result: Result<TurnSubmission, TurnSubmissionError>,
) -> axum::response::Response {
    match result {
        Ok(TurnSubmission::Queued {
            turn_id,
            thread_id,
            user_message_id,
            queue_position,
        }) => (
            StatusCode::ACCEPTED,
            Json(PostTurnSuccessBody {
                outcome: PostTurnResponse::Accepted {
                    turn_id,
                    thread_id,
                    queue_position,
                },
                user_message_id: Some(user_message_id),
            }),
        )
            .into_response(),
        Ok(TurnSubmission::Executed(success)) => turn_ingress_http_response(success),
        Err(TurnSubmissionError::Store(error)) => store_persist_error_response(error),
        Err(TurnSubmissionError::InProgress) => turn_in_progress_response(),
        Err(TurnSubmissionError::IdempotencyConflict) => api_error(
            StatusCode::CONFLICT,
            "idempotency_conflict",
            "Idempotency-Key was already used with a different request payload",
        ),
        Err(TurnSubmissionError::NotRetryable) => api_error(
            StatusCode::CONFLICT,
            "turn_not_retryable",
            "turn is not in an interrupted or failed state",
        ),
        Err(TurnSubmissionError::TooManyAttachments) => crate::attachments::too_many_attachments(),
        Err(TurnSubmissionError::QueueFull) => api_error(
            StatusCode::TOO_MANY_REQUESTS,
            "turn_queue_full",
            "too many turns are already waiting on this thread; retry later",
        ),
        Err(TurnSubmissionError::RuntimeBusy) => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "runtime_busy",
            "every turn slot is in use; retry later",
        ),
        Err(TurnSubmissionError::ShuttingDown) => {
            let mut response = api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "shutting_down",
                "runtime is shutting down; retry later",
            );
            response.headers_mut().insert(
                axum::http::header::RETRY_AFTER,
                axum::http::HeaderValue::from_static("1"),
            );
            response
        }
        Err(TurnSubmissionError::AttachmentsTooLarge) => {
            crate::attachments::attachments_too_large()
        }
    }
}

/// Read-only gate before any turn work (and before the `turn_in_progress` check): too many ids,
/// Too many bytes together, or ids that are unknown / already claimed / repeated, are a 400 and
/// Nothing is persisted; without a store it is the 503 every attachment route answers. The
/// Conditional `UPDATE` inside the user-row transaction stays the real guard against races.
fn validate_attachment_ids(
    store: Option<&SqliteStore>,
    body: &PostTurnBody,
) -> Result<(), TurnSubmissionError> {
    if body.attachment_ids.is_empty() {
        return Ok(());
    }
    if body.attachment_ids.len() > crate::attachments::MAX_ATTACHMENTS_PER_TURN {
        return Err(TurnSubmissionError::TooManyAttachments);
    }
    let Some(store) = store else {
        return Err(StoreError::Unavailable.into());
    };
    match store.validate_attachable(&body.attachment_ids) {
        Ok(total) if total > crate::attachments::MAX_ATTACHMENT_BYTES_PER_TURN => {
            Err(TurnSubmissionError::AttachmentsTooLarge)
        }
        Ok(_) => Ok(()),
        Err(err) => Err(err.into()),
    }
}

fn validate_agent_turn_store_preconditions(
    store: &crate::store::SqliteStore,
    body: &PostTurnBody,
) -> Result<(), StoreError> {
    let agent_id = body
        .agent_id
        .as_deref()
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(agent_id_required)?;
    store.get_agent(agent_id)?;
    if let Some(thread_id) = body.thread_id.as_deref() {
        store.validate_thread_for_agent(agent_id, thread_id)?;
        let thread = store.get_thread(thread_id)?;
        if thread.kind == crate::store::ThreadKind::Group {
            return Err(StoreError::BadRequest {
                detail: "group thread turns run through the thread queue".into(),
            });
        }
        if thread.kind == crate::store::ThreadKind::Agent {
            let canonical = store.agent_dm_thread(agent_id)?;
            let matches = canonical.as_ref().is_some_and(|dm| dm.id == thread_id);
            if !matches {
                return Err(StoreError::NotFound {
                    entity: format!("thread:{thread_id}"),
                });
            }
        }
    }
    Ok(())
}

fn store_persist_error_response(err: StoreError) -> axum::response::Response {
    crate::api_http_errors::store_error_response(err)
}

fn cancel_stale_vault_requests_on_thread(
    state: &RuntimeApiState,
    store: &SqliteStore,
    thread_id: &str,
) {
    if let Ok(Some(outbox)) = store.cancel_pending_vault_requests_for_thread(thread_id) {
        state.event_bus().publish_with_seq(outbox.seq, outbox.event);
        state.routine_runtime().notify_wake();
        state.dream_runtime().notify_wake();
    }
}

pub(crate) fn is_system_continuation_turn_message(user_text: &str) -> bool {
    let trimmed = user_text.trim();
    let after_mention = if let Some(rest) = trimmed.strip_prefix('@') {
        rest.split_once(char::is_whitespace)
            .map(|(_, r)| r.trim_start())
            .unwrap_or("")
    } else {
        trimmed
    };
    after_mention.starts_with("[Permissions:") || after_mention.starts_with("[Vault:")
}

/// Strip legacy synthetic `"Paused awaiting your approval ... in Permissions."` lines so older
/// persisted rows never pollute the UI transcript or poison few-shot LLM history.
pub(crate) fn strip_legacy_approval_pause_prefix(text: &str) -> &str {
    let mut cur = text.trim();
    loop {
        if cur == "Paused awaiting your approval in Permissions." {
            return "";
        }
        if let Some(rest) = cur.strip_prefix("Paused awaiting your approval for ") {
            let first_line_end = rest.find('\n').unwrap_or(rest.len());
            let first_line = rest[..first_line_end].trim_end_matches('\r');
            if first_line.ends_with(" in Permissions.") {
                cur = rest[first_line_end..].trim_start();
                continue;
            }
        }
        break;
    }
    cur
}

fn supersede_stale_approvals_on_user_turn(
    state: &RuntimeApiState,
    store: &SqliteStore,
    thread_id: &str,
    _user_text: &str,
) {
    let now_ms = crate::clock::unix_millis(state.clock().now());
    if let Ok(events) = store.supersede_pending_approvals_for_thread(thread_id, now_ms) {
        let had_any = !events.is_empty();
        for outbox in events {
            state.event_bus().publish_with_seq(outbox.seq, outbox.event);
        }
        if had_any {
            state.routine_runtime().notify_wake();
            state.dream_runtime().notify_wake();
        }
    }
}

/// Inputs that decide which turn-ingress system hints apply to one LLM call.
struct TurnHintFlags<'a> {
    offer_send_dm_to_user_tool: bool,
    offer_send_to_agent_tool: bool,
    offer_stay_silent_tool: bool,
    offer_shell_exec_tool: bool,
    offer_routine_tools: bool,
    offer_vault_tools: bool,
    offer_working_plan_tool: bool,
    offer_thread_history_tool: bool,
    offer_tool_archive_tool: bool,
    vault_inventory: Option<String>,
    routine_execution_hint: Option<&'a str>,
    /// Workspace skills discovered for the acting agent (when not already active in `messages[0]`).
    available_skills: Option<String>,
    /// PMs the acting agent already sent during this user turn (rendered after the tool hint).
    sent_peer_messages: Option<String>,
    is_group_canal_turn: bool,
    group_addressing_hint: Option<GroupAddressingHint>,
    thread_members: Option<&'a [GroupThreadMember]>,
    acting_agent_id: &'a str,
    acting_display_name: &'a str,
    /// Whether this user turn preempted an in-flight group turn.
    user_preempted_prior_turn: bool,
    /// Opening wakes: members who already posted since the user's message (last trailing hint).
    already_posted: Option<String>,
    /// Wall clock for the current-date hint (first trailing hint).
    now: std::time::SystemTime,
}

/// Turn hints in their single fixed order (see [`compile_turn`] for the full system layout).
fn turn_system_hints(flags: TurnHintFlags<'_>) -> TurnSystemHints {
    let mut trailing = vec![crate::clock::current_date_system_content(flags.now)];
    if flags.offer_send_dm_to_user_tool {
        trailing.push(SEND_DM_TO_USER_TOOL_SYSTEM_HINT.to_string());
    }
    if flags.offer_send_to_agent_tool {
        trailing.push(SEND_TO_AGENT_TOOL_SYSTEM_HINT.to_string());
    }
    if flags.offer_stay_silent_tool {
        trailing.push(STAY_SILENT_TOOL_SYSTEM_HINT.to_string());
    }
    if flags.offer_shell_exec_tool {
        trailing.push(SHELL_EXEC_TOOL_SYSTEM_HINT.to_string());
        trailing.push(crate::terminal::TERMINAL_TOOL_SYSTEM_HINT.to_string());
        trailing.push(crate::workspace_tools::WORKSPACE_TOOLS_SYSTEM_HINT.to_string());
    }
    if flags.offer_routine_tools {
        trailing.push(crate::routines::ROUTINE_TOOLS_SYSTEM_HINT.to_string());
    }
    if flags.offer_vault_tools {
        trailing.push(crate::vault::REQUEST_SECRET_TOOL_SYSTEM_HINT.to_string());
    }
    if flags.offer_working_plan_tool {
        trailing.push(crate::working_plan::WORKING_PLAN_SYSTEM_HINT.to_string());
    }
    if flags.offer_thread_history_tool {
        trailing.push(crate::thread_history_tool::THREAD_HISTORY_TOOL_SYSTEM_HINT.to_string());
    }
    if flags.offer_tool_archive_tool {
        trailing.push(crate::tool_archive_tool::TOOL_ARCHIVE_TOOL_SYSTEM_HINT.to_string());
    }
    if let Some(vault_inventory) = flags.vault_inventory {
        trailing.push(vault_inventory);
    }
    if let Some(routine_hint) = flags.routine_execution_hint {
        trailing.push(routine_hint.to_string());
    }
    if let Some(skills_hint) = flags.available_skills {
        trailing.push(skills_hint);
    }
    trailing.push(if flags.is_group_canal_turn {
        GROUP_ROOM_CANAL_SOFT_SYSTEM_HINT.to_string()
    } else {
        AGENT_PRIVATE_DM_SOFT_SYSTEM_HINT.to_string()
    });
    if let Some(members) = flags.thread_members {
        if let Some(roster) = format_group_members_roster(members, flags.acting_agent_id) {
            trailing.push(roster);
        }
        if !flags.acting_display_name.trim().is_empty() {
            trailing.push(group_canal_speaking_member_identity_hint(
                flags.acting_display_name,
            ));
        }
        trailing.extend(group_circle_lead_hint(members, flags.acting_agent_id));
    }

    let mut wake_tail = Vec::new();
    if let Some(sent) = flags.sent_peer_messages {
        wake_tail.push(sent);
    }
    if flags.user_preempted_prior_turn {
        wake_tail.push(GROUP_USER_PRIORITY_INTERRUPTION_SYSTEM_HINT.to_string());
    }
    wake_tail.extend(flags.already_posted);

    TurnSystemHints {
        addressing: flags
            .group_addressing_hint
            .map(|hint| group_addressing_system_content(hint).to_string()),
        trailing,
        wake_tail,
    }
}

#[derive(Debug, Clone)]
pub(crate) enum RoutineTurnOutcome {
    Completed {
        turn_id: Option<String>,
        summary: Option<String>,
    },
    Silent {
        turn_id: Option<String>,
        summary: Option<String>,
    },
    Failed {
        turn_id: Option<String>,
        error: String,
    },
}

/// Execute one scheduled or on-demand routine turn on its target agent (1:1 DM).
pub(crate) async fn execute_routine_turn(
    state: &RuntimeApiState,
    routine: &crate::routines::RoutineRow,
) -> RoutineTurnOutcome {
    if configured_server_byok(state).is_none() {
        return RoutineTurnOutcome::Failed {
            turn_id: None,
            error: USER_MESSAGE_TURN_STATUS_MISSING_BYOK.to_string(),
        };
    }
    match routine.target_kind {
        crate::routines::RoutineTargetKind::Agent => {
            execute_agent_routine_turn(state, routine).await
        }
    }
}

async fn execute_agent_routine_turn(
    state: &RuntimeApiState,
    routine: &crate::routines::RoutineRow,
) -> RoutineTurnOutcome {
    let Some(agent_id) = AgentId::parse(&routine.target_id) else {
        return RoutineTurnOutcome::Failed {
            turn_id: None,
            error: USER_MESSAGE_TURN_STATUS_AGENT_NOT_FOUND.to_string(),
        };
    };
    let skill_instructions = match resolve_skill_for_agent_post_turn(
        state.workspace_root(),
        agent_id.as_str(),
        routine.skill_id.as_ref(),
    ) {
        Ok(instructions) => instructions,
        Err(SkillResolveError::NotFound) => {
            return RoutineTurnOutcome::Failed {
                turn_id: None,
                error: USER_MESSAGE_TURN_STATUS_SKILL_NOT_FOUND.to_string(),
            };
        }
    };
    let resolve_agent = agent_id.clone();
    let dm_thread = match state
        .call_store(move |store| {
            store.get_agent(resolve_agent.as_str())?;
            store.find_or_create_agent_owned_thread(resolve_agent.as_str())
        })
        .await
    {
        Ok(dm) => dm,
        Err(err) => {
            return RoutineTurnOutcome::Failed {
                turn_id: None,
                error: err.to_string(),
            };
        }
    };
    let thread_id = dm_thread.id;

    let Some(_turn_slot) = state.acquire_turn_permit().await else {
        return RoutineTurnOutcome::Failed {
            turn_id: None,
            error: "runtime_busy".to_string(),
        };
    };
    let _dm_turn_slot = state.lock_dm_turn(agent_id.as_str()).await;
    let _thread_guard = state.try_lock_dm_thread(Some(&thread_id), agent_id.as_str());
    let _activity = state.agent_activity().begin_turn(Some(agent_id.as_str()));

    let routine_user_text = format!("[Routine · {}] {}", routine.title, routine.prompt.trim());
    let body = PostTurnBody {
        agent_id: Some(agent_id.as_str().to_string()),
        message: routine_user_text.clone(),
        thread_id: Some(thread_id.clone()),
        skill_id: routine.skill_id.clone(),
        attachment_ids: Vec::new(),
    };

    compact_thread_for_turn(
        state,
        &thread_id,
        &body,
        skill_instructions.as_deref(),
        Some(agent_id.as_str()),
        None,
    )
    .await;

    let trace = TurnTrace::new();
    let turn_id = trace.id().to_string();
    trace.log_start(
        TurnKind::Agent,
        Some(thread_id.as_str()),
        routine_user_text.len(),
    );
    let mut routine_ctx = RoutineTurnContext {
        routine_id: routine.id.clone(),
        routine_title: routine.title.clone(),
        routine_hint: format!(
            "This turn is triggered by scheduled routine \"{}\" ({}). \
             Execute the routine instructions. If nothing needs to be reported to the user right now, \
             call `stay_silent` (with an optional `reason` for the routine run log) so the conversation transcript stays clean.",
            routine.title,
            routine.schedule_label()
        ),
        stay_silent_reason: None,
        approval_paused: false,
    };

    let wire_assistant_id = SqliteStore::allocate_message_id();
    let outcome = execute_turn_llm(
        state,
        &agent_id,
        &body,
        skill_instructions.clone(),
        None,
        None,
        None,
        Some(wire_assistant_id),
        ExecuteTurnLlmTrace {
            trace: &trace,
            phase: LlmWakePhase::AgentDm,
            group_wake: false,
            continuation_wake: false,
            peer_orch: None,
            routine_context: Some(&mut routine_ctx),
            dm_preempt_watch: None,
        },
    )
    .await;

    match outcome {
        Ok(OneTurnOutcome::Completed {
            assistant_message_id,
            assistant_text,
            ..
        }) => {
            if group_canal_assistant_reply_is_silent(&assistant_text) {
                trace.log_end_agent(HttpTurnOutcome::Completed, "completed_silent", 0, "");
                let summary = routine_ctx
                    .stay_silent_reason
                    .unwrap_or_else(|| "Stayed silent (nothing to report).".to_string());
                RoutineTurnOutcome::Silent {
                    turn_id: Some(turn_id),
                    summary: Some(summary),
                }
            } else {
                let persist_agent = agent_id.clone();
                let persist_thread = thread_id.clone();
                let persist_assistant_id = assistant_message_id.clone();
                let persist_assistant = assistant_text.clone();
                if let Err(err) = state
                    .call_store(move |store| {
                        store.append_assistant_turn_message_for_agent(
                            persist_agent.as_str(),
                            &persist_thread,
                            &persist_assistant_id,
                            &persist_assistant,
                        )?;
                        Ok(())
                    })
                    .await
                {
                    trace.log_end_agent(HttpTurnOutcome::Persist, "persist", 0, "");
                    return RoutineTurnOutcome::Failed {
                        turn_id: Some(turn_id),
                        error: err.to_string(),
                    };
                }
                enqueue_dreams_after_turn(state, Some(agent_id.as_str())).await;
                trace.log_end_agent(HttpTurnOutcome::Completed, "completed", 1, "");
                publish_turn_completed_with_outbox(
                    state,
                    &thread_id,
                    &turn_id,
                    HttpTurnOutcome::Completed,
                )
                .await;
                spawn_post_turn_compaction(
                    state,
                    PostTurnCompactionJob {
                        thread_id,
                        body,
                        skill_instructions,
                        agent_id_for_llm: Some(agent_id.as_str().to_string()),
                        current_user_message_id: None,
                        skip_if_awaits_resume: true,
                    },
                );
                RoutineTurnOutcome::Completed {
                    turn_id: Some(turn_id),
                    summary: Some(if routine_ctx.approval_paused {
                        "Paused awaiting human approval in Permissions.".to_string()
                    } else {
                        assistant_text
                    }),
                }
            }
        }
        Ok(other) => {
            let code = turn_status_for_outcome(&other).to_string();
            RoutineTurnOutcome::Failed {
                turn_id: Some(turn_id),
                error: code,
            }
        }
        Err(err) => RoutineTurnOutcome::Failed {
            turn_id: Some(turn_id),
            error: err.to_string(),
        },
    }
}

#[cfg(test)]
mod turn_outcome_http_unit_tests {
    use super::*;
    use axum::http::StatusCode;
    use http_body_util::BodyExt;

    async fn error_body(response: axum::response::Response) -> (StatusCode, serde_json::Value) {
        let status = response.status();
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        let wire = serde_json::from_slice(&bytes).expect("json");
        (status, wire)
    }

    #[tokio::test]
    async fn refused_agent_not_found_maps_to_404_json() {
        let response = turn_ingress_error_response(&OneTurnOutcome::RefusedAgentNotFound);
        let (status, wire) = error_body(response).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(
            wire.get("error").and_then(|v| v.as_str()),
            Some("agent_not_found")
        );
    }

    #[test]
    fn upstream_error_code_maps_typed_kinds() {
        use crate::openai_compat::UpstreamFailureKind;
        assert_eq!(
            upstream_error_code(UpstreamFailureKind::Unauthorized),
            USER_MESSAGE_TURN_STATUS_UPSTREAM_UNAUTHORIZED
        );
        assert_eq!(
            upstream_error_code(UpstreamFailureKind::RateLimited),
            USER_MESSAGE_TURN_STATUS_UPSTREAM_RATE_LIMITED
        );
        assert_eq!(
            upstream_error_code(UpstreamFailureKind::Unreachable),
            USER_MESSAGE_TURN_STATUS_UPSTREAM_UNREACHABLE
        );
        assert_eq!(
            upstream_error_code(UpstreamFailureKind::Other),
            USER_MESSAGE_TURN_STATUS_UPSTREAM_FAILED
        );
    }

    #[test]
    fn turn_status_matches_http_error_codes() {
        use crate::openai_compat::UpstreamFailureKind;
        assert_eq!(
            turn_status_for_outcome(&OneTurnOutcome::FailedUpstream {
                kind: UpstreamFailureKind::Unauthorized,
                detail: String::new(),
            }),
            USER_MESSAGE_TURN_STATUS_UPSTREAM_UNAUTHORIZED
        );
        assert_eq!(
            turn_status_for_outcome(&OneTurnOutcome::RefusedAgentNotFound),
            USER_MESSAGE_TURN_STATUS_AGENT_NOT_FOUND
        );
    }

    fn group_thread_store() -> (SqliteStore, String, String) {
        let dir = std::env::temp_dir().join(format!(
            "krewos-turns-group-outcome-{}-{}",
            std::process::id(),
            crate::attachments::new_attachment_id().expect("id")
        ));
        std::fs::create_dir_all(&dir).expect("dir");
        let store = SqliteStore::open(dir.join("store.sqlite")).expect("open");
        store.migrate().expect("migrate");
        let ada = store.create_agent("Ada").expect("agent");
        let bob = store.create_agent("Bob").expect("agent");
        let (group, _) = store
            .create_group_thread(&[ada.id.clone(), bob.id])
            .expect("group");
        (store, group.id, ada.id)
    }

    #[test]
    fn group_outcome_keeps_last_outcome_when_turn_posted_nothing() {
        let (store, thread_id, _) = group_thread_store();
        let outcome =
            group_turn_http_outcome(OneTurnOutcome::RefusedMissingByok, &thread_id, &store, 0);
        assert!(matches!(outcome, OneTurnOutcome::RefusedMissingByok));
    }

    #[test]
    fn group_outcome_completes_on_latest_assistant_when_turn_posted() {
        let (store, thread_id, ada) = group_thread_store();
        store
            .append_group_assistant_message(&thread_id, &ada, "before")
            .expect("assistant");
        let latest = store
            .append_group_assistant_message(&thread_id, &ada, "this turn")
            .expect("assistant");
        let outcome =
            group_turn_http_outcome(OneTurnOutcome::RefusedMissingByok, &thread_id, &store, 1);
        match outcome {
            OneTurnOutcome::Completed {
                assistant_message_id,
                ..
            } => assert_eq!(assistant_message_id, latest.id),
            other => panic!("expected completed, got {other:?}"),
        }
    }

    #[test]
    fn group_outcome_keeps_last_outcome_when_thread_cannot_be_read() {
        let (store, _, _) = group_thread_store();
        let outcome =
            group_turn_http_outcome(OneTurnOutcome::RefusedMissingByok, "thr_missing", &store, 0);
        assert!(matches!(outcome, OneTurnOutcome::RefusedMissingByok));
    }
}
