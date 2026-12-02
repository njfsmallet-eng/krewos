//! Agent loop: one-turn BYOK orchestration (text + optional tool via gateway).
//!
//! Publish only existing [`krewos_events::RuntimeEvent`] discriminants on
//! [`RuntimeEventBus`]. API keys stay off the bus
//! And out of logs.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use krewos_events::{
    AGENT_DETAIL_LLM_CALL, AGENT_DETAIL_TURN_DONE, AGENT_DETAIL_WAKE_QUEUED, AgentState,
    AgentStatus, MessageDelta, RuntimeEvent,
};
use serde_json::Value;

use crate::agent_dm::{
    SEND_DM_TO_USER_AUDIT_TOKEN, SEND_DM_TO_USER_TOOL_NAME, ingress_agent_tools_openai_wire,
};
use crate::agent_identity::{CanalReplyStreamGate, sanitize_group_canal_assistant_reply};
use crate::agent_peer_pm::{SEND_TO_AGENT_AUDIT_TOKEN, SEND_TO_AGENT_TOOL_NAME};
use crate::agent_silence::{
    STAY_SILENT_AUDIT_TOKEN, STAY_SILENT_NOT_OFFERED_TOOL_RESULT, STAY_SILENT_TOOL_NAME,
};
use crate::gateway::TOOL_REFUSED_RULE_TOOL_NOT_OFFERED;
use crate::gateway::{Gateway, GatewayOutcome, ToolCallRequest, ToolDecision};
use crate::group_canal_multi_round::group_canal_assistant_reply_is_silent;
use crate::mcp_grants::{McpGrantTable, McpToolTarget};
use crate::mcp_transport::{
    McpTransportClient, StdioWakeToken, cap_runtime_event_tool_end_for_sse,
};
use crate::openai_compat::{
    ChatCompletionMessage, OpenAiCompatError, OpenAiCompatProvider, OpenAiCompatToolCall,
    OpenAiCompatTurnResult, PROVIDER_UNAUTHORIZED_DETAIL, PROVIDER_UPSTREAM_FAILED_DETAIL,
    ToolOffer, UpstreamFailureKind,
};
use crate::shell_exec::{SHELL_EXEC_AUDIT_TOKEN, SHELL_EXEC_TOOL_NAME, ShellExecConfig};
use crate::store::{ToolAuditDecision, ToolAuditOutcome};
use crate::store_service::SqliteService;
use crate::tool_bus::RuntimeEventBus;
use crate::tool_call_bus::ToolCallEndGuard;
use crate::tool_policy::{TOOL_POLICY_AUDIT_TOKEN, TurnToolPolicy};
use crate::tool_worker::IsolationConfig;
use crate::turn_limits::{
    AgentToolTimeBudgetSecs, MCP_TOOL_RESULT_MAX_CHARS_DEFAULT, ToolLoopMax, TurnToolCallsMax,
    truncate_mcp_tool_result_text,
};

/// Appended before the final tool-less pass once [`ToolLoopMax`] round-trips are spent.
pub const TOOL_LOOP_EXHAUSTED_SYSTEM_HINT: &str = "Your tool-call budget for this turn is spent. Do not call tools. Reply now from the tool results above; if the task is unfinished, say briefly what remains.";

/// Appended before the final tool-less pass once the per-wake tool wall-clock budget is spent.
pub const TOOL_TIME_BUDGET_EXHAUSTED_SYSTEM_HINT: &str = "The tool time budget for this turn is exhausted. Do not call tools; answer with what you have.";

/// Appended for the single post-tool recovery pass when a model emits an empty completion or a
/// recoverable generation glitch after executing non-messaging tools.
pub const POST_TOOL_RECOVERY_SYSTEM_HINT: &str = "Your previous response after running tools was empty or contained a malformed tool call. Do not call diagnostic tools again; synthesize and reply now from the tool results above.";

/// Variant of [`POST_TOOL_RECOVERY_SYSTEM_HINT`] when `stay_silent` is offered on the wake.
pub const POST_TOOL_RECOVERY_WITH_STAY_SILENT_SYSTEM_HINT: &str = "Your previous response after running tools was empty or contained a malformed tool call. Reply now from the tool results above, or call stay_silent if nothing should be posted.";

/// Tool result JSON when a tool call is skipped because the wake budget was already spent.
pub const TOOL_TIME_BUDGET_EXHAUSTED_TOOL_RESULT: &str = r#"{"timed_out":true}"#;

/// Tool result JSON when a tool call is skipped because the per-turn tool-call count ceiling was reached.
pub const TOOL_CALL_BUDGET_EXHAUSTED_TOOL_RESULT: &str =
    r#"{"error":"tool_call_budget_exhausted"}"#;

fn tool_time_budget_exhausted_result_text() -> String {
    TOOL_TIME_BUDGET_EXHAUSTED_TOOL_RESULT.to_string()
}

fn tool_call_budget_exhausted_result_text() -> String {
    TOOL_CALL_BUDGET_EXHAUSTED_TOOL_RESULT.to_string()
}

#[cfg(feature = "test-seams")]
fn record_budget_skipped_tool_trace_sink(
    test_seams: &OneTurnTestSeams,
    debug_turn_id: Option<&str>,
    call_id: &str,
    tool_name: &str,
) {
    if let Some(sink) = &test_seams.budget_skipped_tool_trace
        && let Ok(mut records) = sink.lock()
    {
        records.push(BudgetSkippedToolTraceRecord {
            turn_id: debug_turn_id.unwrap_or("").to_string(),
            call_id: call_id.to_string(),
            tool_name: tool_name.to_string(),
        });
    }
}

fn trace_tool_time_budget_skipped(
    debug_turn_id: Option<&str>,
    acting_agent_id: &str,
    call_id: &str,
    tool_name: &str,
) {
    crate::turn_trace::log_tool_call_with_turn_id(
        debug_turn_id.unwrap_or(""),
        acting_agent_id,
        call_id,
        tool_name,
        "timed_out",
        "",
        Some(false),
    );
}

#[cfg(feature = "test-seams")]
fn tool_budget_charge(
    test_delay: Option<Duration>,
    elapsed: Duration,
    max_wall: Duration,
) -> Duration {
    if let Some(delay) = test_delay {
        return delay.min(max_wall);
    }
    elapsed.min(max_wall)
}

#[cfg(feature = "test-seams")]
async fn await_simulated_tool_delay(delay: Option<Duration>) {
    if let Some(delay) = delay {
        tokio::time::sleep(delay).await;
    }
}

#[cfg(not(feature = "test-seams"))]
async fn await_simulated_tool_delay(_delay: Option<Duration>) {}

fn test_seams_exec_delay(seams: &OneTurnTestSeams) -> Option<Duration> {
    #[cfg(feature = "test-seams")]
    {
        seams.tool_exec_test_delay
    }
    #[cfg(not(feature = "test-seams"))]
    {
        let _ = seams;
        None
    }
}

fn wake_tool_budget_secs(request: &OneTurnRequest) -> u64 {
    #[cfg(feature = "test-seams")]
    if let Some(secs) = request.test_seams.tool_wake_budget_secs_override {
        return secs;
    }
    request.tool_time_budget_secs.get()
}

/// Per-call wall ceiling when no MCP client or shell config supplies a tighter limit.
/// Same wall budget as [`McpCallTimeout::DEFAULT`] (shell uses [`ShellExecConfig`] when set).
const DEFAULT_TOOL_CALL_WALL_TIMEOUT: Duration = Duration::from_secs(120);

/// Publishes gateway events that are not `tool.start` / `tool.end` (those go live during execution).
pub(crate) fn publish_gateway_aux_tool_events(
    gateway: &Gateway,
    publish: &dyn Fn(RuntimeEvent),
    mcp_result_max_chars: usize,
) {
    for event in gateway.bus_events() {
        match event {
            RuntimeEvent::ToolStart(_) | RuntimeEvent::ToolEnd(_) => {}
            other => {
                publish(cap_runtime_event_tool_end_for_sse(
                    other.clone(),
                    mcp_result_max_chars,
                ));
            }
        }
    }
}

fn offered_stay_silent_in_batch(offer_stay_silent: bool, tool_calls: &[ToolCallRequest]) -> bool {
    offer_stay_silent
        && tool_calls
            .iter()
            .any(|tc| tc.tool_name == STAY_SILENT_TOOL_NAME)
}

/// Audit token before shared-catalog MCP execute.
pub const MCP_SHARED_AUDIT_TOKEN: &str = "audit-mcp-shared";

/// BYOK credentials supplied at call time (never logged, never on the bus).
#[derive(Clone)]
pub struct ByokCredentials {
    provider_id: String,
    api_key: String,
}

impl ByokCredentials {
    pub fn new(provider_id: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self {
            provider_id: provider_id.into(),
            api_key: api_key.into(),
        }
    }

    pub fn provider_id(&self) -> &str {
        &self.provider_id
    }

    /// In-process provider stub only — must not be published or logged.
    pub(crate) fn api_key(&self) -> &str {
        &self.api_key
    }
}

impl std::fmt::Debug for ByokCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ByokCredentials")
            .field("provider_id", &self.provider_id)
            .field("api_key", &"<redacted>")
            .finish()
    }
}

/// Deterministic BYOK LLM stub (no network). The key is passed per call, never stored on the stub.
#[derive(Debug, Clone)]
pub struct StubByokProvider {
    pub reply_text: String,
    /// When set, the stub model requests a tool invocation for the gateway path.
    pub tool_call: Option<ToolCallRequest>,
    /// Integration tests: return `replies[i]` for the i-th `complete_one_turn` call (missing → empty).
    sequential_replies: Option<Arc<Vec<String>>>,
    sequential_index: Arc<AtomicUsize>,
    /// Integration tests: optional tool call per sequential stub completion.
    sequential_tool_calls: Option<Arc<Vec<Option<ToolCallRequest>>>>,
    /// Integration tests: multiple tool calls in one LLM pass per step.
    sequential_tool_batches: Option<Arc<Vec<Vec<ToolCallRequest>>>>,
    /// Integration tests: when set, every stub completion records the compiled prompt.
    captured_prompts: Option<Arc<Mutex<Vec<Vec<ChatCompletionMessage>>>>>,
    /// Integration tests: records [`ToolOffer`] passed on each stub LLM step.
    captured_tool_offers: Option<Arc<Mutex<Vec<crate::openai_compat::ToolOffer>>>>,
}

impl StubByokProvider {
    pub fn with_reply(reply_text: impl Into<String>) -> Self {
        Self {
            reply_text: reply_text.into(),
            tool_call: None,
            sequential_replies: None,
            sequential_index: Arc::new(AtomicUsize::new(0)),
            sequential_tool_calls: None,
            sequential_tool_batches: None,
            captured_prompts: None,
            captured_tool_offers: None,
        }
    }

    pub fn with_sequential_replies(replies: Vec<String>) -> Self {
        Self {
            reply_text: String::new(),
            tool_call: None,
            sequential_replies: Some(Arc::new(replies)),
            sequential_index: Arc::new(AtomicUsize::new(0)),
            sequential_tool_calls: None,
            sequential_tool_batches: None,
            captured_prompts: None,
            captured_tool_offers: None,
        }
    }

    /// Like [`with_sequential_replies`] with per-call optional tool requests.
    pub fn with_sequential_replies_and_tools(
        replies: Vec<String>,
        tool_calls: Vec<Option<ToolCallRequest>>,
    ) -> Self {
        Self {
            reply_text: String::new(),
            tool_call: None,
            sequential_replies: Some(Arc::new(replies)),
            sequential_index: Arc::new(AtomicUsize::new(0)),
            sequential_tool_calls: Some(Arc::new(tool_calls)),
            sequential_tool_batches: None,
            captured_prompts: None,
            captured_tool_offers: None,
        }
    }

    /// Like [`with_sequential_replies`] with multiple tool calls per LLM pass.
    pub fn with_sequential_replies_and_tool_batches(
        replies: Vec<String>,
        batches: Vec<Vec<ToolCallRequest>>,
    ) -> Self {
        Self {
            reply_text: String::new(),
            tool_call: None,
            sequential_replies: Some(Arc::new(replies)),
            sequential_index: Arc::new(AtomicUsize::new(0)),
            sequential_tool_calls: None,
            sequential_tool_batches: Some(Arc::new(batches)),
            captured_prompts: None,
            captured_tool_offers: None,
        }
    }

    pub fn with_reply_and_tool(reply_text: impl Into<String>, tool_call: ToolCallRequest) -> Self {
        Self {
            reply_text: reply_text.into(),
            tool_call: Some(tool_call),
            sequential_replies: None,
            sequential_index: Arc::new(AtomicUsize::new(0)),
            sequential_tool_calls: None,
            sequential_tool_batches: None,
            captured_prompts: None,
            captured_tool_offers: None,
        }
    }

    /// Record every compiled prompt passed to this stub (shared across clones).
    pub fn with_prompt_capture(mut self) -> Self {
        self.captured_prompts = Some(Arc::new(Mutex::new(Vec::new())));
        self
    }

    /// Record every [`ToolOffer`] on each stub LLM step (shared across clones).
    pub fn with_tool_offer_capture(mut self) -> Self {
        self.captured_tool_offers = Some(Arc::new(Mutex::new(Vec::new())));
        self
    }

    /// Prompts recorded since construction, in call order (empty when capture is off).
    pub fn captured_prompts(&self) -> Vec<Vec<ChatCompletionMessage>> {
        self.captured_prompts
            .as_ref()
            .map(|log| {
                log.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone()
            })
            .unwrap_or_default()
    }

    fn record_prompt(&self, messages: &[ChatCompletionMessage]) {
        if let Some(log) = &self.captured_prompts {
            log.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(messages.to_vec());
        }
    }

