//! Persistent per-(thread, agent) working plan & runtime-attested verified facts (`update_plan`).
//!
//! Keeps the active multi-step objective, explicit user constraints/invariants, step statuses,
//! concise working notes, and harness-verified discovery facts (`source_call_id` stamped with true
//! `exit_code` / `ok` from `tool_archives`) durable in SQLite across compactions, approval pauses,
//! and interleaved turns — rendered in the KV-cache-safe dynamic tail of the prompt.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::store::{
    VERIFIED_FACT_VALUE_MAX_CHARS, VerifiedFact, VerifiedFactInput, normalize_verified_fact_key,
};
use crate::store_service::SqliteService;
use crate::vault::VaultRedactor;

/// Built-in tool name for maintaining the agent's structured active working plan & verified facts.
pub const UPDATE_PLAN_TOOL_NAME: &str = "update_plan";

/// Audit token recorded in `tool_audit_log` for `update_plan` calls.
pub const WORKING_PLAN_AUDIT_TOKEN: &str = "audit-working-plan";

/// Runtime system block prefix for the active working plan (placed in the KV-cache-safe dynamic
/// tail after the transcript; clearly marked as system metadata, not a user message).
pub const WORKING_PLAN_SYSTEM_PREFIX: &str = "[KrewOS runtime state — system metadata, NOT a user message]\nActive working plan for this thread (runtime-persisted across turns and compactions — keep accurate with `update_plan` and clear when the objective is finished):\n";

/// Runtime section header for harness-attested discovery facts when rendered standalone or inside a plan.
pub const VERIFIED_FACTS_SECTION_HEADER: &str = "Verified facts (runtime-attested from executed tool archives — authoritative ground truth; do NOT re-run discovery commands to re-verify these values unless a subsequent mutation changed them):\n";

/// Static system hint introducing `update_plan` and verified-fact pinning to the model.
pub const WORKING_PLAN_SYSTEM_HINT: &str = "Working plan & verified state tool (`update_plan`): For multi-step engineering, infrastructure, or debugging tasks, maintain a structured plan with `update_plan` (objective, explicit user constraints/rules, ordered steps `pending`/`in_progress`/`done`/`blocked`/`skipped`, and concise notes). Whenever discovery probes (`shell_exec`, `read_file`, MCP) establish concrete facts (VPC/subnet/AMI IDs, routes, ARNs, versions, ports, serials, hashes, or absence of a resource), record them in `facts` (`key`, `value`, `source_call_id` from the tool result's `call_id` field, optional `step_id`) right inside `update_plan` (`action: \"set\"`, `\"update_step\"`, or `\"record_facts\"`) — you can batch multiple probes or facts into a single `update_plan` call to save steps. The KrewOS harness verifies `source_call_id` against SQLite tool archives and pins those attested facts into subsequent prompts (with a 24h TTL). Checklists whose steps are all `done`/`skipped` auto-clear at the end of the turn while keeping recent verified facts available for follow-up questions; when starting a new plan (`action: \"set\"`) or clearing (`action: \"clear\"`) for an unrelated topic, pass `clear_facts: true` to discard obsolete facts.";

/// Caps that keep the rendered working plan & verified facts crisp and token-bounded.
pub const WORKING_PLAN_OBJECTIVE_MAX_CHARS: usize = 400;
pub const WORKING_PLAN_MAX_CONSTRAINTS: usize = 12;
pub const WORKING_PLAN_CONSTRAINT_MAX_CHARS: usize = 200;
pub const WORKING_PLAN_MAX_STEPS: usize = 24;
pub const WORKING_PLAN_STEP_ID_MAX_CHARS: usize = 32;
pub const WORKING_PLAN_STEP_TITLE_MAX_CHARS: usize = 160;
pub const WORKING_PLAN_STEP_NOTE_MAX_CHARS: usize = 200;
pub const WORKING_PLAN_NOTES_MAX_CHARS: usize = 800;
pub const WORKING_PLAN_RENDER_MAX_CHARS: usize = 3_200;
pub const VERIFIED_FACTS_RENDER_MAX_CHARS: usize = 3_600;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStepStatus {
    Pending,
    InProgress,
    Done,
    Blocked,
    Skipped,
}

