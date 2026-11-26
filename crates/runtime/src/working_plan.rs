//! Persistent per-(thread, agent) working plan & task checklist (`update_plan` built-in tool).
//!
//! Designed for infinite 1:1 coding-agent conversations: keeps the active multi-step objective,
//! explicit user constraints/invariants, step statuses, and concise working notes durable in SQLite
//! across compactions, approval loops, and interleaved turns — rendered in the KV-cache-safe
//! dynamic tail of the prompt.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::store_service::SqliteService;
use crate::vault::VaultRedactor;

/// Built-in tool name for maintaining the agent's structured active working plan.
pub const UPDATE_PLAN_TOOL_NAME: &str = "update_plan";

/// Audit token recorded in `tool_audit_log` for `update_plan` calls.
pub const WORKING_PLAN_AUDIT_TOKEN: &str = "audit-working-plan";

/// Runtime system block prefix for the active working plan (placed in the KV-cache-safe dynamic
/// tail after the transcript; clearly marked as system metadata, not a user message).
pub const WORKING_PLAN_SYSTEM_PREFIX: &str = "[KrewOS runtime state — system metadata, NOT a user message]\nActive working plan for this thread (runtime-persisted across turns and compactions — keep accurate with `update_plan` and clear when the objective is finished):\n";

/// Static system hint introducing `update_plan` to the model (placed in `leading_system`).
pub const WORKING_PLAN_SYSTEM_HINT: &str = "Working plan tool (`update_plan`): For multi-step engineering, debugging, or research tasks, maintain a concise structured plan with `update_plan` (objective, explicit user constraints/tokens/rules, ordered steps with statuses `pending`/`in_progress`/`done`/`blocked`/`skipped`, and key working notes). Because this conversation is continuous and older turns compact over time, keeping `update_plan` up to date ensures your active goal, constraints, and progress are never lost across compactions or approval pauses. Use `action: \"update_step\"` for lightweight progress updates and `action: \"clear\"` once the objective is completely finished.";

/// Caps that keep the rendered working plan crisp and token-bounded.
pub const WORKING_PLAN_OBJECTIVE_MAX_CHARS: usize = 400;
pub const WORKING_PLAN_MAX_CONSTRAINTS: usize = 12;
pub const WORKING_PLAN_CONSTRAINT_MAX_CHARS: usize = 200;
pub const WORKING_PLAN_MAX_STEPS: usize = 24;
pub const WORKING_PLAN_STEP_ID_MAX_CHARS: usize = 32;
pub const WORKING_PLAN_STEP_TITLE_MAX_CHARS: usize = 160;
pub const WORKING_PLAN_STEP_NOTE_MAX_CHARS: usize = 200;
pub const WORKING_PLAN_NOTES_MAX_CHARS: usize = 800;
pub const WORKING_PLAN_RENDER_MAX_CHARS: usize = 3_200;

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

/// Render a persisted [`WorkingPlan`] into a compact, Vault-scrubbed runtime system block.
pub fn render_working_plan_for_context(
    plan: &WorkingPlan,
    redactor: &VaultRedactor,
) -> Option<String> {
    if plan.is_effectively_empty() {
        return None;
    }
    let mut out = String::from(WORKING_PLAN_SYSTEM_PREFIX);
    let objective = bound_clean_text(&plan.objective, WORKING_PLAN_OBJECTIVE_MAX_CHARS, redactor);
    if !objective.is_empty() {
        out.push_str("Objective: ");
        out.push_str(&objective);
        out.push('\n');
    }
    if !plan.constraints.is_empty() {
        out.push_str("Constraints & invariants:\n");
        for item in plan.constraints.iter().take(WORKING_PLAN_MAX_CONSTRAINTS) {
            let clean = bound_clean_text(item, WORKING_PLAN_CONSTRAINT_MAX_CHARS, redactor);
            if !clean.is_empty() {
                out.push_str("- ");
                out.push_str(&clean);
                out.push('\n');
            }
        }
    }
    if !plan.steps.is_empty() {
        out.push_str("Steps:\n");
        for step in plan.steps.iter().take(WORKING_PLAN_MAX_STEPS) {
            let id = bound_clean_text(&step.id, WORKING_PLAN_STEP_ID_MAX_CHARS, redactor);
            let title = bound_clean_text(&step.title, WORKING_PLAN_STEP_TITLE_MAX_CHARS, redactor);
            if title.is_empty() {
                continue;
            }
            out.push_str("- ");
            out.push_str(step.status.checkbox());
            if !id.is_empty() {
                out.push(' ');
                out.push_str(&id);
                out.push(':');
            }
            out.push(' ');
            out.push_str(&title);
            if let Some(note) = step.note.as_deref() {
                let clean_note = bound_clean_text(note, WORKING_PLAN_STEP_NOTE_MAX_CHARS, redactor);
                if !clean_note.is_empty() {
                    out.push_str(" — ");
                    out.push_str(&clean_note);
                }
            }
            out.push('\n');
        }
    }
    let notes = bound_multiline_notes(&plan.notes, WORKING_PLAN_NOTES_MAX_CHARS, redactor);
    if !notes.is_empty() {
        out.push_str("Working notes: ");
        out.push_str(&notes);
        out.push('\n');
    }
    let trimmed = out.trim_end();
    if trimmed.chars().count() <= WORKING_PLAN_RENDER_MAX_CHARS {
        Some(trimmed.to_string())
    } else {
        let (bounded, _, _) = crate::tool_context_ledger::cap_head_tail_with_metadata(
            trimmed,
            WORKING_PLAN_RENDER_MAX_CHARS,
        );
        Some(bounded)
    }
}