    pub fn record_tool_offer(&self, offer: &crate::openai_compat::ToolOffer) {
        if let Some(log) = &self.captured_tool_offers {
            log.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(offer.clone());
        }
    }

    /// Tool offers recorded since construction (empty when capture is off).
    pub fn captured_tool_offers(&self) -> Vec<crate::openai_compat::ToolOffer> {
        self.captured_tool_offers
            .as_ref()
            .map(|log| {
                log.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone()
            })
            .unwrap_or_default()
    }

    /// Single completion for one user turn (in-process stub; key never stored).
    pub fn complete_one_turn(&self, _api_key: &str, _user_message: &str) -> String {
        if let Some(seq) = &self.sequential_replies {
            let index = self.sequential_index.fetch_add(1, Ordering::SeqCst);
            return seq.get(index).cloned().unwrap_or_default();
        }
        self.reply_text.clone()
    }

    fn sequential_tool_call(&self) -> Option<ToolCallRequest> {
        if let Some(seq) = &self.sequential_tool_calls {
            let index = self.sequential_index.load(Ordering::SeqCst);
            let prev = if index == 0 { 0 } else { index - 1 };
            return seq.get(prev).and_then(|t| t.clone());
        }
        None
    }

    /// One LLM step for the ingress tool loop (advances sequential reply index when configured).
    pub fn complete_step(
        &self,
        api_key: &str,
        user_message: &str,
    ) -> (String, Vec<ToolCallRequest>) {
        let reply = self.complete_one_turn(api_key, user_message);
        let tools = self.tools_for_current_step();
        (reply, tools)
    }

    fn tools_for_current_step(&self) -> Vec<ToolCallRequest> {
        if let Some(batches) = &self.sequential_tool_batches {
            let index = self.sequential_index.load(Ordering::SeqCst);
            let prev = if index == 0 { 0 } else { index - 1 };
            return batches.get(prev).cloned().unwrap_or_default();
        }
        self.sequential_tool_call()
            .or_else(|| self.tool_call.clone())
            .into_iter()
            .collect()
    }
}

/// Policy, isolation, and optional MCP routing for a tool requested during one turn.
#[derive(Clone)]
pub struct OneTurnToolGateway {
    pub decision: Option<ToolDecision>,
    pub isolation: Option<IsolationConfig>,
    pub mcp_target: Option<McpToolTarget>,
    pub mcp_grants: Option<McpGrantTable>,
    /// Stdio MCP invoke for ingress MVP (when set, grant-hit uses transport instead of stub execute).
    pub mcp_transport: Option<Arc<McpTransportClient>>,
    /// Per-turn stdio restart budget (set once at the start of [`run_one_turn`]).
    pub stdio_wake_token: Option<StdioWakeToken>,
    pub transport_invoke_probe: Option<Arc<AtomicUsize>>,
    /// When set, group-canal agent tools persist through this SQLite service.
    pub dm_persist_store: Option<SqliteService>,
    pub group_canal_thread_id: Option<String>,
}

impl std::fmt::Debug for OneTurnToolGateway {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OneTurnToolGateway")
            .field("decision", &self.decision)
            .field("isolation", &self.isolation)
            .field("mcp_target", &self.mcp_target)
            .field("mcp_grants", &self.mcp_grants)
            .field(
                "mcp_transport",
                &self.mcp_transport.as_ref().map(|_| "<connected>"),
            )
            .field(
                "transport_invoke_probe",
                &self.transport_invoke_probe.as_ref().map(|_| "<probe>"),
            )
            .field(
                "dm_persist_store",
                &self.dm_persist_store.as_ref().map(|_| "<sqlite>"),
            )
            .field("group_canal_thread_id", &self.group_canal_thread_id)
            .field("stdio_wake_token", &self.stdio_wake_token)
            .finish()
    }
}

/// Which LLM backend executes a one-turn request (stub for offline tests, OpenAI-compat default).
#[derive(Debug, Clone)]
pub enum OneTurnLlmBackend {
    Stub(StubByokProvider),
    OpenAiCompatible(OpenAiCompatProvider),
}

#[derive(Debug, Clone)]
pub struct OneTurnRequest {
    pub conversation_id: String,
    pub parent_message_id: String,
    pub user_text: String,
    /// Server-loaded skill instructions (never from POST body blobs).
    pub skill_instructions: Option<String>,
    /// OpenAI-compatible chat messages for this completion (transcript reload + trim).
    pub compiled_chat_messages: Vec<ChatCompletionMessage>,
    pub byok: Option<ByokCredentials>,
    pub llm: OneTurnLlmBackend,
    /// When present with a stub provider tool call, the loop must route through [`Gateway`].
    pub tool_gateway: Option<OneTurnToolGateway>,
    /// Offer `send_dm_to_user` on group canal turns (OpenAI-compat and stub).
    pub offer_send_dm_to_user_tool: bool,
    /// Offer `send_to_agent` on group canal turns (OpenAI-compat and stub).
    pub offer_send_to_agent_tool: bool,
    /// Offer `stay_silent` on group canal wakes (not DM).
    pub offer_stay_silent_tool: bool,
    /// SQLite service for group-canal agent tools (`send_dm_to_user`, `send_to_agent`).
    pub dm_persist_store: Option<SqliteService>,
    /// Group canal thread id for hors-canal tool persistence and peer PM delivery.
    pub group_canal_thread_id: Option<String>,
    /// Thread the turn runs in (DM or group canal); scopes every published lifecycle event.
    pub thread_id: Option<String>,
    /// Group canal: acting member display name whose leading `Name:` label is stripped before SSE + return.
    pub group_canal_reply_sanitize: Option<String>,
    /// When set (group canal), use for `message.delta` + completed outcome instead of the 1:1 MVP id.
    pub assistant_message_id: Option<String>,
    /// When set with [`assistant_message_id`], stable list order matches canal wake start (not persist time).
    pub assistant_message_created_at: Option<String>,
    /// LLM↔tool round-trips before the final tool-less pass (from [`crate::TurnLimits`]).
    pub tool_loop_max: ToolLoopMax,
    /// Cumulative tool execution wall time per wake (from [`crate::TurnLimits`]).
    pub tool_time_budget_secs: AgentToolTimeBudgetSecs,
    /// OpenAI `tools[]` entries from the process-wide MCP catalog (when configured).
    pub mcp_openai_tools: Option<Value>,
    /// Per-result truncation cap before the next model message (from [`crate::TurnLimits`]).
    pub mcp_tool_result_max_chars: Option<usize>,
    /// Same id as ingress `turn.start` for correlating `turn.tool` DEBUG lines.
    pub debug_turn_id: Option<String>,
    /// When set, offer `shell_exec` and run its calls in the sandbox (`None` = disabled).
    pub shell_exec: Option<Arc<ShellExecConfig>>,
    /// Optional test knobs; production ingress uses [`OneTurnTestSeams::default()`].
    pub test_seams: OneTurnTestSeams,
}

/// Optional integration-test knobs (`test-seams` feature only).
#[derive(Debug, Clone, Default)]
pub struct OneTurnTestSeams {
    #[cfg(feature = "test-seams")]
    pub tool_exec_test_delay: Option<Duration>,
    #[cfg(feature = "test-seams")]
    pub tool_wake_budget_secs_override: Option<u64>,
    #[cfg(feature = "test-seams")]
    pub budget_skipped_tool_trace:
        Option<std::sync::Arc<std::sync::Mutex<Vec<BudgetSkippedToolTraceRecord>>>>,
    #[cfg(feature = "test-seams")]
    pub shell_exec_record_seams: Option<crate::tool_call_bus::ShellExecRecordSeams>,
}

/// Recorded by [`trace_tool_time_budget_skipped`] when [`OneTurnTestSeams::budget_skipped_tool_trace`] is set.
#[cfg(feature = "test-seams")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetSkippedToolTraceRecord {
    pub turn_id: String,
    pub call_id: String,
    pub tool_name: String,
}

#[cfg(feature = "test-seams")]
impl OneTurnTestSeams {
    pub fn with_simulated_tool_delay(
        delay: Duration,
        wake_budget_secs_override: Option<u64>,
    ) -> Self {
        Self {
            tool_exec_test_delay: Some(delay),
            tool_wake_budget_secs_override: wake_budget_secs_override,
            budget_skipped_tool_trace: None,
            shell_exec_record_seams: None,
        }
    }

    pub fn with_budget_skipped_tool_trace(
        delay: Duration,
        wake_budget_secs_override: Option<u64>,
        trace: std::sync::Arc<std::sync::Mutex<Vec<BudgetSkippedToolTraceRecord>>>,
    ) -> Self {
        Self {
            tool_exec_test_delay: Some(delay),
            tool_wake_budget_secs_override: wake_budget_secs_override,
            budget_skipped_tool_trace: Some(trace),
            shell_exec_record_seams: None,
        }
    }
}

impl OneTurnRequest {
    /// Acting agent and thread every event of this turn is attributed to.
    pub fn scope(&self) -> (&str, Option<&str>) {
        (
            self.conversation_id.as_str(),
            self.thread_id
                .as_deref()
                .or(self.group_canal_thread_id.as_deref()),
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OneTurnOutcome {
    Completed {
        assistant_message_id: String,
        assistant_text: String,
        assistant_message_created_at: Option<String>,
    },
    RefusedMissingByok,
    /// Provider HTTP / transport failure (classified at the OpenAI-compat client).
    FailedUpstream {
        kind: UpstreamFailureKind,
        /// Raw upstream detail for tracing (`turn.end`); never exposed on the HTTP JSON wire.
        detail: String,
    },
    RefusedSkillNotFound,
    RefusedAgentNotFound,
}

const BYOK_REFUSE_DETAIL: &str = "byok_required";
pub const AGENT_NOT_FOUND_DETAIL: &str = "agent_not_found";

#[derive(Debug)]
struct TurnBudgetInner {
    total_time: Duration,
    spent_time: Duration,
    max_tool_calls: usize,
    used_tool_calls: usize,
    stdio_wake_token: Option<StdioWakeToken>,
}

/// Shared tool-execution wall-time budget, tool-call count ceiling, and stdio MCP restart token
/// Across all wakes and tool batches of a single user turn.
#[derive(Debug, Clone)]
pub struct SharedTurnBudget {
    inner: Arc<Mutex<TurnBudgetInner>>,
}

impl SharedTurnBudget {
    pub fn new(total_time: Duration, max_tool_calls: TurnToolCallsMax) -> Self {
        Self {
            inner: Arc::new(Mutex::new(TurnBudgetInner {
                total_time,
                spent_time: Duration::ZERO,
                max_tool_calls: max_tool_calls.get(),
                used_tool_calls: 0,
                stdio_wake_token: None,
            })),
        }
    }

    pub fn remaining_time(&self) -> Duration {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.total_time.saturating_sub(guard.spent_time)
    }

    pub fn is_time_exhausted(&self) -> bool {
        self.remaining_time().is_zero()
    }

    pub fn used_tool_calls(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .used_tool_calls
    }

    pub fn is_calls_exhausted(&self) -> bool {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.used_tool_calls >= guard.max_tool_calls
    }

    pub(crate) fn try_consume_tool_call(&self) -> bool {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.used_tool_calls >= guard.max_tool_calls {
            return false;
        }
        guard.used_tool_calls += 1;
        true
    }

    pub(crate) fn record_time(&self, elapsed: Duration) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.spent_time = (guard.spent_time + elapsed).min(guard.total_time);
    }

    pub(crate) fn effective_timeout(&self, per_call: Duration) -> Duration {
        self.remaining_time().min(per_call)
    }

    #[cfg(feature = "test-seams")]
    pub(crate) fn override_total_time(&self, total_time: Duration) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.total_time = total_time;
    }

    pub(crate) fn stdio_wake_token_for(&self, client: &McpTransportClient) -> StdioWakeToken {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard
            .stdio_wake_token
            .get_or_insert_with(|| client.begin_stdio_wake())
    }
}

#[cfg(test)]
#[derive(Debug, Clone, Copy)]
struct AgentWakeToolTimeBudget {
    total: Duration,
    spent: Duration,
}

#[cfg(test)]
impl AgentWakeToolTimeBudget {
    fn new(secs: u64) -> Self {
        Self {
            total: Duration::from_secs(secs),
            spent: Duration::ZERO,
        }
    }

    fn remaining(&self) -> Duration {
        self.total.saturating_sub(self.spent)
    }

    fn is_exhausted(&self) -> bool {
        self.remaining().is_zero()
    }

    fn record(&mut self, elapsed: Duration) {
        self.spent = (self.spent + elapsed).min(self.total);
    }

