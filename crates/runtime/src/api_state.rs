//! Shared Axum state for runtime HTTP API (`/api/events`, `/api/turns`, agent thread list).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use crate::agent_activity::AgentActivity;
use crate::agent_loop::{ByokCredentials, StubByokProvider};
use crate::clock::{Clock, unix_millis};
use crate::dream_worker::DreamRuntime;
use crate::gateway::ToolCallRequest;
use crate::ingress_mcp::IngressMcpStdioFixture;
use crate::mcp_transport::McpTransportClient;
use crate::openai_compat::OpenAiCompatConfig;
use crate::presence_registry::PresenceRegistry;
use crate::routine_worker::RoutineRuntime;
use crate::shell_exec::ShellExecConfig;
use crate::store::SqliteStore;
use crate::store_service::{QueueCapacity, SqliteService};
use crate::supervision::{DEFAULT_SHUTDOWN_DRAIN_TIMEOUT, RuntimeLifecycle, ShutdownReport};
use crate::thread_turn_queue::GroupTurnQueueHub;
use crate::tool_bus::RuntimeEventBus;
use crate::turn_limits::TurnLimits;

/// Event bus plus **server-settings** BYOK (never from `POST /api/turns` body).
#[derive(Clone)]
pub struct RuntimeApiState {
    pub event_bus: RuntimeEventBus,
    server_byok: Option<ByokCredentials>,
    /// When set, `POST /api/turns` uses OpenAI-compatible chat completions (default when BYOK present).
    openai_compat: Option<OpenAiCompatConfig>,
    /// Dream-only override of [`Self::openai_compat`] (dream model / effort / wire API env).
    dream_openai_compat: Option<OpenAiCompatConfig>,
    /// Offline regression seam: force in-process stub LLM despite configured BYOK.
    ingress_stub_llm: bool,
    ingress_stub_sequential_provider: Option<Arc<StubByokProvider>>,
    ingress_mcp_stdio: Option<IngressMcpStdioFixture>,
    store: Option<Arc<Mutex<SqliteStore>>>,
    store_service: Arc<OnceLock<Result<SqliteService, crate::store::StoreError>>>,
    group_turn_queues: Arc<GroupTurnQueueHub>,
    /// One DM turn per agent at a time while the HTTP handler is connected (compile ordering).
    dm_turn_locks: Arc<DmTurnLocks>,
    /// One in-flight detached DM turn per thread (`POST /api/turns` with `thread_id`).
    dm_thread_turn_locks: Arc<DmThreadTurnLocks>,
    /// At most one detached background post-turn compaction per thread id.
    thread_compaction_locks: Arc<ThreadCompactionLocks>,
    /// Dream queue plus per-agent turn activity (dreams run only while an agent is idle).
    dream: Arc<DreamRuntime>,
    /// Routine worker wake/completion coordination.
    routine: Arc<RoutineRuntime>,
    /// Whether built-in `routine_*` tools are offered to agents on turns.
    offer_routine_tools: bool,
    /// Whether built-in `request_secret` (Vault) tool is offered to agents on turns.
    offer_vault_tools: bool,
    /// Whether built-in infinite-thread context tools (`update_plan`, `search_thread_history`) are offered on turns.
    offer_context_tools: bool,
    /// Live presence and drafts (SSR source of truth, fed by [`crate::spawn_presence_registry`]).
    presence: Arc<PresenceRegistry>,
    /// Tool-loop, group-wake, and peer-PM hop ceilings (env-resolved in production).
    turn_limits: TurnLimits,
    /// Shared MCP catalog for every agent (from repo-root `mcp.json` at startup).
    mcp_transport: Option<Arc<McpTransportClient>>,
    /// Sandboxed `shell_exec` settings (`None` = tool disabled, fail-closed default).
    shell_exec: Option<Arc<ShellExecConfig>>,
    /// Persistent interactive PTY sessions + live `shell_exec` tracker per agent.
    terminal: Arc<crate::terminal::TerminalSessionManager>,
    /// Per-agent workspace root (default `/workspace`, synced from `shell_exec` or `with_workspace_root`).
    workspace_root: Arc<std::path::PathBuf>,
    /// Global turn and tool-execution slots (sized from [`TurnLimits`]).
    admission: Arc<Admission>,
    /// Supervision, in-flight drain, and shutdown state shared across clones.
    lifecycle: Arc<RuntimeLifecycle>,
}

/// Process-wide concurrency pools shared by every clone of the state.
pub(crate) struct Admission {
    turns: Arc<tokio::sync::Semaphore>,
    tool_calls: Arc<tokio::sync::Semaphore>,
}

impl Admission {
    fn for_limits(limits: &TurnLimits) -> Self {
        Self {
            turns: Arc::new(tokio::sync::Semaphore::new(
                limits.max_concurrent_turns.get(),
            )),
            tool_calls: Arc::new(tokio::sync::Semaphore::new(
                limits.max_concurrent_tool_calls.get(),
            )),
        }
    }
}

impl Default for Admission {
    fn default() -> Self {
        Self::for_limits(&TurnLimits::default())
    }
}