impl PlanStepStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Done => "done",
            Self::Blocked => "blocked",
            Self::Skipped => "skipped",
        }
    }

    pub const fn checkbox(self) -> &'static str {
        match self {
            Self::Pending => "[ ]",
            Self::InProgress => "[~]",
            Self::Done => "[x]",
            Self::Blocked => "[!]",
            Self::Skipped => "[-]",
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pending" | "todo" | "not_started" => Some(Self::Pending),
            "in_progress" | "in-progress" | "active" | "running" => Some(Self::InProgress),
            "done" | "completed" | "complete" => Some(Self::Done),
            "blocked" => Some(Self::Blocked),
            "skipped" | "cancelled" | "canceled" => Some(Self::Skipped),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanStep {
    pub id: String,
    pub title: String,
    pub status: PlanStepStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Persisted working plan scoped to `(thread_id, agent_id)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkingPlan {
    pub thread_id: String,
    pub agent_id: String,
    pub objective: String,
    #[serde(default)]
    pub constraints: Vec<String>,
    #[serde(default)]
    pub steps: Vec<PlanStep>,
    #[serde(default)]
    pub notes: String,
    pub updated_at: String,
}

impl WorkingPlan {
    pub fn is_effectively_empty(&self) -> bool {
        self.objective.trim().is_empty()
            && self.constraints.is_empty()
            && self.steps.is_empty()
            && self.notes.trim().is_empty()
    }

    /// `true` when the plan has at least one step and every step is terminal (`done` or `skipped`).
    pub fn is_completed(&self) -> bool {
        !self.steps.is_empty()
            && self
                .steps
                .iter()
                .all(|s| matches!(s.status, PlanStepStatus::Done | PlanStepStatus::Skipped))
    }
}

fn bound_clean_text(raw: &str, max_chars: usize, redactor: &VaultRedactor) -> String {
    let scrubbed = if redactor.is_empty() {
        raw.to_string()
    } else {
        redactor.redact_text(raw)
    };
    let collapsed = scrubbed.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        collapsed
    } else {
        let head: String = collapsed
            .chars()
            .take(max_chars.saturating_sub(1))
            .collect();
        format!("{head}…")
    }
}

fn bound_multiline_notes(raw: &str, max_chars: usize, redactor: &VaultRedactor) -> String {
    let scrubbed = if redactor.is_empty() {
        raw.to_string()
    } else {
        redactor.redact_text(raw)
    };
    let trimmed = scrubbed.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        let head: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{head}…")
    }
}

/// Format the runtime-attested provenance badge for one [`VerifiedFact`].
pub fn format_verified_fact_badge(fact: &VerifiedFact) -> String {
    let seq_part = fact
        .source_seq
        .map(|s| format!(" #{s}"))
        .unwrap_or_default();
    let status_part = match fact.source_exit_code {
        Some(code) => format!("exit={code}"),
        None => format!("ok={}", fact.source_ok),
    };
    format!(
        "[verified: {}{} ({}), {}]",
        fact.source_tool_name, seq_part, fact.source_call_id, status_part
    )
}

fn render_verified_facts_section(
    facts: &[VerifiedFact],
    redactor: &VaultRedactor,
) -> Option<String> {
    if facts.is_empty() {
        return None;
    }
    let mut out = String::from(VERIFIED_FACTS_SECTION_HEADER);
    for fact in facts {
        let key = bound_clean_text(&fact.fact_key, 80, redactor);
        let value = bound_clean_text(&fact.fact_value, VERIFIED_FACT_VALUE_MAX_CHARS, redactor);
        if key.is_empty() || value.is_empty() {
            continue;
        }
        out.push_str("- ");
        if let Some(step_id) = fact.step_id.as_deref() {
            let clean_step = bound_clean_text(step_id, WORKING_PLAN_STEP_ID_MAX_CHARS, redactor);
            if !clean_step.is_empty() {
                out.push('[');
                out.push_str(&clean_step);
                out.push_str("] ");
            }
        }
        out.push_str(&key);
        out.push_str(" = ");
        out.push_str(&serde_json::to_string(&value).unwrap_or_else(|_| format!("\"{value}\"")));
        out.push(' ');
        out.push_str(&format_verified_fact_badge(fact));
        out.push('\n');
    }
    let trimmed = out.trim_end();
    if trimmed == VERIFIED_FACTS_SECTION_HEADER.trim_end() {
        return None;
    }
    if trimmed.chars().count() <= VERIFIED_FACTS_RENDER_MAX_CHARS {
        Some(trimmed.to_string())
    } else {
        let (bounded, _, _) = crate::tool_context_ledger::cap_head_tail_with_metadata(
            trimmed,
            VERIFIED_FACTS_RENDER_MAX_CHARS,
        );
        Some(bounded)
    }
}

/// Render a persisted [`WorkingPlan`] into a compact, Vault-scrubbed runtime system block.
pub fn render_working_plan_for_context(
    plan: &WorkingPlan,
    redactor: &VaultRedactor,
) -> Option<String> {
    render_working_plan_and_facts_for_context(Some(plan), &[], redactor)
}

/// Render both the active [`WorkingPlan`] (if any) and runtime-attested [`VerifiedFact`] rows into
/// a single deterministic `tail_system` block.
pub fn render_working_plan_and_facts_for_context(
    plan: Option<&WorkingPlan>,
    facts: &[VerifiedFact],
    redactor: &VaultRedactor,
) -> Option<String> {
    let non_empty_plan = plan.filter(|p| !p.is_effectively_empty());
    let facts_block = render_verified_facts_section(facts, redactor);
    if non_empty_plan.is_none() && facts_block.is_none() {
        return None;
    }

    let mut out = String::from(WORKING_PLAN_SYSTEM_PREFIX);
    if let Some(plan) = non_empty_plan {
        let mut plan_body = String::new();
        let objective =
            bound_clean_text(&plan.objective, WORKING_PLAN_OBJECTIVE_MAX_CHARS, redactor);
        if !objective.is_empty() {
            plan_body.push_str("Objective: ");
            plan_body.push_str(&objective);
            plan_body.push('\n');
        }
        if !plan.constraints.is_empty() {
            plan_body.push_str("Constraints & invariants:\n");
            for item in plan.constraints.iter().take(WORKING_PLAN_MAX_CONSTRAINTS) {
                let clean = bound_clean_text(item, WORKING_PLAN_CONSTRAINT_MAX_CHARS, redactor);
                if !clean.is_empty() {
                    plan_body.push_str("- ");
                    plan_body.push_str(&clean);
                    plan_body.push('\n');
                }
            }
        }
        let mut has_done_step = false;
        let mut has_remaining_step = false;
        if !plan.steps.is_empty() {
            plan_body.push_str("Steps:\n");
            for step in plan.steps.iter().take(WORKING_PLAN_MAX_STEPS) {
                let id = bound_clean_text(&step.id, WORKING_PLAN_STEP_ID_MAX_CHARS, redactor);
                let title =
                    bound_clean_text(&step.title, WORKING_PLAN_STEP_TITLE_MAX_CHARS, redactor);
                if title.is_empty() {
                    continue;
                }
                match step.status {
                    PlanStepStatus::Done => has_done_step = true,
                    PlanStepStatus::Pending | PlanStepStatus::InProgress => {
                        has_remaining_step = true
                    }
                    PlanStepStatus::Blocked | PlanStepStatus::Skipped => {}
                }
                plan_body.push_str("- ");
                plan_body.push_str(step.status.checkbox());
                if !id.is_empty() {
                    plan_body.push(' ');
                    plan_body.push_str(&id);
                    plan_body.push(':');
                }
                plan_body.push(' ');
                plan_body.push_str(&title);
                if let Some(note) = step.note.as_deref() {
                    let clean_note =
                        bound_clean_text(note, WORKING_PLAN_STEP_NOTE_MAX_CHARS, redactor);
                    if !clean_note.is_empty() {
                        plan_body.push_str(" — ");
                        plan_body.push_str(&clean_note);
                    }
                }
                plan_body.push('\n');
            }
        }
        let notes = bound_multiline_notes(&plan.notes, WORKING_PLAN_NOTES_MAX_CHARS, redactor);
        if !notes.is_empty() {
            plan_body.push_str("Working notes: ");
            plan_body.push_str(&notes);
            plan_body.push('\n');
        }
        if has_done_step && has_remaining_step {
            plan_body.push_str(
                "Phase guardrail: Completed [x] steps are finished — advance directly to the next [~]/[ ] step without re-running completed discovery probes.\n",
            );
        }
        let max_plan_body = WORKING_PLAN_RENDER_MAX_CHARS.saturating_sub(out.len());
        if plan_body.chars().count() <= max_plan_body {
            out.push_str(&plan_body);
        } else {
            let (bounded, _, _) =
                crate::tool_context_ledger::cap_head_tail_with_metadata(&plan_body, max_plan_body);
            out.push_str(&bounded);
            out.push('\n');
        }
    }

    if let Some(facts_section) = facts_block {
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&facts_section);
    }

    Some(out.trim_end().to_string())
}

/// OpenAI-compatible `tools[]` declaration for `update_plan`.
pub fn update_plan_openai_tool_wire() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": UPDATE_PLAN_TOOL_NAME,
            "description": "Create, update, or clear the structured persistent working plan and runtime-verified facts for the current thread (objective, explicit user rules/constraints, step statuses, working notes, and discovery facts anchored to `source_call_id`). Survives compactions, output pruning, and approval pauses.",
            "parameters": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["set", "update_step", "record_facts", "clear"],
                        "description": "`set` replaces the full active plan (and optional `facts`); `update_step` updates one step's status/note (and optional `facts`); `record_facts` records/removes verified facts without changing steps; `clear` removes the active plan when finished."
                    },
                    "objective": {
                        "type": "string",
                        "description": "Concise active goal (required for `set`, optional override for `update_step`)."
                    },
                    "constraints": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Up to 12 explicit user rules, tokens, acceptance criteria, or invariants to preserve verbatim."
                    },
                    "steps": {
                        "type": "array",
                        "description": "Ordered task checklist (up to 24 steps) for `set`.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": { "type": "string", "description": "Short step identifier (e.g. `s1`, `s2`). Defaults to `s1`, `s2`, ..." },
                                "title": { "type": "string", "description": "Concise imperative step title." },
                                "status": {
                                    "type": "string",
                                    "enum": ["pending", "in_progress", "done", "blocked", "skipped"]
                                },
                                "note": { "type": "string", "description": "Optional brief progress or verification note." }
                            },
                            "required": ["title", "status"],
                            "additionalProperties": false
                        }
                    },
                    "step_id": {
                        "type": "string",
                        "description": "Step `id` (or 1-based index string like `\"2\"`) for `action: \"update_step\"`."
                    },
                    "status": {
                        "type": "string",
                        "enum": ["pending", "in_progress", "done", "blocked", "skipped"],
                        "description": "New status for `action: \"update_step\"`."
                    },
                    "note": {
                        "type": "string",
                        "description": "Optional updated step note for `action: \"update_step\"`."
                    },
                    "notes": {
                        "type": "string",
                        "description": "Optional concise working notes (key files, test results, invariants)."
                    },
                    "facts": {
                        "type": "array",
                        "description": "Runtime-verified discovery facts to pin across turns (`set`, `update_step`, or `record_facts`). Each `source_call_id` is verified against SQLite tool archives.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "key": {
                                    "type": "string",
                                    "description": "Dot/underscore identifier, e.g. `vpc.id`, `ami.al2023_arm64`, `iam.role_arn`."
                                },
                                "value": {
                                    "type": "string",
                                    "description": "Concise verified value (up to 320 chars)."
                                },
                                "source_call_id": {
                                    "type": "string",
                                    "description": "Exact `call_id` of the executed tool call that proved this value."
                                },
                                "step_id": {
                                    "type": "string",
                                    "description": "Optional plan step `id` (e.g. `s1`) associated with this fact."
                                }
                            },
                            "required": ["key", "value", "source_call_id"],
                            "additionalProperties": false
                        }
                    },
                    "remove_fact_keys": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional list of `fact_key` identifiers to remove when invalidated."
                    },
                    "clear_facts": {
                        "type": "boolean",
                        "description": "For `action: \"set\"` or `action: \"clear\"`: defaults to `false` so recent verified facts remain pinned for follow-up turns; set `true` when switching to an unrelated topic to purge prior facts."
                    }
                },
                "required": ["action"],
                "additionalProperties": false
            }
        }
    })
}

