//! Per-`(agent_id, project_root, language)` sandboxed LSP client pool with LRU eviction (`max = 3`),
//! 3-minute idle TTL reaper, `didOpen`/`didChange`/`didSave` document sync, and pull/push diagnostics.

use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, BufReader, BufWriter};
use tokio::process::{Child, ChildStdin};
use tokio::sync::{Mutex as AsyncMutex, Notify, oneshot, watch};

use crate::lsp::protocol::{
    file_path_to_uri, read_lsp_message, uri_to_file_path, write_lsp_message,
};
use crate::lsp::provision::{
    KREWOS_LSP_CLANGD_CONFIG, KREWOS_LSP_XDG_CONFIG_DIR, LspProvisioner, ProvisionStatus,
};
use crate::lsp::servers::{
    LspLanguage, detect_lsp_language, detect_manifest_language, resolve_project_root,
};
use crate::shell_exec::{SandboxIdentity, ShellExecConfig};

pub const DEFAULT_MAX_ACTIVE_LSP_SERVERS: usize = 3;
pub const DEFAULT_LSP_IDLE_TTL: Duration = Duration::from_secs(180);
pub const POST_EDIT_LSP_SETTLE_QUIET: Duration = Duration::from_millis(150);
pub const POST_EDIT_LSP_MAX_WAIT: Duration = Duration::from_millis(1_500);
pub const BATCH_POST_EDIT_LSP_MAX_WAIT: Duration = Duration::from_millis(2_000);
pub const EXPLICIT_LSP_MAX_WAIT: Duration = Duration::from_secs(8);
pub const POST_EDIT_MAX_DIAGNOSTICS: usize = 20;