    fn effective_timeout(&self, per_call: Duration) -> Duration {
        self.remaining().min(per_call)
    }
}

fn per_call_wall_timeout(
    tool_name: &str,
    shell_exec: Option<&ShellExecConfig>,
    mcp_client: Option<&McpTransportClient>,
) -> Duration {
    if tool_name == SHELL_EXEC_TOOL_NAME {
        return shell_exec
            .map(ShellExecConfig::timeout)
            .unwrap_or(DEFAULT_TOOL_CALL_WALL_TIMEOUT);
    }
    if mcp_client.is_some_and(|c| c.has_tool(tool_name)) {
        return mcp_client
            .map(McpTransportClient::call_timeout)
            .unwrap_or(DEFAULT_TOOL_CALL_WALL_TIMEOUT);
    }
    DEFAULT_TOOL_CALL_WALL_TIMEOUT
}

struct OneLlmPass {
    reply: String,
    tool_calls: Vec<ToolCallRequest>,
    tool_thought_signatures: std::collections::BTreeMap<String, String>,
}

fn ingress_tools_offered(request: &OneTurnRequest) -> bool {
    request.offer_send_dm_to_user_tool
        || request.offer_send_to_agent_tool
        || request.offer_stay_silent_tool
        || request.shell_exec.is_some()
        || request.mcp_openai_tools.is_some()
}

fn merge_openai_tool_offers(agent: Option<Value>, mcp: Option<Value>) -> Option<Value> {
    match (agent, mcp) {
        (None, None) => None,
        (Some(one), None) | (None, Some(one)) => Some(one),
        (Some(agent), Some(mcp)) => {
            let mut tools = agent.as_array().cloned().unwrap_or_default();
            if let Some(extra) = mcp.as_array() {
                tools.extend(extra.iter().cloned());
            }
            Some(Value::Array(tools))
        }
    }
}

fn mcp_tool_result_max_chars(request: &OneTurnRequest) -> usize {
    request
        .mcp_tool_result_max_chars
        .unwrap_or(MCP_TOOL_RESULT_MAX_CHARS_DEFAULT)
}

fn tool_result_text_for_model(
    gateway: &Gateway,
    outcome: &GatewayOutcome,
    call_id: &str,
    tool_name: &str,
    tool_gateway: &OneTurnToolGateway,
    mcp_result_max: usize,
    archive_offered: bool,
) -> String {
    let is_mcp = tool_gateway
        .mcp_transport
        .as_ref()
        .is_some_and(|client| client.has_tool(tool_name));
    let mut raw = gateway.last_tool_end_result_json();
    if is_mcp {
        let text = raw
            .get("text")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| raw.to_string());
        let body = if archive_offered {
            format!("[call_id=\"{call_id}\"]\n{text}")
        } else {
            text
        };
        return truncate_mcp_tool_result_text(&body, mcp_result_max);
    }
    match outcome {
        GatewayOutcome::Executed { .. } => {
            let is_meta_context_tool = matches!(
                tool_name,
                crate::working_plan::UPDATE_PLAN_TOOL_NAME
                    | crate::tool_archive_tool::READ_TOOL_ARCHIVE_TOOL_NAME
                    | crate::SEARCH_THREAD_HISTORY_TOOL_NAME
            );
            if archive_offered
                && !is_meta_context_tool
                && let Some(obj) = raw.as_object_mut()
            {
                // Providers such as the OpenAI Responses API hide the transport envelope's
                // `call_id` from the model's visible text stream; stamping `call_id` directly in
                // the JSON payload lets `update_plan(facts)` cite `source_call_id` in one pass.
                obj.entry("call_id".to_string())
                    .or_insert_with(|| Value::String(call_id.to_string()));
                if obj.get("truncated").and_then(Value::as_bool) == Some(true) {
                    obj.insert(
                        "archived_call_id".into(),
                        Value::String(call_id.to_string()),
                    );
                    obj.insert(
                        "archive_hint".into(),
                        Value::String(
                            "Full output is archived in SQLite; call `read_tool_archive` with `call_id` to inspect omitted lines without re-running `shell_exec`.".into(),
                        ),
                    );
                }
            }
            let serialized = raw.to_string();
            if serialized.chars().count() <= mcp_result_max {
                serialized
            } else {
                let (bounded, _, _) = crate::tool_context_ledger::cap_head_tail_with_metadata(
                    &serialized,
                    mcp_result_max,
                );
                bounded
            }
        }
        GatewayOutcome::Refused { reason, .. } => {
            if *reason == "permission_denied" && raw.get("error").is_some() {
                raw.to_string()
            } else {
                serde_json::json!({ "error": reason }).to_string()
            }
        }
        GatewayOutcome::StaySilent => String::new(),
    }
}

fn openai_tool_calls_to_requests(tool_calls: &[OpenAiCompatToolCall]) -> Vec<ToolCallRequest> {
    tool_calls
        .iter()
        .map(|parsed| {
            let arguments: Value = serde_json::from_str(&parsed.arguments_json)
                .unwrap_or_else(|_| Value::Object(Default::default()));
            ToolCallRequest {
                call_id: parsed.call_id.clone(),
                tool_name: parsed.tool_name.clone(),
                arguments,
            }
        })
        .collect()
}

fn trace_agent_tool_call(
    debug_turn_id: Option<&str>,
    acting_agent_id: &str,
    call_id: &str,
    tool_name: &str,
    outcome: &GatewayOutcome,
    gateway: &Gateway,
) {
    let interrupted = gateway
        .last_tool_end_result_json()
        .get("error")
        .and_then(|v| v.as_str())
        == Some("tool_call_interrupted");
    let (status, refuse_reason, ok) = match outcome {
        GatewayOutcome::Refused { reason, .. } => ("refused", *reason, None),
        GatewayOutcome::Executed { .. } if interrupted => ("interrupted", "", Some(false)),
        GatewayOutcome::Executed { .. } => ("executed", "", gateway.last_tool_end_ok()),
        GatewayOutcome::StaySilent => ("stay_silent", "", None),
    };
    crate::turn_trace::log_tool_call_with_turn_id(
        debug_turn_id.unwrap_or(""),
        acting_agent_id,
        call_id,
        tool_name,
        status,
        refuse_reason,
        ok,
    );
}

