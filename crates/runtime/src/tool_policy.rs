//! Shared tool policy: which tool names may execute on one agent wake.
//!
//! A tool runs only when it is offered on this turn: a built-in enabled for the turn kind
//! (`send_dm_to_user`, `send_to_agent`, `stay_silent`, `shell_exec`) or a tool of the approved
//! shared MCP catalog. Everything else is refused before execution (`tool_not_offered`).

use std::collections::BTreeSet;

use crate::agent_dm::SEND_DM_TO_USER_TOOL_NAME;
use crate::agent_loop::{OneTurnRequest, OneTurnToolGateway};
use crate::agent_peer_pm::SEND_TO_AGENT_TOOL_NAME;
use crate::agent_silence::STAY_SILENT_TOOL_NAME;
use crate::shell_exec::SHELL_EXEC_TOOL_NAME;
use crate::store::{
    NewToolArchive, NewToolAudit, StoreError, ToolArchiveMeta, ToolAuditDecision, ToolAuditOutcome,
};
use crate::store_service::SqliteService;

/// Audit token recorded when the shared policy refuses a tool that was not offered.
pub const TOOL_POLICY_AUDIT_TOKEN: &str = "audit-tool-policy";

/// Where one wake commits its tool decisions (`tool_audit_log`). Present whenever the runtime
/// has a SQLite store; a decision that cannot be committed refuses the tool (fail-closed).
#[derive(Clone)]
pub struct ToolAuditSink {
    service: SqliteService,
    turn_id: Option<String>,
    thread_id: Option<String>,
}

impl std::fmt::Debug for ToolAuditSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolAuditSink")
            .field("turn_id", &self.turn_id)
            .field("thread_id", &self.thread_id)
            .finish_non_exhaustive()
    }
}

impl ToolAuditSink {
    pub fn new(service: SqliteService, turn_id: Option<String>, thread_id: Option<String>) -> Self {
        Self {
            service,
            turn_id,
            thread_id,
        }
    }

    /// Commit a decision before execution; returns the row sequence to complete later.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn record(
        &self,
        agent_id: &str,
        call_id: &str,
        tool_name: &str,
        audit_token: &str,
        decision: ToolAuditDecision,
        refusal: Option<(&str, &str)>,
        arguments: &serde_json::Value,
    ) -> Result<u64, StoreError> {
        let entry = NewToolAudit {
            turn_id: self.turn_id.clone(),
            thread_id: self.thread_id.clone(),
            agent_id: agent_id.to_string(),
            call_id: call_id.to_string(),
            tool_name: tool_name.to_string(),
            audit_token: audit_token.to_string(),
            decision,
            refuse_reason: refusal.map(|(reason, _)| reason.to_string()),
            rule_id: refusal.map(|(_, rule)| rule.to_string()),
            arguments: arguments.clone(),
        };
        self.service
            .submit(move |store| store.record_tool_audit(entry))?
            .await
    }

    /// Complete a pending row with the call's final outcome.
    pub(crate) async fn finish(
        &self,
        seq: u64,
        outcome: ToolAuditOutcome,
        ok: Option<bool>,
        refusal: Option<(String, String)>,
    ) -> Result<(), StoreError> {
        self.finish_with_summary(seq, outcome, ok, refusal, None)
            .await
    }

    /// Complete a pending row with the call's final outcome and a compact Vault-scrubbed summary.
    pub(crate) async fn finish_with_summary(
        &self,
        seq: u64,
        outcome: ToolAuditOutcome,
        ok: Option<bool>,
        refusal: Option<(String, String)>,
        result_summary: Option<String>,
    ) -> Result<(), StoreError> {
        self.finish_with_summary_and_archive(seq, outcome, ok, refusal, result_summary, None)
            .await
            .map(|_| ())
    }

    /// Complete a pending audit row and optionally persist an out-of-context `tool_archives` row
    /// in a single SQLite executor submission.
    pub(crate) async fn finish_with_summary_and_archive(
        &self,
        seq: u64,
        outcome: ToolAuditOutcome,
        ok: Option<bool>,
        refusal: Option<(String, String)>,
        result_summary: Option<String>,
        archive: Option<NewToolArchive>,
    ) -> Result<Option<ToolArchiveMeta>, StoreError> {
        let fallback_turn = self.turn_id.clone();
        let fallback_thread = self.thread_id.clone();
        self.service
            .submit(move |store| {
                let (reason, rule) = match &refusal {
                    Some((reason, rule)) => (Some(reason.as_str()), Some(rule.as_str())),
                    None => (None, None),
                };
                store.finish_tool_audit_with_details(
                    seq,
                    outcome,
                    ok,
                    reason,
                    rule,
                    result_summary.as_deref(),
                    None,
                )?;
                let mut archived_meta = None;
                if let Some(mut entry) = archive {
                    if entry.turn_id.is_none() {
                        entry.turn_id = fallback_turn;
                    }
                    if entry.thread_id.is_empty()
                        && let Some(tid) = fallback_thread
                    {
                        entry.thread_id = tid;
                    }
                    entry.audit_seq = Some(seq);
                    if let Ok(meta) = store.record_tool_archive(&entry) {
                        archived_meta = meta;
                    }
                }
                Ok(archived_meta)
            })?
            .await
    }

    /// Query `tool_archives` for a prior identical `ReadOnly` `shell_exec` probe that succeeded
    /// after the most recent mutating call in `(thread_id, agent_id)`.
    pub(crate) async fn find_duplicate_shell_probe(
        &self,
        agent_id: &str,
        cmd_digest: &str,
    ) -> Option<ToolArchiveMeta> {
        let thread_id = self.thread_id.as_deref()?.trim();
        if thread_id.is_empty() || cmd_digest.trim().is_empty() {
            return None;
        }
        let tid = thread_id.to_string();
        let aid = agent_id.to_string();
        let digest = cmd_digest.to_string();
        self.service
            .submit(move |store| store.find_unmutated_duplicate_shell_archive(&tid, &aid, &digest))
            .ok()?
            .await
            .ok()
            .flatten()
    }

    pub(crate) fn thread_id(&self) -> Option<&str> {
        self.thread_id.as_deref()
    }
}