const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(8);
const GRACEFUL_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(350);
const REAPER_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspDiagnosticItem {
    /// LSP DiagnosticSeverity (`1` = Error, `2` = Warning, `3` = Info, `4` = Hint).
    pub severity: u8,
    pub line_0: u32,
    pub col_utf16: u32,
    pub code: Option<String>,
    pub source: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspLocationRaw {
    pub uri: String,
    pub line_0: u32,
    pub col_utf16: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspSymbolRaw {
    pub name: String,
    pub kind: &'static str,
    pub detail: Option<String>,
    pub line_0: u32,
    pub col_utf16: u32,
    pub end_line_0: u32,
    pub container: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspWorkspaceSymbolRaw {
    pub name: String,
    pub kind: &'static str,
    pub uri: String,
    pub line_0: u32,
    pub col_utf16: u32,
    pub container: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LspAcquireError {
    Disabled,
    UnsupportedLanguage,
    Installing {
        language: LspLanguage,
        server: &'static str,
    },
    Unavailable {
        language: LspLanguage,
        detail: String,
    },
    Protocol(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct LspPoolKey {
    agent_id: String,
    project_root: PathBuf,
    language: LspLanguage,
}

#[derive(Debug, Clone, Default)]
struct CachedFileDiagnostics {
    seq: u64,
    items: Vec<LspDiagnosticItem>,
}

#[derive(Debug, Clone)]
struct OpenDocState {
    version: i32,
    sha256: [u8; 32],
}

type PendingLspMap = HashMap<u64, oneshot::Sender<Result<Value, String>>>;

struct LspClient {
    pid: Option<u32>,
    writer: Arc<AsyncMutex<BufWriter<ChildStdin>>>,
    child: AsyncMutex<Child>,
    next_id: AtomicU64,
    pending: Arc<Mutex<PendingLspMap>>,
    diagnostics: Arc<Mutex<HashMap<PathBuf, CachedFileDiagnostics>>>,
    diag_notify: Arc<Notify>,
    open_docs: AsyncMutex<HashMap<PathBuf, OpenDocState>>,
    supports_pull_diagnostics: bool,
    closed: Arc<AtomicBool>,
    in_use: AtomicUsize,
    last_used: Mutex<Instant>,
}

struct LspClientLease {
    client: Arc<LspClient>,
}

impl LspClientLease {
    fn new(client: Arc<LspClient>) -> Self {
        client.in_use.fetch_add(1, Ordering::Relaxed);
        client.touch();
        Self { client }
    }
}

impl std::ops::Deref for LspClientLease {
    type Target = LspClient;

    fn deref(&self) -> &Self::Target {
        &self.client
    }
}

impl Drop for LspClientLease {
    fn drop(&mut self) {
        self.client.touch();
        self.client.in_use.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Drop for LspClient {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Relaxed);
        kill_process_group_best_effort(self.pid);
    }
}

#[cfg(unix)]
fn kill_process_group_best_effort(pid: Option<u32>) {
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;

    let Some(raw) = pid else {
        return;
    };
    let Ok(pgid) = i32::try_from(raw) else {
        return;
    };
    if pgid > 0 {
        let _ = kill(Pid::from_raw(-pgid), Signal::SIGKILL);
        let _ = kill(Pid::from_raw(pgid), Signal::SIGKILL);
    }
}

#[cfg(not(unix))]
fn kill_process_group_best_effort(_pid: Option<u32>) {}

fn normalize_diag_path_key(uri: &str) -> Option<PathBuf> {
    let path = uri_to_file_path(uri)?;
    Some(fs::canonicalize(&path).unwrap_or(path))
}

const RUST_LSP_TOOLCHAIN_ENV: &[&str] = &[
    "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER",
    "CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER",
    "LIBCLANG_PATH",
];

fn lsp_language_extra_env(
    lang: LspLanguage,
    clangd_config_exists: bool,
    lookup: impl Fn(&str) -> Option<String>,
) -> Vec<(&'static str, String)> {
    match lang {
        LspLanguage::Go => vec![("GOTOOLCHAIN", "local".to_string())],
        LspLanguage::Cpp if clangd_config_exists => {
            vec![("XDG_CONFIG_HOME", KREWOS_LSP_XDG_CONFIG_DIR.to_string())]
        }
        LspLanguage::Rust => RUST_LSP_TOOLCHAIN_ENV
            .iter()
            .filter_map(|&key| {
                let val = lookup(key)?;
                (!val.trim().is_empty()).then_some((key, val))
            })
            .collect(),
        _ => Vec::new(),
    }
}

impl LspClient {
    async fn spawn_and_initialize(
        binary: &Path,
        lang: LspLanguage,
        search_path: &str,
        #[cfg_attr(not(unix), allow(unused_variables))] identity: SandboxIdentity,
        agent_root: &Path,
        project_root: &Path,
    ) -> Result<Arc<Self>, LspAcquireError> {
        let canon_agent = fs::canonicalize(agent_root).unwrap_or_else(|_| agent_root.to_path_buf());
        let canon_project =
            fs::canonicalize(project_root).unwrap_or_else(|_| project_root.to_path_buf());
        let root_uri = file_path_to_uri(&canon_project)
            .map_err(|e| LspAcquireError::Protocol(e.to_string()))?;

        let mut cmd = tokio::process::Command::new(binary);
        cmd.args(lang.server_args())
            .env_clear()
            .env("PATH", search_path)
            .env("HOME", &canon_agent)
            .env("TMPDIR", "/tmp")
            .env("LANG", "C.UTF-8")
            .env("NO_COLOR", "1")
            .current_dir(&canon_project)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for (key, val) in lsp_language_extra_env(
            lang,
            Path::new(KREWOS_LSP_CLANGD_CONFIG).is_file(),
            |name| std::env::var(name).ok(),
        ) {
            cmd.env(key, val);
        }

        #[cfg(unix)]
        {
            use nix::libc;
            cmd.process_group(0);
            if let SandboxIdentity::SwitchTo { uid, gid } = identity {
                cmd.gid(gid.get()).uid(uid.get());
            }
            // SAFETY: `umask` and `setrlimit` are async-signal-safe POSIX syscalls invoked in the
            // forked child before `exec` without heap allocation or locks.
            unsafe {
                cmd.pre_exec(|| {
                    libc::umask(0o007);
                    let nofile = libc::rlimit {
                        rlim_cur: libc::rlim_t::from(crate::shell_exec::SHELL_EXEC_NOFILE_MAX),
                        rlim_max: libc::rlim_t::from(crate::shell_exec::SHELL_EXEC_NOFILE_MAX),
                    };
                    let _ = libc::setrlimit(libc::RLIMIT_NOFILE, &nofile);
                    let nproc = libc::rlimit {
                        rlim_cur: libc::rlim_t::from(
                            crate::shell_exec::SHELL_EXEC_NPROC_MAX_DEFAULT,
                        ),
                        rlim_max: libc::rlim_t::from(
                            crate::shell_exec::SHELL_EXEC_NPROC_MAX_DEFAULT,
                        ),
                    };
                    let _ = libc::setrlimit(libc::RLIMIT_NPROC, &nproc);
                    Ok(())
                });
            }
        }

        let mut child = cmd.spawn().map_err(|e| LspAcquireError::Unavailable {
            language: lang,
            detail: format!("failed to spawn {}: {e}", lang.server_binary()),
        })?;
        let pid = child.id();
        let Some(stdin) = child.stdin.take() else {
            kill_process_group_best_effort(pid);
            return Err(LspAcquireError::Protocol(
                "missing child stdin pipe".to_string(),
            ));
        };
        let Some(stdout) = child.stdout.take() else {
            kill_process_group_best_effort(pid);
            return Err(LspAcquireError::Protocol(
                "missing child stdout pipe".to_string(),
            ));
        };
        if let Some(mut stderr) = child.stderr.take() {
            // Continuously drain stderr so chatty servers never block on a full OS pipe buffer.
            tokio::spawn(async move {
                let mut discard = [0u8; 4096];
                while let Ok(n) = stderr.read(&mut discard).await {
                    if n == 0 {
                        break;
                    }
                }
            });
        }

        let writer = Arc::new(AsyncMutex::new(BufWriter::new(stdin)));
        let pending: Arc<Mutex<PendingLspMap>> = Arc::new(Mutex::new(HashMap::new()));
        let diagnostics: Arc<Mutex<HashMap<PathBuf, CachedFileDiagnostics>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let diag_notify = Arc::new(Notify::new());
        let closed = Arc::new(AtomicBool::new(false));

        // Spawn stdout reader loop (handles responses, push diagnostics, and server->client requests).
        {
            let pending_clone = Arc::clone(&pending);
            let diagnostics_clone = Arc::clone(&diagnostics);
            let diag_notify_clone = Arc::clone(&diag_notify);
            let closed_clone = Arc::clone(&closed);
            let writer_for_replies = Arc::clone(&writer);
            let ws_folder_uri = root_uri.clone();
            let ws_folder_name = canon_project
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("workspace")
                .to_string();

            tokio::spawn(async move {
                let mut reader = BufReader::new(stdout);
                loop {
                    match read_lsp_message(&mut reader).await {
                        Ok(Some(msg)) => {
                            let has_method = msg.get("method").and_then(Value::as_str);
                            let has_id = msg.get("id").cloned();

                            match (has_method, has_id) {
                                // Server -> Client request: reply immediately so server never stalls!
                                (Some(method), Some(req_id)) => {
                                    let reply_result = match method {
                                        "workspace/configuration" => {
                                            let count = msg
                                                .pointer("/params/items")
                                                .and_then(Value::as_array)
                                                .map_or(1, Vec::len);
                                            Value::Array(vec![Value::Null; count])
                                        }
                                        "workspace/workspaceFolders" => json!([{
                                            "uri": ws_folder_uri,
                                            "name": ws_folder_name,
                                        }]),
                                        "workspace/applyEdit" => json!({
                                            "applied": false,
                                            "failureReason": "KrewOS LSP bridge is read-only"
                                        }),
                                        _ => Value::Null,
                                    };
                                    let reply = json!({
                                        "jsonrpc": "2.0",
                                        "id": req_id,
                                        "result": reply_result,
                                    });
                                    let writer_task = Arc::clone(&writer_for_replies);
                                    tokio::spawn(async move {
                                        let mut guard = writer_task.lock().await;
                                        let _ = write_lsp_message(&mut *guard, &reply).await;
                                    });
                                }
                                // Response to our request:
                                (None, Some(resp_id)) => {
                                    if let Some(id_num) = resp_id.as_u64() {
                                        let tx = {
                                            let mut guard = match pending_clone.lock() {
                                                Ok(g) => g,
                                                Err(p) => p.into_inner(),
                                            };
                                            guard.remove(&id_num)
                                        };
                                        if let Some(sender) = tx {
                                            if let Some(err_obj) = msg.get("error") {
                                                let err_msg = err_obj
                                                    .get("message")
                                                    .and_then(Value::as_str)
                                                    .map_or_else(
                                                        || err_obj.to_string(),
                                                        str::to_string,
                                                    );
                                                let _ = sender.send(Err(err_msg));
                                            } else {
                                                let result = msg
                                                    .get("result")
                                                    .cloned()
                                                    .unwrap_or(Value::Null);
                                                let _ = sender.send(Ok(result));
                                            }
                                        }
                                    }
                                }
                                // Server notification:
                                (Some("textDocument/publishDiagnostics"), None) => {
                                    if let Some(uri) =
                                        msg.pointer("/params/uri").and_then(Value::as_str)
                                        && let Some(key_path) = normalize_diag_path_key(uri)
                                    {
                                        let items = msg
                                            .pointer("/params/diagnostics")
                                            .map(parse_diagnostic_items)
                                            .unwrap_or_default();
                                        {
                                            let mut guard = match diagnostics_clone.lock() {
                                                Ok(g) => g,
                                                Err(p) => p.into_inner(),
                                            };
                                            let entry = guard.entry(key_path).or_default();
                                            entry.seq = entry.seq.saturating_add(1);
                                            entry.items = items;
                                        }
                                        diag_notify_clone.notify_waiters();
                                    }
                                }
                                _ => {}
                            }
                        }
                        Ok(None) | Err(_) => {
                            closed_clone.store(true, Ordering::Relaxed);
                            let waiters: Vec<_> = {
                                let mut guard = match pending_clone.lock() {
                                    Ok(g) => g,
                                    Err(p) => p.into_inner(),
                                };
                                guard.drain().map(|(_, tx)| tx).collect()
                            };
                            for tx in waiters {
                                let _ = tx.send(Err("lsp server closed stream".to_string()));
                            }
                            diag_notify_clone.notify_waiters();
                            break;
                        }
                    }
                }
            });
        }

        let mut client = Self {
            pid,
            writer,
            child: AsyncMutex::new(child),
            next_id: AtomicU64::new(1),
            pending,
            diagnostics,
            diag_notify,
            open_docs: AsyncMutex::new(HashMap::new()),
            supports_pull_diagnostics: false,
            closed,
            in_use: AtomicUsize::new(0),
            last_used: Mutex::new(Instant::now()),
        };

        let folder_name = canon_project
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("workspace");

        let mut init_params = json!({
            "processId": std::process::id(),
            "rootUri": root_uri,
            "workspaceFolders": [{
                "uri": root_uri,
                "name": folder_name,
            }],
            "capabilities": {
                "workspace": {
                    "configuration": true,
                    "workspaceFolders": true,
                    "symbol": { "dynamicRegistration": false },
                    "didChangeWatchedFiles": {
                        "dynamicRegistration": true,
                        "relativePatternSupport": true
                    }
                },
                "textDocument": {
                    "synchronization": {
                        "dynamicRegistration": false,
                        "willSave": false,
                        "willSaveWaitUntil": false,
                        "didSave": true
                    },
                    "publishDiagnostics": {
                        "relatedInformation": true,
                        "versionSupport": true
                    },
                    "diagnostic": {
                        "dynamicRegistration": false
                    },
                    "definition": {
                        "dynamicRegistration": false,
                        "linkSupport": true
                    },
                    "references": {
                        "dynamicRegistration": false
                    },
                    "hover": {
                        "dynamicRegistration": false,
                        "contentFormat": ["markdown", "plaintext"]
                    },
                    "documentSymbol": {
                        "dynamicRegistration": false,
                        "hierarchicalDocumentSymbolSupport": true
                    }
                }
            }
        });
        if lang == LspLanguage::Rust
            && let Some(obj) = init_params.as_object_mut()
        {
            // Disable automatic `build.rs` and procedural macro execution during zero-conf LSP
            // diagnostics so inspecting untrusted workspace Rust code never executes arbitrary code.
            obj.insert(
                "initializationOptions".to_string(),
                json!({
                    "cargo": {
                        "buildScripts": {
                            "enable": false
                        }
                    },
                    "procMacro": {
                        "enable": false
                    }
                }),
            );
        } else if lang == LspLanguage::TypeScript
            && let Some(obj) = init_params.as_object_mut()
        {
            let mut tsserver_opts = serde_json::Map::new();
            // Delegate file watching via `workspace/didChangeWatchedFiles` and force a single
            // semantic `tsserver` (`useSyntaxServer = "never"`): in `typescript-language-server`
            // v6, `"auto"` spawns both a syntax and semantic `tsserver` whose overlapping watcher
            // IDs overwrite each other in `WatchEventManager` (and doubles memory/NPROC usage).
            tsserver_opts.insert("useClientFileWatcher".to_string(), Value::Bool(true));
            tsserver_opts.insert(
                "useSyntaxServer".to_string(),
                Value::String("never".to_string()),
            );
            if let Some(tsserver_js) = crate::lsp::provision::resolve_tsserver_fallback_path(binary)
            {
                let ts_path = tsserver_js.to_string_lossy().into_owned();
                tsserver_opts.insert("path".to_string(), Value::String(ts_path.clone()));
                tsserver_opts.insert("fallbackPath".to_string(), Value::String(ts_path));
            }
            obj.insert(
                "initializationOptions".to_string(),
                json!({
                    "tsserver": Value::Object(tsserver_opts),
                    "disableAutomaticTypingAcquisition": true,
                    "preferences": {
                        "disableAutomaticTypingAcquisition": true
                    }
                }),
            );
        }

        let init_result = client
            .request("initialize", init_params, INITIALIZE_TIMEOUT)
            .await
            .map_err(LspAcquireError::Protocol)?;

        client.supports_pull_diagnostics = init_result
            .pointer("/capabilities/diagnosticProvider")
            .is_some_and(|v| !v.is_null() && v != &Value::Bool(false));

        client
            .notify("initialized", json!({}))
            .await
            .map_err(LspAcquireError::Protocol)?;

        Ok(Arc::new(client))
    }
}

impl LspClient {
    fn is_alive(&self) -> bool {
        !self.closed.load(Ordering::Relaxed)
    }

    fn touch(&self) {
        let mut guard = match self.last_used.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        *guard = Instant::now();
    }

    fn last_used_instant(&self) -> Instant {
        let guard = match self.last_used.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        *guard
    }

    fn active_uses(&self) -> usize {
        self.in_use.load(Ordering::Relaxed)
    }

    async fn notify(&self, method: &'static str, params: Value) -> Result<(), String> {
        let msg = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        let mut guard = self.writer.lock().await;
        write_lsp_message(&mut *guard, &msg)
            .await
            .map_err(|e| e.to_string())
    }

    async fn request(
        &self,
        method: &'static str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        if !self.is_alive() {
            return Err("lsp server is closed".to_string());
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut guard = match self.pending.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            guard.insert(id, tx);
        }
        let msg = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        {
            let mut guard = self.writer.lock().await;
            if let Err(err) = write_lsp_message(&mut *guard, &msg).await {
                let mut pend = match self.pending.lock() {
                    Ok(g) => g,
                    Err(p) => p.into_inner(),
                };
                pend.remove(&id);
                return Err(err.to_string());
            }
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err("lsp request cancelled".to_string()),
            Err(_) => {
                {
                    let mut pend = match self.pending.lock() {
                        Ok(g) => g,
                        Err(p) => p.into_inner(),
                    };
                    pend.remove(&id);
                }
                let _ = self.notify("$/cancelRequest", json!({ "id": id })).await;
                Err(format!("lsp '{method}' timed out"))
            }
        }
    }

    async fn shutdown_gracefully(&self) {
        self.closed.store(true, Ordering::Relaxed);
        let _ = self
            .request("shutdown", Value::Null, GRACEFUL_SHUTDOWN_TIMEOUT)
            .await;
        let _ = self.notify("exit", Value::Null).await;
        let mut child = self.child.lock().await;
        if tokio::time::timeout(Duration::from_millis(200), child.wait())
            .await
            .is_err()
        {
            kill_process_group_best_effort(self.pid);
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_millis(100), child.wait()).await;
        }
    }

    fn diag_seq(&self, canon_file: &Path) -> u64 {
        let guard = match self.diagnostics.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        guard.get(canon_file).map_or(0, |d| d.seq)
    }

    fn cached_diagnostics(&self, canon_file: &Path) -> Vec<LspDiagnosticItem> {
        let guard = match self.diagnostics.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        guard
            .get(canon_file)
            .map(|d| d.items.clone())
            .unwrap_or_default()
    }

    async fn sync_document(
        &self,
        canon_file: &Path,
        language_id: &'static str,
        text: &str,
        notify_save: bool,
    ) -> Result<(String, u64, bool), String> {
        let uri = file_path_to_uri(canon_file).map_err(|e| e.to_string())?;
        let digest: [u8; 32] = Sha256::digest(text.as_bytes()).into();
        let seq_before = self.diag_seq(canon_file);

        let mut docs = self.open_docs.lock().await;
        let mut sent_update = false;
        let mut newly_opened = false;
        match docs.get_mut(canon_file) {
            None => {
                docs.insert(
                    canon_file.to_path_buf(),
                    OpenDocState {
                        version: 1,
                        sha256: digest,
                    },
                );
                drop(docs);
                // Notify client-driven file watchers (e.g. `tsserver` `WatchEventManager` under
                // Bun/Docker where OS `fs.watch` can miss atomic hardlink creations) so newly
                // created source files immediately join `tsconfig.json` / workspace graphs.
                let _ = self
                    .notify(
                        "workspace/didChangeWatchedFiles",
                        json!({
                            "changes": [{
                                "uri": uri,
                                "type": 1
                            }]
                        }),
                    )
                    .await;
                self.notify(
                    "textDocument/didOpen",
                    json!({
                        "textDocument": {
                            "uri": uri,
                            "languageId": language_id,
                            "version": 1,
                            "text": text,
                        }
                    }),
                )
                .await?;
                sent_update = true;
                newly_opened = true;
            }
            Some(state) => {
                if state.sha256 != digest || notify_save {
                    state.version = state.version.saturating_add(1);
                    state.sha256 = digest;
                    let version = state.version;
                    drop(docs);
                    self.notify(
                        "textDocument/didChange",
                        json!({
                            "textDocument": {
                                "uri": uri,
                                "version": version,
                            },
                            "contentChanges": [{
                                "text": text,
                            }]
                        }),
                    )
                    .await?;
                    sent_update = true;
                }
            }
        }

        if notify_save {
            let _ = self
                .notify(
                    "textDocument/didSave",
                    json!({
                        "textDocument": { "uri": uri },
                        "text": text,
                    }),
                )
                .await;
            if !newly_opened {
                let _ = self
                    .notify(
                        "workspace/didChangeWatchedFiles",
                        json!({
                            "changes": [{
                                "uri": uri,
                                "type": 2
                            }]
                        }),
                    )
                    .await;
            }
        }

        Ok((uri, seq_before, sent_update))
    }

    async fn close_document(&self, canon_file: &Path) {
        let removed = self.open_docs.lock().await.remove(canon_file);
        let Ok(uri) = file_path_to_uri(canon_file) else {
            return;
        };
        if removed.is_some() {
            let _ = self
                .notify(
                    "textDocument/didClose",
                    json!({
                        "textDocument": { "uri": uri }
                    }),
                )
                .await;
        }
        let _ = self
            .notify(
                "workspace/didChangeWatchedFiles",
                json!({
                    "changes": [{
                        "uri": uri,
                        "type": 3
                    }]
                }),
            )
            .await;
    }

    async fn wait_for_diagnostics(
        &self,
        canon_file: &Path,
        uri: &str,
        seq_before: u64,
        sent_update: bool,
        settle_quiet: Duration,
        max_wait: Duration,
    ) -> Vec<LspDiagnosticItem> {
        if self.supports_pull_diagnostics
            && let Ok(resp) = self
                .request(
                    "textDocument/diagnostic",
                    json!({
                        "textDocument": { "uri": uri }
                    }),
                    max_wait,
                )
                .await
            && let Some(items_val) = resp.get("items")
        {
            let parsed = parse_diagnostic_items(items_val);
            let mut guard = match self.diagnostics.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            let entry = guard.entry(canon_file.to_path_buf()).or_default();
            entry.seq = entry.seq.saturating_add(1);
            entry.items = parsed.clone();
            return parsed;
        }

        if !sent_update && seq_before > 0 {
            return self.cached_diagnostics(canon_file);
        }

        let deadline = tokio::time::Instant::now() + max_wait;
        let mut last_seen_seq = seq_before;
        let mut received_fresh = false;

        loop {
            let mut notified = std::pin::pin!(self.diag_notify.notified());
            notified.as_mut().enable();
            let cur_seq = self.diag_seq(canon_file);
            if cur_seq > last_seen_seq {
                last_seen_seq = cur_seq;
                received_fresh = true;
            }
            if !self.is_alive() {
                break;
            }

            let now = tokio::time::Instant::now();
            if now >= deadline {
                break;
            }

            let step_deadline = if received_fresh {
                std::cmp::min(now + settle_quiet, deadline)
            } else {
                deadline
            };

            if tokio::time::timeout_at(step_deadline, notified)
                .await
                .is_err()
            {
                break;
            }
        }

        self.cached_diagnostics(canon_file)
    }
}

struct PoolEntry {
    client: Arc<LspClient>,
}

struct InflightGuard {
    inner: Arc<LspManagerInner>,
    key: Option<LspPoolKey>,
    tx: Option<watch::Sender<bool>>,
}

impl InflightGuard {
    fn finish(mut self) {
        self.cleanup();
    }

    fn cleanup(&mut self) {
        if let Some(key) = self.key.take() {
            let mut inflight = match self.inner.inflight.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            inflight.remove(&key);
        }
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(true);
        }
    }
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        self.cleanup();
    }
}

struct LspManagerInner {
    max_servers: usize,
    idle_ttl: Duration,
    provisioner: LspProvisioner,
    entries: AsyncMutex<HashMap<LspPoolKey, PoolEntry>>,
    inflight: Mutex<HashMap<LspPoolKey, watch::Receiver<bool>>>,
}

pub struct LspManager {
    inner: Arc<LspManagerInner>,
}

impl Default for LspManager {
    fn default() -> Self {
        Self::new()
    }
}

impl LspManager {
    pub fn new() -> Self {
        Self::with_limits(DEFAULT_MAX_ACTIVE_LSP_SERVERS, DEFAULT_LSP_IDLE_TTL)
    }

    pub fn with_limits(max_servers: usize, idle_ttl: Duration) -> Self {
        let inner = Arc::new(LspManagerInner {
            max_servers: max_servers.max(1),
            idle_ttl,
            provisioner: LspProvisioner::new(),
            entries: AsyncMutex::new(HashMap::new()),
            inflight: Mutex::new(HashMap::new()),
        });

        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let weak = Arc::downgrade(&inner);
            let tick = std::cmp::min(idle_ttl, REAPER_INTERVAL).max(Duration::from_millis(100));
            handle.spawn(async move {
                loop {
                    tokio::time::sleep(tick).await;
                    let Some(strong) = weak.upgrade() else {
                        break;
                    };
                    Self::reap_inner(&strong).await;
                }
            });
        }

        Self { inner }
    }

    async fn reap_inner(inner: &LspManagerInner) {
        let mut to_shutdown = Vec::new();
        {
            let mut entries = inner.entries.lock().await;
            let idle_ttl = inner.idle_ttl;
            let stale_keys: Vec<LspPoolKey> = entries
                .iter()
                .filter_map(|(k, v)| {
                    let is_idle_expired = v.client.active_uses() == 0
                        && v.client.last_used_instant().elapsed() >= idle_ttl;
                    if !v.client.is_alive() || is_idle_expired {
                        Some(k.clone())
                    } else {
                        None
                    }
                })
                .collect();
            for k in stale_keys {
                if let Some(entry) = entries.remove(&k) {
                    to_shutdown.push(entry.client);
                }
            }
        }
        for client in to_shutdown {
            client.shutdown_gracefully().await;
        }
    }

    pub async fn reap_idle(&self) {
        Self::reap_inner(&self.inner).await;
    }

    pub async fn active_server_count(&self) -> usize {
        let mut entries = self.inner.entries.lock().await;
        entries.retain(|_, v| v.client.is_alive());
        entries.len()
    }

    pub async fn active_server_pids(&self) -> Vec<u32> {
        let mut entries = self.inner.entries.lock().await;
        entries.retain(|_, v| v.client.is_alive());
        entries.values().filter_map(|v| v.client.pid).collect()
    }

    pub async fn purge_agent(&self, agent_id: &str) {
        let mut to_shutdown = Vec::new();
        {
            let mut entries = self.inner.entries.lock().await;
            let keys: Vec<LspPoolKey> = entries
                .keys()
                .filter(|k| k.agent_id == agent_id)
                .cloned()
                .collect();
            for k in keys {
                if let Some(entry) = entries.remove(&k) {
                    to_shutdown.push(entry.client);
                }
            }
        }
        for client in to_shutdown {
            client.shutdown_gracefully().await;
        }
    }

    pub async fn shutdown_all(&self) {
        let to_shutdown: Vec<Arc<LspClient>> = {
            let mut entries = self.inner.entries.lock().await;
            entries.drain().map(|(_, v)| v.client).collect()
        };
        for client in to_shutdown {
            client.shutdown_gracefully().await;
        }
    }

    async fn acquire_client(
        &self,
        config: &ShellExecConfig,
        agent_id: &str,
        agent_root: &Path,
        project_root: &Path,
        lang: LspLanguage,
    ) -> Result<LspClientLease, LspAcquireError> {
        if !config.lsp_enabled() {
            return Err(LspAcquireError::Disabled);
        }

        let key = LspPoolKey {
            agent_id: agent_id.to_string(),
            project_root: project_root.to_path_buf(),
            language: lang,
        };

        loop {
            {
                let mut entries = self.inner.entries.lock().await;
                if let Some(entry) = entries.get(&key) {
                    if entry.client.is_alive() {
                        return Ok(LspClientLease::new(Arc::clone(&entry.client)));
                    }
                    entries.remove(&key);
                }
            }

            let (wait_rx, inflight_guard) = {
                let mut inflight = match self.inner.inflight.lock() {
                    Ok(g) => g,
                    Err(p) => p.into_inner(),
                };
                if let Some(existing) = inflight.get(&key) {
                    (Some(existing.clone()), None)
                } else {
                    let (tx, rx) = watch::channel(false);
                    inflight.insert(key.clone(), rx);
                    (
                        None,
                        Some(InflightGuard {
                            inner: Arc::clone(&self.inner),
                            key: Some(key.clone()),
                            tx: Some(tx),
                        }),
                    )
                }
            };

            if let Some(mut rx) = wait_rx {
                let _ = rx.wait_for(|&done| done).await;
                continue;
            }
            let Some(inflight_guard) = inflight_guard else {
                continue;
            };

            // We own initialization for `key`.
            let spawn_res = match self.inner.provisioner.resolve_or_trigger(lang, config) {
                ProvisionStatus::Ready {
                    binary,
                    search_path,
                } => {
                    LspClient::spawn_and_initialize(
                        &binary,
                        lang,
                        &search_path,
                        config.identity(),
                        agent_root,
                        project_root,
                    )
                    .await
                }
                ProvisionStatus::Installing => Err(LspAcquireError::Installing {
                    language: lang,
                    server: lang.server_binary(),
                }),
                ProvisionStatus::Unavailable(detail) => Err(LspAcquireError::Unavailable {
                    language: lang,
                    detail,
                }),
            };

            let mut evicted = Vec::new();
            let lease_res = match spawn_res {
                Ok(client) => {
                    let lease = LspClientLease::new(Arc::clone(&client));
                    let mut entries = self.inner.entries.lock().await;
                    let idle_ttl = self.inner.idle_ttl;
                    let dead_or_idle: Vec<LspPoolKey> = entries
                        .iter()
                        .filter_map(|(k, v)| {
                            let is_idle_expired = v.client.active_uses() == 0
                                && v.client.last_used_instant().elapsed() >= idle_ttl;
                            if !v.client.is_alive() || is_idle_expired {
                                Some(k.clone())
                            } else {
                                None
                            }
                        })
                        .collect();
                    for k in dead_or_idle {
                        if let Some(old) = entries.remove(&k) {
                            evicted.push(old.client);
                        }
                    }
                    while entries.len() >= self.inner.max_servers {
                        // Prefer evicting idle (`active_uses == 0`) servers before any active server.
                        let Some(oldest_key) = entries
                            .iter()
                            .min_by_key(|(_, v)| {
                                (
                                    usize::from(v.client.active_uses() > 0),
                                    v.client.last_used_instant(),
                                )
                            })
                            .map(|(k, _)| k.clone())
                        else {
                            break;
                        };
                        if let Some(old) = entries.remove(&oldest_key) {
                            evicted.push(old.client);
                        }
                    }
                    entries.insert(key.clone(), PoolEntry { client });
                    Ok(lease)
                }
                Err(err) => Err(err),
            };

            inflight_guard.finish();

            for old in evicted {
                old.shutdown_gracefully().await;
            }

            return lease_res;
        }
    }

    async fn on_manifest_mutated(
        &self,
        agent_id: &str,
        agent_root: &Path,
        file_abs_path: &Path,
        manifest_lang: LspLanguage,
    ) {
        let canon_file =
            fs::canonicalize(file_abs_path).unwrap_or_else(|_| file_abs_path.to_path_buf());
        let expected_root = resolve_project_root(agent_root, &canon_file, manifest_lang);

        let mut to_evict = Vec::new();
        let mut to_notify = Vec::new();
        {
            let mut entries = self.inner.entries.lock().await;
            let stale_keys: Vec<LspPoolKey> = entries
                .iter()
                .filter_map(|(k, v)| {
                    if k.agent_id != agent_id || k.language != manifest_lang {
                        return None;
                    }
                    if !v.client.is_alive() {
                        return Some(k.clone());
                    }
                    let overlaps_ancestor_or_child = k.project_root != expected_root
                        && (k.project_root.starts_with(&expected_root)
                            || expected_root.starts_with(&k.project_root));
                    if overlaps_ancestor_or_child {
                        Some(k.clone())
                    } else {
                        if k.project_root == expected_root {
                            to_notify.push(Arc::clone(&v.client));
                        }
                        None
                    }
                })
                .collect();
            for k in stale_keys {
                if let Some(entry) = entries.remove(&k) {
                    to_evict.push(entry.client);
                }
            }
        }

        for client in to_evict {
            client.shutdown_gracefully().await;
        }

        if !to_notify.is_empty()
            && let Ok(uri) = file_path_to_uri(&canon_file)
        {
            let payload = json!({
                "changes": [{
                    "uri": uri,
                    "type": 2
                }]
            });
            for client in to_notify {
                let _ = client
                    .notify("workspace/didChangeWatchedFiles", payload.clone())
                    .await;
            }
        }
    }

    /// Keep any already-running language server synchronized when a workspace edit is reverted.
    pub async fn sync_reverted_file(
        &self,
        agent_id: &str,
        file_abs_path: &Path,
        restored_text: Option<&str>,
    ) {
        let Some((lang, language_id)) = detect_lsp_language(file_abs_path) else {
            return;
        };
        let canon_file =
            fs::canonicalize(file_abs_path).unwrap_or_else(|_| file_abs_path.to_path_buf());
        let clients: Vec<Arc<LspClient>> = {
            let entries = self.inner.entries.lock().await;
            entries
                .iter()
                .filter(|(k, v)| {
                    k.agent_id == agent_id && k.language == lang && v.client.is_alive()
                })
                .map(|(_, v)| Arc::clone(&v.client))
                .collect()
        };
        for client in clients {
            match restored_text {
                Some(text) => {
                    let _ = client
                        .sync_document(&canon_file, language_id, text, true)
                        .await;
                }
                None => {
                    client.close_document(&canon_file).await;
                }
            }
        }
    }

    pub async fn collect_post_edit_diagnostics(
        &self,
        config: &ShellExecConfig,
        agent_id: &str,
        agent_root: &Path,
        file_abs_path: &Path,
        text: &str,
    ) -> Vec<LspDiagnosticItem> {
        if !config.lsp_enabled() {
            return Vec::new();
        }
        let Some((lang, language_id)) = detect_lsp_language(file_abs_path) else {
            if let Some(manifest_lang) = detect_manifest_language(file_abs_path) {
                self.on_manifest_mutated(agent_id, agent_root, file_abs_path, manifest_lang)
                    .await;
            }
            return Vec::new();
        };
        let canon_file =
            fs::canonicalize(file_abs_path).unwrap_or_else(|_| file_abs_path.to_path_buf());
        let project_root = resolve_project_root(agent_root, &canon_file, lang);

        let Ok(Ok(client)) = tokio::time::timeout(
            POST_EDIT_LSP_MAX_WAIT,
            self.acquire_client(config, agent_id, agent_root, &project_root, lang),
        )
        .await
        else {
            return Vec::new();
        };

        let Ok((uri, seq_before, sent_update)) = client
            .sync_document(&canon_file, language_id, text, true)
            .await
        else {
            return Vec::new();
        };

        client
            .wait_for_diagnostics(
                &canon_file,
                &uri,
                seq_before,
                sent_update,
                POST_EDIT_LSP_SETTLE_QUIET,
                POST_EDIT_LSP_MAX_WAIT,
            )
            .await
    }

    /// Synchronize an atomic multi-file batch across language servers (Pass 1: manifests, Pass 2A:
    /// `didOpen`/`didChange`/`didSave` on every source file in each `(project_root, language)`
    /// group) before collecting diagnostics concurrently under [`BATCH_POST_EDIT_LSP_MAX_WAIT`].
    pub async fn collect_batch_post_edit_diagnostics(
        &self,
        config: &ShellExecConfig,
        agent_id: &str,
        agent_root: &Path,
        files: &[(PathBuf, String)],
    ) -> Vec<Vec<LspDiagnosticItem>> {
        let mut out = vec![Vec::new(); files.len()];
        if !config.lsp_enabled() || files.is_empty() {
            return out;
        }

        // Pass 1: process manifest mutations first so stale ancestor/child servers are evicted and
        // active project-root servers receive `workspace/didChangeWatchedFiles` before source sync.
        for (file_abs, _) in files {
            if detect_lsp_language(file_abs).is_none()
                && let Some(manifest_lang) = detect_manifest_language(file_abs)
            {
                self.on_manifest_mutated(agent_id, agent_root, file_abs, manifest_lang)
                    .await;
            }
        }

        // Pass 2: group source files by `(project_root, language)` preserving deterministic order.
        type SourceBatchEntry<'a> = (usize, PathBuf, &'static str, &'a str);
        let mut groups: Vec<((PathBuf, LspLanguage), Vec<SourceBatchEntry<'_>>)> = Vec::new();
        for (orig_idx, (file_abs, text)) in files.iter().enumerate() {
            let Some((lang, language_id)) = detect_lsp_language(file_abs) else {
                continue;
            };
            let canon_file = fs::canonicalize(file_abs).unwrap_or_else(|_| file_abs.clone());
            let project_root = resolve_project_root(agent_root, &canon_file, lang);
            let group_key = (project_root, lang);
            if let Some((_, bucket)) = groups.iter_mut().find(|(k, _)| k == &group_key) {
                bucket.push((orig_idx, canon_file, language_id, text.as_str()));
            } else {
                groups.push((
                    group_key,
                    vec![(orig_idx, canon_file, language_id, text.as_str())],
                ));
            }
        }

        if groups.is_empty() {
            return out;
        }

        let batch_deadline = tokio::time::Instant::now() + BATCH_POST_EDIT_LSP_MAX_WAIT;

        for ((project_root, lang), group_files) in groups {
            let Some(remaining_acquire) =
                batch_deadline.checked_duration_since(tokio::time::Instant::now())
            else {
                break;
            };
            if remaining_acquire.is_zero() {
                break;
            }

            let Ok(Ok(client)) = tokio::time::timeout(
                remaining_acquire,
                self.acquire_client(config, agent_id, agent_root, &project_root, lang),
            )
            .await
            else {
                continue;
            };

            // Phase 3A: sync every mutated document in this `(project_root, language)` server
            // BEFORE awaiting diagnostics so cross-file edits never produce stale false positives.
            let mut synced = Vec::with_capacity(group_files.len());
            for (orig_idx, canon_file, language_id, text) in group_files {
                if let Ok((uri, seq_before, sent_update)) = client
                    .sync_document(&canon_file, language_id, text, true)
                    .await
                {
                    synced.push((orig_idx, canon_file, uri, seq_before, sent_update));
                }
            }

            let Some(remaining_wait) =
                batch_deadline.checked_duration_since(tokio::time::Instant::now())
            else {
                break;
            };
            if remaining_wait.is_zero() {
                for (orig_idx, canon_file, _, _, _) in synced {
                    out[orig_idx] = client.cached_diagnostics(&canon_file);
                }
                break;
            }

            // Phase 3B: collect diagnostics concurrently across all synced files in this group.
            let client_ref = &client;
            let wait_futs = synced.iter().map(
                |(orig_idx, canon_file, uri, seq_before, sent_update)| async move {
                    let diags = client_ref
                        .wait_for_diagnostics(
                            canon_file,
                            uri,
                            *seq_before,
                            *sent_update,
                            POST_EDIT_LSP_SETTLE_QUIET,
                            remaining_wait,
                        )
                        .await;
                    (*orig_idx, diags)
                },
            );

            for (orig_idx, diags) in futures::future::join_all(wait_futs).await {
                out[orig_idx] = diags;
            }
        }

        out
    }

    pub async fn collect_file_diagnostics(
        &self,
        config: &ShellExecConfig,
        agent_id: &str,
        agent_root: &Path,
        file_abs_path: &Path,
        text: &str,
    ) -> Result<Vec<LspDiagnosticItem>, LspAcquireError> {
        let Some((lang, language_id)) = detect_lsp_language(file_abs_path) else {
            return Err(LspAcquireError::UnsupportedLanguage);
        };
        let canon_file =
            fs::canonicalize(file_abs_path).unwrap_or_else(|_| file_abs_path.to_path_buf());
        let project_root = resolve_project_root(agent_root, &canon_file, lang);
        let client = self
            .acquire_client(config, agent_id, agent_root, &project_root, lang)
            .await?;
        let (uri, seq_before, sent_update) = client
            .sync_document(&canon_file, language_id, text, true)
            .await
            .map_err(LspAcquireError::Protocol)?;
        Ok(client
            .wait_for_diagnostics(
                &canon_file,
                &uri,
                seq_before,
                sent_update,
                POST_EDIT_LSP_SETTLE_QUIET,
                EXPLICIT_LSP_MAX_WAIT,
            )
            .await)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn goto_definition(
        &self,
        config: &ShellExecConfig,
        agent_id: &str,
        agent_root: &Path,
        file_abs_path: &Path,
        text: &str,
        line_0: u32,
        col_utf16: u32,
    ) -> Result<Vec<LspLocationRaw>, LspAcquireError> {
        let Some((lang, language_id)) = detect_lsp_language(file_abs_path) else {
            return Err(LspAcquireError::UnsupportedLanguage);
        };
        let canon_file =
            fs::canonicalize(file_abs_path).unwrap_or_else(|_| file_abs_path.to_path_buf());
        let project_root = resolve_project_root(agent_root, &canon_file, lang);
        let client = self
            .acquire_client(config, agent_id, agent_root, &project_root, lang)
            .await?;
        let (uri, _, _) = client
            .sync_document(&canon_file, language_id, text, false)
            .await
            .map_err(LspAcquireError::Protocol)?;
        let resp = client
            .request(
                "textDocument/definition",
                json!({
                    "textDocument": { "uri": uri },
                    "position": { "line": line_0, "character": col_utf16 }
                }),
                EXPLICIT_LSP_MAX_WAIT,
            )
            .await
            .map_err(LspAcquireError::Protocol)?;
        Ok(parse_locations(&resp))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn find_references(
        &self,
        config: &ShellExecConfig,
        agent_id: &str,
        agent_root: &Path,
        file_abs_path: &Path,
        text: &str,
        line_0: u32,
        col_utf16: u32,
    ) -> Result<Vec<LspLocationRaw>, LspAcquireError> {
        let Some((lang, language_id)) = detect_lsp_language(file_abs_path) else {
            return Err(LspAcquireError::UnsupportedLanguage);
        };
        let canon_file =
            fs::canonicalize(file_abs_path).unwrap_or_else(|_| file_abs_path.to_path_buf());
        let project_root = resolve_project_root(agent_root, &canon_file, lang);
        let client = self
            .acquire_client(config, agent_id, agent_root, &project_root, lang)
            .await?;
        let (uri, _, _) = client
            .sync_document(&canon_file, language_id, text, false)
            .await
            .map_err(LspAcquireError::Protocol)?;
        let resp = client
            .request(
                "textDocument/references",
                json!({
                    "textDocument": { "uri": uri },
                    "position": { "line": line_0, "character": col_utf16 },
                    "context": { "includeDeclaration": true }
                }),
                EXPLICIT_LSP_MAX_WAIT,
            )
            .await
            .map_err(LspAcquireError::Protocol)?;
        Ok(parse_locations(&resp))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn hover(
        &self,
        config: &ShellExecConfig,
        agent_id: &str,
        agent_root: &Path,
        file_abs_path: &Path,
        text: &str,
        line_0: u32,
        col_utf16: u32,
    ) -> Result<Option<String>, LspAcquireError> {
        let Some((lang, language_id)) = detect_lsp_language(file_abs_path) else {
            return Err(LspAcquireError::UnsupportedLanguage);
        };
        let canon_file =
            fs::canonicalize(file_abs_path).unwrap_or_else(|_| file_abs_path.to_path_buf());
        let project_root = resolve_project_root(agent_root, &canon_file, lang);
        let client = self
            .acquire_client(config, agent_id, agent_root, &project_root, lang)
            .await?;
        let (uri, _, _) = client
            .sync_document(&canon_file, language_id, text, false)
            .await
            .map_err(LspAcquireError::Protocol)?;
        let resp = client
            .request(
                "textDocument/hover",
                json!({
                    "textDocument": { "uri": uri },
                    "position": { "line": line_0, "character": col_utf16 }
                }),
                EXPLICIT_LSP_MAX_WAIT,
            )
            .await
            .map_err(LspAcquireError::Protocol)?;
        Ok(parse_hover(&resp))
    }

    pub async fn document_symbols(
        &self,
        config: &ShellExecConfig,
        agent_id: &str,
        agent_root: &Path,
        file_abs_path: &Path,
        text: &str,
    ) -> Result<Vec<LspSymbolRaw>, LspAcquireError> {
        let Some((lang, language_id)) = detect_lsp_language(file_abs_path) else {
            return Err(LspAcquireError::UnsupportedLanguage);
        };
        let canon_file =
            fs::canonicalize(file_abs_path).unwrap_or_else(|_| file_abs_path.to_path_buf());
        let project_root = resolve_project_root(agent_root, &canon_file, lang);
        let client = self
            .acquire_client(config, agent_id, agent_root, &project_root, lang)
            .await?;
        let (uri, _, _) = client
            .sync_document(&canon_file, language_id, text, false)
            .await
            .map_err(LspAcquireError::Protocol)?;
        let resp = client
            .request(
                "textDocument/documentSymbol",
                json!({
                    "textDocument": { "uri": uri }
                }),
                EXPLICIT_LSP_MAX_WAIT,
            )
            .await
            .map_err(LspAcquireError::Protocol)?;
        Ok(parse_document_symbols(&resp))
    }

    pub async fn workspace_symbols(
        &self,
        config: &ShellExecConfig,
        agent_id: &str,
        agent_root: &Path,
        anchor_file_or_lang: (Option<(&Path, &str)>, LspLanguage),
        query: &str,
    ) -> Result<Vec<LspWorkspaceSymbolRaw>, LspAcquireError> {
        let (anchor, lang) = anchor_file_or_lang;
        let project_root = match anchor {
            Some((file_abs, _)) => {
                let canon_file =
                    fs::canonicalize(file_abs).unwrap_or_else(|_| file_abs.to_path_buf());
                resolve_project_root(agent_root, &canon_file, lang)
            }
            None => resolve_project_root(agent_root, agent_root, lang),
        };
        let client = self
            .acquire_client(config, agent_id, agent_root, &project_root, lang)
            .await?;
        if let Some((file_abs, text)) = anchor
            && let Some((_, language_id)) = detect_lsp_language(file_abs)
        {
            let canon_file = fs::canonicalize(file_abs).unwrap_or_else(|_| file_abs.to_path_buf());
            let _ = client
                .sync_document(&canon_file, language_id, text, false)
                .await;
        }
        let resp = client
            .request(
                "workspace/symbol",
                json!({ "query": query }),
                EXPLICIT_LSP_MAX_WAIT,
            )
            .await
            .map_err(LspAcquireError::Protocol)?;
        Ok(parse_workspace_symbols(&resp))
    }
}

fn parse_diagnostic_items(val: &Value) -> Vec<LspDiagnosticItem> {
    let Some(arr) = val.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(message) = item.get("message").and_then(Value::as_str) else {
            continue;
        };
        let severity = item
            .get("severity")
            .and_then(Value::as_u64)
            .and_then(|v| u8::try_from(v).ok())
            .unwrap_or(1);
        let line_0 = item
            .pointer("/range/start/line")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        let col_utf16 = item
            .pointer("/range/start/character")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        let code = match item.get("code") {
            Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
            Some(Value::Number(n)) => Some(n.to_string()),
            _ => None,
        };
        let source = item
            .get("source")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        out.push(LspDiagnosticItem {
            severity,
            line_0,
            col_utf16,
            code,
            source,
            message: message.to_string(),
        });
    }
    out
}

fn extract_single_location(item: &Value) -> Option<LspLocationRaw> {
    if let Some(uri) = item.get("uri").and_then(Value::as_str) {
        let line_0 = item
            .pointer("/range/start/line")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        let col_utf16 = item
            .pointer("/range/start/character")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        return Some(LspLocationRaw {
            uri: uri.to_string(),
            line_0,
            col_utf16,
        });
    }
    if let Some(target_uri) = item.get("targetUri").and_then(Value::as_str) {
        let start = item
            .pointer("/targetSelectionRange/start")
            .or_else(|| item.pointer("/targetRange/start"));
        let line_0 = start
            .and_then(|s| s.get("line"))
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        let col_utf16 = start
            .and_then(|s| s.get("character"))
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        return Some(LspLocationRaw {
            uri: target_uri.to_string(),
            line_0,
            col_utf16,
        });
    }
    None
}

fn parse_locations(val: &Value) -> Vec<LspLocationRaw> {
    match val {
        Value::Null => Vec::new(),
        Value::Array(arr) => arr.iter().filter_map(extract_single_location).collect(),
        obj @ Value::Object(_) => extract_single_location(obj).into_iter().collect(),
        _ => Vec::new(),
    }
}

fn format_marked_piece(piece: &Value) -> Option<String> {
    match piece {
        Value::String(s) => {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        }
        Value::Object(map) => {
            let val = map.get("value").and_then(Value::as_str)?.trim();
            if val.is_empty() {
                return None;
            }
            if let Some(lang) = map.get("language").and_then(Value::as_str) {
                Some(format!("```{lang}\n{val}\n```"))
            } else {
                Some(val.to_string())
            }
        }
        _ => None,
    }
}

fn parse_hover(val: &Value) -> Option<String> {
    let contents = val.get("contents")?;
    match contents {
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().filter_map(format_marked_piece).collect();
            (!parts.is_empty()).then(|| parts.join("\n\n"))
        }
        other => format_marked_piece(other),
    }
}

fn symbol_kind_label(kind: u64) -> &'static str {
    match kind {
        1 => "file",
        2 => "module",
        3 => "namespace",
        4 => "package",
        5 => "class",
        6 => "method",
        7 => "property",
        8 => "field",
        9 => "constructor",
        10 => "enum",
        11 => "interface",
        12 => "function",
        13 => "variable",
        14 => "constant",
        15 => "string",
        16 => "number",
        17 => "boolean",
        18 => "array",
        19 => "object",
        20 => "key",
        21 => "null",
        22 => "enum_member",
        23 => "struct",
        24 => "event",
        25 => "operator",
        26 => "type_parameter",
        _ => "symbol",
    }
}

fn collect_doc_symbol_tree(
    items: &[Value],
    parent_name: Option<&str>,
    out: &mut Vec<LspSymbolRaw>,
) {
    for item in items {
        let Some(name) = item.get("name").and_then(Value::as_str) else {
            continue;
        };
        let kind_num = item.get("kind").and_then(Value::as_u64).unwrap_or(0);
        let kind = symbol_kind_label(kind_num);

        // Hierarchical `DocumentSymbol` vs flat `SymbolInformation`:
        if item.get("range").is_some() {
            let start = item
                .pointer("/selectionRange/start")
                .or_else(|| item.pointer("/range/start"));
            let line_0 = start
                .and_then(|s| s.get("line"))
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(0);
            let col_utf16 = start
                .and_then(|s| s.get("character"))
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(0);
            let end_line_0 = item
                .pointer("/range/end/line")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(line_0);
            let detail = item
                .get("detail")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            out.push(LspSymbolRaw {
                name: name.to_string(),
                kind,
                detail,
                line_0,
                col_utf16,
                end_line_0,
                container: parent_name.map(str::to_string),
            });
            if let Some(children) = item.get("children").and_then(Value::as_array) {
                collect_doc_symbol_tree(children, Some(name), out);
            }
        } else if item.get("location").is_some() {
            let line_0 = item
                .pointer("/location/range/start/line")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(0);
            let col_utf16 = item
                .pointer("/location/range/start/character")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(0);
            let end_line_0 = item
                .pointer("/location/range/end/line")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(line_0);
            let container = item
                .get("containerName")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            out.push(LspSymbolRaw {
                name: name.to_string(),
                kind,
                detail: None,
                line_0,
                col_utf16,
                end_line_0,
                container,
            });
        }
    }
}

fn parse_document_symbols(val: &Value) -> Vec<LspSymbolRaw> {
    let Some(arr) = val.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    collect_doc_symbol_tree(arr, None, &mut out);
    out
}

fn parse_workspace_symbols(val: &Value) -> Vec<LspWorkspaceSymbolRaw> {
    let Some(arr) = val.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(name) = item.get("name").and_then(Value::as_str) else {
            continue;
        };
        let Some(uri) = item.pointer("/location/uri").and_then(Value::as_str) else {
            continue;
        };
        let kind = symbol_kind_label(item.get("kind").and_then(Value::as_u64).unwrap_or(0));
        let line_0 = item
            .pointer("/location/range/start/line")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        let col_utf16 = item
            .pointer("/location/range/start/character")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        let container = item
            .get("containerName")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        out.push(LspWorkspaceSymbolRaw {
            name: name.to_string(),
            kind,
            uri: uri.to_string(),
            line_0,
            col_utf16,
            container,
        });
    }
    out
}

/// Cloneable handle sharing a single [`LspManager`] across per-agent [`ShellExecConfig`] copies
/// while preserving value-equality semantics on [`ShellExecConfig`].
#[derive(Clone)]
pub struct SharedLspManager(Arc<LspManager>);

impl SharedLspManager {
    pub fn new(manager: LspManager) -> Self {
        Self(Arc::new(manager))
    }

    pub fn get(&self) -> &Arc<LspManager> {
        &self.0
    }
}

impl Default for SharedLspManager {
    fn default() -> Self {
        Self::new(LspManager::new())
    }
}

impl fmt::Debug for SharedLspManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SharedLspManager(..)")
    }
}