#[allow(clippy::too_many_arguments)]
async fn execute_one_agent_tool(
    gateway: &mut Gateway,
    tool_gateway: &OneTurnToolGateway,
    policy: &TurnToolPolicy,
    mut tool_call: ToolCallRequest,
    acting_agent_id: &str,
    group_canal_thread_id: Option<&str>,
    debug_turn_id: Option<&str>,
    shell_exec: Option<&ShellExecConfig>,
    test_delay: Option<Duration>,
    #[cfg(feature = "test-seams")] shell_exec_record_seams: Option<
        &crate::tool_call_bus::ShellExecRecordSeams,
    >,
    budget: &SharedTurnBudget,
    bus: &RuntimeEventBus,
    mcp_result_max_chars: usize,
) -> GatewayOutcome {
    if crate::mcp_tool_adapter::strip_transport_controls(&mut tool_call) {
        tracing::debug!(tool_name = %tool_call.tool_name, argument = "api-version", "provider transport control omitted from model tool call");
    }
    let offered = policy.allows(&tool_call.tool_name, tool_gateway);
    let audit_sink = gateway.tool_audit().cloned();
    let audit_token = if offered {
        effective_audit_token(tool_gateway, &tool_call.tool_name)
    } else {
        TOOL_POLICY_AUDIT_TOKEN.to_string()
    };
    let audited_arguments = if gateway.vault_redactor().is_empty() {
        tool_call.arguments.clone()
    } else {
        gateway
            .vault_redactor()
            .redact_json_value(&tool_call.arguments)
    };

    if offered && let Some(perm_ctx) = gateway.permission_context().cloned() {
        let eval = crate::permissions::engine::evaluate_tool_call(
            &crate::permissions::engine::PolicyEvalInput {
                agent_id: &perm_ctx.agent_id,
                thread_id: perm_ctx.thread_id.as_deref(),
                now_ms: perm_ctx.now_ms,
                tool_name: &tool_call.tool_name,
                arguments: &tool_call.arguments,
                rules: &perm_ctx.rules,
            },
        );
        let redact = |s: &str| {
            if gateway.vault_redactor().is_empty() {
                s.to_string()
            } else {
                gateway.vault_redactor().redact_text(s)
            }
        };
        let scrubbed_reason = redact(&eval.reason);
        match eval.effect {
            crate::permissions::PermissionEffect::Deny => {
                if let Some(sink) = &audit_sink
                    && let Err(error) = sink
                        .record(
                            acting_agent_id,
                            &tool_call.call_id,
                            &tool_call.tool_name,
                            &audit_token,
                            ToolAuditDecision::Refused,
                            Some((&scrubbed_reason, &eval.winning_rule_id)),
                            &audited_arguments,
                        )
                        .await
                {
                    tracing::warn!(error = %error, tool_name = %tool_call.tool_name, "tool audit write failed for permission-denied tool");
                }
                let outcome = gateway.refuse_permission_denied(
                    &tool_call,
                    &audit_token,
                    &eval.winning_rule_id,
                    &scrubbed_reason,
                );
                trace_agent_tool_call(
                    debug_turn_id,
                    acting_agent_id,
                    &tool_call.call_id,
                    &tool_call.tool_name,
                    &outcome,
                    gateway,
                );
                return outcome;
            }
            crate::permissions::PermissionEffect::Ask => {
                if tool_call.tool_name == SHELL_EXEC_TOOL_NAME
                    && !crate::shell_exec::shell_exec_force_rerun_from_arguments(
                        &tool_call.arguments,
                    )
                    && let Some(digest) = tool_call
                        .arguments
                        .get("command")
                        .and_then(Value::as_str)
                        .and_then(crate::permissions::impact::canonical_readonly_probe_digest)
                    && let Some(sink) = &audit_sink
                    && let Some(prior) = sink
                        .find_duplicate_shell_probe(acting_agent_id, &digest)
                        .await
                {
                    return short_circuit_duplicate_shell_probe(
                        gateway,
                        &tool_call,
                        acting_agent_id,
                        group_canal_thread_id,
                        debug_turn_id,
                        &audit_token,
                        &audited_arguments,
                        audit_sink.as_ref(),
                        &prior,
                        bus,
                        mcp_result_max_chars,
                    )
                    .await;
                }
                let Some(thread_id) = perm_ctx.thread_id.clone() else {
                    let outcome = gateway.refuse_permission_denied(
                        &tool_call,
                        &audit_token,
                        &eval.winning_rule_id,
                        "Tool requires interactive approval, which is unavailable without a thread.",
                    );
                    return outcome;
                };
                let Some(sqlite) = perm_ctx.sqlite.clone() else {
                    let outcome = gateway.refuse_permission_denied(
                        &tool_call,
                        &audit_token,
                        &eval.winning_rule_id,
                        "Tool requires durable approval storage.",
                    );
                    return outcome;
                };
                if gateway.is_preempted() {
                    return gateway.refuse_permission_denied(
                        &tool_call,
                        &audit_token,
                        "",
                        "Turn was interrupted before approval could be requested.",
                    );
                }
                let asked_audit_seq = match &audit_sink {
                    None => None,
                    Some(sink) => match sink
                        .record(
                            acting_agent_id,
                            &tool_call.call_id,
                            &tool_call.tool_name,
                            &audit_token,
                            ToolAuditDecision::Asked,
                            Some((&scrubbed_reason, &eval.winning_rule_id)),
                            &audited_arguments,
                        )
                        .await
                    {
                        Ok(seq) => Some(seq),
                        Err(error) => {
                            tracing::warn!(error = %error, tool_name = %tool_call.tool_name, "tool audit write failed; refusing asked tool");
                            let outcome =
                                gateway.refuse_audit_unavailable(&tool_call, &audit_token);
                            trace_agent_tool_call(
                                debug_turn_id,
                                acting_agent_id,
                                &tool_call.call_id,
                                &tool_call.tool_name,
                                &outcome,
                                gateway,
                            );
                            return outcome;
                        }
                    },
                };
                if gateway.is_preempted() {
                    if let (Some(sink), Some(seq)) = (&audit_sink, asked_audit_seq) {
                        let _ = sink
                            .finish(
                                seq,
                                crate::store::ToolAuditOutcome::Interrupted,
                                Some(false),
                                Some(("preempted_before_park".into(), eval.winning_rule_id)),
                            )
                            .await;
                    }
                    return gateway.refuse_permission_denied(
                        &tool_call,
                        &audit_token,
                        "",
                        "Turn was interrupted before approval could be requested.",
                    );
                }
                let scrubbed_matcher = eval.suggested_matcher.as_deref().map(redact);
                let scrubbed_matchers: Vec<String> =
                    eval.suggested_matchers.iter().map(|m| redact(m)).collect();
                let scrubbed_breakdown: Vec<crate::permissions::engine::SubcommandEvaluation> =
                    eval.subcommand_breakdown
                        .into_iter()
                        .map(|sub| crate::permissions::engine::SubcommandEvaluation {
                            command: redact(&sub.command),
                            effect: sub.effect,
                            risk_tier: sub.risk_tier,
                            rule_id: sub.rule_id,
                            reason: redact(&sub.reason),
                            locked: sub.locked,
                        })
                        .collect();
                let checkpoint = serde_json::json!({
                    "origin_agent_name": perm_ctx.origin_agent_name.clone(),
                    "suggested_matchers": scrubbed_matchers,
                    "subcommand_breakdown": scrubbed_breakdown,
                    "prior_batch_tools": perm_ctx.prior_batch_tools,
                    "skipped_batch_tools": perm_ctx.remaining_batch_tools,
                });
                let new_req = crate::permissions::NewToolApprovalRequest {
                    thread_id,
                    turn_id: perm_ctx.turn_id.clone(),
                    routine_id: perm_ctx.routine_id.clone(),
                    routine_title: perm_ctx.routine_title.clone(),
                    call_id: tool_call.call_id.clone(),
                    audit_seq: asked_audit_seq,
                    agent_id: acting_agent_id.to_string(),
                    origin_agent_id: perm_ctx.origin_agent_id.clone(),
                    tool_name: tool_call.tool_name.clone(),
                    vector: eval.vector,
                    risk_tier: eval.risk_tier,
                    rule_id: eval.winning_rule_id.clone(),
                    reason: scrubbed_reason,
                    suggested_matcher: scrubbed_matcher,
                    arguments_json: audited_arguments.to_string(),
                    checkpoint_json: checkpoint.to_string(),
                };
                let now_ms = perm_ctx.now_ms;
                let sqlite_for_race = sqlite.clone();
                let persisted = match sqlite.submit(move |store| {
                    store.create_tool_approval_request_with_outbox(&new_req, now_ms)
                }) {
                    Ok(fut) => fut.await,
                    Err(err) => Err(err),
                };
                match persisted {
                    Ok((row, outboxes)) => {
                        if gateway.is_preempted() {
                            let row_id = row.id.clone();
                            if let Ok(fut) = sqlite_for_race.submit(move |store| {
                                store.resolve_tool_approval_request_with_outbox(
                                    &row_id,
                                    crate::permissions::ToolApprovalStatus::Superseded,
                                    None,
                                    Some("Turn interrupted while parking approval."),
                                    now_ms,
                                )
                            }) {
                                let _ = fut.await;
                            }
                            if let (Some(sink), Some(seq)) = (&audit_sink, asked_audit_seq) {
                                let _ = sink
                                    .finish(
                                        seq,
                                        crate::store::ToolAuditOutcome::Interrupted,
                                        Some(false),
                                        Some((
                                            "preempted_during_park".into(),
                                            eval.winning_rule_id,
                                        )),
                                    )
                                    .await;
                            }
                            return gateway.refuse_permission_denied(
                                &tool_call,
                                &audit_token,
                                "",
                                "Turn was interrupted while parking approval.",
                            );
                        }
                        for outbox in outboxes {
                            bus.publish_with_seq(outbox.seq, outbox.event);
                        }
                        gateway.mark_approval_request_paused(row.id.clone());
                        gateway.store_model_only_tool_end(krewos_events::ToolEnd {
                            call_id: tool_call.call_id.clone(),
                            ok: true,
                            result: serde_json::json!({
                                "status": "awaiting_approval",
                                "approval_id": row.id,
                            }),
                            ..Default::default()
                        });
                        return GatewayOutcome::Executed {
                            call_id: tool_call.call_id,
                        };
                    }
                    Err(error) => {
                        tracing::warn!(error = %error, tool_name = %tool_call.tool_name, "approval persistence failed; refusing tool");
                        if let (Some(sink), Some(seq)) = (&audit_sink, asked_audit_seq) {
                            let _ = sink
                                .finish(
                                    seq,
                                    crate::store::ToolAuditOutcome::Refused,
                                    Some(false),
                                    Some((
                                        "approval_store_unavailable".into(),
                                        eval.winning_rule_id,
                                    )),
                                )
                                .await;
                        }
                        return gateway.refuse_audit_unavailable(&tool_call, &audit_token);
                    }
                }
            }
            crate::permissions::PermissionEffect::Allow => {}
        }
    }

    if offered
        && tool_call.tool_name == SHELL_EXEC_TOOL_NAME
        && !crate::shell_exec::shell_exec_force_rerun_from_arguments(&tool_call.arguments)
        && let Some(digest) = tool_call
            .arguments
            .get("command")
            .and_then(Value::as_str)
            .and_then(crate::permissions::impact::canonical_readonly_probe_digest)
        && let Some(sink) = &audit_sink
        && let Some(prior) = sink
            .find_duplicate_shell_probe(acting_agent_id, &digest)
            .await
    {
        return short_circuit_duplicate_shell_probe(
            gateway,
            &tool_call,
            acting_agent_id,
            group_canal_thread_id,
            debug_turn_id,
            &audit_token,
            &audited_arguments,
            audit_sink.as_ref(),
            &prior,
            bus,
            mcp_result_max_chars,
        )
        .await;
    }

    let audit_seq = match &audit_sink {
        None => None,
        Some(sink) => {
            let (decision, refusal) = if offered {
                (ToolAuditDecision::Allowed, None)
            } else {
                (
                    ToolAuditDecision::Refused,
                    Some(("tool_not_offered", TOOL_REFUSED_RULE_TOOL_NOT_OFFERED)),
                )
            };
            match sink
                .record(
                    acting_agent_id,
                    &tool_call.call_id,
                    &tool_call.tool_name,
                    &audit_token,
                    decision,
                    refusal,
                    &audited_arguments,
                )
                .await
            {
                Ok(seq) => Some(seq),
                Err(error) if offered => {
                    tracing::warn!(error = %error, tool_name = %tool_call.tool_name, "tool audit write failed; refusing tool");
                    let outcome = gateway.refuse_audit_unavailable(&tool_call, &audit_token);
                    trace_agent_tool_call(
                        debug_turn_id,
                        acting_agent_id,
                        &tool_call.call_id,
                        &tool_call.tool_name,
                        &outcome,
                        gateway,
                    );
                    return outcome;
                }
                Err(error) => {
                    tracing::warn!(error = %error, tool_name = %tool_call.tool_name, "tool audit write failed for a refused tool");
                    None
                }
            }
        }
    };
    if !offered {
        let outcome = gateway.refuse_tool_not_offered(&tool_call, &audit_token);
        trace_agent_tool_call(
            debug_turn_id,
            acting_agent_id,
            &tool_call.call_id,
            &tool_call.tool_name,
            &outcome,
            gateway,
        );
        return outcome;
    }
    let mut live_guard = ToolCallEndGuard::new(
        bus.clone(),
        mcp_result_max_chars,
        acting_agent_id,
        group_canal_thread_id,
    );
    let mut live = Some(&mut live_guard);
    let call_id = tool_call.call_id.clone();
    let tool_name = tool_call.tool_name.clone();
    let raw_arguments_for_archive = tool_call.arguments.clone();
    let mcp_client = tool_gateway.mcp_transport.as_deref();
    let per_call = per_call_wall_timeout(tool_name.as_str(), shell_exec, mcp_client);
    let max_wall = budget.effective_timeout(per_call);
    let started = tokio::time::Instant::now();
    let call_for_timeout = tool_call.clone();
    let mut timed_out = max_wall.is_zero();
    let mut preempt_watch = gateway.preempt_watch();
    let mut preempted = gateway.is_preempted();
    let tool_concurrency = gateway.tool_concurrency();
    let _tool_permit = match &tool_concurrency {
        Some(sem) if !timed_out && !preempted => match &mut preempt_watch {
            Some(watch) => {
                tokio::select! {
                    biased;
                    _ = watch.wait() => {
                        preempted = true;
                        None
                    }
                    res = tokio::time::timeout(max_wall, sem.clone().acquire_owned()) => match res {
                        Ok(Ok(permit)) => Some(permit),
                        Ok(Err(_)) => None,
                        Err(_) => {
                            timed_out = true;
                            None
                        }
                    }
                }
            }
            None => match tokio::time::timeout(max_wall, sem.clone().acquire_owned()).await {
                Ok(Ok(permit)) => Some(permit),
                Ok(Err(_)) => None,
                Err(_) => {
                    timed_out = true;
                    None
                }
            },
        },
        _ => None,
    };
    let remaining_wall = max_wall.saturating_sub(started.elapsed());
    let call_timeout_max = Some(remaining_wall);
    let outcome = if preempted {
        gateway.finish_tool_preempted_with_live(call_for_timeout, &mut live)
    } else if timed_out {
        gateway.finish_tool_wall_clock_timeout_with_live(tool_call, true, &mut live)
    } else if remaining_wall.is_zero() {
        timed_out = true;
        gateway.finish_tool_wall_clock_timeout_with_live(tool_call, true, &mut live)
    } else if tool_name == SHELL_EXEC_TOOL_NAME {
        // `handle_shell_exec_call` applies `min(shell timeout, budget)` and `SandboxProcessGuard`
        // Kills the sandbox process group if dropped on timeout or preemption.
        let shell_inner = execute_one_agent_tool_inner(
            gateway,
            tool_gateway,
            tool_call,
            acting_agent_id,
            group_canal_thread_id,
            shell_exec,
            test_delay,
            call_timeout_max,
            #[cfg(feature = "test-seams")]
            shell_exec_record_seams,
            &mut live,
        );
        let shell_fut = async {
            if test_delay.is_some() && test_delay != Some(Duration::ZERO) {
                tokio::time::timeout(remaining_wall, shell_inner).await.ok()
            } else {
                Some(shell_inner.await)
            }
        };
        let completed = match &mut preempt_watch {
            Some(watch) => {
                tokio::select! {
                    biased;
                    _ = watch.wait() => {
                        preempted = true;
                        None
                    }
                    res = shell_fut => res,
                }
            }
            None => shell_fut.await,
        };
        completed.unwrap_or_else(|| {
            if preempted {
                gateway.finish_tool_preempted_with_live(call_for_timeout, &mut live)
            } else {
                timed_out = true;
                gateway.finish_tool_wall_clock_timeout_with_live(call_for_timeout, false, &mut live)
            }
        })
    } else {
        let tool_fut = tokio::time::timeout(
            remaining_wall,
            execute_one_agent_tool_inner(
                gateway,
                tool_gateway,
                tool_call,
                acting_agent_id,
                group_canal_thread_id,
                shell_exec,
                test_delay,
                call_timeout_max,
                #[cfg(feature = "test-seams")]
                shell_exec_record_seams,
                &mut live,
            ),
        );
        let completed = match &mut preempt_watch {
            Some(watch) => {
                tokio::select! {
                    biased;
                    _ = watch.wait() => {
                        preempted = true;
                        None
                    }
                    res = tool_fut => res.ok(),
                }
            }
            None => tool_fut.await.ok(),
        };
        completed.unwrap_or_else(|| {
            if preempted {
                gateway.finish_tool_preempted_with_live(call_for_timeout, &mut live)
            } else {
                timed_out = true;
                gateway.finish_tool_wall_clock_timeout_with_live(call_for_timeout, false, &mut live)
            }
        })
    };
    drop(_tool_permit);
    let charged = if timed_out {
        max_wall
    } else {
        #[cfg(feature = "test-seams")]
        {
            tool_budget_charge(test_delay, started.elapsed(), max_wall)
        }
        #[cfg(not(feature = "test-seams"))]
        {
            let _ = test_delay;
            started.elapsed().min(max_wall)
        }
    };
    budget.record_time(charged);
    let interrupted = preempted
        || live
            .as_deref()
            .is_some_and(|guard| guard.live_interrupted_end_published());
    if interrupted {
        gateway.store_model_only_tool_call_interrupted(&call_id, &tool_name);
    }
    trace_agent_tool_call(
        debug_turn_id,
        acting_agent_id,
        &call_id,
        &tool_name,
        &outcome,
        gateway,
    );
    if matches!(outcome, GatewayOutcome::Refused { .. })
        && let Some(guard) = live
    {
        guard.disarm_without_end();
    }
    if let (Some(sink), Some(seq)) = (audit_sink.as_ref(), audit_seq) {
        let (status, ok, refusal) = audit_outcome(&outcome, timed_out, interrupted, gateway);
        let result_json = gateway.last_tool_end_result_json();
        let summary = crate::tool_context_ledger::summarize_tool_execution_for_audit(
            &tool_name,
            &audited_arguments,
            ok.unwrap_or(false),
            &result_json,
            gateway.vault_redactor(),
        );
        let archive_entry = if matches!(
            status,
            ToolAuditOutcome::Executed | ToolAuditOutcome::Failed | ToolAuditOutcome::TimedOut
        ) {
            let shell_arch_tuple = gateway
                .last_shell_archive()
                .map(|s| (s.raw_output.clone(), s.truncated, s.exit_code, s.timed_out));
            crate::tool_context_ledger::build_tool_archive_entry(
                sink.thread_id(),
                debug_turn_id,
                acting_agent_id,
                &call_id,
                &tool_name,
                &raw_arguments_for_archive,
                ok.unwrap_or(false),
                timed_out,
                &result_json,
                shell_arch_tuple.as_ref(),
                gateway.vault_redactor(),
            )
        } else {
            None
        };
        if let Err(error) = sink
            .finish_with_summary_and_archive(seq, status, ok, refusal, Some(summary), archive_entry)
            .await
        {
            tracing::warn!(error = %error, tool_name = %tool_name, "tool audit completion failed");
        }
    }
    outcome
}

#[allow(clippy::too_many_arguments)]
async fn short_circuit_duplicate_shell_probe(
    gateway: &mut Gateway,
    tool_call: &ToolCallRequest,
    acting_agent_id: &str,
    group_canal_thread_id: Option<&str>,
    debug_turn_id: Option<&str>,
    audit_token: &str,
    audited_arguments: &Value,
    audit_sink: Option<&crate::tool_policy::ToolAuditSink>,
    prior: &crate::store::ToolArchiveMeta,
    bus: &RuntimeEventBus,
    mcp_result_max_chars: usize,
) -> GatewayOutcome {
    let audit_seq = match audit_sink {
        None => None,
        Some(sink) => match sink
            .record(
                acting_agent_id,
                &tool_call.call_id,
                &tool_call.tool_name,
                audit_token,
                ToolAuditDecision::Allowed,
                None,
                audited_arguments,
            )
            .await
        {
            Ok(seq) => Some(seq),
            Err(error) => {
                tracing::warn!(error = %error, "tool audit write failed for deduplicated probe");
                return gateway.refuse_audit_unavailable(tool_call, audit_token);
            }
        },
    };
    let result_json = serde_json::json!({
        "deduplicated": true,
        "exit_code": 0,
        "signal": Value::Null,
        "stdout": "",
        "stderr": "",
        "timed_out": false,
        "truncated": false,
        "prior_call_id": prior.call_id,
        "char_len": prior.char_len,
        "line_count": prior.line_count,
        "notice": format!(
            "Identical read-only probe already succeeded in this unmutated window as call_id=\"{}\" ({} chars, {} lines, exit=0). Do NOT re-run it: use Verified facts in system state, call `read_tool_archive` with `call_id: \"{}\"` to inspect specific lines, or advance to the next plan step. Pass `force_rerun: true` only to poll live external state changes.",
            prior.call_id, prior.char_len, prior.line_count, prior.call_id
        ),
    });
    let mut live_guard = ToolCallEndGuard::new(
        bus.clone(),
        mcp_result_max_chars,
        acting_agent_id,
        group_canal_thread_id,
    );
    live_guard.begin(tool_call);
    let end_event = RuntimeEvent::ToolEnd(krewos_events::ToolEnd {
        call_id: tool_call.call_id.clone(),
        ok: true,
        result: result_json.clone(),
        ..Default::default()
    });
    if live_guard.try_claim_tool_end() {
        live_guard.publish_claimed_end(end_event);
    }
    gateway.store_model_only_tool_end(krewos_events::ToolEnd {
        call_id: tool_call.call_id.clone(),
        ok: true,
        result: result_json,
        ..Default::default()
    });
    let outcome = GatewayOutcome::Executed {
        call_id: tool_call.call_id.clone(),
    };
    trace_agent_tool_call(
        debug_turn_id,
        acting_agent_id,
        &tool_call.call_id,
        &tool_call.tool_name,
        &outcome,
        gateway,
    );
    if let (Some(sink), Some(seq)) = (audit_sink, audit_seq) {
        let summary = format!("deduplicated cache hit -> call_id={}", prior.call_id);
        let _ = sink
            .finish_with_summary(
                seq,
                ToolAuditOutcome::Executed,
                Some(true),
                None,
                Some(summary),
            )
            .await;
    }
    outcome
}

