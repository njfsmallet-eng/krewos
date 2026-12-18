//! Process-wide MCP client on the official rmcp SDK: stdio and streamable HTTP.
//!
//! rmcp services run on a dedicated Tokio runtime owned by [`McpTransportClient`]: sync startup
//! code can connect from anywhere (including inside the app runtime), and async callers await
//! tool calls without blocking an app worker thread.
//!
//! Proxies come from the shell: remote transports use reqwest's `HTTP_PROXY` / `HTTPS_PROXY` /
//! `NO_PROXY` support; stdio children inherit the parent environment as-is.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use krewos_events::{RuntimeEvent, ToolEnd};
use process_wrap::tokio::CommandWrap;
#[cfg(unix)]
use process_wrap::tokio::ProcessGroup;
use reqwest::header::{HeaderName, HeaderValue};
use rmcp::model::{CallToolRequestParams, ClientConfig, Implementation, Tool};
use rmcp::service::{NotificationContext, RunningService, ServiceError};
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::transport::{IntoTransport, StreamableHttpClientTransport, TokioChildProcess};
use rmcp::{ClientHandler, RoleClient, ServiceExt};
use serde_json::{Value, json};

use crate::browser_tabs::{
    BROWSER_SNAPSHOT_TOOL_NAME, BROWSER_TABS_TOOL_NAME, BrowserProfileOp, BrowserTabState,
    CloseAgentTabPlan, EnsureTabPlan, PostToolPlan, is_agent_scoped_browser_tool,
    is_runtime_internal_mcp_tool, parse_browser_tabs, scoped_internal_browser_args,
    strip_open_tabs_section_from_mcp_value,
};
use crate::gateway::ToolCallRequest;
use crate::mcp_config::{McpServerEndpoint, ResolvedMcpServer};
use crate::turn_limits::MCP_TOOL_RESULT_MAX_CHARS_DEFAULT;

/// Per-server handshake + `tools/list` budget at startup (seconds).
pub const KREWOS_MCP_CONNECT_TIMEOUT_SECS_ENV: &str = "KREWOS_MCP_CONNECT_TIMEOUT_SECS";
/// Per-call `tools/call` budget (seconds).
pub const KREWOS_MCP_CALL_TIMEOUT_SECS_ENV: &str = "KREWOS_MCP_CALL_TIMEOUT_SECS";

const MCP_RUNTIME_WORKER_THREADS: usize = 2;
const MCP_TOOL_NAME_MAX_LEN: usize = 64;
#[cfg(unix)]
const STDIO_KILL_GRACE: Duration = Duration::from_millis(500);
/// Consecutive failed stdio restart attempts (across distinct agent wakes) before abandoning.
const STDIO_RESTART_ABANDON_AFTER_FAILURES: u32 = 3;
/// Per-server wake tokens that already consumed a restart attempt (monotonic ids; evict oldest).
const STDIO_RESTART_WAKE_ATTEMPT_HISTORY: usize = 64;

/// Startup budget for one server (handshake + `tools/list`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct McpConnectTimeout(Duration);

impl McpConnectTimeout {
    pub const DEFAULT: Self = Self(Duration::from_secs(60));

    pub fn new(timeout: Duration) -> Self {
        Self(timeout)
    }

    pub fn get(self) -> Duration {
        self.0
    }
}

impl Default for McpConnectTimeout {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Budget for one `tools/call`; a stuck server yields a failed `tool.end`, not a hung turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct McpCallTimeout(Duration);

impl McpCallTimeout {
    pub const DEFAULT: Self = Self(Duration::from_secs(120));

    pub fn new(timeout: Duration) -> Self {
        Self(timeout)
    }

    pub fn get(self) -> Duration {
        self.0
    }
}

impl Default for McpCallTimeout {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct McpClientSettings {
    pub connect_timeout: McpConnectTimeout,
    pub call_timeout: McpCallTimeout,
    /// Max characters of tool text on `tool.end` (same ceiling as the model loop).
    pub tool_result_max_chars: usize,
    /// Bounded wake-token history per stdio server (restart budget bookkeeping).
    pub stdio_restart_wake_attempt_history: usize,
    /// Consecutive failed stdio restarts across wakes before the server is abandoned.
    pub stdio_restart_abandon_after_failures: u32,
}

impl Default for McpClientSettings {
    fn default() -> Self {
        Self {
            connect_timeout: McpConnectTimeout::default(),
            call_timeout: McpCallTimeout::default(),
            tool_result_max_chars: MCP_TOOL_RESULT_MAX_CHARS_DEFAULT,
            stdio_restart_wake_attempt_history: STDIO_RESTART_WAKE_ATTEMPT_HISTORY,
            stdio_restart_abandon_after_failures: STDIO_RESTART_ABANDON_AFTER_FAILURES,
        }
    }
}

impl McpClientSettings {
    /// Build from an env-style lookup; missing, zero, or unparsable values keep defaults.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        let secs = |key: &str| {
            lookup(key)
                .and_then(|raw| raw.trim().parse::<u64>().ok())
                .filter(|secs| *secs > 0)
                .map(Duration::from_secs)
        };
        Self {
            connect_timeout: secs(KREWOS_MCP_CONNECT_TIMEOUT_SECS_ENV)
                .map(McpConnectTimeout::new)
                .unwrap_or_default(),
            call_timeout: secs(KREWOS_MCP_CALL_TIMEOUT_SECS_ENV)
                .map(McpCallTimeout::new)
                .unwrap_or_default(),
            tool_result_max_chars: MCP_TOOL_RESULT_MAX_CHARS_DEFAULT,
            stdio_restart_wake_attempt_history: STDIO_RESTART_WAKE_ATTEMPT_HISTORY,
            stdio_restart_abandon_after_failures: STDIO_RESTART_ABANDON_AFTER_FAILURES,
        }
    }

    pub fn with_tool_result_max_chars(mut self, max_chars: usize) -> Self {
        self.tool_result_max_chars = max_chars;
        self
    }

    pub fn with_stdio_restart_wake_attempt_history(mut self, limit: usize) -> Self {
        self.stdio_restart_wake_attempt_history = limit;
        self
    }

