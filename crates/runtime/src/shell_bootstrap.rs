//! Fill the cosmos [`ShellBootstrap`] from the store and the live presence registry.
//!
//! Store failures degrade to an empty field instead of an error page: the shell must always
//! render. View targets that do not exist fall back to the field.

use std::collections::BTreeMap;

use krewos_events::Presence;
use krewos_web::agents_model::AgentListItem;
use krewos_web::bootstrap::{
    CircleSummary, CosmosView, DraftView, LiveTurnView, MessageAttachmentView,
    PermissionApprovalCardView, PresenceView, ShellBootstrap, TranscriptRole, TranscriptRow,
    UiNotice, VaultRequestItemView, VaultSecretRequestView, WhisperView, WorkingPlanStepView,
    WorkingPlanView, WorkspaceEditPillView,
};

use crate::api_state::RuntimeApiState;
use crate::clock::unix_millis;
use crate::permissions::impact::{ShellImpact, classify_shell_impact};
use crate::permissions::{ToolApprovalRequestRow, ToolApprovalStatus};
use crate::presence_registry::PresenceSnapshot;
use crate::store::{
    DEFAULT_TRANSCRIPT_PAGE_LIMIT, MAX_BOOTSTRAP_WHISPERS, MessageRole, SqliteStore, StoreError,
};

/// Query of `GET /` and of the `/ui/*` fragments.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShellQuery {
    pub agent: Option<String>,
    pub circle: Option<String>,
    pub error: Option<String>,
    pub before: Option<String>,
}

impl ShellQuery {
    /// Parse a raw `a=b&c=d` query string; unknown keys are ignored, the last value wins.
    pub fn parse(raw: &str) -> Self {
        let mut query = Self::default();
        for (key, value) in form_urlencoded::parse(raw.as_bytes()) {
            let value = Some(value.into_owned());
            match key.as_ref() {
                "agent" => query.agent = value,
                "circle" => query.circle = value,
                "error" => query.error = value,
                "before" => query.before = value.filter(|v| !v.trim().is_empty()),
                _ => {}
            }
        }
        query
    }

    pub fn requested_view(&self) -> CosmosView {
        CosmosView::from_query(self.agent.as_deref(), self.circle.as_deref())
    }
}

pub(crate) async fn try_load_shell_bootstrap(
    state: &RuntimeApiState,
    query: &ShellQuery,
) -> Result<ShellBootstrap, StoreError> {
    let notice = query.error.as_deref().and_then(UiNotice::from_code);
    let snapshot = state.presence_registry().snapshot();
    let requested = query.requested_view();
    let before = query.before.clone();
    let workspace_root = state.workspace_root().to_path_buf();
    let now_ms = unix_millis(state.clock().now());
    state
        .call_store(move |store| {
            let mut bootstrap = load_from_store(
                store,
                &snapshot,
                requested,
                before.as_deref(),
                &workspace_root,
                now_ms,
            )?;
            bootstrap.notice = notice;
            Ok(bootstrap)
        })
        .await
}

pub(crate) async fn load_shell_bootstrap_async(
    state: &RuntimeApiState,
    query: &ShellQuery,
) -> ShellBootstrap {
    let notice = query.error.as_deref().and_then(UiNotice::from_code);
    if !state.has_sqlite_store() {
        return ShellBootstrap {
            notice,
            ..Default::default()
        };
    }
    match try_load_shell_bootstrap(state, query).await {
        Ok(bootstrap) => bootstrap,
        Err(_) => ShellBootstrap {
            notice: notice.or(Some(UiNotice::StoreUnavailable)),
            ..Default::default()
        },
    }
}

pub(crate) async fn preload_shell_bootstrap(
    axum::extract::State(state): axum::extract::State<RuntimeApiState>,
    mut request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    if request.method() == axum::http::Method::GET && request.uri().path() == "/" {
        let query = ShellQuery::parse(request.uri().query().unwrap_or(""));
        request
            .extensions_mut()
            .insert(load_shell_bootstrap_async(&state, &query).await);
    }
    next.run(request).await
}

