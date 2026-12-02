//! Server-side settings for production `cargo run` (env today; UI persistence later).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::api_state::RuntimeApiState;
use crate::mcp_config::{MCP_CONFIG_FILE_NAME, McpConfigError, parse_mcp_config};
use crate::mcp_transport::{McpClientSettings, McpTransportClient};
use crate::openai_compat::{
    LLM_DREAM_MAX_RETRIES, LLM_MAX_RETRIES_DEFAULT, LLM_MAX_RETRIES_MAX, OpenAiCompatConfig,
    ReasoningEffort, WireApi,
};
use crate::shell_exec::{ShellExecConfig, ShellExecConfigError};
use crate::store::{SqliteStore, StoreError};
use crate::tool_bus::RuntimeEventBus;
use crate::turn_limits::{TurnLimits, TurnLimitsError};

/// OpenAI-compatible API origin **with** `/v1`, no trailing slash.
pub const KREWOS_LLM_BASE_URL_ENV: &str = "KREWOS_LLM_BASE_URL";
/// Bearer token for `POST …/chat/completions` (server-side only).
pub const KREWOS_LLM_API_KEY_ENV: &str = "KREWOS_LLM_API_KEY";
/// Free-form chat model id for outbound completions; unset or blank = [`DEFAULT_LLM_MODEL`].
pub const KREWOS_LLM_MODEL_ENV: &str = "KREWOS_LLM_MODEL";
/// Chat model id used when [`KREWOS_LLM_MODEL_ENV`] is unset or blank.
pub const DEFAULT_LLM_MODEL: &str = "gpt-6-luna";
/// Optional `reasoning_effort` sent on every completion (e.g. `none` for models that reject
/// Function tools with their default effort on `/chat/completions`). Unset = provider default.
pub const KREWOS_LLM_REASONING_EFFORT_ENV: &str = "KREWOS_LLM_REASONING_EFFORT";
/// Optional wire API: `chat_completions` (default) or `responses`. Unknown values fail closed.
pub const KREWOS_LLM_WIRE_API_ENV: &str = "KREWOS_LLM_WIRE_API";
/// Optional max retries per LLM pass (`0..=50`, default `10`). Out-of-range values fail closed.
pub const KREWOS_LLM_MAX_RETRIES_ENV: &str = "KREWOS_LLM_MAX_RETRIES";

/// Env var for the local SQLite data directory (default: repo-root `data/`).
pub const KREWOS_DATA_DIR_ENV: &str = "KREWOS_DATA_DIR";

/// Optional model for memory dreams (same endpoint and key); unset = `KREWOS_LLM_MODEL`.
pub const KREWOS_DREAM_MODEL_ENV: &str = "KREWOS_DREAM_MODEL";
/// Optional `reasoning_effort` for dreams; unset = `KREWOS_LLM_REASONING_EFFORT`.
pub const KREWOS_DREAM_REASONING_EFFORT_ENV: &str = "KREWOS_DREAM_REASONING_EFFORT";
/// Optional wire API for dreams; unset = `KREWOS_LLM_WIRE_API` (or chat completions default).
pub const KREWOS_DREAM_WIRE_API_ENV: &str = "KREWOS_DREAM_WIRE_API";

const DEFAULT_DATA_DIR: &str = "data";
const APP_SQLITE_FILE_NAME: &str = "krewos.sqlite";

/// Serializes integration tests that mutate LLM env (shared process-wide).
pub static LLM_ENV_TEST_SERIAL: Mutex<()> = Mutex::new(());

/// Hold while reading or writing LLM env vars in tests.
pub fn llm_env_test_serial_guard() -> MutexGuard<'static, ()> {
    LLM_ENV_TEST_SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Hold while reading or writing [`KREWOS_DATA_DIR_ENV`] in tests (same serial as LLM env tests).
pub fn data_dir_env_test_serial_guard() -> MutexGuard<'static, ()> {
    llm_env_test_serial_guard()
}

/// [`KREWOS_DATA_DIR_ENV`] pointed at a test directory for as long as this lives; dropping it
/// Puts the previous value (or its absence) back before releasing the env serial.
#[cfg(any(test, feature = "test-seams"))]
pub struct ScopedDataDirEnv {
    previous: Option<std::ffi::OsString>,
    _serial: MutexGuard<'static, ()>,
}