impl PartialEq for SharedLspManager {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl Eq for SharedLspManager {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_lsp_forwards_linker_and_libclang_without_leaking_to_other_languages() {
        let lookup = |name: &str| match name {
            "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER" => {
                Some("/usr/local/bin/krewos-cc-mold".to_string())
            }
            "CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER" => {
                Some("/usr/local/bin/krewos-cc-mold".to_string())
            }
            "LIBCLANG_PATH" => Some("/usr/lib/krewos-libclang".to_string()),
            "KREWOS_LLM_API_KEY" => Some("secret".to_string()),
            _ => None,
        };

        let rust_env = lsp_language_extra_env(LspLanguage::Rust, true, lookup);
        assert_eq!(
            rust_env,
            vec![
                (
                    "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER",
                    "/usr/local/bin/krewos-cc-mold".to_string()
                ),
                (
                    "CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER",
                    "/usr/local/bin/krewos-cc-mold".to_string()
                ),
                ("LIBCLANG_PATH", "/usr/lib/krewos-libclang".to_string()),
            ]
        );
        assert_eq!(
            lsp_language_extra_env(LspLanguage::Go, true, lookup),
            vec![("GOTOOLCHAIN", "local".to_string())]
        );
        assert_eq!(
            lsp_language_extra_env(LspLanguage::Cpp, true, lookup),
            vec![("XDG_CONFIG_HOME", KREWOS_LSP_XDG_CONFIG_DIR.to_string())]
        );
        assert!(lsp_language_extra_env(LspLanguage::Python, true, lookup).is_empty());
    }

    #[tokio::test]
    async fn dropping_inflight_guard_clears_key_and_wakes_waiter() {
        let manager = LspManager::new();
        let key = LspPoolKey {
            agent_id: "qa-bot".to_string(),
            project_root: PathBuf::from("/workspace/qa-bot"),
            language: LspLanguage::Rust,
        };
        let (tx, rx) = watch::channel(false);
        {
            let mut inflight = manager.inner.inflight.lock().expect("inflight lock");
            inflight.insert(key.clone(), rx.clone());
        }
        let guard = InflightGuard {
            inner: Arc::clone(&manager.inner),
            key: Some(key.clone()),
            tx: Some(tx),
        };
        let mut waiter_rx = rx;
        let waiter = tokio::spawn(async move { waiter_rx.wait_for(|&done| done).await.is_ok() });
        tokio::task::yield_now().await;
        drop(guard);

        let woken = tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .expect("waiter must wake immediately when guard drops")
            .expect("waiter task ok");
        assert!(woken);
        let inflight = manager.inner.inflight.lock().expect("inflight lock");
        assert!(!inflight.contains_key(&key));
    }
}
