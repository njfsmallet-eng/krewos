//! Crew routines: scheduled & on-demand autonomous agent and circle executions.
//!
//! Includes:
//! - Pure schedule parser and UTC next-tick calculator (`interval`, `daily`, `weekly`, `cron`, `once`)
//! - Anti-burst misfire coalescing and auto-parking after 5 consecutive failures
//! - Native agent gateway tools (`routine_list`, `routine_create`, `routine_update`, `routine_delete`, `routine_run`)
//! - HTTP API (`/api/routines*`) and SSR console model builder (`/ui/routines`)

pub use http::{
    GetRoutinesQuery, PatchRoutineBody, PostRoutineBody, delete_routine, get_routines,
    load_routines_console_model, patch_routine, post_routine, post_routine_run,
    post_routine_toggle,
};
pub use schedule::{
    CronSpec, RoutineScheduleSpec, RoutineValidationError, civil_from_days, days_from_civil,
    format_datetime_local_utc, format_iso_utc_minute, format_utc_timestamp_short,
    weekday_from_days, weekday_short_label,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

mod http;
mod schedule;

/// Maximum Unicode scalar length for a routine title.
pub const MAX_ROUTINE_TITLE_LEN: usize = 96;

/// Maximum Unicode scalar length for a routine prompt.
pub const MAX_ROUTINE_PROMPT_LEN: usize = 8_192;

/// Auto-park threshold: after 5 consecutive failed runs, a routine transitions to `parked`.
pub const MAX_ROUTINE_CONSECUTIVE_FAILURES: u32 = 5;

/// Default run history limit per routine in UI and API responses.
pub const DEFAULT_ROUTINE_RUNS_LIMIT: usize = 20;

/// Built-in agent gateway tool names for routine management.
pub const ROUTINE_LIST_TOOL_NAME: &str = "routine_list";
pub const ROUTINE_CREATE_TOOL_NAME: &str = "routine_create";
pub const ROUTINE_UPDATE_TOOL_NAME: &str = "routine_update";
pub const ROUTINE_DELETE_TOOL_NAME: &str = "routine_delete";
pub const ROUTINE_RUN_TOOL_NAME: &str = "routine_run";

/// All built-in routine gateway tool names.
pub const ROUTINE_TOOL_NAMES: [&str; 5] = [
    ROUTINE_LIST_TOOL_NAME,
    ROUTINE_CREATE_TOOL_NAME,
    ROUTINE_UPDATE_TOOL_NAME,
    ROUTINE_DELETE_TOOL_NAME,
    ROUTINE_RUN_TOOL_NAME,
];

/// Returns `true` when `tool_name` is one of the built-in routine tools.
pub fn is_routine_tool_name(tool_name: &str) -> bool {
    ROUTINE_TOOL_NAMES.contains(&tool_name)
}

/// Target kind of a routine: always an Agent (`agent`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutineTargetKind {
    #[default]
    Agent,
}

impl RoutineTargetKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "agent" | "dm" => Some(Self::Agent),
            _ => None,
        }
    }
}

/// Lifecycle state of a routine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutineStatus {
    Active,
    Paused,
    Parked,
    Completed,
}

impl RoutineStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Parked => "parked",
            Self::Completed => "completed",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "active" | "enabled" => Some(Self::Active),
            "paused" | "disabled" => Some(Self::Paused),
            "parked" => Some(Self::Parked),
            "completed" | "done" => Some(Self::Completed),
            _ => None,
        }
    }
}

/// Schedule kind of a routine (all times evaluated in UTC).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutineScheduleKind {
    Interval,
    Daily,
    Weekly,
    Cron,
    Once,
}

impl RoutineScheduleKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Interval => "interval",
            Self::Daily => "daily",
            Self::Weekly => "weekly",
            Self::Cron => "cron",
            Self::Once => "once",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "interval" | "every" => Some(Self::Interval),
            "daily" | "day" => Some(Self::Daily),
            "weekly" | "week" => Some(Self::Weekly),
            "cron" => Some(Self::Cron),
            "once" | "one_shot" | "oneshot" => Some(Self::Once),
            _ => None,
        }
    }
}

/// What triggered a routine run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutineRunTrigger {
    Schedule,
    Manual,
    Agent,
}

impl RoutineRunTrigger {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Schedule => "schedule",
            Self::Manual => "manual",
            Self::Agent => "agent",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "schedule" => Some(Self::Schedule),
            "manual" => Some(Self::Manual),
            "agent" => Some(Self::Agent),
            _ => None,
        }
    }
}

