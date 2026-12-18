//! HTTP API DTOs and handlers (`/api/permissions*` and `/api/agents/:id/workspace/*`)
//! for KrewOS Permissions, Live Simulator, Workspace Revert, and Durable Park & Resume approvals.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krewos_events::{RuntimeEvent, ToolEnd, ToolStart};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::engine::{
    PolicyEvalInput, PolicyEvaluation, SubcommandEvaluation, builtin_policy_catalog,
    evaluate_tool_call,
};
use super::{
    NewPermissionRule, PermissionBatchMode, PermissionEffect, PermissionScope, PermissionVector,
    PriorBatchToolSummary, ToolApprovalStatus, parse_permission_rules_text,
};
use crate::api_http_errors::{ApiPath, api_error, parse_json_body, store_error_response};
use crate::api_state::RuntimeApiState;
use crate::clock::unix_millis;
use crate::gateway::{Gateway, ToolCallRequest, ToolDecision};
use crate::shell_exec::SHELL_EXEC_TOOL_NAME;
use crate::store::{ThreadKind, ToolAuditOutcome};
use crate::vault::{VaultKey, VaultRedactor};

#[derive(Debug, Default, Deserialize)]
pub struct GetPermissionsQuery {
    #[serde(default)]
    pub scope: Option<String>,
}

fn default_shell_vector() -> String {
    "shell".into()
}

fn default_allow_effect() -> String {
    "allow".into()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PostPermissionRulesBatchBody {
    pub scope: String,
    pub mode: String,
    pub text: String,
    #[serde(default = "default_allow_effect")]
    pub default_effect: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PostPermissionRuleBody {
    #[serde(default)]
    pub id: Option<String>,
    pub scope: String,
    #[serde(default = "default_shell_vector")]
    pub vector: String,
    pub matcher: String,
    pub effect: String,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub expires_at_ms: Option<i64>,
    #[serde(default)]
    pub ttl: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvaluatePolicyBody {
    pub agent_id: String,
    #[serde(default)]
    pub thread_id: Option<String>,
    pub tool_name: String,
    #[serde(default = "empty_json_object")]
    pub arguments: Value,
    #[serde(default)]
    pub origin_agent_id: Option<String>,
}

fn empty_json_object() -> Value {
    Value::Object(serde_json::Map::new())
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalGrantBody {
    pub matcher: String,
    #[serde(default)]
    pub ttl: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApproveToolRequestBody {
    #[serde(default)]
    pub edited_command: Option<String>,
    #[serde(default)]
    pub edited_arguments: Option<Value>,
    #[serde(default)]
    pub grant: Option<ApprovalGrantBody>,
    #[serde(default)]
    pub grants: Vec<ApprovalGrantBody>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RejectToolRequestBody {
    #[serde(default)]
    pub steer_note: Option<String>,
    #[serde(default)]
    pub deny_matcher: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct AgentPermissionSummaryDto {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Serialize)]
pub struct AuditRowDto {
    pub seq: u64,
    pub turn_id: Option<String>,
    pub thread_id: Option<String>,
    pub agent_id: String,
    pub call_id: String,
    pub tool_name: String,
    pub decision: String,
    pub rule_id: Option<String>,
    pub refuse_reason: Option<String>,
    pub outcome: String,
    pub ok: Option<bool>,
    pub arguments_json: String,
    pub created_at: String,
    pub finished_at: Option<String>,
}

fn scrub_policy_evaluation(
    mut eval: PolicyEvaluation,
    redactor: &VaultRedactor,
) -> PolicyEvaluation {
    if redactor.is_empty() {
        return eval;
    }
    eval.reason = redactor.redact_text(&eval.reason);
    eval.suggested_matcher = eval.suggested_matcher.map(|m| redactor.redact_text(&m));
    eval.suggested_matchers = eval
        .suggested_matchers
        .into_iter()
        .map(|m| redactor.redact_text(&m))
        .collect();
    eval.subcommand_breakdown = eval
        .subcommand_breakdown
        .into_iter()
        .map(|sub| SubcommandEvaluation {
            command: redactor.redact_text(&sub.command),
            effect: sub.effect,
            risk_tier: sub.risk_tier,
            rule_id: sub.rule_id,
            reason: redactor.redact_text(&sub.reason),
            locked: sub.locked,
        })
        .collect();
    eval
}

/// `GET /api/permissions`: snapshot of agents, catalog, per-agent rules, pending approvals, and audit trail.
pub async fn get_api_permissions(
    State(state): State<RuntimeApiState>,
    Query(query): Query<GetPermissionsQuery>,
) -> Response {
    let raw_scope = query.scope.as_deref().unwrap_or("all").trim();
    let scope_filter = if raw_scope.is_empty() || raw_scope == "all" {
        None
    } else {
        match PermissionScope::parse(raw_scope) {
            Some(s) => Some(s),
            None => {
                return api_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_permission_scope",
                    "scope must be `agent:<id>` or `all`",
                );
            }
        }
    };
    let agent_filter_id = scope_filter
        .as_ref()
        .and_then(PermissionScope::agent_id)
        .map(str::to_string);
    let now_ms = unix_millis(state.clock().now());
    let scope_for_store = scope_filter.clone();
    let agent_for_audit = agent_filter_id.clone();

    let store_data = state
        .call_store(move |store| {
            if let Some(ref aid) = agent_for_audit {
                let _ = store.get_agent(aid)?;
            }
            let agents: Vec<AgentPermissionSummaryDto> = store
                .list_agents()?
                .into_iter()
                .map(|a| AgentPermissionSummaryDto {
                    id: a.id,
                    name: a.name,
                })
                .collect();
            let rules: Vec<_> = store
                .list_permission_rules(scope_for_store.as_ref(), Some(now_ms))?
                .into_iter()
                .filter(|r| r.vector == PermissionVector::Shell)
                .collect();
            let pending_approvals: Vec<_> = match agent_for_audit.as_deref() {
                Some(aid) => store.list_pending_tool_approval_requests_for_agent(aid, 100)?,
                None => store.list_tool_approval_requests(
                    None,
                    Some(ToolApprovalStatus::Pending),
                    100,
                )?,
            };
            let audit: Vec<AuditRowDto> = store
                .list_tool_audit_recent(agent_for_audit.as_deref(), None, 80)?
                .into_iter()
                .filter(|r| matches!(r.tool_name.as_str(), "shell_exec" | "terminal"))
                .map(|r| AuditRowDto {
                    seq: r.seq,
                    turn_id: r.turn_id,
                    thread_id: r.thread_id,
                    agent_id: r.agent_id,
                    call_id: r.call_id,
                    tool_name: r.tool_name,
                    decision: r.decision.as_str().to_string(),
                    rule_id: r.rule_id,
                    refuse_reason: r.refuse_reason,
                    outcome: r.outcome.as_str().to_string(),
                    ok: r.ok,
                    arguments_json: r.arguments_json,
                    created_at: r.created_at,
                    finished_at: r.finished_at,
                })
                .collect();
            Ok((agents, rules, pending_approvals, audit))
        })
        .await;

    let (agents, rules, pending_approvals, audit) = match store_data {
        Ok(v) => v,
        Err(err) => return store_error_response(err),
    };

    let mcp_tools: Vec<Value> = state
        .mcp_transport_client()
        .map(|client| {
            client
                .list_tools()
                .into_iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "server_name": t.server_name,
                        "description": t.description,
                        "hints": t.hints,
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    (
        StatusCode::OK,
        Json(json!({
            "scope": scope_filter.as_ref().map(PermissionScope::as_str).unwrap_or_else(|| "all".into()),
            "agents": agents,
            "builtin_catalog": builtin_policy_catalog(),
            "mcp_tools": mcp_tools,
            "rules": rules,
            "pending_approvals": pending_approvals,
            "recent_audit": audit,
        })),
    )
        .into_response()
}

/// `POST /api/permissions/rules`: create or update a per-agent (`agent:<id>`) permission rule / grant.
pub async fn post_api_permission_rule(
    State(state): State<RuntimeApiState>,
    body: axum::body::Bytes,
) -> Response {
    let payload: PostPermissionRuleBody = match parse_json_body(&body) {
        Ok(v) => v,
        Err(resp) => return *resp,
    };
    if payload
        .id
        .as_deref()
        .is_some_and(|id| id.trim().starts_with("hard_deny."))
        || payload.matcher.trim().starts_with("hard_deny.")
    {
        return api_error(
            StatusCode::BAD_REQUEST,
            "locked_system_rule",
            "system Hard Deny circuit breakers are padlocked and cannot be overridden",
        );
    }
    let Some(scope) = PermissionScope::parse(&payload.scope) else {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_permission_scope",
            "scope must be `agent:<id>`",
        );
    };
    let Some(vector) = PermissionVector::parse(&payload.vector) else {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_permission_vector",
            "vector must be `shell`",
        );
    };
    if vector != PermissionVector::Shell {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_permission_vector",
            "Permissions only govern shell commands (`vector` must be `shell`)",
        );
    }
    let Some(effect) = PermissionEffect::parse(&payload.effect) else {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_permission_effect",
            "effect must be `allow`, `ask`, or `deny`",
        );
    };
    let raw_matcher = payload.matcher.trim();
    if raw_matcher.is_empty() {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_permission_matcher",
            "matcher is required",
        );
    }
    let matcher = super::shell_parser::normalize_cmd_matcher(raw_matcher);
    if matcher == super::shell_parser::READ_ONLY_SHELL_MATCHER && effect == PermissionEffect::Deny {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_permission_effect",
            "`@read-only` only supports `allow` or `ask`",
        );
    }
    let now_ms = unix_millis(state.clock().now());
    let expires_at_ms =
        payload
            .expires_at_ms
            .or_else(|| match payload.ttl.as_deref().map(str::trim) {
                Some("1h" | "thread_1h") => Some(now_ms.saturating_add(3_600_000)),
                Some("24h" | "thread_24h") => Some(now_ms.saturating_add(86_400_000)),
                _ => None,
            });
    let is_update = payload.id.as_deref().is_some_and(|s| !s.trim().is_empty());
    let new_rule = NewPermissionRule {
        scope,
        vector,
        matcher,
        effect,
        thread_id: payload.thread_id.filter(|s| !s.trim().is_empty()),
        expires_at_ms,
        source: "ui".into(),
        description: payload.description.filter(|s| !s.trim().is_empty()),
    };
    let rule_id = payload.id;
    let saved = state
        .call_store(move |store| {
            if let Some(aid) = new_rule.scope.agent_id() {
                let _ = store.get_agent(aid)?;
                let secrets = store.resolve_vault_secrets_for_agent(aid, &VaultKey::from_env())?;
                let redactor = VaultRedactor::new(&secrets);
                if !redactor.is_empty()
                    && redactor.redact_text(&new_rule.matcher) != new_rule.matcher
                {
                    return Err(crate::store::StoreError::BadRequest {
                        detail: "permission matcher must not contain raw Vault secret material"
                            .into(),
                    });
                }
            }
            store.save_permission_rule_with_outbox(rule_id.as_deref(), &new_rule, now_ms)
        })
        .await;

    let (rule, outbox) = match saved {
        Ok(v) => v,
        Err(err) => return store_error_response(err),
    };
    state.event_bus().publish_with_seq(outbox.seq, outbox.event);
    let code = if is_update {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    (
        code,
        Json(json!({
            "ok": true,
            "rule": rule,
        })),
    )
        .into_response()
}

/// `POST /api/permissions/rules/batch`: atomically upsert (`+` multi-line) or declaratively replace
/// (`Text` editor `Save`) an agent's permanent shell rules with line-numbered fail-closed validation.
pub async fn post_api_permission_rules_batch(
    State(state): State<RuntimeApiState>,
    body: axum::body::Bytes,
) -> Response {
    let payload: PostPermissionRulesBatchBody = match parse_json_body(&body) {
        Ok(v) => v,
        Err(resp) => return *resp,
    };
    let Some(scope) = PermissionScope::parse(&payload.scope) else {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_permission_scope",
            "scope must be `agent:<id>`",
        );
    };
    let Some(mode) = PermissionBatchMode::parse(&payload.mode) else {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_permission_batch_mode",
            "mode must be `upsert` or `replace`",
        );
    };
    let Some(default_effect) = PermissionEffect::parse(&payload.default_effect) else {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_permission_effect",
            "default_effect must be `allow`, `ask`, or `deny`",
        );
    };

    let parsed_lines = match parse_permission_rules_text(&payload.text, default_effect) {
        Ok(lines) => lines,
        Err(detail) => {
            return api_error(
                StatusCode::BAD_REQUEST,
                "invalid_permission_rules_batch",
                detail,
            );
        }
    };

    if mode == PermissionBatchMode::Upsert && parsed_lines.is_empty() {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_permission_matcher",
            "at least one rule is required",
        );
    }

    let first_matcher = parsed_lines.first().map(|l| l.matcher.clone());
    let applied_count = parsed_lines.len();
    let now_ms = unix_millis(state.clock().now());
    let scope_for_store = scope.clone();

    let saved = state
        .call_store(move |store| {
            if let Some(aid) = scope_for_store.agent_id() {
                let _ = store.get_agent(aid)?;
                let secrets = store.resolve_vault_secrets_for_agent(aid, &VaultKey::from_env())?;
                let redactor = VaultRedactor::new(&secrets);
                if !redactor.is_empty() {
                    for line in &parsed_lines {
                        if redactor.redact_text(&line.matcher) != line.matcher {
                            return Err(crate::store::StoreError::BadRequest {
                                detail: format!(
                                    "Line {}: permission matcher must not contain raw Vault secret material",
                                    line.line_number
                                ),
                            });
                        }
                    }
                }
            }
            let pairs: Vec<(String, PermissionEffect)> = parsed_lines
                .into_iter()
                .map(|l| (l.matcher, l.effect))
                .collect();
            store.apply_permission_rules_batch_with_outbox(&scope_for_store, mode, &pairs, now_ms)
        })
        .await;

    let (rules, outbox) = match saved {
        Ok(v) => v,
        Err(err) => return store_error_response(err),
    };
    state.event_bus().publish_with_seq(outbox.seq, outbox.event);

    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "mode": mode.as_str(),
            "applied_count": applied_count,
            "first_matcher": first_matcher,
            "rules": rules,
        })),
    )
        .into_response()
}