/// OpenAI-compatible `tools[]` declaration for `update_plan`.
pub fn update_plan_openai_tool_wire() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": UPDATE_PLAN_TOOL_NAME,
            "description": "Create, update, or clear the structured persistent working plan for the current thread (objective, explicit user rules/constraints, step statuses, and concise working notes). Survives compactions and approval pauses.",
            "parameters": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["set", "update_step", "clear"],
                        "description": "`set` replaces the full active plan; `update_step` updates one step's status/note and optional `notes`; `clear` removes the active plan when finished."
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
            json!({ "error": "missing required `action` (set | update_step | clear)" }),
        );
    };

    let agent_owned = agent_id.to_string();
    let thread_owned = thread_id.to_string();

    match action {
        "clear" => {
            let res =
                sqlite.submit(move |store| store.delete_working_plan(&thread_owned, &agent_owned));
            match res {
                Ok(fut) => match fut.await {
                    Ok(deleted) => (
                        true,
                        json!({
                            "ok": true,
                            "action": "clear",
                            "cleared": deleted,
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
                thread_id: thread_owned,
                agent_id: agent_owned,
                objective,
                constraints,
                steps,
                notes,
                updated_at: String::new(),
            };
            let res = sqlite.submit(move |store| store.upsert_working_plan(&plan));
            match res {
                Ok(fut) => match fut.await {
                    Ok(saved) => (
                        true,
                        json!({
                            "ok": true,
                            "action": "set",
                            "working_plan_updated": true,
                            "plan": saved,
                        }),
                    ),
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
                Ok(Ok(saved))
            });
            match res {
                Ok(fut) => match fut.await {
                    Ok(Ok(saved)) => (
                        true,
                        json!({
                            "ok": true,
                            "action": "update_step",
                            "working_plan_updated": true,
                            "plan": saved,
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
            json!({ "error": format!("unknown `action`: `{other}` (expected set | update_step | clear)") }),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::ResolvedVaultSecret;

    #[test]
    fn render_working_plan_formats_constraints_steps_and_scrubs_secrets() {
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
                    note: Some("v13 ready".into()),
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
        let rendered = render_working_plan_for_context(&plan, &redactor).expect("rendered");
        assert!(rendered.starts_with(WORKING_PLAN_SYSTEM_PREFIX));
        assert!(rendered.contains("ANCHOR-SPEC-7391"));
        assert!(rendered.contains("[x] s1: Audit schema — v13 ready"));
        assert!(rendered.contains("[~] s2: Implement handler"));
        assert!(!rendered.contains(secret));
    }

    #[tokio::test]
    async fn update_step_ignores_empty_note_and_notes_strings() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let store =
            crate::store::SqliteStore::open(dir.path().join("plan.sqlite")).expect("open store");
        store.migrate().expect("migrate");
        let agent = store.create_agent("Ada").expect("create agent");
        let thread = store.create_thread(&agent.id).expect("create thread");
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
                "objective": "Audit DELTA-904",
                "steps": [
                    { "id": "s1", "title": "Check NOTES.md", "status": "in_progress", "note": "Keep this step note" },
                    { "id": "s2", "title": "Verify rules", "status": "pending" }
                ],
                "notes": "Keep these plan notes"
            }),
            &redactor,
        )
        .await;
        assert!(ok);

        let (ok, res) = execute_working_plan_tool(
            &sqlite,
            &agent.id,
            &thread.id,
            &json!({
                "action": "update_step",
                "step_id": "s1",
                "status": "done",
                "note": "",
                "notes": "   "
            }),
            &redactor,
        )
        .await;
        assert!(ok, "update_step failed: {res}");
        assert_eq!(res["working_plan_updated"], json!(true));
        assert_eq!(res["plan"]["notes"], "Keep these plan notes");
        assert_eq!(res["plan"]["steps"][0]["status"], "done");
        assert_eq!(res["plan"]["steps"][0]["note"], "Keep this step note");
    }
}