/// Audit token of an offered tool: built-ins audit under their own token, others under the
/// Gateway decision's token.
fn effective_audit_token(tool_gateway: &OneTurnToolGateway, tool_name: &str) -> String {
    builtin_tool_decision(tool_gateway.decision.clone(), tool_name)
        .map(|decision| decision.audit_token)
        .unwrap_or_else(|| "missing_decision".to_string())
}

/// Final audit status for one executed (or late-refused) call.
fn audit_outcome(
    outcome: &GatewayOutcome,
    timed_out: bool,
    interrupted: bool,
    gateway: &Gateway,
) -> (ToolAuditOutcome, Option<bool>, Option<(String, String)>) {
    match outcome {
        GatewayOutcome::Refused { reason, bus_event } => {
            let rule = match bus_event {
                RuntimeEvent::ToolRefused(refused) => refused.rule_id.clone(),
                _ => String::new(),
            };
            (
                ToolAuditOutcome::Refused,
                Some(false),
                Some(((*reason).to_string(), rule)),
            )
        }
        GatewayOutcome::StaySilent => (ToolAuditOutcome::Executed, None, None),
        GatewayOutcome::Executed { .. } if timed_out => {
            (ToolAuditOutcome::TimedOut, Some(false), None)
        }
        GatewayOutcome::Executed { .. } if interrupted => {
            (ToolAuditOutcome::Interrupted, Some(false), None)
        }
        GatewayOutcome::Executed { .. } => match gateway.last_tool_end_ok() {
            Some(false) => (ToolAuditOutcome::Failed, Some(false), None),
            ok => (ToolAuditOutcome::Executed, ok, None),
        },
    }
}

#[allow(clippy::too_many_arguments)]
async fn execute_one_agent_tool_inner(
    gateway: &mut Gateway,
    tool_gateway: &OneTurnToolGateway,
    tool_call: ToolCallRequest,
    acting_agent_id: &str,
    group_canal_thread_id: Option<&str>,
    shell_exec: Option<&ShellExecConfig>,
    test_delay: Option<Duration>,
    call_timeout_max: Option<Duration>,
    #[cfg(feature = "test-seams")] shell_exec_record_seams: Option<
        &crate::tool_call_bus::ShellExecRecordSeams,
    >,
    live: &mut Option<&mut ToolCallEndGuard>,
) -> GatewayOutcome {
    await_simulated_tool_delay(test_delay).await;
    let isolation = tool_gateway.isolation.as_ref();
    let decision = tool_gateway.decision.clone();
    let builtin_decision = builtin_tool_decision(decision.clone(), &tool_call.tool_name);
    if tool_call.tool_name == SHELL_EXEC_TOOL_NAME {
        return gateway
            .handle_shell_exec_call_with_live(
                tool_call,
                acting_agent_id,
                builtin_decision,
                shell_exec,
                call_timeout_max,
                #[cfg(feature = "test-seams")]
                shell_exec_record_seams,
                live,
            )
            .await;
    }
    if tool_call.tool_name == crate::terminal::TERMINAL_TOOL_NAME {
        return gateway
            .handle_terminal_tool_call_with_live(
                tool_call,
                acting_agent_id,
                builtin_decision,
                shell_exec,
                live,
            )
            .await;
    }
    if crate::workspace_tools::is_workspace_tool_name(&tool_call.tool_name) {
        return gateway
            .handle_workspace_tool_call_with_live(
                tool_call,
                acting_agent_id,
                builtin_decision,
                shell_exec,
                live,
            )
            .await;
    }
    if crate::browser_tabs::is_agent_scoped_browser_tool(&tool_call.tool_name)
        && let Some(cfg) = shell_exec
    {
        let ws_root = cfg.workspace_root().to_path_buf();
        let ws_identity = cfg.workspace_identity();
        let agent_id_owned = acting_agent_id.to_string();
        if let Ok(Err(err)) = tokio::task::spawn_blocking(move || {
            crate::shell_exec::ensure_agent_workspace_dir_sync(
                &ws_root,
                ws_identity,
                &agent_id_owned,
            )
        })
        .await
        {
            tracing::warn!(
                agent_id = %acting_agent_id,
                tool = %tool_call.tool_name,
                error = %err,
                "turn.browser_tool.workspace_dir_provision_failed"
            );
        }
    }
    if let Some(client) = tool_gateway.mcp_transport.as_ref() {
        if tool_gateway.mcp_target.is_none() && client.has_tool(tool_call.tool_name.as_str()) {
            return gateway
                .handle_shared_mcp_tool_call_for_agent_with_live(
                    tool_call,
                    Some(acting_agent_id),
                    client,
                    decision,
                    tool_gateway.transport_invoke_probe.as_deref(),
                    call_timeout_max,
                    tool_gateway.stdio_wake_token,
                    live,
                )
                .await;
        }
        if let (Some(target), Some(grants)) = (
            tool_gateway.mcp_target.as_ref(),
            tool_gateway.mcp_grants.as_ref(),
        ) {
            return gateway
                .handle_mcp_tool_call_with_live(
                    tool_call,
                    target,
                    grants,
                    decision,
                    isolation,
                    tool_gateway.mcp_transport.as_deref(),
                    tool_gateway.transport_invoke_probe.as_deref(),
                    call_timeout_max,
                    tool_gateway.stdio_wake_token,
                    live,
                )
                .await;
        }
        return gateway
            .handle_tool_call_for_agent_with_live(
                tool_call,
                acting_agent_id,
                builtin_decision,
                isolation,
                tool_gateway.dm_persist_store.as_ref(),
                tool_gateway
                    .group_canal_thread_id
                    .as_deref()
                    .or(group_canal_thread_id),
                live,
            )
            .await;
    }
    if let (Some(target), Some(grants)) = (
        tool_gateway.mcp_target.as_ref(),
        tool_gateway.mcp_grants.as_ref(),
    ) {
        return gateway
            .handle_mcp_tool_call_with_live(
                tool_call,
                target,
                grants,
                decision,
                isolation,
                tool_gateway.mcp_transport.as_deref(),
                tool_gateway.transport_invoke_probe.as_deref(),
                call_timeout_max,
                tool_gateway.stdio_wake_token,
                live,
            )
            .await;
    }
    gateway
        .handle_tool_call_for_agent_with_live(
            tool_call,
            acting_agent_id,
            builtin_decision,
            isolation,
            tool_gateway.dm_persist_store.as_ref(),
            tool_gateway
                .group_canal_thread_id
                .as_deref()
                .or(group_canal_thread_id),
            live,
        )
        .await
}

fn publish_assistant_delta(
    bus: &RuntimeEventBus,
    request: &OneTurnRequest,
    wire_assistant_message_id: &str,
    delta: &str,
) {
    if delta.is_empty() {
        return;
    }
    let (agent_id, thread_id) = request.scope();
    bus.publish(
        assistant_message_delta(
            &request.conversation_id,
            &request.parent_message_id,
            wire_assistant_message_id,
            delta,
        )
        .with_agent_scope(agent_id, thread_id),
    );
}

/// Owned `message.delta` addressing for publishing from the blocking LLM worker.
struct LiveDeltaFrame {
    agent_id: String,
    thread_id: Option<String>,
    conversation_id: String,
    parent_message_id: String,
    message_id: String,
}

impl LiveDeltaFrame {
    fn publish(&self, bus: &RuntimeEventBus, delta: &str) {
        if delta.is_empty() {
            return;
        }
        bus.publish(
            assistant_message_delta(
                &self.conversation_id,
                &self.parent_message_id,
                &self.message_id,
                delta,
            )
            .with_agent_scope(&self.agent_id, self.thread_id.as_deref()),
        );
    }
}