/// `DELETE /api/permissions/rules/:rule_id`: remove a custom rule or grant.
pub async fn delete_api_permission_rule(
    State(state): State<RuntimeApiState>,
    ApiPath(rule_id): ApiPath<String>,
) -> Response {
    let trimmed = rule_id.trim().to_string();
    if trimmed.is_empty() {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_rule_id",
            "rule id is required",
        );
    }
    if trimmed.starts_with("hard_deny.") {
        return api_error(
            StatusCode::BAD_REQUEST,
            "locked_system_rule",
            "system Hard Deny circuit breakers cannot be deleted",
        );
    }
    let deleted = state
        .call_store(move |store| store.delete_permission_rule_with_outbox(&trimmed))
        .await;
    match deleted {
        Ok(outbox) => {
            state.event_bus().publish_with_seq(outbox.seq, outbox.event);
            (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
        }
        Err(err) => store_error_response(err),
    }
}

/// `POST /api/permissions/evaluate`: live deterministic simulator sharing the exact `Gateway` engine.
pub async fn post_api_permissions_evaluate(
    State(state): State<RuntimeApiState>,
    body: axum::body::Bytes,
) -> Response {
    let payload: EvaluatePolicyBody = match parse_json_body(&body) {
        Ok(v) => v,
        Err(resp) => return *resp,
    };
    let agent_id = payload.agent_id.trim().to_string();
    let tool_name = payload.tool_name.trim().to_string();
    if agent_id.is_empty() || tool_name.is_empty() {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_evaluate_input",
            "`agent_id` and `tool_name` are required",
        );
    }
    let now_ms = unix_millis(state.clock().now());
    let thread_id = payload.thread_id.filter(|s| !s.trim().is_empty());
    let origin_id = payload.origin_agent_id.filter(|s| !s.trim().is_empty());

    let aid_for_store = agent_id.clone();
    let tid_for_store = thread_id.clone();
    let loaded = state
        .call_store(move |store| {
            let agent = store.get_agent(&aid_for_store)?;
            if let Some(tid) = tid_for_store.as_deref() {
                let _ = store.get_thread(tid)?;
            }
            if let Some(oid) = origin_id.as_deref() {
                let _ = store.get_agent(oid)?;
            }
            let rules = store.list_effective_rules_for_agent(&aid_for_store, now_ms)?;
            let secrets =
                store.resolve_vault_secrets_for_agent(&aid_for_store, &VaultKey::from_env())?;
            Ok((agent, rules, secrets))
        })
        .await;

    let (agent, rules, secrets) = match loaded {
        Ok(v) => v,
        Err(err) => return store_error_response(err),
    };
    let redactor = VaultRedactor::new(&secrets);

    let eval = evaluate_tool_call(&PolicyEvalInput {
        agent_id: &agent.id,
        thread_id: thread_id.as_deref(),
        now_ms,
        tool_name: &tool_name,
        arguments: &payload.arguments,
        rules: &rules,
    });
    let scrubbed = scrub_policy_evaluation(eval, &redactor);

    (StatusCode::OK, Json(scrubbed)).into_response()
}