/// Outcome status of a routine run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutineRunStatus {
    Running,
    Completed,
    Silent,
    Failed,
}

impl RoutineRunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Silent => "silent",
            Self::Failed => "failed",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "running" => Some(Self::Running),
            "completed" => Some(Self::Completed),
            "silent" => Some(Self::Silent),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

/// Persisted row in `crew_routines`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutineRow {
    pub id: String,
    pub title: String,
    pub target_kind: RoutineTargetKind,
    pub target_id: String,
    pub schedule_kind: RoutineScheduleKind,
    pub schedule_expr: String,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_id: Option<String>,
    pub status: RoutineStatus,
    pub running: bool,
    pub next_run_at_ms: Option<i64>,
    pub last_run_at_ms: Option<i64>,
    pub last_run_status: Option<RoutineRunStatus>,
    pub last_run_summary: Option<String>,
    pub consecutive_failures: u32,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

impl RoutineRow {
    pub fn schedule_spec(&self) -> Result<RoutineScheduleSpec, RoutineValidationError> {
        RoutineScheduleSpec::parse(self.schedule_kind, &self.schedule_expr)
    }

    pub fn schedule_label(&self) -> String {
        self.schedule_spec()
            .map(|spec| spec.human_label())
            .unwrap_or_else(|_| format!("{} · {}", self.schedule_kind.as_str(), self.schedule_expr))
    }
}

/// Persisted row in `crew_routine_runs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutineRunRow {
    pub id: String,
    pub routine_id: String,
    pub trigger_kind: RoutineRunTrigger,
    pub status: RoutineRunStatus,
    pub started_at_ms: i64,
    pub finished_at_ms: Option<i64>,
    pub turn_id: Option<String>,
    pub summary: Option<String>,
    pub error_code: Option<String>,
}

/// Validated input for creating a routine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateRoutineInput {
    pub title: String,
    pub target_kind: RoutineTargetKind,
    pub target_id: String,
    pub schedule_kind: RoutineScheduleKind,
    pub schedule_expr: String,
    pub prompt: String,
    pub skill_id: Option<String>,
    pub status: RoutineStatus,
}

/// Validated patch for updating an existing routine.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpdateRoutinePatch {
    pub title: Option<String>,
    pub target_kind: Option<RoutineTargetKind>,
    pub target_id: Option<String>,
    pub schedule_kind: Option<RoutineScheduleKind>,
    pub schedule_expr: Option<String>,
    pub prompt: Option<String>,
    pub skill_id: Option<Option<String>>,
    pub status: Option<RoutineStatus>,
}

/// Validate and normalize a routine title.
pub fn validate_routine_title(raw: &str) -> Result<String, RoutineValidationError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(RoutineValidationError::new(
            "routine title must not be empty",
        ));
    }
    if trimmed.chars().count() > MAX_ROUTINE_TITLE_LEN {
        return Err(RoutineValidationError::new(format!(
            "routine title must be at most {MAX_ROUTINE_TITLE_LEN} characters"
        )));
    }
    Ok(trimmed.to_string())
}

/// Validate and normalize a routine prompt.
pub fn validate_routine_prompt(raw: &str) -> Result<String, RoutineValidationError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(RoutineValidationError::new(
            "routine prompt must not be empty",
        ));
    }
    if trimmed.chars().count() > MAX_ROUTINE_PROMPT_LEN {
        return Err(RoutineValidationError::new(format!(
            "routine prompt must be at most {MAX_ROUTINE_PROMPT_LEN} characters"
        )));
    }
    Ok(trimmed.to_string())
}

/// Validate and normalize an optional skill id.
pub fn normalize_optional_skill_id(raw: Option<&str>) -> Option<String> {
    let s = raw?.trim();
    let s = s.strip_prefix('/').unwrap_or(s).trim();
    if s.is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}

/// State transition computed when a routine run finishes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutineFinishState {
    pub status: RoutineStatus,
    pub next_run_at_ms: Option<i64>,
    pub consecutive_failures: u32,
}