/// Point [`KREWOS_DATA_DIR_ENV`] at `dir` under the env serial, restored on drop.
#[cfg(any(test, feature = "test-seams"))]
pub fn scoped_data_dir_env_for_test(dir: &std::path::Path) -> ScopedDataDirEnv {
    let serial = data_dir_env_test_serial_guard();
    let previous = std::env::var_os(KREWOS_DATA_DIR_ENV);
    // SAFETY: the env serial is held, so no other env-touching test in this process runs now.
    unsafe { std::env::set_var(KREWOS_DATA_DIR_ENV, dir) };
    ScopedDataDirEnv {
        previous,
        _serial: serial,
    }
}

#[cfg(any(test, feature = "test-seams"))]
impl Drop for ScopedDataDirEnv {
    fn drop(&mut self) {
        // SAFETY: `_serial` is still held here; fields drop only after this body returns.
        match self.previous.take() {
            Some(value) => unsafe { std::env::set_var(KREWOS_DATA_DIR_ENV, value) },
            None => unsafe { std::env::remove_var(KREWOS_DATA_DIR_ENV) },
        }
    }
}

fn trimmed_nonempty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Origin includes `/v1` or `/v1beta`, no trailing slash.
pub fn llm_base_url_valid(base_url: &str) -> bool {
    let base_url = base_url.trim();
    !base_url.is_empty()
        && !base_url.ends_with('/')
        && (base_url.ends_with("/v1") || base_url.ends_with("/v1beta"))
}

/// Read trimmed LLM base URL from the process environment (never log).
pub fn llm_base_url_from_env() -> Option<String> {
    trimmed_nonempty_env(KREWOS_LLM_BASE_URL_ENV).filter(|url| llm_base_url_valid(url))
}

/// Read trimmed LLM API key from the process environment (never log the value).
pub fn llm_api_key_from_env() -> Option<String> {
    trimmed_nonempty_env(KREWOS_LLM_API_KEY_ENV)
}

/// Read trimmed LLM model id from the process environment, falling back to [`DEFAULT_LLM_MODEL`].
pub fn llm_model_from_env() -> String {
    trimmed_nonempty_env(KREWOS_LLM_MODEL_ENV).unwrap_or_else(|| DEFAULT_LLM_MODEL.to_string())
}

/// Resolved LLM settings when the API key is present and the base URL is valid (model defaults).
#[derive(Clone, PartialEq, Eq)]
pub struct LlmEnvSettings {
    pub api_key: String,
    pub config: OpenAiCompatConfig,
    /// Turn config with the optional dream model / effort overrides applied.
    pub dream_config: OpenAiCompatConfig,
}

impl std::fmt::Debug for LlmEnvSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LlmEnvSettings")
            .field("api_key", &"[REDACTED]")
            .field("config", &self.config)
            .field("dream_config", &self.dream_config)
            .finish()
    }
}

/// Resolved dependencies for the application composition root. Construction does no discovery.
#[derive(Default)]
pub struct RuntimeSettings {
    pub llm: Option<LlmEnvSettings>,
    pub turn_limits: TurnLimits,
    pub mcp_transport: Option<Arc<McpTransportClient>>,
    pub shell_exec: Option<ShellExecConfig>,
}

impl RuntimeSettings {
    pub fn from_env() -> Result<Self, String> {
        let (turn_limits, mcp_transport) = startup_settings()?;
        let shell_exec = shell_exec_config_from_env().map_err(|error| error.to_string())?;
        Ok(Self {
            llm: llm_settings_from_env(),
            turn_limits,
            mcp_transport,
            shell_exec,
        })
    }
}

pub fn runtime_api_state_with_settings(
    event_bus: RuntimeEventBus,
    store: SqliteStore,
    settings: RuntimeSettings,
) -> RuntimeApiState {
    runtime_api_state_from_settings(event_bus, settings).with_attached_sqlite_store(store)
}