fn parse_checkpoint_batch_context(
    checkpoint_json: &str,
) -> (Vec<PriorBatchToolSummary>, Vec<String>) {
    let Ok(val) = serde_json::from_str::<Value>(checkpoint_json) else {
        return (Vec::new(), Vec::new());
    };
    let prior: Vec<PriorBatchToolSummary> = val
        .get("prior_batch_tools")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let skipped: Vec<String> = val
        .get("skipped_batch_tools")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    (prior, skipped)
}

/// `POST /api/permissions/approvals/:approval_id/approve`: approve once, grant scoped rule, or Edit & Approve.
pub async fn post_api_approval_approve(
    State(state): State<RuntimeApiState>,
    ApiPath(approval_id): ApiPath<String>,
    body: axum::body::Bytes,
) -> Response {
    if state.is_shutting_down() {
        return api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "shutting_down",
            "runtime is shutting down",
        );
    }
    let payload: ApproveToolRequestBody = if body.is_empty() {
        ApproveToolRequestBody::default()
    } else {
        match parse_json_body(&body) {
            Ok(v) => v,
            Err(resp) => return *resp,
        }
    };
    let appr_id = approval_id.trim().to_string();
    if appr_id.is_empty() {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_approval_id",
            "approval id is required",
        );
    }

    let loaded = state
        .call_store({
            let appr_id = appr_id.clone();
            move |store| {
                let req = store.get_tool_approval_request(&appr_id)?;
                let agent = store.get_agent(&req.agent_id)?;
                let thread = store.get_thread(&req.thread_id)?;
                let secrets =
                    store.resolve_vault_secrets_for_agent(&req.agent_id, &VaultKey::from_env())?;
                Ok((req, agent, thread, secrets))
            }
        })
        .await;

    let (req, agent, thread, secrets) = match loaded {
        Ok(v) => v,
        Err(err) => return store_error_response(err),
    };

    if req.status != ToolApprovalStatus::Pending {
        return api_error(
            StatusCode::CONFLICT,
            "approval_not_pending",
            format!("approval request is already {}", req.status.as_str()),
        );
    }

    let base_args = serde_json::from_str::<Value>(&req.arguments_json)
        .unwrap_or_else(|_| Value::Object(serde_json::Map::new()));
    let (effective_args, is_edited) = if let Some(raw_cmd) = payload.edited_command {
        let trimmed = raw_cmd.trim();
        if trimmed.is_empty() {
            return api_error(
                StatusCode::BAD_REQUEST,
                "invalid_edited_command",
                "`edited_command` cannot be empty",
            );
        }
        let mut map = match base_args {
            Value::Object(m) => m,
            _ => serde_json::Map::new(),
        };
        if req.tool_name == crate::terminal::TERMINAL_TOOL_NAME {
            map.entry("action".to_string())
                .or_insert_with(|| Value::String("send".to_string()));
            map.insert("input".to_string(), Value::String(format!("{trimmed}\n")));
        } else {
            map.insert("command".to_string(), Value::String(trimmed.to_string()));
        }
        (Value::Object(map), true)
    } else if let Some(edited) = payload.edited_arguments {
        if !edited.is_object() {
            return api_error(
                StatusCode::BAD_REQUEST,
                "invalid_edited_arguments",
                "`edited_arguments` must be a JSON object",
            );
        }
        if req.tool_name == SHELL_EXEC_TOOL_NAME
            && edited
                .get("command")
                .and_then(Value::as_str)
                .is_none_or(|c| c.trim().is_empty())
        {
            return api_error(
                StatusCode::BAD_REQUEST,
                "invalid_edited_arguments",
                "`edited_arguments.command` must be a non-empty string",
            );
        }
        (edited, true)
    } else {
        (base_args, false)
    };

    // Re-validate against padlocked Hard Deny invariants even on human Edit & Approve!
    let now_ms = unix_millis(state.clock().now());
    let hard_check = evaluate_tool_call(&PolicyEvalInput {
        agent_id: &agent.id,
        thread_id: Some(&req.thread_id),
        now_ms,
        tool_name: &req.tool_name,
        arguments: &effective_args,
        rules: &[],
    });
    if hard_check.locked_system_rule && hard_check.effect == PermissionEffect::Deny {
        let redactor_err = VaultRedactor::new(&secrets);
        let safe_reason = if redactor_err.is_empty() {
            hard_check.reason
        } else {
            redactor_err.redact_text(&hard_check.reason)
        };
        return api_error(StatusCode::BAD_REQUEST, "hard_deny_violation", safe_reason);
    }

    const MAX_APPROVAL_MULTI_GRANTS: usize = 32;
    let redactor = VaultRedactor::new(&secrets);
    let raw_grants: Vec<ApprovalGrantBody> =
        payload.grant.into_iter().chain(payload.grants).collect();
    if raw_grants.len() > MAX_APPROVAL_MULTI_GRANTS {
        return api_error(
            StatusCode::BAD_REQUEST,
            "too_many_approval_grants",
            format!("at most {MAX_APPROVAL_MULTI_GRANTS} rules may be granted in one approval"),
        );
    }
    let mut grant_rules: Vec<NewPermissionRule> = Vec::with_capacity(raw_grants.len());
    let mut seen_grant_matchers: BTreeSet<String> = BTreeSet::new();
    for grant in raw_grants {
        let raw_matcher = grant.matcher.trim();
        if raw_matcher.is_empty() || raw_matcher.starts_with("hard_deny.") {
            return api_error(
                StatusCode::BAD_REQUEST,
                "invalid_permission_matcher",
                "grant matcher is invalid",
            );
        }
        let matcher = if req.vector == PermissionVector::Browser {
            if !is_safe_browser_grant_matcher(raw_matcher) {
                return api_error(
                    StatusCode::BAD_REQUEST,
                    "unsafe_grant_matcher",
                    "browser approval grants must target an explicit `browser_*` tool name",
                );
            }
            raw_matcher.to_string()
        } else {
            let m = super::shell_parser::normalize_cmd_matcher(raw_matcher);
            if !super::shell_parser::is_safe_one_click_grant_matcher(&m) {
                return api_error(
                    StatusCode::BAD_REQUEST,
                    "unsafe_grant_matcher",
                    "broad wildcard or generic interpreter grants must be configured explicitly in the Permissions console",
                );
            }
            m
        };
        if !redactor.is_empty() && redactor.redact_text(&matcher) != matcher {
            return api_error(
                StatusCode::BAD_REQUEST,
                "secret_in_matcher",
                "permission matcher must not contain raw Vault secret material",
            );
        }
        if !seen_grant_matchers.insert(matcher.clone()) {
            continue;
        }
        let (grant_tid, expires_at_ms) = match grant.ttl.as_deref().map(str::trim) {
            Some("thread_1h" | "1h") => (
                Some(req.thread_id.clone()),
                Some(now_ms.saturating_add(3_600_000)),
            ),
            Some("thread_24h") => (
                Some(req.thread_id.clone()),
                Some(now_ms.saturating_add(86_400_000)),
            ),
            Some("24h") => (None, Some(now_ms.saturating_add(86_400_000))),
            _ => (None, None),
        };
        let grant_vector = if req.vector == PermissionVector::Browser {
            PermissionVector::Browser
        } else {
            PermissionVector::Shell
        };
        grant_rules.push(NewPermissionRule {
            scope: PermissionScope::Agent(req.agent_id.clone()),
            vector: grant_vector,
            matcher,
            effect: PermissionEffect::Allow,
            thread_id: grant_tid,
            expires_at_ms,
            source: "approval_grant".into(),
            description: None,
        });
    }

    let scrubbed_args_value = if redactor.is_empty() {
        effective_args.clone()
    } else {
        redactor.redact_json_value(&effective_args)
    };
    let approved_args_scrubbed = scrubbed_args_value.to_string();
    let edited_json_scrubbed = is_edited.then(|| approved_args_scrubbed.clone());

    let resolution_status = if is_edited {
        ToolApprovalStatus::Edited
    } else {
        ToolApprovalStatus::Approved
    };
    let req_audit_seq = req.audit_seq;
    let appr_id_for_claim = appr_id.clone();

    let claimed = state
        .call_store(move |store| {
            store.resolve_tool_approval_and_rules_with_outbox(
                &appr_id_for_claim,
                resolution_status,
                edited_json_scrubbed.as_deref(),
                None,
                &grant_rules,
                now_ms,
            )
        })
        .await;

    let (updated_req, outboxes) = match claimed {
        Ok(v) => v,
        Err(crate::store::StoreError::BadRequest { detail })
            if detail == "approval_already_resolved" =>
        {
            return api_error(
                StatusCode::CONFLICT,
                "approval_not_pending",
                "approval request is already resolved",
            );
        }
        Err(err) => return store_error_response(err),
    };

    for outbox in outboxes {
        state.event_bus().publish_with_seq(outbox.seq, outbox.event);
    }
    state.routine_runtime().notify_wake();
    state.dream_runtime().notify_wake();

    if is_browser_mcp_bridge_checkpoint(&updated_req.checkpoint_json) {
        return (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "approval": updated_req,
                "queued_execution": false,
            })),
        )
            .into_response();
    }

    let (prior_batch_tools, skipped_batch_tools) =
        parse_checkpoint_batch_context(&updated_req.checkpoint_json);
    let is_dm_thread = thread.kind == ThreadKind::Agent;

    // Immediately transition Presence to `Presence::Tool(tool_name)` BEFORE returning `200 OK`
    // so the inline chat approval card vanishes in ~1 ms and hands off seamlessly to the live
    // tool activity indicator (`● <Agent> · shell_exec`) + Composer `Stop` button.
    let exec_scope = state
        .event_bus()
        .begin_execution(&updated_req.agent_id, Some(&updated_req.thread_id));
    exec_scope.publish(RuntimeEvent::ToolStart(ToolStart {
        call_id: updated_req.call_id.clone(),
        tool_name: updated_req.tool_name.clone(),
        arguments: scrubbed_args_value.clone(),
        agent_id: Some(updated_req.agent_id.clone()),
        thread_id: Some(updated_req.thread_id.clone()),
    }));

    let cancel_guard = state.acquire_tool_cancel_guard(
        Some(&updated_req.thread_id),
        &updated_req.agent_id,
        is_dm_thread,
    );
    let in_flight = state.lifecycle().begin_in_flight_work();
    let task_id = in_flight.task_id();
    let state_for_bg = state.clone();
    let state_for_abort = state.clone();
    let bg_req = updated_req.clone();
    let scrubbed_args_for_audit = scrubbed_args_value.clone();
    let join = tokio::spawn(async move {
        let _in_flight = in_flight;
        let mut preempt_watch = cancel_guard.preempt_watch();
        let exec_fut = execute_approved_tool_call(
            &state_for_bg,
            &bg_req.agent_id,
            Some(&bg_req.thread_id),
            bg_req.turn_id.as_deref(),
            req_audit_seq,
            &bg_req.call_id,
            &bg_req.tool_name,
            &effective_args,
            &scrubbed_args_for_audit,
            secrets,
            &redactor,
        );

        let outcome = tokio::select! {
            biased;
            _ = preempt_watch.wait() => None,
            res = exec_fut => Some(res),
        };

        let Some((exec_ok, exec_summary, audit_summary, archive_entry)) = outcome else {
            state_for_bg
                .terminal_manager()
                .abort_running_exec_runs_for_agent(&bg_req.agent_id);
            if let Some(seq) = req_audit_seq {
                let _ = state_for_bg
                    .call_store(move |store| {
                        store.finish_tool_audit(
                            seq,
                            ToolAuditOutcome::Interrupted,
                            Some(false),
                            Some("stopped_by_operator"),
                            None,
                        )
                    })
                    .await;
            }
            exec_scope.publish(RuntimeEvent::ToolEnd(ToolEnd {
                call_id: bg_req.call_id.clone(),
                ok: false,
                result: json!({ "error": "interrupted" }),
                agent_id: Some(bg_req.agent_id.clone()),
                thread_id: Some(bg_req.thread_id.clone()),
            }));
            drop(exec_scope);
            drop(cancel_guard);
            return;
        };

        if req_audit_seq.is_some() || archive_entry.is_some() {
            let audit_outcome = if exec_ok {
                ToolAuditOutcome::Executed
            } else {
                ToolAuditOutcome::Failed
            };
            let edited_args_for_audit = is_edited.then_some(scrubbed_args_for_audit);
            let _ = state_for_bg
                .call_store(move |store| {
                    if let Some(seq) = req_audit_seq {
                        store.finish_tool_audit_with_details(
                            seq,
                            audit_outcome,
                            Some(exec_ok),
                            None,
                            None,
                            Some(&audit_summary),
                            edited_args_for_audit.as_ref(),
                        )?;
                    }
                    if let Some(ref entry) = archive_entry {
                        let _ = store.record_tool_archive(entry);
                    }
                    Ok(())
                })
                .await;
        }

        exec_scope.publish(RuntimeEvent::ToolEnd(ToolEnd {
            call_id: bg_req.call_id.clone(),
            ok: exec_ok,
            result: json!({ "ok": exec_ok }),
            agent_id: Some(bg_req.agent_id.clone()),
            thread_id: Some(bg_req.thread_id.clone()),
        }));

        // Release `cancel_guard` BEFORE invoking `submit_system_continuation_turn` so DM
        // continuation immediately acquires the DM thread turn slot without contending with itself,
        // while holding `exec_scope` across turn start so `Presence::Thinking` hands off without
        // flickering to `Presence::Idle`.
        drop(cancel_guard);

        let msg = PermissionResumeAction::Approved {
            call_id: bg_req.call_id,
            tool_name: bg_req.tool_name,
            approved_args: approved_args_scrubbed,
            was_edited: is_edited,
            ok: exec_ok,
            output_summary: exec_summary,
            prior_batch_tools,
            skipped_batch_tools,
        }
        .continuation_message();
        crate::turns::submit_system_continuation_turn(
            &state_for_bg,
            &bg_req.thread_id,
            &bg_req.agent_id,
            msg,
        )
        .await;
        drop(exec_scope);
    });
    state_for_abort
        .lifecycle()
        .register_abort_handle_for_task(task_id, join.abort_handle());

    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "approval": updated_req,
            "queued_execution": true,
        })),
    )
        .into_response()
}