/// Pure policy transition when a claimed routine run finishes at `finish_now_ms`:
/// - Coalesces misfires (anti-burst): recurring schedules advance strictly to the next slot `> finish_now_ms`.
/// - Resets `consecutive_failures` to `0` on `Completed` or `Silent`.
/// - Auto-parks (`RoutineStatus::Parked`) after `MAX_ROUTINE_CONSECUTIVE_FAILURES` (`5`) consecutive failures.
/// - Marks `Once` routines `RoutineStatus::Completed` (`next_run_at_ms = None`) after a successful/silent run.
pub fn compute_finish_state(
    routine: &RoutineRow,
    run_status: RoutineRunStatus,
    finish_now_ms: i64,
) -> RoutineFinishState {
    let spec = routine.schedule_spec().ok();
    match run_status {
        RoutineRunStatus::Completed | RoutineRunStatus::Silent => {
            if routine.schedule_kind == RoutineScheduleKind::Once {
                return RoutineFinishState {
                    status: RoutineStatus::Completed,
                    next_run_at_ms: None,
                    consecutive_failures: 0,
                };
            }
            if routine.status == RoutineStatus::Paused {
                return RoutineFinishState {
                    status: RoutineStatus::Paused,
                    next_run_at_ms: None,
                    consecutive_failures: 0,
                };
            }
            let next_run_at_ms = spec.and_then(|s| s.next_recurring_after_ms(finish_now_ms));
            RoutineFinishState {
                status: RoutineStatus::Active,
                next_run_at_ms,
                consecutive_failures: 0,
            }
        }
        RoutineRunStatus::Failed => {
            let failures = routine.consecutive_failures.saturating_add(1);
            if failures >= MAX_ROUTINE_CONSECUTIVE_FAILURES {
                return RoutineFinishState {
                    status: RoutineStatus::Parked,
                    next_run_at_ms: None,
                    consecutive_failures: failures,
                };
            }
            if routine.status == RoutineStatus::Paused {
                return RoutineFinishState {
                    status: RoutineStatus::Paused,
                    next_run_at_ms: None,
                    consecutive_failures: failures,
                };
            }
            let next_run_at_ms = match routine.schedule_kind {
                RoutineScheduleKind::Once => {
                    // Exponential backoff (1m, 2m, 4m, 8m) before auto-park on the 5th failure.
                    let shift = failures.saturating_sub(1).min(4);
                    let backoff_ms = 60_000_i64.saturating_mul(1i64 << shift);
                    Some(finish_now_ms.saturating_add(backoff_ms))
                }
                _ => spec.and_then(|s| s.next_recurring_after_ms(finish_now_ms)),
            };
            RoutineFinishState {
                status: RoutineStatus::Active,
                next_run_at_ms,
                consecutive_failures: failures,
            }
        }
        RoutineRunStatus::Running => RoutineFinishState {
            status: routine.status,
            next_run_at_ms: routine.next_run_at_ms,
            consecutive_failures: routine.consecutive_failures,
        },
    }
}