/// One global turn slot, held for the whole execution of a turn (released on drop).
#[derive(Debug)]
pub struct TurnPermit {
    _permit: tokio::sync::OwnedSemaphorePermit,
}

/// Per-agent async locks for DM turns (one entry per agent id that ever ran a DM turn).
#[derive(Default)]
pub(crate) struct DmTurnLocks {
    by_agent: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl DmTurnLocks {
    async fn acquire(&self, agent_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = {
            let mut by_agent = self.by_agent.lock().unwrap_or_else(PoisonError::into_inner);
            Arc::clone(by_agent.entry(agent_id.to_string()).or_default())
        };
        lock.lock_owned().await
    }
}

struct ActiveDmTurn {
    agent_id: String,
    thread_id: Option<String>,
    cancel_tx: tokio::sync::watch::Sender<u64>,
}

#[derive(Default)]
struct DmThreadTurnLocksInner {
    by_thread: HashMap<String, u64>,
    active_by_token: HashMap<u64, ActiveDmTurn>,
    preempted_agents: std::collections::HashSet<String>,
}

/// Per-thread exclusive turns: at most one in-flight detached DM turn per thread id.
pub(crate) struct DmThreadTurnLocks {
    inner: Mutex<DmThreadTurnLocksInner>,
    next_token: AtomicU64,
    released: tokio::sync::Notify,
}

impl Default for DmThreadTurnLocks {
    fn default() -> Self {
        Self {
            inner: Mutex::new(DmThreadTurnLocksInner::default()),
            next_token: AtomicU64::new(1),
            released: tokio::sync::Notify::new(),
        }
    }
}

/// Held for one detached DM turn; clears the map slot when dropped (success, error, or panic).
pub struct DmThreadTurnGuard {
    thread_id: Option<String>,
    token: u64,
    preempt_watch: crate::gateway::PreemptWatch,
    hub: Arc<DmThreadTurnLocks>,
}

impl DmThreadTurnGuard {
    pub fn preempt_watch(&self) -> crate::gateway::PreemptWatch {
        self.preempt_watch.clone()
    }
}

impl Drop for DmThreadTurnGuard {
    fn drop(&mut self) {
        self.hub.release(self.thread_id.as_deref(), self.token);
    }
}

#[cfg(feature = "test-seams")]
impl DmThreadTurnGuard {
    /// Clear this guard's map slot without dropping the guard (stale-holder integration tests).
    pub fn release_map_slot_for_test(&self) {
        self.hub.release(self.thread_id.as_deref(), self.token);
    }
}

impl DmThreadTurnLocks {
    fn try_acquire(
        self: &Arc<Self>,
        thread_id: Option<&str>,
        agent_id: &str,
    ) -> Option<DmThreadTurnGuard> {
        let token = self.next_token.fetch_add(1, Ordering::Relaxed);
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(tid) = thread_id {
            if inner.by_thread.contains_key(tid) {
                return None;
            }
            inner.by_thread.insert(tid.to_string(), token);
        }
        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(0u64);
        inner.active_by_token.insert(
            token,
            ActiveDmTurn {
                agent_id: agent_id.to_string(),
                thread_id: thread_id.map(str::to_string),
                cancel_tx,
            },
        );
        Some(DmThreadTurnGuard {
            thread_id: thread_id.map(str::to_string),
            token,
            preempt_watch: crate::gateway::PreemptWatch::new(cancel_rx, 0),
            hub: Arc::clone(self),
        })
    }

    /// Wait (no deadline) until the `thread_id` slot is free, then claim it.
    async fn acquire_waiting(
        self: &Arc<Self>,
        thread_id: &str,
        agent_id: &str,
    ) -> DmThreadTurnGuard {
        loop {
            let notified = self.released.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(guard) = self.try_acquire(Some(thread_id), agent_id) {
                return guard;
            }
            notified.await;
        }
    }

    /// Register an operator-approved background tool execution for `POST /api/turns/stop`
    /// cancellation (`active_by_token`). On DM threads (`claim_dm_slot == true`), also claims
    /// `by_thread` when free so concurrent human DM submissions return `TurnInProgress`; on
    /// Group Circle threads (`claim_dm_slot == false`), multiple agents can execute approved
    /// tools concurrently while still responding to `Stop`.
    fn acquire_tool_cancel_guard(
        self: &Arc<Self>,
        thread_id: Option<&str>,
        agent_id: &str,
        claim_dm_slot: bool,
    ) -> DmThreadTurnGuard {
        let token = self.next_token.fetch_add(1, Ordering::Relaxed);
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if claim_dm_slot
            && let Some(tid) = thread_id
            && !inner.by_thread.contains_key(tid)
        {
            inner.by_thread.insert(tid.to_string(), token);
        }
        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(0u64);
        inner.active_by_token.insert(
            token,
            ActiveDmTurn {
                agent_id: agent_id.to_string(),
                thread_id: thread_id.map(str::to_string),
                cancel_tx,
            },
        );
        DmThreadTurnGuard {
            thread_id: thread_id.map(str::to_string),
            token,
            preempt_watch: crate::gateway::PreemptWatch::new(cancel_rx, 0),
            hub: Arc::clone(self),
        }
    }