/// `POST /api/permissions/approvals/:approval_id/reject`: reject with optional steering note or Deny rule.
pub async fn post_api_approval_reject(
    State(state): State<RuntimeApiState>,
    ApiPath(approval_id): ApiPath<String>,
    body: axum::body::Bytes,
) -> Response {
    if state.is_shutting_down() {
        return api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "shutting_down",
            "runtime is shutting down",
        );
    }
    let payload: RejectToolRequestBody = if body.is_empty() {
        RejectToolRequestBody::default()
    } else {
        match parse_json_body(&body) {
            Ok(v) => v,
            Err(resp) => return *resp,
        }
    };
    let appr_id = approval_id.trim().to_string();
    if appr_id.is_empty() {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_approval_id",
            "approval id is required",
        );
    }
    let raw_steer_note = payload
        .steer_note
        .map(|s| s.trim().chars().take(1_000).collect::<String>())
        .filter(|s| !s.is_empty());
    let raw_deny_matcher = payload
        .deny_matcher
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if raw_deny_matcher
        .as_deref()
        .is_some_and(|m| m.starts_with("hard_deny."))
    {
        return api_error(
            StatusCode::BAD_REQUEST,
            "locked_system_rule",
            "system Hard Deny circuit breakers are padlocked",
        );
    }
    let now_ms = unix_millis(state.clock().now());

    let committed = state
        .call_store(move |store| {
            let existing = store.get_tool_approval_request(&appr_id)?;
            let secrets =
                store.resolve_vault_secrets_for_agent(&existing.agent_id, &VaultKey::from_env())?;
            let redactor = VaultRedactor::new(&secrets);
            let scrubbed_steer = raw_steer_note.as_deref().map(|note| {
                if redactor.is_empty() {
                    note.to_string()
                } else {
                    redactor.redact_text(note)
                }
            });
            let optional_deny_rule = match raw_deny_matcher {
                Some(raw_m) => {
                    let (rule_vector, matcher) = if existing.vector == PermissionVector::Browser {
                        (PermissionVector::Browser, raw_m)
                    } else {
                        (
                            PermissionVector::Shell,
                            super::shell_parser::normalize_cmd_matcher(&raw_m),
                        )
                    };
                    if !redactor.is_empty() && redactor.redact_text(&matcher) != matcher {
                        return Err(crate::store::StoreError::BadRequest {
                            detail: "permission matcher must not contain raw Vault secret material"
                                .into(),
                        });
                    }
                    Some(NewPermissionRule {
                        scope: PermissionScope::Agent(existing.agent_id.clone()),
                        vector: rule_vector,
                        matcher,
                        effect: PermissionEffect::Deny,
                        thread_id: None,
                        expires_at_ms: None,
                        source: "approval_reject".into(),
                        description: None,
                    })
                }
                None => None,
            };
            let (updated, outboxes) = store.resolve_tool_approval_and_optional_rule_with_outbox(
                &appr_id,
                ToolApprovalStatus::Rejected,
                None,
                scrubbed_steer.as_deref(),
                optional_deny_rule.as_ref(),
                now_ms,
            )?;
            if let Some(seq) = updated.audit_seq {
                let reason = scrubbed_steer.as_deref().unwrap_or("rejected_by_operator");
                let summary = format!("rejected by operator: {reason}");
                let _ = store.finish_tool_audit_with_details(
                    seq,
                    ToolAuditOutcome::RejectedByUser,
                    Some(false),
                    Some(reason),
                    None,
                    Some(&summary),
                    None,
                );
            }
            Ok((updated, scrubbed_steer, outboxes))
        })
        .await;

    let (updated_req, scrubbed_steer_note, outboxes) = match committed {
        Ok(v) => v,
        Err(crate::store::StoreError::BadRequest { detail })
            if detail == "approval_already_resolved" =>
        {
            return api_error(
                StatusCode::CONFLICT,
                "approval_not_pending",
                "approval request is already resolved",
            );
        }
        Err(err) => return store_error_response(err),
    };

    for outbox in outboxes {
        state.event_bus().publish_with_seq(outbox.seq, outbox.event);
    }
    state.routine_runtime().notify_wake();
    state.dream_runtime().notify_wake();

    if is_browser_mcp_bridge_checkpoint(&updated_req.checkpoint_json) {
        return (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "approval": updated_req,
            })),
        )
            .into_response();
    }

    let (prior_batch_tools, skipped_batch_tools) =
        parse_checkpoint_batch_context(&updated_req.checkpoint_json);
    spawn_permission_resume_turn(
        state.clone(),
        updated_req.thread_id.clone(),
        updated_req.agent_id.clone(),
        PermissionResumeAction::Rejected {
            tool_name: updated_req.tool_name.clone(),
            steer_note: scrubbed_steer_note,
            prior_batch_tools,
            skipped_batch_tools,
        },
    );

    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "approval": updated_req,
        })),
    )
        .into_response()
}