/// OpenAI function-tool schemas for the 5 built-in routine tools.
pub fn routine_tools_openai_wire() -> Vec<Value> {
    vec![
        json!({
            "type": "function",
            "function": {
                "name": ROUTINE_LIST_TOOL_NAME,
                "description": "List your own scheduled or on-demand routines with their status, schedule, next run time, and last run outcome.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "target_id": {
                            "type": "string",
                            "description": "Optional agent id filter (must match your own agent id if provided)."
                        }
                    },
                    "additionalProperties": false
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": ROUTINE_CREATE_TOOL_NAME,
                "description": "Create a new scheduled or one-shot routine targeting your own agent. All times are evaluated in UTC.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "title": {
                            "type": "string",
                            "description": "Short descriptive title for the routine (max 96 chars)."
                        },
                        "target_kind": {
                            "type": "string",
                            "enum": ["agent"],
                            "description": "Routine target kind ('agent')."
                        },
                        "target_id": {
                            "type": "string",
                            "description": "Target agent id (must match your own agent id if provided; defaults to your own agent id)."
                        },
                        "schedule_kind": {
                            "type": "string",
                            "enum": ["interval", "daily", "weekly", "cron", "once"],
                            "description": "Schedule mode in UTC: 'interval' (minutes), 'daily' ('HH:MM'), 'weekly' ('DOW HH:MM'), 'cron' ('min hour dom mon dow'), or 'once' ('YYYY-MM-DDTHH:MM')."
                        },
                        "schedule_expr": {
                            "type": "string",
                            "description": "Schedule expression in UTC matching schedule_kind (e.g. '30' for 30m interval, '08:00' for daily, '1 09:00' for Monday 09:00 UTC, '0 9 * * 1-5' for weekday cron, or '2026-10-30T14:00' for once)."
                        },
                        "prompt": {
                            "type": "string",
                            "description": "Instruction prompt sent when the routine fires. The agent may call stay_silent if nothing needs to be reported."
                        },
                        "skill_id": {
                            "type": "string",
                            "description": "Optional skill slug to activate on the routine turn."
                        },
                        "status": {
                            "type": "string",
                            "enum": ["active", "paused"],
                            "description": "Initial status ('active' by default)."
                        }
                    },
                    "required": ["title", "schedule_kind", "schedule_expr", "prompt"],
                    "additionalProperties": false
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": ROUTINE_UPDATE_TOOL_NAME,
                "description": "Update an existing routine's title, target agent, schedule, prompt, skill, or status ('active' to resume, 'paused' to pause).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "routine_id": {
                            "type": "string",
                            "description": "ID of the routine to update."
                        },
                        "title": {
                            "type": "string",
                            "description": "Updated routine title."
                        },
                        "target_kind": {
                            "type": "string",
                            "enum": ["agent"]
                        },
                        "target_id": {
                            "type": "string"
                        },
                        "schedule_kind": {
                            "type": "string",
                            "enum": ["interval", "daily", "weekly", "cron", "once"]
                        },
                        "schedule_expr": {
                            "type": "string"
                        },
                        "prompt": {
                            "type": "string"
                        },
                        "skill_id": {
                            "type": "string",
                            "description": "Skill slug to set, or empty string to clear."
                        },
                        "status": {
                            "type": "string",
                            "enum": ["active", "paused"],
                            "description": "Set 'active' to resume (resets failure count and schedules next run) or 'paused' to pause."
                        }
                    },
                    "required": ["routine_id"],
                    "additionalProperties": false
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": ROUTINE_DELETE_TOOL_NAME,
                "description": "Delete a routine and its run history by routine_id.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "routine_id": {
                            "type": "string",
                            "description": "ID of the routine to delete."
                        }
                    },
                    "required": ["routine_id"],
                    "additionalProperties": false
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": ROUTINE_RUN_TOOL_NAME,
                "description": "Trigger an immediate execution of a routine (asynchronously schedules the run now).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "routine_id": {
                            "type": "string",
                            "description": "ID of the routine to trigger now."
                        }
                    },
                    "required": ["routine_id"],
                    "additionalProperties": false
                }
            }
        }),
    ]
}

/// Audit token recorded before a built-in `routine_*` tool executes.
pub const ROUTINE_TOOL_AUDIT_TOKEN: &str = "audit-routine-tool";

/// Soft system hint describing the built-in routine tools available to agents.
pub const ROUTINE_TOOLS_SYSTEM_HINT: &str = "You can manage your own scheduled and on-demand routines using `routine_list`, `routine_create`, \
`routine_update`, `routine_delete`, and `routine_run`. All routine schedules use UTC (`interval` in minutes, \
`daily` as `HH:MM`, `weekly` as `DOW HH:MM`, `cron` as 5-field `min hour dom mon dow`, or `once` as `YYYY-MM-DDTHH:MM`). \
Every agent is strictly scoped to its own routines (`target_id` defaults to and must match your own agent).";

/// Build the async [`crate::gateway::RoutineToolHandler`] bound to `state`.
pub fn build_routine_tool_handler(
    state: crate::api_state::RuntimeApiState,
) -> crate::gateway::RoutineToolHandler {
    build_routine_tool_handler_for_turn(state, false)
}

/// Build the async [`crate::gateway::RoutineToolHandler`] bound to `state`, marking whether the
/// caller is itself executing inside a scheduled/on-demand routine turn (which forbids recursive
/// `routine_run` invocations).
pub fn build_routine_tool_handler_for_turn(
    state: crate::api_state::RuntimeApiState,
    in_routine_turn: bool,
) -> crate::gateway::RoutineToolHandler {
    std::sync::Arc::new(
        move |acting_agent_id: String,
              group_canal_thread_id: Option<String>,
              tool_name: String,
              arguments: Value| {
            let state = state.clone();
            Box::pin(async move {
                execute_routine_tool_call(
                    &state,
                    &acting_agent_id,
                    group_canal_thread_id.as_deref(),
                    &tool_name,
                    &arguments,
                    in_routine_turn,
                )
                .await
            })
        },
    )
}