pub fn runtime_api_state_from_settings(
    event_bus: RuntimeEventBus,
    settings: RuntimeSettings,
) -> RuntimeApiState {
    let base = match settings.llm {
        Some(llm) => RuntimeApiState::with_server_llm_settings(event_bus, llm),
        None => RuntimeApiState::new(event_bus),
    };
    let mut state = base
        .with_turn_limits(settings.turn_limits)
        .with_mcp_transport_client(settings.mcp_transport)
        .with_shell_exec_config(settings.shell_exec);
    if state.shell_exec_config().is_none()
        && let Some(ws) = trimmed_nonempty_env(crate::shell_exec::KREWOS_SHELL_EXEC_WORKSPACE_ENV)
    {
        state = state.with_workspace_root(ws);
    }
    state
}

/// Open the configured data directory while using explicitly supplied runtime dependencies.
pub fn runtime_api_state_for_app_with_settings(
    event_bus: RuntimeEventBus,
    settings: RuntimeSettings,
) -> Result<RuntimeApiState, StoreError> {
    Ok(runtime_api_state_with_settings(
        event_bus,
        open_app_sqlite_store()?,
        settings,
    ))
}

pub fn llm_max_retries_from_lookup(
    mut lookup: impl FnMut(&str) -> Option<String>,
) -> Result<u32, String> {
    let Some(raw) = lookup(KREWOS_LLM_MAX_RETRIES_ENV) else {
        return Ok(LLM_MAX_RETRIES_DEFAULT);
    };
    let parsed = raw.parse::<u32>().map_err(|_| {
        format!(
            "invalid {KREWOS_LLM_MAX_RETRIES_ENV}={raw:?}: expected integer in 0..={LLM_MAX_RETRIES_MAX}"
        )
    })?;
    if parsed > LLM_MAX_RETRIES_MAX {
        return Err(format!(
            "invalid {KREWOS_LLM_MAX_RETRIES_ENV}={parsed}: must be <= {LLM_MAX_RETRIES_MAX}"
        ));
    }
    Ok(parsed)
}

pub fn llm_settings_from_env() -> Option<LlmEnvSettings> {
    let api_key = llm_api_key_from_env()?;
    let base_url = llm_base_url_from_env()?;
    let max_retries = llm_max_retries_from_lookup(trimmed_nonempty_env).ok()?;
    let model = llm_model_from_env();
    let mut config = OpenAiCompatConfig::new(base_url, model).with_max_retries(max_retries);
    if let Some(effort) = trimmed_nonempty_env(KREWOS_LLM_REASONING_EFFORT_ENV)
        .and_then(|value| ReasoningEffort::new(&value))
    {
        config = config.with_reasoning_effort(effort);
    }
    if let Some(value) = trimmed_nonempty_env(KREWOS_LLM_WIRE_API_ENV) {
        config = config.with_wire_api(WireApi::parse(&value)?);
    }
    let mut dream_config = config
        .clone()
        .with_max_retries(LLM_DREAM_MAX_RETRIES.min(max_retries));
    if let Some(model) = trimmed_nonempty_env(KREWOS_DREAM_MODEL_ENV) {
        dream_config = dream_config.with_model(model);
    }
    if let Some(effort) = trimmed_nonempty_env(KREWOS_DREAM_REASONING_EFFORT_ENV)
        .and_then(|value| ReasoningEffort::new(&value))
    {
        dream_config = dream_config.with_reasoning_effort(effort);
    }
    if let Some(value) = trimmed_nonempty_env(KREWOS_DREAM_WIRE_API_ENV) {
        dream_config = dream_config.with_wire_api(WireApi::parse(&value)?);
    }
    Some(LlmEnvSettings {
        api_key,
        config,
        dream_config,
    })
}

/// Turn ceilings from `KREWOS_AGENT_TOOL_LOOP_MAX`, `KREWOS_GROUP_WAKES_PER_MEMBER_MAX`, and
/// `KREWOS_PEER_PM_MAX_HOP_DEPTH`; unset keeps defaults, out-of-range values are an error.
pub fn turn_limits_from_env() -> Result<TurnLimits, TurnLimitsError> {
    TurnLimits::from_lookup(trimmed_nonempty_env)
}