#[allow(clippy::too_many_arguments)]
async fn execute_approved_tool_call(
    state: &RuntimeApiState,
    agent_id: &str,
    thread_id: Option<&str>,
    turn_id: Option<&str>,
    audit_seq: Option<u64>,
    call_id: &str,
    tool_name: &str,
    arguments: &Value,
    scrubbed_arguments: &Value,
    secrets: Vec<crate::vault::ResolvedVaultSecret>,
    redactor: &VaultRedactor,
) -> (bool, String, String, Option<crate::store::NewToolArchive>) {
    let _permit = state.tool_call_permits().clone().acquire_owned().await.ok();
    let timeout_secs = state
        .turn_limits()
        .agent_tool_time_budget_secs
        .get()
        .max(30);
    let inner_fut = async {
        let request = ToolCallRequest {
            call_id: call_id.to_string(),
            tool_name: tool_name.to_string(),
            arguments: arguments.clone(),
        };
        let decision = Some(ToolDecision {
            allowed: true,
            audit_token: "audit-approved-by-operator".into(),
        });
        let shell_cfg = state.shell_exec_config_for_agent(agent_id).await;
        let shell_cfg_ref = shell_cfg.as_deref();

        if tool_name == SHELL_EXEC_TOOL_NAME {
            let mut gw = Gateway::new()
                .with_terminal_manager(Arc::clone(state.terminal_manager()))
                .with_vault_secrets(secrets);
            let _ = gw
                .handle_shell_exec_call(request, agent_id, decision, shell_cfg_ref, None)
                .await;
            (
                gw.last_tool_end_ok().unwrap_or(false),
                gw.last_tool_end_result_json(),
                gw.last_shell_archive().cloned(),
            )
        } else if tool_name == crate::terminal::TERMINAL_TOOL_NAME {
            let mut gw = Gateway::new()
                .with_terminal_manager(Arc::clone(state.terminal_manager()))
                .with_vault_secrets(secrets);
            let _ = gw
                .handle_terminal_tool_call(request, agent_id, decision, shell_cfg_ref)
                .await;
            (
                gw.last_tool_end_ok().unwrap_or(false),
                gw.last_tool_end_result_json(),
                None,
            )
        } else if crate::workspace_tools::is_workspace_tool_name(tool_name) {
            let mut gw = Gateway::new()
                .with_workspace_tools()
                .with_vault_secrets(secrets);
            if let Ok(sqlite) = state.sqlite_service() {
                gw = gw.with_permission_context(crate::gateway::TurnPermissionContext {
                    sqlite: Some(sqlite),
                    agent_id: agent_id.to_string(),
                    thread_id: thread_id.map(str::to_string),
                    turn_id: turn_id.map(str::to_string),
                    routine_id: None,
                    routine_title: None,
                    now_ms: unix_millis(state.clock().now()),
                    origin_agent_id: None,
                    origin_agent_name: None,
                    rules: Vec::new(),
                    prior_batch_tools: Vec::new(),
                    remaining_batch_tools: Vec::new(),
                });
            }
            let _ = gw
                .handle_workspace_tool_call(request, agent_id, decision, shell_cfg_ref)
                .await;
            (
                gw.last_tool_end_ok().unwrap_or(false),
                gw.last_tool_end_result_json(),
                None,
            )
        } else if crate::routines::is_routine_tool_name(tool_name) {
            let handler = crate::routines::build_routine_tool_handler(state.clone());
            let (ok, val) = handler(
                agent_id.to_string(),
                thread_id.map(str::to_string),
                tool_name.to_string(),
                arguments.clone(),
            )
            .await;
            (ok, val, None)
        } else if let Some(client) = state.mcp_transport_client() {
            if crate::browser_tabs::is_agent_scoped_browser_tool(tool_name)
                && let Some(cfg) = shell_cfg_ref
            {
                let ws_root = cfg.workspace_root().to_path_buf();
                let ws_id = cfg.workspace_identity();
                let aid = agent_id.to_string();
                let _ = tokio::task::spawn_blocking(move || {
                    crate::shell_exec::ensure_agent_workspace_dir_sync(&ws_root, ws_id, &aid)
                })
                .await;
            }
            let mut gw = Gateway::new().with_vault_secrets(secrets);
            let mut live = None;
            let _ = gw
                .handle_shared_mcp_tool_call_for_agent_with_live(
                    request,
                    Some(agent_id),
                    client,
                    decision,
                    None,
                    None,
                    &mut live,
                )
                .await;
            (
                gw.last_tool_end_ok().unwrap_or(false),
                gw.last_tool_end_result_json(),
                None,
            )
        } else {
            (
                false,
                json!({ "error": "tool_executor_unavailable", "tool_name": tool_name }),
                None,
            )
        }
    };

    let (ok, raw_val, shell_archive) =
        match tokio::time::timeout(Duration::from_secs(timeout_secs), inner_fut).await {
            Ok(triple) => triple,
            Err(_) => {
                state
                    .terminal_manager()
                    .abort_running_exec_runs_for_agent(agent_id);
                (
                    false,
                    json!({ "error": "approved_tool_timed_out", "timeout_secs": timeout_secs }),
                    None,
                )
            }
        };

    let bounded =
        crate::tool_context_ledger::format_bounded_approved_tool_result(&raw_val, redactor);
    let audit_summary = crate::tool_context_ledger::summarize_tool_execution_for_audit(
        tool_name,
        scrubbed_arguments,
        ok,
        &raw_val,
        redactor,
    );
    let shell_arch_tuple =
        shell_archive.map(|s| (s.raw_output, s.truncated, s.exit_code, s.timed_out));
    let archive_entry = crate::tool_context_ledger::build_tool_archive_entry(
        thread_id,
        turn_id,
        agent_id,
        call_id,
        tool_name,
        arguments,
        ok,
        false,
        &raw_val,
        shell_arch_tuple.as_ref(),
        redactor,
    )
    .map(|mut entry| {
        entry.audit_seq = audit_seq;
        entry
    });
    (ok, bounded, audit_summary, archive_entry)
}