    fn release(&self, thread_id: Option<&str>, token: u64) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(tid) = thread_id
            && inner.by_thread.get(tid) == Some(&token)
        {
            inner.by_thread.remove(tid);
        }
        inner.active_by_token.remove(&token);
        drop(inner);
        self.released.notify_waiters();
    }

    fn cancel_matching(&self, thread_id: Option<&str>, agent_id: Option<&str>) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let mut matched_agents = Vec::new();
        for active in inner.active_by_token.values() {
            let matches_thread = thread_id.is_some() && active.thread_id.as_deref() == thread_id;
            let matches_agent = agent_id.is_some() && Some(active.agent_id.as_str()) == agent_id;
            if matches_thread || matches_agent {
                let _ = active.cancel_tx.send(1);
                matched_agents.push(active.agent_id.clone());
            }
        }
        let any = !matched_agents.is_empty();
        for agent in matched_agents {
            inner.preempted_agents.insert(agent);
        }
        any
    }

    fn has_matching(&self, thread_id: Option<&str>, agent_id: Option<&str>) -> bool {
        let inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(tid) = thread_id
            && inner.by_thread.contains_key(tid)
        {
            return true;
        }
        inner.active_by_token.values().any(|active| {
            (thread_id.is_some() && active.thread_id.as_deref() == thread_id)
                || (agent_id.is_some() && Some(active.agent_id.as_str()) == agent_id)
        })
    }

    async fn wait_for_idle(&self, thread_id: Option<&str>, agent_id: Option<&str>) {
        loop {
            let notified = self.released.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if !self.has_matching(thread_id, agent_id) {
                return;
            }
            notified.await;
        }
    }

    fn take_agent_preempted(&self, agent_id: &str) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .preempted_agents
            .remove(agent_id)
    }

    #[cfg(feature = "test-seams")]
    fn map_len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .by_thread
            .len()
    }
}

/// Per-thread deduplication guard for detached background post-turn compaction.
#[derive(Default)]
pub(crate) struct ThreadCompactionLocks {
    active: Mutex<std::collections::HashSet<String>>,
}

pub(crate) struct ThreadCompactionGuard {
    locks: Arc<ThreadCompactionLocks>,
    thread_id: String,
}

impl Drop for ThreadCompactionGuard {
    fn drop(&mut self) {
        self.locks
            .active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.thread_id);
    }
}

impl RuntimeApiState {
    pub fn new(event_bus: RuntimeEventBus) -> Self {
        let presence = Arc::clone(event_bus.presence_registry());
        let dream = Arc::new(DreamRuntime::with_activity_and_clock(
            Arc::clone(event_bus.agent_activity()),
            Arc::new(crate::clock::SystemClock),
        ));
        let terminal = Arc::new(crate::terminal::TerminalSessionManager::new(
            event_bus.clone(),
        ));
        Self {
            event_bus,
            server_byok: None,
            openai_compat: None,
            dream_openai_compat: None,
            ingress_stub_llm: false,
            ingress_stub_sequential_provider: None,
            ingress_mcp_stdio: None,
            store: None,
            store_service: Arc::default(),
            group_turn_queues: Arc::new(GroupTurnQueueHub::new()),
            dm_turn_locks: Arc::default(),
            dm_thread_turn_locks: Arc::default(),
            thread_compaction_locks: Arc::default(),
            dream,
            routine: Arc::default(),
            offer_routine_tools: false,
            offer_vault_tools: false,
            offer_context_tools: false,
            presence,
            turn_limits: TurnLimits::default(),
            mcp_transport: None,
            shell_exec: None,
            terminal,
            workspace_root: Arc::new(std::path::PathBuf::from(
                crate::shell_exec::SHELL_EXEC_WORKSPACE_DEFAULT,
            )),
            admission: Arc::default(),
            lifecycle: Arc::default(),
        }
    }

    /// Production/test seam: BYOK on the server (pair with [`Self::with_openai_compat_config`] for HTTP LLM).
    pub fn with_server_byok(event_bus: RuntimeEventBus, byok: ByokCredentials) -> Self {
        let mut state = Self::new(event_bus);
        state.server_byok = Some(byok);
        state
    }

    /// Production `cargo run`: `KREWOS_LLM_API_KEY` and a valid `KREWOS_LLM_BASE_URL` resolved (model defaults).
    pub fn with_server_llm_settings(
        event_bus: RuntimeEventBus,
        settings: crate::server_settings::LlmEnvSettings,
    ) -> Self {
        let mut state =
            Self::with_server_byok(event_bus, ByokCredentials::new("llm", settings.api_key));
        state.openai_compat = Some(settings.config);
        state.dream_openai_compat = Some(settings.dream_config);
        state
    }

    /// Regression seam: BYOK present but keep deterministic stub LLM for offline ingress tests.
    pub fn with_server_byok_stub_llm(event_bus: RuntimeEventBus, byok: ByokCredentials) -> Self {
        let mut state = Self::with_server_byok(event_bus, byok);
        state.ingress_stub_llm = true;
        state
    }

