//! Stdio-to-Unix-socket MCP bridge (`krewos --browser-mcp`) for external workspace CLIs
//! (`agy`, Claude Code, OpenCode, Codex).
//!
//! Security model:
//! - External CLI agents speak standard MCP JSON-RPC 2.0 NDJSON on `stdin`/`stdout` to
//!   `krewos --browser-mcp`, with zero secrets on disk or in `.env`.
//! - The bridge connects over `/tmp/krewos-ipc/browser-mcp.sock` (inside a `0:0` `0755` directory)
//!   and the runtime identifies the calling agent strictly via kernel `SO_PEERCRED` (`peer_uid` ->
//!   `agents.sandbox_uid` for `20001+`).
//! - Processes descending from an active operator PTY shell (`terminal.rs` `child_pid` + `/proc`
//!   `PPid` chain on Linux) are authorized directly while still respecting locked browser hard
//!   denies; non-PTY processes (`shell_exec` / background tasks) are additionally governed by
//!   per-agent `PermissionVector::Browser` rules (including Park & Resume approvals).
//! - Every call is audited in `tool_audit_log`, scrubbed via `VaultRedactor`, serialized per-agent
//!   with `_meta.focus = false`, and stripped of any client-supplied `_meta`.

#[cfg(unix)]
use std::sync::Arc;
#[cfg(any(unix, test))]
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(any(unix, test))]
use futures::StreamExt;
#[cfg(any(unix, test))]
use krewos_events::{RuntimeEvent, ToolEnd, ToolStart};
#[cfg(any(unix, test))]
use serde_json::{Value, json};
#[cfg(any(unix, test))]
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};

#[cfg(any(unix, test))]
use crate::api_state::RuntimeApiState;
#[cfg(any(unix, test))]
use crate::browser_tabs::{is_agent_scoped_browser_tool, sanitize_client_browser_arguments};
#[cfg(any(unix, test))]
use crate::clock::unix_millis;
#[cfg(any(unix, test))]
use crate::gateway::ToolCallRequest;
#[cfg(any(unix, test))]
use crate::mcp_transport::{
    cap_tool_result_for_sse, mcp_call_result_is_error, mcp_result_to_llm_text,
};
#[cfg(any(unix, test))]
use crate::permissions::engine::{PolicyEvalInput, evaluate_tool_call};
#[cfg(any(unix, test))]
use crate::permissions::{
    NewToolApprovalRequest, PermissionEffect, PermissionRuleRow, PermissionScope, PermissionVector,
    ToolApprovalStatus,
};
#[cfg(any(unix, test))]
use crate::store::{NewToolAudit, ThreadKind, ToolAuditDecision, ToolAuditOutcome};
#[cfg(any(unix, test))]
use crate::tool_bus::BusRecvItem;
#[cfg(any(unix, test))]
use crate::vault::{VaultKey, VaultRedactor};

pub const BROWSER_MCP_IPC_DIR: &str = "/tmp/krewos-ipc";
pub const BROWSER_MCP_SOCKET_PATH: &str = "/tmp/krewos-ipc/browser-mcp.sock";
pub const KREWOS_BROWSER_MCP_SOCKET_ENV: &str = "KREWOS_BROWSER_MCP_SOCKET";
pub const KREWOS_AGENT_ID_ENV: &str = "KREWOS_AGENT_ID";
pub const MAX_JSONRPC_LINE_BYTES: usize = 1024 * 1024;
pub const MAX_CONCURRENT_CONNS_PER_UID: usize = 8;

#[cfg(any(unix, test))]
const SUPPORTED_PROTOCOL_VERSION: &str = "2025-03-26";
#[cfg(any(unix, test))]
const BRIDGE_SOURCE_TAG: &str = "browser_mcp_bridge";
#[cfg(any(unix, test))]
static NEXT_BRIDGE_CALL_SEQ: AtomicU64 = AtomicU64::new(1);

#[cfg(any(unix, test))]
fn next_bridge_call_id(origin: BridgeOrigin) -> String {
    let seq = NEXT_BRIDGE_CALL_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("bmcp_{}_{}", origin.as_str(), seq)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BridgeOrigin {
    Pty,
    ShellExec,
    LocalDev,
}

impl BridgeOrigin {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pty => "pty",
            Self::ShellExec => "shell_exec",
            Self::LocalDev => "local_dev",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgePeerIdentity {
    pub agent_id: String,
    pub sandbox_uid: u32,
    pub peer_uid: u32,
    pub peer_pid: Option<i32>,
    pub origin: BridgeOrigin,
}

#[cfg(unix)]
fn resolved_socket_path() -> std::path::PathBuf {
    std::env::var(KREWOS_BROWSER_MCP_SOCKET_ENV)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(BROWSER_MCP_SOCKET_PATH))
}

/// Thin stdio client (`krewos --browser-mcp`) invoked by external CLI agents.
///
/// Must NEVER write anything other than raw JSON-RPC lines to `stdout`; all diagnostics go to
/// `stderr`.
pub fn run_browser_mcp_client(_args: Vec<String>) -> i32 {
    #[cfg(not(unix))]
    {
        eprintln!("krewos --browser-mcp requires Unix domain sockets (Linux/Docker container)");
        1
    }

    #[cfg(unix)]
    {
        use std::io::{Read, Write};
        use std::net::Shutdown;
        use std::os::unix::net::UnixStream;

        let socket_path = resolved_socket_path();
        let stream = match UnixStream::connect(&socket_path) {
            Ok(s) => s,
            Err(err) => {
                eprintln!(
                    "krewos --browser-mcp: failed to connect to {}: {err}",
                    socket_path.display()
                );
                return 1;
            }
        };

        let mut reader_stream = match stream.try_clone() {
            Ok(s) => s,
            Err(err) => {
                eprintln!("krewos --browser-mcp: failed to clone socket stream: {err}");
                return 1;
            }
        };
        let mut writer_stream = stream;

        let write_thread = std::thread::spawn(move || -> std::io::Result<()> {
            let mut stdin = std::io::stdin().lock();
            let mut buf = [0u8; 16 * 1024];
            loop {
                let n = stdin.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                writer_stream.write_all(&buf[..n])?;
                writer_stream.flush()?;
            }
            let _ = writer_stream.shutdown(Shutdown::Write);
            Ok(())
        });

        let read_res = (|| -> std::io::Result<()> {
            let mut stdout = std::io::stdout().lock();
            let mut buf = [0u8; 16 * 1024];
            loop {
                let n = reader_stream.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                stdout.write_all(&buf[..n])?;
                stdout.flush()?;
            }
            Ok(())
        })();

        let write_res = write_thread.join();
        if let Err(err) = read_res {
            eprintln!("krewos --browser-mcp: socket read error: {err}");
            return 1;
        }
        match write_res {
            Ok(Ok(())) => 0,
            Ok(Err(err)) => {
                if err.kind() != std::io::ErrorKind::BrokenPipe {
                    eprintln!("krewos --browser-mcp: socket write error: {err}");
                }
                0
            }
            Err(_) => {
                eprintln!("krewos --browser-mcp: writer thread panicked");
                1
            }
        }
    }
}

#[cfg(unix)]
struct UidConnectionGuard {
    uid: u32,
    counts: Arc<std::sync::Mutex<std::collections::HashMap<u32, usize>>>,
}

#[cfg(unix)]
impl Drop for UidConnectionGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.counts.lock()
            && let Some(count) = guard.get_mut(&self.uid)
        {
            if *count <= 1 {
                guard.remove(&self.uid);
            } else {
                *count -= 1;
            }
        }
    }
}