fn parse_constraints(val: Option<&Value>, redactor: &VaultRedactor) -> Vec<String> {
    let Some(arr) = val.and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(Value::as_str)
        .map(|s| bound_clean_text(s, WORKING_PLAN_CONSTRAINT_MAX_CHARS, redactor))
        .filter(|s| !s.is_empty())
        .take(WORKING_PLAN_MAX_CONSTRAINTS)
        .collect()
}

fn parse_steps(val: Option<&Value>, redactor: &VaultRedactor) -> Result<Vec<PlanStep>, String> {
    let Some(arr) = val.and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut steps = Vec::with_capacity(arr.len().min(WORKING_PLAN_MAX_STEPS));
    for (idx, item) in arr.iter().take(WORKING_PLAN_MAX_STEPS).enumerate() {
        let Some(obj) = item.as_object() else {
            return Err(format!("steps[{idx}] must be an object"));
        };
        let raw_title = obj
            .get("title")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("steps[{idx}].title is required"))?;
        let title = bound_clean_text(raw_title, WORKING_PLAN_STEP_TITLE_MAX_CHARS, redactor);
        if title.is_empty() {
            return Err(format!("steps[{idx}].title cannot be empty"));
        }
        let raw_status = obj
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("pending");
        let status = PlanStepStatus::parse_loose(raw_status).ok_or_else(|| {
            format!(
                "steps[{idx}].status `{raw_status}` is invalid (expected pending|in_progress|done|blocked|skipped)"
            )
        })?;
        let id = obj
            .get("id")
            .and_then(Value::as_str)
            .map(|s| bound_clean_text(s, WORKING_PLAN_STEP_ID_MAX_CHARS, redactor))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("s{}", idx + 1));
        let note = obj
            .get("note")
            .and_then(Value::as_str)
            .map(|s| bound_clean_text(s, WORKING_PLAN_STEP_NOTE_MAX_CHARS, redactor))
            .filter(|s| !s.is_empty());
        steps.push(PlanStep {
            id,
            title,
            status,
            note,
        });
    }
    Ok(steps)
}