    /// Offline group fan-out tests: stub LLM returns `replies[i]` on the i-th ingress call.
    pub fn with_ingress_stub_sequential_replies(mut self, replies: Vec<String>) -> Self {
        self.ingress_stub_sequential_provider =
            Some(Arc::new(StubByokProvider::with_sequential_replies(replies)));
        self.ingress_stub_llm = true;
        self.openai_compat = None;
        self
    }

    /// Group DM contract tests: sequential stub replies plus optional per-call tool requests.
    pub fn with_ingress_stub_sequential_replies_and_tools(
        mut self,
        replies: Vec<String>,
        tool_calls: Vec<Option<ToolCallRequest>>,
    ) -> Self {
        self.ingress_stub_sequential_provider = Some(Arc::new(
            StubByokProvider::with_sequential_replies_and_tools(replies, tool_calls),
        ));
        self.ingress_stub_llm = true;
        self.openai_compat = None;
        self
    }

    /// Prompt-shape tests: record compiled prompts on the stub (call after the replies builder).
    pub fn with_ingress_stub_prompt_capture(mut self) -> Self {
        let provider = match self.ingress_stub_sequential_provider.take() {
            Some(provider) => provider.as_ref().clone(),
            None => StubByokProvider::with_sequential_replies(Vec::new()),
        };
        self.ingress_stub_sequential_provider = Some(Arc::new(provider.with_prompt_capture()));
        self.ingress_stub_llm = true;
        self
    }

    /// Integration tests: attach a preconfigured sequential [`StubByokProvider`].
    pub fn with_ingress_stub_sequential_provider(mut self, provider: StubByokProvider) -> Self {
        self.ingress_stub_sequential_provider = Some(Arc::new(provider));
        self.ingress_stub_llm = true;
        self.openai_compat = None;
        self
    }

    pub fn ingress_stub_sequential_provider(&self) -> Option<&Arc<StubByokProvider>> {
        self.ingress_stub_sequential_provider.as_ref()
    }

    /// OpenAI-compatible config override (mock HTTP fixture in integration tests).
    pub fn with_openai_compat_config(mut self, config: OpenAiCompatConfig) -> Self {
        self.openai_compat = Some(config);
        self.ingress_stub_llm = false;
        self
    }

    /// Override base URL and model on the OpenAI-compatible provider (integration tests).
    pub fn with_openai_compat_base_url(
        mut self,
        base_url: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        let config = match self.openai_compat.take() {
            Some(existing) => existing.with_base_url(base_url).with_model(model),
            None => OpenAiCompatConfig::new(base_url, model),
        };
        self.openai_compat = Some(config);
        self.ingress_stub_llm = false;
        self
    }

    pub fn with_llm_model(mut self, model: impl Into<String>) -> Self {
        if let Some(config) = &mut self.openai_compat {
            config.model = model.into();
        }
        self
    }

    /// Integration seam: SQLite store for thread list + turn persistence.
    pub fn with_sqlite_store(event_bus: RuntimeEventBus, store: SqliteStore) -> Self {
        Self::new(event_bus).with_attached_sqlite_store(store)
    }

    /// BYOK + store for turn ingress persistence tests (stub LLM for offline green).
    pub fn with_server_byok_and_sqlite_store(
        event_bus: RuntimeEventBus,
        byok: ByokCredentials,
        store: SqliteStore,
    ) -> Self {
        Self::with_server_byok_stub_llm(event_bus, byok).with_sqlite_store_attach(store)
    }

    /// BYOK + OpenAI-compat + store.
    pub fn with_server_byok_openai_compat_and_sqlite_store(
        event_bus: RuntimeEventBus,
        byok: ByokCredentials,
        openai_base_url: impl Into<String>,
        model: impl Into<String>,
        store: SqliteStore,
    ) -> Self {
        Self::with_server_byok(event_bus, byok)
            .with_openai_compat_base_url(openai_base_url, model)
            .with_sqlite_store_attach(store)
    }

    /// Attach SQLite persistence to an existing production/test state (BYOK + LLM config unchanged).
    pub fn with_attached_sqlite_store(self, store: SqliteStore) -> Self {
        self.with_attached_sqlite_store_arc(Arc::new(Mutex::new(store)))
    }

    /// Attach an already-shared `Arc<Mutex<SqliteStore>>` and run startup turn recovery.
    pub fn with_attached_sqlite_store_arc(mut self, store: Arc<Mutex<SqliteStore>>) -> Self {
        let now_ms = unix_millis(self.clock().now());
        {
            let guard = store.lock().unwrap_or_else(PoisonError::into_inner);
            if let Err(err) = guard.recover_interrupted_turns() {
                tracing::warn!(error = %err, "failed to recover interrupted turns on store attach");
            }
            if let Err(err) = guard.recover_orphaned_permission_audits() {
                tracing::warn!(
                    error = %err,
                    "failed to recover orphaned permission audits on store attach"
                );
            }
            if let Err(err) = guard.reset_running_routines(now_ms) {
                tracing::warn!(error = %err, "failed to reset running routines on store attach");
            }
            match guard.list_tool_approval_requests(
                None,
                Some(crate::permissions::ToolApprovalStatus::Pending),
                200,
            ) {
                Ok(pending) => {
                    for req in pending.into_iter().rev() {
                        self.presence.seed_awaiting_approval_with_id(
                            &req.agent_id,
                            Some(&req.thread_id),
                            Some(&req.id),
                        );
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "failed to seed awaiting_approval presence on store attach"
                    );
                }
            }
        }
        self.store = Some(store);
        self.store_service = Arc::default();
        self
    }