/// `shell_exec` sandbox settings from `KREWOS_SHELL_EXEC*` (`Ok(None)` = disabled).
pub fn shell_exec_config_from_env() -> Result<Option<ShellExecConfig>, ShellExecConfigError> {
    #[cfg(unix)]
    let euid = nix::unistd::geteuid().as_raw();
    #[cfg(not(unix))]
    let euid = 1000;
    ShellExecConfig::from_lookup(trimmed_nonempty_env, euid)
}

pub fn mcp_config_path() -> PathBuf {
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join(MCP_CONFIG_FILE_NAME)
}

/// Missing `mcp.json` → `Ok(None)`. Invalid config → `Err`.
pub fn load_mcp_transport_client_from_path(
    path: &Path,
) -> Result<Option<Arc<McpTransportClient>>, McpConfigError> {
    if !path.exists() {
        return Ok(None);
    }
    // Same as `main`: load repo-root `.env` before resolving `${env:…}` in `mcp.json`.
    let _ = dotenvy::dotenv_override();
    let text = fs::read_to_string(path).map_err(|e| McpConfigError::ReadFailed(e.to_string()))?;
    let mut servers = parse_mcp_config(&text)?;
    crate::mcp_config::apply_internal_browser_mcp_auth(
        &mut servers,
        Some(crate::container_supervisor::internal_browser_mcp_token()),
    );
    if servers.is_empty() {
        return Ok(None);
    }
    for server in &servers {
        if let crate::mcp_config::McpServerEndpoint::Stdio { env, .. } = &server.endpoint
            && let Some(key) = env.get("BRAVE_API_KEY")
        {
            tracing::debug!(
                server = server.name.as_str(),
                brave_api_key_len = key.len(),
                "MCP stdio BRAVE_API_KEY resolved for catalog connect"
            );
        }
    }
    eprintln!(
        "Loading MCP catalog from {} ({} server(s); set KREWOS_MCP_CONNECT_TIMEOUT_SECS to adjust handshake timeout)…",
        path.display(),
        servers.len()
    );
    // Proxies: shell HTTP_PROXY / HTTPS_PROXY / NO_PROXY (reqwest + inherited stdio env).
    let tool_result_max_chars = turn_limits_from_env()
        .map(|limits| limits.mcp_tool_result_max_chars)
        .unwrap_or_else(|_| TurnLimits::default().mcp_tool_result_max_chars);
    let settings = McpClientSettings::from_lookup(trimmed_nonempty_env)
        .with_tool_result_max_chars(tool_result_max_chars);
    let client = McpTransportClient::connect_catalog(servers, settings)
        .map_err(|e| McpConfigError::Validation(e.to_string()))?;
    Ok(Some(Arc::new(client)))
}

pub fn load_mcp_transport_client() -> Result<Option<Arc<McpTransportClient>>, McpConfigError> {
    load_mcp_transport_client_from_path(&mcp_config_path())
}

/// Validate env limits, `mcp.json` (without spawning MCP children), and open + migrate the app
/// SQLite store once (fast fail-closed). `main` hands the store to [`runtime_api_state_with_settings`].
pub fn validate_startup_config() -> Result<SqliteStore, String> {
    validate_env_and_mcp_config()?;
    open_app_sqlite_store().map_err(|err| format_store_open_error(&err))
}