fn parse_facts(
    val: Option<&Value>,
    default_step_id: Option<&str>,
    redactor: &VaultRedactor,
) -> Result<Vec<VerifiedFactInput>, String> {
    let Some(arr) = val.and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(arr.len().min(crate::store::MAX_VERIFIED_FACTS_PER_PLAN));
    for (idx, item) in arr
        .iter()
        .take(crate::store::MAX_VERIFIED_FACTS_PER_PLAN)
        .enumerate()
    {
        let Some(obj) = item.as_object() else {
            return Err(format!("facts[{idx}] must be an object"));
        };
        let raw_key = obj
            .get("key")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("facts[{idx}].key is required"))?;
        let fact_key =
            normalize_verified_fact_key(raw_key).map_err(|err| format!("facts[{idx}]: {err}"))?;
        let raw_value = obj
            .get("value")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("facts[{idx}].value is required"))?;
        let fact_value = bound_clean_text(raw_value, VERIFIED_FACT_VALUE_MAX_CHARS, redactor);
        if fact_value.is_empty() {
            return Err(format!("facts[{idx}].value cannot be empty"));
        }
        let source_call_id = obj
            .get("source_call_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("facts[{idx}].source_call_id is required"))?
            .to_string();
        let step_id = obj
            .get("step_id")
            .and_then(Value::as_str)
            .or(default_step_id)
            .map(|s| bound_clean_text(s, WORKING_PLAN_STEP_ID_MAX_CHARS, redactor))
            .filter(|s| !s.is_empty());
        out.push(VerifiedFactInput {
            fact_key,
            fact_value,
            step_id,
            source_call_id,
        });
    }
    Ok(out)
}