/// Maximum characters of the agent-written approval card description.
const APPROVAL_DESCRIPTION_MAX_CHARS: usize = 300;

/// Plain-text, single-line, bounded, Vault-scrubbed agent description of a pending shell command.
///
/// Fails closed (`None`) when the agent's Vault secrets could not be resolved for redaction.
fn approval_description(
    arguments: Option<&serde_json::Value>,
    redactor: Option<&crate::vault::VaultRedactor>,
) -> Option<String> {
    let raw = arguments?
        .get("description")
        .and_then(serde_json::Value::as_str)?;
    let collapsed = raw
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let scrubbed = redactor?.redact_text(&collapsed);
    if scrubbed.chars().count() <= APPROVAL_DESCRIPTION_MAX_CHARS {
        return Some(scrubbed);
    }
    let mut truncated: String = scrubbed
        .chars()
        .take(APPROVAL_DESCRIPTION_MAX_CHARS - 1)
        .collect();
    truncated.push('…');
    Some(truncated)
}

fn approval_row_to_card_view(
    req: ToolApprovalRequestRow,
    agents: &[AgentListItem],
    redactor: Option<&crate::vault::VaultRedactor>,
) -> PermissionApprovalCardView {
    let acting_name = agents
        .iter()
        .find(|a| a.id == req.agent_id)
        .map_or_else(|| req.agent_id.clone(), |a| a.name.clone());
    let origin_label = if let Some(ref oid) = req.origin_agent_id {
        let orig_name = agents
            .iter()
            .find(|a| a.id == *oid)
            .map_or_else(|| oid.clone(), |a| a.name.clone());
        Some(format!("{orig_name} → {acting_name}"))
    } else {
        req.routine_title
            .as_deref()
            .filter(|t| !t.trim().is_empty())
            .map(|t| format!("Routine · {t}"))
    };
    let arguments_value = serde_json::from_str::<serde_json::Value>(&req.arguments_json).ok();
    let shell_line = arguments_value.as_ref().and_then(|v| {
        v.get("command")
            .and_then(serde_json::Value::as_str)
            .map(|s| s.trim().to_string())
            .or_else(|| {
                v.get("input")
                    .and_then(serde_json::Value::as_str)
                    .map(|s| s.trim_end_matches(['\r', '\n']).to_string())
            })
            .filter(|s| !s.is_empty())
    });
    let impact = shell_line
        .as_deref()
        .map_or(ShellImpact::Unknown, classify_shell_impact);
    let description = approval_description(arguments_value.as_ref(), redactor);
    let arguments_pretty = shell_line
        .or_else(|| {
            arguments_value
                .as_ref()
                .and_then(|v| serde_json::to_string_pretty(v).ok())
        })
        .unwrap_or_else(|| req.arguments_json.clone());

    let raw_matchers = req.suggested_matchers();
    let safe_suggested_matchers: Vec<String> = if !raw_matchers.is_empty()
        && raw_matchers
            .iter()
            .all(|m| crate::permissions::shell_parser::is_safe_one_click_grant_matcher(m))
    {
        raw_matchers
    } else {
        Vec::new()
    };
    let safe_suggested_matcher =
        (safe_suggested_matchers.len() == 1).then(|| safe_suggested_matchers[0].clone());

    PermissionApprovalCardView {
        id: req.id,
        agent_id: req.agent_id,
        thread_id: req.thread_id,
        tool_name: req.tool_name,
        vector: req.vector.as_str().to_string(),
        risk_tier: req.risk_tier.as_str().to_string(),
        rule_id: req.rule_id,
        reason: req.reason,
        arguments_pretty,
        description,
        impact: impact.as_str().to_string(),
        diff_preview: None,
        origin_label,
        suggested_matcher: safe_suggested_matcher,
        suggested_matchers: safe_suggested_matchers,
    }
}

