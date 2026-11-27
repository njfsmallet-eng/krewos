//! Tool gateway: decide → audit → execute (fail-closed).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use krewos_events::{
    DmSent, RuntimeEvent, TOOL_REFUSED_RULE_FAIL_CLOSED, ToolEnd, ToolRefused, ToolStart,
};
use serde_json::{Value, json};

use crate::agent_dm::{
    PersistedDmToUser, SEND_DM_TO_USER_TOOL_NAME, dm_sent_message_preview,
    persist_send_dm_to_user_with_agent_name, send_dm_message_from_arguments,
};
use crate::agent_peer_pm::{
    PersistPeerPmOutcome, SEND_TO_AGENT_HELD_WAKE_NOTE, SEND_TO_AGENT_PARKED_RECIPIENT_NOTE,
    SEND_TO_AGENT_PRIORITY_WAKE_NOTE, SEND_TO_AGENT_TOOL_NAME, persist_send_to_agent_checked,
    send_to_agent_from_arguments,
};
use crate::agent_silence::{STAY_SILENT_TOOL_NAME, stay_silent_reason_from_arguments};
use crate::group_turn_orchestrator::{HopDepth, PriorityPmSent};
use crate::mcp_grants::{McpGrantTable, McpToolTarget};
use crate::mcp_transport::{
    McpInvokeOutcome, McpTransportClient, McpTransportError, StdioWakeToken,
};
use crate::shell_exec::{
    AgentWorkdir, SandboxCommandSpec, ShellExecConfig, ShellExecRejectReason,
    run_sandboxed_with_hooks, shell_exec_command_from_arguments,
};
use crate::store::{SqliteStore, StoreError};
use crate::store_service::SqliteService;
use crate::tool_call_bus::ToolCallEndGuard;
use crate::tool_worker::{IsolationConfig, run_isolated_tool};
use crate::turn_limits::PeerPmMaxHopDepth;

/// Incoming tool invocation from the agent loop (no decision attached).
#[derive(Debug, Clone, PartialEq)]
pub struct ToolCallRequest {
    pub call_id: String,
    pub tool_name: String,
    pub arguments: Value,
}