/// Run one OpenAI-compatible LLM pass, publishing scoped `message.delta` events as tokens arrive.
///
/// Streamed text is optimistic; persisted rows are the truth. The UI replaces the live draft with
/// The stored transcript (DM `200` response, group `turn.completed`). That reconciles the two cases
/// Where the wire and the store differ: a tool-pass preamble (streamed, never persisted) and a
/// Wake that ends with `stay_silent` after streaming text. A group reply that is exactly a
/// Silence literal streams nothing ([`CanalReplyStreamGate`]).
#[allow(clippy::too_many_arguments)]
async fn stream_openai_pass(
    bus: &RuntimeEventBus,
    request: &OneTurnRequest,
    wire_assistant_message_id: &str,
    provider: &OpenAiCompatProvider,
    api_key: &str,
    messages: Vec<ChatCompletionMessage>,
    tools: ToolOffer,
    preempt_check: Option<crate::gateway::PreemptCheck>,
    preempt_watch: Option<crate::gateway::PreemptWatch>,
) -> Result<OpenAiCompatTurnResult, OpenAiCompatError> {
    let bus = bus.clone();
    let provider = provider.clone();
    let api_key = api_key.to_string();
    let (agent_id, thread_id) = request.scope();
    let frame = LiveDeltaFrame {
        agent_id: agent_id.to_string(),
        thread_id: thread_id.map(str::to_string),
        conversation_id: request.conversation_id.clone(),
        parent_message_id: request.parent_message_id.clone(),
        message_id: wire_assistant_message_id.to_string(),
    };
    let acting_name = request.group_canal_reply_sanitize.clone();
    struct CallerDropCancelGuard(Arc<std::sync::atomic::AtomicBool>);
    impl Drop for CallerDropCancelGuard {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    let caller_dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let _caller_guard = CallerDropCancelGuard(Arc::clone(&caller_dropped));
    // OpenAI-compat uses a blocking reqwest client; retry backoff calls `std::thread::sleep`
    // inside this closure so async worker threads never block, and `_caller_guard` signals
    // immediate cancellation if the owning async turn task is aborted during shutdown.
    let mut handle = tokio::task::spawn_blocking(move || {
        let is_preempted = || {
            caller_dropped.load(Ordering::SeqCst)
                || preempt_check.as_ref().is_some_and(|check| check())
        };
        let mut gate = acting_name.as_deref().map(CanalReplyStreamGate::new);
        let turn = provider.complete_turn_streaming_with_cancel(
            &api_key,
            &messages,
            &tools,
            &mut || is_preempted(),
            |piece| {
                if is_preempted() {
                    return;
                }
                match gate.as_mut() {
                    Some(gate) => frame.publish(&bus, &gate.feed(piece)),
                    None => frame.publish(&bus, piece),
                }
            },
        )?;
        if !is_preempted()
            && let (Some(gate), Some(acting)) = (gate, acting_name.as_deref())
        {
            let rest = gate.finish();
            let full = sanitize_group_canal_assistant_reply(acting, &turn.content_chunks.concat());
            if !group_canal_assistant_reply_is_silent(&full) {
                frame.publish(&bus, &rest);
            }
        }
        Ok(turn)
    });
    match preempt_watch {
        Some(mut watch) => {
            tokio::select! {
                biased;
                _ = watch.wait() => {
                    handle.abort();
                    Ok(OpenAiCompatTurnResult::default())
                }
                res = &mut handle => res.unwrap_or_else(|join_error| {
                    Err(OpenAiCompatError::other(format!(
                        "llm worker: {join_error}"
                    )))
                }),
            }
        }
        None => handle.await.unwrap_or_else(|join_error| {
            Err(OpenAiCompatError::other(format!(
                "llm worker: {join_error}"
            )))
        }),
    }
}

fn log_llm_token_usage(
    request: &OneTurnRequest,
    step: usize,
    usage: &crate::openai_compat::LlmTokenUsage,
) {
    if !usage.is_present() {
        return;
    }
    tracing::debug!(
        turn_id = request.debug_turn_id.as_deref().unwrap_or(""),
        agent_id = request.conversation_id.as_str(),
        step,
        read = usage.read(),
        write = usage.write(),
        cache_read = usage.cache_read(),
        cache_write = usage.cache_write(),
        prompt_tokens = usage.prompt_tokens.unwrap_or(0),
        reasoning_tokens = usage.reasoning_tokens.unwrap_or(0),
        total_tokens = usage.total_tokens.unwrap_or(0),
        "turn.llm.usage"
    );
}

#[allow(clippy::too_many_arguments)]
async fn execute_tool_loop_llm_pass(
    bus: &RuntimeEventBus,
    request: &OneTurnRequest,
    wire_assistant_message_id: &str,
    api_key: &str,
    step: usize,
    messages: &[ChatCompletionMessage],
    tool_offer: ToolOffer,
    preempt_check: Option<crate::gateway::PreemptCheck>,
    preempt_watch: Option<crate::gateway::PreemptWatch>,
    sanitize_group_canal_reply: &impl Fn(String) -> String,
    publish: &impl Fn(RuntimeEvent),
) -> Result<OneLlmPass, OpenAiCompatError> {
    publish(running_agent_status());
    match &request.llm {
        OneTurnLlmBackend::Stub(provider) => {
            provider.record_prompt(messages);
            provider.record_tool_offer(&tool_offer);
            let (raw, tools) = provider.complete_step(api_key, &request.user_text);
            Ok(OneLlmPass {
                reply: sanitize_group_canal_reply(raw),
                tool_calls: tools,
                tool_thought_signatures: Default::default(),
            })
        }
        OneTurnLlmBackend::OpenAiCompatible(provider) => {
            let completion = stream_openai_pass(
                bus,
                request,
                wire_assistant_message_id,
                provider,
                api_key,
                messages.to_vec(),
                tool_offer,
                preempt_check,
                preempt_watch,
            )
            .await;
            completion.map(|turn| {
                log_llm_token_usage(request, step, &turn.usage);
                let raw_reply = turn.content_chunks.join("");
                if raw_reply.is_empty() && turn.tool_calls.is_empty() {
                    tracing::debug!("empty_stream_completion");
                }
                OneLlmPass {
                    reply: sanitize_group_canal_reply(raw_reply),
                    tool_calls: openai_tool_calls_to_requests(&turn.tool_calls),
                    tool_thought_signatures: turn.tool_thought_signatures,
                }
            })
        }
    }
}

fn one_turn_outcome_from_openai_compat_err(
    err: OpenAiCompatError,
    publish: &impl Fn(RuntimeEvent),
) -> OneTurnOutcome {
    let OpenAiCompatError::UpstreamFailed { kind, detail } = err;
    if kind == UpstreamFailureKind::Unauthorized {
        tracing::debug!("provider_unauthorized");
        publish(provider_unauthorized_agent_status());
    } else {
        tracing::debug!(
            upstream_detail = %crate::turn_trace::redact_upstream_detail(&detail),
            "provider_upstream_failed"
        );
        publish(provider_upstream_failed_agent_status());
    }
    OneTurnOutcome::FailedUpstream { kind, detail }
}

/// Run exactly one agent turn: user text in → public bus events out.
///
/// When the stub provider requests a tool and `tool_gateway` is set, publish
/// Gateway bus events (`tool.refused`, `tool.end`, …) after decide → audit → execute.
pub async fn run_one_turn(
    bus: &RuntimeEventBus,
    mut gateway: Option<&mut Gateway>,
    request: OneTurnRequest,
) -> OneTurnOutcome {
    let (scope_agent, scope_thread) = request.scope();
    let _exec_scope = bus.begin_execution(scope_agent, scope_thread);
    let publish =
        |event: RuntimeEvent| bus.publish(event.with_agent_scope(scope_agent, scope_thread));

    let Some(byok) = request
        .byok
        .as_ref()
        .filter(|credentials| !credentials.api_key().is_empty())
    else {
        publish(missing_byok_agent_status());
        return OneTurnOutcome::RefusedMissingByok;
    };

    let sanitize_group_canal_reply = |text: String| -> String {
        if let Some(acting_name) = &request.group_canal_reply_sanitize {
            sanitize_group_canal_assistant_reply(acting_name, &text)
        } else {
            text
        }
    };

    let wire_assistant_message_id = request
        .assistant_message_id
        .as_deref()
        .filter(|id| !id.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(crate::store::SqliteStore::allocate_message_id);

    let offer_routine_tools = gateway
        .as_ref()
        .is_some_and(|gw| gw.has_routine_tool_handler());
    let offer_vault_tools = gateway
        .as_ref()
        .is_some_and(|gw| gw.has_vault_request_handler());
    let offer_terminal_tools = request.shell_exec.is_some()
        && gateway.as_ref().is_some_and(|gw| gw.has_terminal_manager());
    let offer_workspace_tools =
        request.shell_exec.is_some() && gateway.as_ref().is_some_and(|gw| gw.has_workspace_tools());
    let offer_working_plan_tools = gateway
        .as_ref()
        .is_some_and(|gw| gw.has_working_plan_handler());
    let offer_thread_history_tools = gateway
        .as_ref()
        .is_some_and(|gw| gw.has_thread_history_handler());
    let offer_tool_archive_tools = gateway
        .as_ref()
        .is_some_and(|gw| gw.has_tool_archive_handler());
    let tools_offered = ingress_tools_offered(&request)
        || offer_routine_tools
        || offer_vault_tools
        || offer_terminal_tools
        || offer_workspace_tools
        || offer_working_plan_tools
        || offer_thread_history_tools
        || offer_tool_archive_tools;
    let mut tool_policy = TurnToolPolicy::for_request(&request);
    if offer_routine_tools {
        tool_policy = tool_policy.with_routine_tools();
    }
    if offer_vault_tools {
        tool_policy = tool_policy.with_vault_tools();
    }
    if offer_terminal_tools {
        tool_policy = tool_policy.with_terminal_tools();
    }
    if offer_workspace_tools {
        tool_policy = tool_policy.with_workspace_tools();
    }
    if offer_working_plan_tools {
        tool_policy = tool_policy.with_working_plan_tools();
    }
    if offer_thread_history_tools {
        tool_policy = tool_policy.with_thread_history_tools();
    }
    if offer_tool_archive_tools {
        tool_policy = tool_policy.with_tool_archive_tools();
    }
    let shared_budget = gateway
        .as_ref()
        .and_then(|gw| gw.shared_turn_budget())
        .unwrap_or_else(|| {
            SharedTurnBudget::new(
                Duration::from_secs(wake_tool_budget_secs(&request)),
                TurnToolCallsMax::DEFAULT,
            )
        });
    #[cfg(feature = "test-seams")]
    if let Some(secs) = request.test_seams.tool_wake_budget_secs_override {
        shared_budget.override_total_time(Duration::from_secs(secs));
    }
    let mut tool_gateway = match request.tool_gateway.clone() {
        Some(gateway) => Some(with_group_canal_agent_tool_context(
            gateway,
            request.offer_send_dm_to_user_tool,
            request.offer_send_to_agent_tool,
            request.offer_stay_silent_tool,
            request.dm_persist_store.clone(),
            request.group_canal_thread_id.clone(),
        )),
        None => ingress_default_tool_gateway(
            request.offer_send_dm_to_user_tool,
            request.offer_send_to_agent_tool,
            request.offer_stay_silent_tool,
            request.shell_exec.is_some(),
            offer_routine_tools,
            offer_vault_tools,
            offer_working_plan_tools,
            offer_thread_history_tools,
            offer_tool_archive_tools,
            request.dm_persist_store.clone(),
            request.group_canal_thread_id.clone(),
        ),
    };
    if let Some(gateway) = tool_gateway.as_mut()
        && let Some(client) = gateway.mcp_transport.as_ref()
    {
        gateway.stdio_wake_token = Some(shared_budget.stdio_wake_token_for(client));
    }

    let preempt_check = gateway.as_ref().and_then(|gw| gw.preempt_check());
    let preempt_watch = gateway.as_ref().and_then(|gw| gw.preempt_watch());
    let mut reply = String::new();

    if tools_offered
        && let (Some(tool_gateway), Some(gateway)) = (tool_gateway.as_ref(), gateway.as_mut())
    {
        let mut base_messages = request.compiled_chat_messages.clone();
        let mut tool_loop_rounds: Vec<crate::compile_turn_messages::ToolLoopRound> = Vec::new();
        let context_rebuilder = gateway.context_rebuilder();
        let pinned_non_system_tail = gateway.pinned_non_system_tail();
        let agent_and_routine_tools = merge_openai_tool_offers(
            ingress_agent_tools_openai_wire(
                request.offer_send_dm_to_user_tool,
                request.offer_send_to_agent_tool,
                request.offer_stay_silent_tool,
                request.shell_exec.is_some(),
            ),
            offer_routine_tools
                .then(|| serde_json::Value::Array(crate::routines::routine_tools_openai_wire())),
        );
        let agent_routine_and_vault_tools = merge_openai_tool_offers(
            agent_and_routine_tools,
            offer_vault_tools.then(|| {
                serde_json::Value::Array(vec![crate::vault::request_secret_openai_tool_wire()])
            }),
        );
        let agent_routine_vault_and_terminal_tools = merge_openai_tool_offers(
            agent_routine_and_vault_tools,
            offer_terminal_tools.then(|| {
                serde_json::Value::Array(vec![crate::terminal::terminal_openai_tool_wire()])
            }),
        );
        let all_workspace_and_core_tools = merge_openai_tool_offers(
            agent_routine_vault_and_terminal_tools,
            offer_workspace_tools.then(|| {
                serde_json::Value::Array(crate::workspace_tools::workspace_tools_openai_wire())
            }),
        );
        let mut memory_context_tools: Vec<Value> = Vec::new();
        if offer_working_plan_tools {
            memory_context_tools.push(crate::working_plan::update_plan_openai_tool_wire());
        }
        if offer_thread_history_tools {
            memory_context_tools
                .push(crate::thread_history_tool::search_thread_history_openai_tool_wire());
        }
        if offer_tool_archive_tools {
            memory_context_tools
                .push(crate::tool_archive_tool::read_tool_archive_openai_tool_wire());
        }
        let all_builtin_tools = merge_openai_tool_offers(
            all_workspace_and_core_tools,
            (!memory_context_tools.is_empty()).then_some(Value::Array(memory_context_tools)),
        );
        let openai_tools =
            merge_openai_tool_offers(all_builtin_tools, request.mcp_openai_tools.clone()).and_then(
                |tools_val| {
                    let Some(perm_ctx) = gateway.permission_context() else {
                        return Some(tools_val);
                    };
                    let Value::Array(arr) = tools_val else {
                        return Some(tools_val);
                    };
                    let filtered: Vec<Value> = arr
                        .into_iter()
                        .filter(|item| {
                            let Some(name) = item
                                .get("function")
                                .and_then(|f| f.get("name"))
                                .and_then(Value::as_str)
                            else {
                                return true;
                            };
                            crate::permissions::engine::is_tool_offered_under_ceiling(
                                &perm_ctx.agent_id,
                                perm_ctx.thread_id.as_deref(),
                                perm_ctx.now_ms,
                                name,
                                &perm_ctx.rules,
                            )
                        })
                        .collect();
                    (!filtered.is_empty()).then_some(Value::Array(filtered))
                },
            );
        let mcp_result_max = mcp_tool_result_max_chars(&request);
        let group_canal_id = request
            .group_canal_thread_id
            .as_deref()
            .or(tool_gateway.group_canal_thread_id.as_deref());

        let tool_loop_max = request.tool_loop_max.get();
        let mut tool_time_budget_logged = false;
        let mut outbound_message_sent = false;
        let mut post_tool_recovery_used = false;
        let recovery_hint = if request.offer_stay_silent_tool {
            POST_TOOL_RECOVERY_WITH_STAY_SILENT_SYSTEM_HINT
        } else {
            POST_TOOL_RECOVERY_SYSTEM_HINT
        };
        'tool_loop: for step in 0..=tool_loop_max {
            let mut messages = if step == 0 {
                base_messages.clone()
            } else {
                let plan_mutated = gateway.take_working_plan_mutated_in_batch();
                let last_round_mutated_context = plan_mutated
                    || tool_loop_rounds.last().is_some_and(|round| {
                        round.assistant.tool_calls.iter().any(|tc| {
                            matches!(
                                tc.tool_name.as_str(),
                                crate::agent_peer_pm::SEND_TO_AGENT_TOOL_NAME
                                    | crate::working_plan::UPDATE_PLAN_TOOL_NAME
                                    | crate::workspace_tools::WRITE_FILE_TOOL_NAME
                                    | crate::workspace_tools::EDIT_FILE_TOOL_NAME
                                    | SHELL_EXEC_TOOL_NAME
                            )
                        })
                    });
                if last_round_mutated_context
                    && let Some(rebuilder) = &context_rebuilder
                    && let Some(rebuilt_base) = rebuilder(0).await
                {
                    base_messages = rebuilt_base;
                }
                let tool_loop_max_chars = gateway.tool_loop_max_chars();
                let compacted_rounds_chars =
                    crate::compile_turn_messages::compacted_tool_loop_rounds_chars(
                        &tool_loop_rounds,
                    );
                let base_chars: usize = base_messages.iter().map(|m| m.content.len()).sum();
                let step_base =
                    if base_chars.saturating_add(compacted_rounds_chars) > tool_loop_max_chars {
                        if let Some(rebuilder) = &context_rebuilder {
                            rebuilder(compacted_rounds_chars)
                                .await
                                .unwrap_or_else(|| base_messages.clone())
                        } else {
                            base_messages.clone()
                        }
                    } else {
                        base_messages.clone()
                    };
                crate::compile_turn_messages::rebuild_tool_loop_messages_with_archive_pruning(
                    &step_base,
                    &tool_loop_rounds,
                    tool_loop_max_chars,
                    pinned_non_system_tail,
                    offer_tool_archive_tools,
                )
            };
            // Past the budget: one last pass that must answer from the tool results gathered so far.
            let loop_cap_final = step == tool_loop_max;
            let time_budget_final = shared_budget.is_time_exhausted();
            let call_budget_final = shared_budget.is_calls_exhausted();
            let final_pass = loop_cap_final || time_budget_final || call_budget_final;
            if time_budget_final && !tool_time_budget_logged {
                tracing::info!(
                    agent_id = %request.conversation_id,
                    budget_secs = request.tool_time_budget_secs.get(),
                    "tool_time_budget_exhausted"
                );
                tool_time_budget_logged = true;
            }
            if final_pass {
                if time_budget_final {
                    messages.push(ChatCompletionMessage::system_user(
                        "system",
                        TOOL_TIME_BUDGET_EXHAUSTED_SYSTEM_HINT,
                    ));
                } else if loop_cap_final || call_budget_final {
                    tracing::info!(tool_loop_max, "tool_loop_cap_reached");
                    messages.push(ChatCompletionMessage::system_user(
                        "system",
                        TOOL_LOOP_EXHAUSTED_SYSTEM_HINT,
                    ));
                }
            }
            let tool_offer = match (&openai_tools, final_pass) {
                (None, _) => ToolOffer::None,
                (Some(tools), false) => ToolOffer::Auto(tools.clone()),
                (Some(tools), true) => ToolOffer::Withheld(tools.clone()),
            };
            let recovery_tool_offer =
                match (&openai_tools, request.offer_stay_silent_tool && !final_pass) {
                    (None, _) => ToolOffer::None,
                    (Some(tools), true) => ToolOffer::Auto(tools.clone()),
                    (Some(tools), false) => ToolOffer::Withheld(tools.clone()),
                };

            let pass = execute_tool_loop_llm_pass(
                bus,
                &request,
                wire_assistant_message_id.as_str(),
                byok.api_key(),
                step,
                &messages,
                tool_offer,
                preempt_check.clone(),
                preempt_watch.clone(),
                &sanitize_group_canal_reply,
                &publish,
            )
            .await;

            let mut pass = match pass {
                Ok(pass) => pass,
                Err(err)
                    if step > 0
                        && !post_tool_recovery_used
                        && !gateway.is_preempted()
                        && err.is_recoverable_generation_glitch() =>
                {
                    post_tool_recovery_used = true;
                    tracing::warn!(
                        agent_id = %request.conversation_id,
                        step,
                        "post_tool_recoverable_glitch_retrying_once"
                    );
                    let mut recovery_messages = messages.clone();
                    recovery_messages
                        .push(ChatCompletionMessage::system_user("system", recovery_hint));
                    match execute_tool_loop_llm_pass(
                        bus,
                        &request,
                        wire_assistant_message_id.as_str(),
                        byok.api_key(),
                        step,
                        &recovery_messages,
                        recovery_tool_offer.clone(),
                        preempt_check.clone(),
                        preempt_watch.clone(),
                        &sanitize_group_canal_reply,
                        &publish,
                    )
                    .await
                    {
                        Ok(recovered) => recovered,
                        Err(err2) => {
                            return one_turn_outcome_from_openai_compat_err(err2, &publish);
                        }
                    }
                }
                Err(err) => return one_turn_outcome_from_openai_compat_err(err, &publish),
            };

            if final_pass {
                pass.tool_calls.clear();
            }
            if pass.tool_calls.is_empty() && !gateway.is_preempted() {
                let unexpected_empty_after_tools =
                    step > 0 && !outbound_message_sent && pass.reply.trim().is_empty();
                if unexpected_empty_after_tools {
                    if !post_tool_recovery_used {
                        post_tool_recovery_used = true;
                        tracing::warn!(
                            agent_id = %request.conversation_id,
                            step,
                            "post_tool_empty_completion_retrying_once"
                        );
                        let mut recovery_messages = messages.clone();
                        recovery_messages
                            .push(ChatCompletionMessage::system_user("system", recovery_hint));
                        let mut recovered = match execute_tool_loop_llm_pass(
                            bus,
                            &request,
                            wire_assistant_message_id.as_str(),
                            byok.api_key(),
                            step,
                            &recovery_messages,
                            recovery_tool_offer,
                            preempt_check.clone(),
                            preempt_watch.clone(),
                            &sanitize_group_canal_reply,
                            &publish,
                        )
                        .await
                        {
                            Ok(recovered) => recovered,
                            Err(err) => {
                                return one_turn_outcome_from_openai_compat_err(err, &publish);
                            }
                        };
                        if gateway.is_preempted() {
                            reply = String::new();
                            break;
                        }
                        if offered_stay_silent_in_batch(
                            request.offer_stay_silent_tool,
                            &recovered.tool_calls,
                        ) {
                            if let Some(reason) = recovered
                                .tool_calls
                                .iter()
                                .find(|tc| tc.tool_name == STAY_SILENT_TOOL_NAME)
                                .and_then(|tc| {
                                    crate::agent_silence::stay_silent_reason_from_arguments(
                                        &tc.arguments,
                                    )
                                })
                            {
                                gateway.record_stay_silent_reason(reason);
                            }
                            reply = String::new();
                            break 'tool_loop;
                        }
                        if final_pass {
                            recovered.tool_calls.clear();
                        }
                        if recovered.tool_calls.is_empty() && recovered.reply.trim().is_empty() {
                            return one_turn_outcome_from_openai_compat_err(
                                OpenAiCompatError::other("empty_completion_after_tool_calls"),
                                &publish,
                            );
                        }
                        pass = recovered;
                    } else {
                        return one_turn_outcome_from_openai_compat_err(
                            OpenAiCompatError::other("empty_completion_after_tool_calls"),
                            &publish,
                        );
                    }
                }
            }
            if pass.tool_calls.is_empty() {
                if gateway.is_preempted() {
                    reply = String::new();
                    break;
                }
                reply = pass.reply;
                if matches!(&request.llm, OneTurnLlmBackend::Stub(_)) {
                    publish_assistant_delta(
                        bus,
                        &request,
                        wire_assistant_message_id.as_str(),
                        &reply,
                    );
                }
                break;
            }

            let round_assistant = ChatCompletionMessage::assistant_with_tool_calls(
                pass.reply.clone(),
                pass.tool_calls
                    .iter()
                    .map(|tc| OpenAiCompatToolCall {
                        call_id: tc.call_id.clone(),
                        tool_name: tc.tool_name.clone(),
                        arguments_json: serde_json::to_string(&tc.arguments)
                            .unwrap_or_else(|_| "{}".into()),
                    })
                    .collect(),
            )
            .with_tool_thought_signatures(pass.tool_thought_signatures);

            if offered_stay_silent_in_batch(request.offer_stay_silent_tool, &pass.tool_calls) {
                if let Some(reason) = pass
                    .tool_calls
                    .iter()
                    .find(|tc| tc.tool_name == STAY_SILENT_TOOL_NAME)
                    .and_then(|tc| {
                        crate::agent_silence::stay_silent_reason_from_arguments(&tc.arguments)
                    })
                {
                    gateway.record_stay_silent_reason(reason);
                }
                reply = String::new();
                break 'tool_loop;
            }

            let mut round_tool_results = Vec::with_capacity(pass.tool_calls.len());
            let mut stay_silent_wake = false;
            gateway.clear_batch_tool_tracking();
            let batch_tool_calls = pass.tool_calls;
            for (batch_idx, tool_call) in batch_tool_calls.iter().cloned().enumerate() {
                if gateway.is_preempted() {
                    reply = String::new();
                    break 'tool_loop;
                }
                let remaining_names: Vec<String> = batch_tool_calls[batch_idx + 1..]
                    .iter()
                    .map(|tc| tc.tool_name.clone())
                    .take(16)
                    .collect();
                gateway.set_remaining_batch_tools(remaining_names);
                if tool_call.tool_name == STAY_SILENT_TOOL_NAME {
                    round_tool_results.push(ChatCompletionMessage::tool_result(
                        tool_call.call_id.clone(),
                        STAY_SILENT_NOT_OFFERED_TOOL_RESULT,
                    ));
                    continue;
                }
                if shared_budget.is_time_exhausted() {
                    #[cfg(feature = "test-seams")]
                    record_budget_skipped_tool_trace_sink(
                        &request.test_seams,
                        request.debug_turn_id.as_deref(),
                        tool_call.call_id.as_str(),
                        tool_call.tool_name.as_str(),
                    );
                    trace_tool_time_budget_skipped(
                        request.debug_turn_id.as_deref(),
                        request.conversation_id.as_str(),
                        tool_call.call_id.as_str(),
                        tool_call.tool_name.as_str(),
                    );
                    round_tool_results.push(ChatCompletionMessage::tool_result(
                        tool_call.call_id.clone(),
                        tool_time_budget_exhausted_result_text(),
                    ));
                    continue;
                }
                if !shared_budget.try_consume_tool_call() {
                    round_tool_results.push(ChatCompletionMessage::tool_result(
                        tool_call.call_id.clone(),
                        tool_call_budget_exhausted_result_text(),
                    ));
                    continue;
                }
                let outcome = execute_one_agent_tool(
                    gateway,
                    tool_gateway,
                    &tool_policy,
                    tool_call.clone(),
                    request.conversation_id.as_str(),
                    group_canal_id,
                    request.debug_turn_id.as_deref(),
                    request.shell_exec.as_deref(),
                    test_seams_exec_delay(&request.test_seams),
                    #[cfg(feature = "test-seams")]
                    request.test_seams.shell_exec_record_seams.as_ref(),
                    &shared_budget,
                    bus,
                    mcp_result_max,
                )
                .await;
                if matches!(outcome, GatewayOutcome::StaySilent) {
                    stay_silent_wake = true;
                    continue;
                }
                if (tool_call.tool_name == SEND_TO_AGENT_TOOL_NAME
                    || tool_call.tool_name == SEND_DM_TO_USER_TOOL_NAME)
                    && matches!(outcome, GatewayOutcome::Executed { .. })
                    && gateway.last_tool_end_ok() == Some(true)
                {
                    outbound_message_sent = true;
                }
                publish_gateway_aux_tool_events(gateway, &publish, mcp_result_max);
                let result_text = tool_result_text_for_model(
                    gateway,
                    &outcome,
                    tool_call.call_id.as_str(),
                    tool_call.tool_name.as_str(),
                    tool_gateway,
                    mcp_result_max,
                    offer_tool_archive_tools,
                );
                if !gateway.approval_request_paused() {
                    let tool_ok = matches!(outcome, GatewayOutcome::Executed { .. })
                        && gateway.last_tool_end_ok().unwrap_or(true);
                    let compact_summary: String = result_text.chars().take(240).collect();
                    let scrubbed_summary = if gateway.vault_redactor().is_empty() {
                        compact_summary
                    } else {
                        gateway.vault_redactor().redact_text(&compact_summary)
                    };
                    gateway.record_prior_batch_tool_summary(
                        crate::permissions::PriorBatchToolSummary {
                            tool_name: tool_call.tool_name.clone(),
                            ok: tool_ok,
                            summary: scrubbed_summary,
                        },
                    );
                }
                round_tool_results.push(ChatCompletionMessage::tool_result(
                    tool_call.call_id.clone(),
                    result_text,
                ));
                if gateway.is_preempted() {
                    reply = String::new();
                    break 'tool_loop;
                }
                if gateway.approval_request_paused() || gateway.vault_request_paused() {
                    break;
                }
            }
            if stay_silent_wake || gateway.is_preempted() {
                reply = String::new();
                break 'tool_loop;
            }
            if gateway.approval_request_paused() {
                let had_preamble = !pass.reply.trim().is_empty();
                reply = if had_preamble {
                    pass.reply.clone()
                } else {
                    String::new()
                };
                if matches!(&request.llm, OneTurnLlmBackend::Stub(_)) && had_preamble {
                    publish_assistant_delta(
                        bus,
                        &request,
                        wire_assistant_message_id.as_str(),
                        &reply,
                    );
                }
                break 'tool_loop;
            }
            if gateway.vault_request_paused() {
                let had_preamble = !pass.reply.trim().is_empty();
                reply = if had_preamble {
                    pass.reply.clone()
                } else {
                    gateway
                        .vault_request_reply_fallback()
                        .unwrap_or("Please enter the requested secret in the secure Vault card below to continue.")
                        .to_string()
                };
                if matches!(&request.llm, OneTurnLlmBackend::Stub(_)) || !had_preamble {
                    publish_assistant_delta(
                        bus,
                        &request,
                        wire_assistant_message_id.as_str(),
                        &reply,
                    );
                }
                break 'tool_loop;
            }
            tool_loop_rounds.push(crate::compile_turn_messages::ToolLoopRound {
                assistant: round_assistant,
                tool_results: round_tool_results,
            });
        }
    } else {
        let (single_reply, single_tool) = match &request.llm {
            OneTurnLlmBackend::Stub(provider) => {
                publish(running_agent_status());
                provider.record_prompt(&request.compiled_chat_messages);
                let raw = provider.complete_one_turn(byok.api_key(), &request.user_text);
                let reply = sanitize_group_canal_reply(raw);
                let tool_call = provider
                    .sequential_tool_call()
                    .or_else(|| provider.tool_call.clone());
                (reply, tool_call)
            }
            OneTurnLlmBackend::OpenAiCompatible(provider) => {
                publish(running_agent_status());
                let completion = stream_openai_pass(
                    bus,
                    &request,
                    wire_assistant_message_id.as_str(),
                    provider,
                    byok.api_key(),
                    request.compiled_chat_messages.clone(),
                    ToolOffer::None,
                    preempt_check.clone(),
                    preempt_watch.clone(),
                )
                .await;
                match completion {
                    Ok(turn) => {
                        log_llm_token_usage(&request, 0, &turn.usage);
                        let raw_reply = turn.content_chunks.join("");
                        if raw_reply.is_empty() && turn.tool_calls.is_empty() {
                            tracing::debug!("empty_stream_completion");
                        }
                        let reply = sanitize_group_canal_reply(raw_reply);
                        let tool_call = turn.tool_calls.first().map(|parsed| {
                            let arguments: Value = serde_json::from_str(&parsed.arguments_json)
                                .unwrap_or_else(|_| Value::Object(Default::default()));
                            ToolCallRequest {
                                call_id: parsed.call_id.clone(),
                                tool_name: parsed.tool_name.clone(),
                                arguments,
                            }
                        });
                        (reply, tool_call)
                    }
                    Err(err) => return one_turn_outcome_from_openai_compat_err(err, &publish),
                }
            }
        };

        let is_preempted = preempt_check.as_ref().is_some_and(|check| check());
        reply = if is_preempted {
            String::new()
        } else {
            single_reply
        };

        if matches!(&request.llm, OneTurnLlmBackend::Stub(_)) && !reply.is_empty() {
            publish_assistant_delta(bus, &request, wire_assistant_message_id.as_str(), &reply);
        }

        if let (false, Some(gateway), Some(tool_gateway), Some(tool_call)) = (
            is_preempted,
            gateway.as_mut(),
            tool_gateway.as_ref(),
            single_tool,
        ) {
            if tool_call.tool_name == STAY_SILENT_TOOL_NAME {
                if request.offer_stay_silent_tool {
                    if let Some(reason) = crate::agent_silence::stay_silent_reason_from_arguments(
                        &tool_call.arguments,
                    ) {
                        gateway.record_stay_silent_reason(reason);
                    }
                    reply = String::new();
                }
            } else if shared_budget.try_consume_tool_call() {
                let mcp_result_max = mcp_tool_result_max_chars(&request);
                let outcome = execute_one_agent_tool(
                    gateway,
                    tool_gateway,
                    &tool_policy,
                    tool_call,
                    request.conversation_id.as_str(),
                    request.group_canal_thread_id.as_deref(),
                    request.debug_turn_id.as_deref(),
                    request.shell_exec.as_deref(),
                    test_seams_exec_delay(&request.test_seams),
                    #[cfg(feature = "test-seams")]
                    request.test_seams.shell_exec_record_seams.as_ref(),
                    &shared_budget,
                    bus,
                    mcp_result_max,
                )
                .await;
                if matches!(outcome, GatewayOutcome::StaySilent) || gateway.is_preempted() {
                    reply = String::new();
                } else if gateway.approval_request_paused() {
                    // Preserve any genuine natural-language preamble; never invent a synthetic pause reply.
                } else {
                    publish_gateway_aux_tool_events(gateway, &publish, mcp_result_max);
                }
            }
        }
    }

    if let Some(gw) = gateway.as_ref()
        && !gw.vault_redactor().is_empty()
        && !reply.is_empty()
    {
        reply = gw.vault_redactor().redact_text(&reply);
    }

    if !gateway
        .as_ref()
        .is_some_and(|gw| gw.approval_request_paused())
    {
        publish(idle_agent_status());
    }

    OneTurnOutcome::Completed {
        assistant_message_id: wire_assistant_message_id,
        assistant_text: reply,
        assistant_message_created_at: request.assistant_message_created_at.clone(),
    }
}

/// Wire detail for fail-closed missing BYOK (`agent.status` / `error`).
pub fn missing_byok_agent_status() -> RuntimeEvent {
    RuntimeEvent::AgentStatus(AgentStatus {
        state: AgentState::Error,
        detail: BYOK_REFUSE_DETAIL.into(),
        ..Default::default()
    })
}

/// Wire detail for upstream provider HTTP 401 (`agent.status` / `error`).
pub fn provider_unauthorized_agent_status() -> RuntimeEvent {
    RuntimeEvent::AgentStatus(AgentStatus {
        state: AgentState::Error,
        detail: PROVIDER_UNAUTHORIZED_DETAIL.into(),
        ..Default::default()
    })
}

/// Error status when the provider fails for a non-authorization reason.
pub fn provider_upstream_failed_agent_status() -> RuntimeEvent {
    RuntimeEvent::AgentStatus(AgentStatus {
        state: AgentState::Error,
        detail: PROVIDER_UPSTREAM_FAILED_DETAIL.into(),
        ..Default::default()
    })
}

/// Running status published before every LLM pass of a turn.
pub fn running_agent_status() -> RuntimeEvent {
    RuntimeEvent::AgentStatus(AgentStatus {
        state: AgentState::Running,
        detail: AGENT_DETAIL_LLM_CALL.into(),
        ..Default::default()
    })
}

/// Idle status published once a turn has completed.
pub fn idle_agent_status() -> RuntimeEvent {
    RuntimeEvent::AgentStatus(AgentStatus {
        state: AgentState::Idle,
        detail: AGENT_DETAIL_TURN_DONE.into(),
        ..Default::default()
    })
}

/// Queued status for a group member waiting for its wake in the current canal turn.
pub fn queued_agent_status() -> RuntimeEvent {
    RuntimeEvent::AgentStatus(AgentStatus {
        state: AgentState::Queued,
        detail: AGENT_DETAIL_WAKE_QUEUED.into(),
        ..Default::default()
    })
}

/// Build the assistant [`RuntimeEvent::MessageDelta`] for a completed turn.
pub fn assistant_message_delta(
    conversation_id: &str,
    parent_message_id: &str,
    message_id: &str,
    delta: &str,
) -> RuntimeEvent {
    RuntimeEvent::MessageDelta(MessageDelta {
        conversation_id: conversation_id.into(),
        message_id: message_id.into(),
        parent_message_id: parent_message_id.into(),
        delta: delta.into(),
        ..Default::default()
    })
}

/// Tool gateway for the process-wide MCP catalog (no per-agent grants).
pub fn shared_mcp_tool_gateway(client: Arc<McpTransportClient>) -> OneTurnToolGateway {
    OneTurnToolGateway {
        decision: Some(ToolDecision {
            allowed: true,
            audit_token: MCP_SHARED_AUDIT_TOKEN.into(),
        }),
        isolation: None,
        mcp_target: None,
        mcp_grants: None,
        mcp_transport: Some(client),
        transport_invoke_probe: None,
        dm_persist_store: None,
        group_canal_thread_id: None,
        stdio_wake_token: None,
    }
}

/// Built-in agent tools audit under their own token, whichever gateway routed them;
/// The gateway's allow/deny verdict is kept, other tools keep the gateway token.
fn builtin_tool_audit_token(tool_name: &str) -> Option<&'static str> {
    if crate::routines::is_routine_tool_name(tool_name) {
        return Some(crate::routines::ROUTINE_TOOL_AUDIT_TOKEN);
    }
    if crate::workspace_tools::is_workspace_tool_name(tool_name) {
        return Some(crate::workspace_tools::WORKSPACE_TOOLS_AUDIT_TOKEN);
    }
    match tool_name {
        SEND_TO_AGENT_TOOL_NAME => Some(SEND_TO_AGENT_AUDIT_TOKEN),
        SEND_DM_TO_USER_TOOL_NAME => Some(SEND_DM_TO_USER_AUDIT_TOKEN),
        STAY_SILENT_TOOL_NAME => Some(STAY_SILENT_AUDIT_TOKEN),
        SHELL_EXEC_TOOL_NAME => Some(SHELL_EXEC_AUDIT_TOKEN),
        crate::terminal::TERMINAL_TOOL_NAME => Some(crate::terminal::TERMINAL_TOOL_AUDIT_TOKEN),
        crate::vault::REQUEST_SECRET_TOOL_NAME => Some(crate::vault::REQUEST_SECRET_AUDIT_TOKEN),
        crate::working_plan::UPDATE_PLAN_TOOL_NAME => {
            Some(crate::working_plan::WORKING_PLAN_AUDIT_TOKEN)
        }
        crate::thread_history_tool::SEARCH_THREAD_HISTORY_TOOL_NAME => {
            Some(crate::thread_history_tool::THREAD_HISTORY_AUDIT_TOKEN)
        }
        crate::tool_archive_tool::READ_TOOL_ARCHIVE_TOOL_NAME => {
            Some(crate::tool_archive_tool::TOOL_ARCHIVE_AUDIT_TOKEN)
        }
        _ => None,
    }
}