fn load_from_store(
    store: &SqliteStore,
    snapshot: &PresenceSnapshot,
    requested: CosmosView,
    before: Option<&str>,
    workspace_root: &std::path::Path,
    _now_ms: i64,
) -> Result<ShellBootstrap, StoreError> {
    let raw_agents = store.list_agents()?;
    let mut agents = Vec::with_capacity(raw_agents.len());
    for agent in raw_agents {
        agents.push(AgentListItem {
            id: agent.id,
            name: agent.name,
            title: agent.title,
            description: agent.description,
            persona: agent.persona,
        });
    }
    let mut circles = Vec::new();
    for thread in store.list_group_threads()? {
        circles.push(CircleSummary {
            member_ids: store.list_thread_members(&thread.id)?,
            id: thread.id,
            title: thread.title,
        });
    }
    let presence: BTreeMap<String, PresenceView> = snapshot
        .agents
        .iter()
        .map(|(agent_id, p)| {
            (
                agent_id.clone(),
                PresenceView {
                    presence: p.presence,
                    tool_name: p.tool_name.clone(),
                },
            )
        })
        .collect();

    let view = match requested {
        CosmosView::Intimate(id) if agents.iter().any(|a| a.id == id) => CosmosView::Intimate(id),
        CosmosView::Circle(id) if circles.iter().any(|c| c.id == id) => CosmosView::Circle(id),
        CosmosView::Field | CosmosView::Intimate(_) | CosmosView::Circle(_) => CosmosView::Field,
    };

    let (transcript, older_cursor, whispers, live, skills, active_thread_id) = match &view {
        CosmosView::Field => (Vec::new(), None, Vec::new(), Vec::new(), Vec::new(), None),
        CosmosView::Intimate(agent_id) => {
            let dm = store.agent_dm_thread(agent_id)?;
            let (transcript, older_cursor) = match &dm {
                Some(thread) => transcript_rows(store, &thread.id, Some(agent_id), before)?,
                None => (Vec::new(), None),
            };
            let dm_id = dm.map(|thread| thread.id);
            let live = live_turns(&agents, snapshot, |id, thread| {
                id == agent_id && (thread.is_none() || thread == dm_id.as_deref())
            });
            let skills =
                crate::skills::discover_agent_composer_skills(workspace_root, agent_id.as_str());
            (transcript, older_cursor, Vec::new(), live, skills, dm_id)
        }
        CosmosView::Circle(thread_id) => {
            let (transcript, older_cursor) = transcript_rows(store, thread_id, None, before)?;
            let since_created_at = transcript.first().map(|r| r.created_at.as_str());
            let before_created_at = before.and_then(|cursor_id| {
                store
                    .get_message_created_at_in_thread(thread_id, cursor_id)
                    .ok()
                    .flatten()
            });
            let whispers = store
                .list_whispers_for_group_thread_window(
                    thread_id,
                    since_created_at,
                    before_created_at.as_deref(),
                    MAX_BOOTSTRAP_WHISPERS,
                )?
                .into_iter()
                .map(|w| WhisperView {
                    id: w.id,
                    from_agent_id: w.from_agent_id,
                    to_agent_id: w.to_agent_id,
                    body: w.body,
                    created_at: w.created_at,
                })
                .collect();
            let live = live_turns(&agents, snapshot, |_, thread| {
                thread == Some(thread_id.as_str())
            });
            let member_pairs: Vec<(String, String)> = circles
                .iter()
                .find(|c| c.id == *thread_id)
                .map(|circle| {
                    circle
                        .member_ids
                        .iter()
                        .filter_map(|member_id| {
                            agents
                                .iter()
                                .find(|a| a.id == *member_id)
                                .map(|a| (a.id.clone(), a.name.clone()))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let skills =
                crate::skills::discover_circle_composer_skills(workspace_root, &member_pairs);
            (
                transcript,
                older_cursor,
                whispers,
                live,
                skills,
                Some(thread_id.clone()),
            )
        }
    };

    let event_cursor = store.latest_outbox_seq().unwrap_or(0);
    let routines_list = store.list_routines().unwrap_or_default();
    let active_routines_count = routines_list
        .iter()
        .filter(|r| r.status == crate::routines::RoutineStatus::Active)
        .count();
    let running_routines_count = routines_list.iter().filter(|r| r.running).count();
    let routines_hue = routines_list
        .iter()
        .find(|r| r.running)
        .or_else(|| {
            routines_list
                .iter()
                .find(|r| r.status == crate::routines::RoutineStatus::Active)
        })
        .and_then(|r| match r.target_kind {
            crate::routines::RoutineTargetKind::Agent => agents
                .iter()
                .find(|a| a.id == r.target_id)
                .map(|a| a.persona.hue()),
        });

    let vault_secrets_list = store.list_vault_secrets(None).unwrap_or_default();
    let vault_secrets_count = vault_secrets_list.len();
    let all_pending_vault_reqs = store
        .list_pending_vault_secret_requests(None)
        .unwrap_or_default();
    let pending_vault_requests_count = all_pending_vault_reqs.len();
    let vault_hue = all_pending_vault_reqs
        .first()
        .and_then(|req| agents.iter().find(|a| a.id == req.agent_id))
        .map(|a| a.persona.hue())
        .or_else(|| {
            vault_secrets_list.first().and_then(|s| match &s.scope {
                crate::vault::VaultScope::Agent(id) => {
                    agents.iter().find(|a| a.id == *id).map(|a| a.persona.hue())
                }
            })
        });

    let pending_secret_requests: Vec<VaultSecretRequestView> = match active_thread_id.as_deref() {
        Some(tid) => all_pending_vault_reqs
            .into_iter()
            .filter(|req| req.thread_id == tid)
            .map(|req| VaultSecretRequestView {
                id: req.id,
                agent_id: req.agent_id,
                prompt: req.prompt,
                items: req
                    .items
                    .into_iter()
                    .map(|item| {
                        let required = item.is_required();
                        VaultRequestItemView {
                            name: item.name,
                            label: item.label,
                            description: item.description,
                            required,
                        }
                    })
                    .collect(),
            })
            .collect(),
        None => Vec::new(),
    };

    let all_pending_approvals: Vec<ToolApprovalRequestRow> = store
        .list_tool_approval_requests(None, Some(ToolApprovalStatus::Pending), 100)
        .unwrap_or_default();
    let pending_approvals_count = all_pending_approvals.len();
    let permissions_hue = all_pending_approvals
        .first()
        .and_then(|req| agents.iter().find(|a| a.id == req.agent_id))
        .or_else(|| agents.first())
        .map(|a| a.persona.hue());
    let vault_key = crate::vault::VaultKey::from_env();
    let mut redactors_by_agent: BTreeMap<String, Option<crate::vault::VaultRedactor>> =
        BTreeMap::new();
    let pending_approval_requests: Vec<PermissionApprovalCardView> =
        match active_thread_id.as_deref() {
            Some(tid) => all_pending_approvals
                .into_iter()
                .filter(|req| req.thread_id == tid)
                .map(|req| {
                    let redactor = redactors_by_agent
                        .entry(req.agent_id.clone())
                        .or_insert_with(|| {
                            store
                                .resolve_vault_secrets_for_agent(&req.agent_id, &vault_key)
                                .ok()
                                .map(|secrets| crate::vault::VaultRedactor::new(&secrets))
                        })
                        .as_ref();
                    approval_row_to_card_view(req, &agents, redactor)
                })
                .collect(),
            None => Vec::new(),
        };

    let recent_workspace_edits: Vec<WorkspaceEditPillView> = match active_thread_id.as_deref() {
        Some(tid) => store
            .list_workspace_edit_journal(None, Some(tid), 24)
            .unwrap_or_default()
            .into_iter()
            .rev()
            .filter_map(|row| {
                let redactor_opt = redactors_by_agent
                    .entry(row.agent_id.clone())
                    .or_insert_with(|| {
                        store
                            .resolve_vault_secrets_for_agent(&row.agent_id, &vault_key)
                            .ok()
                            .map(|secrets| crate::vault::VaultRedactor::new(&secrets))
                    });
                // Fail closed: if Vault secrets could not be decrypted for this agent, hide raw diff.
                let redactor = redactor_opt.as_ref()?;
                let (before_scrubbed, late_secret_in_before) = match row.before_content.as_deref() {
                    Some(b) if !redactor.is_empty() => {
                        let red = redactor.redact_text(b);
                        let changed = red != b;
                        (Some(red), changed)
                    }
                    Some(b) => (Some(b.to_string()), false),
                    None => (None, false),
                };
                let after_scrubbed = match row.after_content.as_deref() {
                    Some(a) if !redactor.is_empty() => Some(redactor.redact_text(a)),
                    Some(a) => Some(a.to_string()),
                    None => None,
                };
                let diff_preview = crate::workspace_tools::format_compact_diff_preview(
                    before_scrubbed.as_deref(),
                    after_scrubbed.as_deref(),
                    krewos_web::diff::INLINE_DIFF_MAX_LINES,
                );
                let structured_diff = Some(krewos_web::diff::compute_inline_diff(
                    before_scrubbed.as_deref(),
                    after_scrubbed.as_deref(),
                    row.existed_before,
                    krewos_web::diff::INLINE_DIFF_MAX_LINES,
                ));
                let operation = if !row.existed_before {
                    "created".to_string()
                } else {
                    "modified".to_string()
                };
                let ms = row.created_at_ms.max(0);
                let created_at = format!("{}.{:03}000000Z", ms / 1000, ms.rem_euclid(1000));
                Some(WorkspaceEditPillView {
                    id: row.id,
                    agent_id: row.agent_id,
                    path: row.path,
                    operation,
                    added_lines: row.added_lines,
                    removed_lines: row.removed_lines,
                    after_rev: row.after_rev,
                    reversible: row.reversible && !late_secret_in_before,
                    reverted: row.reverted_at_ms.is_some(),
                    diff_preview,
                    structured_diff,
                    created_at,
                })
            })
            .collect(),
        None => Vec::new(),
    };

    let active_working_plans: Vec<WorkingPlanView> = match active_thread_id.as_deref() {
        Some(tid) => {
            let candidate_agents: Vec<String> = match &view {
                CosmosView::Field => Vec::new(),
                CosmosView::Intimate(agent_id) => vec![agent_id.clone()],
                CosmosView::Circle(circle_tid) => circles
                    .iter()
                    .find(|c| c.id == *circle_tid)
                    .map(|c| c.member_ids.clone())
                    .unwrap_or_default(),
            };
            let scrub = |raw: &str, redactor: &crate::vault::VaultRedactor| -> String {
                if redactor.is_empty() {
                    raw.to_string()
                } else {
                    redactor.redact_text(raw)
                }
            };
            candidate_agents
                .into_iter()
                .filter_map(|aid| {
                    let plan_opt = store.get_working_plan(tid, &aid).ok().flatten();
                    let facts = store.list_verified_facts(tid, &aid).unwrap_or_default();
                    let has_plan = plan_opt.as_ref().is_some_and(|p| !p.is_effectively_empty());
                    if !has_plan && facts.is_empty() {
                        return None;
                    }
                    let redactor_opt = redactors_by_agent.entry(aid.clone()).or_insert_with(|| {
                        store
                            .resolve_vault_secrets_for_agent(&aid, &vault_key)
                            .ok()
                            .map(|secrets| crate::vault::VaultRedactor::new(&secrets))
                    });
                    // Fail closed: if Vault decryption failed, hide raw plan text from UI.
                    let redactor = redactor_opt.as_ref()?;
                    let verified_facts: Vec<krewos_web::bootstrap::VerifiedFactView> = facts
                        .into_iter()
                        .map(|f| {
                            let badge = match f.source_exit_code {
                                Some(code) => format!("exit {code}"),
                                None if f.source_ok => "ok".to_string(),
                                None => "failed".to_string(),
                            };
                            krewos_web::bootstrap::VerifiedFactView {
                                key: scrub(&f.fact_key, redactor),
                                value: scrub(&f.fact_value, redactor),
                                step_id: f.step_id.map(|s| scrub(&s, redactor)),
                                badge,
                                ok: f.source_ok,
                            }
                        })
                        .collect();
                    let latest_fact_ts = store
                        .list_verified_facts(tid, &aid)
                        .ok()
                        .and_then(|rows| rows.last().map(|r| r.updated_at.clone()))
                        .unwrap_or_default();
                    if let Some(plan) = plan_opt.filter(|p| !p.is_effectively_empty()) {
                        let updated_at = if latest_fact_ts > plan.updated_at {
                            latest_fact_ts
                        } else {
                            plan.updated_at
                        };
                        Some(WorkingPlanView {
                            agent_id: plan.agent_id,
                            objective: scrub(&plan.objective, redactor),
                            constraints: plan
                                .constraints
                                .iter()
                                .map(|c| scrub(c, redactor))
                                .collect(),
                            steps: plan
                                .steps
                                .into_iter()
                                .map(|s| WorkingPlanStepView {
                                    id: s.id,
                                    title: scrub(&s.title, redactor),
                                    status: s.status.as_str().to_string(),
                                    note: s.note.map(|n| scrub(&n, redactor)),
                                })
                                .collect(),
                            verified_facts,
                            notes: scrub(&plan.notes, redactor),
                            updated_at,
                        })
                    } else {
                        Some(WorkingPlanView {
                            agent_id: aid,
                            objective: "Verified state".to_string(),
                            constraints: Vec::new(),
                            steps: Vec::new(),
                            verified_facts,
                            notes: String::new(),
                            updated_at: latest_fact_ts,
                        })
                    }
                })
                .collect()
        }
        None => Vec::new(),
    };

    Ok(ShellBootstrap {
        view,
        agents,
        presence,
        live,
        circles,
        transcript,
        whispers,
        notice: None,
        event_cursor,
        older_cursor,
        skills,
        active_routines_count,
        running_routines_count,
        routines_hue,
        pending_secret_requests,
        vault_secrets_count,
        pending_vault_requests_count,
        vault_hue,
        active_thread_id,
        pending_approval_requests,
        pending_approvals_count,
        permissions_hue,
        recent_workspace_edits,
        active_working_plans,
    })
}

/// Agents at work for the view, one line each, in roster order: thinking, running a tool, or
/// speaking (with the draft streamed so far). `in_view` scopes `(agent_id, thread_id)`.
fn live_turns(
    agents: &[AgentListItem],
    snapshot: &PresenceSnapshot,
    in_view: impl Fn(&str, Option<&str>) -> bool,
) -> Vec<LiveTurnView> {
    agents
        .iter()
        .filter_map(|agent| {
            let working = snapshot
                .agents
                .get(&agent.id)
                .filter(|p| at_work(p.presence) && in_view(&agent.id, p.thread_id.as_deref()));
            let draft = snapshot
                .drafts
                .iter()
                .find(|d| d.agent_id == agent.id && in_view(&d.agent_id, d.thread_id.as_deref()))
                .map(|d| DraftView {
                    message_id: d.message_id.clone(),
                    text: d.text.clone(),
                });
            if working.is_none() && draft.is_none() {
                return None;
            }
            Some(LiveTurnView {
                agent_id: agent.id.clone(),
                draft,
                tool_name: working.and_then(|p| p.tool_name.clone()),
            })
        })
        .collect()
}

/// Whether `presence` shows as a live line in the stream.
fn at_work(presence: Presence) -> bool {
    match presence {
        Presence::Thinking | Presence::Tool | Presence::Speaking => true,
        Presence::Idle
        | Presence::Queued
        | Presence::AwaitingApproval
        | Presence::Dreaming
        | Presence::Error => false,
    }
}

/// One cursor-bounded page of user and assistant rows; system rows never reach the stream.
/// DM assistant rows carry no attribution, so `speaker` names them.
/// Unknown `?before=` cursors fall back to the latest page so the shell never fails to render.
fn transcript_rows(
    store: &SqliteStore,
    thread_id: &str,
    speaker: Option<&str>,
    before: Option<&str>,
) -> Result<(Vec<TranscriptRow>, Option<String>), StoreError> {
    let page = match store.list_messages_for_thread_page(
        thread_id,
        before,
        DEFAULT_TRANSCRIPT_PAGE_LIMIT,
        true,
    ) {
        Ok(page) => page,
        Err(StoreError::BadRequest { .. }) if before.is_some() => store
            .list_messages_for_thread_page(thread_id, None, DEFAULT_TRANSCRIPT_PAGE_LIMIT, true)?,
        Err(err) => return Err(err),
    };
    let message_ids: Vec<String> = page.messages.iter().map(|m| m.id.clone()).collect();
    let mut attachments = store.attachments_by_message_for_ids(&message_ids)?;
    let rows = page
        .messages
        .into_iter()
        .filter_map(|message| {
            let (role, body) = match message.role {
                MessageRole::User => (TranscriptRole::User, message.body),
                MessageRole::Assistant => {
                    let cleaned = crate::turns::strip_legacy_approval_pause_prefix(&message.body);
                    if cleaned.is_empty() {
                        return None;
                    }
                    (TranscriptRole::Assistant, cleaned.to_string())
                }
                MessageRole::System => return None,
            };
            let row_attachments = attachments.remove(&message.id).unwrap_or_default();
            Some(TranscriptRow {
                id: message.id,
                role,
                body,
                agent_id: match role {
                    TranscriptRole::User => None,
                    TranscriptRole::Assistant => message.agent_id.or(speaker.map(str::to_string)),
                },
                created_at: message.created_at,
                turn_status: message.turn_status,
                attachments: row_attachments
                    .into_iter()
                    .map(|a| MessageAttachmentView {
                        id: a.id,
                        mime: a.mime,
                    })
                    .collect(),
            })
        })
        .collect();
    Ok((rows, page.next_cursor))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approval_description_is_single_line_bounded_and_scrubbed() {
        let redactor = crate::vault::VaultRedactor::default();
        let args = serde_json::json!({
            "command": "ls",
            "description": "  List\nthe\tworkspace   files  "
        });
        assert_eq!(
            approval_description(Some(&args), Some(&redactor)).as_deref(),
            Some("List the workspace files")
        );

        let long = serde_json::json!({ "description": "é".repeat(400) });
        let truncated = approval_description(Some(&long), Some(&redactor)).unwrap_or_default();
        assert_eq!(truncated.chars().count(), APPROVAL_DESCRIPTION_MAX_CHARS);
        assert!(truncated.ends_with('…'));

        for missing in [
            serde_json::json!({ "command": "ls" }),
            serde_json::json!({ "description": "   " }),
            serde_json::json!({ "description": 3 }),
        ] {
            assert_eq!(approval_description(Some(&missing), Some(&redactor)), None);
        }
        // Fails closed when Vault secrets could not be resolved for this agent.
        assert_eq!(approval_description(Some(&args), None), None);

        let secret = "sk_live_description_secret_42";
        let secret_redactor =
            crate::vault::VaultRedactor::new(&[crate::vault::ResolvedVaultSecret {
                scope: crate::vault::VaultScope::Agent("helios".into()),
                name: "STRIPE_KEY".into(),
                label: "Stripe".into(),
                target_path: None,
                value: secret.into(),
            }]);
        let leaky = serde_json::json!({ "description": format!("Call Stripe with {secret}") });
        let shown = approval_description(Some(&leaky), Some(&secret_redactor)).unwrap_or_default();
        assert!(!shown.contains(secret), "{shown}");
        assert!(shown.starts_with("Call Stripe with"));
    }

    #[test]
    fn query_parsing_decodes_and_ignores_unknown_keys() {
        let query = ShellQuery::parse("circle=thread%2D1&x=1&error=agent-rejected");
        assert_eq!(query.circle.as_deref(), Some("thread-1"));
        assert_eq!(query.agent, None);
        assert_eq!(query.error.as_deref(), Some("agent-rejected"));
        assert_eq!(
            query.requested_view(),
            CosmosView::Circle("thread-1".into())
        );
    }

    use crate::presence_registry::{AgentPresence, Draft};
    use krewos_web::bootstrap::{DraftView, LiveTurnView};
    use krewos_web::persona::Persona;

    fn roster(ids: &[&str]) -> Vec<AgentListItem> {
        ids.iter()
            .map(|id| AgentListItem {
                id: id.to_string(),
                name: id.to_string(),
                title: String::new(),
                description: String::new(),
                persona: Persona::derived_from_seed(*id),
            })
            .collect()
    }

    fn presence(state: Presence, thread: &str, tool: Option<&str>) -> AgentPresence {
        AgentPresence {
            presence: state,
            thread_id: Some(thread.to_string()),
            tool_name: tool.map(str::to_string),
        }
    }

    fn draft(agent: &str, thread: &str, id: &str, text: &str) -> Draft {
        Draft {
            agent_id: agent.to_string(),
            thread_id: Some(thread.to_string()),
            message_id: id.to_string(),
            text: text.to_string(),
        }
    }

    fn in_circle(thread: &'static str) -> impl Fn(&str, Option<&str>) -> bool {
        move |_, t| t == Some(thread)
    }

    #[test]
    fn live_turns_give_one_line_per_agent_at_work_in_roster_order() {
        let mut snapshot = PresenceSnapshot::default();
        snapshot.agents.insert(
            "rook".into(),
            presence(Presence::Tool, "c1", Some("memory_write")),
        );
        snapshot
            .agents
            .insert("nova".into(), presence(Presence::Thinking, "c1", None));
        snapshot
            .agents
            .insert("iris".into(), presence(Presence::Speaking, "c1", None));
        snapshot.drafts = vec![
            draft("iris", "c1", "d2", "On it"),
            draft("rook", "c1", "d1", "Let me check"),
        ];
        let live = live_turns(
            &roster(&["nova", "rook", "iris"]),
            &snapshot,
            in_circle("c1"),
        );
        assert_eq!(
            live,
            vec![
                LiveTurnView {
                    agent_id: "nova".into(),
                    draft: None,
                    tool_name: None,
                },
                LiveTurnView {
                    agent_id: "rook".into(),
                    draft: Some(DraftView {
                        message_id: "d1".into(),
                        text: "Let me check".into(),
                    }),
                    tool_name: Some("memory_write".into()),
                },
                LiveTurnView {
                    agent_id: "iris".into(),
                    draft: Some(DraftView {
                        message_id: "d2".into(),
                        text: "On it".into(),
                    }),
                    tool_name: None,
                },
            ]
        );
    }

    #[test]
    fn live_turns_leave_out_agents_at_rest_and_work_elsewhere() {
        let mut snapshot = PresenceSnapshot::default();
        for (agent, state) in [
            ("idle", Presence::Idle),
            ("queued", Presence::Queued),
            ("dreaming", Presence::Dreaming),
            ("error", Presence::Error),
        ] {
            snapshot
                .agents
                .insert(agent.into(), presence(state, "c1", None));
        }
        snapshot.agents.insert(
            "away".into(),
            presence(Presence::Tool, "c2", Some("web_search")),
        );
        snapshot.drafts = vec![draft("away", "c2", "d9", "elsewhere")];
        let ids = ["idle", "queued", "dreaming", "error", "away"];
        assert!(live_turns(&roster(&ids), &snapshot, in_circle("c1")).is_empty());
    }
}