fn is_browser_mcp_bridge_checkpoint(checkpoint_json: &str) -> bool {
    serde_json::from_str::<Value>(checkpoint_json)
        .ok()
        .and_then(|v| v.get("browser_mcp_bridge").and_then(Value::as_bool))
        == Some(true)
}

fn is_safe_browser_grant_matcher(matcher: &str) -> bool {
    let trimmed = matcher.trim();
    trimmed.starts_with("browser_")
        && trimmed != "browser_tabs"
        && trimmed.len() <= 64
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

#[derive(Debug, Clone)]
enum PermissionResumeAction {
    Approved {
        call_id: String,
        tool_name: String,
        approved_args: String,
        was_edited: bool,
        ok: bool,
        output_summary: String,
        prior_batch_tools: Vec<PriorBatchToolSummary>,
        skipped_batch_tools: Vec<String>,
    },
    Rejected {
        tool_name: String,
        steer_note: Option<String>,
        prior_batch_tools: Vec<PriorBatchToolSummary>,
        skipped_batch_tools: Vec<String>,
    },
}

fn format_batch_context_note(prior: &[PriorBatchToolSummary], skipped: &[String]) -> String {
    let mut parts = Vec::new();
    if !prior.is_empty() {
        let items: Vec<String> = prior
            .iter()
            .map(|p| {
                let st = if p.ok { "ok" } else { "failed" };
                format!("`{}` ({st}: {})", p.tool_name, p.summary)
            })
            .collect();
        parts.push(format!(
            " Earlier tools in the same batch ALREADY ran before the approval pause ({}) — do NOT re-execute them blindly.",
            items.join(", ")
        ));
    }
    if !skipped.is_empty() {
        let names: Vec<String> = skipped.iter().map(|n| format!("`{n}`")).collect();
        parts.push(format!(
            " Trailing tool calls from that batch were not executed during the pause ({}) — invoke them now if still needed.",
            names.join(", ")
        ));
    }
    parts.concat()
}

impl PermissionResumeAction {
    fn continuation_message(&self) -> String {
        match self {
            Self::Approved {
                call_id,
                tool_name,
                approved_args,
                was_edited,
                ok,
                output_summary,
                prior_batch_tools,
                skipped_batch_tools,
            } => {
                let batch_note = format_batch_context_note(prior_batch_tools, skipped_batch_tools);
                let status_label = if *ok { "succeeded" } else { "failed" };
                if *was_edited {
                    format!(
                        "[Permissions: operator edited `{tool_name}` (call_id=\"{call_id}\", full output archived in tool_archives) arguments to {approved_args} and approved execution. Execution {status_label}: {output_summary}.{batch_note} Record any discovered ground-truth values with `update_plan` (`source_call_id: \"{call_id}\"`) or call `read_tool_archive` if output was truncated. Continue the task from this result without repeating the executed command; if another command is needed next, invoke `{tool_name}` via a real tool call (never write pause text in your reply).]"
                    )
                } else {
                    format!(
                        "[Permissions: operator approved `{tool_name}` (call_id=\"{call_id}\", full output archived in tool_archives) with arguments {approved_args}. Execution {status_label}: {output_summary}.{batch_note} Record any discovered ground-truth values with `update_plan` (`source_call_id: \"{call_id}\"`) or call `read_tool_archive` if output was truncated. Continue the task from this result without repeating the executed command; if another command is needed next, invoke `{tool_name}` via a real tool call (never write pause text in your reply).]"
                    )
                }
            }
            Self::Rejected {
                tool_name,
                steer_note,
                prior_batch_tools,
                skipped_batch_tools,
            } => {
                let batch_note = format_batch_context_note(prior_batch_tools, skipped_batch_tools);
                match steer_note {
                    Some(note) => format!(
                        "[Permissions: `{tool_name}` was rejected by the operator. Operator guidance: \"{note}\".{batch_note} Adjust your approach accordingly.]"
                    ),
                    None => format!(
                        "[Permissions: `{tool_name}` was rejected by the operator.{batch_note} Do not retry this exact call; choose a safer alternative or ask the user.]"
                    ),
                }
            }
        }
    }
}

fn spawn_permission_resume_turn(
    state: RuntimeApiState,
    thread_id: String,
    agent_id: String,
    action: PermissionResumeAction,
) {
    if state.is_shutting_down() {
        return;
    }
    let in_flight = state.lifecycle().begin_in_flight_work();
    let task_id = in_flight.task_id();
    let state_for_abort = state.clone();
    let join = tokio::spawn(async move {
        let _in_flight = in_flight;
        let msg = action.continuation_message();
        crate::turns::submit_system_continuation_turn(&state, &thread_id, &agent_id, msg).await;
    });
    state_for_abort
        .lifecycle()
        .register_abort_handle_for_task(task_id, join.abort_handle());
}

#[derive(Debug, Default, Deserialize)]
pub struct GetWorkspaceJournalQuery {
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevertWorkspaceEditBody {
    #[serde(default)]
    pub expected_rev: Option<String>,
}

/// `GET /api/agents/:agent_id/workspace/journal`: list recent `VaultRedactor`-scrubbed workspace edit entries.
pub async fn get_api_workspace_journal(
    State(state): State<RuntimeApiState>,
    ApiPath(agent_id): ApiPath<String>,
    Query(query): Query<GetWorkspaceJournalQuery>,
) -> Response {
    let aid = agent_id.trim().to_string();
    if crate::shell_exec::AgentWorkdir::parse(&aid).is_none() {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_agent_id",
            "invalid agent id",
        );
    }
    let tid = query
        .thread_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let limit = query.limit.unwrap_or(50).clamp(1, 200);

    let res = state
        .call_store(move |store| {
            let _ = store.get_agent(&aid)?;
            let secrets = store.resolve_vault_secrets_for_agent(&aid, &VaultKey::from_env())?;
            let rows = store.list_workspace_edit_journal(Some(&aid), tid.as_deref(), limit)?;
            Ok((rows, secrets))
        })
        .await;

    let (rows, secrets) = match res {
        Ok(pair) => pair,
        Err(err) => return store_error_response(err),
    };
    let redactor = VaultRedactor::new(&secrets);

    let entries: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            let (before_scrubbed, late_secret_in_before) = match r.before_content.as_deref() {
                Some(b) if !redactor.is_empty() => {
                    let red = redactor.redact_text(b);
                    let changed = red != b;
                    (Some(red), changed)
                }
                Some(b) => (Some(b.to_string()), false),
                None => (None, false),
            };
            let after_scrubbed = match r.after_content.as_deref() {
                Some(a) if !redactor.is_empty() => Some(redactor.redact_text(a)),
                Some(a) => Some(a.to_string()),
                None => None,
            };
            let diff_preview = crate::workspace_tools::format_compact_diff_preview(
                before_scrubbed.as_deref(),
                after_scrubbed.as_deref(),
                36,
            );
            json!({
                "id": r.id,
                "turn_id": r.turn_id,
                "thread_id": r.thread_id,
                "call_id": r.call_id,
                "agent_id": r.agent_id,
                "tool_name": r.tool_name,
                "path": r.path,
                "existed_before": r.existed_before,
                "added_lines": r.added_lines,
                "removed_lines": r.removed_lines,
                "after_rev": r.after_rev,
                "reversible": r.reversible && !late_secret_in_before,
                "reverted_at_ms": r.reverted_at_ms,
                "created_at_ms": r.created_at_ms,
                "diff_preview": diff_preview,
            })
        })
        .collect();

    (StatusCode::OK, Json(json!({ "entries": entries }))).into_response()
}