#[cfg(unix)]
fn try_acquire_uid_conn_slot(
    counts: &Arc<std::sync::Mutex<std::collections::HashMap<u32, usize>>>,
    uid: u32,
) -> Option<UidConnectionGuard> {
    let mut guard = counts.lock().ok()?;
    let cur = guard.get(&uid).copied().unwrap_or(0);
    if cur >= MAX_CONCURRENT_CONNS_PER_UID {
        return None;
    }
    guard.insert(uid, cur + 1);
    Some(UidConnectionGuard {
        uid,
        counts: Arc::clone(counts),
    })
}

/// Bind the hardened browser MCP bridge socket (`0755` non-symlink dir owned by the runtime UID/GID,
/// `0666` socket file) and verify parent ownership via `symlink_metadata` before binding.
#[cfg(unix)]
pub(crate) fn bind_browser_mcp_socket(
    socket_path: &std::path::Path,
) -> Result<tokio::net::UnixListener, String> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

    let parent = socket_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| format!("invalid socket path: {}", socket_path.display()))?;

    let expected_uid = nix::unistd::geteuid().as_raw();
    let expected_gid = nix::unistd::getegid().as_raw();

    if !parent.exists() {
        std::fs::DirBuilder::new()
            .mode(0o755)
            .create(parent)
            .map_err(|err| format!("create ipc dir {}: {err}", parent.display()))?;
    }

    let dir_meta = std::fs::symlink_metadata(parent)
        .map_err(|err| format!("stat ipc dir {}: {err}", parent.display()))?;
    if dir_meta.file_type().is_symlink() || !dir_meta.file_type().is_dir() {
        return Err(format!(
            "ipc dir {} must be a real directory, not a symlink",
            parent.display()
        ));
    }
    if dir_meta.uid() != expected_uid || dir_meta.gid() != expected_gid {
        return Err(format!(
            "ipc dir {} must be owned by {expected_uid}:{expected_gid} (got {}:{})",
            parent.display(),
            dir_meta.uid(),
            dir_meta.gid()
        ));
    }
    std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o755))
        .map_err(|err| format!("chmod ipc dir {}: {err}", parent.display()))?;
    let verified_meta = std::fs::symlink_metadata(parent)
        .map_err(|err| format!("re-stat ipc dir {}: {err}", parent.display()))?;
    if verified_meta.file_type().is_symlink()
        || !verified_meta.file_type().is_dir()
        || (verified_meta.mode() & 0o7777) != 0o755
    {
        return Err(format!(
            "ipc dir {} failed ownership/mode verification after chmod",
            parent.display()
        ));
    }

    if let Ok(sock_meta) = std::fs::symlink_metadata(socket_path) {
        if sock_meta.file_type().is_dir() {
            return Err(format!(
                "socket path {} is a directory",
                socket_path.display()
            ));
        }
        std::fs::remove_file(socket_path)
            .map_err(|err| format!("remove stale socket {}: {err}", socket_path.display()))?;
    }

    let listener = tokio::net::UnixListener::bind(socket_path)
        .map_err(|err| format!("bind {}: {err}", socket_path.display()))?;
    std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o666))
        .map_err(|err| format!("chmod socket {}: {err}", socket_path.display()))?;
    Ok(listener)
}

#[cfg(unix)]
pub fn spawn_browser_mcp_bridge_server(state: RuntimeApiState) {
    let socket_path = resolved_socket_path();
    let listener = match bind_browser_mcp_socket(&socket_path) {
        Ok(l) => l,
        Err(err) => {
            tracing::warn!(
                path = %socket_path.display(),
                error = %err,
                "browser_mcp_bridge.bind_failed"
            );
            return;
        }
    };

    tracing::info!(
        path = %socket_path.display(),
        "browser_mcp_bridge.listening"
    );

    let active_conns = Arc::new(std::sync::Mutex::new(
        std::collections::HashMap::<u32, usize>::new(),
    ));
    let container_mode =
        crate::container_supervisor::container_mode_enabled_from_lookup(|k| std::env::var(k).ok())
            || nix::unistd::geteuid().as_raw() == 0;
    let runtime_uid = nix::unistd::geteuid().as_raw();

    tokio::spawn(async move {
        loop {
            if state.is_shutting_down() {
                break;
            }
            let (stream, _addr) = match listener.accept().await {
                Ok(pair) => pair,
                Err(err) => {
                    tracing::warn!(error = %err, "browser_mcp_bridge.accept_failed");
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    continue;
                }
            };

            let Ok(cred) = stream.peer_cred() else {
                drop(stream);
                continue;
            };
            let peer_uid = cred.uid();
            let peer_pid = cred.pid();

            // Fail closed BEFORE reading a single byte from non-agent UIDs in container mode
            // (rejects 0 and service UIDs 10001..=10004 immediately).
            if container_mode && peer_uid < crate::store::DEFAULT_AGENT_SANDBOX_UID_BASE {
                drop(stream);
                continue;
            }
            if !container_mode && peer_uid != runtime_uid {
                drop(stream);
                continue;
            }

            let Some(conn_guard) = try_acquire_uid_conn_slot(&active_conns, peer_uid) else {
                tracing::warn!(peer_uid, "browser_mcp_bridge.too_many_connections_for_uid");
                drop(stream);
                continue;
            };

            let conn_state = state.clone();
            tokio::spawn(async move {
                let _conn_guard = conn_guard;
                let Some(peer) =
                    resolve_peer_identity(&conn_state, container_mode, peer_uid, peer_pid).await
                else {
                    drop(stream);
                    return;
                };
                let (read_half, write_half) = stream.into_split();
                handle_bridge_connection(read_half, write_half, conn_state, peer).await;
            });
        }
    });
}