    pub fn with_stdio_restart_abandon_after_failures(mut self, limit: u32) -> Self {
        self.stdio_restart_abandon_after_failures = limit;
        self
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct McpToolDescriptor {
    pub name: String,
    pub description: Option<String>,
    pub server_name: String,
    /// MCP `tools/list` `inputSchema` (JSON Schema for tool arguments).
    pub input_schema: Value,
    /// MCP `tools/list` `annotations` (`readOnlyHint`, `destructiveHint`, `idempotentHint`, `openWorldHint`).
    pub hints: crate::permissions::McpToolHints,
}

fn mcp_tool_hints_from_rmcp(tool: &Tool) -> crate::permissions::McpToolHints {
    let Some(ann) = tool.annotations.as_ref() else {
        return crate::permissions::McpToolHints::default();
    };
    crate::permissions::McpToolHints {
        read_only_hint: ann.read_only_hint,
        destructive_hint: ann.destructive_hint,
        idempotent_hint: ann.idempotent_hint,
        open_world_hint: ann.open_world_hint,
    }
}

/// OpenAI `tools[].function.parameters` from an MCP `inputSchema`.
pub fn mcp_input_schema_to_openai_parameters(input_schema: &Value) -> Value {
    if input_schema.is_object() {
        input_schema.clone()
    } else {
        json!({
            "type": "object",
            "additionalProperties": true
        })
    }
}

/// MCP `tools/call` semantic failure (`isError: true` in the result object).
pub fn mcp_call_result_is_error(result: &Value) -> bool {
    result.get("isError").and_then(|v| v.as_bool()) == Some(true)
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct McpInvokeOutcome {
    pub bus_events: Vec<RuntimeEvent>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum McpTransportError {
    #[error("mcp transport connect failed: {0}")]
    ConnectFailed(String),
    #[error("mcp tool not granted for invoke (gateway should refuse before transport)")]
    NotGranted,
    #[error("mcp tool not found in catalog: {0}")]
    ToolNotFound(String),
}

/// Why a `tools/call` produced a failed `tool.end` (stable `detail` on the bus).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CallFailure {
    Timeout,
    TransportClosed,
    RpcError,
    ServerUnavailable,
    ServerAbandoned,
}

impl CallFailure {
    fn detail(self) -> &'static str {
        match self {
            Self::Timeout => "timeout",
            Self::TransportClosed => "transport_closed",
            Self::RpcError => "rpc_error",
            Self::ServerUnavailable => "mcp_server_unavailable",
            Self::ServerAbandoned => "mcp_server_abandoned",
        }
    }
}

fn classify_service_error(error: &ServiceError) -> CallFailure {
    match error {
        ServiceError::Timeout { .. } => CallFailure::Timeout,
        ServiceError::TransportSend(_)
        | ServiceError::TransportClosed
        | ServiceError::Cancelled { .. } => CallFailure::TransportClosed,
        ServiceError::McpError(_)
        | ServiceError::UnexpectedResponse
        | ServiceError::SubscriptionLagged { .. }
        | ServiceError::InputRequiredRoundsExceeded { .. } => CallFailure::RpcError,
        // `ServiceError` is `#[non_exhaustive]` upstream.
        _ => CallFailure::RpcError,
    }
}

type ToolCache = Arc<RwLock<Vec<Tool>>>;

/// rmcp client handler: identifies krewos and refreshes the cached catalog on `list_changed`.
#[derive(Clone)]
struct CatalogHandler {
    server_name: Arc<str>,
    tools: ToolCache,
}

impl ClientHandler for CatalogHandler {
    fn get_info(&self) -> ClientConfig {
        let mut info = ClientConfig::default();
        info.client_info = Implementation::new("krewos-runtime", env!("CARGO_PKG_VERSION"));
        info
    }

    async fn on_tool_list_changed(&self, context: NotificationContext<RoleClient>) {
        let peer = context.peer.clone();
        let tools = Arc::clone(&self.tools);
        let server_name = Arc::clone(&self.server_name);
        // Off the notification path: the service loop must stay free to read the response.
        tokio::spawn(async move {
            match peer.list_all_tools().await {
                Ok(fresh) => {
                    tracing::info!(
                        server = %server_name,
                        tools = fresh.len(),
                        "MCP tool list changed; catalog refreshed"
                    );
                    store_tools(&tools, fresh);
                }
                Err(error) => tracing::warn!(
                    server = %server_name,
                    error = %error,
                    "MCP tool list refresh failed; keeping previous catalog"
                ),
            }
        });
    }
}

fn store_tools(cache: &ToolCache, tools: Vec<Tool>) {
    match cache.write() {
        Ok(mut guard) => *guard = tools,
        Err(poisoned) => *poisoned.into_inner() = tools,
    }
}

fn read_tools(cache: &ToolCache) -> Vec<Tool> {
    match cache.read() {
        Ok(guard) => guard.clone(),
        Err(poisoned) => poisoned.into_inner().clone(),
    }
}

struct StdioRestartState {
    transport_dead: bool,
    consecutive_restart_failures: u32,
    abandoned: bool,
    abandon_logged: bool,
    /// Wake tokens that already triggered a restart attempt (sorted ascending).
    attempted_wake_tokens: Vec<u64>,
    /// Tokens at or below this id are treated as consumed even if evicted from the bounded set.
    evicted_watermark: u64,
}

/// Per-turn stdio restart budget token from [`McpTransportClient::begin_stdio_wake`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StdioWakeToken(u64);

impl StdioWakeToken {
    fn id(self) -> u64 {
        self.0
    }
}

fn wake_attempt_already_recorded(state: &StdioRestartState, wake: StdioWakeToken) -> bool {
    let id = wake.id();
    id <= state.evicted_watermark || state.attempted_wake_tokens.binary_search(&id).is_ok()
}

fn record_wake_attempt(state: &mut StdioRestartState, wake: StdioWakeToken, history_limit: usize) {
    let id = wake.id();
    if wake_attempt_already_recorded(state, wake) {
        return;
    }
    state.attempted_wake_tokens.push(id);
    state.attempted_wake_tokens.sort_unstable();
    while state.attempted_wake_tokens.len() > history_limit {
        let evicted = state.attempted_wake_tokens.remove(0);
        state.evicted_watermark = state.evicted_watermark.max(evicted);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpServerHealthStatus {
    Connected,
    Degraded,
    Abandoned,
    ConnectFailed,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct McpServerSnapshot {
    pub name: String,
    pub status: McpServerHealthStatus,
    pub approved_tools: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct McpCapabilitySnapshot {
    pub configured_servers: usize,
    pub connected_servers: usize,
    pub degraded_servers: usize,
    pub abandoned_servers: usize,
    pub failed_servers: usize,
    pub approved_tools: usize,
    pub servers: Vec<McpServerSnapshot>,
}

struct StdioServerConfig {
    command: String,
    args: Vec<String>,
    env: HashMap<String, String>,
    wake_attempt_history_limit: usize,
    abandon_after_failures: u32,
    restart: tokio::sync::Mutex<StdioRestartState>,
    transport_dead_flag: std::sync::atomic::AtomicBool,
    abandoned_flag: std::sync::atomic::AtomicBool,
    /// At most one stdio restart in flight per server; concurrent calls share the result.
    restart_lock: tokio::sync::Mutex<()>,
}

struct RemoteServerConfig {
    url: String,
    headers: HashMap<String, String>,
    transport_dead_flag: std::sync::atomic::AtomicBool,
    /// At most one remote HTTP reconnect in flight per server; concurrent calls share the result.
    reconnect_lock: tokio::sync::Mutex<()>,
}

struct ConnectedServer {
    name: String,
    service: Arc<tokio::sync::RwLock<Arc<RunningService<RoleClient, CatalogHandler>>>>,
    tools: ToolCache,
    /// Shared-catalog approval, fixed at connect: the explicit `tools` list from `mcp.json`, or
    /// the tools advertised at the initial handshake. `list_changed` never widens it.
    approved: std::collections::BTreeSet<String>,
    /// Process group leader of a stdio child (killed with the whole group on drop).
    process_group: Arc<std::sync::Mutex<Option<u32>>>,
    stdio: Option<StdioServerConfig>,
    remote: Option<RemoteServerConfig>,
    /// Monotonic session generation incremented each time the server reconnects.
    session_generation: AtomicU64,
    /// Per-agent browser window tab bookkeeping (synchronized briefly without `.await`).
    browser_tabs: Arc<std::sync::Mutex<BrowserTabState>>,
    /// Per-agent async locks so different agents can run `browser_*` tools concurrently while
    /// calls for the same agent are serialized.
    browser_agent_locks: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl ConnectedServer {
    fn browser_agent_lock(&self, agent_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut map = self
            .browser_agent_locks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        Arc::clone(
            map.entry(agent_id.to_string())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }

    fn with_browser_tabs<R>(&self, f: impl FnOnce(&mut BrowserTabState) -> R) -> R {
        let mut guard = self.browser_tabs.lock().unwrap_or_else(|e| e.into_inner());
        guard.sync_session_generation(self.session_generation.load(Ordering::SeqCst));
        f(&mut guard)
    }
}

fn server_advertises_tool(server: &ConnectedServer, tool_name: &str) -> bool {
    read_tools(&server.tools)
        .iter()
        .any(|tool| tool.name.as_ref() == tool_name)
}

/// One routable catalog entry (deduplicated, LLM-safe name).
struct CatalogEntry {
    server_index: usize,
    tool: Tool,
}

/// OpenAI function names: `^[a-zA-Z0-9_-]{1,64}$`.
fn tool_name_is_llm_safe(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MCP_TOOL_NAME_MAX_LEN
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CatalogSkip {
    InvalidName {
        server: String,
        tool: String,
    },
    Duplicate {
        server: String,
        tool: String,
        kept: String,
    },
}

/// Deduplicate across servers (already sorted by name: first server wins) and drop names the
/// LLM wire rejects. Pure: callers decide whether to log the skips.
fn build_catalog(servers: &[(&str, Vec<Tool>)]) -> (Vec<CatalogEntry>, Vec<CatalogSkip>) {
    let mut entries = Vec::new();
    let mut skips = Vec::new();
    let mut owner: HashMap<String, usize> = HashMap::new();
    for (server_index, (server, tools)) in servers.iter().enumerate() {
        for tool in tools {
            let name = tool.name.as_ref();
            if !tool_name_is_llm_safe(name) {
                skips.push(CatalogSkip::InvalidName {
                    server: server.to_string(),
                    tool: name.to_string(),
                });
                continue;
            }
            if let Some(kept) = owner.get(name) {
                skips.push(CatalogSkip::Duplicate {
                    server: server.to_string(),
                    tool: name.to_string(),
                    kept: servers[*kept].0.to_string(),
                });
                continue;
            }
            owner.insert(name.to_string(), server_index);
            entries.push(CatalogEntry {
                server_index,
                tool: tool.clone(),
            });
        }
    }
    (entries, skips)
}

fn log_catalog_skips(skips: &[CatalogSkip]) {
    for skip in skips {
        match skip {
            CatalogSkip::InvalidName { server, tool } => tracing::warn!(
                server = %server,
                tool = %tool,
                "MCP tool name not allowed on the LLM wire (^[a-zA-Z0-9_-]{{1,64}}$); skipped"
            ),
            CatalogSkip::Duplicate { server, tool, kept } => tracing::warn!(
                server = %server,
                tool = %tool,
                kept_server = %kept,
                "duplicate MCP tool name; keeping the first server by name"
            ),
        }
    }
}

pub struct McpTransportClient {
    /// `Some` until shutdown or drop; shut down in the background so dropping never blocks or panics.
    runtime: std::sync::Mutex<Option<tokio::runtime::Runtime>>,
    /// Sorted by server name (deterministic routing for duplicate tool names).
    servers: Vec<ConnectedServer>,
    /// Server names configured in `mcp.json` that failed or timed out during initial connect.
    failed_servers: Vec<String>,
    settings: McpClientSettings,
    /// Monotonic id source for per-turn stdio restart budgeting (`begin_stdio_wake`).
    stdio_wake_token_seq: Arc<AtomicU64>,
}

impl McpTransportClient {
    /// Connect every server (concurrently, each within `connect_timeout`); failures are logged
    /// and skipped so one broken server never hides the others.
    pub fn connect_catalog(
        servers: Vec<ResolvedMcpServer>,
        settings: McpClientSettings,
    ) -> Result<Self, McpTransportError> {
        let client = Self::build(settings, move || connect_all(servers, settings))?;
        let (_, skips) = client.catalog();
        log_catalog_skips(&skips);
        Ok(client)
    }

    fn build<F, Fut>(settings: McpClientSettings, connect: F) -> Result<Self, McpTransportError>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = (Vec<ConnectedServer>, Vec<String>)> + Send + 'static,
    {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(MCP_RUNTIME_WORKER_THREADS)
            .thread_name("krewos-mcp")
            .enable_all()
            .build()
            .map_err(|e| McpTransportError::ConnectFailed(e.to_string()))?;
        let handle = runtime.handle().clone();
        // A plain thread may block_on even when the caller is itself inside a Tokio runtime.
        let joined = std::thread::Builder::new()
            .name("krewos-mcp-connect".into())
            .spawn(move || handle.block_on(connect()))
            .map_err(|e| McpTransportError::ConnectFailed(e.to_string()))
            .and_then(|thread| {
                thread.join().map_err(|_| {
                    McpTransportError::ConnectFailed("mcp connect thread panicked".into())
                })
            });
        match joined {
            Ok((mut servers, mut failed_servers)) => {
                servers.sort_by(|a, b| a.name.cmp(&b.name));
                failed_servers.sort();
                Ok(Self {
                    runtime: std::sync::Mutex::new(Some(runtime)),
                    servers,
                    failed_servers,
                    settings,
                    stdio_wake_token_seq: Arc::new(AtomicU64::new(0)),
                })
            }
            Err(err) => {
                runtime.shutdown_background();
                Err(err)
            }
        }
    }

    pub fn capability_snapshot(&self) -> McpCapabilitySnapshot {
        let mut connected_servers = 0usize;
        let mut degraded_servers = 0usize;
        let mut abandoned_servers = 0usize;
        let failed_servers = self.failed_servers.len();
        let mut servers = Vec::with_capacity(self.servers.len() + failed_servers);

        for server in &self.servers {
            let status = match server.stdio.as_ref() {
                Some(stdio) => {
                    if stdio.abandoned_flag.load(Ordering::SeqCst) {
                        abandoned_servers += 1;
                        McpServerHealthStatus::Abandoned
                    } else if stdio.transport_dead_flag.load(Ordering::SeqCst)
                        || server
                            .service
                            .try_read()
                            .is_ok_and(|svc| svc.peer().is_transport_closed())
                    {
                        degraded_servers += 1;
                        McpServerHealthStatus::Degraded
                    } else {
                        connected_servers += 1;
                        McpServerHealthStatus::Connected
                    }
                }
                None => match server.remote.as_ref() {
                    Some(remote)
                        if remote.transport_dead_flag.load(Ordering::SeqCst)
                            || server
                                .service
                                .try_read()
                                .is_ok_and(|svc| svc.peer().is_transport_closed()) =>
                    {
                        degraded_servers += 1;
                        McpServerHealthStatus::Degraded
                    }
                    _ => {
                        connected_servers += 1;
                        McpServerHealthStatus::Connected
                    }
                },
            };
            let approved_tools = read_tools(&server.tools)
                .into_iter()
                .filter(|tool| {
                    server.approved.contains(tool.name.as_ref())
                        && !is_runtime_internal_mcp_tool(tool.name.as_ref())
                        && tool_name_is_llm_safe(tool.name.as_ref())
                })
                .count();
            servers.push(McpServerSnapshot {
                name: server.name.clone(),
                status,
                approved_tools,
            });
        }
        for failed_name in &self.failed_servers {
            servers.push(McpServerSnapshot {
                name: failed_name.clone(),
                status: McpServerHealthStatus::ConnectFailed,
                approved_tools: 0,
            });
        }
        servers.sort_by(|a, b| a.name.cmp(&b.name));
        let approved_tools = self.catalog().0.len();

        McpCapabilitySnapshot {
            configured_servers: servers.len(),
            connected_servers,
            degraded_servers,
            abandoned_servers,
            failed_servers,
            approved_tools,
            servers,
        }
    }

    /// Bounded synchronous shutdown of all stdio process groups and the dedicated MCP runtime.
    pub fn shutdown_blocking(&self) {
        let groups: Vec<u32> = self
            .servers
            .iter()
            .filter_map(|server| {
                server
                    .process_group
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take()
            })
            .collect();
        terminate_process_groups_blocking(&groups);
        let runtime = self
            .runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(runtime) = runtime {
            runtime.shutdown_background();
        }
    }

    pub async fn shutdown(&self) {
        let groups: Vec<u32> = self
            .servers
            .iter()
            .filter_map(|server| {
                server
                    .process_group
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take()
            })
            .collect();
        let _ =
            tokio::task::spawn_blocking(move || terminate_process_groups_blocking(&groups)).await;
        let runtime = self
            .runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(runtime) = runtime {
            runtime.shutdown_background();
        }
    }

    fn catalog(&self) -> (Vec<CatalogEntry>, Vec<CatalogSkip>) {
        let snapshot: Vec<(&str, Vec<Tool>)> = self
            .servers
            .iter()
            .map(|server| {
                let approved = read_tools(&server.tools)
                    .into_iter()
                    .filter(|tool| {
                        server.approved.contains(tool.name.as_ref())
                            && !is_runtime_internal_mcp_tool(tool.name.as_ref())
                    })
                    .collect();
                (server.name.as_str(), approved)
            })
            .collect();
        build_catalog(&snapshot)
    }

    fn route(&self, tool_name: &str) -> Option<&ConnectedServer> {
        let (entries, _) = self.catalog();
        entries
            .into_iter()
            .find(|entry| entry.tool.name == tool_name)
            .map(|entry| &self.servers[entry.server_index])
    }

    pub fn is_empty(&self) -> bool {
        self.catalog().0.is_empty()
    }

    pub fn has_tool(&self, tool_name: &str) -> bool {
        self.route(tool_name).is_some()
    }

    /// Allocates a new per-turn stdio restart budget token (at most one restart per token per server).
    pub fn begin_stdio_wake(&self) -> StdioWakeToken {
        let id = self.stdio_wake_token_seq.fetch_add(1, Ordering::Relaxed) + 1;
        StdioWakeToken(id)
    }

    /// Per-call `tools/call` budget configured for this client.
    pub fn call_timeout(&self) -> Duration {
        self.settings.call_timeout.get()
    }

    /// Cached catalog (no RPC): refreshed by servers' `notifications/tools/list_changed`.
    pub fn list_tools(&self) -> Vec<McpToolDescriptor> {
        let (entries, _) = self.catalog();
        entries
            .into_iter()
            .map(|entry| {
                let hints = mcp_tool_hints_from_rmcp(&entry.tool);
                McpToolDescriptor {
                    name: entry.tool.name.to_string(),
                    description: entry.tool.description.map(|d| d.to_string()),
                    server_name: self.servers[entry.server_index].name.clone(),
                    input_schema: Value::Object((*entry.tool.input_schema).clone()),
                    hints,
                }
            })
            .collect()
    }

    /// Cached agent-scoped browser tools advertised by the `browser` MCP server (excluding
    /// runtime-internal `browser_tabs` and non-browser MCP servers).
    pub fn list_browser_tools(&self) -> Vec<McpToolDescriptor> {
        self.list_tools()
            .into_iter()
            .filter(|tool| {
                crate::browser_tabs::is_agent_scoped_browser_tool(&tool.name)
                    && self.servers.iter().any(|s| {
                        s.name == tool.server_name
                            && (s.name == "browser"
                                || server_advertises_tool(s, BROWSER_TABS_TOOL_NAME))
                    })
            })
            .collect()
    }

    /// Look up one cached MCP tool descriptor (including server name and `ToolAnnotations`) by offered tool name.
    pub fn tool_descriptor(&self, tool_name: &str) -> Option<McpToolDescriptor> {
        let (entries, _) = self.catalog();
        entries
            .into_iter()
            .find(|entry| entry.tool.name == tool_name)
            .map(|entry| {
                let hints = mcp_tool_hints_from_rmcp(&entry.tool);
                McpToolDescriptor {
                    name: entry.tool.name.to_string(),
                    description: entry.tool.description.map(|d| d.to_string()),
                    server_name: self.servers[entry.server_index].name.clone(),
                    input_schema: Value::Object((*entry.tool.input_schema).clone()),
                    hints,
                }
            })
    }

    /// Last known URL of `agent_id`'s isolated browser tab across any connected Playwright MCP server.
    pub fn last_known_browser_url(&self, agent_id: &str) -> Option<String> {
        for server in &self.servers {
            if let Some(url) = server.with_browser_tabs(|tabs| {
                tabs.agent_slot(agent_id)
                    .map(|slot| slot.last_known_url.clone())
            }) && !url.trim().is_empty()
                && url != "about:blank"
            {
                return Some(url);
            }
        }
        None
    }

    pub fn openai_tools_wire(&self) -> Option<Value> {
        let tools = self.list_tools();
        if tools.is_empty() {
            return None;
        }
        Some(Value::Array(
            tools
                .into_iter()
                .map(|tool| {
                    json!({
                        "type": "function",
                        "function": {
                            "name": tool.name,
                            "description": tool.description.unwrap_or_else(|| format!("MCP tool ({})", tool.server_name)),
                            "parameters": crate::mcp_tool_adapter::model_input_schema(&tool.name, &tool.input_schema),
                        }
                    })
                })
                .collect(),
        ))
    }

    pub async fn invoke_tool(
        &self,
        request: &ToolCallRequest,
        call_timeout_max: Option<Duration>,
        stdio_wake: Option<StdioWakeToken>,
    ) -> Result<McpInvokeOutcome, McpTransportError> {
        self.invoke_tool_for_agent(None, request, call_timeout_max, stdio_wake)
            .await
    }

    pub async fn invoke_tool_for_agent(
        &self,
        acting_agent_id: Option<&str>,
        request: &ToolCallRequest,
        call_timeout_max: Option<Duration>,
        stdio_wake: Option<StdioWakeToken>,
    ) -> Result<McpInvokeOutcome, McpTransportError> {
        let normalized = crate::mcp_tool_adapter::wire_request(request);
        let request = normalized.as_ref();
        let server = self
            .route(&request.tool_name)
            .ok_or_else(|| McpTransportError::ToolNotFound(request.tool_name.clone()))?;

        let call_outcome =
            if let Some(agent_id) = acting_agent_id.map(str::trim).filter(|id| !id.is_empty()) {
                if is_agent_scoped_browser_tool(&request.tool_name)
                    && server_advertises_tool(server, BROWSER_TABS_TOOL_NAME)
                {
                    self.call_browser_tool_for_agent(
                        server,
                        agent_id,
                        request,
                        call_timeout_max,
                        stdio_wake,
                    )
                    .await
                } else {
                    self.call_on_server(server, request, call_timeout_max, stdio_wake)
                        .await
                }
            } else {
                self.call_on_server(server, request, call_timeout_max, stdio_wake)
                    .await
            };

        let (ok, result) = match call_outcome {
            Ok(value) => {
                let text = mcp_result_to_llm_text(&value);
                let ok = !mcp_call_result_is_error(&value);
                (ok, mcp_gateway_tool_result(&value, &text))
            }
            Err((failure, message)) => {
                if failure != CallFailure::ServerUnavailable
                    && failure != CallFailure::ServerAbandoned
                {
                    tracing::warn!(
                        server = %server.name,
                        tool = %request.tool_name,
                        call_id = %request.call_id,
                        detail = failure.detail(),
                        error = %message,
                        "MCP tools/call failed"
                    );
                }
                let result = if failure == CallFailure::ServerAbandoned {
                    json!({
                        "error": "mcp_server_abandoned",
                        "detail": message,
                    })
                } else {
                    let mut result = json!({
                        "error": "mcp_transport_failed",
                        "detail": failure.detail(),
                    });
                    if failure == CallFailure::RpcError {
                        result["message"] = Value::String(message);
                    }
                    result
                };
                (false, result)
            }
        };

        let end = RuntimeEvent::ToolEnd(ToolEnd {
            call_id: request.call_id.clone(),
            ok,
            result,
            ..Default::default()
        });

        Ok(McpInvokeOutcome {
            bus_events: vec![end],
        })
    }

    /// Invoke an agent-scoped `browser_*` tool for `agent_id` and return the raw MCP
    /// `CallToolResult` JSON (preserving both text and image content blocks).
    ///
    /// Always strips any caller-supplied `_meta` before injecting server-trusted `_meta` with
    /// `focus = false`.
    pub async fn invoke_browser_tool_raw_for_agent(
        &self,
        agent_id: &str,
        request: &ToolCallRequest,
        call_timeout_max: Option<Duration>,
    ) -> Result<Value, String> {
        let agent_id = agent_id.trim();
        if agent_id.is_empty() {
            return Err("acting agent_id is required".to_string());
        }
        if !is_agent_scoped_browser_tool(&request.tool_name) {
            return Err(format!(
                "tool `{}` is not an agent-scoped browser tool",
                request.tool_name
            ));
        }
        let server = self
            .route(&request.tool_name)
            .ok_or_else(|| format!("browser tool `{}` is not available", request.tool_name))?;
        if server.name != "browser" && !server_advertises_tool(server, BROWSER_TABS_TOOL_NAME) {
            return Err(format!(
                "tool `{}` is not hosted on the browser MCP server",
                request.tool_name
            ));
        }

        let mut clean_request = request.clone();
        crate::browser_tabs::sanitize_client_browser_arguments(&mut clean_request.arguments);

        let outcome = if server_advertises_tool(server, BROWSER_TABS_TOOL_NAME) {
            self.call_browser_tool_for_agent(
                server,
                agent_id,
                &clean_request,
                call_timeout_max,
                None,
            )
            .await
        } else {
            crate::browser_tabs::inject_agent_workspace_meta(
                &mut clean_request.arguments,
                agent_id,
            );
            let mut val = self
                .call_on_server(server, &clean_request, call_timeout_max, None)
                .await;
            if let Ok(ref mut v) = val {
                crate::browser_tabs::strip_open_tabs_section_from_mcp_value(v);
            }
            val
        };

        outcome.map_err(|(failure, message)| format!("{}: {message}", failure.detail()))
    }

    async fn call_internal_tool(
        &self,
        server: &ConnectedServer,
        tool_name: &str,
        arguments: Value,
        call_timeout_max: Option<Duration>,
        stdio_wake: Option<StdioWakeToken>,
    ) -> Result<Value, (CallFailure, String)> {
        let req = ToolCallRequest {
            call_id: format!("internal-{tool_name}"),
            tool_name: tool_name.to_string(),
            arguments,
        };
        self.call_on_server(server, &req, call_timeout_max, stdio_wake)
            .await
    }

    async fn call_browser_tool_for_agent(
        &self,
        server: &ConnectedServer,
        agent_id: &str,
        request: &ToolCallRequest,
        call_timeout_max: Option<Duration>,
        stdio_wake: Option<StdioWakeToken>,
    ) -> Result<Value, (CallFailure, String)> {
        let agent_lock = server.browser_agent_lock(agent_id);
        let _agent_guard = agent_lock.lock().await;
        let list_val = match self
            .call_internal_tool(
                server,
                BROWSER_TABS_TOOL_NAME,
                scoped_internal_browser_args(json!({ "action": "list" }), agent_id, false, None),
                call_timeout_max,
                stdio_wake,
            )
            .await
        {
            Ok(val) => val,
            Err(first_err) => {
                if let Some(remote) = server.remote.as_ref() {
                    remote.transport_dead_flag.store(true, Ordering::SeqCst);
                    self.call_internal_tool(
                        server,
                        BROWSER_TABS_TOOL_NAME,
                        scoped_internal_browser_args(
                            json!({ "action": "list" }),
                            agent_id,
                            false,
                            None,
                        ),
                        call_timeout_max,
                        stdio_wake,
                    )
                    .await?
                } else {
                    return Err(first_err);
                }
            }
        };
        let mut live_tabs = parse_browser_tabs(&mcp_result_to_llm_text(&list_val));

        let orphan_cleanup = server
            .with_browser_tabs(|s| s.plan_initial_orphan_cleanup_for_agent(agent_id, &live_tabs));
        if let Some(orphan_count) = orphan_cleanup {
            let _ = self
                .call_internal_tool(
                    server,
                    BROWSER_TABS_TOOL_NAME,
                    scoped_internal_browser_args(json!({ "action": "new" }), agent_id, false, None),
                    call_timeout_max,
                    stdio_wake,
                )
                .await?;
            for idx in (0..orphan_count).rev() {
                let _ = self
                    .call_internal_tool(
                        server,
                        BROWSER_TABS_TOOL_NAME,
                        scoped_internal_browser_args(
                            json!({ "action": "close", "index": idx }),
                            agent_id,
                            false,
                            None,
                        ),
                        call_timeout_max,
                        stdio_wake,
                    )
                    .await;
            }
            let refreshed_val = self
                .call_internal_tool(
                    server,
                    BROWSER_TABS_TOOL_NAME,
                    scoped_internal_browser_args(
                        json!({ "action": "list" }),
                        agent_id,
                        false,
                        None,
                    ),
                    call_timeout_max,
                    stdio_wake,
                )
                .await?;
            live_tabs = parse_browser_tabs(&mcp_result_to_llm_text(&refreshed_val));
        }

        let ensure_plan =
            server.with_browser_tabs(|s| s.plan_ensure_agent_tab(agent_id, &live_tabs));
        let (agent_index, pre_count) = match ensure_plan {
            EnsureTabPlan::AlreadyCurrent { index } => (index, live_tabs.len().max(1)),
            EnsureTabPlan::SelectExisting { index } => {
                let sel_val = self
                    .call_internal_tool(
                        server,
                        BROWSER_TABS_TOOL_NAME,
                        scoped_internal_browser_args(
                            json!({ "action": "select", "index": index }),
                            agent_id,
                            false,
                            None,
                        ),
                        call_timeout_max,
                        stdio_wake,
                    )
                    .await?;
                let updated = parse_browser_tabs(&mcp_result_to_llm_text(&sel_val));
                let count = if updated.is_empty() {
                    live_tabs.len().max(1)
                } else {
                    live_tabs = updated;
                    live_tabs.len()
                };
                (index, count)
            }
            EnsureTabPlan::CreateNew => {
                let new_val = self
                    .call_internal_tool(
                        server,
                        BROWSER_TABS_TOOL_NAME,
                        scoped_internal_browser_args(
                            json!({ "action": "new" }),
                            agent_id,
                            false,
                            None,
                        ),
                        call_timeout_max,
                        stdio_wake,
                    )
                    .await?;
                let after_new = parse_browser_tabs(&mcp_result_to_llm_text(&new_val));
                let index = server.with_browser_tabs(|s| {
                    s.record_created_tab(agent_id, &after_new, live_tabs.len())
                });
                let count = if after_new.is_empty() {
                    index + 1
                } else {
                    after_new.len()
                };
                (index, count)
            }
        };

        let mut scoped_request = request.clone();
        crate::browser_tabs::inject_agent_workspace_meta(&mut scoped_request.arguments, agent_id);
        let mut value = self
            .call_on_server(server, &scoped_request, call_timeout_max, stdio_wake)
            .await?;

        if !mcp_call_result_is_error(&value)
            && let Ok(post_list_val) = self
                .call_internal_tool(
                    server,
                    BROWSER_TABS_TOOL_NAME,
                    scoped_internal_browser_args(
                        json!({ "action": "list" }),
                        agent_id,
                        false,
                        None,
                    ),
                    call_timeout_max,
                    stdio_wake,
                )
                .await
        {
            let post_tabs = parse_browser_tabs(&mcp_result_to_llm_text(&post_list_val));
            if !post_tabs.is_empty() {
                let post_plan = server.with_browser_tabs(|s| {
                    s.plan_post_tool(agent_id, pre_count, agent_index, &post_tabs)
                });
                if let PostToolPlan::AdoptPopup {
                    extra_popup_indices_desc,
                    old_agent_index,
                    new_agent_index,
                    ..
                } = post_plan
                {
                    for extra_idx in extra_popup_indices_desc {
                        let _ = self
                            .call_internal_tool(
                                server,
                                BROWSER_TABS_TOOL_NAME,
                                scoped_internal_browser_args(
                                    json!({ "action": "close", "index": extra_idx }),
                                    agent_id,
                                    false,
                                    None,
                                ),
                                call_timeout_max,
                                stdio_wake,
                            )
                            .await;
                    }
                    let _ = self
                        .call_internal_tool(
                            server,
                            BROWSER_TABS_TOOL_NAME,
                            scoped_internal_browser_args(
                                json!({ "action": "close", "index": old_agent_index }),
                                agent_id,
                                false,
                                None,
                            ),
                            call_timeout_max,
                            stdio_wake,
                        )
                        .await;
                    let _ = self
                        .call_internal_tool(
                            server,
                            BROWSER_TABS_TOOL_NAME,
                            scoped_internal_browser_args(
                                json!({ "action": "select", "index": new_agent_index }),
                                agent_id,
                                false,
                                None,
                            ),
                            call_timeout_max,
                            stdio_wake,
                        )
                        .await;
                    if request.tool_name != "browser_take_screenshot"
                        && server_advertises_tool(server, BROWSER_SNAPSHOT_TOOL_NAME)
                        && let Ok(snap_val) = self
                            .call_internal_tool(
                                server,
                                BROWSER_SNAPSHOT_TOOL_NAME,
                                scoped_internal_browser_args(json!({}), agent_id, false, None),
                                call_timeout_max,
                                stdio_wake,
                            )
                            .await
                    {
                        value = snap_val;
                    }
                }
            }
        }

        strip_open_tabs_section_from_mcp_value(&mut value);
        Ok(value)
    }

    /// Focus `agent_id`'s dedicated browser window and tab (or claim/create one on the fly) for
    /// the UI Browser Observatory console (`/ui/browser`), returning the active [`BrowserTabEntry`].
    ///
    /// Uses short bounded timeouts so an in-flight `browser_*` tool call never blocks the UI.
    pub async fn focus_agent_browser_tab(
        &self,
        agent_id: &str,
    ) -> Result<Option<crate::browser_tabs::BrowserTabEntry>, String> {
        let agent_id = agent_id.trim();
        let Some(server) = self
            .servers
            .iter()
            .find(|s| server_advertises_tool(s, BROWSER_TABS_TOOL_NAME))
        else {
            return Err("Browser MCP sidecar is not configured or not connected.".to_string());
        };

        let ui_timeout = Some(Duration::from_secs(3));
        let agent_lock = server.browser_agent_lock(agent_id);
        let Ok(_agent_guard) =
            tokio::time::timeout(Duration::from_millis(2500), agent_lock.lock()).await
        else {
            let _ = self
                .call_internal_tool(
                    server,
                    BROWSER_TABS_TOOL_NAME,
                    scoped_internal_browser_args(json!({ "action": "list" }), agent_id, true, None),
                    ui_timeout,
                    None,
                )
                .await;
            return Ok(None);
        };

        let list_val = match self
            .call_internal_tool(
                server,
                BROWSER_TABS_TOOL_NAME,
                scoped_internal_browser_args(json!({ "action": "list" }), agent_id, true, None),
                ui_timeout,
                None,
            )
            .await
        {
            Ok(v) => v,
            Err(first_err) => {
                if let Some(remote) = server.remote.as_ref() {
                    remote.transport_dead_flag.store(true, Ordering::SeqCst);
                    server.with_browser_tabs(|s| s.reset());
                    self.call_internal_tool(
                        server,
                        BROWSER_TABS_TOOL_NAME,
                        scoped_internal_browser_args(
                            json!({ "action": "list" }),
                            agent_id,
                            true,
                            None,
                        ),
                        ui_timeout,
                        None,
                    )
                    .await
                    .map_err(|_| "Browser sidecar is unreachable.".to_string())?
                } else {
                    let _ = first_err;
                    return Err("Browser sidecar is unreachable.".to_string());
                }
            }
        };

        let mut live_tabs = parse_browser_tabs(&mcp_result_to_llm_text(&list_val));

        if agent_id.is_empty() {
            server.with_browser_tabs(|s| s.reconcile_agent("", &live_tabs));
            return Ok(live_tabs
                .iter()
                .find(|t| t.current)
                .or_else(|| live_tabs.first())
                .cloned());
        }

        let orphan_cleanup = server
            .with_browser_tabs(|s| s.plan_initial_orphan_cleanup_for_agent(agent_id, &live_tabs));
        if let Some(orphan_count) = orphan_cleanup {
            let _ = self
                .call_internal_tool(
                    server,
                    BROWSER_TABS_TOOL_NAME,
                    scoped_internal_browser_args(json!({ "action": "new" }), agent_id, true, None),
                    ui_timeout,
                    None,
                )
                .await;
            for idx in (0..orphan_count).rev() {
                let _ = self
                    .call_internal_tool(
                        server,
                        BROWSER_TABS_TOOL_NAME,
                        scoped_internal_browser_args(
                            json!({ "action": "close", "index": idx }),
                            agent_id,
                            true,
                            None,
                        ),
                        ui_timeout,
                        None,
                    )
                    .await;
            }
            if let Ok(refreshed_val) = self
                .call_internal_tool(
                    server,
                    BROWSER_TABS_TOOL_NAME,
                    scoped_internal_browser_args(json!({ "action": "list" }), agent_id, true, None),
                    ui_timeout,
                    None,
                )
                .await
            {
                live_tabs = parse_browser_tabs(&mcp_result_to_llm_text(&refreshed_val));
            }
        }

        let ensure_plan =
            server.with_browser_tabs(|s| s.plan_ensure_agent_tab(agent_id, &live_tabs));
        let agent_index = match ensure_plan {
            EnsureTabPlan::AlreadyCurrent { index } | EnsureTabPlan::SelectExisting { index } => {
                if let Ok(sel_val) = self
                    .call_internal_tool(
                        server,
                        BROWSER_TABS_TOOL_NAME,
                        scoped_internal_browser_args(
                            json!({ "action": "select", "index": index }),
                            agent_id,
                            true,
                            None,
                        ),
                        ui_timeout,
                        None,
                    )
                    .await
                {
                    let updated = parse_browser_tabs(&mcp_result_to_llm_text(&sel_val));
                    if !updated.is_empty() {
                        live_tabs = updated;
                    }
                }
                index
            }
            EnsureTabPlan::CreateNew => {
                let new_val = self
                    .call_internal_tool(
                        server,
                        BROWSER_TABS_TOOL_NAME,
                        scoped_internal_browser_args(
                            json!({ "action": "new" }),
                            agent_id,
                            true,
                            None,
                        ),
                        ui_timeout,
                        None,
                    )
                    .await
                    .map_err(|_| "Could not open a dedicated browser tab.".to_string())?;
                let after_new = parse_browser_tabs(&mcp_result_to_llm_text(&new_val));
                let index = server.with_browser_tabs(|s| {
                    s.record_created_tab(agent_id, &after_new, live_tabs.len())
                });
                if !after_new.is_empty() {
                    live_tabs = after_new;
                }
                if let Ok(sel_val) = self
                    .call_internal_tool(
                        server,
                        BROWSER_TABS_TOOL_NAME,
                        scoped_internal_browser_args(
                            json!({ "action": "select", "index": index }),
                            agent_id,
                            true,
                            None,
                        ),
                        ui_timeout,
                        None,
                    )
                    .await
                {
                    let updated = parse_browser_tabs(&mcp_result_to_llm_text(&sel_val));
                    if !updated.is_empty() {
                        live_tabs = updated;
                    }
                }
                index
            }
        };

        Ok(live_tabs
            .get(agent_index)
            .cloned()
            .or_else(|| live_tabs.iter().find(|t| t.current).cloned()))
    }

    /// Navigate `agent_id`'s isolated browser window directly to `url` (raising & focusing its
    /// X11 window) on behalf of an explicit human click in the UI.
    ///
    /// Callers MUST validate `url` against [`crate::permissions::engine::is_forbidden_browser_url`]
    /// before invoking this method.
    pub async fn navigate_agent_browser(
        &self,
        agent_id: &str,
        url: &str,
    ) -> Result<Option<crate::browser_tabs::BrowserTabEntry>, String> {
        let agent_id = agent_id.trim();
        let url = url.trim();
        if agent_id.is_empty() {
            return Err("Agent ID is required.".to_string());
        }
        if url.is_empty() {
            return Err("Target URL is required.".to_string());
        }
        let Some(server) = self
            .servers
            .iter()
            .find(|s| server_advertises_tool(s, "browser_navigate"))
        else {
            return Err("Browser MCP sidecar is not configured or not connected.".to_string());
        };

        let nav_timeout = Some(Duration::from_secs(15));
        let ui_timeout = Some(Duration::from_secs(4));
        let agent_lock = server.browser_agent_lock(agent_id);
        let _agent_guard = tokio::time::timeout(Duration::from_secs(5), agent_lock.lock())
            .await
            .map_err(|_| "Agent browser is currently busy; try again in a moment.".to_string())?;

        let nav_args = scoped_internal_browser_args(json!({ "url": url }), agent_id, true, None);
        let nav_res = match self
            .call_internal_tool(server, "browser_navigate", nav_args, nav_timeout, None)
            .await
        {
            Ok(v) => v,
            Err(first_err) => {
                if let Some(remote) = server.remote.as_ref() {
                    remote.transport_dead_flag.store(true, Ordering::SeqCst);
                    server.with_browser_tabs(|s| s.reset());
                    self.call_internal_tool(
                        server,
                        "browser_navigate",
                        scoped_internal_browser_args(json!({ "url": url }), agent_id, true, None),
                        nav_timeout,
                        None,
                    )
                    .await
                    .map_err(|(_, detail)| format!("Could not navigate browser: {detail}"))?
                } else {
                    return Err(format!("Could not navigate browser: {}", first_err.1));
                }
            }
        };
        if nav_res
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            let detail = mcp_result_to_llm_text(&nav_res);
            let brief = detail
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or("Navigation failed in browser.");
            return Err(brief.to_string());
        }

        if server_advertises_tool(server, BROWSER_TABS_TOOL_NAME)
            && let Ok(list_val) = self
                .call_internal_tool(
                    server,
                    BROWSER_TABS_TOOL_NAME,
                    scoped_internal_browser_args(json!({ "action": "list" }), agent_id, true, None),
                    ui_timeout,
                    None,
                )
                .await
        {
            let live_tabs = parse_browser_tabs(&mcp_result_to_llm_text(&list_val));
            server.with_browser_tabs(|s| s.record_active_tab_for_agent(agent_id, &live_tabs));
            return Ok(live_tabs
                .iter()
                .find(|t| t.current)
                .or_else(|| live_tabs.first())
                .cloned());
        }

        Ok(None)
    }

    /// Wipe `agent_id`'s isolated browser profile (cookies, sessions, saved passwords, and tabs)
    /// and restart a clean `about:blank` browser window focused for `agent_id`.
    pub async fn reset_agent_browser_profile(
        &self,
        agent_id: &str,
    ) -> Result<Option<crate::browser_tabs::BrowserTabEntry>, String> {
        let agent_id = agent_id.trim();
        if agent_id.is_empty() {
            return Err("Agent ID is required.".to_string());
        }
        let Some(server) = self
            .servers
            .iter()
            .find(|s| server_advertises_tool(s, BROWSER_TABS_TOOL_NAME))
        else {
            return Err("Browser MCP sidecar is not configured or not connected.".to_string());
        };

        let reset_timeout = Some(Duration::from_secs(10));
        let agent_lock = server.browser_agent_lock(agent_id);
        let _agent_guard = tokio::time::timeout(Duration::from_secs(5), agent_lock.lock())
            .await
            .map_err(|_| "Agent browser is currently busy; try again in a moment.".to_string())?;

        server.with_browser_tabs(|s| s.reset_agent(agent_id));
        let reset_args = scoped_internal_browser_args(
            json!({ "action": "list" }),
            agent_id,
            true,
            Some(BrowserProfileOp::Reset),
        );
        let list_val = match self
            .call_internal_tool(
                server,
                BROWSER_TABS_TOOL_NAME,
                reset_args,
                reset_timeout,
                None,
            )
            .await
        {
            Ok(v) => v,
            Err(first_err) => {
                if let Some(remote) = server.remote.as_ref() {
                    remote.transport_dead_flag.store(true, Ordering::SeqCst);
                    server.with_browser_tabs(|s| s.reset());
                    self.call_internal_tool(
                        server,
                        BROWSER_TABS_TOOL_NAME,
                        scoped_internal_browser_args(
                            json!({ "action": "list" }),
                            agent_id,
                            true,
                            Some(BrowserProfileOp::Reset),
                        ),
                        reset_timeout,
                        None,
                    )
                    .await
                    .map_err(|_| "Browser sidecar is unreachable.".to_string())?
                } else {
                    let _ = first_err;
                    return Err("Browser sidecar is unreachable.".to_string());
                }
            }
        };

        let mut live_tabs = parse_browser_tabs(&mcp_result_to_llm_text(&list_val));
        let orphan_cleanup = server
            .with_browser_tabs(|s| s.plan_initial_orphan_cleanup_for_agent(agent_id, &live_tabs));
        if let Some(orphan_count) = orphan_cleanup {
            let _ = self
                .call_internal_tool(
                    server,
                    BROWSER_TABS_TOOL_NAME,
                    scoped_internal_browser_args(json!({ "action": "new" }), agent_id, true, None),
                    reset_timeout,
                    None,
                )
                .await;
            for idx in (0..orphan_count).rev() {
                let _ = self
                    .call_internal_tool(
                        server,
                        BROWSER_TABS_TOOL_NAME,
                        scoped_internal_browser_args(
                            json!({ "action": "close", "index": idx }),
                            agent_id,
                            true,
                            None,
                        ),
                        reset_timeout,
                        None,
                    )
                    .await;
            }
            if let Ok(refreshed_val) = self
                .call_internal_tool(
                    server,
                    BROWSER_TABS_TOOL_NAME,
                    scoped_internal_browser_args(json!({ "action": "list" }), agent_id, true, None),
                    reset_timeout,
                    None,
                )
                .await
            {
                live_tabs = parse_browser_tabs(&mcp_result_to_llm_text(&refreshed_val));
            }
        }

        let ensure_plan =
            server.with_browser_tabs(|s| s.plan_ensure_agent_tab(agent_id, &live_tabs));
        let agent_index = match ensure_plan {
            EnsureTabPlan::AlreadyCurrent { index } | EnsureTabPlan::SelectExisting { index } => {
                index
            }
            EnsureTabPlan::CreateNew => {
                let new_val = self
                    .call_internal_tool(
                        server,
                        BROWSER_TABS_TOOL_NAME,
                        scoped_internal_browser_args(
                            json!({ "action": "new" }),
                            agent_id,
                            true,
                            None,
                        ),
                        reset_timeout,
                        None,
                    )
                    .await
                    .map_err(|_| "Could not open a dedicated browser tab.".to_string())?;
                let after_new = parse_browser_tabs(&mcp_result_to_llm_text(&new_val));
                let index = server.with_browser_tabs(|s| {
                    s.record_created_tab(agent_id, &after_new, live_tabs.len())
                });
                if !after_new.is_empty() {
                    live_tabs = after_new;
                }
                index
            }
        };

        Ok(live_tabs
            .get(agent_index)
            .cloned()
            .or_else(|| live_tabs.iter().find(|t| t.current).cloned()))
    }

    /// Close `agent_id`'s dedicated browser window/tab and purge its isolated profile when the
    /// agent is deleted.
    pub async fn close_agent_browser_tab(&self, agent_id: &str) {
        let agent_id = agent_id.trim();
        if agent_id.is_empty() {
            return;
        }
        for server in &self.servers {
            if !server_advertises_tool(server, BROWSER_TABS_TOOL_NAME) {
                continue;
            }
            let agent_lock = server.browser_agent_lock(agent_id);
            let _agent_guard = agent_lock.lock().await;
            let had_tab = server.with_browser_tabs(|s| s.has_agent_tab(agent_id));
            let Ok(list_val) = self
                .call_internal_tool(
                    server,
                    BROWSER_TABS_TOOL_NAME,
                    scoped_internal_browser_args(
                        json!({ "action": "list" }),
                        agent_id,
                        false,
                        Some(BrowserProfileOp::Purge),
                    ),
                    None,
                    None,
                )
                .await
            else {
                if let Some(remote) = server.remote.as_ref() {
                    remote.transport_dead_flag.store(true, Ordering::SeqCst);
                    server.with_browser_tabs(|s| s.reset());
                }
                continue;
            };
            if !had_tab {
                server.with_browser_tabs(|s| s.reset_agent(agent_id));
                continue;
            }
            let live_tabs = parse_browser_tabs(&mcp_result_to_llm_text(&list_val));
            let close_plan =
                server.with_browser_tabs(|s| s.plan_close_agent_tab(agent_id, &live_tabs));
            match close_plan {
                CloseAgentTabPlan::NoTab => {}
                CloseAgentTabPlan::CloseIndex { index } => {
                    let _ = self
                        .call_internal_tool(
                            server,
                            BROWSER_TABS_TOOL_NAME,
                            scoped_internal_browser_args(
                                json!({ "action": "close", "index": index }),
                                agent_id,
                                false,
                                None,
                            ),
                            None,
                            None,
                        )
                        .await;
                }
                CloseAgentTabPlan::ReplaceLastTabWithBlank => {
                    let _ = self
                        .call_internal_tool(
                            server,
                            BROWSER_TABS_TOOL_NAME,
                            scoped_internal_browser_args(
                                json!({ "action": "new" }),
                                agent_id,
                                false,
                                None,
                            ),
                            None,
                            None,
                        )
                        .await;
                    let _ = self
                        .call_internal_tool(
                            server,
                            BROWSER_TABS_TOOL_NAME,
                            scoped_internal_browser_args(
                                json!({ "action": "close", "index": 0 }),
                                agent_id,
                                false,
                                None,
                            ),
                            None,
                            None,
                        )
                        .await;
                }
            }
        }
    }

    /// Runs the call on the MCP runtime; the caller only awaits the join handle.
    async fn call_on_server(
        &self,
        server: &ConnectedServer,
        request: &ToolCallRequest,
        call_timeout_max: Option<Duration>,
        stdio_wake: Option<StdioWakeToken>,
    ) -> Result<Value, (CallFailure, String)> {
        let runtime_handle = {
            let guard = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
            let Some(runtime) = guard.as_ref() else {
                return Err((CallFailure::TransportClosed, "mcp runtime stopped".into()));
            };
            runtime.handle().clone()
        };
        if let Some(stdio) = server.stdio.as_ref() {
            mark_stdio_dead_if_exited(server, stdio).await;
            ensure_stdio_live(
                &runtime_handle,
                server,
                stdio,
                self.settings.connect_timeout.get(),
                stdio_wake,
            )
            .await?;
        }
        if let Some(remote) = server.remote.as_ref() {
            mark_remote_dead_if_closed(server, remote).await;
            ensure_remote_live(
                &runtime_handle,
                server,
                remote,
                self.settings.connect_timeout.get(),
            )
            .await?;
        }
        let mut params = CallToolRequestParams::new(request.tool_name.clone());
        if let Value::Object(arguments) = &request.arguments {
            params = params.with_arguments(arguments.clone());
        }
        let service = server.service.read().await.clone();
        let per_call = self.settings.call_timeout.get();
        let timeout = call_timeout_max
            .map(|max| per_call.min(max))
            .unwrap_or(per_call);
        let joined = runtime_handle
            .spawn(async move { tokio::time::timeout(timeout, service.call_tool(params)).await })
            .await;
        let outcome = match joined {
            Ok(Ok(Ok(result))) => serde_json::to_value(&result)
                .map_err(|e| (CallFailure::RpcError, format!("tools/call result: {e}"))),
            Ok(Ok(Err(error))) => Err((classify_service_error(&error), error.to_string())),
            Ok(Err(_elapsed)) => Err((
                CallFailure::Timeout,
                format!("no response within {}s", timeout.as_secs_f32()),
            )),
            Err(join_error) => Err((CallFailure::TransportClosed, join_error.to_string())),
        };
        match outcome {
            Ok(value) => {
                if let Some(stdio) = server.stdio.as_ref() {
                    let mut state = stdio.restart.lock().await;
                    state.consecutive_restart_failures = 0;
                    stdio.transport_dead_flag.store(false, Ordering::SeqCst);
                }
                if let Some(remote) = server.remote.as_ref() {
                    remote.transport_dead_flag.store(false, Ordering::SeqCst);
                }
                Ok(value)
            }
            Err((CallFailure::TransportClosed, message)) => {
                if let Some(stdio) = server.stdio.as_ref() {
                    let mut state = stdio.restart.lock().await;
                    state.transport_dead = true;
                    stdio.transport_dead_flag.store(true, Ordering::SeqCst);
                }
                if let Some(remote) = server.remote.as_ref() {
                    remote.transport_dead_flag.store(true, Ordering::SeqCst);
                }
                Err((CallFailure::TransportClosed, message))
            }
            other => other,
        }
    }
}

impl Drop for McpTransportClient {
    fn drop(&mut self) {
        let groups: Vec<u32> = self
            .servers
            .iter()
            .filter_map(|server| {
                server
                    .process_group
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take()
            })
            .collect();
        terminate_process_groups(&groups);
        let runtime = self
            .runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(runtime) = runtime {
            runtime.shutdown_background();
        }
    }
}

/// SIGTERM each stdio process group now, SIGKILL leftovers after a short grace (detached).
fn terminate_process_groups(groups: &[u32]) {
    #[cfg(unix)]
    {
        use nix::sys::signal::{Signal, killpg};
        use nix::unistd::Pid;

        if groups.is_empty() {
            return;
        }
        let pids: Vec<Pid> = groups
            .iter()
            .filter_map(|pgid| i32::try_from(*pgid).ok())
            .map(Pid::from_raw)
            .collect();
        for pid in &pids {
            let _ = killpg(*pid, Signal::SIGTERM);
        }
        let spawned = std::thread::Builder::new()
            .name("krewos-mcp-reaper".into())
            .spawn(move || {
                std::thread::sleep(STDIO_KILL_GRACE);
                for pid in pids {
                    let _ = killpg(pid, Signal::SIGKILL);
                }
            });
        if let Err(error) = spawned {
            tracing::warn!(error = %error, "MCP stdio reaper thread failed to start");
        }
    }
    #[cfg(not(unix))]
    {
        let _ = groups;
    }
}

/// Bounded synchronous termination of stdio process groups used during graceful shutdown.
fn terminate_process_groups_blocking(groups: &[u32]) {
    #[cfg(unix)]
    {
        use nix::sys::signal::{Signal, killpg};
        use nix::unistd::Pid;

        if groups.is_empty() {
            return;
        }
        let pids: Vec<Pid> = groups
            .iter()
            .filter_map(|pgid| i32::try_from(*pgid).ok())
            .map(Pid::from_raw)
            .collect();
        for pid in &pids {
            let _ = killpg(*pid, Signal::SIGTERM);
        }
        let deadline = std::time::Instant::now() + STDIO_KILL_GRACE;
        while std::time::Instant::now() < deadline {
            if pids.iter().all(|pid| killpg(*pid, None).is_err()) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        for pid in pids {
            let _ = killpg(pid, Signal::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = groups;
    }
}

/// Gateway `tool.end` JSON: LLM `text` plus MCP metadata (not the raw `content` array).
fn mcp_gateway_tool_result(value: &Value, text: &str) -> Value {
    let mut map = serde_json::Map::new();
    map.insert("text".into(), Value::String(text.to_string()));
    if let Value::Object(mcp_obj) = value {
        for (key, field) in mcp_obj {
            if key == "content" {
                continue;
            }
            map.insert(key.clone(), field.clone());
        }
    }
    Value::Object(map)
}

const SSE_ENVELOPE_SCALAR_MAX_BYTES: usize = 256;
/// Minimum serialized-byte budget for capped `tool.end` results on `/api/events`.
pub const SSE_TOOL_RESULT_MIN_BUDGET: usize = 256;

const SSE_ENVELOPE_ALLOWLIST: &[&str] = &[
    "to_agent_id",
    "isError",
    "call_id",
    "tool_id",
    "timed_out",
    "original_chars",
    "detail",
    "error",
    "exit_code",
    "signal",
    "delivered",
    "priority_wake",
    "bytes",
];

/// Tool result string fields kept on the wire (subject to budget `B`, not the envelope scalar cap).
const SSE_CONTENT_STRING_KEYS: &[&str] = &["stdout", "stderr"];

/// Small shell_exec (and similar) scalars kept as top-level fields when they fit in `B`.
const SSE_CONTENT_SCALAR_KEYS: &[&str] = &["exit_code", "timed_out", "signal", "truncated"];

fn is_sse_content_string_key(key: &str) -> bool {
    SSE_CONTENT_STRING_KEYS.contains(&key)
}

fn is_sse_content_scalar_key(key: &str) -> bool {
    SSE_CONTENT_SCALAR_KEYS.contains(&key)
}

/// Wire budget `B` for SSE `tool.end` `result` JSON: `max(2 × max_chars, SSE_TOOL_RESULT_MIN_BUDGET)`.
pub fn sse_result_wire_budget(max_chars: usize) -> usize {
    max_chars.saturating_mul(2).max(SSE_TOOL_RESULT_MIN_BUDGET)
}

fn value_serialized_byte_len(value: &Value) -> usize {
    serde_json::to_string(value)
        .map(|wire| wire.len())
        .unwrap_or(0)
}

fn is_scalarish(value: &Value) -> bool {
    matches!(
        value,
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_)
    )
}

fn is_sse_meta_key(key: &str) -> bool {
    matches!(
        key,
        "text"
            | "mcp"
            | "original_chars"
            | "_sse_preview"
            | "_original_bytes"
            | "_omitted_bytes"
            | "_omitted_keys"
            | "_omitted_count"
    )
}

fn maximal_utf8_byte_prefix_for_map_key(
    map: &serde_json::Map<String, Value>,
    key: &str,
    full: &str,
    budget: usize,
    max_field_bytes: Option<usize>,
) -> String {
    if full.is_empty() {
        return String::new();
    }
    let mut lo = 0usize;
    let mut hi = full.len();
    let mut best = 0usize;
    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        let capped = take_str_utf8_byte_cap(full, mid);
        let capped_len = capped.len();
        let mut trial = map.clone();
        trial.insert(key.to_string(), Value::String(capped));
        if GreedySseResult::wire_len(&trial) <= budget
            && max_field_bytes.is_none_or(|max| capped_len <= max)
        {
            best = mid;
            lo = mid + 1;
        } else if mid == 0 {
            break;
        } else {
            hi = mid - 1;
        }
    }
    take_str_utf8_byte_cap(full, best)
}

fn try_insert_capped_content_string(
    greedy: &mut GreedySseResult,
    key: &str,
    full: &str,
    max_field_bytes: Option<usize>,
) -> bool {
    if full.is_empty() {
        greedy.try_insert(key, &json!(""));
        return false;
    }
    if greedy.try_insert(key, &json!(full)) {
        return false;
    }
    let mut capped = maximal_utf8_byte_prefix_for_map_key(
        &greedy.map,
        key,
        full,
        greedy.budget,
        max_field_bytes,
    );
    while !capped.is_empty() {
        if greedy.try_insert(key, &json!(capped)) {
            return capped.len() < full.len();
        }
        let next_len = capped.floor_char_boundary(capped.len().saturating_sub(64));
        if next_len == capped.len() {
            break;
        }
        capped = capped[..next_len].to_string();
    }
    false
}

/// Truncate `s` to at most `max_bytes` UTF-8 bytes on a char boundary.
fn take_str_utf8_byte_cap(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let end = s.floor_char_boundary(max_bytes);
    s[..end].to_string()
}

struct GreedySseResult {
    map: serde_json::Map<String, Value>,
    budget: usize,
}

impl GreedySseResult {
    fn wire_len(map: &serde_json::Map<String, Value>) -> usize {
        value_serialized_byte_len(&Value::Object(map.clone()))
    }

    fn len(&self) -> usize {
        Self::wire_len(&self.map)
    }

    fn try_insert(&mut self, key: &str, value: &Value) -> bool {
        let mut trial = self.map.clone();
        trial.insert(key.to_string(), value.clone());
        if Self::wire_len(&trial) <= self.budget {
            self.map = trial;
            true
        } else {
            false
        }
    }

    fn try_insert_owned(&mut self, key: &str, value: Value) -> bool {
        self.try_insert(key, &value)
    }

    fn finish(self) -> Value {
        Value::Object(self.map)
    }
}

fn maximal_utf8_text_prefix_for_map(
    map: &serde_json::Map<String, Value>,
    full_text: &str,
    max_chars: usize,
    budget: usize,
) -> String {
    let original_chars = full_text.chars().count();
    let target = max_chars.min(original_chars);
    let mut lo = 0usize;
    let mut hi = target;
    let mut best = 0usize;
    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        let capped: String = full_text.chars().take(mid).collect();
        let mut trial = map.clone();
        trial.insert("text".into(), Value::String(capped));
        if GreedySseResult::wire_len(&trial) <= budget {
            best = mid;
            lo = mid + 1;
        } else if mid == 0 {
            break;
        } else {
            hi = mid - 1;
        }
    }
    full_text.chars().take(best).collect()
}

#[allow(clippy::too_many_arguments)]
fn minimal_sse_result(
    omitted_bytes: usize,
    omitted_key_count: usize,
    budget: usize,
    to_agent_id: Option<&Value>,
    mark_truncated: bool,
    full_text: Option<&str>,
    max_chars: usize,
    cut_metadata: Option<(usize, usize)>,
) -> Value {
    const STRATEGIES: &[(bool, bool, bool, bool)] = &[
        (true, true, true, true),
        (true, true, true, false),
        (true, true, false, true),
        (true, true, false, false),
        (true, false, true, true),
        (true, false, true, false),
        (true, false, false, true),
        (true, false, false, false),
        (false, true, true, true),
        (false, true, true, false),
        (false, true, false, true),
        (false, true, false, false),
        (false, false, true, true),
        (false, false, true, false),
        (false, false, false, true),
        (false, false, false, false),
    ];
    for &(use_original, use_count, use_agent, use_truncated) in STRATEGIES {
        let mut map = serde_json::Map::new();
        map.insert("text".into(), Value::String(String::new()));
        if use_truncated && mark_truncated {
            map.insert("truncated".into(), Value::Bool(true));
        }
        if use_truncated && let Some((original_chars, original_wire_len)) = cut_metadata {
            map.insert("original_chars".into(), json!(original_chars));
            map.insert("_original_bytes".into(), json!(original_wire_len));
        }
        if use_original && omitted_bytes > 0 {
            map.insert("_omitted_bytes".into(), json!(omitted_bytes));
        }
        if use_count && omitted_key_count > 0 {
            map.insert("_omitted_count".into(), json!(omitted_key_count));
        }
        if use_agent && let Some(id) = to_agent_id {
            map.insert("to_agent_id".into(), id.clone());
        }
        if GreedySseResult::wire_len(&map) > budget {
            continue;
        }
        if let Some(text) = full_text {
            let capped = maximal_utf8_text_prefix_for_map(&map, text, max_chars, budget);
            map.insert("text".into(), Value::String(capped));
        }
        if GreedySseResult::wire_len(&map) <= budget {
            return Value::Object(map);
        }
    }
    json!({ "text": "" })
}

fn scalar_fits_sse_envelope(value: &Value) -> bool {
    value_serialized_byte_len(value) <= SSE_ENVELOPE_SCALAR_MAX_BYTES
}

fn try_insert_capped_text(
    greedy: &mut GreedySseResult,
    full_text: &str,
    max_chars: usize,
) -> (bool, usize) {
    let original_chars = full_text.chars().count();
    let capped = maximal_utf8_text_prefix_for_map(&greedy.map, full_text, max_chars, greedy.budget);
    let best = capped.chars().count();
    greedy.map.insert("text".into(), Value::String(capped));
    let truncated = best < original_chars;
    (truncated, original_chars)
}

/// Insert `_sse_preview` only into wire budget remaining after the current map (text + metadata).
fn try_insert_preview_bytes(
    greedy: &mut GreedySseResult,
    omitted_wire: &str,
    preview_wire_budget: usize,
) -> bool {
    if preview_wire_budget == 0 || omitted_wire.is_empty() {
        return false;
    }
    let base_len = greedy.len();
    let mut lo = 0usize;
    let mut hi = omitted_wire.len().min(preview_wire_budget);
    let mut best = 0usize;
    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        let preview = take_str_utf8_byte_cap(omitted_wire, mid);
        let mut trial = greedy.map.clone();
        trial.insert("_sse_preview".into(), Value::String(preview));
        let trial_len = GreedySseResult::wire_len(&trial);
        if trial_len <= greedy.budget && trial_len.saturating_sub(base_len) <= preview_wire_budget {
            best = mid;
            lo = mid + 1;
        } else if mid == 0 {
            break;
        } else {
            hi = mid - 1;
        }
    }
    if best == 0 {
        return false;
    }
    let preview = take_str_utf8_byte_cap(omitted_wire, best);
    greedy.try_insert_owned("_sse_preview", Value::String(preview))
}

/// MCP tools may return a bare string, array, or other non-object JSON; SSE capping expects an object.
fn normalize_tool_result_for_sse_cap(result: Value) -> serde_json::Map<String, Value> {
    match result {
        Value::Object(map) => map,
        Value::String(text) => {
            let mut map = serde_json::Map::new();
            map.insert("text".into(), Value::String(text));
            map
        }
        Value::Null => {
            let mut map = serde_json::Map::new();
            map.insert("value".into(), Value::Null);
            map
        }
        Value::Bool(b) => {
            let mut map = serde_json::Map::new();
            map.insert("value".into(), Value::Bool(b));
            map
        }
        Value::Number(n) => {
            let mut map = serde_json::Map::new();
            map.insert("value".into(), Value::Number(n));
            map
        }
        Value::Array(items) => {
            let mut map = serde_json::Map::new();
            map.insert("value".into(), Value::Array(items));
            map
        }
    }
}

fn omission_marks_sse_truncated(omitted: &serde_json::Map<String, Value>) -> bool {
    omitted
        .keys()
        .any(|key| key != "to_agent_id" && !key.starts_with("scalar_"))
}

fn ensure_sse_cut_metadata(
    greedy: &mut GreedySseResult,
    original_chars: usize,
    original_wire_len: usize,
) {
    greedy.map.insert("truncated".into(), json!(true));
    if greedy.try_insert("original_chars", &json!(original_chars))
        && greedy.try_insert("_original_bytes", &json!(original_wire_len))
    {
        return;
    }
    greedy.map.remove("_sse_preview");
    greedy.map.remove("_omitted_keys");
    greedy.map.remove("_omitted_count");
    greedy.map.remove("_omitted_bytes");
    let _ = greedy.try_insert("original_chars", &json!(original_chars));
    let _ = greedy.try_insert("_original_bytes", &json!(original_wire_len));
}

fn try_insert_omitted_keys(greedy: &mut GreedySseResult, keys: &[String]) -> usize {
    let mut kept: Vec<String> = Vec::new();
    for key in keys {
        let next = kept
            .iter()
            .cloned()
            .chain(std::iter::once(key.clone()))
            .collect::<Vec<_>>();
        if greedy.try_insert("_omitted_keys", &json!(next)) {
            kept.push(key.clone());
        } else {
            break;
        }
    }
    kept.len()
}

fn sse_cap_original_wire_len(value: Value) -> usize {
    let mut map = normalize_tool_result_for_sse_cap(value);
    map.remove("mcp");
    map.remove("_sse_preview");
    map.remove("_original_bytes");
    map.remove("_omitted_bytes");
    map.remove("_omitted_keys");
    map.remove("_omitted_count");
    value_serialized_byte_len(&Value::Object(map))
}

fn cap_tool_result_for_sse_inner(result: Value, max_chars: usize, budget: usize) -> Value {
    let original_wire_len = sse_cap_original_wire_len(result.clone());
    let mut input = normalize_tool_result_for_sse_cap(result);
    input.remove("mcp");
    input.remove("_sse_preview");
    input.remove("_original_bytes");
    input.remove("_omitted_bytes");
    input.remove("_omitted_keys");
    input.remove("_omitted_count");

    let full_text = input
        .remove("text")
        .and_then(|v| v.as_str().map(str::to_string))
        .filter(|text| !text.is_empty());
    input.remove("original_chars");

    let original_chars = full_text
        .as_ref()
        .map(|t| t.chars().count())
        .unwrap_or_else(|| {
            serde_json::to_string(&Value::Object(input.clone()))
                .map(|wire| wire.chars().count())
                .unwrap_or(0)
        });

    let mut to_agent_scalar = None;
    let mut allowlisted_scalars = Vec::new();
    let mut content_strings = Vec::new();
    let mut content_scalars = Vec::new();
    let mut other_small_scalars = Vec::new();
    let mut omitted = serde_json::Map::new();

    for (key, value) in input {
        if is_sse_meta_key(&key) {
            continue;
        }
        if key == "to_agent_id" {
            if scalar_fits_sse_envelope(&value) {
                to_agent_scalar = Some(value);
            } else {
                omitted.insert(key, value);
            }
            continue;
        }
        if is_sse_content_string_key(&key) {
            if let Some(text) = value.as_str() {
                content_strings.push((key, text.to_string()));
            } else {
                omitted.insert(key, value);
            }
            continue;
        }
        if is_sse_content_scalar_key(&key) && is_scalarish(&value) {
            content_scalars.push((key, value));
            continue;
        }
        if SSE_ENVELOPE_ALLOWLIST.contains(&key.as_str()) {
            if scalar_fits_sse_envelope(&value) {
                allowlisted_scalars.push((key, value));
            } else {
                omitted.insert(key, value);
            }
            continue;
        }
        if is_scalarish(&value) && scalar_fits_sse_envelope(&value) {
            other_small_scalars.push((key, value));
        } else {
            omitted.insert(key, value);
        }
    }

    allowlisted_scalars.sort_by(|a, b| a.0.cmp(&b.0));
    content_strings.sort_by(|a, b| {
        let rank = |key: &str| match key {
            "stdout" => 0,
            "stderr" => 1,
            _ => 2,
        };
        rank(&a.0).cmp(&rank(&b.0)).then_with(|| a.0.cmp(&b.0))
    });
    content_scalars.sort_by(|a, b| a.0.cmp(&b.0));
    other_small_scalars.sort_by(|a, b| a.0.cmp(&b.0));

    let mut omitted_wire =
        serde_json::to_string(&Value::Object(omitted.clone())).unwrap_or_else(|_| "{}".to_string());
    let mut omitted_keys: Vec<String> = omitted.keys().cloned().collect();
    omitted_keys.sort();
    let had_structured_omissions = !omitted.is_empty();

    let will_truncate_by_char_cap = full_text
        .as_ref()
        .is_some_and(|t| t.chars().count() > max_chars);

    let mut greedy = GreedySseResult {
        map: serde_json::Map::new(),
        budget,
    };

    if let Some(value) = to_agent_scalar.clone()
        && !greedy.try_insert("to_agent_id", &value)
    {
        omitted.insert("to_agent_id".into(), value);
    }

    let (text_truncated, _) = if let Some(text) = full_text.as_deref() {
        try_insert_capped_text(&mut greedy, text, max_chars)
    } else {
        (false, 0)
    };

    if text_truncated
        && original_chars > 0
        && !greedy.try_insert("original_chars", &json!(original_chars))
    {
        let capped = maximal_utf8_text_prefix_for_map(
            &greedy.map,
            full_text.as_deref().unwrap_or(""),
            max_chars,
            budget,
        );
        greedy.map.insert("text".into(), Value::String(capped));
    }

    let mut scalar_overflow = 0usize;
    for (key, value) in allowlisted_scalars {
        if !greedy.try_insert(&key, &value) {
            omitted.insert(key, value);
            scalar_overflow += 1;
        }
    }

    for (key, value) in content_scalars {
        if !greedy.try_insert(&key, &value) {
            omitted.insert(key, value);
            scalar_overflow += 1;
        }
    }

    let mut content_truncated = false;
    let content_field_count = content_strings.len();
    if content_field_count > 0 {
        let reserve = content_field_count * 48;
        let room = greedy.budget.saturating_sub(greedy.len());
        if room < reserve
            && let Some(text) = full_text.as_deref()
        {
            let capped = maximal_utf8_text_prefix_for_map(
                &greedy.map,
                text,
                max_chars,
                greedy.budget.saturating_sub(reserve),
            );
            greedy.map.insert("text".into(), Value::String(capped));
        }
    }
    for (index, (key, text)) in content_strings.into_iter().enumerate() {
        let remaining_fields = content_field_count - index;
        let room = greedy.budget.saturating_sub(greedy.len());
        let max_field_bytes = room
            .checked_div(remaining_fields)
            .map(|share| share.saturating_sub(16));
        if try_insert_capped_content_string(&mut greedy, &key, &text, max_field_bytes) {
            content_truncated = true;
        }
    }

    for (key, value) in other_small_scalars {
        if !greedy.try_insert(&key, &value) {
            omitted.insert(key, value);
            scalar_overflow += 1;
        }
    }

    if scalar_overflow > 0 {
        omitted_keys = omitted.keys().cloned().collect();
        omitted_keys.sort();
        omitted_wire = serde_json::to_string(&Value::Object(omitted.clone()))
            .unwrap_or_else(|_| "{}".to_string());
        let total_omitted = omitted_keys.len();
        if had_structured_omissions || scalar_overflow > 0 {
            greedy.map.remove("_omitted_count");
            greedy.try_insert("_omitted_count", &json!(total_omitted));
        }
    }

    let had_payload_omissions = !omitted.is_empty();
    if had_payload_omissions {
        omitted_keys = omitted.keys().cloned().collect();
        omitted_keys.sort();
        omitted_wire = serde_json::to_string(&Value::Object(omitted.clone()))
            .unwrap_or_else(|_| "{}".to_string());
        let preview_wire_budget = budget.saturating_sub(greedy.len());
        try_insert_preview_bytes(&mut greedy, &omitted_wire, preview_wire_budget);
        let _keys_kept = try_insert_omitted_keys(&mut greedy, &omitted_keys);
        greedy.map.remove("_omitted_bytes");
        greedy.try_insert("_omitted_bytes", &json!(omitted_wire.len()));
        if !greedy.map.contains_key("_omitted_keys")
            && !greedy.map.contains_key("_omitted_count")
            && !omitted_keys.is_empty()
        {
            greedy
                .map
                .insert("_omitted_count".into(), json!(omitted_keys.len()));
        }
    }

    let content_was_cut = text_truncated || content_truncated || will_truncate_by_char_cap;
    let was_cut = content_was_cut || had_payload_omissions;
    if content_was_cut || omission_marks_sse_truncated(&omitted) {
        ensure_sse_cut_metadata(&mut greedy, original_chars, original_wire_len);
    }

    let mut capped = greedy.finish();
    let within_budget = value_serialized_byte_len(&capped) <= budget;
    let omission_meta_ok = |value: &Value| {
        !had_payload_omissions
            || value.get("_omitted_keys").is_some()
            || value.get("_omitted_count").is_some()
    };
    if within_budget && omission_meta_ok(&capped) {
        return capped;
    }
    for drop_key in [
        "_sse_preview",
        "_omitted_keys",
        "_omitted_count",
        "_omitted_bytes",
    ] {
        if let Value::Object(ref mut map) = capped {
            map.remove(drop_key);
        }
        if value_serialized_byte_len(&capped) <= budget && omission_meta_ok(&capped) {
            return capped;
        }
    }
    if was_cut {
        if let Value::Object(ref mut map) = capped {
            if value_serialized_byte_len(&Value::Object(map.clone())) > budget {
                map.remove("_sse_preview");
            }
            if had_payload_omissions {
                if !map.contains_key("_omitted_keys")
                    && !map.contains_key("_omitted_count")
                    && !omitted_keys.is_empty()
                {
                    map.insert("_omitted_count".into(), json!(omitted_keys.len()));
                }
                if !map.contains_key("_omitted_bytes") {
                    map.insert("_omitted_bytes".into(), json!(omitted_wire.len()));
                }
            }
        }
        return capped;
    }
    minimal_sse_result(
        if had_payload_omissions {
            omitted_wire.len()
        } else {
            0
        },
        omitted_keys.len(),
        budget,
        to_agent_scalar.as_ref(),
        was_cut,
        full_text.as_deref(),
        max_chars,
        if was_cut {
            Some((original_chars, original_wire_len))
        } else {
            None
        },
    )
}

/// Cap a full `tool.end` `result` for `/api/events` (gateway / model path keeps the uncapped value).
fn sse_cap_original_char_len(value: Value) -> usize {
    let map = normalize_tool_result_for_sse_cap(value);
    map.get("text")
        .and_then(|v| v.as_str())
        .map(|t| t.chars().count())
        .unwrap_or_else(|| {
            let mut measure = map;
            measure.remove("mcp");
            measure.remove("_sse_preview");
            measure.remove("_original_bytes");
            measure.remove("_omitted_bytes");
            measure.remove("_omitted_keys");
            measure.remove("_omitted_count");
            serde_json::to_string(&Value::Object(measure))
                .map(|wire| wire.chars().count())
                .unwrap_or(0)
        })
}

pub fn cap_tool_result_for_sse(result: Value, max_chars: usize) -> Value {
    let budget = sse_result_wire_budget(max_chars);
    let measured_wire = sse_cap_original_wire_len(result.clone());
    let measured_chars = sse_cap_original_char_len(result.clone());
    let capped = cap_tool_result_for_sse_inner(result, max_chars, budget);
    if capped.get("truncated") == Some(&json!(true))
        && let Value::Object(mut map) = capped
    {
        if !map.contains_key("original_chars") {
            map.insert("original_chars".into(), json!(measured_chars));
        }
        if !map.contains_key("_original_bytes") {
            map.insert("_original_bytes".into(), json!(measured_wire));
        }
        let mut wire = value_serialized_byte_len(&Value::Object(map.clone()));
        if wire <= budget {
            return Value::Object(map);
        }
        while wire > budget {
            let mut shrunk = false;
            for key in ["stdout", "stderr", "text"] {
                if let Some(Value::String(s)) = map.get(key) {
                    if s.is_empty() {
                        continue;
                    }
                    let next = s.floor_char_boundary(s.len().saturating_sub(256));
                    if next < s.len() {
                        map.insert(key.into(), Value::String(s[..next].to_string()));
                        shrunk = true;
                        break;
                    }
                }
            }
            if shrunk {
                wire = value_serialized_byte_len(&Value::Object(map.clone()));
                continue;
            }
            if map.remove("_sse_preview").is_some()
                || map.remove("_omitted_keys").is_some()
                || map.remove("_omitted_count").is_some()
                || map.remove("_omitted_bytes").is_some()
            {
                wire = value_serialized_byte_len(&Value::Object(map.clone()));
                continue;
            }
            break;
        }
        debug_assert!(
            wire <= budget,
            "SSE tool.end result must fit in {} bytes, got {}",
            budget,
            wire
        );
        return Value::Object(map);
    }
    debug_assert!(
        value_serialized_byte_len(&capped) <= budget,
        "SSE tool.end result must fit in {} bytes",
        budget
    );
    capped
}

/// Cap an MCP `tool.end` before publishing on `/api/events` (gateway keeps the full `text` for the model).
pub fn cap_tool_end_for_sse(end: ToolEnd, max_chars: usize) -> ToolEnd {
    ToolEnd {
        result: cap_tool_result_for_sse(end.result, max_chars),
        ..end
    }
}

pub fn cap_runtime_event_tool_end_for_sse(event: RuntimeEvent, max_chars: usize) -> RuntimeEvent {
    match event {
        RuntimeEvent::ToolEnd(end) => RuntimeEvent::ToolEnd(cap_tool_end_for_sse(end, max_chars)),
        other => other,
    }
}

pub fn mcp_result_to_llm_text(result: &Value) -> String {
    if let Some(content) = result.get("content").and_then(|v| v.as_array()) {
        let mut parts = Vec::new();
        for item in content {
            if let Some(text) = item.get("text").and_then(|v| v.as_str()) {
                parts.push(text);
            }
        }
        if !parts.is_empty() {
            return parts.join("\n");
        }
    }
    if let Some(text) = result.get("text").and_then(|v| v.as_str()) {
        return text.to_string();
    }
    result.to_string()
}

async fn connect_all(
    servers: Vec<ResolvedMcpServer>,
    settings: McpClientSettings,
) -> (Vec<ConnectedServer>, Vec<String>) {
    let attempts = servers
        .into_iter()
        .map(|server| connect_one(server, settings));
    let mut connected = Vec::new();
    let mut failed = Vec::new();
    for res in futures::future::join_all(attempts).await {
        match res {
            Ok(server) => connected.push(server),
            Err(failed_name) => failed.push(failed_name),
        }
    }
    (connected, failed)
}

async fn connect_one(
    server: ResolvedMcpServer,
    settings: McpClientSettings,
) -> Result<ConnectedServer, String> {
    let timeout = settings.connect_timeout.get();
    tracing::info!(
        server = %server.name,
        timeout_secs = timeout.as_secs(),
        "connecting MCP server from mcp.json"
    );
    let name = server.name.clone();
    match tokio::time::timeout(timeout, open_server(server, settings)).await {
        Ok(Ok(connected)) => {
            tracing::info!(
                server = %name,
                tools = read_tools(&connected.tools).len(),
                "MCP server connected"
            );
            Ok(connected)
        }
        Ok(Err(error)) => {
            tracing::warn!(server = %name, error = %error, "MCP server connect failed; skipping");
            Err(name)
        }
        Err(_) => {
            tracing::warn!(
                server = %name,
                timeout_secs = timeout.as_secs(),
                "MCP server connect timed out; skipping (increase KREWOS_MCP_CONNECT_TIMEOUT_SECS, check the shell HTTP(S)_PROXY / NO_PROXY, or pre-warm the bunx/npx cache)"
            );
            Err(name)
        }
    }
}

async fn open_server(
    server: ResolvedMcpServer,
    settings: McpClientSettings,
) -> Result<ConnectedServer, String> {
    let approved_tools = server.approved_tools;
    match server.endpoint {
        McpServerEndpoint::Stdio { command, args, env } => {
            let stdio = StdioServerConfig {
                command: command.clone(),
                args: args.clone(),
                env: env.clone(),
                wake_attempt_history_limit: settings.stdio_restart_wake_attempt_history,
                abandon_after_failures: settings.stdio_restart_abandon_after_failures,
                restart: tokio::sync::Mutex::new(StdioRestartState {
                    transport_dead: false,
                    consecutive_restart_failures: 0,
                    abandoned: false,
                    abandon_logged: false,
                    attempted_wake_tokens: Vec::new(),
                    evicted_watermark: 0,
                }),
                transport_dead_flag: std::sync::atomic::AtomicBool::new(false),
                abandoned_flag: std::sync::atomic::AtomicBool::new(false),
                restart_lock: tokio::sync::Mutex::new(()),
            };
            let (transport, process_group) = spawn_stdio_transport(&command, &args, &env)?;
            serve_transport(
                server.name,
                transport,
                process_group,
                Some(stdio),
                approved_tools,
            )
            .await
        }
        McpServerEndpoint::Remote { url, headers } => {
            let config = StreamableHttpClientTransportConfig::with_uri(url.clone())
                .custom_headers(header_map(&headers)?);
            let transport = StreamableHttpClientTransport::from_config(config);
            let mut connected =
                serve_transport(server.name, transport, None, None, approved_tools).await?;
            connected.remote = Some(RemoteServerConfig {
                url,
                headers,
                transport_dead_flag: std::sync::atomic::AtomicBool::new(false),
                reconnect_lock: tokio::sync::Mutex::new(()),
            });
            Ok(connected)
        }
    }
}

fn header_map(
    headers: &HashMap<String, String>,
) -> Result<HashMap<HeaderName, HeaderValue>, String> {
    headers
        .iter()
        .map(|(name, value)| {
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|e| format!("header name `{name}`: {e}"))?;
            let value =
                HeaderValue::from_str(value).map_err(|e| format!("header `{name}` value: {e}"))?;
            Ok((name, value))
        })
        .collect()
}

/// Stdio child with a scrubbed environment, explicit identity and its own process group.
fn spawn_stdio_transport(
    command: &str,
    args: &[String],
    env: &HashMap<String, String>,
) -> Result<(TokioChildProcess, Option<u32>), String> {
    #[cfg(unix)]
    let root = nix::unistd::Uid::effective().is_root();
    #[cfg(not(unix))]
    let root = false;
    let sandbox =
        crate::mcp_sandbox::StdioSandbox::from_lookup(|key| std::env::var(key).ok(), root)
            .map_err(|error| error.to_string())?;
    let spec = sandbox
        .command(command, args, env, |key| std::env::var(key).ok())
        .map_err(|error| error.to_string())?;
    #[allow(unused_mut)]
    let mut wrapped = CommandWrap::with_new(&spec.program, |cmd| {
        cmd.args(&spec.args).env_clear().envs(&spec.env);
    });
    #[cfg(unix)]
    wrapped.wrap(ProcessGroup::leader());
    let stderr = if crate::turn_trace::krewos_debug_enabled() {
        std::process::Stdio::inherit()
    } else {
        std::process::Stdio::null()
    };
    let (transport, _stderr) = TokioChildProcess::builder(wrapped)
        .stderr(stderr)
        .spawn()
        .map_err(|e| format!("spawn `{command}`: {e}"))?;
    let pid = transport.id();
    tracing::debug!(command, pid, "spawned stdio MCP child");
    Ok((transport, pid))
}

async fn handshake_transport<T, E, A>(
    name: &str,
    transport: T,
    tools: &ToolCache,
) -> Result<Arc<RunningService<RoleClient, CatalogHandler>>, String>
where
    T: IntoTransport<RoleClient, E, A>,
    E: std::error::Error + Send + Sync + 'static,
{
    let handler = CatalogHandler {
        server_name: Arc::from(name),
        tools: Arc::clone(tools),
    };
    let service = handler
        .serve(transport)
        .await
        .map_err(|e| format!("initialize: {e}"))?;
    let listed = service
        .list_all_tools()
        .await
        .map_err(|e| format!("tools/list: {e}"))?;
    store_tools(tools, listed);
    Ok(Arc::new(service))
}

async fn serve_transport<T, E, A>(
    name: String,
    transport: T,
    process_group: Option<u32>,
    stdio: Option<StdioServerConfig>,
    approved_tools: Option<Vec<String>>,
) -> Result<ConnectedServer, String>
where
    T: IntoTransport<RoleClient, E, A>,
    E: std::error::Error + Send + Sync + 'static,
{
    let tools: ToolCache = Arc::new(RwLock::new(Vec::new()));
    let service = handshake_transport(&name, transport, &tools).await?;
    let advertised: std::collections::BTreeSet<String> = read_tools(&tools)
        .iter()
        .map(|tool| tool.name.to_string())
        .collect();
    let approved = match approved_tools {
        Some(list) => {
            for missing in list.iter().filter(|tool| !advertised.contains(*tool)) {
                tracing::warn!(
                    server = %name,
                    tool = %missing,
                    "approved MCP tool is not advertised by the server"
                );
            }
            list.into_iter().collect()
        }
        None => advertised,
    };
    let mut initial_tabs = BrowserTabState::new();
    initial_tabs.sync_session_generation(1);
    Ok(ConnectedServer {
        name,
        service: Arc::new(tokio::sync::RwLock::new(service)),
        tools,
        approved,
        process_group: Arc::new(std::sync::Mutex::new(process_group)),
        stdio,
        remote: None,
        session_generation: AtomicU64::new(1),
        browser_tabs: Arc::new(std::sync::Mutex::new(initial_tabs)),
        browser_agent_locks: std::sync::Mutex::new(HashMap::new()),
    })
}

async fn mark_remote_dead_if_closed(server: &ConnectedServer, remote: &RemoteServerConfig) {
    if server.service.read().await.peer().is_transport_closed() {
        remote.transport_dead_flag.store(true, Ordering::SeqCst);
    }
}

/// Reconnect a dead remote Streamable HTTP MCP server without permanently abandoning it.
async fn ensure_remote_live(
    mcp_runtime: &tokio::runtime::Handle,
    server: &ConnectedServer,
    remote: &RemoteServerConfig,
    connect_timeout: Duration,
) -> Result<(), (CallFailure, String)> {
    if !remote.transport_dead_flag.load(Ordering::SeqCst) {
        return Ok(());
    }
    let _reconnect_guard = remote.reconnect_lock.lock().await;
    if !remote.transport_dead_flag.load(Ordering::SeqCst) {
        return Ok(());
    }

    tracing::warn!(server = %server.name, "reconnecting remote HTTP MCP server");

    let reconnected = mcp_runtime
        .spawn(reconnect_remote(
            RemoteReconnect::new(server, remote),
            connect_timeout,
        ))
        .await
        .map_err(|join_error| format!("remote reconnect task failed: {join_error}"))
        .and_then(|result| result);

    match reconnected {
        Ok(()) => {
            remote.transport_dead_flag.store(false, Ordering::SeqCst);
            server.session_generation.fetch_add(1, Ordering::SeqCst);
            tracing::info!(server = %server.name, "remote HTTP MCP server reconnected");
            Ok(())
        }
        Err(error) => {
            tracing::warn!(
                server = %server.name,
                error = %error,
                "remote HTTP MCP server reconnect failed; will retry on next call"
            );
            Err((CallFailure::TransportClosed, error))
        }
    }
}

struct RemoteReconnect {
    name: String,
    service: Arc<tokio::sync::RwLock<Arc<RunningService<RoleClient, CatalogHandler>>>>,
    tools: ToolCache,
    url: String,
    headers: HashMap<String, String>,
}

impl RemoteReconnect {
    fn new(server: &ConnectedServer, remote: &RemoteServerConfig) -> Self {
        Self {
            name: server.name.clone(),
            service: Arc::clone(&server.service),
            tools: Arc::clone(&server.tools),
            url: remote.url.clone(),
            headers: remote.headers.clone(),
        }
    }
}

async fn reconnect_remote(job: RemoteReconnect, connect_timeout: Duration) -> Result<(), String> {
    let custom_headers = header_map(&job.headers)?;
    let retry_window = connect_timeout.min(Duration::from_secs(15));
    let deadline = tokio::time::Instant::now() + retry_window;
    loop {
        let config = StreamableHttpClientTransportConfig::with_uri(job.url.clone())
            .custom_headers(custom_headers.clone());
        let transport = StreamableHttpClientTransport::from_config(config);
        let last_error = match tokio::time::timeout(
            connect_timeout,
            handshake_transport(&job.name, transport, &job.tools),
        )
        .await
        {
            Ok(Ok(service)) => {
                *job.service.write().await = service;
                return Ok(());
            }
            Ok(Err(err)) => err,
            Err(_) => {
                return Err(format!(
                    "remote reconnect timed out after {}s",
                    connect_timeout.as_secs()
                ));
            }
        };
        if tokio::time::Instant::now() >= deadline {
            return Err(last_error);
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

fn stdio_restart_unavailable() -> (CallFailure, String) {
    (
        CallFailure::ServerUnavailable,
        "stdio MCP server unavailable".into(),
    )
}

fn stdio_restart_abandoned(server_name: &str, failures: u32) -> (CallFailure, String) {
    let times = if failures == 1 { "time" } else { "times" };
    (
        CallFailure::ServerAbandoned,
        format!(
            "server `{server_name}` failed to restart {failures} {times}; it will be retried on next app restart"
        ),
    )
}

/// A child that exited while idle (crash, OOM kill) has already closed its service loop: mark it
/// dead before the call, so the restart happens now instead of failing this call first. Nothing
/// is replayed, so a tool with side effects never runs twice.
async fn mark_stdio_dead_if_exited(server: &ConnectedServer, stdio: &StdioServerConfig) {
    if server.service.read().await.peer().is_transport_closed() {
        stdio.restart.lock().await.transport_dead = true;
        stdio.transport_dead_flag.store(true, Ordering::SeqCst);
    }
}

/// Restart a dead stdio server; the respawn runs on `mcp_runtime` so the new service outlives the
/// caller's runtime. At most one restart attempt per [`StdioWakeToken`] passed from the turn.
async fn ensure_stdio_live(
    mcp_runtime: &tokio::runtime::Handle,
    server: &ConnectedServer,
    stdio: &StdioServerConfig,
    connect_timeout: Duration,
    wake_token: Option<StdioWakeToken>,
) -> Result<(), (CallFailure, String)> {
    {
        let state = stdio.restart.lock().await;
        if state.abandoned {
            return Err(stdio_restart_abandoned(
                &server.name,
                stdio.abandon_after_failures,
            ));
        }
        if !state.transport_dead {
            return Ok(());
        }
        if wake_token.is_none() {
            return Err(stdio_restart_unavailable());
        }
    }

    let _restart_guard = stdio.restart_lock.lock().await;

    {
        let mut state = stdio.restart.lock().await;
        if state.abandoned {
            return Err(stdio_restart_abandoned(
                &server.name,
                stdio.abandon_after_failures,
            ));
        }
        if !state.transport_dead {
            return Ok(());
        }
        let Some(wake) = wake_token else {
            return Err(stdio_restart_unavailable());
        };
        if wake_attempt_already_recorded(&state, wake) {
            return Err(stdio_restart_unavailable());
        }
        record_wake_attempt(&mut state, wake, stdio.wake_attempt_history_limit);
    }

    let attempt = {
        let state = stdio.restart.lock().await;
        state.consecutive_restart_failures + 1
    };

    tracing::warn!(server = %server.name, attempt, "restarting stdio MCP server");

    let restarted = mcp_runtime
        .spawn(reconnect_stdio(
            StdioReconnect::new(server, stdio),
            connect_timeout,
        ))
        .await
        .map_err(|join_error| format!("stdio reconnect task failed: {join_error}"))
        .and_then(|result| result);
    match restarted {
        Ok(()) => {
            let mut state = stdio.restart.lock().await;
            state.transport_dead = false;
            state.consecutive_restart_failures = 0;
            stdio.transport_dead_flag.store(false, Ordering::SeqCst);
            server.session_generation.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        Err(_error) => {
            let mut state = stdio.restart.lock().await;
            state.consecutive_restart_failures += 1;
            if state.consecutive_restart_failures >= stdio.abandon_after_failures {
                state.abandoned = true;
                stdio.abandoned_flag.store(true, Ordering::SeqCst);
                if !state.abandon_logged {
                    tracing::warn!(
                        server = %server.name,
                        failures = state.consecutive_restart_failures,
                        "stdio MCP server abandoned after repeated failed restarts"
                    );
                    state.abandon_logged = true;
                }
                Err(stdio_restart_abandoned(
                    &server.name,
                    stdio.abandon_after_failures,
                ))
            } else {
                Err(stdio_restart_unavailable())
            }
        }
    }
}

/// Owned inputs of one stdio restart, so it can run as a task on the MCP runtime.
struct StdioReconnect {
    name: String,
    service: Arc<tokio::sync::RwLock<Arc<RunningService<RoleClient, CatalogHandler>>>>,
    tools: ToolCache,
    process_group: Arc<std::sync::Mutex<Option<u32>>>,
    command: String,
    args: Vec<String>,
    env: HashMap<String, String>,
}

impl StdioReconnect {
    fn new(server: &ConnectedServer, stdio: &StdioServerConfig) -> Self {
        Self {
            name: server.name.clone(),
            service: Arc::clone(&server.service),
            tools: Arc::clone(&server.tools),
            process_group: Arc::clone(&server.process_group),
            command: stdio.command.clone(),
            args: stdio.args.clone(),
            env: stdio.env.clone(),
        }
    }
}

async fn reconnect_stdio(job: StdioReconnect, connect_timeout: Duration) -> Result<(), String> {
    let service = spawn_and_handshake_stdio(
        &job.name,
        &job.command,
        &job.args,
        &job.env,
        &job.tools,
        &job.process_group,
        connect_timeout,
    )
    .await?;
    *job.service.write().await = service;
    Ok(())
}

/// Replace the recorded stdio child: terminate the old process group, record the new one as soon
/// as it is spawned, and terminate it again if the handshake fails or times out.
async fn spawn_and_handshake_stdio(
    name: &str,
    command: &str,
    args: &[String],
    env: &HashMap<String, String>,
    tools: &ToolCache,
    process_group: &std::sync::Mutex<Option<u32>>,
    connect_timeout: Duration,
) -> Result<Arc<RunningService<RoleClient, CatalogHandler>>, String> {
    let stale = process_group
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    if let Some(pgid) = stale {
        terminate_process_groups(&[pgid]);
    }
    let (transport, spawned_group) = spawn_stdio_transport(command, args, env)?;
    *process_group.lock().unwrap_or_else(|e| e.into_inner()) = spawned_group;
    let handshake =
        tokio::time::timeout(connect_timeout, handshake_transport(name, transport, tools))
            .await
            .map_err(|_| {
                format!(
                    "stdio reconnect timed out after {}s",
                    connect_timeout.as_secs()
                )
            })
            .and_then(|result| result);
    if handshake.is_err() {
        let failed = process_group
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(pgid) = failed {
            terminate_process_groups(&[pgid]);
        }
    }
    handshake
}

/// Scripted in-process MCP stdio server for integration tests (`test-seams` feature).
#[cfg(any(test, feature = "test-seams"))]
pub mod scripted_fixture_for_tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    use super::{McpCallTimeout, McpClientSettings, McpTransportClient, serve_transport};

    async fn scripted_stdio_server(io: tokio::io::DuplexStream) {
        let (read, mut write) = tokio::io::split(io);
        let mut lines = BufReader::new(read).lines();
        let added = std::sync::Arc::new(AtomicBool::new(false));
        while let Ok(Some(line)) = lines.next_line().await {
            let Ok(msg) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let Some(method) = msg.get("method").and_then(|m| m.as_str()) else {
                continue;
            };
            let id = msg.get("id").cloned();
            let mut out: Vec<Value> = Vec::new();
            match method {
                "initialize" => {
                    out.push(json!({"jsonrpc":"2.0","method":"notifications/tools/list_changed"}));
                    out.push(json!({"jsonrpc":"2.0","id":id,"result":{
                        "protocolVersion":"2025-06-18",
                        "capabilities":{"tools":{"listChanged":true}},
                        "serverInfo":{"name":"scripted","version":"0"}
                    }}));
                }
                "tools/list" => {
                    let mut tools = vec![
                        json!({"name":"fixture_echo","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":true}}),
                        json!({"name":"fixture_sse_result","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":true}}),
                        json!({"name":"hang","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":true}}),
                        json!({"name":"add_tool","inputSchema":{"type":"object"}}),
                    ];
                    if added.load(Ordering::SeqCst) {
                        tools.push(json!({"name":"added_tool","inputSchema":{"type":"object"}}));
                    }
                    out.push(json!({"jsonrpc":"2.0","id":id,"result":{"tools":tools}}));
                }
                "tools/call" => {
                    let name = msg.pointer("/params/name").and_then(|v| v.as_str());
                    out.push(json!({"jsonrpc":"2.0","method":"notifications/message",
                        "params":{"level":"info","data":"working"}}));
                    out.push(json!({"jsonrpc":"2.0","id":"srv-ping-1","method":"ping"}));
                    match name {
                        Some("hang") => {}
                        Some("add_tool") => {
                            added.store(true, Ordering::SeqCst);
                            out.push(json!({"jsonrpc":"2.0","method":"notifications/tools/list_changed"}));
                            out.push(json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":"added"}]}}));
                        }
                        Some("fixture_sse_result") => {
                            let inject = msg
                                .pointer("/params/arguments/inject")
                                .cloned()
                                .unwrap_or_else(|| json!({}));
                            let mut result = inject;
                            if let Value::Object(ref mut map) = result
                                && !map.contains_key("content")
                            {
                                let text = map.get("text").and_then(|v| v.as_str()).unwrap_or("");
                                map.insert(
                                    "content".into(),
                                    json!([{"type": "text", "text": text}]),
                                );
                            }
                            out.push(json!({"jsonrpc":"2.0","id":id,"result": result}));
                        }
                        _ => {
                            let echoed = msg
                                .pointer("/params/arguments/message")
                                .cloned()
                                .unwrap_or(Value::Null);
                            out.push(json!({"jsonrpc":"2.0","id":id,"result":{
                                "content":[{"type":"text","text":echoed}]
                            }}));
                        }
                    }
                }
                "ping" => out.push(json!({"jsonrpc":"2.0","id":id,"result":{}})),
                _ => {}
            }
            for message in out {
                let mut bytes = serde_json::to_vec(&message).expect("json");
                bytes.push(b'\n');
                if write.write_all(&bytes).await.is_err() {
                    return;
                }
            }
        }
    }

    /// In-process MCP client backed by [`scripted_stdio_server`].
    pub fn connect_scripted_mcp_transport(
        max_chars: usize,
        call_timeout: Duration,
    ) -> McpTransportClient {
        connect_scripted_mcp_transport_with_approved(max_chars, call_timeout, None)
    }

    /// Like [`connect_scripted_mcp_transport`] with an explicit `tools` approval list.
    pub fn connect_scripted_mcp_transport_with_approved(
        max_chars: usize,
        call_timeout: Duration,
        approved_tools: Option<Vec<String>>,
    ) -> McpTransportClient {
        let settings = McpClientSettings {
            call_timeout: McpCallTimeout::new(call_timeout),
            tool_result_max_chars: max_chars,
            ..McpClientSettings::default()
        };
        McpTransportClient::build(settings, move || async move {
            let (client_io, server_io) = tokio::io::duplex(8 * 1024 * 1024);
            tokio::spawn(scripted_stdio_server(server_io));
            let (read, write) = tokio::io::split(client_io);
            (
                vec![
                    serve_transport("scripted".into(), (read, write), None, None, approved_tools)
                        .await
                        .expect("scripted transport"),
                ],
                Vec::new(),
            )
        })
        .expect("build scripted client")
    }

    pub fn connect_scripted_mcp_transport_default_timeout(max_chars: usize) -> McpTransportClient {
        connect_scripted_mcp_transport(max_chars, Duration::from_secs(60))
    }

    pub fn connect_mock_browser_mcp_transport(
        tools: Value,
        replies: Vec<Value>,
    ) -> (
        McpTransportClient,
        std::sync::Arc<std::sync::Mutex<Vec<Value>>>,
    ) {
        let recorded = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded_srv = std::sync::Arc::clone(&recorded);
        let reply_queue = std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::VecDeque::from(replies),
        ));
        let settings = McpClientSettings {
            call_timeout: McpCallTimeout::new(Duration::from_secs(30)),
            tool_result_max_chars: 48_000,
            ..McpClientSettings::default()
        };
        let client = McpTransportClient::build(settings, move || async move {
            let (client_io, server_io) = tokio::io::duplex(8 * 1024 * 1024);
            tokio::spawn(async move {
                let (read, mut write) = tokio::io::split(server_io);
                let mut lines = BufReader::new(read).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let Ok(msg) = serde_json::from_str::<Value>(&line) else {
                        continue;
                    };
                    let Some(method) = msg.get("method").and_then(|m| m.as_str()) else {
                        continue;
                    };
                    let id = msg.get("id").cloned();
                    let reply = match method {
                        "initialize" => Some(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "protocolVersion": "2025-03-26",
                                "capabilities": { "tools": {} },
                                "serverInfo": { "name": "browser", "version": "0" }
                            }
                        })),
                        "tools/list" => Some(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": { "tools": tools }
                        })),
                        "tools/call" => {
                            let name = msg.pointer("/params/name").and_then(|v| v.as_str());
                            if name == Some("browser_tabs") {
                                Some(json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": {
                                        "content": [{ "type": "text", "text": "### Result\n- 0: (current) [Blank](about:blank)" }]
                                    }
                                }))
                            } else {
                                if let Some(params) = msg.get("params").cloned()
                                    && let Ok(mut guard) = recorded_srv.lock()
                                {
                                    guard.push(params);
                                }
                                let next_res = reply_queue
                                    .lock()
                                    .ok()
                                    .and_then(|mut q| q.pop_front())
                                    .unwrap_or_else(|| json!({
                                        "content": [{ "type": "text", "text": "ok" }]
                                    }));
                                Some(json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": next_res
                                }))
                            }
                        }
                        "ping" => Some(json!({ "jsonrpc": "2.0", "id": id, "result": {} })),
                        _ => None,
                    };
                    if let Some(resp) = reply
                        && let Ok(mut bytes) = serde_json::to_vec(&resp)
                    {
                        bytes.push(b'\n');
                        if write.write_all(&bytes).await.is_err() {
                            return;
                        }
                    }
                }
            });
            let (read, write) = tokio::io::split(client_io);
            (
                vec![
                    serve_transport("browser".into(), (read, write), None, None, None)
                        .await
                        .expect("mock browser transport"),
                ],
                Vec::new(),
            )
        })
        .expect("build mock browser client");
        (client, recorded)
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;
    use krewos_events::RuntimeEvent;
    use serde_json::json;

    fn tool(name: &str) -> Tool {
        let Value::Object(schema) = json!({ "type": "object" }) else {
            unreachable!("literal is an object")
        };
        Tool::new(name.to_string(), "test tool", schema)
    }

    #[test]
    fn settings_from_lookup_reads_timeouts_and_keeps_defaults() {
        let settings = McpClientSettings::from_lookup(|key| match key {
            KREWOS_MCP_CONNECT_TIMEOUT_SECS_ENV => Some(" 15 ".into()),
            KREWOS_MCP_CALL_TIMEOUT_SECS_ENV => Some("7".into()),
            _ => None,
        });
        assert_eq!(settings.connect_timeout.get(), Duration::from_secs(15));
        assert_eq!(settings.call_timeout.get(), Duration::from_secs(7));

        let fallback = McpClientSettings::from_lookup(|key| match key {
            KREWOS_MCP_CONNECT_TIMEOUT_SECS_ENV => Some("0".into()),
            KREWOS_MCP_CALL_TIMEOUT_SECS_ENV => Some("soon".into()),
            _ => None,
        });
        assert_eq!(fallback, McpClientSettings::default());
        assert_eq!(fallback.connect_timeout, McpConnectTimeout::DEFAULT);
        assert_eq!(fallback.call_timeout, McpCallTimeout::DEFAULT);
    }

    #[test]
    fn tool_name_llm_safety() {
        assert!(tool_name_is_llm_safe("brave_llm_context"));
        assert!(tool_name_is_llm_safe("a-b_C9"));
        assert!(!tool_name_is_llm_safe(""));
        assert!(!tool_name_is_llm_safe("ns.tool"));
        assert!(!tool_name_is_llm_safe("with space"));
        assert!(!tool_name_is_llm_safe(&"x".repeat(65)));
        assert!(tool_name_is_llm_safe(&"x".repeat(64)));
    }

    #[test]
    fn build_catalog_keeps_first_server_and_reports_skips() {
        let servers = vec![
            ("alpha", vec![tool("clock"), tool("bad.name")]),
            ("beta", vec![tool("clock"), tool("only_beta")]),
        ];
        let (entries, skips) = build_catalog(&servers);
        let routed: Vec<(usize, &str)> = entries
            .iter()
            .map(|e| (e.server_index, e.tool.name.as_ref()))
            .collect();
        assert_eq!(routed, vec![(0, "clock"), (1, "only_beta")]);
        assert_eq!(
            skips,
            vec![
                CatalogSkip::InvalidName {
                    server: "alpha".into(),
                    tool: "bad.name".into()
                },
                CatalogSkip::Duplicate {
                    server: "beta".into(),
                    tool: "clock".into(),
                    kept: "alpha".into()
                },
            ]
        );
    }

    #[cfg(unix)]
    static TEST_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    #[cfg(unix)]
    fn unique_test_paths(label: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let seq = TEST_TEMP_SEQ.fetch_add(1, Ordering::SeqCst);
        let base =
            std::env::temp_dir().join(format!("krewos_mcp_{label}_{}_{}", std::process::id(), seq));
        let counter = base.with_extension("counter");
        let restart_log = base.with_extension("restart_log");
        let _ = std::fs::remove_file(&counter);
        let _ = std::fs::remove_file(&restart_log);
        (counter, restart_log)
    }

    #[cfg(unix)]
    fn restart_spawn_count(path: &std::path::Path) -> usize {
        std::fs::read_to_string(path)
            .map(|content| content.lines().filter(|line| !line.is_empty()).count())
            .unwrap_or(0)
    }

    #[cfg(unix)]
    fn tests_fixture_endpoint(script: &str, extra_args: &[&str]) -> McpServerEndpoint {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(script);
        let mut args = vec![path.to_string_lossy().into_owned()];
        args.extend(extra_args.iter().map(|s| (*s).to_string()));
        McpServerEndpoint::Stdio {
            command: "python3".into(),
            args,
            env: HashMap::new(),
        }
    }

    #[cfg(unix)]
    fn die_first_call_endpoint(
        counter: &std::path::Path,
        restart_log: &std::path::Path,
    ) -> McpServerEndpoint {
        tests_fixture_endpoint(
            "mcp_die_first_call_stdio.py",
            &[
                counter.to_string_lossy().as_ref(),
                restart_log.to_string_lossy().as_ref(),
            ],
        )
    }

    #[cfg(unix)]
    fn connect_single_stdio_fixture(
        endpoint: McpServerEndpoint,
    ) -> Result<McpTransportClient, McpTransportError> {
        McpTransportClient::connect_catalog(
            vec![ResolvedMcpServer {
                name: "fixture".into(),
                approved_tools: None,
                endpoint,
            }],
            McpClientSettings::default(),
        )
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stdio_concurrent_dead_server_triggers_one_restart() {
        let (counter, restart_log) = unique_test_paths("concurrent_restart");
        let _ = std::fs::write(&counter, "0");
        let client = connect_single_stdio_fixture(die_first_call_endpoint(&counter, &restart_log))
            .expect("connect die-first-call fixture");
        assert_eq!(
            restart_spawn_count(&restart_log),
            1,
            "initial connect spawns once"
        );

        let first = client
            .invoke_tool(&call("fixture_echo", json!({})), None, None)
            .await
            .expect("first invoke");
        assert!(!tool_end(&first).ok);

        let wake = client.begin_stdio_wake();
        let requests: Vec<_> = (0..8)
            .map(|i| call("fixture_echo", json!({"round": i})))
            .collect();
        let outcomes = futures::future::join_all(
            requests
                .iter()
                .map(|req| client.invoke_tool(req, None, Some(wake))),
        )
        .await;
        assert_eq!(
            restart_spawn_count(&restart_log),
            2,
            "concurrent callers must share a single stdio restart spawn"
        );
        for outcome in outcomes {
            let outcome = outcome.expect("invoke");
            assert!(
                tool_end(&outcome).ok,
                "call after shared restart should succeed"
            );
        }
        let _ = std::fs::remove_file(counter);
        let _ = std::fs::remove_file(restart_log);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stdio_restart_survives_the_caller_runtime_shutting_down() {
        let (counter, restart_log) = unique_test_paths("restart_caller_runtime");
        let _ = std::fs::write(&counter, "0");
        let client = connect_single_stdio_fixture(die_first_call_endpoint(&counter, &restart_log))
            .expect("connect");
        let first = client
            .invoke_tool(&call("fixture_echo", json!({})), None, None)
            .await
            .expect("first invoke");
        assert!(!tool_end(&first).ok);

        let wake = client.begin_stdio_wake();
        // The restart is triggered from a short-lived runtime that is dropped right after.
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let caller = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("caller runtime");
                let restarted = caller
                    .block_on(client.invoke_tool(
                        &call("fixture_echo", json!({})),
                        None,
                        Some(wake),
                    ))
                    .expect("restart invoke");
                assert!(tool_end(&restarted).ok);
            });
        });

        let after_wake = client.begin_stdio_wake();
        let after = client
            .invoke_tool(&call("fixture_echo", json!({})), None, Some(after_wake))
            .await
            .expect("invoke after caller runtime dropped");
        assert!(
            tool_end(&after).ok,
            "restarted service must live on the MCP runtime, not the caller's"
        );
        assert_eq!(restart_spawn_count(&restart_log), 2);
        let _ = std::fs::remove_file(counter);
        let _ = std::fs::remove_file(restart_log);
    }

    #[cfg(unix)]
    fn process_is_gone(pid: i32) -> bool {
        match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Err(_) => true,
            Ok(stat) => stat
                .rsplit_once(')')
                .is_some_and(|(_, rest)| rest.trim_start().starts_with('Z')),
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stdio_failed_reconnect_kills_new_process_group_and_clears_it() {
        let (pid_file, _) = unique_test_paths("hung_reconnect");
        let _ = std::fs::remove_file(&pid_file);
        // Never answers initialize; leaves a grandchild in the same process group.
        let script = format!("sleep 60 & echo $! > {}; exec sleep 61", pid_file.display());
        let process_group = Arc::new(std::sync::Mutex::new(None));
        let tools: ToolCache = Arc::new(RwLock::new(Vec::new()));
        let result = spawn_and_handshake_stdio(
            "hung",
            "sh",
            &["-c".to_string(), script],
            &HashMap::new(),
            &tools,
            &process_group,
            Duration::from_secs(1),
        )
        .await;
        assert!(result.is_err(), "hung initialize must fail");
        assert!(
            process_group
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_none(),
            "failed reconnect must not leave a pgid recorded"
        );
        let grandchild: i32 = std::fs::read_to_string(&pid_file)
            .expect("pid file")
            .trim()
            .parse()
            .expect("pid");
        let deadline = std::time::Instant::now() + STDIO_KILL_GRACE + Duration::from_secs(3);
        while !process_is_gone(grandchild) && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(
            process_is_gone(grandchild),
            "process group of the failed child must be terminated"
        );
        let _ = std::fs::remove_file(pid_file);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stdio_restart_failure_counter_resets_after_successful_call() {
        let (counter, restart_log) = unique_test_paths("failure_counter_reset");
        let _ = std::fs::write(&counter, "0");
        let client = connect_single_stdio_fixture(die_first_call_endpoint(&counter, &restart_log))
            .expect("connect");

        let wake1 = client.begin_stdio_wake();
        let _ = client
            .invoke_tool(&call("fixture_echo", json!({})), None, Some(wake1))
            .await
            .expect("dies");
        let ok = client
            .invoke_tool(&call("fixture_echo", json!({})), None, Some(wake1))
            .await
            .expect("restart + ok");
        assert!(tool_end(&ok).ok);
        assert_eq!(restart_spawn_count(&restart_log), 2);

        let wake2 = client.begin_stdio_wake();
        let _ = std::fs::write(&counter, "0");
        let _ = client
            .invoke_tool(&call("fixture_echo", json!({})), None, Some(wake2))
            .await
            .expect("dies again");
        let ok2 = client
            .invoke_tool(&call("fixture_echo", json!({})), None, Some(wake2))
            .await
            .expect("second restart");
        assert!(tool_end(&ok2).ok);
        assert_eq!(
            restart_spawn_count(&restart_log),
            3,
            "failure counter reset should allow another restart after a successful call"
        );
        let _ = std::fs::remove_file(counter);
        let _ = std::fs::remove_file(restart_log);
    }

    #[cfg(unix)]
    fn generational_always_fail_client(
        counter: &std::path::Path,
        restart_log: &std::path::Path,
        settings: McpClientSettings,
    ) -> McpTransportClient {
        let counter_s = counter.to_string_lossy();
        let restart_s = restart_log.to_string_lossy();
        McpTransportClient::connect_catalog(
            vec![ResolvedMcpServer {
                approved_tools: None,
                name: "generational".into(),
                endpoint: tests_fixture_endpoint(
                    "mcp_stdio_generational_exit_stdio.py",
                    &[counter_s.as_ref(), "1", restart_s.as_ref()],
                ),
            }],
            settings,
        )
        .expect("connect generational fixture")
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stdio_restart_one_spawn_per_wake_then_abandon_on_fourth_wake() {
        let (counter, restart_log) = unique_test_paths("four_wake_abandon");
        let _ = std::fs::remove_file(&counter);
        let client =
            generational_always_fail_client(&counter, &restart_log, McpClientSettings::default());
        assert_eq!(
            restart_spawn_count(&restart_log),
            1,
            "initial connect spawns once"
        );

        for turn in 0..4u32 {
            let wake = client.begin_stdio_wake();
            let spawns_before = restart_spawn_count(&restart_log);

            let first = client
                .invoke_tool(
                    &call("fixture_echo", json!({"turn": turn, "n": 1})),
                    None,
                    Some(wake),
                )
                .await
                .expect("first call in wake");
            let _ = first;

            let second = client
                .invoke_tool(
                    &call("fixture_echo", json!({"turn": turn, "n": 2})),
                    None,
                    Some(wake),
                )
                .await
                .expect("second call in wake");
            let second_end = tool_end(&second);

            let spawns_after = restart_spawn_count(&restart_log);
            let spawn_delta = spawns_after - spawns_before;
            if turn < 3 {
                assert_eq!(
                    spawn_delta, 1,
                    "wake {turn} should trigger exactly one stdio respawn"
                );
            } else {
                assert_eq!(
                    spawn_delta, 0,
                    "abandoned server must not spawn on wake {turn}"
                );
                assert_eq!(
                    second_end.result.get("error"),
                    Some(&json!("mcp_server_abandoned"))
                );
            }
        }

        let _ = std::fs::remove_file(counter);
        let _ = std::fs::remove_file(restart_log);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stdio_abandon_detail_reports_configured_failure_threshold() {
        let (counter, restart_log) = unique_test_paths("abandon_detail_threshold");
        let _ = std::fs::remove_file(&counter);
        let client = generational_always_fail_client(
            &counter,
            &restart_log,
            McpClientSettings::default().with_stdio_restart_abandon_after_failures(2),
        );

        let mut last_end = None;
        for turn in 0..3u32 {
            let wake = client.begin_stdio_wake();
            for n in 1..=2 {
                let outcome = client
                    .invoke_tool(
                        &call("fixture_echo", json!({"turn": turn, "n": n})),
                        None,
                        Some(wake),
                    )
                    .await
                    .expect("call in wake");
                last_end = Some(tool_end(&outcome).clone());
            }
        }
        let last_end = last_end.expect("tool.end");
        assert_eq!(
            last_end.result.get("error"),
            Some(&json!("mcp_server_abandoned"))
        );
        let detail = last_end.result["detail"].as_str().unwrap_or_default();
        assert!(
            detail.contains("failed to restart 2 times"),
            "detail must use the configured threshold: {detail}"
        );

        let _ = std::fs::remove_file(counter);
        let _ = std::fs::remove_file(restart_log);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stdio_none_wake_on_dead_server_never_spawns_or_counts_failures() {
        let (counter, restart_log) = unique_test_paths("none_wake_dead");
        let _ = std::fs::remove_file(&counter);
        let client =
            generational_always_fail_client(&counter, &restart_log, McpClientSettings::default());
        let prime_wake = client.begin_stdio_wake();
        let _ = client
            .invoke_tool(&call("fixture_echo", json!({})), None, Some(prime_wake))
            .await
            .expect("prime call kills transport");
        let _ = client
            .invoke_tool(&call("fixture_echo", json!({})), None, Some(prime_wake))
            .await
            .expect("prime wake consumes one failed restart");
        let spawns_before = restart_spawn_count(&restart_log);

        for round in 0..5 {
            let outcome = client
                .invoke_tool(&call("fixture_echo", json!({ "round": round })), None, None)
                .await
                .expect("invoke without wake token");
            assert_eq!(
                tool_end(&outcome).result.get("detail"),
                Some(&json!("mcp_server_unavailable")),
                "dead server without wake token must fail fast"
            );
        }
        assert_eq!(
            restart_spawn_count(&restart_log),
            spawns_before,
            "None wake must not spawn on a dead server"
        );

        let check_wake = client.begin_stdio_wake();
        let outcome = client
            .invoke_tool(&call("fixture_echo", json!({})), None, Some(check_wake))
            .await
            .expect("wake after None loop");
        assert_ne!(
            tool_end(&outcome).result.get("error"),
            Some(&json!("mcp_server_abandoned")),
            "None invokes must not advance abandonment"
        );

        let _ = std::fs::remove_file(counter);
        let _ = std::fs::remove_file(restart_log);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stdio_interleaved_wake_tokens_a_b_a_spawn_twice() {
        let (counter, restart_log) = unique_test_paths("wake_a_b_a");
        let _ = std::fs::remove_file(&counter);
        let client =
            generational_always_fail_client(&counter, &restart_log, McpClientSettings::default());
        let wake_kill = client.begin_stdio_wake();
        let _ = client
            .invoke_tool(&call("fixture_echo", json!({})), None, Some(wake_kill))
            .await
            .expect("kill transport");
        let spawns_before = restart_spawn_count(&restart_log);

        let wake_a = client.begin_stdio_wake();
        let wake_b = client.begin_stdio_wake();

        let _ = client
            .invoke_tool(
                &call("fixture_echo", json!({"step": "A1"})),
                None,
                Some(wake_a),
            )
            .await
            .expect("A first");
        let after_a1 = restart_spawn_count(&restart_log);
        assert_eq!(after_a1, spawns_before + 1);

        let _ = client
            .invoke_tool(
                &call("fixture_echo", json!({"step": "B"})),
                None,
                Some(wake_b),
            )
            .await
            .expect("B");
        assert_eq!(restart_spawn_count(&restart_log), after_a1 + 1);

        let third = client
            .invoke_tool(
                &call("fixture_echo", json!({"step": "A2"})),
                None,
                Some(wake_a),
            )
            .await
            .expect("A second");
        assert_eq!(
            tool_end(&third).result.get("detail"),
            Some(&json!("mcp_server_unavailable"))
        );
        assert_eq!(
            restart_spawn_count(&restart_log),
            after_a1 + 1,
            "second call with wake A must not spawn again"
        );

        let _ = std::fs::remove_file(counter);
        let _ = std::fs::remove_file(restart_log);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stdio_evicted_wake_tokens_never_respawn() {
        let (counter, restart_log) = unique_test_paths("evicted_watermark");
        let _ = std::fs::remove_file(&counter);
        let client = generational_always_fail_client(
            &counter,
            &restart_log,
            McpClientSettings::default()
                .with_stdio_restart_wake_attempt_history(4)
                .with_stdio_restart_abandon_after_failures(100),
        );
        let wake_kill = client.begin_stdio_wake();
        let _ = client
            .invoke_tool(&call("fixture_echo", json!({})), None, Some(wake_kill))
            .await
            .expect("kill transport");
        let spawns_before_distinct = restart_spawn_count(&restart_log);

        let mut tokens = Vec::with_capacity(20);
        for round in 0..20 {
            let wake = client.begin_stdio_wake();
            tokens.push(wake);
            let _ = client
                .invoke_tool(
                    &call("fixture_echo", json!({ "round": round })),
                    None,
                    Some(wake),
                )
                .await
                .expect("distinct wake restart attempt");
        }
        let spawns_after_distinct = restart_spawn_count(&restart_log);
        assert_eq!(
            spawns_after_distinct - spawns_before_distinct,
            20,
            "each distinct wake token may spawn at most once"
        );

        let spawns_before_retry = spawns_after_distinct;
        for (round, wake) in tokens.iter().enumerate() {
            let outcome = client
                .invoke_tool(
                    &call("fixture_echo", json!({ "retry": round })),
                    None,
                    Some(*wake),
                )
                .await
                .expect("retry evicted wake");
            assert_eq!(
                tool_end(&outcome).result.get("detail"),
                Some(&json!("mcp_server_unavailable"))
            );
        }
        assert_eq!(
            restart_spawn_count(&restart_log),
            spawns_before_retry,
            "retries after eviction must not spawn again"
        );

        let _ = std::fs::remove_file(counter);
        let _ = std::fs::remove_file(restart_log);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stdio_restart_second_call_in_wake_does_not_spawn_again() {
        let (counter, restart_log) = unique_test_paths("one_spawn_per_wake");
        let _ = std::fs::remove_file(&counter);
        let client =
            generational_always_fail_client(&counter, &restart_log, McpClientSettings::default());
        let wake = client.begin_stdio_wake();

        let _ = client
            .invoke_tool(&call("fixture_echo", json!({})), None, Some(wake))
            .await
            .expect("first call kills transport");
        let spawns_after_first = restart_spawn_count(&restart_log);

        let second = client
            .invoke_tool(&call("fixture_echo", json!({})), None, Some(wake))
            .await
            .expect("second call triggers restart");
        assert_eq!(
            tool_end(&second).result.get("detail"),
            Some(&json!("mcp_server_unavailable"))
        );
        assert_eq!(
            restart_spawn_count(&restart_log),
            spawns_after_first + 1,
            "only the first restart attempt in a wake may spawn"
        );

        let spawns_before_third = restart_spawn_count(&restart_log);
        let third = client
            .invoke_tool(&call("fixture_echo", json!({})), None, Some(wake))
            .await
            .expect("third call same wake");
        assert_eq!(
            tool_end(&third).result.get("detail"),
            Some(&json!("mcp_server_unavailable"))
        );
        assert_eq!(
            restart_spawn_count(&restart_log),
            spawns_before_third,
            "second call in the same wake must not spawn again"
        );

        let _ = std::fs::remove_file(counter);
        let _ = std::fs::remove_file(restart_log);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stdio_server_that_exited_between_turns_restarts_before_the_next_call() {
        let client =
            connect_single_stdio_fixture(tests_fixture_endpoint("mcp_clock_stdio.py", &[]))
                .expect("connect");
        let first = client
            .invoke_tool(
                &call("clock", json!({})),
                None,
                Some(client.begin_stdio_wake()),
            )
            .await
            .expect("first turn");
        assert!(tool_end(&first).ok);

        // Between turns the child dies on its own (crash, OOM kill) while nobody is calling it.
        let server = &client.servers[0];
        let pid = server
            .process_group
            .lock()
            .ok()
            .and_then(|group| *group)
            .expect("stdio process group");
        let _ = nix::sys::signal::killpg(
            nix::unistd::Pid::from_raw(pid as i32),
            nix::sys::signal::Signal::SIGKILL,
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !server.service.read().await.peer().is_transport_closed()
            && std::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let next = client
            .invoke_tool(
                &call("clock", json!({})),
                None,
                Some(client.begin_stdio_wake()),
            )
            .await
            .expect("next turn");
        assert!(
            tool_end(&next).ok,
            "the first call of the next turn must not pay for the dead child: {:?}",
            tool_end(&next).result
        );
        let new_pid = server.process_group.lock().ok().and_then(|group| *group);
        assert!(
            new_pid.is_some_and(|new| new != pid),
            "a new child was spawned"
        );
    }

    #[test]
    fn mcp_call_result_is_error_reads_is_error_flag() {
        assert!(!mcp_call_result_is_error(&json!({ "content": [] })));
        assert!(mcp_call_result_is_error(&json!({ "isError": true })));
    }

    #[test]
    fn mcp_input_schema_to_openai_parameters_forwards_object_schema() {
        let schema = json!({
            "type": "object",
            "properties": {
                "country": { "type": "string", "enum": ["FR", "US"] }
            }
        });
        let params = mcp_input_schema_to_openai_parameters(&schema);
        assert_eq!(
            params.pointer("/properties/country/enum"),
            Some(&json!(["FR", "US"]))
        );
    }

    fn scripted_client(call_timeout: Duration) -> McpTransportClient {
        scripted_fixture_for_tests::connect_scripted_mcp_transport(
            MCP_TOOL_RESULT_MAX_CHARS_DEFAULT,
            call_timeout,
        )
    }

    fn scripted_client_with_max_chars(
        max_chars: usize,
        call_timeout: Duration,
    ) -> McpTransportClient {
        scripted_fixture_for_tests::connect_scripted_mcp_transport(max_chars, call_timeout)
    }

    fn call(name: &str, arguments: Value) -> ToolCallRequest {
        ToolCallRequest {
            call_id: format!("call-{name}"),
            tool_name: name.into(),
            arguments,
        }
    }

    fn tool_end(outcome: &McpInvokeOutcome) -> &ToolEnd {
        outcome
            .bus_events
            .iter()
            .find_map(|e| match e {
                RuntimeEvent::ToolEnd(end) => Some(end),
                _ => None,
            })
            .expect("tool.end")
    }

    #[tokio::test]
    async fn stdio_tolerates_notification_before_initialize_response() {
        let client = scripted_client(Duration::from_secs(5));
        assert!(client.has_tool("fixture_echo"));
    }

    #[tokio::test]
    async fn stdio_call_tolerates_logging_and_server_ping_before_result() {
        let client = scripted_client(Duration::from_secs(5));
        for round in 0..3 {
            let outcome = client
                .invoke_tool(&call("fixture_echo", json!({"message": "hi"})), None, None)
                .await
                .expect("invoke");
            let end = tool_end(&outcome);
            assert!(end.ok, "round {round}: {:?}", end.result);
            assert_eq!(end.result.get("text"), Some(&json!("hi")));
        }
    }

    #[tokio::test]
    async fn stdio_hanging_call_times_out_as_failed_tool_end() {
        let client = scripted_client(Duration::from_millis(300));
        let started = std::time::Instant::now();
        let outcome = client
            .invoke_tool(&call("hang", json!({})), None, None)
            .await
            .expect("invoke");
        assert!(started.elapsed() < Duration::from_secs(5));
        let end = tool_end(&outcome);
        assert!(!end.ok);
        assert_eq!(end.result.get("detail"), Some(&json!("timeout")));
        // The session stays usable after a timed-out call.
        let outcome = client
            .invoke_tool(
                &call("fixture_echo", json!({"message": "still here"})),
                None,
                None,
            )
            .await
            .expect("invoke");
        assert!(tool_end(&outcome).ok);
    }

    #[tokio::test]
    async fn tool_list_changed_never_exposes_unapproved_tools() {
        let client = scripted_client(Duration::from_secs(5));
        assert!(!client.has_tool("added_tool"));
        let outcome = client
            .invoke_tool(&call("add_tool", json!({})), None, None)
            .await
            .expect("invoke");
        assert!(tool_end(&outcome).ok);
        // The raw cache is refreshed by the notification...
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !read_tools(&client.servers[0].tools)
            .iter()
            .any(|tool| tool.name == "added_tool")
        {
            assert!(
                std::time::Instant::now() < deadline,
                "raw cache not refreshed after list_changed"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // ...but the approved catalog stays frozen to the initial handshake.
        assert!(!client.has_tool("added_tool"));
        assert!(client.list_tools().iter().all(|t| t.name != "added_tool"));
        let err = client
            .invoke_tool(&call("added_tool", json!({})), None, None)
            .await
            .expect_err("unapproved tool");
        assert_eq!(err, McpTransportError::ToolNotFound("added_tool".into()));
        assert!(client.has_tool("fixture_echo"));
    }

    #[tokio::test]
    async fn explicit_approved_tools_filter_the_catalog() {
        let client = scripted_fixture_for_tests::connect_scripted_mcp_transport_with_approved(
            MCP_TOOL_RESULT_MAX_CHARS_DEFAULT,
            Duration::from_secs(5),
            Some(vec!["fixture_echo".into(), "not_advertised".into()]),
        );
        assert!(client.has_tool("fixture_echo"));
        assert!(!client.has_tool("hang"), "advertised but not approved");
        assert!(
            !client.has_tool("not_advertised"),
            "approved but not advertised"
        );
        let names: Vec<String> = client.list_tools().into_iter().map(|t| t.name).collect();
        assert_eq!(names, vec!["fixture_echo".to_string()]);
        let err = client
            .invoke_tool(&call("hang", json!({})), None, None)
            .await
            .expect_err("unapproved");
        assert_eq!(err, McpTransportError::ToolNotFound("hang".into()));
    }

    #[tokio::test]
    async fn unknown_tool_is_not_found_without_bus_events() {
        let client = scripted_client(Duration::from_secs(5));
        let err = client
            .invoke_tool(&call("nope", json!({})), None, None)
            .await
            .expect_err("unknown tool");
        assert_eq!(err, McpTransportError::ToolNotFound("nope".into()));
    }

    #[test]
    fn cap_tool_result_for_sse_small_output_is_not_marked_truncated() {
        let payload = cap_tool_result_for_sse(
            json!({
                "mcp": {"content": [{"type": "text", "text": "ignored"}]},
                "text": "hi",
                "to_agent_id": "fixture-peer-target"
            }),
            MCP_TOOL_RESULT_MAX_CHARS_DEFAULT,
        );
        assert_eq!(payload.get("text"), Some(&json!("hi")));
        assert_eq!(
            payload.get("to_agent_id"),
            Some(&json!("fixture-peer-target"))
        );
        assert!(payload.get("mcp").is_none());
        assert!(payload.get("truncated").is_none());
        assert!(payload.get("original_chars").is_none());
    }

    #[test]
    fn cap_tool_result_for_sse_caps_multimegabyte_text_once_on_the_wire() {
        let marker = "BEGIN_HUGE_MCP_TOOL_OUTPUT";
        let huge = format!("{marker}{}", "x".repeat(5 * 1024 * 1024));
        let original_chars = huge.chars().count();
        let payload = cap_tool_result_for_sse(
            json!({
                "mcp": {"content": [{"type": "text", "text": huge}]},
                "text": huge,
                "to_agent_id": "fixture-peer-target"
            }),
            MCP_TOOL_RESULT_MAX_CHARS_DEFAULT,
        );
        assert_eq!(payload.get("truncated"), Some(&json!(true)));
        assert_eq!(payload.get("original_chars"), Some(&json!(original_chars)));
        assert_eq!(
            payload.get("to_agent_id"),
            Some(&json!("fixture-peer-target"))
        );
        assert_eq!(
            payload
                .get("text")
                .and_then(|v| v.as_str())
                .expect("text")
                .chars()
                .count(),
            MCP_TOOL_RESULT_MAX_CHARS_DEFAULT
        );
        let wire = serde_json::to_string(&payload).expect("serialize tool.end result");
        assert!(
            wire.len() <= sse_result_wire_budget(MCP_TOOL_RESULT_MAX_CHARS_DEFAULT),
            "serialized tool.end must stay within the SSE budget, got {} bytes",
            wire.len()
        );
        assert_eq!(
            wire.matches(marker).count(),
            1,
            "tool output must appear only once in the serialized event"
        );
    }

    fn assert_sse_result_within_budget(result: &Value, max_chars: usize) {
        let budget = sse_result_wire_budget(max_chars);
        let wire = serde_json::to_string(result).expect("serialize");
        assert!(
            wire.len() <= budget,
            "SSE result must be <= {} bytes, got {}",
            budget,
            wire.len()
        );
    }

    #[test]
    fn cap_tool_result_non_object_json_values_stay_within_budget() {
        let max_chars = 1000;
        let huge = "x".repeat(50 * 1024);
        for value in [
            Value::String(huge.clone()),
            json!([1, 2, "three".repeat(1000)]),
            Value::Null,
        ] {
            let payload = cap_tool_result_for_sse(value, max_chars);
            assert_sse_result_within_budget(&payload, max_chars);
        }
    }

    #[test]
    fn cap_tool_result_many_long_scalar_keys_still_reserve_text_budget() {
        let max_chars = 1000;
        let budget = sse_result_wire_budget(max_chars);
        let mut map = serde_json::Map::new();
        for i in 0..50 {
            map.insert(format!("scalar_{i:02}_{}", "a".repeat(72)), json!(i));
        }
        map.insert("text".into(), json!("T".repeat(max_chars)));
        let payload = cap_tool_result_for_sse(Value::Object(map), max_chars);
        assert_sse_result_within_budget(&payload, max_chars);
        let text = payload.get("text").and_then(|v| v.as_str()).unwrap_or("");
        assert!(
            text.len() >= budget / 2,
            "text should keep at least half the wire budget, got {} of {}",
            text.len(),
            budget
        );
    }

    #[test]
    fn cap_tool_result_utf8_safe_cuts_with_accents_emojis_and_escapes() {
        let max = 240;
        let accent_tail = "é".repeat(120);
        let emoji_tail = "🎉".repeat(80);
        let nasty = format!("\"\\\\\n\r\t{accent_tail}😀{emoji_tail}");
        let payload = cap_tool_result_for_sse(
            json!({
                "text": nasty,
                "to_agent_id": "café-peer",
                "payload": "z".repeat(40_000),
            }),
            max,
        );
        let text = payload.get("text").and_then(|v| v.as_str()).expect("text");
        assert!(text.is_char_boundary(text.len()));
        assert!(std::str::from_utf8(text.as_bytes()).is_ok());
        if let Some(preview) = payload.get("_sse_preview").and_then(|v| v.as_str()) {
            assert!(preview.is_char_boundary(preview.len()));
            assert!(std::str::from_utf8(preview.as_bytes()).is_ok());
        }
        assert!(payload.get("_omitted_keys").is_some() || payload.get("_omitted_count").is_some());
        assert_eq!(payload.get("to_agent_id"), Some(&json!("café-peer")));
        assert_sse_result_within_budget(&payload, max);
    }

    #[test]
    fn cap_tool_result_collapses_oversized_to_agent_id_keeps_uuid() {
        let max = MCP_TOOL_RESULT_MAX_CHARS_DEFAULT;
        let huge_id = "a".repeat(100 * 1024);
        let payload = cap_tool_result_for_sse(
            json!({
                "text": "ok",
                "to_agent_id": huge_id,
            }),
            max,
        );
        assert!(payload.get("to_agent_id").is_none());
        assert_sse_result_within_budget(&payload, max);
        let lists_to_agent_id = payload
            .get("_omitted_keys")
            .and_then(|v| v.as_array())
            .is_some_and(|keys| keys.iter().any(|k| k == "to_agent_id"));
        let counts_to_agent_id = payload.get("_omitted_count").is_some();
        assert!(lists_to_agent_id || counts_to_agent_id);

        let uuid = "550e8400-e29b-41d4-a716-446655440000";
        let small = cap_tool_result_for_sse(
            json!({
                "text": "ok",
                "to_agent_id": uuid,
            }),
            max,
        );
        assert_eq!(small.get("to_agent_id"), Some(&json!(uuid)));
        assert!(small.get("_sse_preview").is_none());
    }

    #[test]
    fn cap_tool_result_for_sse_replaces_huge_structured_content() {
        let huge = json!({ "rows": "z".repeat(2 * 1024 * 1024) });
        let input = json!({
            "text": "summary",
            "structuredContent": huge,
            "to_agent_id": "peer-b"
        });
        let original_wire_len = sse_cap_original_wire_len(input.clone());
        let omitted_bytes = serde_json::to_string(&json!({ "structuredContent": huge }))
            .expect("huge json")
            .len();
        let payload = cap_tool_result_for_sse(input, MCP_TOOL_RESULT_MAX_CHARS_DEFAULT);
        assert_eq!(payload.get("to_agent_id"), Some(&json!("peer-b")));
        assert_eq!(payload.get("truncated"), Some(&json!(true)));
        assert_eq!(
            payload.get("original_chars"),
            Some(&json!("summary".chars().count()))
        );
        assert_eq!(
            payload.get("_original_bytes"),
            Some(&json!(original_wire_len))
        );
        if let Some(preview) = payload.get("_sse_preview").and_then(|v| v.as_str()) {
            assert!(preview.len() < omitted_bytes);
        } else {
            assert!(
                payload.get("_omitted_keys").is_some() || payload.get("_omitted_count").is_some()
            );
        }
        assert_eq!(payload.get("_omitted_bytes"), Some(&json!(omitted_bytes)));
        assert_sse_result_within_budget(&payload, MCP_TOOL_RESULT_MAX_CHARS_DEFAULT);
    }

    fn sse_grid_uuid() -> &'static str {
        "550e8400-e29b-41d4-a716-446655440000"
    }

    fn sse_budget_grid_inputs(max_chars: usize) -> Vec<(String, Value)> {
        let uuid = sse_grid_uuid();
        let mut thousand_small = serde_json::Map::new();
        for i in 0..1000 {
            thousand_small.insert(format!("k{i}"), json!(i));
        }
        thousand_small.insert("to_agent_id".into(), json!(uuid));
        thousand_small.insert("text".into(), json!("ok"));

        let mut hundred_medium = serde_json::Map::new();
        for i in 0..100 {
            hundred_medium.insert(format!("field_{i}"), Value::String("x".repeat(500)));
        }
        hundred_medium.insert("to_agent_id".into(), json!(uuid));
        hundred_medium.insert("text".into(), json!("ok"));

        let mut ten_nested = serde_json::Map::new();
        for i in 0..10 {
            ten_nested.insert(
                format!("nested_{i}"),
                json!({ "inner": "n".repeat(4000), "list": [1, 2, 3] }),
            );
        }
        ten_nested.insert("to_agent_id".into(), json!(uuid));
        ten_nested.insert("text".into(), json!("summary"));

        let text = "t".repeat(max_chars.saturating_add(4000));
        let huge_mix = json!({
            "text": text,
            "structuredContent": { "block": "s".repeat(12_000) },
            "content": [{ "type": "text", "text": "c".repeat(12_000) }],
            "to_agent_id": uuid,
        });

        let accent_tail = "é".repeat(80);
        let emoji_tail = "🎉".repeat(40);
        let nasty = format!("\"\\\\\n\r\t{accent_tail}😀{emoji_tail}");
        let escape_heavy = json!({
            "text": nasty,
            "to_agent_id": uuid,
            "extra": "y".repeat(20_000),
        });

        let huge_id = json!({
            "text": "ok",
            "to_agent_id": "a".repeat(100 * 1024),
        });

        vec![
            ("huge_text_structured_and_content".into(), huge_mix),
            (
                "thousand_small_fields".into(),
                Value::Object(thousand_small),
            ),
            (
                "hundred_medium_fields".into(),
                Value::Object(hundred_medium),
            ),
            ("ten_nested_large_fields".into(), Value::Object(ten_nested)),
            ("huge_to_agent_id".into(), huge_id),
            ("escape_heavy_at_cut".into(), escape_heavy),
        ]
    }

    async fn invoke_fixture_sse_capped(
        client: &McpTransportClient,
        inject: Value,
        call_id: &str,
        max_chars: usize,
    ) -> (ToolEnd, ToolEnd) {
        let outcome = client
            .invoke_tool(
                &ToolCallRequest {
                    call_id: call_id.to_string(),
                    tool_name: "fixture_sse_result".into(),
                    arguments: json!({ "inject": inject }),
                },
                None,
                None,
            )
            .await
            .expect("invoke fixture_sse_result");
        let full = tool_end(&outcome).clone();
        let published = cap_tool_end_for_sse(full.clone(), max_chars);
        (published, full)
    }

    #[test]
    fn sse_result_wire_budget_uses_min_floor() {
        assert_eq!(sse_result_wire_budget(1), SSE_TOOL_RESULT_MIN_BUDGET);
        assert_eq!(sse_result_wire_budget(50), SSE_TOOL_RESULT_MIN_BUDGET);
        assert_eq!(
            sse_result_wire_budget(MCP_TOOL_RESULT_MAX_CHARS_DEFAULT),
            MCP_TOOL_RESULT_MAX_CHARS_DEFAULT * 2
        );
    }

    fn big_text_plus_structured_inject(max_chars: usize) -> Value {
        let structured = json!({ "block": "s".repeat(20_000) });
        json!({
            "text": "t".repeat(max_chars.saturating_add(8_000)),
            "structuredContent": structured,
            "to_agent_id": sse_grid_uuid(),
        })
    }

    fn wire_len_for_one_more_text_char(shell: &Value) -> usize {
        let mut trial = shell.clone();
        if let Value::Object(ref mut map) = trial {
            map.insert("text".into(), Value::String("x".into()));
        }
        serde_json::to_string(&trial)
            .map(|w| w.len())
            .unwrap_or(usize::MAX)
    }

    fn budget_allows_nonempty_text_after_minimal_fields(
        capped: &Value,
        max_chars: usize,
        omitted_bytes: usize,
        omitted_key_count: usize,
    ) -> bool {
        let budget = sse_result_wire_budget(max_chars);
        let shell = minimal_sse_result(
            omitted_bytes,
            omitted_key_count,
            budget,
            capped.get("to_agent_id"),
            capped.get("truncated") == Some(&json!(true)),
            None,
            max_chars,
            None,
        );
        wire_len_for_one_more_text_char(&shell) <= budget
    }

    #[test]
    fn cap_big_text_and_structured_keeps_substantial_text_at_8000() {
        let max_chars = 8000;
        let budget = sse_result_wire_budget(max_chars);
        let inject = big_text_plus_structured_inject(max_chars);
        let payload = cap_tool_result_for_sse(
            json!({
                "text": inject.get("text").cloned().unwrap_or_default(),
                "structuredContent": inject.get("structuredContent").cloned().unwrap_or_default(),
                "to_agent_id": inject.get("to_agent_id").cloned().unwrap_or_default(),
            }),
            max_chars,
        );
        assert_sse_result_within_budget(&payload, max_chars);
        let text = payload.get("text").and_then(|v| v.as_str()).expect("text");
        assert!(
            !text.is_empty(),
            "SSE tool.end must retain tool text when budget allows"
        );
        assert!(
            text.len() >= budget / 2,
            "at max_chars=8000 text should use most of the wire budget, got {} of {}",
            text.len(),
            budget
        );
    }

    #[tokio::test]
    async fn invoke_tool_sse_budget_grid_on_runtime_event_bus() {
        const GRID_MAX_CHARS: [usize; 6] = [1, 50, 100, 300, 1000, 8000];
        let uuid = sse_grid_uuid();

        for max_chars in GRID_MAX_CHARS {
            let client = scripted_client_with_max_chars(max_chars, Duration::from_secs(60));
            let big_combo = big_text_plus_structured_inject(max_chars);
            let big_label = "big_text_and_structured_content".to_string();
            let mut cases = sse_budget_grid_inputs(max_chars);
            cases.push((big_label, big_combo));

            for (label, inject) in cases {
                let call_id = format!("grid-{max_chars}-{label}");
                let (published, full) =
                    invoke_fixture_sse_capped(&client, inject, &call_id, max_chars).await;
                let expected = cap_tool_result_for_sse(full.result.clone(), max_chars);
                assert_eq!(
                    published.result, expected,
                    "max_chars={max_chars} case={label}"
                );
                assert_sse_result_within_budget(&published.result, max_chars);

                if label == "big_text_and_structured_content" {
                    let text = published
                        .result
                        .get("text")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let omitted_bytes = published
                        .result
                        .get("_omitted_bytes")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0) as usize;
                    let key_count = published
                        .result
                        .get("_omitted_count")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(1) as usize;
                    if budget_allows_nonempty_text_after_minimal_fields(
                        &published.result,
                        max_chars,
                        omitted_bytes,
                        key_count,
                    ) {
                        assert!(
                            !text.is_empty(),
                            "max_chars={max_chars} should keep tool text when budget allows"
                        );
                    }
                    if max_chars == 8000 {
                        let budget = sse_result_wire_budget(max_chars);
                        assert!(
                            text.len() >= budget / 2,
                            "max_chars=8000 should retain substantial text, got {} of {}",
                            text.len(),
                            budget
                        );
                    }
                }

                if expected.get("to_agent_id") == Some(&json!(uuid)) {
                    assert_eq!(
                        published.result.get("to_agent_id"),
                        Some(&json!(uuid)),
                        "max_chars={max_chars} case={label}"
                    );
                }

                if let Some(text) = published.result.get("text").and_then(|v| v.as_str()) {
                    assert!(text.is_char_boundary(text.len()));
                    assert!(std::str::from_utf8(text.as_bytes()).is_ok());
                }
                if let Some(preview) = published
                    .result
                    .get("_sse_preview")
                    .and_then(|v| v.as_str())
                {
                    assert!(preview.is_char_boundary(preview.len()));
                    assert!(std::str::from_utf8(preview.as_bytes()).is_ok());
                }
            }
        }
    }

    #[tokio::test]
    async fn invoke_tool_end_keeps_full_text_for_model_caps_sse_payload() {
        let client = scripted_client(Duration::from_secs(30));
        let huge = "y".repeat(512 * 1024);
        let outcome = client
            .invoke_tool(
                &call("fixture_echo", json!({ "message": huge })),
                None,
                None,
            )
            .await
            .expect("invoke");
        let end = tool_end(&outcome);
        assert!(end.ok);
        assert!(end.result.get("mcp").is_none());
        assert_eq!(
            end.result
                .get("text")
                .and_then(|v| v.as_str())
                .map(str::len),
            Some(huge.len()),
            "gateway/outcome must retain full tool text for the model loop"
        );
        let sse = cap_tool_end_for_sse(end.clone(), MCP_TOOL_RESULT_MAX_CHARS_DEFAULT);
        assert_eq!(sse.result.get("truncated"), Some(&json!(true)));
        assert_eq!(
            sse.result.get("original_chars"),
            Some(&json!(huge.chars().count()))
        );
        let wire = serde_json::to_string(&sse.result).expect("serialize");
        assert!(wire.len() <= sse_result_wire_budget(MCP_TOOL_RESULT_MAX_CHARS_DEFAULT));
    }

    #[tokio::test]
    async fn invoke_outcome_tool_end_is_capped_for_sse_budget() {
        let client = scripted_client(Duration::from_secs(60));
        let marker = "BEGIN_BUS_PUBLISHED_OUTPUT";
        let huge = format!("{marker}{}", "q".repeat(5 * 1024 * 1024));
        let expected_chars = huge.chars().count();

        let outcome = client
            .invoke_tool(
                &call("fixture_echo", json!({ "message": huge })),
                None,
                None,
            )
            .await
            .expect("invoke");
        let full = tool_end(&outcome).clone();
        let published = cap_tool_end_for_sse(full, MCP_TOOL_RESULT_MAX_CHARS_DEFAULT);

        assert!(published.ok);
        assert!(published.result.get("mcp").is_none());
        assert_eq!(
            published.result.get("truncated"),
            Some(&json!(true)),
            "bus payload must mark truncation"
        );
        assert_eq!(
            published.result.get("original_chars"),
            Some(&json!(expected_chars))
        );
        let wire = serde_json::to_string(&published.result).expect("serialize published result");
        assert!(
            wire.len() <= sse_result_wire_budget(MCP_TOOL_RESULT_MAX_CHARS_DEFAULT),
            "published tool.end must stay bounded, got {} bytes",
            wire.len()
        );
        assert_eq!(
            wire.matches(marker).count(),
            1,
            "tool text must appear only once on the bus"
        );
    }

    #[tokio::test]
    async fn published_tool_end_bounds_structured_content_on_runtime_event_bus() {
        let max = MCP_TOOL_RESULT_MAX_CHARS_DEFAULT;
        let client = scripted_client_with_max_chars(max, Duration::from_secs(60));
        let huge = json!({ "blob": "w".repeat(256 * 1024) });
        let inject = json!({
            "text": "ok",
            "structuredContent": huge,
            "to_agent_id": "peer-b"
        });
        let structured_wire_len = serde_json::to_string(
            &json!({ "structuredContent": inject.get("structuredContent").cloned().unwrap_or_default() }),
        )
        .expect("structured json")
        .len();

        let (published, full) =
            invoke_fixture_sse_capped(&client, inject, "call-structured", max).await;
        let expected = cap_tool_result_for_sse(full.result.clone(), max);
        assert_eq!(published.result, expected);
        assert!(
            full.result.get("structuredContent").is_some(),
            "invoke must return structured MCP fields"
        );
        assert_eq!(expected.get("truncated"), Some(&json!(true)));
        assert!(
            expected.get("_omitted_keys").is_some() || expected.get("_omitted_count").is_some()
        );
        assert_sse_result_within_budget(&published.result, max);
        assert!(
            serde_json::to_string(&published.result)
                .expect("serialize")
                .len()
                < structured_wire_len,
            "structuredContent must not be sent verbatim on the bus"
        );
    }

    #[test]
    fn cap_shell_exec_small_stderr_exit_127_not_false_truncated() {
        let stderr = "bash: big.sh: No such file or directory\n";
        let payload = cap_tool_result_for_sse(
            json!({
                "exit_code": 127,
                "stdout": "",
                "stderr": stderr,
                "timed_out": false,
                "truncated": false,
            }),
            MCP_TOOL_RESULT_MAX_CHARS_DEFAULT,
        );
        assert_eq!(payload.get("stderr"), Some(&json!(stderr)));
        assert_eq!(payload.get("exit_code"), Some(&json!(127)));
        assert_ne!(
            payload.get("truncated"),
            Some(&json!(true)),
            "small shell stderr must not be marked SSE-truncated: {payload:?}"
        );
        assert!(
            payload.get("text").is_none(),
            "shell results omit text: {payload:?}"
        );
    }

    #[test]
    fn cap_shell_exec_two_echo_lines_not_false_truncated() {
        let stdout = "line-one\nline-two\n";
        let payload = cap_tool_result_for_sse(
            json!({
                "exit_code": 0,
                "stdout": stdout,
                "stderr": "",
                "timed_out": false,
                "truncated": false,
            }),
            MCP_TOOL_RESULT_MAX_CHARS_DEFAULT,
        );
        assert_eq!(payload.get("stdout"), Some(&json!(stdout)));
        assert_ne!(
            payload.get("truncated"),
            Some(&json!(true)),
            "two short echo lines must not be marked SSE-truncated: {payload:?}"
        );
        assert!(
            payload.get("text").is_none(),
            "shell results omit text: {payload:?}"
        );
    }

    #[test]
    fn cap_shell_exec_routes_stdout_stderr_content_fields() {
        let payload = cap_tool_result_for_sse(
            json!({
                "text": "",
                "stdout": "abc",
                "stderr": "def",
                "exit_code": 0,
            }),
            MCP_TOOL_RESULT_MAX_CHARS_DEFAULT,
        );
        assert_eq!(payload.get("stdout"), Some(&json!("abc")));
        assert_eq!(payload.get("stderr"), Some(&json!("def")));
    }

    #[test]
    fn cap_shell_exec_stderr_one_kb_keeps_stderr_and_exit_code() {
        let stderr = "e".repeat(1024);
        let input = json!({
            "text": "",
            "stderr": stderr,
            "stdout": "",
            "exit_code": 3,
        });
        let payload = cap_tool_result_for_sse(input, MCP_TOOL_RESULT_MAX_CHARS_DEFAULT);
        assert_eq!(
            payload.get("stderr").and_then(|v| v.as_str()),
            Some(stderr.as_str())
        );
        assert_eq!(payload.get("exit_code"), Some(&json!(3)));
        let omitted = payload
            .get("_omitted_keys")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        assert!(
            !omitted.iter().any(|k| k == "stderr"),
            "stderr must not be evicted: {omitted:?}"
        );
        assert_sse_result_within_budget(&payload, MCP_TOOL_RESULT_MAX_CHARS_DEFAULT);
    }

    #[test]
    fn cap_shell_exec_stdout_five_kb_intact() {
        let stdout = "o".repeat(5 * 1024);
        let input = json!({
            "text": "",
            "stdout": stdout,
            "stderr": "",
            "exit_code": 0,
        });
        let payload = cap_tool_result_for_sse(input, MCP_TOOL_RESULT_MAX_CHARS_DEFAULT);
        assert_eq!(
            payload.get("stdout").and_then(|v| v.as_str()),
            Some(stdout.as_str())
        );
        assert_sse_result_within_budget(&payload, MCP_TOOL_RESULT_MAX_CHARS_DEFAULT);
    }

    #[test]
    fn cap_shell_exec_huge_stdout_stderr_utf8_safe_truncation() {
        let max_chars = MCP_TOOL_RESULT_MAX_CHARS_DEFAULT;
        let accent = "é".repeat(400);
        let emoji = "🎉".repeat(200);
        let jp = "日本語".repeat(300);
        let stdout = format!("{accent}{emoji}{jp}{}", "x".repeat(100 * 1024));
        let stderr = format!("{jp}{emoji}{accent}{}", "y".repeat(100 * 1024));
        let input = json!({
            "text": "run",
            "stdout": stdout,
            "stderr": stderr,
            "exit_code": 1,
        });
        let original_wire_len = sse_cap_original_wire_len(input.clone());
        let payload = cap_tool_result_for_sse(input, max_chars);
        assert_eq!(payload.get("truncated"), Some(&json!(true)));
        assert_eq!(
            payload.get("_original_bytes"),
            Some(&json!(original_wire_len))
        );
        assert!(
            payload.get("stdout").is_some() && payload.get("stderr").is_some(),
            "capped shell_exec must retain stdout/stderr keys: {payload:?}"
        );
        let out = payload
            .get("stdout")
            .and_then(|v| v.as_str())
            .expect("stdout field must be present on capped shell_exec result");
        let err = payload
            .get("stderr")
            .and_then(|v| v.as_str())
            .expect("stderr field must be present on capped shell_exec result");
        assert!(out.is_char_boundary(out.len()));
        assert!(err.is_char_boundary(err.len()));
        assert!(out.len() < stdout.len());
        assert!(err.len() < stderr.len());
        assert_eq!(payload.get("exit_code"), Some(&json!(1)));
        assert_sse_result_within_budget(&payload, max_chars);
    }

    fn assert_cut_metadata_matches_original(input: &Value, payload: &Value, max_chars: usize) {
        assert_sse_result_within_budget(payload, max_chars);
        assert_eq!(payload.get("truncated"), Some(&json!(true)));
        let original_wire_len = sse_cap_original_wire_len(input.clone());
        assert_eq!(
            payload.get("_original_bytes"),
            Some(&json!(original_wire_len)),
            "original_chars={:?} _original_bytes={:?} expected_wire={}",
            payload.get("original_chars"),
            payload.get("_original_bytes"),
            original_wire_len
        );
        let normalized = normalize_tool_result_for_sse_cap(input.clone());
        let expected_chars = normalized
            .get("text")
            .and_then(|v| v.as_str())
            .map(|t| t.chars().count())
            .unwrap_or_else(|| {
                serde_json::to_string(&Value::Object(normalized))
                    .map(|wire| wire.chars().count())
                    .unwrap_or(0)
            });
        assert_eq!(payload.get("original_chars"), Some(&json!(expected_chars)));
    }

    #[test]
    fn cap_cut_metadata_for_five_live_result_shapes() {
        let max_chars = 8000;
        let huge_text = "H".repeat(120_000);
        let huge_structured = json!({ "block": "s".repeat(80_000) });
        let cases: Vec<(&str, Value)> = vec![
            (
                "huge_text_and_structured",
                json!({
                    "text": huge_text,
                    "structuredContent": huge_structured,
                }),
            ),
            ("plain_string", Value::String("p".repeat(50 * 1024))),
            ("array_value", json!([1, 2, "three".repeat(50 * 1024)])),
            (
                "null_structured_fifty_kb_text",
                json!({
                    "text": "t".repeat(50 * 1024),
                    "structuredContent": Value::Null,
                }),
            ),
            (
                "text_only_fifty_kb",
                json!({ "text": "u".repeat(50 * 1024) }),
            ),
        ];
        for (label, input) in cases {
            let payload = cap_tool_result_for_sse(input.clone(), max_chars);
            assert_cut_metadata_matches_original(&input, &payload, max_chars);
            if input.get("text").and_then(|v| v.as_str()).is_some() {
                assert!(
                    !payload
                        .get("text")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .is_empty(),
                    "case {label} must keep non-empty text when present"
                );
            }
        }
    }
}