/// Offer computed once per wake from the request; MCP membership is read live from the
/// approved catalog (which `list_changed` can only narrow, never widen).
#[derive(Debug, Clone, Default)]
pub(crate) struct TurnToolPolicy {
    builtins: BTreeSet<&'static str>,
}

impl TurnToolPolicy {
    pub(crate) fn for_request(request: &OneTurnRequest) -> Self {
        let mut builtins = BTreeSet::new();
        if request.offer_send_dm_to_user_tool {
            builtins.insert(SEND_DM_TO_USER_TOOL_NAME);
        }
        if request.offer_send_to_agent_tool {
            builtins.insert(SEND_TO_AGENT_TOOL_NAME);
        }
        if request.offer_stay_silent_tool {
            builtins.insert(STAY_SILENT_TOOL_NAME);
        }
        if request.shell_exec.is_some() {
            builtins.insert(SHELL_EXEC_TOOL_NAME);
        }
        Self { builtins }
    }

    pub(crate) fn with_routine_tools(mut self) -> Self {
        for name in crate::routines::ROUTINE_TOOL_NAMES {
            self.builtins.insert(name);
        }
        self
    }

    pub(crate) fn with_vault_tools(mut self) -> Self {
        self.builtins.insert(crate::vault::REQUEST_SECRET_TOOL_NAME);
        self
    }

    pub(crate) fn with_terminal_tools(mut self) -> Self {
        self.builtins.insert(crate::terminal::TERMINAL_TOOL_NAME);
        self
    }

    pub(crate) fn with_workspace_tools(mut self) -> Self {
        for name in crate::workspace_tools::WORKSPACE_TOOL_NAMES {
            self.builtins.insert(name);
        }
        self
    }

    pub(crate) fn with_working_plan_tools(mut self) -> Self {
        self.builtins
            .insert(crate::working_plan::UPDATE_PLAN_TOOL_NAME);
        self
    }

    pub(crate) fn with_thread_history_tools(mut self) -> Self {
        self.builtins
            .insert(crate::thread_history_tool::SEARCH_THREAD_HISTORY_TOOL_NAME);
        self
    }

    pub(crate) fn with_tool_archive_tools(mut self) -> Self {
        self.builtins
            .insert(crate::tool_archive_tool::READ_TOOL_ARCHIVE_TOOL_NAME);
        self
    }

    /// `true` when `tool_name` is offered on this wake through `gateway`.
    ///
    /// Caller-configured routes that enforce their own policy (an explicit per-call grant
    /// table, or an explicit isolated worker) stay authoritative for the tools they route.
    pub(crate) fn allows(&self, tool_name: &str, gateway: &OneTurnToolGateway) -> bool {
        if self.builtins.contains(tool_name) {
            return true;
        }
        if gateway
            .mcp_transport
            .as_ref()
            .is_some_and(|client| client.has_tool(tool_name))
        {
            return true;
        }
        let explicit_grants = gateway.mcp_target.is_some() && gateway.mcp_grants.is_some();
        explicit_grants || gateway.isolation.is_some()
    }
}