    fn with_sqlite_store_attach(self, store: SqliteStore) -> Self {
        self.with_attached_sqlite_store(store)
    }

    /// Override the turn ceilings (production: [`crate::turn_limits_from_env`]).
    pub fn with_turn_limits(mut self, turn_limits: TurnLimits) -> Self {
        self.turn_limits = turn_limits;
        self.admission = Arc::new(Admission::for_limits(&turn_limits));
        self
    }

    pub fn turn_limits(&self) -> TurnLimits {
        self.turn_limits
    }

    /// Take a global turn slot without waiting (`None` = every slot is in use).
    pub fn try_acquire_turn_permit(&self) -> Option<TurnPermit> {
        Arc::clone(&self.admission.turns)
            .try_acquire_owned()
            .ok()
            .map(|permit| TurnPermit { _permit: permit })
    }

    /// Wait for a global turn slot (group workers: their queue is already bounded).
    pub(crate) async fn acquire_turn_permit(&self) -> Option<TurnPermit> {
        Arc::clone(&self.admission.turns)
            .acquire_owned()
            .await
            .ok()
            .map(|permit| TurnPermit { _permit: permit })
    }

    /// Global pool bounding concurrent tool executions across every turn.
    pub fn tool_call_permits(&self) -> Arc<tokio::sync::Semaphore> {
        Arc::clone(&self.admission.tool_calls)
    }

    pub fn sqlite_store(&self) -> Option<&Arc<Mutex<SqliteStore>>> {
        self.store.as_ref()
    }

    pub(crate) fn has_sqlite_store(&self) -> bool {
        self.store.is_some()
    }

    /// One lazily started, bounded executor shared by every clone of this state.
    pub fn sqlite_service(&self) -> Result<SqliteService, crate::store::StoreError> {
        let store = self
            .store
            .as_ref()
            .ok_or(crate::store::StoreError::Unavailable)?;
        let lifecycle = Arc::clone(&self.lifecycle);
        self.store_service
            .get_or_init(|| {
                let service = SqliteService::start(store.clone(), QueueCapacity::default());
                if let Ok(ref svc) = service {
                    let lc = Arc::clone(&lifecycle);
                    svc.set_failure_hook(move || {
                        lc.mark_sqlite_worker_failed();
                    });
                }
                service
            })
            .clone()
    }