fn builtin_tool_decision(decision: Option<ToolDecision>, tool_name: &str) -> Option<ToolDecision> {
    decision.map(|decision| match builtin_tool_audit_token(tool_name) {
        Some(token) => ToolDecision {
            allowed: decision.allowed,
            audit_token: token.into(),
        },
        None => decision,
    })
}

/// Caller-supplied gateways (e.g. the shared MCP catalog) carry no group-canal store;
/// Fill it from the request so `send_dm_to_user` / `send_to_agent` still persist.
fn with_group_canal_agent_tool_context(
    mut gateway: OneTurnToolGateway,
    offer_send_dm: bool,
    offer_send_to_agent: bool,
    offer_stay_silent: bool,
    dm_persist_store: Option<SqliteService>,
    group_canal_thread_id: Option<String>,
) -> OneTurnToolGateway {
    if offer_send_dm || offer_send_to_agent || offer_stay_silent {
        gateway.dm_persist_store = gateway.dm_persist_store.or(dm_persist_store);
        gateway.group_canal_thread_id = gateway.group_canal_thread_id.or(group_canal_thread_id);
    }
    gateway
}

#[allow(clippy::too_many_arguments)]
fn ingress_default_tool_gateway(
    offer_send_dm: bool,
    offer_send_to_agent: bool,
    offer_stay_silent: bool,
    offer_shell_exec: bool,
    offer_routine_tools: bool,
    offer_vault_tools: bool,
    offer_working_plan_tools: bool,
    offer_thread_history_tools: bool,
    offer_tool_archive_tools: bool,
    dm_persist_store: Option<SqliteService>,
    group_canal_thread_id: Option<String>,
) -> Option<OneTurnToolGateway> {
    if !offer_send_dm
        && !offer_send_to_agent
        && !offer_stay_silent
        && !offer_shell_exec
        && !offer_routine_tools
        && !offer_vault_tools
        && !offer_working_plan_tools
        && !offer_thread_history_tools
        && !offer_tool_archive_tools
    {
        return None;
    }
    let audit_token = if offer_send_to_agent {
        SEND_TO_AGENT_AUDIT_TOKEN
    } else if offer_stay_silent {
        STAY_SILENT_AUDIT_TOKEN
    } else if offer_send_dm {
        SEND_DM_TO_USER_AUDIT_TOKEN
    } else if offer_shell_exec {
        SHELL_EXEC_AUDIT_TOKEN
    } else if offer_routine_tools {
        crate::routines::ROUTINE_TOOL_AUDIT_TOKEN
    } else if offer_vault_tools {
        crate::vault::REQUEST_SECRET_AUDIT_TOKEN
    } else if offer_working_plan_tools {
        crate::working_plan::WORKING_PLAN_AUDIT_TOKEN
    } else if offer_thread_history_tools {
        crate::thread_history_tool::THREAD_HISTORY_AUDIT_TOKEN
    } else {
        crate::tool_archive_tool::TOOL_ARCHIVE_AUDIT_TOKEN
    };
    Some(OneTurnToolGateway {
        decision: Some(ToolDecision {
            allowed: true,
            audit_token: audit_token.into(),
        }),
        isolation: None,
        mcp_target: None,
        mcp_grants: None,
        mcp_transport: None,
        transport_invoke_probe: None,
        dm_persist_store: (offer_send_dm || offer_send_to_agent)
            .then_some(dm_persist_store)
            .flatten(),
        group_canal_thread_id,
        stdio_wake_token: None,
    })
}