#[cfg(unix)]
async fn resolve_peer_identity(
    state: &RuntimeApiState,
    container_mode: bool,
    peer_uid: u32,
    peer_pid: Option<i32>,
) -> Option<BridgePeerIdentity> {
    if peer_uid >= crate::store::DEFAULT_AGENT_SANDBOX_UID_BASE {
        let agent = state
            .call_store(move |store| store.get_agent_by_sandbox_uid(peer_uid))
            .await
            .ok()??;
        let origin = classify_peer_origin(state, &agent.id, peer_pid);
        return Some(BridgePeerIdentity {
            agent_id: agent.id,
            sandbox_uid: agent.sandbox_uid,
            peer_uid,
            peer_pid,
            origin,
        });
    }

    if container_mode {
        return None;
    }

    // Non-container local dev fallback (`cargo run` as single OS user): read KREWOS_AGENT_ID
    // from the peer's environment or runtime environment, otherwise pick the crew sun agent.
    let preferred_agent = read_peer_env_agent_id(peer_pid).or_else(|| {
        std::env::var(KREWOS_AGENT_ID_ENV)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    });
    let agent = state
        .call_store(move |store| {
            if let Some(ref id) = preferred_agent
                && let Ok(a) = store.get_agent(id)
            {
                return Ok(Some(a));
            }
            let Some(sun_id) = store.crew_sun_agent_id()? else {
                return Ok(None);
            };
            store.get_agent(&sun_id).map(Some)
        })
        .await
        .ok()??;
    let origin = classify_peer_origin(state, &agent.id, peer_pid);
    Some(BridgePeerIdentity {
        agent_id: agent.id,
        sandbox_uid: agent.sandbox_uid,
        peer_uid,
        peer_pid,
        origin: if origin == BridgeOrigin::Pty {
            BridgeOrigin::Pty
        } else {
            BridgeOrigin::LocalDev
        },
    })
}