/// `GET /api/agents/:agent_id/workspace/journal/:entry_id`: fetch one `VaultRedactor`-scrubbed
/// workspace edit entry with full structured hunks and expandable gaps.
pub async fn get_api_workspace_journal_entry(
    State(state): State<RuntimeApiState>,
    ApiPath((agent_id, entry_id)): ApiPath<(String, String)>,
) -> Response {
    let aid = agent_id.trim().to_string();
    let eid = entry_id.trim().to_string();
    if crate::shell_exec::AgentWorkdir::parse(&aid).is_none() || eid.is_empty() {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "valid agent_id and entry_id are required",
        );
    }

    let aid_lookup = aid.clone();
    let eid_lookup = eid.clone();
    let res = state
        .call_store(move |store| {
            let _ = store.get_agent(&aid_lookup)?;
            let secrets =
                store.resolve_vault_secrets_for_agent(&aid_lookup, &VaultKey::from_env())?;
            let row = store.get_workspace_edit_journal_entry(&eid_lookup)?;
            if row.agent_id != aid_lookup {
                return Err(crate::store::StoreError::NotFound {
                    entity: format!("workspace_edit:{eid_lookup}"),
                });
            }
            Ok((row, secrets))
        })
        .await;

    let (row, secrets) = match res {
        Ok(pair) => pair,
        Err(err) => return store_error_response(err),
    };
    let redactor = VaultRedactor::new(&secrets);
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
    let diff = krewos_web::diff::compute_full_diff(
        before_scrubbed.as_deref(),
        after_scrubbed.as_deref(),
        row.existed_before,
    );
    let diff_preview = crate::workspace_tools::format_compact_diff_preview(
        before_scrubbed.as_deref(),
        after_scrubbed.as_deref(),
        krewos_web::diff::INLINE_DIFF_MAX_LINES,
    );

    (
        StatusCode::OK,
        Json(json!({
            "entry": {
                "id": row.id,
                "turn_id": row.turn_id,
                "thread_id": row.thread_id,
                "call_id": row.call_id,
                "agent_id": row.agent_id,
                "tool_name": row.tool_name,
                "path": row.path,
                "existed_before": row.existed_before,
                "operation": if !row.existed_before { "created" } else { "modified" },
                "added_lines": row.added_lines,
                "removed_lines": row.removed_lines,
                "after_rev": row.after_rev,
                "reversible": row.reversible && !late_secret_in_before,
                "reverted_at_ms": row.reverted_at_ms,
                "created_at_ms": row.created_at_ms,
                "diff_preview": diff_preview,
                "diff": diff,
            }
        })),
    )
        .into_response()
}

/// Load a `VaultRedactor`-scrubbed [`krewos_web::diff::DiffModalModel`] for `GET /ui/diff`.
pub async fn load_diff_modal_model(
    state: &RuntimeApiState,
    agent_id: &str,
    entry_id: &str,
) -> krewos_web::diff::DiffModalModel {
    let aid = agent_id.trim().to_string();
    let eid = entry_id.trim().to_string();
    if crate::shell_exec::AgentWorkdir::parse(&aid).is_none() || eid.is_empty() {
        return krewos_web::diff::DiffModalModel {
            error: Some("Invalid diff request.".to_string()),
            ..Default::default()
        };
    }

    let aid_lookup = aid.clone();
    let eid_lookup = eid.clone();
    let res = state
        .call_store(move |store| {
            let _ = store.get_agent(&aid_lookup)?;
            let secrets =
                store.resolve_vault_secrets_for_agent(&aid_lookup, &VaultKey::from_env())?;
            let row = store.get_workspace_edit_journal_entry(&eid_lookup)?;
            if row.agent_id != aid_lookup {
                return Err(crate::store::StoreError::NotFound {
                    entity: format!("workspace_edit:{eid_lookup}"),
                });
            }
            Ok((row, secrets))
        })
        .await;

    let (row, secrets) = match res {
        Ok(pair) => pair,
        Err(_) => {
            return krewos_web::diff::DiffModalModel {
                error: Some("Diff entry not found or unavailable.".to_string()),
                ..Default::default()
            };
        }
    };

    let redactor = VaultRedactor::new(&secrets);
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
    let diff = krewos_web::diff::compute_full_diff(
        before_scrubbed.as_deref(),
        after_scrubbed.as_deref(),
        row.existed_before,
    );

    krewos_web::diff::DiffModalModel {
        entry_id: row.id,
        agent_id: row.agent_id,
        path: row.path,
        operation: if !row.existed_before {
            "created".to_string()
        } else {
            "modified".to_string()
        },
        added_lines: row.added_lines,
        removed_lines: row.removed_lines,
        after_rev: row.after_rev,
        reversible: row.reversible && !late_secret_in_before,
        reverted: row.reverted_at_ms.is_some(),
        diff: Some(diff),
        error: None,
    }
}

/// `POST /api/agents/:agent_id/workspace/revert/:entry_id`: atomically restore prior file content (or unlink newly created file) guarded by `after_rev`.
pub async fn post_api_workspace_revert(
    State(state): State<RuntimeApiState>,
    ApiPath((agent_id, entry_id)): ApiPath<(String, String)>,
    body: axum::body::Bytes,
) -> Response {
    let payload: RevertWorkspaceEditBody = if body.is_empty() {
        RevertWorkspaceEditBody::default()
    } else {
        match parse_json_body(&body) {
            Ok(v) => v,
            Err(resp) => return *resp,
        }
    };
    let aid = agent_id.trim().to_string();
    let eid = entry_id.trim().to_string();
    if crate::shell_exec::AgentWorkdir::parse(&aid).is_none() || eid.is_empty() {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "valid agent_id and entry_id are required",
        );
    }

    let Some(shell_cfg) = state.shell_exec_config_for_agent(&aid).await else {
        return api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "workspace_disabled",
            "workspace shell configuration is disabled",
        );
    };

    let aid_lookup = aid.clone();
    let eid_lookup = eid.clone();
    let entry_res = state
        .call_store(move |store| {
            let _ = store.get_agent(&aid_lookup)?;
            let secrets =
                store.resolve_vault_secrets_for_agent(&aid_lookup, &VaultKey::from_env())?;
            let row = store.get_workspace_edit_journal_entry(&eid_lookup)?;
            if row.agent_id != aid_lookup {
                return Err(crate::store::StoreError::NotFound {
                    entity: format!("workspace_edit:{eid_lookup}"),
                });
            }
            Ok((row, secrets))
        })
        .await;

    let (entry, secrets) = match entry_res {
        Ok(pair) => pair,
        Err(err) => return store_error_response(err),
    };

    let redactor = VaultRedactor::new(&secrets);
    if !redactor.is_empty()
        && let Some(ref before) = entry.before_content
        && redactor.redact_text(before) != *before
    {
        return api_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "edit_not_reversible",
            "This workspace edit cannot be automatically reverted because its snapshot intersects Vault secret material.",
        );
    }

    let secret_paths: BTreeSet<String> = secrets
        .iter()
        .filter_map(|s| s.target_path.clone())
        .collect();

    let revert_res = crate::workspace_tools::revert_workspace_journal_entry_on_disk(
        &shell_cfg,
        &aid,
        &entry,
        payload.expected_rev.as_deref(),
        &secret_paths,
    )
    .await;

    let restored_rev = match revert_res {
        Ok(rev) => rev,
        Err(crate::workspace_tools::WorkspaceRevertError::AlreadyReverted) => {
            return api_error(
                StatusCode::CONFLICT,
                "edit_already_reverted",
                "This workspace edit has already been reverted.",
            );
        }
        Err(crate::workspace_tools::WorkspaceRevertError::NotReversible) => {
            return api_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "edit_not_reversible",
                "This workspace edit cannot be automatically reverted (e.g. file contained a redacted Vault secret or exceeded snapshot limits).",
            );
        }
        Err(crate::workspace_tools::WorkspaceRevertError::ConflictRevMismatch {
            expected_rev,
            actual_rev,
        }) => {
            return (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": "file_modified_since_edit",
                    "detail": "File has been modified on disk since this edit; refusing to overwrite newer changes.",
                    "expected_rev": expected_rev,
                    "actual_rev": actual_rev,
                })),
            )
                .into_response();
        }
        Err(crate::workspace_tools::WorkspaceRevertError::InvalidAgent) => {
            return api_error(
                StatusCode::BAD_REQUEST,
                "invalid_agent_id",
                "invalid agent id",
            );
        }
        Err(crate::workspace_tools::WorkspaceRevertError::InvalidPath(detail)) => {
            return api_error(StatusCode::BAD_REQUEST, "invalid_path", &detail);
        }
        Err(crate::workspace_tools::WorkspaceRevertError::Io(detail)) => {
            return api_error(StatusCode::INTERNAL_SERVER_ERROR, "workspace_io", &detail);
        }
    };

    let now_ms = unix_millis(state.clock().now());
    let eid_mark = eid.clone();
    let updated_res = state
        .call_store(move |store| store.mark_workspace_edit_reverted_with_outbox(&eid_mark, now_ms))
        .await;

    let (updated, outbox) = match updated_res {
        Ok(pair) => pair,
        Err(crate::store::StoreError::BadRequest { detail })
            if detail == "edit_already_reverted" =>
        {
            return api_error(
                StatusCode::CONFLICT,
                "edit_already_reverted",
                "This workspace edit has already been reverted.",
            );
        }
        Err(err) => return store_error_response(err),
    };

    state.event_bus().publish_with_seq(outbox.seq, outbox.event);

    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "entry": {
                "id": updated.id,
                "path": updated.path,
                "existed_before": updated.existed_before,
                "reverted_at_ms": updated.reverted_at_ms,
            },
            "restored_rev": restored_rev,
            "deleted_created_file": !updated.existed_before,
        })),
    )
        .into_response()
}