#[cfg(test)]
mod tool_time_budget_tests {
    use super::{
        AgentToolTimeBudgetSecs, AgentWakeToolTimeBudget, ByokCredentials, OneTurnLlmBackend,
        OneTurnOutcome, OneTurnRequest, OneTurnTestSeams, RuntimeEventBus, StubByokProvider,
        ToolLoopMax, run_one_turn,
    };
    use std::time::Duration;

    #[test]
    fn ten_second_budget_allows_three_four_second_slices() {
        let mut budget = AgentWakeToolTimeBudget::new(10);
        assert_eq!(
            budget.effective_timeout(Duration::from_secs(120)),
            Duration::from_secs(10)
        );
        budget.record(Duration::from_secs(4));
        assert_eq!(
            budget.effective_timeout(Duration::from_secs(120)),
            Duration::from_secs(6)
        );
        budget.record(Duration::from_secs(4));
        assert_eq!(
            budget.effective_timeout(Duration::from_secs(120)),
            Duration::from_secs(2)
        );
        budget.record(Duration::from_secs(2));
        assert!(budget.is_exhausted());
    }

    #[tokio::test]
    async fn run_one_turn_with_tools_offered_and_no_gateway_does_not_panic() {
        let bus = RuntimeEventBus::default();
        let req = OneTurnRequest {
            conversation_id: "agent-1".into(),
            parent_message_id: "msg-1".into(),
            user_text: "hello".into(),
            skill_instructions: None,
            compiled_chat_messages: Vec::new(),
            byok: Some(ByokCredentials::new("openai", "sk-test")),
            llm: OneTurnLlmBackend::Stub(StubByokProvider::with_reply("ok")),
            tool_gateway: None,
            offer_send_dm_to_user_tool: false,
            offer_send_to_agent_tool: false,
            offer_stay_silent_tool: true,
            dm_persist_store: None,
            group_canal_thread_id: None,
            thread_id: None,
            group_canal_reply_sanitize: None,
            assistant_message_id: Some("msg-assistant-1".into()),
            assistant_message_created_at: None,
            tool_loop_max: ToolLoopMax::DEFAULT,
            tool_time_budget_secs: AgentToolTimeBudgetSecs::DEFAULT,
            mcp_openai_tools: None,
            mcp_tool_result_max_chars: None,
            debug_turn_id: None,
            shell_exec: None,
            test_seams: OneTurnTestSeams::default(),
        };
        let outcome = run_one_turn(&bus, None, req).await;
        assert!(matches!(outcome, OneTurnOutcome::Completed { .. }));
    }
}