async fn execute_routine_tool_call(
    state: &crate::api_state::RuntimeApiState,
    acting_agent_id: &str,
    _group_canal_thread_id: Option<&str>,
    tool_name: &str,
    arguments: &Value,
    in_routine_turn: bool,
) -> (bool, Value) {
    let acting_agent_id = acting_agent_id.trim();
    if acting_agent_id.is_empty() {
        return (
            false,
            json!({ "error": "routine_forbidden", "detail": "missing acting agent identity" }),
        );
    }
    let now_ms = crate::clock::unix_millis(state.clock().now());
    match tool_name {
        ROUTINE_LIST_TOOL_NAME => {
            if let Some(raw_kind) = arguments.get("target_kind").and_then(|v| v.as_str())
                && RoutineTargetKind::parse(raw_kind) != Some(RoutineTargetKind::Agent)
            {
                return (
                    false,
                    json!({ "error": "invalid_target_kind", "detail": "target_kind must be 'agent'" }),
                );
            }
            if let Some(requested_id) = arguments
                .get("target_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                && requested_id != acting_agent_id
            {
                return (
                    false,
                    json!({
                        "error": "routine_forbidden",
                        "detail": "agents may only list their own routines"
                    }),
                );
            }
            let owner_id = acting_agent_id.to_string();
            match state.call_store(move |store| store.list_routines()).await {
                Ok(all) => {
                    let routines: Vec<RoutineRow> = all
                        .into_iter()
                        .filter(|r| {
                            r.target_kind == RoutineTargetKind::Agent && r.target_id == owner_id
                        })
                        .collect();
                    (true, json!({ "routines": routines }))
                }
                Err(err) => (
                    false,
                    json!({ "error": "routine_list_failed", "detail": err.to_string() }),
                ),
            }
        }
        ROUTINE_CREATE_TOOL_NAME => {
            let title = arguments
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let prompt = arguments
                .get("prompt")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let target_kind = match arguments.get("target_kind").and_then(|v| v.as_str()) {
                Some(raw) => match RoutineTargetKind::parse(raw) {
                    Some(k) => k,
                    None => {
                        return (
                            false,
                            json!({ "error": "invalid_target_kind", "detail": "target_kind must be 'agent'" }),
                        );
                    }
                },
                None => RoutineTargetKind::Agent,
            };
            if let Some(requested_id) = arguments
                .get("target_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                && requested_id != acting_agent_id
            {
                return (
                    false,
                    json!({
                        "error": "routine_forbidden",
                        "detail": "agents may only create routines targeting themselves"
                    }),
                );
            }
            let target_id = acting_agent_id.to_string();
            let Some(schedule_kind) = arguments
                .get("schedule_kind")
                .and_then(|v| v.as_str())
                .and_then(RoutineScheduleKind::parse)
            else {
                return (
                    false,
                    json!({ "error": "invalid_schedule_kind", "detail": "schedule_kind must be interval, daily, weekly, cron, or once" }),
                );
            };
            let schedule_expr = arguments
                .get("schedule_expr")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let skill_id = arguments
                .get("skill_id")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let status = match arguments.get("status").and_then(|v| v.as_str()) {
                Some("paused") => RoutineStatus::Paused,
                _ => {
                    if arguments
                        .get("enabled")
                        .and_then(|v| v.as_bool())
                        .is_some_and(|b| !b)
                    {
                        RoutineStatus::Paused
                    } else {
                        RoutineStatus::Active
                    }
                }
            };
            let input = CreateRoutineInput {
                title,
                target_kind,
                target_id,
                schedule_kind,
                schedule_expr,
                prompt,
                skill_id,
                status,
            };
            match state
                .call_store(move |store| store.create_routine(&input, now_ms))
                .await
            {
                Ok((routine, outbox)) => {
                    state.event_bus().publish_with_seq(outbox.seq, outbox.event);
                    state.routine_runtime().notify_wake();
                    (true, json!({ "routine": routine }))
                }
                Err(err) => (
                    false,
                    json!({ "error": "routine_create_failed", "detail": err.to_string() }),
                ),
            }
        }
        ROUTINE_UPDATE_TOOL_NAME => {
            let Some(routine_id) = arguments
                .get("routine_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
            else {
                return (
                    false,
                    json!({ "error": "missing_routine_id", "detail": "routine_id is required" }),
                );
            };
            let target_kind = match arguments.get("target_kind").and_then(|v| v.as_str()) {
                Some(raw) => match RoutineTargetKind::parse(raw) {
                    Some(k) => Some(k),
                    None => {
                        return (
                            false,
                            json!({ "error": "invalid_target_kind", "detail": "target_kind must be 'agent'" }),
                        );
                    }
                },
                None => None,
            };
            let schedule_kind = match arguments.get("schedule_kind").and_then(|v| v.as_str()) {
                Some(raw) => match RoutineScheduleKind::parse(raw) {
                    Some(k) => Some(k),
                    None => {
                        return (
                            false,
                            json!({ "error": "invalid_schedule_kind", "detail": "schedule_kind must be interval, daily, weekly, cron, or once" }),
                        );
                    }
                },
                None => None,
            };
            let status = match arguments.get("status").and_then(|v| v.as_str()) {
                Some(raw) => match RoutineStatus::parse(raw) {
                    Some(st) => Some(st),
                    None => {
                        return (
                            false,
                            json!({ "error": "invalid_status", "detail": "status must be active or paused" }),
                        );
                    }
                },
                None => None,
            };
            let skill_id = arguments.get("skill_id").map(|v| {
                v.as_str()
                    .and_then(|s| normalize_optional_skill_id(Some(s)))
            });
            if let Some(requested_id) = arguments
                .get("target_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                && requested_id != acting_agent_id
            {
                return (
                    false,
                    json!({
                        "error": "routine_forbidden",
                        "detail": "agents may not reassign a routine to another agent"
                    }),
                );
            }
            let patch = UpdateRoutinePatch {
                title: arguments
                    .get("title")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                target_kind,
                target_id: None,
                schedule_kind,
                schedule_expr: arguments
                    .get("schedule_expr")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                prompt: arguments
                    .get("prompt")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                skill_id,
                status,
            };
            let owner_id = acting_agent_id.to_string();
            match state
                .call_store(move |store| {
                    let existing = store.get_routine(&routine_id)?;
                    if existing.target_kind != RoutineTargetKind::Agent
                        || existing.target_id != owner_id
                    {
                        return Ok(Err("agents may only update their own routines"));
                    }
                    store.update_routine(&routine_id, &patch, now_ms).map(Ok)
                })
                .await
            {
                Ok(Ok((routine, outbox))) => {
                    state.event_bus().publish_with_seq(outbox.seq, outbox.event);
                    state.routine_runtime().notify_wake();
                    (true, json!({ "routine": routine }))
                }
                Ok(Err(detail)) => (
                    false,
                    json!({ "error": "routine_forbidden", "detail": detail }),
                ),
                Err(err) => (
                    false,
                    json!({ "error": "routine_update_failed", "detail": err.to_string() }),
                ),
            }
        }
        ROUTINE_DELETE_TOOL_NAME => {
            let Some(routine_id) = arguments
                .get("routine_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
            else {
                return (
                    false,
                    json!({ "error": "missing_routine_id", "detail": "routine_id is required" }),
                );
            };
            let deleted_id = routine_id.clone();
            let owner_id = acting_agent_id.to_string();
            match state
                .call_store(move |store| {
                    let existing = store.get_routine(&routine_id)?;
                    if existing.target_kind != RoutineTargetKind::Agent
                        || existing.target_id != owner_id
                    {
                        return Ok(Err("agents may only delete their own routines"));
                    }
                    store.delete_routine(&routine_id).map(Ok)
                })
                .await
            {
                Ok(Ok(outbox)) => {
                    state.event_bus().publish_with_seq(outbox.seq, outbox.event);
                    state.routine_runtime().notify_wake();
                    (true, json!({ "deleted": true, "routine_id": deleted_id }))
                }
                Ok(Err(detail)) => (
                    false,
                    json!({ "error": "routine_forbidden", "detail": detail }),
                ),
                Err(err) => (
                    false,
                    json!({ "error": "routine_delete_failed", "detail": err.to_string() }),
                ),
            }
        }
        ROUTINE_RUN_TOOL_NAME => {
            if in_routine_turn {
                return (
                    false,
                    json!({
                        "error": "routine_recursive_run_forbidden",
                        "detail": "routine_run cannot be invoked from inside a routine turn"
                    }),
                );
            }
            let Some(routine_id) = arguments
                .get("routine_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
            else {
                return (
                    false,
                    json!({ "error": "missing_routine_id", "detail": "routine_id is required" }),
                );
            };
            let check_id = routine_id.clone();
            let owner_id = acting_agent_id.to_string();
            match state
                .call_store(move |store| {
                    let existing = store.get_routine(&check_id)?;
                    Ok(existing.target_kind == RoutineTargetKind::Agent
                        && existing.target_id == owner_id)
                })
                .await
            {
                Ok(true) => {}
                Ok(false) => {
                    return (
                        false,
                        json!({
                            "error": "routine_forbidden",
                            "detail": "agents may only trigger their own routines"
                        }),
                    );
                }
                Err(err) => {
                    return (
                        false,
                        json!({ "error": "routine_run_failed", "detail": err.to_string() }),
                    );
                }
            }
            match crate::routine_worker::trigger_routine_now(
                state,
                routine_id,
                RoutineRunTrigger::Agent,
            )
            .await
            {
                Ok((routine, run)) => (true, json!({ "routine": routine, "run": run })),
                Err(err) => (
                    false,
                    json!({ "error": "routine_run_failed", "detail": err.to_string() }),
                ),
            }
        }
        _ => (
            false,
            json!({ "error": "unknown_routine_tool", "tool_name": tool_name }),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_from_civil_is_exact_inverse_of_civil_from_days() {
        for days in [-365, 0, 1, 10_000, 20_000, 20_755, 21_915] {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(days_from_civil(y, m, d), days, "failed for {y}-{m}-{d}");
        }
    }

    #[test]
    fn civil_and_weekday_from_days_handle_i64_extremes_without_overflow() {
        use crate::routines::schedule::weekday_from_days;
        for extreme in [i64::MIN, i64::MIN + 1, i64::MAX - 1, i64::MAX] {
            let (_y, m, d) = civil_from_days(extreme);
            assert!((1..=12).contains(&m));
            assert!((1..=31).contains(&d));
            let dow = weekday_from_days(extreme);
            assert!(dow < 7);
        }
    }

    #[test]
    fn interval_schedule_parses_minutes_and_shorthands() {
        let s30 = RoutineScheduleSpec::parse(RoutineScheduleKind::Interval, "30m").unwrap();
        assert_eq!(s30.canonical_expr(), "30");
        assert_eq!(s30.human_label(), "Every 30m");
        assert_eq!(
            s30.next_recurring_after_ms(1_000_000),
            Some(1_000_000 + 30 * 60_000)
        );

        let s2h = RoutineScheduleSpec::parse(RoutineScheduleKind::Interval, "2h").unwrap();
        assert_eq!(s2h.canonical_expr(), "120");
        assert_eq!(s2h.human_label(), "Every 2h");

        assert!(RoutineScheduleSpec::parse(RoutineScheduleKind::Interval, "0").is_err());
        assert!(RoutineScheduleSpec::parse(RoutineScheduleKind::Interval, "99999").is_err());
    }

    #[test]
    fn daily_and_weekly_schedules_compute_next_utc_slot() {
        // 2026-10-29T10:15:00Z (Thursday, dow = 4)
        let now_ms = days_from_civil(2026, 10, 29) * 86_400_000 + (10 * 60 + 15) * 60_000;

        let daily_later_today =
            RoutineScheduleSpec::parse(RoutineScheduleKind::Daily, "14:30").unwrap();
        let expected_today = days_from_civil(2026, 10, 29) * 86_400_000 + (14 * 60 + 30) * 60_000;
        assert_eq!(
            daily_later_today.next_recurring_after_ms(now_ms),
            Some(expected_today)
        );

        let daily_tomorrow =
            RoutineScheduleSpec::parse(RoutineScheduleKind::Daily, "08:00").unwrap();
        let expected_tomorrow = days_from_civil(2026, 10, 30) * 86_400_000 + (8 * 60) * 60_000;
        assert_eq!(
            daily_tomorrow.next_recurring_after_ms(now_ms),
            Some(expected_tomorrow)
        );

        // Weekly on Monday (1) at 09:00 UTC -> next Monday is 2026-11-02
        let weekly_mon =
            RoutineScheduleSpec::parse(RoutineScheduleKind::Weekly, "mon 09:00").unwrap();
        assert_eq!(weekly_mon.canonical_expr(), "1 09:00");
        assert_eq!(weekly_mon.human_label(), "Mon · 09:00 UTC");
        let expected_mon = days_from_civil(2026, 11, 2) * 86_400_000 + (9 * 60) * 60_000;
        assert_eq!(
            weekly_mon.next_recurring_after_ms(now_ms),
            Some(expected_mon)
        );
    }

    #[test]
    fn cron_schedule_supports_ranges_steps_lists_and_rejects_invalid_dates() {
        let cron = RoutineScheduleSpec::parse(RoutineScheduleKind::Cron, "*/15 9-17 * * 1-5")
            .expect("weekday business hours cron");
        assert_eq!(cron.human_label(), "Cron · */15 9-17 * * 1-5");

        // Friday 2026-10-30 at 17:45 UTC -> next slot is Monday 2026-11-02 at 09:00 UTC
        let fri_after_hours = days_from_civil(2026, 10, 30) * 86_400_000 + (17 * 60 + 45) * 60_000;
        let mon_open = days_from_civil(2026, 11, 2) * 86_400_000 + (9 * 60) * 60_000;
        assert_eq!(
            cron.next_recurring_after_ms(fri_after_hours),
            Some(mon_open)
        );

        // Impossible Feb 31 is rejected
        assert!(RoutineScheduleSpec::parse(RoutineScheduleKind::Cron, "0 0 31 2 *").is_err());
    }

    #[test]
    fn anti_burst_misfire_coalesces_to_single_future_slot_and_five_failures_park() {
        let base_ms = days_from_civil(2026, 10, 29) * 86_400_000;
        let mut row = RoutineRow {
            id: "routine-1".into(),
            title: "Health Sweep".into(),
            target_kind: RoutineTargetKind::Agent,
            target_id: "helios".into(),
            schedule_kind: RoutineScheduleKind::Interval,
            schedule_expr: "30".into(),
            prompt: "Check services".into(),
            skill_id: None,
            status: RoutineStatus::Active,
            running: true,
            // Missed 10 slots while server was offline
            next_run_at_ms: Some(base_ms),
            last_run_at_ms: None,
            last_run_status: None,
            last_run_summary: None,
            consecutive_failures: 0,
            created_at_ms: base_ms,
            updated_at_ms: base_ms,
        };

        let finish_now = base_ms + 10 * 30 * 60_000 + 5_000;
        let ok_state = compute_finish_state(&row, RoutineRunStatus::Silent, finish_now);
        assert_eq!(ok_state.status, RoutineStatus::Active);
        assert_eq!(ok_state.consecutive_failures, 0);
        assert_eq!(ok_state.next_run_at_ms, Some(finish_now + 30 * 60_000));

        // 4 consecutive failures stay active; the 5th parks the routine.
        for expected_failures in 1..=4 {
            let st = compute_finish_state(&row, RoutineRunStatus::Failed, finish_now);
            assert_eq!(st.status, RoutineStatus::Active);
            assert_eq!(st.consecutive_failures, expected_failures);
            assert!(st.next_run_at_ms.is_some());
            row.consecutive_failures = st.consecutive_failures;
        }
        let parked = compute_finish_state(&row, RoutineRunStatus::Failed, finish_now);
        assert_eq!(parked.status, RoutineStatus::Parked);
        assert_eq!(parked.consecutive_failures, 5);
        assert_eq!(parked.next_run_at_ms, None);
    }

    #[test]
    fn once_schedule_completes_after_single_run() {
        let target_ms = days_from_civil(2026, 10, 30) * 86_400_000 + 14 * 3_600_000;
        let spec =
            RoutineScheduleSpec::parse(RoutineScheduleKind::Once, "2026-10-30T14:00").unwrap();
        assert_eq!(spec.canonical_expr(), "2026-10-30T14:00Z");
        assert_eq!(
            spec.initial_next_run_ms(target_ms - 60_000),
            Some(target_ms)
        );

        let row = RoutineRow {
            id: "routine-once".into(),
            title: "One-off Reminder".into(),
            target_kind: RoutineTargetKind::Agent,
            target_id: "helios".into(),
            schedule_kind: RoutineScheduleKind::Once,
            schedule_expr: spec.canonical_expr(),
            prompt: "Remind me".into(),
            skill_id: None,
            status: RoutineStatus::Active,
            running: true,
            next_run_at_ms: Some(target_ms),
            last_run_at_ms: None,
            last_run_status: None,
            last_run_summary: None,
            consecutive_failures: 0,
            created_at_ms: target_ms - 60_000,
            updated_at_ms: target_ms - 60_000,
        };

        let done = compute_finish_state(&row, RoutineRunStatus::Completed, target_ms + 1_000);
        assert_eq!(done.status, RoutineStatus::Completed);
        assert_eq!(done.next_run_at_ms, None);
    }
}