fn simulator_shell_arguments(raw_input: &str) -> Value {
    let trimmed = raw_input.trim();
    if trimmed.starts_with('{')
        && let Ok(val) = serde_json::from_str::<Value>(trimmed)
        && val.is_object()
    {
        return val;
    }
    json!({ "command": trimmed })
}

fn rule_expiry_badge(expires_at_ms: Option<i64>, now_ms: i64) -> Option<String> {
    expires_at_ms.map(|exp| {
        let rem_mins = (exp.saturating_sub(now_ms) / 60_000).max(1);
        format!("{rem_mins}m grant")
    })
}

fn is_permanent_root_wildcard(rule: &super::PermissionRuleRow) -> bool {
    rule.matcher == "*" && rule.thread_id.is_none() && rule.expires_at_ms.is_none()
}

fn is_permanent_read_only_rule(rule: &super::PermissionRuleRow) -> bool {
    rule.matcher == super::shell_parser::READ_ONLY_SHELL_MATCHER
        && rule.thread_id.is_none()
        && rule.expires_at_ms.is_none()
}

fn build_console_rule_rows(
    agent_rules: &[super::PermissionRuleRow],
    now_ms: i64,
) -> Vec<krewos_web::permissions::PermissionRuleRowView> {
    use krewos_web::permissions::PermissionRuleRowView;

    let mut rows = Vec::new();
    for r in agent_rules {
        if !is_permanent_root_wildcard(r) && !is_permanent_read_only_rule(r) {
            rows.push(PermissionRuleRowView {
                id: Some(r.id.clone()),
                matcher: r.matcher.clone(),
                decision: r.effect.as_str().to_string(),
                is_root_wildcard: false,
                badge_label: rule_expiry_badge(r.expires_at_ms, now_ms),
            });
        }
    }
    if let Some(ro) = agent_rules.iter().find(|r| is_permanent_read_only_rule(r)) {
        rows.push(PermissionRuleRowView {
            id: Some(ro.id.clone()),
            matcher: super::shell_parser::READ_ONLY_SHELL_MATCHER.to_string(),
            decision: ro.effect.as_str().to_string(),
            is_root_wildcard: false,
            badge_label: None,
        });
    } else {
        rows.push(PermissionRuleRowView::read_only_default());
    }
    if let Some(root) = agent_rules.iter().find(|r| is_permanent_root_wildcard(r)) {
        rows.push(PermissionRuleRowView {
            id: Some(root.id.clone()),
            matcher: "*".to_string(),
            decision: root.effect.as_str().to_string(),
            is_root_wildcard: true,
            badge_label: None,
        });
    } else {
        rows.push(PermissionRuleRowView::default());
    }
    rows
}

/// Build [`krewos_web::permissions::PermissionsConsoleModel`] for `GET /ui/permissions`.
pub(crate) async fn load_permissions_console_model(
    state: &RuntimeApiState,
    bootstrap: &krewos_web::bootstrap::ShellBootstrap,
    requested_scope: &str,
    _sim_tool: Option<&str>,
    sim_input: Option<&str>,
    notice: Option<String>,
) -> krewos_web::permissions::PermissionsConsoleModel {
    use krewos_web::permissions::{
        PermissionsConsoleModel, PermissionsSimResultView, PermissionsSimulatorView,
    };

    let base = PermissionsConsoleModel::from_bootstrap(bootstrap);
    let active_scope = match PermissionScope::parse(requested_scope) {
        Some(PermissionScope::Agent(id)) if bootstrap.agent(&id).is_some() => format!("agent:{id}"),
        _ => base.active_scope.clone(),
    };
    let Some(scope_obj) = PermissionScope::parse(&active_scope) else {
        return PermissionsConsoleModel { notice, ..base };
    };
    let PermissionScope::Agent(ref active_agent_id) = scope_obj;
    let aid_for_store = active_agent_id.clone();
    let scope_for_store = scope_obj.clone();
    let sim_raw_input = sim_input.unwrap_or("").to_string();
    let now_ms = unix_millis(state.clock().now());

    let loaded = state
        .call_store(move |store| {
            let target_agent = store.get_agent(&aid_for_store).ok();
            let agent_rules: Vec<_> = store
                .list_permission_rules(Some(&scope_for_store), Some(now_ms))
                .unwrap_or_default()
                .into_iter()
                .filter(|r| r.vector == PermissionVector::Shell)
                .collect();
            let eval_rules: Vec<_> = store
                .list_effective_rules_for_agent(&aid_for_store, now_ms)
                .unwrap_or_default()
                .into_iter()
                .filter(|r| r.vector == PermissionVector::Shell)
                .collect();
            let secrets = match target_agent.as_ref() {
                Some(a) => store.resolve_vault_secrets_for_agent(&a.id, &VaultKey::from_env())?,
                None => Vec::new(),
            };
            let dm_thread = target_agent
                .as_ref()
                .and_then(|a| store.agent_dm_thread(&a.id).ok().flatten());
            Ok((target_agent, dm_thread, agent_rules, eval_rules, secrets))
        })
        .await;

    let Ok((target_agent, dm_thread, agent_rules, eval_rules, secrets)) = loaded else {
        return PermissionsConsoleModel {
            active_scope,
            notice: notice.or_else(|| Some("Vault or permissions store unavailable.".into())),
            ..base
        };
    };

    let eval_agent_id = target_agent
        .map(|a| a.id)
        .unwrap_or_else(|| active_agent_id.clone());
    let redactor = VaultRedactor::new(&secrets);

    let rules = build_console_rule_rows(&agent_rules, now_ms);

    let sim_result = (!sim_raw_input.trim().is_empty()).then(|| {
        let args = simulator_shell_arguments(&sim_raw_input);
        let eval_thread_id = dm_thread
            .as_ref()
            .map(|t| t.id.as_str())
            .or(bootstrap.active_thread_id.as_deref());
        let raw_eval = evaluate_tool_call(&PolicyEvalInput {
            agent_id: &eval_agent_id,
            thread_id: eval_thread_id,
            now_ms,
            tool_name: SHELL_EXEC_TOOL_NAME,
            arguments: &args,
            rules: &eval_rules,
        });
        let eval = scrub_policy_evaluation(raw_eval, &redactor);
        PermissionsSimResultView {
            decision: eval.effect.as_str().to_string(),
            rule_id: eval.winning_rule_id,
            reason: eval.reason,
            subcommands: eval
                .subcommand_breakdown
                .into_iter()
                .map(|sub| (sub.command, sub.effect.as_str().to_string(), sub.rule_id))
                .collect(),
        }
    });

    PermissionsConsoleModel {
        active_scope,
        rules,
        simulator: PermissionsSimulatorView {
            input: sim_raw_input,
            result: sim_result,
        },
        notice,
    }
}