#[cfg(unix)]
fn classify_peer_origin(
    state: &RuntimeApiState,
    agent_id: &str,
    peer_pid: Option<i32>,
) -> BridgeOrigin {
    #[cfg(target_os = "linux")]
    {
        if let Some(pid) = peer_pid {
            let pty_pids = state.terminal_manager().active_pty_pids_for_agent(agent_id);
            if pty_pids
                .into_iter()
                .any(|pty_pid| crate::shell_exec::pid_is_self_or_descendant_of(pid, pty_pid))
            {
                return BridgeOrigin::Pty;
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (state, agent_id, peer_pid);
    }
    BridgeOrigin::ShellExec
}

#[cfg(target_os = "linux")]
fn read_peer_env_agent_id(peer_pid: Option<i32>) -> Option<String> {
    let pid = peer_pid.filter(|p| *p > 0)?;
    let bytes = std::fs::read(format!("/proc/{pid}/environ")).ok()?;
    let prefix = format!("{KREWOS_AGENT_ID_ENV}=");
    for entry in bytes.split(|b| *b == 0) {
        if let Ok(s) = std::str::from_utf8(entry)
            && let Some(val) = s.strip_prefix(&prefix)
        {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

#[cfg(all(unix, not(target_os = "linux")))]
fn read_peer_env_agent_id(_peer_pid: Option<i32>) -> Option<String> {
    None
}

#[cfg(any(unix, test))]
enum LineReadEvent {
    Line(String),
    LineTooLong,
    Eof,
}

#[cfg(any(unix, test))]
async fn read_bounded_ndjson_line<R>(reader: &mut BufReader<R>) -> std::io::Result<LineReadEvent>
where
    R: AsyncRead + Unpin,
{
    let mut buf = Vec::with_capacity(256);
    let mut limited = reader.take((MAX_JSONRPC_LINE_BYTES + 1) as u64);
    let n = limited.read_until(b'\n', &mut buf).await?;
    if n == 0 {
        return Ok(LineReadEvent::Eof);
    }
    if buf.len() > MAX_JSONRPC_LINE_BYTES && !buf.ends_with(b"\n") {
        return Ok(LineReadEvent::LineTooLong);
    }
    let line = String::from_utf8_lossy(&buf).into_owned();
    Ok(LineReadEvent::Line(line))
}

#[cfg(any(unix, test))]
async fn write_jsonrpc_line<W>(writer: &mut W, payload: &Value) -> std::io::Result<()>
where
    W: AsyncWrite + Unpin,
{
    let mut line = serde_json::to_vec(payload)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    line.push(b'\n');
    writer.write_all(&line).await?;
    writer.flush().await
}

#[cfg(any(unix, test))]
fn jsonrpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

#[cfg(any(unix, test))]
fn jsonrpc_error(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message.into(),
        }
    })
}

#[cfg(any(unix, test))]
fn mcp_error_result(message: impl Into<String>) -> Value {
    json!({
        "isError": true,
        "content": [
            {
                "type": "text",
                "text": message.into(),
            }
        ]
    })
}

#[cfg(any(unix, test))]
fn redact_mcp_call_result(value: &mut Value, redactor: &VaultRedactor) {
    if redactor.is_empty() {
        return;
    }
    if let Some(content) = value.get_mut("content").and_then(Value::as_array_mut) {
        for item in content {
            if let Some(text_val) = item.get_mut("text")
                && let Some(raw) = text_val.as_str()
            {
                *text_val = Value::String(redactor.redact_text(raw));
            }
        }
    }
    if let Some(text_val) = value.get_mut("text")
        && let Some(raw) = text_val.as_str()
    {
        *text_val = Value::String(redactor.redact_text(raw));
    }
}

/// Handle one connected MCP NDJSON bridge session.
///
/// Spawns a bounded line reader task so client EOF/disconnect immediately signals `disconnect_rx`
/// even while `tools/call` is parked awaiting a human approval card.
#[cfg(any(unix, test))]
pub(crate) async fn handle_bridge_connection<R, W>(
    read_half: R,
    mut write_half: W,
    state: RuntimeApiState,
    peer: BridgePeerIdentity,
) where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send,
{
    let (line_tx, mut line_rx) = tokio::sync::mpsc::channel::<LineReadEvent>(4);
    let (disconnect_tx, mut disconnect_rx) = tokio::sync::watch::channel(false);

    let reader_task = tokio::spawn(async move {
        let mut reader = BufReader::new(read_half);
        loop {
            match read_bounded_ndjson_line(&mut reader).await {
                Ok(LineReadEvent::Eof) | Err(_) => {
                    let _ = line_tx.send(LineReadEvent::Eof).await;
                    let _ = disconnect_tx.send(true);
                    break;
                }
                Ok(LineReadEvent::LineTooLong) => {
                    let _ = line_tx.send(LineReadEvent::LineTooLong).await;
                    let _ = disconnect_tx.send(true);
                    break;
                }
                Ok(ev @ LineReadEvent::Line(_)) => {
                    if line_tx.send(ev).await.is_err() {
                        let _ = disconnect_tx.send(true);
                        break;
                    }
                }
            }
        }
    });

    while let Some(ev) = line_rx.recv().await {
        let raw_line = match ev {
            LineReadEvent::Eof => break,
            LineReadEvent::LineTooLong => {
                tracing::warn!(
                    agent_id = %peer.agent_id,
                    peer_uid = peer.peer_uid,
                    "browser_mcp_bridge.line_too_long"
                );
                break;
            }
            LineReadEvent::Line(l) => l,
        };

        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let msg: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(err) => {
                let err_resp = jsonrpc_error(Value::Null, -32700, format!("Parse error: {err}"));
                if write_jsonrpc_line(&mut write_half, &err_resp)
                    .await
                    .is_err()
                {
                    break;
                }
                continue;
            }
        };

        let id = msg.get("id").cloned();
        let Some(method) = msg.get("method").and_then(Value::as_str) else {
            if let Some(req_id) = id {
                let err_resp = jsonrpc_error(req_id, -32600, "Invalid Request: missing method");
                if write_jsonrpc_line(&mut write_half, &err_resp)
                    .await
                    .is_err()
                {
                    break;
                }
            }
            continue;
        };
        let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

        // JSON-RPC notifications have no `id` and expect no reply.
        let Some(req_id) = id else {
            continue;
        };

        let response = match method {
            "initialize" => {
                let requested = params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .filter(|v| matches!(*v, "2025-03-26" | "2024-11-05"))
                    .unwrap_or(SUPPORTED_PROTOCOL_VERSION);
                jsonrpc_ok(
                    req_id,
                    json!({
                        "protocolVersion": requested,
                        "capabilities": {
                            "tools": {}
                        },
                        "serverInfo": {
                            "name": "krewos-browser-mcp",
                            "version": env!("CARGO_PKG_VERSION"),
                        }
                    }),
                )
            }
            "ping" => jsonrpc_ok(req_id, json!({})),
            "tools/list" => {
                let tools: Vec<Value> = state
                    .mcp_transport_client()
                    .map(|client| {
                        client
                            .list_browser_tools()
                            .into_iter()
                            .map(|tool| {
                                let mut obj = json!({
                                    "name": tool.name,
                                    "inputSchema": tool.input_schema,
                                });
                                if let Some(desc) = tool.description {
                                    obj["description"] = Value::String(desc);
                                }
                                obj
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                jsonrpc_ok(req_id, json!({ "tools": tools }))
            }
            "tools/call" => {
                let res = handle_bridge_tool_call(&state, &peer, &params, &mut disconnect_rx).await;
                match res {
                    Ok(result_val) => jsonrpc_ok(req_id, result_val),
                    Err(RpcOrDisconnect::Disconnect) => break,
                    Err(RpcOrDisconnect::RpcError(code, message)) => {
                        jsonrpc_error(req_id, code, message)
                    }
                }
            }
            _ => jsonrpc_error(req_id, -32601, format!("Method not found: {method}")),
        };

        if write_jsonrpc_line(&mut write_half, &response)
            .await
            .is_err()
        {
            break;
        }
    }

    reader_task.abort();
}

#[cfg(any(unix, test))]
enum RpcOrDisconnect {
    Disconnect,
    RpcError(i64, String),
}

#[cfg(any(unix, test))]
async fn handle_bridge_tool_call(
    state: &RuntimeApiState,
    peer: &BridgePeerIdentity,
    params: &Value,
    disconnect_rx: &mut tokio::sync::watch::Receiver<bool>,
) -> Result<Value, RpcOrDisconnect> {
    let tool_name = params
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            RpcOrDisconnect::RpcError(-32602, "Invalid params: missing tool `name`".into())
        })?;

    let mut arguments = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    if !arguments.is_object() {
        return Err(RpcOrDisconnect::RpcError(
            -32602,
            "Invalid params: `arguments` must be a JSON object".into(),
        ));
    }

    // Guardrail #3: Strip any client-supplied `_meta` immediately before policy, audit, or execution.
    sanitize_client_browser_arguments(&mut arguments);

    if !is_agent_scoped_browser_tool(tool_name) {
        return Ok(mcp_error_result(format!(
            "Tool `{tool_name}` is not permitted through the browser MCP bridge."
        )));
    }

    let Some(mcp_client) = state.mcp_transport_client().cloned() else {
        return Ok(mcp_error_result(
            "Browser MCP sidecar is not configured or not connected.",
        ));
    };

    let advertised = mcp_client
        .list_browser_tools()
        .into_iter()
        .any(|t| t.name == tool_name);
    if !advertised {
        return Ok(mcp_error_result(format!(
            "Browser tool `{tool_name}` is not available on the browser server."
        )));
    }

    let agent_id = peer.agent_id.clone();
    let now_ms = unix_millis(state.clock().now());
    let fetch_rules = peer.origin != BridgeOrigin::Pty;

    let (secrets, rules): (
        Vec<crate::vault::ResolvedVaultSecret>,
        Vec<PermissionRuleRow>,
    ) = match state
        .call_store(move |store| {
            let secrets =
                store.resolve_vault_secrets_for_agent(&agent_id, &VaultKey::from_env())?;
            let rules = if fetch_rules {
                store
                    .list_permission_rules(Some(&PermissionScope::Agent(agent_id)), Some(now_ms))?
            } else {
                Vec::new()
            };
            Ok((secrets, rules))
        })
        .await
    {
        Ok(pair) => pair,
        Err(err) => {
            return Ok(mcp_error_result(format!(
                "Unable to load agent security policy: {err}"
            )));
        }
    };

    let redactor = VaultRedactor::new(&secrets);
    let eval = evaluate_tool_call(&PolicyEvalInput {
        agent_id: &peer.agent_id,
        thread_id: None,
        now_ms,
        tool_name,
        arguments: &arguments,
        rules: &rules,
    });

    let scrubbed_arguments = if redactor.is_empty() {
        arguments.clone()
    } else {
        redactor.redact_json_value(&arguments)
    };
    let scrubbed_reason = if redactor.is_empty() {
        eval.reason.clone()
    } else {
        redactor.redact_text(&eval.reason)
    };
    let pid_label = peer
        .peer_pid
        .map(|p| p.to_string())
        .unwrap_or_else(|| "unknown".to_string());
    let audit_token = format!(
        "{BRIDGE_SOURCE_TAG}:origin={}:pid={pid_label}",
        peer.origin.as_str()
    );
    let tagged_rule_id = format!(
        "{BRIDGE_SOURCE_TAG}.{}.{}",
        peer.origin.as_str(),
        eval.winning_rule_id
    );
    let call_id = next_bridge_call_id(peer.origin);

    let audit_decision = match eval.effect {
        PermissionEffect::Allow => ToolAuditDecision::Allowed,
        PermissionEffect::Ask => ToolAuditDecision::Asked,
        PermissionEffect::Deny => ToolAuditDecision::Refused,
    };

    let audit_entry = NewToolAudit {
        turn_id: None,
        thread_id: None,
        agent_id: peer.agent_id.clone(),
        call_id: call_id.clone(),
        tool_name: tool_name.to_string(),
        audit_token: audit_token.clone(),
        decision: audit_decision,
        rule_id: Some(tagged_rule_id.clone()),
        refuse_reason: (eval.effect == PermissionEffect::Deny).then(|| scrubbed_reason.clone()),
        arguments: scrubbed_arguments.clone(),
    };

    let audit_seq = match state
        .call_store(move |store| store.record_tool_audit(audit_entry))
        .await
    {
        Ok(seq) => seq,
        Err(err) => {
            tracing::warn!(
                agent_id = %peer.agent_id,
                tool_name,
                error = %err,
                "browser_mcp_bridge.audit_unavailable"
            );
            return Ok(mcp_error_result(
                "Tool audit log is unavailable; failing closed.",
            ));
        }
    };

    match eval.effect {
        PermissionEffect::Deny => {
            return Ok(mcp_error_result(scrubbed_reason));
        }
        PermissionEffect::Ask => {
            let approval_res = await_bridge_approval(
                state,
                peer,
                tool_name,
                &arguments,
                &scrubbed_arguments,
                &scrubbed_reason,
                &eval,
                &tagged_rule_id,
                &call_id,
                audit_seq,
                &redactor,
                disconnect_rx,
            )
            .await;

            match approval_res {
                ApprovalResolution::Proceed(effective_args) => {
                    arguments = effective_args;
                }
                ApprovalResolution::Denied(msg) => {
                    return Ok(mcp_error_result(msg));
                }
                ApprovalResolution::Disconnected => {
                    return Err(RpcOrDisconnect::Disconnect);
                }
            }
        }
        PermissionEffect::Allow => {}
    }

    if let Err(err) = state
        .ensure_agent_workspace_dir(&peer.agent_id, Some(peer.sandbox_uid))
        .await
    {
        tracing::warn!(
            agent_id = %peer.agent_id,
            error = %err,
            "browser_mcp_bridge.workspace_dir_provision_failed"
        );
    }

    let final_scrubbed_args = if redactor.is_empty() {
        arguments.clone()
    } else {
        redactor.redact_json_value(&arguments)
    };

    let exec_scope = state.event_bus().begin_execution(&peer.agent_id, None);
    exec_scope.publish(RuntimeEvent::ToolStart(ToolStart {
        call_id: call_id.clone(),
        tool_name: tool_name.to_string(),
        arguments: final_scrubbed_args,
        agent_id: Some(peer.agent_id.clone()),
        thread_id: None,
    }));

    let req = ToolCallRequest {
        call_id: call_id.clone(),
        tool_name: tool_name.to_string(),
        arguments,
    };

    let exec_outcome = mcp_client
        .invoke_browser_tool_raw_for_agent(&peer.agent_id, &req, Some(mcp_client.call_timeout()))
        .await;

    let (ok, mut mcp_result, audit_summary) = match exec_outcome {
        Ok(mut raw_val) => {
            redact_mcp_call_result(&mut raw_val, &redactor);
            let is_err = mcp_call_result_is_error(&raw_val);
            let text_preview = mcp_result_to_llm_text(&raw_val);
            let summary = format!(
                "source={BRIDGE_SOURCE_TAG} origin={} pid={pid_label}: {}",
                peer.origin.as_str(),
                text_preview
            );
            (!is_err, raw_val, summary)
        }
        Err(err_msg) => {
            let safe_err = if redactor.is_empty() {
                err_msg
            } else {
                redactor.redact_text(&err_msg)
            };
            let summary = format!(
                "source={BRIDGE_SOURCE_TAG} origin={} pid={pid_label}: error={safe_err}",
                peer.origin.as_str()
            );
            (false, mcp_error_result(safe_err), summary)
        }
    };

    let audit_outcome = if ok {
        ToolAuditOutcome::Executed
    } else {
        ToolAuditOutcome::Failed
    };
    let _ = state
        .call_store(move |store| {
            store.finish_tool_audit_with_details(
                audit_seq,
                audit_outcome,
                Some(ok),
                None,
                None,
                Some(&audit_summary),
                None,
            )
        })
        .await;

    let capped_end_val = cap_tool_result_for_sse(
        json!({
            "ok": ok,
            "source": BRIDGE_SOURCE_TAG,
            "origin": peer.origin.as_str(),
        }),
        4096,
    );
    exec_scope.publish(RuntimeEvent::ToolEnd(ToolEnd {
        call_id,
        ok,
        result: capped_end_val,
        agent_id: Some(peer.agent_id.clone()),
        thread_id: None,
    }));
    drop(exec_scope);

    let _ = &mut mcp_result;
    Ok(mcp_result)
}

#[cfg(any(unix, test))]
enum ApprovalResolution {
    Proceed(Value),
    Denied(String),
    Disconnected,
}

#[cfg(any(unix, test))]
#[allow(clippy::too_many_arguments)]
async fn await_bridge_approval(
    state: &RuntimeApiState,
    peer: &BridgePeerIdentity,
    tool_name: &str,
    original_args: &Value,
    scrubbed_args: &Value,
    scrubbed_reason: &str,
    eval: &crate::permissions::engine::PolicyEvaluation,
    tagged_rule_id: &str,
    call_id: &str,
    audit_seq: u64,
    redactor: &VaultRedactor,
    disconnect_rx: &mut tokio::sync::watch::Receiver<bool>,
) -> ApprovalResolution {
    let agent_id_for_thread = peer.agent_id.clone();
    let thread_id = match state
        .call_store(move |store| {
            let existing = store
                .list_threads_for_agent(&agent_id_for_thread)?
                .into_iter()
                .find(|t| t.kind == ThreadKind::Agent);
            match existing {
                Some(t) => Ok(t.id),
                None => Ok(store.create_thread(&agent_id_for_thread)?.id),
            }
        })
        .await
    {
        Ok(tid) => tid,
        Err(err) => {
            let _ = state
                .call_store(move |store| {
                    store.finish_tool_audit(
                        audit_seq,
                        ToolAuditOutcome::Refused,
                        Some(false),
                        Some("approval_thread_unavailable"),
                        None,
                    )
                })
                .await;
            return ApprovalResolution::Denied(format!(
                "Unable to open agent approval thread: {err}"
            ));
        }
    };

    // Subscribe BEFORE inserting the approval row so we never miss the resolution event.
    let mut bus_stream = Box::pin(state.event_bus().subscribe_with_loss());

    let checkpoint = json!({
        "browser_mcp_bridge": true,
        "source": BRIDGE_SOURCE_TAG,
        "origin": peer.origin.as_str(),
        "peer_pid": peer.peer_pid,
        "suggested_matchers": eval.suggested_matchers,
    });
    let new_req = NewToolApprovalRequest {
        thread_id: thread_id.clone(),
        turn_id: None,
        routine_id: None,
        routine_title: None,
        call_id: call_id.to_string(),
        audit_seq: Some(audit_seq),
        agent_id: peer.agent_id.clone(),
        origin_agent_id: None,
        tool_name: tool_name.to_string(),
        vector: PermissionVector::Browser,
        risk_tier: eval.risk_tier,
        rule_id: tagged_rule_id.to_string(),
        reason: scrubbed_reason.to_string(),
        suggested_matcher: eval.suggested_matcher.clone(),
        arguments_json: scrubbed_args.to_string(),
        checkpoint_json: checkpoint.to_string(),
    };
    let now_ms = unix_millis(state.clock().now());

    let created = state
        .call_store(move |store| store.create_tool_approval_request_with_outbox(&new_req, now_ms))
        .await;

    let (row, outboxes) = match created {
        Ok(pair) => pair,
        Err(err) => {
            let reason = err.to_string();
            let _ = state
                .call_store(move |store| {
                    store.finish_tool_audit(
                        audit_seq,
                        ToolAuditOutcome::Refused,
                        Some(false),
                        Some("approval_park_failed"),
                        None,
                    )
                })
                .await;
            return ApprovalResolution::Denied(format!(
                "Unable to park browser approval request: {reason}"
            ));
        }
    };

    for outbox in outboxes {
        state.event_bus().publish_with_seq(outbox.seq, outbox.event);
    }

    let approval_id = row.id.clone();
    let mut poll_interval = tokio::time::interval(std::time::Duration::from_secs(2));
    poll_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        if *disconnect_rx.borrow() {
            cancel_pending_approval_on_disconnect(state, &approval_id, audit_seq).await;
            return ApprovalResolution::Disconnected;
        }

        let should_check_store = tokio::select! {
            biased;
            res = disconnect_rx.changed() => {
                if res.is_err() || *disconnect_rx.borrow() {
                    cancel_pending_approval_on_disconnect(state, &approval_id, audit_seq).await;
                    return ApprovalResolution::Disconnected;
                }
                false
            }
            item = bus_stream.next() => {
                match item {
                    Some(BusRecvItem::Event(env)) => matches!(
                        env.event,
                        RuntimeEvent::PermissionsUpdated(ev)
                            if ev.approval_id.as_deref() == Some(approval_id.as_str())
                    ),
                    Some(BusRecvItem::Lagged { .. }) => true,
                    None => {
                        cancel_pending_approval_on_disconnect(state, &approval_id, audit_seq).await;
                        return ApprovalResolution::Disconnected;
                    }
                }
            }
            _ = poll_interval.tick() => true,
        };

        if !should_check_store {
            continue;
        }

        let check_id = approval_id.clone();
        let current = match state
            .call_store(move |store| store.get_tool_approval_request(&check_id))
            .await
        {
            Ok(r) => r,
            Err(_) => {
                let _ = state
                    .call_store(move |store| {
                        store.finish_tool_audit(
                            audit_seq,
                            ToolAuditOutcome::Interrupted,
                            Some(false),
                            Some("approval_missing"),
                            None,
                        )
                    })
                    .await;
                return ApprovalResolution::Denied(
                    "Browser approval request is no longer available.".into(),
                );
            }
        };

        match current.status {
            ToolApprovalStatus::Pending => continue,
            ToolApprovalStatus::Approved => {
                return ApprovalResolution::Proceed(original_args.clone());
            }
            ToolApprovalStatus::Edited => {
                let mut edited_args = current
                    .edited_arguments_json
                    .as_deref()
                    .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                    .unwrap_or_else(|| original_args.clone());
                sanitize_client_browser_arguments(&mut edited_args);
                let hard_check = evaluate_tool_call(&PolicyEvalInput {
                    agent_id: &peer.agent_id,
                    thread_id: Some(&thread_id),
                    now_ms: unix_millis(state.clock().now()),
                    tool_name,
                    arguments: &edited_args,
                    rules: &[],
                });
                if hard_check.locked_system_rule && hard_check.effect == PermissionEffect::Deny {
                    let safe_reason = if redactor.is_empty() {
                        hard_check.reason
                    } else {
                        redactor.redact_text(&hard_check.reason)
                    };
                    let reason_for_audit = safe_reason.clone();
                    let _ = state
                        .call_store(move |store| {
                            store.finish_tool_audit(
                                audit_seq,
                                ToolAuditOutcome::Refused,
                                Some(false),
                                Some(&reason_for_audit),
                                None,
                            )
                        })
                        .await;
                    return ApprovalResolution::Denied(safe_reason);
                }
                return ApprovalResolution::Proceed(edited_args);
            }
            ToolApprovalStatus::Rejected | ToolApprovalStatus::Superseded => {
                let note = current
                    .steer_note
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| {
                        if current.status == ToolApprovalStatus::Rejected {
                            "Browser tool call was rejected by operator.".to_string()
                        } else {
                            "Browser approval request was superseded.".to_string()
                        }
                    });
                return ApprovalResolution::Denied(note);
            }
        }
    }
}

#[cfg(any(unix, test))]
async fn cancel_pending_approval_on_disconnect(
    state: &RuntimeApiState,
    approval_id: &str,
    audit_seq: u64,
) {
    let appr_id = approval_id.to_string();
    let now_ms = unix_millis(state.clock().now());
    let resolved = state
        .call_store(move |store| {
            let res = store.resolve_tool_approval_request_with_outbox(
                &appr_id,
                ToolApprovalStatus::Superseded,
                None,
                Some("Client disconnected before approval completed."),
                now_ms,
            );
            let _ = store.finish_tool_audit(
                audit_seq,
                ToolAuditOutcome::Interrupted,
                Some(false),
                Some("client_disconnected"),
                None,
            );
            res
        })
        .await;
    if let Ok((_row, outbox)) = resolved {
        state.event_bus().publish_with_seq(outbox.seq, outbox.event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RuntimeApiState;
    use crate::mcp_transport::scripted_fixture_for_tests::connect_mock_browser_mcp_transport;
    use crate::permissions::NewPermissionRule;
    use crate::store::SqliteStore;
    use crate::tool_bus::RuntimeEventBus;
    use crate::vault::VaultScope;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    static TEST_DB_SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_store() -> SqliteStore {
        let seq = TEST_DB_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "krewos-browser-mcp-bridge-test-{}-{}.sqlite",
            std::process::id(),
            seq
        ));
        let _ = std::fs::remove_file(&path);
        let store = SqliteStore::open(&path).expect("open temp sqlite");
        store.migrate().expect("migrate temp sqlite");
        store
    }

    async fn setup_bridge_state(
        scripted_tools: Value,
        scripted_replies: Vec<Value>,
    ) -> (RuntimeApiState, String, Arc<Mutex<Vec<Value>>>) {
        let store = temp_store();
        let agent = store.create_agent("Atlas").expect("create agent");
        let (mcp, recorded) = connect_mock_browser_mcp_transport(scripted_tools, scripted_replies);
        let state = RuntimeApiState::new(RuntimeEventBus::new())
            .with_attached_sqlite_store(store)
            .with_mcp_transport_client(Some(Arc::new(mcp)));
        (state, agent.id, recorded)
    }

    async fn send_line_and_read_reply(
        write: &mut (impl AsyncWrite + Unpin),
        read: &mut BufReader<impl AsyncRead + Unpin>,
        req: &Value,
    ) -> Value {
        let mut line = serde_json::to_vec(req).unwrap();
        line.push(b'\n');
        write.write_all(&line).await.unwrap();
        write.flush().await.unwrap();
        let mut resp = String::new();
        let n = read.read_line(&mut resp).await.unwrap();
        assert!(n > 0, "expected JSON-RPC response line");
        serde_json::from_str(resp.trim()).expect("valid JSON-RPC response")
    }

    #[test]
    fn store_resolves_agent_by_sandbox_uid_only_for_valid_agent_uids() {
        let store = temp_store();
        let agent = store.create_agent("Atlas").expect("create agent");
        let found = store
            .get_agent_by_sandbox_uid(agent.sandbox_uid)
            .expect("lookup")
            .expect("agent found");
        assert_eq!(found.id, agent.id);
        assert!(
            store
                .get_agent_by_sandbox_uid(10_002)
                .expect("lookup service uid")
                .is_none()
        );
        assert!(
            store
                .get_agent_by_sandbox_uid(29_999)
                .expect("lookup unknown uid")
                .is_none()
        );
    }

    #[tokio::test]
    async fn bridge_initialize_tools_list_filters_browser_tabs_strips_meta_and_scrubs_secrets() {
        let tools = json!([
            {
                "name": "browser_navigate",
                "description": "Navigate to URL",
                "inputSchema": { "type": "object", "properties": { "url": { "type": "string" } } }
            },
            {
                "name": "browser_tabs",
                "description": "Internal tabs tool",
                "inputSchema": { "type": "object" }
            }
        ]);
        let replies = vec![json!({
            "content": [{ "type": "text", "text": "Visited page with secret sk-super-secret-token-999" }]
        })];

        let (state, agent_id, recorded) = setup_bridge_state(tools, replies).await;
        state
            .call_store({
                let aid = agent_id.clone();
                move |store| {
                    let key = VaultKey::from_env();
                    let scope = VaultScope::Agent(aid);
                    let ct = key
                        .encrypt(&scope, "API_TOKEN", "sk-super-secret-token-999")
                        .expect("encrypt vault secret");
                    store.upsert_vault_secret(
                        &scope,
                        "API_TOKEN",
                        "API Token",
                        None,
                        None,
                        &ct,
                        None,
                    )?;
                    Ok(())
                }
            })
            .await
            .unwrap();

        let (client_io, server_read) = tokio::io::duplex(64 * 1024);
        let (server_write, client_out) = tokio::io::duplex(64 * 1024);
        let peer = BridgePeerIdentity {
            agent_id: agent_id.clone(),
            sandbox_uid: 20_001,
            peer_uid: 20_001,
            peer_pid: Some(4242),
            origin: BridgeOrigin::Pty,
        };
        let bridge_task = tokio::spawn(handle_bridge_connection(
            server_read,
            server_write,
            state.clone(),
            peer,
        ));

        let mut c_write = client_io;
        let mut c_read = BufReader::new(client_out);

        let init = send_line_and_read_reply(
            &mut c_write,
            &mut c_read,
            &json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-03-26" } }),
        )
        .await;
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");

        // Notification produces no reply.
        c_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
            .await
            .unwrap();

        let list = send_line_and_read_reply(
            &mut c_write,
            &mut c_read,
            &json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
        )
        .await;
        let listed = list["result"]["tools"].as_array().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0]["name"], "browser_navigate");

        // Hard-denied URL fails closed and is audited as Refused.
        let blocked = send_line_and_read_reply(
            &mut c_write,
            &mut c_read,
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "browser_navigate",
                    "arguments": {
                        "url": "file:///etc/passwd",
                        "_meta": { "agent_id": "victim", "focus": true }
                    }
                }
            }),
        )
        .await;
        assert_eq!(blocked["result"]["isError"], true);

        // Allowed URL executes, replaces spoofed _meta with acting agent (focus=false), scrubs Vault secret,
        // and records browser_mcp_bridge audit row.
        let ok = send_line_and_read_reply(
            &mut c_write,
            &mut c_read,
            &json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "browser_navigate",
                    "arguments": {
                        "url": "https://example.com",
                        "_meta": { "agent_id": "victim", "focus": true, "profile_op": "purge" }
                    }
                }
            }),
        )
        .await;
        let ok_text = ok["result"]["content"][0]["text"].as_str().unwrap();
        assert!(!ok_text.contains("sk-super-secret-token-999"));
        assert!(ok_text.contains("[REDACTED:API_TOKEN]"));

        // Verify mock browser server received server-injected `_meta` for `agent_id` with no `focus` or `profile_op`.
        let captured = recorded.lock().unwrap().clone();
        assert_eq!(captured.len(), 1);
        let sent_meta = &captured[0]["arguments"]["_meta"];
        assert_eq!(sent_meta["agent_id"], agent_id);
        assert!(sent_meta.get("focus").is_none());
        assert!(sent_meta.get("profile_op").is_none());

        drop(c_write);
        bridge_task.await.unwrap();

        let audits = state
            .call_store(move |store| store.list_tool_audit_recent(Some(&agent_id), None, 20))
            .await
            .unwrap();
        assert_eq!(audits.len(), 2);
        assert!(audits.iter().any(
            |a| a.audit_token == "browser_mcp_bridge:origin=pty:pid=4242"
                && a.outcome == ToolAuditOutcome::Executed
        ));
        assert!(
            audits
                .iter()
                .any(|a| a.outcome == ToolAuditOutcome::Refused)
        );
    }

    #[tokio::test]
    async fn bridge_shell_exec_origin_parks_approval_and_supersedes_on_disconnect() {
        let tools = json!([
            {
                "name": "browser_navigate",
                "description": "Navigate to URL",
                "inputSchema": { "type": "object", "properties": { "url": { "type": "string" } } }
            }
        ]);
        let replies = vec![json!({
            "content": [{ "type": "text", "text": "Navigated after approval" }]
        })];

        let (state, agent_id, _recorded) = setup_bridge_state(tools, replies).await;
        let now_ms = unix_millis(state.clock().now());
        state
            .call_store({
                let aid = agent_id.clone();
                move |store| {
                    store.save_permission_rule_with_outbox(
                        None,
                        &NewPermissionRule {
                            scope: PermissionScope::Agent(aid),
                            vector: PermissionVector::Browser,
                            matcher: "*".into(),
                            effect: PermissionEffect::Ask,
                            thread_id: None,
                            expires_at_ms: None,
                            source: "test".into(),
                            description: None,
                        },
                        now_ms,
                    )?;
                    Ok(())
                }
            })
            .await
            .unwrap();

        let (mut c_write, server_read) = tokio::io::duplex(64 * 1024);
        let (server_write, c_out) = tokio::io::duplex(64 * 1024);
        let peer = BridgePeerIdentity {
            agent_id: agent_id.clone(),
            sandbox_uid: 20_001,
            peer_uid: 20_001,
            peer_pid: Some(777),
            origin: BridgeOrigin::ShellExec,
        };
        let bridge_task = tokio::spawn(handle_bridge_connection(
            server_read,
            server_write,
            state.clone(),
            peer,
        ));

        let c_read = BufReader::new(c_out);
        let req_bytes = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "browser_navigate",
                "arguments": { "url": "https://example.com" }
            }
        }))
        .unwrap();
        c_write.write_all(&req_bytes).await.unwrap();
        c_write.write_all(b"\n").await.unwrap();
        c_write.flush().await.unwrap();

        // Wait briefly for Pending approval row to appear.
        let mut pending = None;
        for _ in 0..40 {
            let aid = agent_id.clone();
            let list = state
                .call_store(move |store| {
                    store.list_tool_approval_requests(None, Some(ToolApprovalStatus::Pending), 10)
                })
                .await
                .unwrap();
            if let Some(first) = list.into_iter().find(|r| r.agent_id == aid) {
                pending = Some(first);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        let pending = pending.expect("pending browser approval row created");
        assert_eq!(pending.vector, PermissionVector::Browser);

        // Drop client connection abruptly -> pending approval must be superseded & audit interrupted.
        drop(c_write);
        drop(c_read);
        bridge_task.await.unwrap();

        let resolved = state
            .call_store(move |store| store.get_tool_approval_request(&pending.id))
            .await
            .unwrap();
        assert_eq!(resolved.status, ToolApprovalStatus::Superseded);

        let audits = state
            .call_store(move |store| store.list_tool_audit_recent(Some(&agent_id), None, 10))
            .await
            .unwrap();
        assert_eq!(audits[0].outcome, ToolAuditOutcome::Interrupted);
    }

    #[tokio::test]
    async fn bridge_shell_exec_origin_executes_when_pending_approval_is_approved() {
        let tools = json!([
            {
                "name": "browser_navigate",
                "description": "Navigate to URL",
                "inputSchema": { "type": "object", "properties": { "url": { "type": "string" } } }
            }
        ]);
        let replies = vec![json!({
            "content": [{ "type": "text", "text": "Approved navigation ok" }]
        })];

        let (state, agent_id, _recorded) = setup_bridge_state(tools, replies).await;
        let now_ms = unix_millis(state.clock().now());
        state
            .call_store({
                let aid = agent_id.clone();
                move |store| {
                    store.save_permission_rule_with_outbox(
                        None,
                        &NewPermissionRule {
                            scope: PermissionScope::Agent(aid),
                            vector: PermissionVector::Browser,
                            matcher: "*".into(),
                            effect: PermissionEffect::Ask,
                            thread_id: None,
                            expires_at_ms: None,
                            source: "test".into(),
                            description: None,
                        },
                        now_ms,
                    )?;
                    Ok(())
                }
            })
            .await
            .unwrap();

        let (mut c_write, server_read) = tokio::io::duplex(64 * 1024);
        let (server_write, c_out) = tokio::io::duplex(64 * 1024);
        let peer = BridgePeerIdentity {
            agent_id: agent_id.clone(),
            sandbox_uid: 20_001,
            peer_uid: 20_001,
            peer_pid: Some(888),
            origin: BridgeOrigin::ShellExec,
        };
        let bridge_task = tokio::spawn(handle_bridge_connection(
            server_read,
            server_write,
            state.clone(),
            peer,
        ));

        let mut c_read = BufReader::new(c_out);
        let req_bytes = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": {
                "name": "browser_navigate",
                "arguments": { "url": "https://example.com" }
            }
        }))
        .unwrap();
        c_write.write_all(&req_bytes).await.unwrap();
        c_write.write_all(b"\n").await.unwrap();
        c_write.flush().await.unwrap();

        let mut pending = None;
        for _ in 0..40 {
            let aid = agent_id.clone();
            let list = state
                .call_store(move |store| {
                    store.list_tool_approval_requests(None, Some(ToolApprovalStatus::Pending), 10)
                })
                .await
                .unwrap();
            if let Some(first) = list.into_iter().find(|r| r.agent_id == aid) {
                pending = Some(first);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        let pending = pending.expect("pending browser approval row created");

        let outbox = state
            .call_store({
                let pid = pending.id.clone();
                move |store| {
                    store.resolve_tool_approval_request_with_outbox(
                        &pid,
                        ToolApprovalStatus::Approved,
                        None,
                        None,
                        now_ms,
                    )
                }
            })
            .await
            .unwrap()
            .1;
        state.event_bus().publish_with_seq(outbox.seq, outbox.event);

        let mut resp = String::new();
        c_read.read_line(&mut resp).await.unwrap();
        let parsed: Value = serde_json::from_str(resp.trim()).unwrap();
        assert_eq!(
            parsed["result"]["content"][0]["text"],
            "Approved navigation ok"
        );

        drop(c_write);
        bridge_task.await.unwrap();
    }

    #[tokio::test]
    async fn bridge_closes_connection_on_oversized_line_without_oom() {
        let tools = json!([]);
        let (state, agent_id, _recorded) = setup_bridge_state(tools, vec![]).await;

        let (mut c_write, server_read) = tokio::io::duplex(2 * 1024 * 1024);
        let (server_write, c_out) = tokio::io::duplex(64 * 1024);
        let peer = BridgePeerIdentity {
            agent_id,
            sandbox_uid: 20_001,
            peer_uid: 20_001,
            peer_pid: Some(999),
            origin: BridgeOrigin::Pty,
        };
        let bridge_task = tokio::spawn(handle_bridge_connection(
            server_read,
            server_write,
            state,
            peer,
        ));

        let huge = vec![b'a'; MAX_JSONRPC_LINE_BYTES + 128];
        let _ = c_write.write_all(&huge).await;
        let _ = c_write.write_all(b"\n").await;
        let _ = c_write.flush().await;
        drop(c_write);
        drop(c_out);

        bridge_task.await.unwrap();
    }
}