    pub async fn call_store<T, F>(&self, operation: F) -> Result<T, crate::store::StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&SqliteStore) -> Result<T, crate::store::StoreError> + Send + 'static,
    {
        self.sqlite_service()?.submit(operation)?.await
    }

    pub(crate) fn call_store_blocking<T, F>(
        &self,
        operation: F,
    ) -> Result<T, crate::store::StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&SqliteStore) -> Result<T, crate::store::StoreError> + Send + 'static,
    {
        self.sqlite_service()?.execute_blocking(operation)
    }

    pub fn presence_registry(&self) -> &Arc<PresenceRegistry> {
        &self.presence
    }

    pub fn event_bus(&self) -> &RuntimeEventBus {
        &self.event_bus
    }

    pub fn group_turn_queues(&self) -> &Arc<GroupTurnQueueHub> {
        &self.group_turn_queues
    }

    pub fn lifecycle(&self) -> &Arc<RuntimeLifecycle> {
        &self.lifecycle
    }

    /// Initiate shutdown (`idempotent`): stops new turn admission and closes SSE streams.
    pub fn begin_shutdown(&self) -> bool {
        self.lifecycle.begin_shutdown()
    }

    pub fn is_shutting_down(&self) -> bool {
        self.lifecycle.is_shutting_down()
    }

    /// Execute the bounded graceful shutdown sequence using [`DEFAULT_SHUTDOWN_DRAIN_TIMEOUT`].
    pub async fn shutdown(&self) -> ShutdownReport {
        self.shutdown_with_timeout(DEFAULT_SHUTDOWN_DRAIN_TIMEOUT)
            .await
    }

    /// Execute bounded graceful shutdown:
    /// 1. Stop new turn admission, freeze group queue popping, and wake open SSE streams.
    /// 2. Wait up to `drain_timeout` for in-flight turns and dream passes to finish.
    /// 3. If the deadline expires, abort remaining in-flight tasks and recover interrupted turns / dream jobs in SQLite.
    /// 4. Shut down MCP transport connections and drain/join the SQLite worker thread.
    pub async fn shutdown_with_timeout(
        &self,
        drain_timeout: std::time::Duration,
    ) -> ShutdownReport {
        self.begin_shutdown();
        self.dream.notify_wake();
        self.routine.notify_wake();

        let drained_in_time =
            tokio::time::timeout(drain_timeout, self.lifecycle.wait_for_in_flight_drain())
                .await
                .is_ok();

        let aborted_in_flight_tasks = if drained_in_time {
            0
        } else {
            let aborted = self.lifecycle.abort_in_flight_tasks();
            // Yield briefly so aborted tasks drop their guards before SQLite recovery runs.
            tokio::task::yield_now().await;
            aborted
        };

        self.lifecycle.abort_background_workers();

        let mut interrupted_turns_recovered = 0;
        let mut reset_dream_jobs = 0;
        if let Some(store_arc) = self.store.as_ref() {
            let store_for_recovery = Arc::clone(store_arc);
            let now_ms = unix_millis(self.clock().now());
            let recovered = if let Some(Ok(service)) = self.store_service.get() {
                if service.is_worker_alive() {
                    match service.submit(move |store| {
                        let turns = store.recover_interrupted_turns()?;
                        let dreams = store.reset_running_dream_jobs()?;
                        let _ = store.reset_running_routines(now_ms);
                        Ok((turns, dreams))
                    }) {
                        Ok(fut) => fut.await.ok(),
                        Err(_) => None,
                    }
                } else {
                    None
                }
            } else {
                None
            };
            let (turns, dreams) = recovered.unwrap_or_else(|| {
                let guard = store_for_recovery
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                let turns = guard.recover_interrupted_turns().unwrap_or(0);
                let dreams = guard.reset_running_dream_jobs().unwrap_or(0);
                let _ = guard.reset_running_routines(now_ms);
                (turns, dreams)
            });
            interrupted_turns_recovered = turns;
            reset_dream_jobs = dreams;
        }

        if let Some(shell_cfg) = self.shell_exec_config() {
            shell_cfg.lsp_manager().shutdown_all().await;
        }

        if let Some(mcp) = self.mcp_transport.as_ref() {
            mcp.shutdown().await;
        }

        if let Some(Ok(service)) = self.store_service.get() {
            service.shutdown().await;
        }

        ShutdownReport {
            drained_in_time,
            aborted_in_flight_tasks,
            interrupted_turns_recovered,
            reset_dream_jobs,
        }
    }

    /// Wait for (then hold) the DM turn slot of `agent_id` until the guard drops.
    pub(crate) async fn lock_dm_turn(&self, agent_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        self.dm_turn_locks.acquire(agent_id).await
    }

    /// Hold for the whole detached DM turn on `thread_id`; `None` when a turn is already running.
    pub(crate) fn try_lock_dm_thread(
        &self,
        thread_id: Option<&str>,
        agent_id: &str,
    ) -> Option<DmThreadTurnGuard> {
        self.dm_thread_turn_locks.try_acquire(thread_id, agent_id)
    }

    /// Hold while a detached background post-turn compaction runs on `thread_id`; `None` when one
    /// is already in flight on that thread.
    pub(crate) fn try_lock_thread_compaction(
        &self,
        thread_id: &str,
    ) -> Option<ThreadCompactionGuard> {
        let mut active = self
            .thread_compaction_locks
            .active
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !active.insert(thread_id.to_string()) {
            return None;
        }
        Some(ThreadCompactionGuard {
            locks: Arc::clone(&self.thread_compaction_locks),
            thread_id: thread_id.to_string(),
        })
    }

    /// Wait for the `thread_id` DM turn slot without a deadline; `None` once shutdown begins.
    pub(crate) async fn lock_dm_thread_waiting(
        &self,
        thread_id: &str,
        agent_id: &str,
    ) -> Option<DmThreadTurnGuard> {
        tokio::select! {
            guard = self.dm_thread_turn_locks.acquire_waiting(thread_id, agent_id) => Some(guard),
            () = self.lifecycle.wait_for_shutdown() => None,
        }
    }

    /// Register an approved background tool execution for `POST /api/turns/stop` cancellation.
    pub(crate) fn acquire_tool_cancel_guard(
        &self,
        thread_id: Option<&str>,
        agent_id: &str,
        claim_dm_slot: bool,
    ) -> DmThreadTurnGuard {
        self.dm_thread_turn_locks
            .acquire_tool_cancel_guard(thread_id, agent_id, claim_dm_slot)
    }

    /// Signal cancellation to any active DM turn matching `thread_id` or `agent_id`.
    pub(crate) fn cancel_dm_turns(&self, thread_id: Option<&str>, agent_id: Option<&str>) -> bool {
        self.dm_thread_turn_locks
            .cancel_matching(thread_id, agent_id)
    }

    /// Wait until all active DM turns matching `thread_id` or `agent_id` have released their guard.
    pub async fn wait_for_dm_turns_idle(&self, thread_id: Option<&str>, agent_id: Option<&str>) {
        self.dm_thread_turn_locks
            .wait_for_idle(thread_id, agent_id)
            .await;
    }

    /// Consume and return whether the prior DM turn for `agent_id` was preempted/stopped.
    pub(crate) fn take_dm_turn_preempted(&self, agent_id: &str) -> bool {
        self.dm_thread_turn_locks.take_agent_preempted(agent_id)
    }

    #[cfg(feature = "test-seams")]
    pub(crate) fn dm_thread_turn_lock_map_len(&self) -> usize {
        self.dm_thread_turn_locks.map_len()
    }

    pub(crate) fn dream_runtime(&self) -> &Arc<DreamRuntime> {
        &self.dream
    }

    pub(crate) fn routine_runtime(&self) -> &Arc<RoutineRuntime> {
        &self.routine
    }

    /// Enable or disable the built-in `routine_*` agent tools on turns.
    pub fn with_routine_tools(mut self, enabled: bool) -> Self {
        self.offer_routine_tools = enabled;
        self
    }

    pub fn routine_tools_enabled(&self) -> bool {
        self.offer_routine_tools
    }

    /// Enable or disable the built-in `request_secret` (Vault) agent tool on turns.
    pub fn with_vault_tools(mut self, enabled: bool) -> Self {
        self.offer_vault_tools = enabled;
        self
    }

    pub fn vault_tools_enabled(&self) -> bool {
        self.offer_vault_tools
    }

    /// Enable or disable the built-in infinite-thread context tools (`update_plan`, `search_thread_history`).
    pub fn with_context_tools(mut self, enabled: bool) -> Self {
        self.offer_context_tools = enabled;
        self
    }

    pub fn context_tools_enabled(&self) -> bool {
        self.offer_context_tools
    }

    /// Per-agent turn-in-flight tracker shared by turns and the dream worker.
    pub fn agent_activity(&self) -> &Arc<AgentActivity> {
        self.dream.activity()
    }

    /// Wall clock for memory and dream scheduling (system clock unless a test injects one).
    pub fn clock(&self) -> &Arc<dyn Clock> {
        self.dream.clock()
    }

    /// Test seam: deterministic clock (call before cloning the state or spawning workers).
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.dream = Arc::new(DreamRuntime::with_activity_and_clock(
            Arc::clone(self.event_bus.agent_activity()),
            clock,
        ));
        self
    }

    /// Resume any `queued` group turns persisted before a process restart in FIFO (`seq`) order.
    pub fn resume_queued_turns(&self) {
        if self.is_shutting_down() {
            return;
        }
        let Some(store_arc) = self.store.as_ref() else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        if !self.group_turn_queues.claim_startup_recovery() {
            return;
        };
        let (prepared, queued_dm) = {
            let guard = store_arc.lock().unwrap_or_else(PoisonError::into_inner);
            (
                crate::turns::load_recovered_queued_group_turns(&guard, self.workspace_root()),
                guard.list_queued_dm_turns().unwrap_or_default(),
            )
        };
        // One FIFO driver per DM thread for continuations queued before the restart.
        let mut dm_threads = std::collections::BTreeMap::new();
        for turn in queued_dm {
            if let Some(agent_id) = turn.agent_id {
                dm_threads.entry(turn.thread_id).or_insert(agent_id);
            }
        }
        for (thread_id, agent_id) in dm_threads {
            let state = self.clone();
            handle.spawn(async move {
                crate::turns::drive_queued_dm_turns(&state, &thread_id, &agent_id).await;
            });
        }
        if !prepared.is_empty() {
            self.group_turn_queues.resume_recovered_turns(
                Arc::new(self.clone()),
                prepared,
                &handle,
            );
        }
    }

    /// Test seam: wait until async group turn workers finish.
    pub async fn flush_group_turn_queues(&self) {
        self.resume_queued_turns();
        self.group_turn_queues.flush().await;
    }

    pub fn server_byok(&self) -> Option<&ByokCredentials> {
        self.server_byok.as_ref()
    }

    pub fn openai_compat_config(&self) -> Option<&OpenAiCompatConfig> {
        self.openai_compat.as_ref()
    }

    /// Config for memory dreams: the dream override when set, else the turn config.
    pub fn dream_openai_compat_config(&self) -> Option<&OpenAiCompatConfig> {
        self.dream_openai_compat
            .as_ref()
            .or(self.openai_compat.as_ref())
    }

    /// Test seam: dedicated dream model on the same endpoint.
    pub fn with_dream_openai_compat_config(mut self, config: OpenAiCompatConfig) -> Self {
        self.dream_openai_compat = Some(config);
        self
    }

    pub fn ingress_uses_stub_llm(&self) -> bool {
        self.ingress_stub_llm
    }

    /// Stdio MCP fixture for `POST /api/turns` real-turn smoke (local only).
    pub fn with_ingress_mcp_stdio_fixture(mut self, fixture: IngressMcpStdioFixture) -> Self {
        self.ingress_mcp_stdio = Some(fixture);
        self
    }

    pub fn ingress_mcp_stdio_fixture(&self) -> Option<&IngressMcpStdioFixture> {
        self.ingress_mcp_stdio.as_ref()
    }

    pub fn with_mcp_transport_client(
        mut self,
        mcp_transport: Option<Arc<McpTransportClient>>,
    ) -> Self {
        self.mcp_transport = mcp_transport;
        self
    }

    pub fn mcp_transport_client(&self) -> Option<&Arc<McpTransportClient>> {
        self.mcp_transport.as_ref()
    }

    /// Enable `shell_exec` for every agent turn (production: [`crate::shell_exec_config_from_env`]).
    pub fn with_shell_exec_config(mut self, shell_exec: Option<ShellExecConfig>) -> Self {
        if let Some(ref cfg) = shell_exec {
            self.workspace_root = Arc::new(cfg.workspace_root().to_path_buf());
        }
        self.shell_exec = shell_exec.map(Arc::new);
        self
    }

    pub fn shell_exec_config(&self) -> Option<&Arc<ShellExecConfig>> {
        self.shell_exec.as_ref()
    }

    /// Look up the persisted `sandbox_uid` for `agent_id` in SQLite (`None` when no store or not found).
    pub async fn agent_sandbox_uid(&self, agent_id: &str) -> Option<u32> {
        let id = agent_id.trim().to_string();
        if id.is_empty() || !self.has_sqlite_store() {
            return None;
        }
        self.call_store(move |store| store.get_agent(&id).map(|a| a.sandbox_uid))
            .await
            .ok()
    }

    /// Resolve a [`ShellExecConfig`] specialized for `agent_id`'s unique `sandbox_uid` (`<uid>:<uid>`
    /// Execution identity and `<uid>:<workspace_gid>` workspace provisioning identity).
    pub async fn shell_exec_config_for_agent(
        &self,
        agent_id: &str,
    ) -> Option<Arc<ShellExecConfig>> {
        let base = self.shell_exec.as_ref()?;
        match self.agent_sandbox_uid(agent_id).await {
            Some(uid) => Some(Arc::new(base.for_agent_uid(uid))),
            None => Some(Arc::clone(base)),
        }
    }

    pub fn terminal_manager(&self) -> &Arc<crate::terminal::TerminalSessionManager> {
        &self.terminal
    }

    /// Override the per-agent workspace root directory (`<workspace_root>/<agent_id>/.agents/skills/`).
    pub fn with_workspace_root(mut self, workspace_root: impl Into<std::path::PathBuf>) -> Self {
        self.workspace_root = Arc::new(workspace_root.into());
        self
    }

    pub fn workspace_root(&self) -> &std::path::Path {
        self.workspace_root.as_path()
    }

    /// Sandbox identity for agent workspace operations: from [`Self::shell_exec_config`] when
    /// Enabled, else from `KREWOS_SHELL_EXEC_UID` / `KREWOS_SHELL_EXEC_GID` if both are set.
    pub fn sandbox_identity(&self) -> crate::shell_exec::SandboxIdentity {
        if let Some(cfg) = self.shell_exec.as_ref() {
            return cfg.workspace_identity();
        }
        crate::shell_exec::sandbox_identity_from_lookup(|name| std::env::var(name).ok())
    }

    /// Workspace sandbox identity (`<agent_uid>:<workspace_gid>`) for provisioning, inspecting,
    /// Or deleting `<workspace_root>/<agent_id>`.
    pub fn workspace_sandbox_identity_for_agent_uid(
        &self,
        agent_uid: Option<u32>,
    ) -> crate::shell_exec::SandboxIdentity {
        let base = self.sandbox_identity();
        match (base, agent_uid) {
            (
                crate::shell_exec::SandboxIdentity::SwitchTo {
                    uid: base_uid,
                    gid: workspace_gid,
                },
                Some(raw_uid),
            ) => crate::shell_exec::SandboxIdentity::SwitchTo {
                uid: crate::shell_exec::SandboxUid::new(raw_uid).unwrap_or(base_uid),
                gid: workspace_gid,
            },
            (other, _) => other,
        }
    }

    /// Provision (or adopt) `<workspace_root>/<agent_id>` when a workspace root is configured or present.
    pub async fn ensure_agent_workspace_dir(
        &self,
        agent_id: &str,
        known_sandbox_uid: Option<u32>,
    ) -> std::io::Result<()> {
        let id = agent_id.trim().to_string();
        if crate::shell_exec::AgentWorkdir::parse(&id).is_none() {
            return Ok(());
        }
        let ws_root = self.workspace_root.as_path();
        let has_explicit_workspace = self.shell_exec.is_some()
            || ws_root != std::path::Path::new(crate::shell_exec::SHELL_EXEC_WORKSPACE_DEFAULT)
            || ws_root.is_dir();
        if !has_explicit_workspace {
            return Ok(());
        }
        let uid = match known_sandbox_uid {
            Some(u) => Some(u),
            None => self.agent_sandbox_uid(&id).await,
        };
        let ws_identity = self.workspace_sandbox_identity_for_agent_uid(uid);
        let ws_root_buf = ws_root.to_path_buf();
        tokio::task::spawn_blocking(move || {
            crate::shell_exec::ensure_agent_workspace_dir_sync(&ws_root_buf, ws_identity, &id)
        })
        .await
        .map_err(|err| std::io::Error::other(err.to_string()))?
    }
}