fn validate_env_and_mcp_config() -> Result<(), String> {
    turn_limits_from_env().map_err(|e| e.to_string())?;
    llm_max_retries_from_lookup(trimmed_nonempty_env)?;
    crate::lsp::lsp_enabled_from_lookup(trimmed_nonempty_env)?;
    crate::shell_exec::brew_allowed_taps_from_lookup(trimmed_nonempty_env)?;
    shell_exec_config_from_env().map_err(|e| e.to_string())?;
    crate::vault::VaultKey::validate_env_override(trimmed_nonempty_env)
        .map_err(|e| e.to_string())?;
    let path = mcp_config_path();
    if path.exists() {
        let text = fs::read_to_string(&path).map_err(|e| e.to_string())?;
        parse_mcp_config(&text).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn format_store_open_error(err: &StoreError) -> String {
    match err {
        StoreError::Internal { detail } => detail.clone(),
        StoreError::Unavailable => "sqlite store unavailable".into(),
        StoreError::FailClosed { detail } => detail.clone(),
        other => format!("sqlite store: {other}"),
    }
}

/// Validate env limits and load MCP once at startup.
pub fn startup_settings() -> Result<(TurnLimits, Option<Arc<McpTransportClient>>), String> {
    validate_env_and_mcp_config()?;
    let turn_limits = turn_limits_from_env().map_err(|e| e.to_string())?;
    let mcp = load_mcp_transport_client().map_err(|e| e.to_string())?;
    Ok((turn_limits, mcp))
}

/// Resolved data directory for SQLite (`KREWOS_DATA_DIR` or default `data/`).
pub fn app_data_dir_from_env() -> PathBuf {
    trimmed_nonempty_env(KREWOS_DATA_DIR_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_DATA_DIR))
}

/// SQLite file path under [`app_data_dir_from_env`].
pub fn app_sqlite_path() -> PathBuf {
    app_data_dir_from_env().join(APP_SQLITE_FILE_NAME)
}

/// Open and migrate the app SQLite store (`KREWOS_DATA_DIR` is created when missing).
pub fn open_app_sqlite_store() -> Result<SqliteStore, StoreError> {
    let data_dir = app_data_dir_from_env();
    std::fs::create_dir_all(&data_dir).map_err(|err| StoreError::Internal {
        detail: format!(
            "failed to create data directory {}: {err}",
            data_dir.display()
        ),
    })?;
    let db_path = app_sqlite_path();
    let store = SqliteStore::open(&db_path).map_err(|err| map_sqlite_open_error(db_path, err))?;
    store.migrate()?;
    Ok(store)
}

fn map_sqlite_open_error(db_path: PathBuf, err: StoreError) -> StoreError {
    match err {
        StoreError::Unavailable | StoreError::Internal { .. } | StoreError::FailClosed { .. } => {
            StoreError::Internal {
                detail: format!(
                    "failed to open sqlite database {}: {err}",
                    db_path.display()
                ),
            }
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn llm_env_settings_debug_redacts_api_key() {
        let cfg = OpenAiCompatConfig::new("https://api.example.com/v1", "gpt-test");
        let settings = LlmEnvSettings {
            api_key: "sk-live-secret-llm-key-777".into(),
            config: cfg.clone(),
            dream_config: cfg,
        };
        let dbg = format!("{settings:?}");
        assert!(!dbg.contains("sk-live-secret-llm-key-777"));
        assert!(dbg.contains("[REDACTED]"));
    }

    #[test]
    fn validate_env_rejects_malformed_brew_allowed_taps_even_when_shell_exec_disabled() {
        let _serial = llm_env_test_serial_guard();
        let prev_shell = std::env::var_os(crate::shell_exec::KREWOS_SHELL_EXEC_ENV);
        let prev_taps = std::env::var_os(crate::shell_exec::KREWOS_BREW_ALLOWED_TAPS_ENV);
        // SAFETY: serialized via `llm_env_test_serial_guard()`.
        unsafe {
            std::env::set_var(crate::shell_exec::KREWOS_SHELL_EXEC_ENV, "0");
            std::env::set_var(
                crate::shell_exec::KREWOS_BREW_ALLOWED_TAPS_ENV,
                "invalid-tap",
            );
        }
        let result = validate_env_and_mcp_config();
        // SAFETY: serialized via `llm_env_test_serial_guard()`.
        unsafe {
            match prev_shell {
                Some(v) => std::env::set_var(crate::shell_exec::KREWOS_SHELL_EXEC_ENV, v),
                None => std::env::remove_var(crate::shell_exec::KREWOS_SHELL_EXEC_ENV),
            }
            match prev_taps {
                Some(v) => std::env::set_var(crate::shell_exec::KREWOS_BREW_ALLOWED_TAPS_ENV, v),
                None => std::env::remove_var(crate::shell_exec::KREWOS_BREW_ALLOWED_TAPS_ENV),
            }
        }
        let err = result.expect_err("malformed KREWOS_BREW_ALLOWED_TAPS must fail closed");
        assert!(
            err.contains(crate::shell_exec::KREWOS_BREW_ALLOWED_TAPS_ENV),
            "expected error to mention env var, got: {err}"
        );
    }
}