fn parse_remove_fact_keys(val: Option<&Value>) -> Vec<String> {
    val.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .take(crate::store::MAX_VERIFIED_FACTS_PER_PLAN)
                .collect()
        })
        .unwrap_or_default()
}

/// Execute `update_plan` against SQLite for `(agent_id, thread_id)`.
pub async fn execute_working_plan_tool(
    sqlite: &SqliteService,
    agent_id: &str,
    thread_id: &str,
    arguments: &Value,
    redactor: &VaultRedactor,
) -> (bool, Value) {
    let Some(action) = arguments
        .get("action")
        .and_then(Value::as_str)
        .map(str::trim)
    else {
        return (
            false,
            json!({ "error": "missing required `action` (set | update_step | record_facts | clear)" }),
        );
    };

    let agent_owned = agent_id.to_string();
    let thread_owned = thread_id.to_string();

    match action {
        "clear" => {
            let clear_facts = arguments
                .get("clear_facts")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let res = sqlite.submit(move |store| {
                let deleted = store.delete_working_plan(&thread_owned, &agent_owned)?;
                let cleared_facts = if clear_facts {
                    store.clear_verified_facts(&thread_owned, &agent_owned)?
                } else {
                    0
                };
                Ok((deleted, cleared_facts))
            });
            match res {
                Ok(fut) => match fut.await {
                    Ok((deleted, cleared_facts)) => (
                        true,
                        json!({
                            "ok": true,
                            "action": "clear",
                            "cleared": deleted,
                            "cleared_facts_count": cleared_facts,
                            "working_plan_updated": true,
                        }),
                    ),
                    Err(err) => (
                        false,
                        json!({ "error": format!("failed to clear plan: {err}") }),
                    ),
                },
                Err(err) => (
                    false,
                    json!({ "error": format!("store unavailable: {err}") }),
                ),
            }
        }
        "record_facts" => {
            let step_default = arguments
                .get("step_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let facts = match parse_facts(arguments.get("facts"), step_default, redactor) {
                Ok(f) => f,
                Err(err) => return (false, json!({ "error": err })),
            };
            let remove_keys = parse_remove_fact_keys(arguments.get("remove_fact_keys"));
            if facts.is_empty() && remove_keys.is_empty() {
                return (
                    false,
                    json!({ "error": "`record_facts` requires at least one entry in `facts` or `remove_fact_keys`" }),
                );
            }
            let res = sqlite.submit(move |store| {
                store.apply_verified_fact_mutations(
                    &thread_owned,
                    &agent_owned,
                    &facts,
                    &remove_keys,
                )
            });
            match res {
                Ok(fut) => match fut.await {
                    Ok(saved_facts) => (
                        true,
                        json!({
                            "ok": true,
                            "action": "record_facts",
                            "working_plan_updated": false,
                            "verified_facts": saved_facts,
                        }),
                    ),
                    Err(crate::store::StoreError::BadRequest { detail }) => {
                        (false, json!({ "error": detail }))
                    }
                    Err(err) => (
                        false,
                        json!({ "error": format!("failed to record verified facts: {err}") }),
                    ),
                },
                Err(err) => (
                    false,
                    json!({ "error": format!("store unavailable: {err}") }),
                ),
            }
        }
        "set" => {
            let raw_objective = arguments
                .get("objective")
                .and_then(Value::as_str)
                .unwrap_or("");
            let objective =
                bound_clean_text(raw_objective, WORKING_PLAN_OBJECTIVE_MAX_CHARS, redactor);
            let constraints = parse_constraints(arguments.get("constraints"), redactor);
            let steps = match parse_steps(arguments.get("steps"), redactor) {
                Ok(steps) => steps,
                Err(err) => return (false, json!({ "error": err })),
            };
            let clear_facts = arguments
                .get("clear_facts")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let facts = match parse_facts(arguments.get("facts"), None, redactor) {
                Ok(f) => f,
                Err(err) => return (false, json!({ "error": err })),
            };
            let remove_keys = parse_remove_fact_keys(arguments.get("remove_fact_keys"));
            let notes = arguments
                .get("notes")
                .and_then(Value::as_str)
                .map(|s| bound_multiline_notes(s, WORKING_PLAN_NOTES_MAX_CHARS, redactor))
                .unwrap_or_default();
            if objective.is_empty() && steps.is_empty() {
                return (
                    false,
                    json!({ "error": "`set` requires a non-empty `objective` or at least one step" }),
                );
            }
            let plan = WorkingPlan {
                thread_id: thread_owned.clone(),
                agent_id: agent_owned.clone(),
                objective,
                constraints,
                steps,
                notes,
                updated_at: String::new(),
            };
            let res = sqlite.submit(move |store| {
                // Validate/apply fact proofs first so an invalid `source_call_id` fails closed
                // without partially mutating the plan or wiping existing facts.
                let saved_facts = if clear_facts {
                    store.replace_verified_facts(
                        &thread_owned,
                        &agent_owned,
                        &facts,
                        &remove_keys,
                    )?
                } else if !facts.is_empty() || !remove_keys.is_empty() {
                    store.apply_verified_fact_mutations(
                        &thread_owned,
                        &agent_owned,
                        &facts,
                        &remove_keys,
                    )?
                } else {
                    store.list_verified_facts(&thread_owned, &agent_owned)?
                };
                let saved_plan = store.upsert_working_plan(&plan)?;
                Ok((saved_plan, saved_facts))
            });
            match res {
                Ok(fut) => match fut.await {
                    Ok((saved, saved_facts)) => (
                        true,
                        json!({
                            "ok": true,
                            "action": "set",
                            "working_plan_updated": true,
                            "plan": saved,
                            "verified_facts": saved_facts,
                        }),
                    ),
                    Err(crate::store::StoreError::BadRequest { detail }) => {
                        (false, json!({ "error": detail }))
                    }
                    Err(err) => (
                        false,
                        json!({ "error": format!("failed to save plan: {err}") }),
                    ),
                },
                Err(err) => (
                    false,
                    json!({ "error": format!("store unavailable: {err}") }),
                ),
            }
        }
        "update_step" => {
            let Some(step_id_raw) = arguments
                .get("step_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return (
                    false,
                    json!({ "error": "`update_step` requires a non-empty `step_id`" }),
                );
            };
            let step_id = step_id_raw.to_string();
            let status_opt = match arguments.get("status").and_then(Value::as_str) {
                Some(raw) => match PlanStepStatus::parse_loose(raw) {
                    Some(st) => Some(st),
                    None => {
                        return (
                            false,
                            json!({ "error": format!("invalid step status `{raw}`") }),
                        );
                    }
                },
                None => None,
            };
            let facts = match parse_facts(arguments.get("facts"), Some(&step_id), redactor) {
                Ok(f) => f,
                Err(err) => return (false, json!({ "error": err })),
            };
            let remove_keys = parse_remove_fact_keys(arguments.get("remove_fact_keys"));
            let step_note_update: Option<String> = arguments
                .get("note")
                .and_then(Value::as_str)
                .map(|raw| bound_clean_text(raw, WORKING_PLAN_STEP_NOTE_MAX_CHARS, redactor))
                .filter(|s| !s.is_empty());
            let notes_override = arguments
                .get("notes")
                .and_then(Value::as_str)
                .map(|s| bound_multiline_notes(s, WORKING_PLAN_NOTES_MAX_CHARS, redactor))
                .filter(|s| !s.is_empty());
            let objective_override = arguments
                .get("objective")
                .and_then(Value::as_str)
                .map(|s| bound_clean_text(s, WORKING_PLAN_OBJECTIVE_MAX_CHARS, redactor))
                .filter(|s| !s.is_empty());

            let res = sqlite.submit(move |store| {
                let Some(mut plan) = store.get_working_plan(&thread_owned, &agent_owned)? else {
                    return Ok(Err(
                        "no active working plan exists for this thread; call `update_plan` with `action: \"set\"` first"
                            .to_string(),
                    ));
                };
                let target_idx = plan
                    .steps
                    .iter()
                    .position(|s| s.id.eq_ignore_ascii_case(&step_id))
                    .or_else(|| {
                        step_id
                            .parse::<usize>()
                            .ok()
                            .and_then(|one_based| one_based.checked_sub(1))
                            .filter(|&idx| idx < plan.steps.len())
                    });
                let Some(idx) = target_idx else {
                    return Ok(Err(format!(
                        "step `{step_id}` not found in active plan ({} step(s))",
                        plan.steps.len()
                    )));
                };
                let canonical_step_id = plan.steps[idx].id.clone();
                let resolved_facts: Vec<VerifiedFactInput> = facts
                    .into_iter()
                    .map(|mut f| {
                        if f.step_id.as_deref() == Some(step_id.as_str()) {
                            f.step_id = Some(canonical_step_id.clone());
                        }
                        f
                    })
                    .collect();
                let saved_facts = if !resolved_facts.is_empty() || !remove_keys.is_empty() {
                    match store.apply_verified_fact_mutations(
                        &thread_owned,
                        &agent_owned,
                        &resolved_facts,
                        &remove_keys,
                    ) {
                        Ok(vf) => vf,
                        Err(crate::store::StoreError::BadRequest { detail }) => {
                            return Ok(Err(detail));
                        }
                        Err(err) => return Err(err),
                    }
                } else {
                    store.list_verified_facts(&thread_owned, &agent_owned)?
                };
                if let Some(status) = status_opt {
                    plan.steps[idx].status = status;
                }
                if let Some(note) = step_note_update {
                    plan.steps[idx].note = Some(note);
                }
                if let Some(notes) = notes_override {
                    plan.notes = notes;
                }
                if let Some(obj) = objective_override {
                    plan.objective = obj;
                }
                let saved = store.upsert_working_plan(&plan)?;
                Ok(Ok((saved, saved_facts)))
            });
            match res {
                Ok(fut) => match fut.await {
                    Ok(Ok((saved, saved_facts))) => (
                        true,
                        json!({
                            "ok": true,
                            "action": "update_step",
                            "working_plan_updated": true,
                            "plan": saved,
                            "verified_facts": saved_facts,
                        }),
                    ),
                    Ok(Err(msg)) => (false, json!({ "error": msg })),
                    Err(err) => (
                        false,
                        json!({ "error": format!("failed to update plan step: {err}") }),
                    ),
                },
                Err(err) => (
                    false,
                    json!({ "error": format!("store unavailable: {err}") }),
                ),
            }
        }
        other => (
            false,
            json!({ "error": format!("unknown `action`: `{other}` (expected set | update_step | record_facts | clear)") }),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::NewToolArchive;
    use crate::vault::ResolvedVaultSecret;

    #[test]
    fn render_working_plan_formats_constraints_steps_verified_facts_and_scrubs_secrets() {
        let secret = "super-secret-api-token-998877";
        let redactor = VaultRedactor::new(&[ResolvedVaultSecret {
            scope: crate::vault::VaultScope::Agent("a1".into()),
            name: "API_TOKEN".into(),
            label: "API token".into(),
            value: secret.into(),
            target_path: None,
        }]);
        let plan = WorkingPlan {
            thread_id: "t1".into(),
            agent_id: "a1".into(),
            objective: format!("Refactor auth using {secret}"),
            constraints: vec!["ANCHOR-SPEC-7391".into(), "Rule 1: Keep tests green".into()],
            steps: vec![
                PlanStep {
                    id: "s1".into(),
                    title: "Audit schema".into(),
                    status: PlanStepStatus::Done,
                    note: Some("v14 ready".into()),
                },
                PlanStep {
                    id: "s2".into(),
                    title: "Implement handler".into(),
                    status: PlanStepStatus::InProgress,
                    note: None,
                },
            ],
            notes: "Touching crates/runtime/src/turns.rs".into(),
            updated_at: "1000.000000000Z".into(),
        };
        let facts = vec![VerifiedFact {
            thread_id: "t1".into(),
            agent_id: "a1".into(),
            fact_key: "ami.al2023".into(),
            fact_value: format!("ami-040607 {secret}"),
            step_id: Some("s1".into()),
            source_call_id: "call_7".into(),
            source_seq: Some(7),
            source_tool_name: "shell_exec".into(),
            source_ok: true,
            source_exit_code: Some(0),
            updated_at: "1000.000000000Z".into(),
        }];
        let rendered = render_working_plan_and_facts_for_context(Some(&plan), &facts, &redactor)
            .expect("rendered");
        assert!(rendered.starts_with(WORKING_PLAN_SYSTEM_PREFIX));
        assert!(rendered.contains("ANCHOR-SPEC-7391"));
        assert!(rendered.contains("[x] s1: Audit schema — v14 ready"));
        assert!(rendered.contains("[~] s2: Implement handler"));
        assert!(rendered.contains("Phase guardrail:"));
        assert!(rendered.contains("Verified facts"));
        assert!(rendered.contains("[s1] ami.al2023 = "));
        assert!(rendered.contains("[verified: shell_exec #7 (call_7), exit=0]"));
        assert!(!rendered.contains(secret));
    }

    #[tokio::test]
    async fn update_step_pins_verified_facts_atomically_and_rejects_fake_call_ids() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let store =
            crate::store::SqliteStore::open(dir.path().join("plan.sqlite")).expect("open store");
        store.migrate().expect("migrate");
        let agent = store.create_agent("Ada").expect("create agent");
        let thread = store.create_thread(&agent.id).expect("create thread");
        store
            .record_tool_archive(&NewToolArchive {
                call_id: "call-aws-1".into(),
                thread_id: thread.id.clone(),
                agent_id: agent.id.clone(),
                turn_id: None,
                audit_seq: Some(4),
                tool_name: "shell_exec".into(),
                cmd_digest: None,
                is_mutating: false,
                ok: true,
                exit_code: Some(0),
                timed_out: false,
                raw_output: "vpc-0998877".into(),
                truncated: false,
            })
            .expect("seed archive");
        let sqlite = SqliteService::start(
            std::sync::Arc::new(std::sync::Mutex::new(store)),
            crate::store_service::QueueCapacity::default(),
        )
        .expect("start sqlite service");
        let redactor = VaultRedactor::new(&[]);

        let (ok, _) = execute_working_plan_tool(
            &sqlite,
            &agent.id,
            &thread.id,
            &json!({
                "action": "set",
                "objective": "Audit VPC",
                "steps": [
                    { "id": "s1", "title": "Check VPC", "status": "in_progress", "note": "Keep this step note" },
                    { "id": "s2", "title": "Provision subnet", "status": "pending" }
                ],
                "notes": "Keep these plan notes"
            }),
            &redactor,
        )
        .await;
        assert!(ok);

        // Fake `source_call_id` fails closed without marking step `s1` done!
        let (ok_fake, err_fake) = execute_working_plan_tool(
            &sqlite,
            &agent.id,
            &thread.id,
            &json!({
                "action": "update_step",
                "step_id": "s1",
                "status": "done",
                "facts": [{ "key": "vpc.id", "value": "vpc-0998877", "source_call_id": "call-invented" }]
            }),
            &redactor,
        )
        .await;
        assert!(!ok_fake);
        assert!(
            err_fake["error"]
                .as_str()
                .unwrap_or("")
                .contains("call-aws-1"),
            "error should list valid recent call_ids: {err_fake}"
        );

        // Real `source_call_id` marks `s1` done AND stamps `verified_facts` in one call.
        let (ok, res) = execute_working_plan_tool(
            &sqlite,
            &agent.id,
            &thread.id,
            &json!({
                "action": "update_step",
                "step_id": "1",
                "status": "done",
                "note": "",
                "notes": "   ",
                "facts": [{ "key": "vpc.id", "value": "vpc-0998877", "source_call_id": "call-aws-1" }]
            }),
            &redactor,
        )
        .await;
        assert!(ok, "update_step failed: {res}");
        assert_eq!(res["plan"]["notes"], "Keep these plan notes");
        assert_eq!(res["plan"]["steps"][0]["status"], "done");
        assert_eq!(res["plan"]["steps"][0]["note"], "Keep this step note");
        assert_eq!(res["verified_facts"][0]["fact_key"], "vpc.id");
        assert_eq!(res["verified_facts"][0]["step_id"], "s1");
        assert_eq!(res["verified_facts"][0]["source_seq"], 4);
        assert_eq!(res["verified_facts"][0]["source_exit_code"], 0);

        // `"latest"` alias resolves to the most recent archive (`call-aws-1`), and `action: "clear"`
        // preserves verified facts by default unless `clear_facts: true` is explicitly passed.
        let (ok_latest, res_latest) = execute_working_plan_tool(
            &sqlite,
            &agent.id,
            &thread.id,
            &json!({
                "action": "record_facts",
                "facts": [{ "key": "vpc.latest_check", "value": "ok", "source_call_id": "latest" }]
            }),
            &redactor,
        )
        .await;
        assert!(ok_latest, "record_facts latest failed: {res_latest}");
        assert_eq!(
            res_latest["verified_facts"].as_array().map(Vec::len),
            Some(2)
        );

        let (ok_clear, res_clear) = execute_working_plan_tool(
            &sqlite,
            &agent.id,
            &thread.id,
            &json!({ "action": "clear" }),
            &redactor,
        )
        .await;
        assert!(ok_clear);
        assert_eq!(res_clear["cleared_facts_count"], 0);

        // Starting a new plan on an unrelated topic with `clear_facts: true` AND an invalid
        // `source_call_id` MUST fail closed without wiping existing facts!
        let (ok_bad_set, _) = execute_working_plan_tool(
            &sqlite,
            &agent.id,
            &thread.id,
            &json!({
                "action": "set",
                "objective": "Switch to Postgres",
                "clear_facts": true,
                "steps": [{ "id": "p1", "title": "Check pg", "status": "in_progress" }],
                "facts": [{ "key": "pg.version", "value": "17", "source_call_id": "call-missing" }]
            }),
            &redactor,
        )
        .await;
        assert!(!ok_bad_set);

        // Valid `set` with `clear_facts: true` purges prior VPC facts and retains only new facts.
        let (ok_new_topic, res_new_topic) = execute_working_plan_tool(
            &sqlite,
            &agent.id,
            &thread.id,
            &json!({
                "action": "set",
                "objective": "Switch to Postgres",
                "clear_facts": true,
                "steps": [{ "id": "p1", "title": "Check pg", "status": "in_progress" }],
                "facts": [{ "key": "pg.host", "value": "db.internal", "source_call_id": "call-aws-1" }]
            }),
            &redactor,
        )
        .await;
        assert!(ok_new_topic, "set with clear_facts failed: {res_new_topic}");
        let saved_keys: Vec<&str> = res_new_topic["verified_facts"]
            .as_array()
            .expect("facts array")
            .iter()
            .filter_map(|f| f["fact_key"].as_str())
            .collect();
        assert_eq!(
            saved_keys,
            vec!["pg.host"],
            "prior VPC facts must be purged when starting a new topic with clear_facts: true"
        );
    }
}