/// Explicit allow/deny from policy; `audit_token` must be recorded before execute.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolDecision {
    pub allowed: bool,
    pub audit_token: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum GatewayOutcome {
    /// Fail-closed refusal; carries the public `tool.refused` bus event for SSE/UI.
    Refused {
        reason: &'static str,
        bus_event: RuntimeEvent,
    },
    Executed {
        call_id: String,
    },
    /// Group canal silence: no tool bus events, no persistence.
    StaySilent,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct GatewayTrace {
    pub audit_recorded: bool,
    /// Policy `audit_token` last written to the audit trail (when `audit_recorded`).
    pub last_audit_token: Option<String>,
    /// `true` only when audit completed before execute (allow path ordering).
    pub audit_before_execute: bool,
    /// `true` only when audit completed before refuse (deny path ordering).
    pub audit_before_refuse: bool,
    pub executed: bool,
    /// `true` when an isolated worker run was attempted for the last allow-path call.
    pub worker_isolation_attempted: bool,
    /// `true` when audit completed before the isolated worker attempt (allow + isolation).
    pub audit_before_worker_isolation: bool,
    /// `true` only when the tool body ran in a separate child process.
    pub child_process_isolated: bool,
}

/// Async callback that re-compiles the base prompt context from the store before a subsequent
/// Tool-loop step (`step > 0`), given the character budget reserved by accumulated tool rounds.
pub type ContextRebuilder = std::sync::Arc<
    dyn Fn(
            usize,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<
                        Output = Option<Vec<crate::openai_compat::ChatCompletionMessage>>,
                    > + Send,
            >,
        > + Send
        + Sync,
>;

/// Synchronous check returning `true` when the running group wake has been preempted by a newer user turn.
pub type PreemptCheck = std::sync::Arc<dyn Fn() -> bool + Send + Sync>;

/// Async-resolvable preemption signal paired with a baseline generation counter.
///
/// Preempted as soon as `*rx.borrow() > start_gen`.
#[derive(Clone, Debug)]
pub struct PreemptWatch {
    rx: tokio::sync::watch::Receiver<u64>,
    start_gen: u64,
}

impl PreemptWatch {
    pub fn new(rx: tokio::sync::watch::Receiver<u64>, start_gen: u64) -> Self {
        Self { rx, start_gen }
    }

    pub fn is_preempted(&self) -> bool {
        *self.rx.borrow() > self.start_gen
    }

    pub async fn wait(&mut self) {
        while *self.rx.borrow_and_update() <= self.start_gen {
            if self.rx.changed().await.is_err() {
                std::future::pending::<()>().await;
                return;
            }
        }
    }
}

/// Async callback that executes a built-in `routine_*` tool for `(acting_agent_id, group_canal_thread_id, tool_name, arguments)`
/// And returns `(ok, result_json)`.
pub type RoutineToolHandler = std::sync::Arc<
    dyn Fn(
            String,
            Option<String>,
            String,
            Value,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = (bool, Value)> + Send>>
        + Send
        + Sync,
>;

/// Async callback that executes built-in `request_secret` for `(acting_agent_id, call_id, arguments)`
/// And returns `(ok, result_json, fallback_reply_text)`.
pub type VaultRequestToolHandler = std::sync::Arc<
    dyn Fn(
            String,
            String,
            Value,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = (bool, Value, Option<String>)> + Send>,
        > + Send
        + Sync,
>;

/// Async callback that executes built-in `update_plan` or `search_thread_history` for
/// `(acting_agent_id, arguments)` scoped to the active thread and returns `(ok, result_json)`.
pub type ThreadScopedToolHandler = std::sync::Arc<
    dyn Fn(
            String,
            Value,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = (bool, Value)> + Send>>
        + Send
        + Sync,
>;

/// Snapshot of active permission rules and turn provenance for one turn wake.
#[derive(Clone)]
pub struct TurnPermissionContext {
    pub agent_id: String,
    pub thread_id: Option<String>,
    pub now_ms: i64,
    pub rules: Vec<crate::permissions::PermissionRuleRow>,
    pub origin_agent_id: Option<String>,
    pub origin_agent_name: Option<String>,
    pub turn_id: Option<String>,
    pub routine_id: Option<String>,
    pub routine_title: Option<String>,
    pub sqlite: Option<SqliteService>,
    pub prior_batch_tools: Vec<crate::permissions::PriorBatchToolSummary>,
    pub remaining_batch_tools: Vec<String>,
}

/// Captured extended output from the most recent `shell_exec` run on [`Gateway`] (already
/// scrubbed through `VaultRedactor`) for persistence in `tool_archives`.
#[derive(Debug, Clone)]
pub struct ShellArchiveCapture {
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub raw_output: String,
    pub truncated: bool,
}

/// Fail-closed gateway between policy and tool execution.
#[derive(Default)]
pub struct Gateway {
    trace: GatewayTrace,
    bus_events: Vec<RuntimeEvent>,
    /// Hop depth of the acting group wake; `send_to_agent` PMs are one hop deeper.
    peer_pm_hop_depth: HopDepth,
    /// Deepest PM hop that may still wake its recipient (deeper priority PMs are stored held).
    peer_pm_max_hop_depth: PeerPmMaxHopDepth,
    /// Priority PMs persisted across all calls of this wake (orchestrator input).
    priority_pms_sent: Vec<PriorityPmSent>,
    /// Group turn's canal clock: last instant stamped this turn; each PM takes the next tick.
    canal_clock: Option<String>,
    /// Last tool result for the model when no `tool.start`/`tool.end` pair was emitted.
    model_only_tool_end: Option<ToolEnd>,
    /// Durable audit for this wake's tool decisions (set when a SQLite store is attached).
    tool_audit: Option<crate::tool_policy::ToolAuditSink>,
    /// Global tool execution concurrency semaphore shared across active wakes.
    tool_concurrency: Option<std::sync::Arc<tokio::sync::Semaphore>>,
    /// Per-turn tool time, tool-call count, and stdio MCP restart budget shared across wakes.
    shared_turn_budget: Option<crate::agent_loop::SharedTurnBudget>,
    /// Optional callback to refresh and budget-trim base context between tool-loop steps.
    context_rebuilder: Option<ContextRebuilder>,
    /// Trailing non-`system` rows in `base_messages` pinned to the active turn.
    pinned_non_system_tail: usize,
    /// Configurable intra-turn tool-loop character budget (defaults to `TOOL_LOOP_MESSAGES_MAX_CHARS`).
    tool_loop_max_chars: Option<usize>,
    /// Optional check returning `true` when a newer user message has preempted this group wake.
    preempt_check: Option<PreemptCheck>,
    /// Optional async preemption watcher for immediately cancelling in-flight LLM streams and tools.
    preempt_watch: Option<PreemptWatch>,
    /// Optional handler for built-in `routine_*` tools.
    routine_tool_handler: Option<RoutineToolHandler>,
    /// Optional handler for built-in `request_secret` tool.
    vault_request_handler: Option<VaultRequestToolHandler>,
    /// Optional handler for built-in `update_plan` working-plan tool.
    working_plan_handler: Option<ThreadScopedToolHandler>,
    /// Optional handler for built-in `search_thread_history` archived-recall tool.
    thread_history_handler: Option<ThreadScopedToolHandler>,
    /// Optional handler for built-in `read_tool_archive` out-of-context raw output tool.
    tool_archive_handler: Option<ThreadScopedToolHandler>,
    /// Extended Vault-scrubbed raw stream capture from the most recent `shell_exec` call.
    last_shell_archive: Option<ShellArchiveCapture>,
    /// Set to `true` when `update_plan` ran in the current tool batch so `agent_loop` refreshes `tail_system`.
    working_plan_mutated_in_batch: bool,
    /// Resolved Vault secrets for the acting agent (injected into `shell_exec` env + `target_path` files).
    vault_secrets: Vec<crate::vault::ResolvedVaultSecret>,
    /// Multi-encoding output redactor built from `vault_secrets`.
    vault_redactor: crate::vault::VaultRedactor,
    /// Set to `true` when `request_secret` succeeds so the turn pauses cleanly for user input.
    vault_request_paused: bool,
    /// Fallback assistant reply text when `request_secret` pauses the turn without a preamble.
    vault_request_reply_fallback: Option<String>,
    /// Optional `reason` argument passed to the most recent `stay_silent` call.
    last_stay_silent_reason: Option<String>,
    /// Optional persistent PTY session manager + live `shell_exec` tracker.
    terminal_manager: Option<std::sync::Arc<crate::terminal::TerminalSessionManager>>,
    /// Whether native sandboxed workspace file tools (`list_files`, `read_file`, `edit_file`, etc.) are offered.
    workspace_tools_enabled: bool,
    /// Optional deterministic permission governance snapshot for SQLite-backed turns.
    permission_context: Option<TurnPermissionContext>,
    /// Set to `true` when a tool call parks on `PermissionEffect::Ask` awaiting operator approval.
    approval_request_paused: bool,
    /// Persisted `tool_approval_requests.id` when `approval_request_paused` is `true`.
    approval_request_id: Option<String>,
}

fn clear_gateway_call_batch(gateway: &mut Gateway) {
    gateway.bus_events.clear();
    gateway.model_only_tool_end = None;
    gateway.last_shell_archive = None;
}

impl std::fmt::Debug for Gateway {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gateway")
            .field("trace", &self.trace)
            .field("bus_events", &self.bus_events)
            .field("peer_pm_hop_depth", &self.peer_pm_hop_depth)
            .field("peer_pm_max_hop_depth", &self.peer_pm_max_hop_depth)
            .field("priority_pms_sent", &self.priority_pms_sent)
            .field("canal_clock", &self.canal_clock)
            .finish()
    }
}

impl Gateway {
    pub fn new() -> Self {
        Self::default()
    }

    /// Group wake depth for peer-PM chains (default: a canal wake at depth 0).
    pub fn with_peer_pm_hop_depth(mut self, depth: HopDepth) -> Self {
        self.peer_pm_hop_depth = depth;
        self
    }

    /// Peer-PM chain ceiling from [`crate::TurnLimits`] (default: [`PeerPmMaxHopDepth::DEFAULT`]).
    pub fn with_peer_pm_max_hop_depth(mut self, max_depth: PeerPmMaxHopDepth) -> Self {
        self.peer_pm_max_hop_depth = max_depth;
        self
    }

    /// Stamp PMs on the group turn's canal clock (after `last`) instead of the wall clock.
    pub fn with_canal_clock(mut self, last: Option<String>) -> Self {
        self.canal_clock = last;
        self
    }

    /// Last instant stamped on the canal clock (advanced by every persisted PM).
    pub fn canal_clock(&self) -> Option<&str> {
        self.canal_clock.as_deref()
    }

    /// Commit every tool decision of this wake to the durable audit log before execution.
    pub fn with_tool_audit(mut self, sink: crate::tool_policy::ToolAuditSink) -> Self {
        self.tool_audit = Some(sink);
        self
    }

    pub(crate) fn tool_audit(&self) -> Option<&crate::tool_policy::ToolAuditSink> {
        self.tool_audit.as_ref()
    }

    /// Bound concurrent tool executions across active turns.
    pub fn with_tool_concurrency(
        mut self,
        permits: std::sync::Arc<tokio::sync::Semaphore>,
    ) -> Self {
        self.tool_concurrency = Some(permits);
        self
    }

    pub(crate) fn tool_concurrency(&self) -> Option<std::sync::Arc<tokio::sync::Semaphore>> {
        self.tool_concurrency.clone()
    }

    /// Share tool time, tool-call count, and stdio MCP restart budgets across wakes of one turn.
    pub fn with_shared_turn_budget(mut self, budget: crate::agent_loop::SharedTurnBudget) -> Self {
        self.shared_turn_budget = Some(budget);
        self
    }

    pub(crate) fn shared_turn_budget(&self) -> Option<crate::agent_loop::SharedTurnBudget> {
        self.shared_turn_budget.clone()
    }

    /// Refresh base prompt context from the store before subsequent tool-loop steps (`step > 0`).
    pub fn with_context_rebuilder(mut self, rebuilder: ContextRebuilder) -> Self {
        self.context_rebuilder = Some(rebuilder);
        self
    }

    pub(crate) fn context_rebuilder(&self) -> Option<ContextRebuilder> {
        self.context_rebuilder.clone()
    }

    /// Number of trailing non-`system` rows in `base_messages` belonging to the active turn.
    pub fn with_pinned_non_system_tail(mut self, count: usize) -> Self {
        self.pinned_non_system_tail = count;
        self
    }

    pub(crate) fn pinned_non_system_tail(&self) -> usize {
        self.pinned_non_system_tail.max(1)
    }

    /// Override intra-turn tool-loop character budget (defaults to `TOOL_LOOP_MESSAGES_MAX_CHARS`).
    pub fn with_tool_loop_max_chars(mut self, max_chars: usize) -> Self {
        self.tool_loop_max_chars = Some(max_chars.max(1));
        self
    }

    pub(crate) fn tool_loop_max_chars(&self) -> usize {
        self.tool_loop_max_chars
            .unwrap_or(crate::compile_turn_messages::TOOL_LOOP_MESSAGES_MAX_CHARS)
    }

    /// Check whether a newer user message has preempted the current group turn.
    pub fn with_preempt_check(mut self, check: PreemptCheck) -> Self {
        self.preempt_check = Some(check);
        self
    }

    /// Attach an async preemption watcher for immediately cancelling in-flight LLM passes and tools.
    pub fn with_preempt_watch(mut self, watch: PreemptWatch) -> Self {
        self.preempt_watch = Some(watch);
        self
    }

    pub(crate) fn preempt_watch(&self) -> Option<PreemptWatch> {
        self.preempt_watch.clone()
    }

    pub(crate) fn preempt_check(&self) -> Option<PreemptCheck> {
        match (&self.preempt_check, &self.preempt_watch) {
            (Some(check), Some(watch)) => {
                let check = check.clone();
                let watch = watch.clone();
                Some(std::sync::Arc::new(move || check() || watch.is_preempted()))
            }
            (Some(check), None) => Some(check.clone()),
            (None, Some(watch)) => {
                let watch = watch.clone();
                Some(std::sync::Arc::new(move || watch.is_preempted()))
            }
            (None, None) => None,
        }
    }

    pub fn is_preempted(&self) -> bool {
        self.preempt_check.as_ref().is_some_and(|check| check())
            || self
                .preempt_watch
                .as_ref()
                .is_some_and(PreemptWatch::is_preempted)
    }

    /// Attach a handler for built-in `routine_*` tools (`routine_list`, `routine_create`, etc.).
    pub fn with_routine_tool_handler(mut self, handler: RoutineToolHandler) -> Self {
        self.routine_tool_handler = Some(handler);
        self
    }

    pub(crate) fn has_routine_tool_handler(&self) -> bool {
        self.routine_tool_handler.is_some()
    }

    /// Attach a handler for built-in `request_secret` tool.
    pub fn with_vault_request_handler(mut self, handler: VaultRequestToolHandler) -> Self {
        self.vault_request_handler = Some(handler);
        self
    }

    /// Attach a handler for built-in `update_plan` working-plan tool.
    pub fn with_working_plan_handler(mut self, handler: ThreadScopedToolHandler) -> Self {
        self.working_plan_handler = Some(handler);
        self
    }

    pub(crate) fn has_working_plan_handler(&self) -> bool {
        self.working_plan_handler.is_some()
    }

    /// Attach a handler for built-in `search_thread_history` archived-recall tool.
    pub fn with_thread_history_handler(mut self, handler: ThreadScopedToolHandler) -> Self {
        self.thread_history_handler = Some(handler);
        self
    }

    pub(crate) fn has_thread_history_handler(&self) -> bool {
        self.thread_history_handler.is_some()
    }

    /// Attach a handler for built-in `read_tool_archive` raw tool output reader.
    pub fn with_tool_archive_handler(mut self, handler: ThreadScopedToolHandler) -> Self {
        self.tool_archive_handler = Some(handler);
        self
    }

    pub(crate) fn has_tool_archive_handler(&self) -> bool {
        self.tool_archive_handler.is_some()
    }

    pub fn last_shell_archive(&self) -> Option<&ShellArchiveCapture> {
        self.last_shell_archive.as_ref()
    }

    pub(crate) fn take_working_plan_mutated_in_batch(&mut self) -> bool {
        std::mem::take(&mut self.working_plan_mutated_in_batch)
    }

    pub(crate) fn has_vault_request_handler(&self) -> bool {
        self.vault_request_handler.is_some()
    }

    /// Attach resolved Vault secrets for the acting agent (injected into `shell_exec` and scrubbed from outputs).
    pub fn with_vault_secrets(mut self, secrets: Vec<crate::vault::ResolvedVaultSecret>) -> Self {
        self.vault_redactor = crate::vault::VaultRedactor::new(&secrets);
        self.vault_secrets = secrets;
        self
    }

    pub fn vault_redactor(&self) -> &crate::vault::VaultRedactor {
        &self.vault_redactor
    }

    pub fn has_vault_secrets(&self) -> bool {
        !self.vault_secrets.is_empty()
    }

    pub fn vault_request_paused(&self) -> bool {
        self.vault_request_paused
    }

    /// Attach deterministic write-governance context (`Deny -> Ask -> Allow`) for this wake.
    pub fn with_permission_context(mut self, ctx: TurnPermissionContext) -> Self {
        self.permission_context = Some(ctx);
        self
    }

    pub fn permission_context(&self) -> Option<&TurnPermissionContext> {
        self.permission_context.as_ref()
    }

    pub(crate) fn clear_batch_tool_tracking(&mut self) {
        if let Some(ctx) = self.permission_context.as_mut() {
            ctx.prior_batch_tools.clear();
            ctx.remaining_batch_tools.clear();
        }
    }

    pub(crate) fn set_remaining_batch_tools(&mut self, remaining: Vec<String>) {
        if let Some(ctx) = self.permission_context.as_mut() {
            ctx.remaining_batch_tools = remaining;
        }
    }

    pub(crate) fn record_prior_batch_tool_summary(
        &mut self,
        summary: crate::permissions::PriorBatchToolSummary,
    ) {
        if let Some(ctx) = self.permission_context.as_mut()
            && ctx.prior_batch_tools.len() < 16
        {
            ctx.prior_batch_tools.push(summary);
        }
    }

    pub(crate) fn mark_approval_request_paused(&mut self, approval_id: String) {
        self.approval_request_paused = true;
        self.approval_request_id = Some(approval_id);
    }

    pub fn approval_request_paused(&self) -> bool {
        self.approval_request_paused
    }

    pub fn approval_request_id(&self) -> Option<&str> {
        self.approval_request_id.as_deref()
    }

    pub fn with_terminal_manager(
        mut self,
        manager: std::sync::Arc<crate::terminal::TerminalSessionManager>,
    ) -> Self {
        self.terminal_manager = Some(manager);
        self
    }

    pub(crate) fn has_terminal_manager(&self) -> bool {
        self.terminal_manager.is_some()
    }

    /// Enable native sandboxed workspace file tools (`list_files`, `search_files`, `read_file`, `write_file`, `edit_file`).
    pub fn with_workspace_tools(mut self) -> Self {
        self.workspace_tools_enabled = true;
        self
    }

    pub(crate) fn has_workspace_tools(&self) -> bool {
        self.workspace_tools_enabled
    }

    pub fn vault_request_reply_fallback(&self) -> Option<&str> {
        self.vault_request_reply_fallback.as_deref()
    }

    pub(crate) fn record_stay_silent_reason(&mut self, reason: String) {
        self.last_stay_silent_reason = Some(reason);
    }

    pub fn last_stay_silent_reason(&self) -> Option<&str> {
        self.last_stay_silent_reason.as_deref()
    }

    /// Priority PMs that still wake their recipient (downgraded ones are excluded).
    pub fn priority_pms_sent(&self) -> &[PriorityPmSent] {
        &self.priority_pms_sent
    }

    pub fn trace(&self) -> &GatewayTrace {
        &self.trace
    }

    /// Public bus events produced by the last handled call (e.g. `tool.refused`).
    pub fn bus_events(&self) -> &[RuntimeEvent] {
        &self.bus_events
    }

    fn buffer_bus_event(&mut self, event: RuntimeEvent) {
        self.bus_events.push(event);
    }

    fn batch_has_tool_start(&self, call_id: &str) -> bool {
        self.bus_events.iter().any(|event| {
            matches!(
                event,
                RuntimeEvent::ToolStart(start) if start.call_id == call_id
            )
        })
    }

    fn begin_tool_execution(
        &mut self,
        request: &ToolCallRequest,
        live: &mut Option<&mut ToolCallEndGuard>,
    ) {
        let mut scrubbed = request.clone();
        if !self.vault_redactor.is_empty() {
            scrubbed.arguments = self.vault_redactor.redact_json_value(&scrubbed.arguments);
        }
        if let Some(guard) = live.as_deref_mut() {
            guard.begin(&scrubbed);
        }
        if !self.batch_has_tool_start(&scrubbed.call_id) {
            self.bus_events.push(tool_start_event(&scrubbed));
        }
    }

    fn record_tool_end(&mut self, mut end: RuntimeEvent, live: &mut Option<&mut ToolCallEndGuard>) {
        let call_id = match &mut end {
            RuntimeEvent::ToolEnd(tool_end) => {
                if !self.vault_redactor.is_empty() {
                    tool_end.result = self.vault_redactor.redact_json_value(&tool_end.result);
                }
                tool_end.call_id.clone()
            }
            _ => return,
        };
        if !self.batch_has_tool_start(&call_id) {
            debug_assert!(
                false,
                "record_tool_end without a prior tool.start for call_id={call_id}"
            );
            tracing::warn!(
                call_id = %call_id,
                "gateway.record_tool_end without matching tool.start in batch"
            );
            return;
        }
        if let Some(guard) = live.as_deref_mut() {
            if !guard.try_claim_tool_end() {
                return;
            }
            self.bus_events.push(end.clone());
            guard.publish_claimed_end(end);
            return;
        }
        self.bus_events.push(end.clone());
    }

    /// Refusal after [`Self::begin_tool_execution`]: close the live `tool.start` with one failed end.
    fn refuse_after_begin(
        &mut self,
        request: &ToolCallRequest,
        refused: GatewayOutcome,
        live: &mut Option<&mut ToolCallEndGuard>,
    ) -> GatewayOutcome {
        if let GatewayOutcome::Refused {
            reason,
            bus_event: RuntimeEvent::ToolRefused(tool_refused),
        } = &refused
        {
            let mut result = json!({ "error": reason });
            if tool_refused.reason != *reason {
                result["detail"] = json!(tool_refused.reason);
            }
            self.record_tool_end(
                RuntimeEvent::ToolEnd(ToolEnd {
                    call_id: request.call_id.clone(),
                    ok: false,
                    result,
                    ..Default::default()
                }),
                live,
            );
        }
        refused
    }

    /// Execute a synthetic allow-path tool call whose result JSON is already determined by the
    /// harness (e.g. a deduplicated read-only `shell_exec` probe hit in `tool_archives`).
    pub fn finish_synthetic_executed_with_live(
        &mut self,
        request: ToolCallRequest,
        audit_token: &str,
        ok: bool,
        result: Value,
        live: &mut Option<&mut ToolCallEndGuard>,
    ) -> GatewayOutcome {
        clear_gateway_call_batch(self);
        self.trace = GatewayTrace::default();
        self.record_audit(audit_token);
        self.trace.audit_before_execute = true;
        self.begin_tool_execution(&request, live);
        self.record_tool_end(
            RuntimeEvent::ToolEnd(ToolEnd {
                call_id: request.call_id.clone(),
                ok,
                result,
                ..Default::default()
            }),
            live,
        );
        self.trace.executed = true;
        GatewayOutcome::Executed {
            call_id: request.call_id,
        }
    }

    pub(crate) fn store_model_only_tool_end(&mut self, mut end: ToolEnd) {
        if !self.vault_redactor.is_empty() {
            end.result = self.vault_redactor.redact_json_value(&end.result);
        }
        self.model_only_tool_end = Some(end);
    }

    pub(crate) fn store_model_only_tool_call_interrupted(
        &mut self,
        call_id: &str,
        tool_name: &str,
    ) {
        self.store_model_only_tool_end(ToolEnd {
            call_id: call_id.to_string(),
            ok: false,
            result: json!({
                "error": "tool_call_interrupted",
                "tool_name": tool_name,
            }),
            ..Default::default()
        });
    }

    pub fn bus_tool_end_count_for_call(&self, call_id: &str) -> usize {
        self.bus_events
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    RuntimeEvent::ToolEnd(end) if end.call_id == call_id
                )
            })
            .count()
    }

    /// JSON `result` from the last `tool.end` on the current bus batch (for LLM tool-loop wire).
    pub fn last_tool_end_result_json(&self) -> Value {
        if let Some(end) = &self.model_only_tool_end {
            return end.result.clone();
        }
        self.bus_events
            .iter()
            .rev()
            .find_map(|event| match event {
                RuntimeEvent::ToolEnd(end) => Some(end.result.clone()),
                _ => None,
            })
            .unwrap_or_else(|| json!({}))
    }

    /// `ok` from the last `tool.end` in the current bus batch (after a handled call).
    pub fn last_tool_end_ok(&self) -> Option<bool> {
        if let Some(end) = &self.model_only_tool_end {
            return Some(end.ok);
        }
        self.bus_events.iter().rev().find_map(|event| match event {
            RuntimeEvent::ToolEnd(end) => Some(end.ok),
            _ => None,
        })
    }

    /// MCP tool path: decide → audit → grant check → execute or refuse (fail-closed).
    #[allow(clippy::too_many_arguments)]
    pub async fn handle_mcp_tool_call_with_live(
        &mut self,
        request: ToolCallRequest,
        target: &McpToolTarget,
        grants: &McpGrantTable,
        decision: Option<ToolDecision>,
        isolation: Option<&IsolationConfig>,
        mcp_transport: Option<&McpTransportClient>,
        transport_invoke_probe: Option<&AtomicUsize>,
        call_timeout_max: Option<Duration>,
        stdio_wake: Option<StdioWakeToken>,
        live: &mut Option<&mut ToolCallEndGuard>,
    ) -> GatewayOutcome {
        let approved = match self.approve_mcp_call(
            request,
            decision,
            Some((target, grants)),
            McpRoute::Granted,
        ) {
            McpApproval::Approved(approved) => approved,
            McpApproval::Refused(refused) => return refused,
        };
        let Some(client) = mcp_transport else {
            if isolation.is_some() {
                return self.finish_allow_path(approved.request, isolation, live);
            }
            return self.finish_mcp_transport_unavailable(approved.request, live);
        };
        self.begin_tool_execution(&approved.request, live);
        let result = client
            .invoke_tool_for_agent(
                Some(target.agent_id.as_str()),
                &approved.request,
                call_timeout_max,
                stdio_wake,
            )
            .await;
        self.finish_mcp_call(approved, result, transport_invoke_probe, live)
    }

    /// MCP tool path without a live bus guard (unit tests and direct gateway callers).
    #[allow(clippy::too_many_arguments)]
    pub async fn handle_mcp_tool_call(
        &mut self,
        request: ToolCallRequest,
        target: &McpToolTarget,
        grants: &McpGrantTable,
        decision: Option<ToolDecision>,
        isolation: Option<&IsolationConfig>,
        mcp_transport: Option<&McpTransportClient>,
        transport_invoke_probe: Option<&AtomicUsize>,
        call_timeout_max: Option<Duration>,
        stdio_wake: Option<StdioWakeToken>,
    ) -> GatewayOutcome {
        let mut live = None;
        self.handle_mcp_tool_call_with_live(
            request,
            target,
            grants,
            decision,
            isolation,
            mcp_transport,
            transport_invoke_probe,
            call_timeout_max,
            stdio_wake,
            &mut live,
        )
        .await
    }

    /// Shared MCP catalog path (no per-agent grant table).
    #[allow(clippy::too_many_arguments)]
    pub async fn handle_shared_mcp_tool_call_with_live(
        &mut self,
        request: ToolCallRequest,
        client: &McpTransportClient,
        decision: Option<ToolDecision>,
        transport_invoke_probe: Option<&AtomicUsize>,
        call_timeout_max: Option<Duration>,
        stdio_wake: Option<StdioWakeToken>,
        live: &mut Option<&mut ToolCallEndGuard>,
    ) -> GatewayOutcome {
        self.handle_shared_mcp_tool_call_for_agent_with_live(
            request,
            None,
            client,
            decision,
            transport_invoke_probe,
            call_timeout_max,
            stdio_wake,
            live,
        )
        .await
    }

    /// Shared MCP catalog path with acting agent affinity (e.g. per-agent browser tab routing).
    #[allow(clippy::too_many_arguments)]
    pub async fn handle_shared_mcp_tool_call_for_agent_with_live(
        &mut self,
        request: ToolCallRequest,
        acting_agent_id: Option<&str>,
        client: &McpTransportClient,
        decision: Option<ToolDecision>,
        transport_invoke_probe: Option<&AtomicUsize>,
        call_timeout_max: Option<Duration>,
        stdio_wake: Option<StdioWakeToken>,
        live: &mut Option<&mut ToolCallEndGuard>,
    ) -> GatewayOutcome {
        let approved = match self.approve_mcp_call(request, decision, None, McpRoute::Shared) {
            McpApproval::Approved(approved) => approved,
            McpApproval::Refused(refused) => return refused,
        };
        self.begin_tool_execution(&approved.request, live);
        let result = client
            .invoke_tool_for_agent(
                acting_agent_id,
                &approved.request,
                call_timeout_max,
                stdio_wake,
            )
            .await;
        self.finish_mcp_call(approved, result, transport_invoke_probe, live)
    }

    pub async fn handle_shared_mcp_tool_call(
        &mut self,
        request: ToolCallRequest,
        client: &McpTransportClient,
        decision: Option<ToolDecision>,
        transport_invoke_probe: Option<&AtomicUsize>,
        call_timeout_max: Option<Duration>,
        stdio_wake: Option<StdioWakeToken>,
    ) -> GatewayOutcome {
        let mut live = None;
        self.handle_shared_mcp_tool_call_with_live(
            request,
            client,
            decision,
            transport_invoke_probe,
            call_timeout_max,
            stdio_wake,
            &mut live,
        )
        .await
    }

    /// Sync policy half of an MCP call; only an approved call may reach the transport.
    fn approve_mcp_call(
        &mut self,
        request: ToolCallRequest,
        decision: Option<ToolDecision>,
        grant: Option<(&McpToolTarget, &McpGrantTable)>,
        route: McpRoute,
    ) -> McpApproval {
        clear_gateway_call_batch(self);
        self.trace = GatewayTrace::default();

        let Some(decision) = decision else {
            let bus_event = RuntimeEvent::ToolRefused(tool_refused_missing_decision(&request));
            self.bus_events.push(bus_event.clone());
            return McpApproval::Refused(GatewayOutcome::Refused {
                reason: "missing_decision",
                bus_event,
            });
        };
        self.record_audit(&decision.audit_token);

        if !decision.allowed {
            self.trace.audit_before_refuse = true;
            let bus_event = RuntimeEvent::ToolRefused(tool_refused_policy_denied(&request));
            self.bus_events.push(bus_event.clone());
            return McpApproval::Refused(GatewayOutcome::Refused {
                reason: "policy_denied",
                bus_event,
            });
        }

        if let Some((target, grants)) = grant
            && !grants.is_granted(
                target.agent_id.as_str(),
                target.server_id.as_str(),
                request.tool_name.as_str(),
            )
        {
            return McpApproval::Refused(self.refuse_mcp_not_granted(&request));
        }

        McpApproval::Approved(McpCallApproved { request, route })
    }

    fn refuse_mcp_not_granted(&mut self, request: &ToolCallRequest) -> GatewayOutcome {
        self.trace.audit_before_refuse = true;
        let bus_event = RuntimeEvent::ToolRefused(tool_refused_mcp_not_granted(request));
        self.bus_events.push(bus_event.clone());
        GatewayOutcome::Refused {
            reason: "mcp_not_granted",
            bus_event,
        }
    }

    /// Sync bookkeeping half: bus events + trace for the transport result.
    fn finish_mcp_call(
        &mut self,
        approved: McpCallApproved,
        result: Result<McpInvokeOutcome, McpTransportError>,
        transport_invoke_probe: Option<&AtomicUsize>,
        live: &mut Option<&mut ToolCallEndGuard>,
    ) -> GatewayOutcome {
        let McpCallApproved { request, route } = approved;
        self.trace.audit_before_execute = true;
        let transport_failed = match result {
            Ok(outcome) => {
                if let Some(probe) = transport_invoke_probe {
                    probe.fetch_add(1, Ordering::SeqCst);
                }
                self.record_mcp_invoke_events(outcome.bus_events, live);
                false
            }
            Err(McpTransportError::NotGranted) => {
                let refused = self.refuse_mcp_not_granted(&request);
                return self.refuse_after_begin(&request, refused, live);
            }
            Err(McpTransportError::ToolNotFound(_)) => match route {
                // Shared catalog: an unknown tool is simply not offered to this agent.
                McpRoute::Shared => {
                    let refused = self.refuse_mcp_not_granted(&request);
                    return self.refuse_after_begin(&request, refused, live);
                }
                McpRoute::Granted => true,
            },
            Err(McpTransportError::ConnectFailed(_)) => true,
        };
        if transport_failed {
            self.record_tool_end(
                RuntimeEvent::ToolEnd(ToolEnd {
                    call_id: request.call_id.clone(),
                    ok: false,
                    result: json!({
                        "error": "mcp_transport_failed",
                        "detail": "connect or transport I/O failed before tools/call"
                    }),
                    ..Default::default()
                }),
                live,
            );
        }
        self.trace.executed = true;
        GatewayOutcome::Executed {
            call_id: request.call_id,
        }
    }

    /// `shell_exec` path: decide → audit → validate → run in the sandbox (`None` config = disabled).
    #[allow(clippy::too_many_arguments)]
    pub async fn handle_shell_exec_call_with_live(
        &mut self,
        request: ToolCallRequest,
        acting_agent_id: &str,
        decision: Option<ToolDecision>,
        config: Option<&ShellExecConfig>,
        call_timeout_max: Option<Duration>,
        #[cfg(feature = "test-seams")] shell_exec_record_seams: Option<
            &crate::tool_call_bus::ShellExecRecordSeams,
        >,
        live: &mut Option<&mut ToolCallEndGuard>,
    ) -> GatewayOutcome {
        clear_gateway_call_batch(self);
        self.trace = GatewayTrace::default();

        let Some(decision) = decision else {
            let bus_event = RuntimeEvent::ToolRefused(tool_refused_missing_decision(&request));
            self.bus_events.push(bus_event.clone());
            return GatewayOutcome::Refused {
                reason: "missing_decision",
                bus_event,
            };
        };
        self.record_audit(&decision.audit_token);
        if !decision.allowed {
            self.trace.audit_before_refuse = true;
            let bus_event = RuntimeEvent::ToolRefused(tool_refused_policy_denied(&request));
            self.bus_events.push(bus_event.clone());
            return GatewayOutcome::Refused {
                reason: "policy_denied",
                bus_event,
            };
        }

        let Some(config) = config else {
            return self.refuse_shell_exec(&request, ShellExecRejectReason::Disabled);
        };
        let command = match shell_exec_command_from_arguments(&request.arguments) {
            Ok(command) => command,
            Err(reason) => return self.refuse_shell_exec(&request, reason),
        };
        let Some(workdir) = AgentWorkdir::parse(acting_agent_id) else {
            return self.refuse_shell_exec(&request, ShellExecRejectReason::InvalidAgent);
        };

        self.trace.audit_before_execute = true;
        self.begin_tool_execution(&request, live);
        for secret in &self.vault_secrets {
            if let Some(rel_path) = secret.target_path.as_deref()
                && let Err(err) = crate::vault::materialize_secret_file_for_agent(
                    config,
                    acting_agent_id,
                    rel_path,
                    &secret.value,
                )
            {
                tracing::warn!(
                    agent_id = %acting_agent_id,
                    secret_name = %secret.name,
                    error = %err,
                    "failed to materialize vault secret file before shell_exec"
                );
            }
        }
        let mut spec =
            SandboxCommandSpec::build(config, &workdir, &command, |name| std::env::var(name).ok());
        spec.with_vault_env(&self.vault_secrets);
        spec.with_archive_output_max_chars(crate::store::TOOL_ARCHIVE_STREAM_MAX_CHARS);
        if let Some(max) = call_timeout_max {
            spec.timeout = config.timeout().min(max);
        }
        let hooks = self.terminal_manager.as_ref().map(|mgr| {
            mgr.begin_exec_run(
                acting_agent_id,
                &spec.exec_id,
                &command,
                &self.vault_redactor,
            )
        });
        let outcome_res = run_sandboxed_with_hooks(&spec, hooks).await;
        if let Some(mgr) = self.terminal_manager.as_ref() {
            mgr.finish_exec_run(
                acting_agent_id,
                &spec.exec_id,
                outcome_res.as_ref(),
                &self.vault_redactor,
            );
        }
        let (ok, result) = match outcome_res {
            Ok(outcome) => {
                let (raw_arch, arch_trunc) = outcome.archive_text_and_truncated();
                let scrubbed_arch = if self.vault_redactor.is_empty() {
                    raw_arch
                } else {
                    self.vault_redactor.redact_text(&raw_arch)
                };
                self.last_shell_archive = Some(ShellArchiveCapture {
                    exit_code: outcome.exit_code,
                    timed_out: outcome.timed_out,
                    raw_output: scrubbed_arch,
                    truncated: arch_trunc,
                });
                (outcome.succeeded(), outcome.to_json())
            }
            Err(err) => {
                tracing::warn!(error = %err, "shell_exec sandbox failed");
                (false, json!({ "error": "shell_exec_spawn_failed" }))
            }
        };
        #[cfg(feature = "test-seams")]
        crate::tool_call_bus::shell_exec_apply_record_seams(
            shell_exec_record_seams,
            live,
            request.call_id.as_str(),
        )
        .await;
        self.record_tool_end(
            RuntimeEvent::ToolEnd(ToolEnd {
                call_id: request.call_id.clone(),
                ok,
                result,
                ..Default::default()
            }),
            live,
        );
        self.trace.executed = true;
        GatewayOutcome::Executed {
            call_id: request.call_id,
        }
    }

    pub async fn handle_shell_exec_call(
        &mut self,
        request: ToolCallRequest,
        acting_agent_id: &str,
        decision: Option<ToolDecision>,
        config: Option<&ShellExecConfig>,
        call_timeout_max: Option<Duration>,
    ) -> GatewayOutcome {
        let mut live = None;
        self.handle_shell_exec_call_with_live(
            request,
            acting_agent_id,
            decision,
            config,
            call_timeout_max,
            #[cfg(feature = "test-seams")]
            None,
            &mut live,
        )
        .await
    }

    fn refuse_shell_exec(
        &mut self,
        request: &ToolCallRequest,
        reason: ShellExecRejectReason,
    ) -> GatewayOutcome {
        self.trace.audit_before_refuse = true;
        let bus_event = RuntimeEvent::ToolRefused(ToolRefused {
            call_id: request.call_id.clone(),
            tool_name: request.tool_name.clone(),
            reason: reason.refuse_reason().into(),
            rule_id: reason.rule_id().into(),
            ..Default::default()
        });
        self.bus_events.push(bus_event.clone());
        GatewayOutcome::Refused {
            reason: reason.refuse_reason(),
            bus_event,
        }
    }

    /// `terminal` built-in tool: decide → audit → execute against persistent PTY sessions.
    pub async fn handle_terminal_tool_call_with_live(
        &mut self,
        request: ToolCallRequest,
        acting_agent_id: &str,
        decision: Option<ToolDecision>,
        config: Option<&ShellExecConfig>,
        live: &mut Option<&mut ToolCallEndGuard>,
    ) -> GatewayOutcome {
        clear_gateway_call_batch(self);
        self.trace = GatewayTrace::default();

        let Some(decision) = decision else {
            let bus_event = RuntimeEvent::ToolRefused(tool_refused_missing_decision(&request));
            self.bus_events.push(bus_event.clone());
            return GatewayOutcome::Refused {
                reason: "missing_decision",
                bus_event,
            };
        };
        self.record_audit(&decision.audit_token);
        if !decision.allowed {
            self.trace.audit_before_refuse = true;
            let bus_event = RuntimeEvent::ToolRefused(tool_refused_policy_denied(&request));
            self.bus_events.push(bus_event.clone());
            return GatewayOutcome::Refused {
                reason: "policy_denied",
                bus_event,
            };
        }

        let Some(config) = config else {
            return self.refuse_shell_exec(&request, ShellExecRejectReason::Disabled);
        };
        let Some(manager) = self.terminal_manager.clone() else {
            return self.refuse_shell_exec(&request, ShellExecRejectReason::Disabled);
        };
        if AgentWorkdir::parse(acting_agent_id).is_none() {
            return self.refuse_shell_exec(&request, ShellExecRejectReason::InvalidAgent);
        }

        self.trace.audit_before_execute = true;
        self.begin_tool_execution(&request, live);
        let (ok, result) = manager
            .execute_llm_tool(
                config,
                acting_agent_id,
                &request.arguments,
                &self.vault_secrets,
                &self.vault_redactor,
            )
            .await;
        self.record_tool_end(
            RuntimeEvent::ToolEnd(ToolEnd {
                call_id: request.call_id.clone(),
                ok,
                result,
                ..Default::default()
            }),
            live,
        );
        self.trace.executed = true;
        GatewayOutcome::Executed {
            call_id: request.call_id,
        }
    }

    pub async fn handle_terminal_tool_call(
        &mut self,
        request: ToolCallRequest,
        acting_agent_id: &str,
        decision: Option<ToolDecision>,
        config: Option<&ShellExecConfig>,
    ) -> GatewayOutcome {
        let mut live = None;
        self.handle_terminal_tool_call_with_live(
            request,
            acting_agent_id,
            decision,
            config,
            &mut live,
        )
        .await
    }

    /// Native workspace file tools (`list_files`, `search_files`, `read_file`, `write_file`, `edit_file`):
    /// decide → audit → execute inside `<workspace_root>/<agent_id>` under the agent sandbox identity.
    pub async fn handle_workspace_tool_call_with_live(
        &mut self,
        request: ToolCallRequest,
        acting_agent_id: &str,
        decision: Option<ToolDecision>,
        config: Option<&ShellExecConfig>,
        live: &mut Option<&mut ToolCallEndGuard>,
    ) -> GatewayOutcome {
        clear_gateway_call_batch(self);
        self.trace = GatewayTrace::default();

        let Some(decision) = decision else {
            let bus_event = RuntimeEvent::ToolRefused(tool_refused_missing_decision(&request));
            self.bus_events.push(bus_event.clone());
            return GatewayOutcome::Refused {
                reason: "missing_decision",
                bus_event,
            };
        };
        self.record_audit(&decision.audit_token);
        if !decision.allowed {
            self.trace.audit_before_refuse = true;
            let bus_event = RuntimeEvent::ToolRefused(tool_refused_policy_denied(&request));
            self.bus_events.push(bus_event.clone());
            return GatewayOutcome::Refused {
                reason: "policy_denied",
                bus_event,
            };
        }

        let Some(config) = config else {
            return self.refuse_shell_exec(&request, ShellExecRejectReason::Disabled);
        };
        if !self.workspace_tools_enabled {
            return self.refuse_shell_exec(&request, ShellExecRejectReason::Disabled);
        }
        if AgentWorkdir::parse(acting_agent_id).is_none() {
            return self.refuse_shell_exec(&request, ShellExecRejectReason::InvalidAgent);
        }

        self.trace.audit_before_execute = true;
        self.begin_tool_execution(&request, live);
        let (ok, mut result, mutations) =
            crate::workspace_tools::execute_workspace_tool_with_mutations(
                &request.tool_name,
                config,
                acting_agent_id,
                &request.arguments,
                &self.vault_secrets,
                &self.vault_redactor,
            )
            .await;
        if ok
            && !mutations.is_empty()
            && let Some(perm_ctx) = self.permission_context.as_ref()
            && let Some(sqlite) = perm_ctx.sqlite.clone()
        {
            let entries: Vec<crate::permissions::NewWorkspaceEditJournalEntry> = mutations
                .iter()
                .map(|m| {
                    crate::workspace_tools::build_scrubbed_journal_entry(
                        m,
                        perm_ctx.turn_id.clone(),
                        perm_ctx.thread_id.clone(),
                        &request.call_id,
                        acting_agent_id,
                        &request.tool_name,
                        &self.vault_redactor,
                    )
                })
                .collect();
            let now_ms = perm_ctx.now_ms;
            if let Ok(fut) = sqlite.submit(move |store| {
                let mut rows = Vec::with_capacity(entries.len());
                for entry in &entries {
                    rows.push(store.record_workspace_edit_journal_entry(entry, now_ms)?);
                }
                Ok(rows)
            }) && let Ok(rows) = fut.await
                && let Some(obj) = result.as_object_mut()
            {
                let summaries: Vec<Value> = rows
                    .iter()
                    .map(|r| {
                        json!({
                            "id": r.id,
                            "path": r.path,
                            "existed_before": r.existed_before,
                            "added_lines": r.added_lines,
                            "removed_lines": r.removed_lines,
                            "after_rev": r.after_rev,
                            "reversible": r.reversible,
                        })
                    })
                    .collect();
                obj.insert("journal_entries".to_string(), Value::Array(summaries));
            }
        }
        self.record_tool_end(
            RuntimeEvent::ToolEnd(ToolEnd {
                call_id: request.call_id.clone(),
                ok,
                result,
                ..Default::default()
            }),
            live,
        );
        self.trace.executed = true;
        GatewayOutcome::Executed {
            call_id: request.call_id,
        }
    }

    pub async fn handle_workspace_tool_call(
        &mut self,
        request: ToolCallRequest,
        acting_agent_id: &str,
        decision: Option<ToolDecision>,
        config: Option<&ShellExecConfig>,
    ) -> GatewayOutcome {
        let mut live = None;
        self.handle_workspace_tool_call_with_live(
            request,
            acting_agent_id,
            decision,
            config,
            &mut live,
        )
        .await
    }

    /// Agent-scoped tools (e.g. `send_to_agent`) plus generic allow-path tools for one acting agent.
    #[allow(clippy::too_many_arguments)]
    pub async fn handle_tool_call_for_agent_with_live(
        &mut self,
        request: ToolCallRequest,
        acting_agent_id: &str,
        decision: Option<ToolDecision>,
        isolation: Option<&IsolationConfig>,
        dm_persist_store: Option<&SqliteService>,
        group_canal_thread_id: Option<&str>,
        live: &mut Option<&mut ToolCallEndGuard>,
    ) -> GatewayOutcome {
        if let Some(refused) = self.prepare_agent_tool_call(&request, decision) {
            return refused;
        }

        if request.tool_name == SEND_DM_TO_USER_TOOL_NAME {
            return self
                .finish_send_dm_to_user_path_async(
                    request,
                    acting_agent_id,
                    dm_persist_store,
                    group_canal_thread_id,
                    live,
                )
                .await;
        }

        if request.tool_name == SEND_TO_AGENT_TOOL_NAME {
            return self
                .finish_send_to_agent_path_async(
                    request,
                    acting_agent_id,
                    dm_persist_store,
                    group_canal_thread_id,
                    live,
                )
                .await;
        }

        if request.tool_name == STAY_SILENT_TOOL_NAME {
            return self.finish_stay_silent_path(&request);
        }

        if crate::routines::is_routine_tool_name(&request.tool_name)
            && let Some(handler) = self.routine_tool_handler.clone()
        {
            self.trace.audit_before_execute = true;
            self.begin_tool_execution(&request, live);
            let (ok, result) = handler(
                acting_agent_id.to_string(),
                group_canal_thread_id.map(str::to_string),
                request.tool_name.clone(),
                request.arguments.clone(),
            )
            .await;
            self.record_tool_end(
                RuntimeEvent::ToolEnd(ToolEnd {
                    call_id: request.call_id.clone(),
                    ok,
                    result,
                    ..Default::default()
                }),
                live,
            );
            self.trace.executed = true;
            return GatewayOutcome::Executed {
                call_id: request.call_id,
            };
        }

        if request.tool_name == crate::vault::REQUEST_SECRET_TOOL_NAME
            && let Some(handler) = self.vault_request_handler.clone()
        {
            self.trace.audit_before_execute = true;
            self.begin_tool_execution(&request, live);
            let (ok, result, fallback_reply) = handler(
                acting_agent_id.to_string(),
                request.call_id.clone(),
                request.arguments.clone(),
            )
            .await;
            if ok {
                self.vault_request_paused = true;
                self.vault_request_reply_fallback = fallback_reply;
            }
            self.record_tool_end(
                RuntimeEvent::ToolEnd(ToolEnd {
                    call_id: request.call_id.clone(),
                    ok,
                    result,
                    ..Default::default()
                }),
                live,
            );
            self.trace.executed = true;
            return GatewayOutcome::Executed {
                call_id: request.call_id,
            };
        }

        if request.tool_name == crate::working_plan::UPDATE_PLAN_TOOL_NAME
            && let Some(handler) = self.working_plan_handler.clone()
        {
            self.trace.audit_before_execute = true;
            self.begin_tool_execution(&request, live);
            let (ok, result) =
                handler(acting_agent_id.to_string(), request.arguments.clone()).await;
            if ok {
                self.working_plan_mutated_in_batch = true;
            }
            self.record_tool_end(
                RuntimeEvent::ToolEnd(ToolEnd {
                    call_id: request.call_id.clone(),
                    ok,
                    result,
                    ..Default::default()
                }),
                live,
            );
            self.trace.executed = true;
            return GatewayOutcome::Executed {
                call_id: request.call_id,
            };
        }

        if request.tool_name == crate::thread_history_tool::SEARCH_THREAD_HISTORY_TOOL_NAME
            && let Some(handler) = self.thread_history_handler.clone()
        {
            self.trace.audit_before_execute = true;
            self.begin_tool_execution(&request, live);
            let (ok, result) =
                handler(acting_agent_id.to_string(), request.arguments.clone()).await;
            self.record_tool_end(
                RuntimeEvent::ToolEnd(ToolEnd {
                    call_id: request.call_id.clone(),
                    ok,
                    result,
                    ..Default::default()
                }),
                live,
            );
            self.trace.executed = true;
            return GatewayOutcome::Executed {
                call_id: request.call_id,
            };
        }

        if request.tool_name == crate::tool_archive_tool::READ_TOOL_ARCHIVE_TOOL_NAME
            && let Some(handler) = self.tool_archive_handler.clone()
        {
            self.trace.audit_before_execute = true;
            self.begin_tool_execution(&request, live);
            let (ok, result) =
                handler(acting_agent_id.to_string(), request.arguments.clone()).await;
            self.record_tool_end(
                RuntimeEvent::ToolEnd(ToolEnd {
                    call_id: request.call_id.clone(),
                    ok,
                    result,
                    ..Default::default()
                }),
                live,
            );
            self.trace.executed = true;
            return GatewayOutcome::Executed {
                call_id: request.call_id,
            };
        }

        self.finish_allow_path(request, isolation, live)
    }

    pub fn handle_tool_call_for_agent(
        &mut self,
        request: ToolCallRequest,
        acting_agent_id: &str,
        decision: Option<ToolDecision>,
        isolation: Option<&IsolationConfig>,
        dm_persist_store: Option<&SqliteService>,
        group_canal_thread_id: Option<&str>,
    ) -> GatewayOutcome {
        let mut live = None;
        if let Some(refused) = self.prepare_agent_tool_call(&request, decision) {
            return refused;
        }

        if request.tool_name == SEND_DM_TO_USER_TOOL_NAME {
            return self.finish_send_dm_to_user_path_blocking(
                request,
                acting_agent_id,
                dm_persist_store,
                group_canal_thread_id,
                &mut live,
            );
        }

        if request.tool_name == SEND_TO_AGENT_TOOL_NAME {
            return self.finish_send_to_agent_path_blocking(
                request,
                acting_agent_id,
                dm_persist_store,
                group_canal_thread_id,
                &mut live,
            );
        }

        if request.tool_name == STAY_SILENT_TOOL_NAME {
            return self.finish_stay_silent_path(&request);
        }

        self.finish_allow_path(request, isolation, &mut live)
    }

    fn prepare_agent_tool_call(
        &mut self,
        request: &ToolCallRequest,
        decision: Option<ToolDecision>,
    ) -> Option<GatewayOutcome> {
        clear_gateway_call_batch(self);
        self.trace = GatewayTrace::default();

        let Some(decision) = decision else {
            let bus_event = RuntimeEvent::ToolRefused(tool_refused_missing_decision(request));
            self.bus_events.push(bus_event.clone());
            return Some(GatewayOutcome::Refused {
                reason: "missing_decision",
                bus_event,
            });
        };

        self.record_audit(&decision.audit_token);

        if !decision.allowed {
            self.trace.audit_before_refuse = true;
            let bus_event = RuntimeEvent::ToolRefused(tool_refused_policy_denied(request));
            self.bus_events.push(bus_event.clone());
            return Some(GatewayOutcome::Refused {
                reason: "policy_denied",
                bus_event,
            });
        }
        None
    }

    pub fn handle_tool_call_with_live(
        &mut self,
        request: ToolCallRequest,
        decision: Option<ToolDecision>,
        isolation: Option<&IsolationConfig>,
        live: &mut Option<&mut ToolCallEndGuard>,
    ) -> GatewayOutcome {
        if let Some(refused) = self.prepare_agent_tool_call(&request, decision) {
            return refused;
        }

        self.finish_allow_path(request, isolation, live)
    }

    pub fn handle_tool_call(
        &mut self,
        request: ToolCallRequest,
        decision: Option<ToolDecision>,
        isolation: Option<&IsolationConfig>,
    ) -> GatewayOutcome {
        let mut live = None;
        self.handle_tool_call_with_live(request, decision, isolation, &mut live)
    }

    fn validate_send_dm_to_user<'a>(
        &mut self,
        request: &ToolCallRequest,
        dm_persist_store: Option<&'a SqliteService>,
    ) -> Result<(String, &'a SqliteService), Box<GatewayOutcome>> {
        self.trace.audit_before_execute = true;
        let message = match send_dm_message_from_arguments(&request.arguments) {
            Ok(message) => message,
            Err(_) => {
                return Err(Box::new(
                    self.refuse_send_dm_to_user(request, "missing_message"),
                ));
            }
        };
        let Some(service) = dm_persist_store else {
            return Err(Box::new(
                self.refuse_send_dm_to_user(request, "dm_store_unavailable"),
            ));
        };
        Ok((message, service))
    }

    async fn finish_send_dm_to_user_path_async(
        &mut self,
        request: ToolCallRequest,
        acting_agent_id: &str,
        dm_persist_store: Option<&SqliteService>,
        group_canal_thread_id: Option<&str>,
        live: &mut Option<&mut ToolCallEndGuard>,
    ) -> GatewayOutcome {
        let (message, service) = match self.validate_send_dm_to_user(&request, dm_persist_store) {
            Ok(valid) => valid,
            Err(refused) => return *refused,
        };
        self.begin_tool_execution(&request, live);
        let agent = acting_agent_id.to_owned();
        let body = message.clone();
        let group_for_outbox = group_canal_thread_id
            .filter(|id| !id.trim().is_empty())
            .map(str::to_owned);
        let persisted = match service.submit(move |store| {
            let persisted = persist_send_dm_to_user_with_agent_name(store, &agent, &body)?;
            if let Some(group_thread_id) = group_for_outbox {
                let _ = store.record_outbox_event(RuntimeEvent::DmSent(DmSent {
                    group_thread_id,
                    agent_id: agent,
                    agent_name: persisted.agent_name.clone(),
                    dm_thread_id: persisted.thread_id.clone(),
                    preview: dm_sent_message_preview(&body),
                }));
            }
            Ok(persisted)
        }) {
            Ok(call) => call.await,
            Err(err) => Err(err),
        };
        self.complete_send_dm_to_user(
            request,
            acting_agent_id,
            &message,
            group_canal_thread_id,
            persisted,
            live,
        )
    }

    fn finish_send_dm_to_user_path_blocking(
        &mut self,
        request: ToolCallRequest,
        acting_agent_id: &str,
        dm_persist_store: Option<&SqliteService>,
        group_canal_thread_id: Option<&str>,
        live: &mut Option<&mut ToolCallEndGuard>,
    ) -> GatewayOutcome {
        let (message, service) = match self.validate_send_dm_to_user(&request, dm_persist_store) {
            Ok(valid) => valid,
            Err(refused) => return *refused,
        };
        self.begin_tool_execution(&request, live);
        let agent = acting_agent_id.to_owned();
        let body = message.clone();
        let group_for_outbox = group_canal_thread_id
            .filter(|id| !id.trim().is_empty())
            .map(str::to_owned);
        let persisted = service.execute_blocking(move |store| {
            let persisted = persist_send_dm_to_user_with_agent_name(store, &agent, &body)?;
            if let Some(group_thread_id) = group_for_outbox {
                let _ = store.record_outbox_event(RuntimeEvent::DmSent(DmSent {
                    group_thread_id,
                    agent_id: agent,
                    agent_name: persisted.agent_name.clone(),
                    dm_thread_id: persisted.thread_id.clone(),
                    preview: dm_sent_message_preview(&body),
                }));
            }
            Ok(persisted)
        });
        self.complete_send_dm_to_user(
            request,
            acting_agent_id,
            &message,
            group_canal_thread_id,
            persisted,
            live,
        )
    }

    fn complete_send_dm_to_user(
        &mut self,
        request: ToolCallRequest,
        acting_agent_id: &str,
        message: &str,
        group_canal_thread_id: Option<&str>,
        persisted: Result<PersistedDmToUser, StoreError>,
        live: &mut Option<&mut ToolCallEndGuard>,
    ) -> GatewayOutcome {
        match persisted {
            Ok(PersistedDmToUser {
                thread_id,
                agent_name,
            }) => {
                self.record_tool_end(
                    RuntimeEvent::ToolEnd(ToolEnd {
                        call_id: request.call_id.clone(),
                        ok: true,
                        result: json!({ "thread_id": thread_id, "bytes": message.len() }),
                        ..Default::default()
                    }),
                    live,
                );
                if let Some(group_thread_id) =
                    group_canal_thread_id.filter(|id| !id.trim().is_empty())
                {
                    self.bus_events.push(RuntimeEvent::DmSent(DmSent {
                        group_thread_id: group_thread_id.to_string(),
                        agent_id: acting_agent_id.to_string(),
                        agent_name,
                        dm_thread_id: thread_id,
                        preview: dm_sent_message_preview(message),
                    }));
                }
                self.trace.executed = true;
                GatewayOutcome::Executed {
                    call_id: request.call_id,
                }
            }
            Err(err) => {
                self.record_tool_end(
                    RuntimeEvent::ToolEnd(ToolEnd {
                        call_id: request.call_id.clone(),
                        ok: false,
                        result: json!({
                            "error": "send_dm_to_user_failed",
                            "detail": err.to_string()
                        }),
                        ..Default::default()
                    }),
                    live,
                );
                self.trace.executed = true;
                GatewayOutcome::Executed {
                    call_id: request.call_id,
                }
            }
        }
    }

    fn finish_stay_silent_path(&mut self, request: &ToolCallRequest) -> GatewayOutcome {
        self.trace.audit_before_execute = true;
        if let Some(reason) = stay_silent_reason_from_arguments(&request.arguments) {
            tracing::debug!(reason = %reason, "stay_silent");
            self.last_stay_silent_reason = Some(reason);
        } else {
            tracing::debug!("stay_silent");
        }
        self.trace.executed = true;
        GatewayOutcome::StaySilent
    }

    fn validate_send_to_agent<'a, 'b>(
        &mut self,
        request: &ToolCallRequest,
        persist_store: Option<&'a SqliteService>,
        group_canal_thread_id: Option<&'b str>,
    ) -> Result<
        (
            crate::agent_peer_pm::SendToAgentParsed,
            &'b str,
            &'a SqliteService,
        ),
        Box<GatewayOutcome>,
    > {
        self.trace.audit_before_execute = true;
        let parsed = match send_to_agent_from_arguments(&request.arguments) {
            Ok(parsed) => parsed,
            Err(reason) => return Err(Box::new(self.refuse_send_to_agent(request, reason))),
        };
        let Some(group_thread_id) = group_canal_thread_id.filter(|id| !id.trim().is_empty()) else {
            return Err(Box::new(
                self.refuse_send_to_agent(request, "group_thread_unavailable"),
            ));
        };
        let Some(service) = persist_store else {
            return Err(Box::new(
                self.refuse_send_to_agent(request, "peer_pm_store_unavailable"),
            ));
        };
        Ok((parsed, group_thread_id, service))
    }

    async fn finish_send_to_agent_path_async(
        &mut self,
        request: ToolCallRequest,
        acting_agent_id: &str,
        persist_store: Option<&SqliteService>,
        group_canal_thread_id: Option<&str>,
        live: &mut Option<&mut ToolCallEndGuard>,
    ) -> GatewayOutcome {
        let (parsed, group_thread_id, service) =
            match self.validate_send_to_agent(&request, persist_store, group_canal_thread_id) {
                Ok(valid) => valid,
                Err(refused) => return *refused,
            };
        self.begin_tool_execution(&request, live);
        let pm_depth = self.peer_pm_hop_depth.next();
        let downgraded =
            parsed.priority_wake && !self.peer_pm_max_hop_depth.allows_priority_wake(pm_depth);
        let priority_wake = parsed.priority_wake && !downgraded;
        let created_at = self
            .canal_clock
            .as_deref()
            .map(SqliteStore::next_canal_instant);
        let group_id = group_thread_id.to_owned();
        let from_id = acting_agent_id.to_owned();
        let parsed_for_store = parsed.clone();
        let created_for_store = created_at.clone();
        let persisted = match service.submit(move |store| {
            persist_send_to_agent_checked(
                store,
                &group_id,
                &from_id,
                &parsed_for_store,
                priority_wake,
                created_for_store.as_deref(),
            )
        }) {
            Ok(call) => call.await,
            Err(err) => Err(err),
        };
        self.complete_send_to_agent(
            request,
            &parsed,
            pm_depth,
            priority_wake,
            downgraded,
            created_at,
            persisted,
            live,
        )
    }

    fn finish_send_to_agent_path_blocking(
        &mut self,
        request: ToolCallRequest,
        acting_agent_id: &str,
        persist_store: Option<&SqliteService>,
        group_canal_thread_id: Option<&str>,
        live: &mut Option<&mut ToolCallEndGuard>,
    ) -> GatewayOutcome {
        let (parsed, group_thread_id, service) =
            match self.validate_send_to_agent(&request, persist_store, group_canal_thread_id) {
                Ok(valid) => valid,
                Err(refused) => return *refused,
            };
        self.begin_tool_execution(&request, live);
        let pm_depth = self.peer_pm_hop_depth.next();
        let downgraded =
            parsed.priority_wake && !self.peer_pm_max_hop_depth.allows_priority_wake(pm_depth);
        let priority_wake = parsed.priority_wake && !downgraded;
        let created_at = self
            .canal_clock
            .as_deref()
            .map(SqliteStore::next_canal_instant);
        let group_id = group_thread_id.to_owned();
        let from_id = acting_agent_id.to_owned();
        let parsed_for_store = parsed.clone();
        let created_for_store = created_at.clone();
        let persisted = service.execute_blocking(move |store| {
            persist_send_to_agent_checked(
                store,
                &group_id,
                &from_id,
                &parsed_for_store,
                priority_wake,
                created_for_store.as_deref(),
            )
        });
        self.complete_send_to_agent(
            request,
            &parsed,
            pm_depth,
            priority_wake,
            downgraded,
            created_at,
            persisted,
            live,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn complete_send_to_agent(
        &mut self,
        request: ToolCallRequest,
        parsed: &crate::agent_peer_pm::SendToAgentParsed,
        pm_depth: HopDepth,
        priority_wake: bool,
        downgraded: bool,
        created_at: Option<String>,
        persisted: Result<PersistPeerPmOutcome, StoreError>,
        live: &mut Option<&mut ToolCallEndGuard>,
    ) -> GatewayOutcome {
        match persisted {
            Ok(outcome) => {
                if created_at.is_some() {
                    self.canal_clock = created_at;
                }
                let effective_priority = priority_wake && !outcome.recipient_parked;
                let note = if effective_priority {
                    SEND_TO_AGENT_PRIORITY_WAKE_NOTE
                } else if outcome.recipient_parked && parsed.priority_wake {
                    SEND_TO_AGENT_PARKED_RECIPIENT_NOTE
                } else {
                    SEND_TO_AGENT_HELD_WAKE_NOTE
                };
                let mut result = json!({
                    "delivered": "peer_inbox",
                    "to_agent_id": outcome.to_agent_id,
                    "priority_wake": effective_priority,
                    "bytes": parsed.message.len(),
                    "note": note
                });
                if effective_priority {
                    self.priority_pms_sent.push(PriorityPmSent {
                        to_agent_id: outcome.to_agent_id,
                        depth: pm_depth,
                    });
                }
                if outcome.recipient_parked && parsed.priority_wake {
                    result["priority_downgraded"] = json!("recipient_awaiting_approval");
                } else if downgraded {
                    result["priority_downgraded"] = json!("max_hop_depth");
                }
                self.record_tool_end(
                    RuntimeEvent::ToolEnd(ToolEnd {
                        call_id: request.call_id.clone(),
                        ok: true,
                        result,
                        ..Default::default()
                    }),
                    live,
                );
                self.trace.executed = true;
                GatewayOutcome::Executed {
                    call_id: request.call_id,
                }
            }
            Err(StoreError::BadRequest { detail }) => {
                let refused = self.refuse_send_to_agent_with_detail(&request, &detail);
                self.refuse_after_begin(&request, refused, live)
            }
            Err(err) => {
                self.record_tool_end(
                    RuntimeEvent::ToolEnd(ToolEnd {
                        call_id: request.call_id.clone(),
                        ok: false,
                        result: json!({
                            "error": "send_to_agent_failed",
                            "detail": err.to_string()
                        }),
                        ..Default::default()
                    }),
                    live,
                );
                self.trace.executed = true;
                GatewayOutcome::Executed {
                    call_id: request.call_id,
                }
            }
        }
    }

    fn refuse_send_to_agent(&mut self, request: &ToolCallRequest, reason: &str) -> GatewayOutcome {
        self.trace.audit_before_refuse = true;
        let bus_event = RuntimeEvent::ToolRefused(ToolRefused {
            call_id: request.call_id.clone(),
            tool_name: request.tool_name.clone(),
            reason: reason.into(),
            rule_id: TOOL_REFUSED_RULE_FAIL_CLOSED.into(),
            ..Default::default()
        });
        self.bus_events.push(bus_event.clone());
        GatewayOutcome::Refused {
            reason: match reason {
                "missing_message" => "missing_message",
                "missing_target" => "missing_target",
                "missing_priority" => "missing_priority",
                "one_target_per_call" => "one_target_per_call",
                "group_thread_unavailable" => "group_thread_unavailable",
                "peer_pm_store_unavailable" => "peer_pm_store_unavailable",
                _ => "send_to_agent_refused",
            },
            bus_event,
        }
    }

    fn refuse_send_to_agent_with_detail(
        &mut self,
        request: &ToolCallRequest,
        detail: &str,
    ) -> GatewayOutcome {
        self.trace.audit_before_refuse = true;
        let bus_event = RuntimeEvent::ToolRefused(ToolRefused {
            call_id: request.call_id.clone(),
            tool_name: request.tool_name.clone(),
            reason: detail.into(),
            rule_id: TOOL_REFUSED_RULE_FAIL_CLOSED.into(),
            ..Default::default()
        });
        self.bus_events.push(bus_event.clone());
        GatewayOutcome::Refused {
            reason: "send_to_agent_refused",
            bus_event,
        }
    }

    fn refuse_send_dm_to_user(
        &mut self,
        request: &ToolCallRequest,
        reason: &str,
    ) -> GatewayOutcome {
        self.trace.audit_before_refuse = true;
        let bus_event = RuntimeEvent::ToolRefused(ToolRefused {
            call_id: request.call_id.clone(),
            tool_name: request.tool_name.clone(),
            reason: reason.into(),
            rule_id: TOOL_REFUSED_RULE_FAIL_CLOSED.into(),
            ..Default::default()
        });
        self.bus_events.push(bus_event.clone());
        GatewayOutcome::Refused {
            reason: match reason {
                "missing_message" => "missing_message",
                "dm_store_unavailable" => "dm_store_unavailable",
                _ => "send_dm_to_user_refused",
            },
            bus_event,
        }
    }

    fn finish_allow_path(
        &mut self,
        request: ToolCallRequest,
        isolation: Option<&IsolationConfig>,
        live: &mut Option<&mut ToolCallEndGuard>,
    ) -> GatewayOutcome {
        self.trace.audit_before_execute = true;
        self.begin_tool_execution(&request, live);

        if let Some(config) = isolation {
            // Worker child panic/exit → `tool.start` then failed `tool.end` (never `tool.refused`).
            self.trace.audit_before_worker_isolation = true;
            self.trace.worker_isolation_attempted = true;
            let call_id = request.call_id.clone();
            let isolated = run_isolated_tool(&request, config);
            for event in isolated.bus_events {
                if matches!(event, RuntimeEvent::ToolEnd(_)) {
                    self.record_tool_end(event, live);
                } else if matches!(event, RuntimeEvent::ToolStart(_)) {
                    if !self.batch_has_tool_start(&call_id) {
                        self.buffer_bus_event(event);
                    }
                } else {
                    self.buffer_bus_event(event);
                }
            }
            self.trace.child_process_isolated = isolated.ran_in_child_process;
            self.trace.executed = true;
            return GatewayOutcome::Executed {
                call_id: request.call_id,
            };
        }

        self.finish_unknown_tool(request, live)
    }

    fn finish_unknown_tool(
        &mut self,
        request: ToolCallRequest,
        live: &mut Option<&mut ToolCallEndGuard>,
    ) -> GatewayOutcome {
        self.record_tool_end(tool_end_unknown_tool(&request), live);
        self.trace.executed = true;
        GatewayOutcome::Executed {
            call_id: request.call_id,
        }
    }

    fn finish_mcp_transport_unavailable(
        &mut self,
        request: ToolCallRequest,
        live: &mut Option<&mut ToolCallEndGuard>,
    ) -> GatewayOutcome {
        self.trace.audit_before_execute = true;
        self.begin_tool_execution(&request, live);
        self.record_tool_end(
            RuntimeEvent::ToolEnd(ToolEnd {
                call_id: request.call_id.clone(),
                ok: false,
                result: json!({
                    "error": "mcp_transport_unavailable",
                }),
                ..Default::default()
            }),
            live,
        );
        self.trace.executed = true;
        GatewayOutcome::Executed {
            call_id: request.call_id,
        }
    }

    fn record_audit(&mut self, audit_token: &str) {
        self.trace.audit_recorded = true;
        self.trace.last_audit_token = Some(audit_token.to_string());
    }

    /// Shared tool policy refusal: the tool is not offered on this turn (decide → audit → refuse).
    pub fn refuse_tool_not_offered(
        &mut self,
        request: &ToolCallRequest,
        audit_token: &str,
    ) -> GatewayOutcome {
        self.refuse_before_execution(
            audit_token,
            "tool_not_offered",
            tool_refused_not_offered(request),
        )
    }

    /// Fail-closed refusal when the decision could not be committed to the durable audit log.
    pub fn refuse_audit_unavailable(
        &mut self,
        request: &ToolCallRequest,
        audit_token: &str,
    ) -> GatewayOutcome {
        self.refuse_before_execution(
            audit_token,
            "audit_unavailable",
            ToolRefused {
                call_id: request.call_id.clone(),
                tool_name: request.tool_name.clone(),
                reason: "audit_unavailable".into(),
                rule_id: TOOL_REFUSED_RULE_AUDIT_UNAVAILABLE.into(),
                ..Default::default()
            },
        )
    }

    /// Refusal enforced by the deterministic Permissions policy engine (`Deny` or posture ceiling).
    pub fn refuse_permission_denied(
        &mut self,
        request: &ToolCallRequest,
        audit_token: &str,
        rule_id: &str,
        detail: &str,
    ) -> GatewayOutcome {
        let outcome = self.refuse_before_execution(
            audit_token,
            "permission_denied",
            ToolRefused {
                call_id: request.call_id.clone(),
                tool_name: request.tool_name.clone(),
                reason: detail.to_string(),
                rule_id: rule_id.to_string(),
                ..Default::default()
            },
        );
        self.store_model_only_tool_end(ToolEnd {
            call_id: request.call_id.clone(),
            ok: false,
            result: json!({
                "error": "permission_denied",
                "rule_id": rule_id,
                "reason": detail,
            }),
            ..Default::default()
        });
        outcome
    }

    fn refuse_before_execution(
        &mut self,
        audit_token: &str,
        reason: &'static str,
        refused: ToolRefused,
    ) -> GatewayOutcome {
        clear_gateway_call_batch(self);
        self.trace = GatewayTrace::default();
        self.record_audit(audit_token);
        self.trace.audit_before_refuse = true;
        let bus_event = RuntimeEvent::ToolRefused(refused);
        self.bus_events.push(bus_event.clone());
        GatewayOutcome::Refused { reason, bus_event }
    }

    /// Wall-clock budget cut before or during a tool body (shape matches the tool family).
    ///
    /// When `pre_execution_timeout` is true (item 3: budget zero or outer timeout before
    /// `begin_tool_execution`), the result is stored only in [`model_only_tool_end`] — no bus
    /// `tool.start` / `tool.end`. Never routes through [`record_tool_end`].
    ///
    /// When `pre_execution_timeout` is false, a batch `tool.start` must exist and a normal
    /// `tool.end` is recorded; if no start is present (e.g. simulated delay still running),
    /// The same model-only path applies without tripping [`record_tool_end`] assertions.
    pub fn finish_tool_wall_clock_timeout_with_live(
        &mut self,
        request: ToolCallRequest,
        pre_execution_timeout: bool,
        live: &mut Option<&mut ToolCallEndGuard>,
    ) -> GatewayOutcome {
        self.trace.audit_before_execute = true;
        let tool_end = ToolEnd {
            call_id: request.call_id.clone(),
            ok: false,
            result: wall_clock_timeout_tool_end_result(request.tool_name.as_str()),
            ..Default::default()
        };
        let batch_started = self.batch_has_tool_start(&request.call_id);
        if pre_execution_timeout {
            debug_assert!(
                !batch_started,
                "pre_execution wall timeout but batch already has tool.start for call_id={}",
                request.call_id
            );
        }
        if !pre_execution_timeout && batch_started {
            self.record_tool_end(RuntimeEvent::ToolEnd(tool_end), live);
        } else {
            // No handler ran for this call, so the batch still holds the previous call's events.
            clear_gateway_call_batch(self);
            self.trace = GatewayTrace::default();
            self.trace.audit_before_execute = true;
            self.store_model_only_tool_end(tool_end);
            if let Some(guard) = live {
                guard.disarm_without_end();
            }
        }
        self.trace.executed = true;
        GatewayOutcome::Executed {
            call_id: request.call_id,
        }
    }

    pub fn finish_tool_wall_clock_timeout(&mut self, request: ToolCallRequest) -> GatewayOutcome {
        let mut live = None;
        self.finish_tool_wall_clock_timeout_with_live(request, true, &mut live)
    }

    /// Finish a tool call that was cancelled mid-execution by user preemption / stop.
    pub fn finish_tool_preempted_with_live(
        &mut self,
        request: ToolCallRequest,
        live: &mut Option<&mut ToolCallEndGuard>,
    ) -> GatewayOutcome {
        self.trace.audit_before_execute = true;
        if let Some(guard) = live.as_deref_mut() {
            if guard.armed() {
                guard.finish_interrupted();
            } else {
                clear_gateway_call_batch(self);
                self.trace = GatewayTrace::default();
                self.trace.audit_before_execute = true;
                guard.disarm_without_end();
            }
        }
        self.store_model_only_tool_call_interrupted(&request.call_id, &request.tool_name);
        self.trace.executed = true;
        GatewayOutcome::Executed {
            call_id: request.call_id,
        }
    }

    fn record_mcp_invoke_events(
        &mut self,
        events: Vec<RuntimeEvent>,
        live: &mut Option<&mut ToolCallEndGuard>,
    ) {
        for event in events {
            if matches!(event, RuntimeEvent::ToolEnd(_)) {
                self.record_tool_end(event, live);
            } else {
                self.buffer_bus_event(event);
            }
        }
    }
}

fn wall_clock_timeout_tool_end_result(tool_name: &str) -> Value {
    if tool_name == crate::shell_exec::SHELL_EXEC_TOOL_NAME {
        json!({
            "exit_code": null,
            "signal": null,
            "stdout": "",
            "stderr": "",
            "timed_out": true,
            "truncated": false,
        })
    } else {
        json!({
            "error": "mcp_transport_failed",
            "detail": "timeout",
        })
    }
}

/// Policy rule id when the gateway refuses an explicit deny decision.
pub const TOOL_REFUSED_RULE_POLICY_DENIED: &str = "gateway.policy_denied";

/// Rule id when an MCP tool is not present in the agent grant table.
pub const TOOL_REFUSED_RULE_MCP_NOT_GRANTED: &str = "mcp.not_granted";

/// `tool.refused` bus payload when policy decision is missing.
pub fn tool_refused_missing_decision(request: &ToolCallRequest) -> ToolRefused {
    ToolRefused {
        call_id: request.call_id.clone(),
        tool_name: request.tool_name.clone(),
        reason: "missing_decision".into(),
        rule_id: TOOL_REFUSED_RULE_FAIL_CLOSED.into(),
        ..Default::default()
    }
}

/// `tool.refused` bus payload when policy decision is `allowed: false`.
pub fn tool_refused_policy_denied(request: &ToolCallRequest) -> ToolRefused {
    ToolRefused {
        call_id: request.call_id.clone(),
        tool_name: request.tool_name.clone(),
        reason: "policy_denied".into(),
        rule_id: TOOL_REFUSED_RULE_POLICY_DENIED.into(),
        ..Default::default()
    }
}

/// Rule id when the shared tool policy refuses a tool that was not offered on this turn.
pub const TOOL_REFUSED_RULE_TOOL_NOT_OFFERED: &str = "gateway.tool_not_offered";

/// Rule id when a tool decision could not be committed to the durable audit log.
pub const TOOL_REFUSED_RULE_AUDIT_UNAVAILABLE: &str = "gateway.audit_unavailable";

/// `tool.refused` bus payload for a tool outside this turn's offer (built-ins + approved catalog).
pub fn tool_refused_not_offered(request: &ToolCallRequest) -> ToolRefused {
    ToolRefused {
        call_id: request.call_id.clone(),
        tool_name: request.tool_name.clone(),
        reason: "tool_not_offered".into(),
        rule_id: TOOL_REFUSED_RULE_TOOL_NOT_OFFERED.into(),
        ..Default::default()
    }
}

/// Which MCP path approved a call (decides how an unknown tool is reported).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum McpRoute {
    /// Process-wide catalog: no per-agent grants.
    Shared,
    /// Per-agent grant table (ingress fixture path).
    Granted,
}

/// Proof that an MCP call passed decision → audit → grant checks. Only
/// [`Gateway::approve_mcp_call`] builds it, so the transport cannot be reached otherwise.
struct McpCallApproved {
    request: ToolCallRequest,
    route: McpRoute,
}

/// Outcome of the sync policy half of an MCP call.
enum McpApproval {
    Approved(McpCallApproved),
    Refused(GatewayOutcome),
}

fn tool_start_event(request: &ToolCallRequest) -> RuntimeEvent {
    let arguments = request.arguments.clone();
    RuntimeEvent::ToolStart(ToolStart {
        call_id: request.call_id.clone(),
        tool_name: request.tool_name.clone(),
        arguments,
        ..Default::default()
    })
}

fn tool_end_unknown_tool(request: &ToolCallRequest) -> RuntimeEvent {
    RuntimeEvent::ToolEnd(ToolEnd {
        call_id: request.call_id.clone(),
        ok: false,
        result: json!({
            "error": "unknown_tool",
            "tool_name": request.tool_name,
        }),
        ..Default::default()
    })
}

/// `tool.refused` when the MCP grant table has no matching `(agent_id, server_id, tool_name)`.
pub fn tool_refused_mcp_not_granted(request: &ToolCallRequest) -> ToolRefused {
    ToolRefused {
        call_id: request.call_id.clone(),
        tool_name: request.tool_name.clone(),
        reason: "mcp_not_granted".into(),
        rule_id: TOOL_REFUSED_RULE_MCP_NOT_GRANTED.into(),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool_worker::isolation_bus_contract::assert_gateway_failed_tool_start_then_end;
    use serde_json::json;

    fn expected_tool_refused_event(request: &ToolCallRequest) -> RuntimeEvent {
        RuntimeEvent::ToolRefused(tool_refused_missing_decision(request))
    }

    fn assert_tool_refused_wire_shape(
        event: &RuntimeEvent,
        request: &ToolCallRequest,
        reason: &str,
        rule_id: &str,
    ) {
        let wire: serde_json::Value =
            serde_json::to_value(event).expect("tool.refused must serialize for SSE");
        assert_eq!(
            wire.get("type").and_then(|v| v.as_str()),
            Some("tool.refused"),
            "refuse must surface krewos_events::RuntimeEvent with wire type tool.refused"
        );
        assert_eq!(wire.get("reason").and_then(|v| v.as_str()), Some(reason));
        assert_eq!(wire.get("rule_id").and_then(|v| v.as_str()), Some(rule_id));
        assert_eq!(
            wire.get("call_id").and_then(|v| v.as_str()),
            Some(request.call_id.as_str())
        );
        assert_eq!(
            wire.get("tool_name").and_then(|v| v.as_str()),
            Some(request.tool_name.as_str())
        );
    }

    #[test]
    fn refuses_without_decision() {
        let mut gateway = Gateway::new();
        let request = ToolCallRequest {
            call_id: "call-1".into(),
            tool_name: "web_search".into(),
            arguments: json!({}),
        };

        let expected_event = expected_tool_refused_event(&request);
        let outcome = gateway.handle_tool_call(request.clone(), None, None);

        assert_eq!(
            outcome,
            GatewayOutcome::Refused {
                reason: "missing_decision",
                bus_event: expected_event.clone(),
            }
        );
        assert!(
            !gateway.trace().executed,
            "execute must not run without an explicit decision"
        );
        assert!(
            !gateway.trace().audit_recorded,
            "audit record must be required before execute"
        );

        assert_eq!(
            gateway.bus_events(),
            std::slice::from_ref(&expected_event),
            "refuse path must also record the public tool.refused RuntimeEvent on the bus"
        );
        assert_tool_refused_wire_shape(
            &expected_event,
            &request,
            "missing_decision",
            TOOL_REFUSED_RULE_FAIL_CLOSED,
        );
    }

    #[test]
    fn refuse_returns_tool_refused_runtime_event() {
        let mut gateway = Gateway::new();
        let request = ToolCallRequest {
            call_id: "call-2".into(),
            tool_name: "bash".into(),
            arguments: json!({ "cmd": "ls" }),
        };

        let expected_event = expected_tool_refused_event(&request);
        let outcome = gateway.handle_tool_call(request.clone(), None, None);

        assert_eq!(
            outcome,
            GatewayOutcome::Refused {
                reason: "missing_decision",
                bus_event: expected_event.clone(),
            },
            "missing decision must return GatewayOutcome::Refused with RuntimeEvent::ToolRefused, not an internal-only refusal type"
        );
        assert_tool_refused_wire_shape(
            &expected_event,
            &request,
            "missing_decision",
            TOOL_REFUSED_RULE_FAIL_CLOSED,
        );
    }

    fn expected_tool_refused_policy_denied_event(request: &ToolCallRequest) -> RuntimeEvent {
        RuntimeEvent::ToolRefused(tool_refused_policy_denied(request))
    }

    fn sample_request(call_id: &str) -> ToolCallRequest {
        ToolCallRequest {
            call_id: call_id.into(),
            tool_name: "web_search".into(),
            arguments: json!({ "q": "krewos" }),
        }
    }

    fn allowed_decision(audit_token: &str) -> ToolDecision {
        ToolDecision {
            allowed: true,
            audit_token: audit_token.into(),
        }
    }

    fn denied_decision(audit_token: &str) -> ToolDecision {
        ToolDecision {
            allowed: false,
            audit_token: audit_token.into(),
        }
    }

    fn start_test_sqlite_service(store: SqliteStore) -> SqliteService {
        SqliteService::start(
            std::sync::Arc::new(std::sync::Mutex::new(store)),
            crate::store_service::QueueCapacity::default(),
        )
        .expect("sqlite service")
    }

    #[test]
    fn send_dm_from_group_canal_emits_dm_sent_on_bus() {
        use crate::agent_dm::SEND_DM_TO_USER_AUDIT_TOKEN;
        use krewos_events::RuntimeEvent;

        let dir = std::env::temp_dir().join(format!("gw-dm-sent-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let store = SqliteStore::open(dir.join("store.sqlite")).expect("open");
        store.migrate().expect("migrate");
        let jake = store.create_agent("Jake").expect("jake");
        let logan = store.create_agent("Logan").expect("logan");
        let (group, _) = store
            .create_group_thread(&[jake.id.clone(), logan.id.clone()])
            .expect("group");
        let agent = jake;
        let service = start_test_sqlite_service(store);
        let request = ToolCallRequest {
            call_id: "dm-call".into(),
            tool_name: SEND_DM_TO_USER_TOOL_NAME.into(),
            arguments: json!({ "message": "secret rule text for the user" }),
        };
        let mut gateway = Gateway::new();
        let outcome = gateway.handle_tool_call_for_agent(
            request,
            &agent.id,
            Some(allowed_decision(SEND_DM_TO_USER_AUDIT_TOKEN)),
            None,
            Some(&service),
            Some(&group.id),
        );
        assert!(
            matches!(outcome, GatewayOutcome::Executed { .. }),
            "send_dm must execute, got {outcome:?}"
        );
        let dm_sent = gateway
            .bus_events()
            .iter()
            .find(|event| matches!(event, RuntimeEvent::DmSent(_)));
        assert!(
            dm_sent.is_some(),
            "bus must include dm.sent, got {:?}",
            gateway.bus_events()
        );
        let RuntimeEvent::DmSent(payload) = dm_sent.expect("dm.sent") else {
            unreachable!();
        };
        assert_eq!(payload.group_thread_id, group.id);
        assert_eq!(payload.agent_id, agent.id);
        assert_eq!(payload.agent_name, "Jake");
        assert!(payload.preview.contains("secret rule"));
    }

    #[test]
    fn send_dm_without_group_canal_context_omits_dm_sent() {
        use crate::agent_dm::SEND_DM_TO_USER_AUDIT_TOKEN;
        use krewos_events::RuntimeEvent;

        let dir = std::env::temp_dir().join(format!("gw-dm-no-group-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let store = SqliteStore::open(dir.join("store.sqlite")).expect("open");
        store.migrate().expect("migrate");
        let agent = store.create_agent("Jake").expect("agent");
        let service = start_test_sqlite_service(store);
        let request = ToolCallRequest {
            call_id: "dm-call".into(),
            tool_name: SEND_DM_TO_USER_TOOL_NAME.into(),
            arguments: json!({ "message": "only on agent thread" }),
        };
        let mut gateway = Gateway::new();
        let outcome = gateway.handle_tool_call_for_agent(
            request,
            &agent.id,
            Some(allowed_decision(SEND_DM_TO_USER_AUDIT_TOKEN)),
            None,
            Some(&service),
            None,
        );
        assert!(matches!(outcome, GatewayOutcome::Executed { .. }));
        assert!(
            !gateway
                .bus_events()
                .iter()
                .any(|event| matches!(event, RuntimeEvent::DmSent(_))),
            "1:1 ingress must not emit dm.sent"
        );
    }

    #[tokio::test]
    async fn send_dm_when_sqlite_service_saturated_records_tool_end_error() {
        use crate::agent_dm::SEND_DM_TO_USER_AUDIT_TOKEN;

        let dir = std::env::temp_dir().join(format!("gw-dm-busy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let store = SqliteStore::open(dir.join("store.sqlite")).expect("open");
        store.migrate().expect("migrate");
        let agent = store.create_agent("Jake").expect("agent");
        let service = SqliteService::start(
            std::sync::Arc::new(std::sync::Mutex::new(store)),
            crate::store_service::QueueCapacity::new(1).expect("cap"),
        )
        .expect("service");
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let first = service
            .submit(move |_| {
                let _ = started_tx.send(());
                release_rx.recv().expect("release");
                Ok(())
            })
            .expect("first");
        started_rx.await.expect("started");
        let second = service.submit(|_| Ok(())).expect("queued");

        let mut gateway = Gateway::new();
        let mut live = None;
        let outcome = gateway
            .handle_tool_call_for_agent_with_live(
                ToolCallRequest {
                    call_id: "dm-busy".into(),
                    tool_name: SEND_DM_TO_USER_TOOL_NAME.into(),
                    arguments: json!({ "message": "queued behind saturated worker" }),
                },
                &agent.id,
                Some(allowed_decision(SEND_DM_TO_USER_AUDIT_TOKEN)),
                None,
                Some(&service),
                None,
                &mut live,
            )
            .await;
        assert!(matches!(outcome, GatewayOutcome::Executed { .. }));
        assert_eq!(gateway.last_tool_end_ok(), Some(false));
        assert_eq!(
            gateway.last_tool_end_result_json()["error"],
            json!("send_dm_to_user_failed")
        );

        release_tx.send(()).expect("release");
        first.await.expect("first");
        second.await.expect("second");
    }

    /// Decide → audit → execute: record decision `audit_token`, then execute (strict ordering).
    #[test]
    fn audit_before_execute_when_decision_allows() {
        let mut gateway = Gateway::new();
        let request = sample_request("call-allow-1");
        let audit_token = "audit-tok-allow-1";
        let decision = allowed_decision(audit_token);

        let outcome = gateway.handle_tool_call(request, Some(decision), None);

        assert!(
            matches!(outcome, GatewayOutcome::Executed { .. }),
            "allowed decision should execute after audit, got {outcome:?}"
        );
        assert!(
            gateway.trace().audit_recorded,
            "allow path must record audit when decision is Some(allowed: true)"
        );
        assert!(
            gateway.trace().executed,
            "allow path must execute after audit is recorded"
        );
        assert_eq!(
            gateway.trace().last_audit_token.as_deref(),
            Some(audit_token),
            "audit trail must store the decision audit_token"
        );
        assert!(
            gateway.trace().audit_before_execute,
            "audit (with audit_token) must complete before execute — not concurrent or after"
        );
        assert!(
            !gateway.trace().audit_before_refuse,
            "allow path must not mark audit-before-refuse"
        );
        assert_eq!(
            gateway.bus_events().len(),
            2,
            "allow path without isolation must emit tool.start then tool.end"
        );
        assert!(matches!(
            gateway.bus_events().first(),
            Some(RuntimeEvent::ToolStart(_))
        ));
        assert!(matches!(
            gateway.bus_events().get(1),
            Some(RuntimeEvent::ToolEnd(end))
                if !end.ok
                    && end.result.get("error").and_then(|v| v.as_str()) == Some("unknown_tool")
        ));
        assert!(
            !gateway
                .bus_events()
                .iter()
                .any(|ev| matches!(ev, RuntimeEvent::ToolRefused(_))),
            "allow path must not emit tool.refused"
        );
    }

    #[test]
    fn unknown_tool_returns_tool_end_error_for_model_loop() {
        let mut gateway = Gateway::new();
        let request = ToolCallRequest {
            call_id: "call-unknown".into(),
            tool_name: "tool_name".into(),
            arguments: json!({ "foo": "bar" }),
        };
        let outcome = gateway.handle_tool_call(
            request.clone(),
            Some(allowed_decision("audit-unknown")),
            None,
        );
        assert!(matches!(outcome, GatewayOutcome::Executed { .. }));
        assert_eq!(gateway.last_tool_end_ok(), Some(false));
        let result = gateway.last_tool_end_result_json();
        assert_eq!(
            result.get("error").and_then(|v| v.as_str()),
            Some("unknown_tool")
        );
        assert_eq!(
            result.get("tool_name").and_then(|v| v.as_str()),
            Some("tool_name")
        );
        assert_eq!(gateway.bus_events().len(), 2);
    }

    #[test]
    fn known_stay_silent_tool_unaffected_by_unknown_tool_gate() {
        use crate::agent_silence::STAY_SILENT_AUDIT_TOKEN;

        let mut gateway = Gateway::new();
        let request = ToolCallRequest {
            call_id: "call-silent".into(),
            tool_name: STAY_SILENT_TOOL_NAME.into(),
            arguments: json!({ "reason": "nothing to add" }),
        };
        let outcome = gateway.handle_tool_call_for_agent(
            request,
            "agent-a",
            Some(allowed_decision(STAY_SILENT_AUDIT_TOKEN)),
            None,
            None,
            None,
        );
        assert!(matches!(outcome, GatewayOutcome::StaySilent));
        assert!(
            !gateway
                .bus_events()
                .iter()
                .any(|ev| matches!(ev, RuntimeEvent::ToolEnd(_)))
        );
    }

    #[test]
    fn refuses_when_decision_denies_without_execute() {
        let mut gateway = Gateway::new();
        let request = sample_request("call-deny-1");
        let audit_token = "audit-tok-deny-1";
        let decision = denied_decision(audit_token);
        let expected_event = expected_tool_refused_policy_denied_event(&request);

        let outcome = gateway.handle_tool_call(request.clone(), Some(decision), None);

        assert_eq!(
            outcome,
            GatewayOutcome::Refused {
                reason: "policy_denied",
                bus_event: expected_event.clone(),
            },
            "denied decision must return Refused with the same tool.refused bus_event as #1 refuse contract"
        );
        assert!(
            gateway.trace().audit_recorded,
            "deny path must audit before refuse (decide → audit → refuse), not skip audit"
        );
        assert_eq!(
            gateway.trace().last_audit_token.as_deref(),
            Some(audit_token),
            "deny audit must record the decision audit_token"
        );
        assert!(
            gateway.trace().audit_before_refuse,
            "audit must complete before tool.refused on deny path"
        );
        assert!(
            !gateway.trace().audit_before_execute,
            "deny path must not execute after audit"
        );
        assert!(
            !gateway.trace().executed,
            "execute must not run when decision is Some(allowed: false)"
        );
        assert_eq!(
            gateway.bus_events(),
            std::slice::from_ref(&expected_event),
            "deny path must emit tool.refused on the public bus (not only block execute)"
        );
        assert_tool_refused_wire_shape(
            &expected_event,
            &request,
            "policy_denied",
            TOOL_REFUSED_RULE_POLICY_DENIED,
        );
    }

    #[cfg(unix)]
    fn assert_gateway_parent_survives_isolation_fault(config: IsolationConfig) {
        let mut gateway = Gateway::new();
        let request = sample_request("call-isolate-parent");
        let audit_token = "audit-tok-isolate-parent";
        let decision = allowed_decision(audit_token);

        let outcome = gateway.handle_tool_call(request, Some(decision), Some(&config));
        assert!(
            matches!(outcome, GatewayOutcome::Executed { .. }),
            "isolated tool child fault must not prevent gateway from returning an outcome, got {outcome:?}"
        );
        assert!(
            gateway.trace().child_process_isolated,
            "allow path with isolation must run the tool in a child process, not in the Axum parent"
        );
        assert_gateway_failed_tool_start_then_end(gateway.bus_events(), "call-isolate-parent");

        let follow_up = gateway.handle_tool_call(
            sample_request("call-isolate-parent-follow-up"),
            Some(allowed_decision("audit-tok-follow-up")),
            None,
        );
        assert!(
            matches!(follow_up, GatewayOutcome::Executed { .. }),
            "gateway parent must remain usable after an isolated child panic or non-zero exit"
        );
    }

    /// Child panic must not take down the gateway (Axum parent surrogate).
    #[cfg(unix)]
    #[test]
    fn child_panic_does_not_kill_gateway_parent() {
        assert_gateway_parent_survives_isolation_fault(IsolationConfig::child_panics());
    }

    /// Non-zero child exit must not take down the gateway parent.
    #[cfg(unix)]
    #[test]
    fn child_exit_nonzero_does_not_kill_gateway_parent() {
        assert_gateway_parent_survives_isolation_fault(IsolationConfig::child_exits_nonzero(42));
    }

    #[test]
    fn isolation_failure_emits_tool_end_failure_after_child_panic() {
        let mut gateway = Gateway::new();
        let request = sample_request("call-bus-panic");
        gateway.handle_tool_call(
            request,
            Some(allowed_decision("audit-tok-bus-panic")),
            Some(&IsolationConfig::child_panics()),
        );
        assert_gateway_failed_tool_start_then_end(gateway.bus_events(), "call-bus-panic");
    }

    #[test]
    fn isolation_failure_emits_tool_end_failure_after_child_exit_nonzero() {
        let mut gateway = Gateway::new();
        let request = sample_request("call-bus-exit");
        gateway.handle_tool_call(
            request,
            Some(allowed_decision("audit-tok-bus-exit")),
            Some(&IsolationConfig::child_exits_nonzero(1)),
        );
        assert_gateway_failed_tool_start_then_end(gateway.bus_events(), "call-bus-exit");
    }

    /// Decide → audit → execute ordering (#3) must hold when isolation is enabled.
    #[cfg(unix)]
    #[test]
    fn audit_recorded_before_isolated_worker_attempt() {
        let mut gateway = Gateway::new();
        let audit_token = "audit-tok-before-worker";
        let request = sample_request("call-audit-order");

        gateway.handle_tool_call(
            request,
            Some(allowed_decision(audit_token)),
            Some(&IsolationConfig::child_panics()),
        );

        assert!(
            gateway.trace().audit_recorded,
            "audit must be recorded on the allow + isolation path"
        );
        assert_eq!(
            gateway.trace().last_audit_token.as_deref(),
            Some(audit_token),
            "audit trail must store the decision audit_token before the worker attempt"
        );
        assert!(
            gateway.trace().audit_before_worker_isolation,
            "audit must complete before spawning or running the isolated worker"
        );
        assert!(
            gateway.trace().worker_isolation_attempted,
            "gateway must attempt isolated execution after audit on allow path"
        );
        assert!(
            gateway.trace().audit_before_execute,
            "decide → audit → execute ordering must still mark audit-before-execute"
        );
        assert!(
            gateway.trace().child_process_isolated,
            "execute attempt must run in an isolated child after audit is recorded"
        );
        assert_gateway_failed_tool_start_then_end(gateway.bus_events(), "call-audit-order");
    }

    fn max_depth_three() -> PeerPmMaxHopDepth {
        PeerPmMaxHopDepth::new(3).expect("in range")
    }

    fn send_to_agent_at_depth(
        label: &str,
        depth: crate::group_turn_orchestrator::HopDepth,
        max_depth: crate::turn_limits::PeerPmMaxHopDepth,
    ) -> (Gateway, SqliteStore, String, String) {
        let dir = std::env::temp_dir().join(format!("gw-peer-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("store.sqlite");
        let store = SqliteStore::open(&path).expect("open");
        store.migrate().expect("migrate");
        let morgan = store.create_agent("Morgan").expect("morgan");
        let jordan = store.create_agent("Jordan").expect("jordan");
        let (group, _) = store
            .create_group_thread(&[morgan.id.clone(), jordan.id.clone()])
            .expect("group");
        let service = start_test_sqlite_service(store);
        let mut gateway = Gateway::new()
            .with_peer_pm_hop_depth(depth)
            .with_peer_pm_max_hop_depth(max_depth);
        let outcome = gateway.handle_tool_call_for_agent(
            ToolCallRequest {
                call_id: "pm-call".into(),
                tool_name: SEND_TO_AGENT_TOOL_NAME.into(),
                arguments: json!({ "target": "Jordan", "message": "ping", "priority": true }),
            },
            &morgan.id,
            Some(allowed_decision(
                crate::agent_peer_pm::SEND_TO_AGENT_AUDIT_TOKEN,
            )),
            None,
            Some(&service),
            Some(&group.id),
        );
        assert!(
            matches!(outcome, GatewayOutcome::Executed { .. }),
            "{outcome:?}"
        );
        (
            gateway,
            SqliteStore::open(&path).expect("reopen"),
            group.id,
            jordan.id,
        )
    }

    fn tool_end_result(gateway: &Gateway) -> serde_json::Value {
        gateway
            .bus_events()
            .iter()
            .find_map(|event| match event {
                RuntimeEvent::ToolEnd(end) => Some(end.result.clone()),
                _ => None,
            })
            .expect("tool.end")
    }

    #[test]
    fn priority_pm_within_max_hop_depth_is_recorded_for_the_orchestrator() {
        use crate::group_turn_orchestrator::{HopDepth, PriorityPmSent};

        let (gateway, store, group_id, jordan_id) =
            send_to_agent_at_depth("within-depth", HopDepth::new(2), max_depth_three());
        let result = tool_end_result(&gateway);
        assert_eq!(result["priority_wake"], json!(true));
        assert_eq!(
            result["note"],
            json!(
                "Recipient will wake only after your current response finishes; they cannot run or reply during your tool loop—do not wait or send follow-up reminders."
            )
        );
        assert_eq!(
            gateway.priority_pms_sent(),
            &[PriorityPmSent {
                to_agent_id: jordan_id,
                depth: HopDepth::new(3),
            }]
        );
        assert_eq!(
            store
                .list_pending_priority_peer_wakes(&group_id)
                .expect("pending")
                .len(),
            1
        );
    }

    #[test]
    fn priority_pm_past_max_hop_depth_is_stored_held() {
        use crate::group_turn_orchestrator::HopDepth;

        let (gateway, store, group_id, jordan_id) =
            send_to_agent_at_depth("past-depth", HopDepth::new(3), max_depth_three());
        let result = tool_end_result(&gateway);
        assert_eq!(result["priority_wake"], json!(false));
        assert_eq!(result["priority_downgraded"], json!("max_hop_depth"));
        assert_eq!(
            result["note"],
            json!("Held in recipient inbox until their next group turn.")
        );
        assert!(gateway.priority_pms_sent().is_empty());
        assert!(
            store
                .list_pending_priority_peer_wakes(&group_id)
                .expect("pending")
                .is_empty()
        );
        assert_eq!(
            store
                .count_undelivered_peer_messages(&group_id, &jordan_id)
                .expect("count"),
            1,
            "the PM is kept as a held message, not dropped"
        );
    }

    #[test]
    fn send_to_agent_tool_end_names_the_resolved_recipient_for_whisper_filaments() {
        use crate::group_turn_orchestrator::HopDepth;

        let (gateway, _store, _group_id, jordan_id) =
            send_to_agent_at_depth("recipient-id", HopDepth::new(0), PeerPmMaxHopDepth::DEFAULT);
        assert_eq!(tool_end_result(&gateway)["to_agent_id"], json!(jordan_id));
    }

    #[test]
    fn default_max_hop_depth_wakes_through_depth_five_then_holds() {
        use crate::group_turn_orchestrator::HopDepth;

        let (gateway, ..) = send_to_agent_at_depth(
            "default-depth-5",
            HopDepth::new(4),
            PeerPmMaxHopDepth::DEFAULT,
        );
        assert_eq!(tool_end_result(&gateway)["priority_wake"], json!(true));

        let (gateway, ..) = send_to_agent_at_depth(
            "default-depth-6",
            HopDepth::new(5),
            PeerPmMaxHopDepth::DEFAULT,
        );
        assert_eq!(tool_end_result(&gateway)["priority_wake"], json!(false));
    }

    #[test]
    fn wall_clock_shell_budget_cut_uses_shell_timeout_shape() {
        use crate::shell_exec::SHELL_EXEC_TOOL_NAME;

        let mut gateway = Gateway::new();
        let request = ToolCallRequest {
            call_id: "shell-budget-cut".into(),
            tool_name: SHELL_EXEC_TOOL_NAME.into(),
            arguments: json!({ "command": "sleep 9" }),
        };
        let _outcome = gateway.finish_tool_wall_clock_timeout(request);
        assert!(
            gateway.bus_events().is_empty(),
            "wall timeout without begin must not emit batch tool events"
        );
        let result = gateway.last_tool_end_result_json();
        assert_eq!(result.get("timed_out"), Some(&json!(true)));
        assert_eq!(gateway.last_tool_end_ok(), Some(false));
    }

    fn assert_bus_events_each_end_has_prior_start(events: &[RuntimeEvent]) {
        use std::collections::HashMap;
        let mut start_idx: HashMap<String, usize> = HashMap::new();
        let mut end_ids: HashMap<String, usize> = HashMap::new();
        for (idx, event) in events.iter().enumerate() {
            match event {
                RuntimeEvent::ToolStart(start) => {
                    start_idx.insert(start.call_id.clone(), idx);
                }
                RuntimeEvent::ToolEnd(end) => {
                    end_ids.insert(end.call_id.clone(), idx);
                    let start = start_idx
                        .get(&end.call_id)
                        .expect("tool.end without matching tool.start in batch");
                    assert!(
                        *start < idx,
                        "tool.start must precede tool.end for {}",
                        end.call_id
                    );
                }
                _ => {}
            }
        }
        for call_id in start_idx.keys() {
            assert!(
                end_ids.contains_key(call_id),
                "tool.start without matching tool.end for {call_id}"
            );
        }
    }

    /// A refusal after `begin_tool_execution` already published a live `tool.start` must close it.
    #[tokio::test]
    async fn shared_mcp_refusal_after_begin_closes_live_start_with_one_end() {
        use futures::{FutureExt, StreamExt};

        let bus = crate::RuntimeEventBus::new();
        let mut live_events = Box::pin(bus.subscribe());
        let client =
            crate::mcp_transport::scripted_fixture_for_tests::connect_scripted_mcp_transport(
                8192,
                Duration::from_secs(5),
            );
        let mut guard = ToolCallEndGuard::new(bus.clone(), 8192, "agent-a", None);
        let mut gateway = Gateway::new();
        let request = ToolCallRequest {
            call_id: "call-shared-unknown".into(),
            tool_name: "not_in_shared_catalog".into(),
            arguments: json!({}),
        };
        let decision = ToolDecision {
            allowed: true,
            audit_token: "audit-shared-unknown".into(),
        };

        let outcome = {
            let mut live = Some(&mut guard);
            gateway
                .handle_shared_mcp_tool_call_with_live(
                    request.clone(),
                    &client,
                    Some(decision),
                    None,
                    None,
                    None,
                    &mut live,
                )
                .await
        };
        assert!(matches!(outcome, GatewayOutcome::Refused { .. }));
        assert!(!guard.armed(), "refusal after begin must claim the end");
        // Mirrors the agent loop: refusals disarm, then the guard drops.
        guard.disarm_without_end();
        drop(guard);

        let mut ends = Vec::new();
        let mut starts = 0;
        while let Some(Some(event)) = live_events.next().now_or_never() {
            match event {
                RuntimeEvent::ToolStart(s) if s.call_id == request.call_id => starts += 1,
                RuntimeEvent::ToolEnd(e) if e.call_id == request.call_id => ends.push(e),
                _ => {}
            }
        }
        assert_eq!(starts, 1);
        assert_eq!(ends.len(), 1, "one live tool.end closes the start");
        assert!(!ends[0].ok);
        assert_eq!(ends[0].result["error"], "mcp_not_granted");
        assert_eq!(gateway.bus_tool_end_count_for_call(&request.call_id), 1);
    }

    #[tokio::test]
    async fn granted_mcp_tool_missing_from_catalog_emits_one_start_one_end() {
        use std::collections::HashMap;
        use std::path::PathBuf;

        use crate::mcp_config::McpServerEndpoint;
        use crate::{McpClientSettings, McpTransportClient, ResolvedMcpServer};

        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/mcp_list_tools_stdio.py");
        let client = McpTransportClient::connect_catalog(
            vec![ResolvedMcpServer {
                approved_tools: None,
                name: "fixture-server".into(),
                endpoint: McpServerEndpoint::Stdio {
                    command: "python3".into(),
                    args: vec![script.to_string_lossy().into_owned()],
                    env: HashMap::new(),
                },
            }],
            McpClientSettings::default(),
        )
        .expect("stdio MCP catalog");

        let mut gateway = Gateway::new();
        let request = ToolCallRequest {
            call_id: "call-mcp-not-in-catalog".into(),
            tool_name: "fixture_not_advertised".into(),
            arguments: json!({}),
        };
        let target = McpToolTarget {
            agent_id: "agent-quinn".into(),
            server_id: "fixture-server".into(),
        };
        let mut grants = McpGrantTable::new();
        grants.grant(
            target.agent_id.as_str(),
            target.server_id.as_str(),
            request.tool_name.as_str(),
        );

        let outcome = gateway
            .handle_mcp_tool_call(
                request.clone(),
                &target,
                &grants,
                Some(allowed_decision("audit-mcp-ghost")),
                None,
                Some(&client),
                None,
                None,
                None,
            )
            .await;

        assert!(matches!(outcome, GatewayOutcome::Executed { .. }));
        let starts = gateway
            .bus_events()
            .iter()
            .filter(|e| matches!(e, RuntimeEvent::ToolStart(s) if s.call_id == request.call_id))
            .count();
        let ends = gateway
            .bus_events()
            .iter()
            .filter(|e| matches!(e, RuntimeEvent::ToolEnd(e) if e.call_id == request.call_id))
            .count();
        assert_eq!(starts, 1, "expected one batch tool.start");
        assert_eq!(ends, 1, "expected one batch tool.end");
        assert_bus_events_each_end_has_prior_start(gateway.bus_events());
        let end = gateway
            .bus_events()
            .iter()
            .find_map(|e| match e {
                RuntimeEvent::ToolEnd(end) if end.call_id == request.call_id => Some(end),
                _ => None,
            })
            .expect("tool.end");
        assert!(!end.ok);
        assert_eq!(
            end.result.get("error").and_then(|v| v.as_str()),
            Some("mcp_transport_failed")
        );
    }
}
