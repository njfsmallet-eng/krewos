//! Interactive multi-tab PTY Terminal console & built-in `terminal` LLM tool.
//!
//! Provides:
//! - Persistent per-agent PTY shell tabs (`main` + up to 5 extra tabs per agent, 64 KiB ringbuffer
//!   per tab, live `terminal.updated` SSE streaming, resize via `TIOCSWINSZ`, and process-group
//!   cleanup on tab close or agent deletion).
//! - Live `shell_exec` activity tracking: streams stdout/stderr chunks in real time and supports
//!   user-initiated interruption (`Stop (Ctrl+C)`).
//! - Built-in `terminal` LLM tool (`action: "list" | "open" | "send" | "read" | "signal" | "close"`)
//!   with `VaultRedactor` scrubbing on all terminal outputs returned to the model.

use std::collections::{BTreeMap, VecDeque};
use std::fmt::Write as _;
use std::num::NonZeroU16;
use std::path::{Component, Path};
#[cfg(any(unix, test))]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Instant;

use axum::{
    Json,
    body::Bytes,
    extract::State,
    extract::ws::{Message, WebSocket, WebSocketUpgrade},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use base64::Engine;
use krewos_events::{RuntimeEvent, TerminalEventStatus, TerminalUpdated};
use krewos_web::{
    bootstrap::ShellBootstrap,
    terminal::{TerminalConsoleModel, TerminalExecRunView, TerminalTabView},
};
#[cfg(unix)]
use nix::libc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[cfg(unix)]
use crate::shell_exec::{
    SHELL_EXEC_NOFILE_MAX, SHELL_EXEC_PASSTHROUGH_ENV, SandboxIdentity, homebrew_cache_dir,
};
use crate::{
    api_http_errors::{ApiPath, api_error, parse_json_body, store_error_response},
    api_state::RuntimeApiState,
    shell_exec::{AgentWorkdir, ShellExecConfig, ShellExecLiveHooks, ShellExecOutcome},
    store::StoreError,
    tool_bus::RuntimeEventBus,
    vault::{ResolvedVaultSecret, StreamingVaultRedactor, VaultKey, VaultRedactor},
};

pub const TERMINAL_TOOL_NAME: &str = "terminal";
pub const TERMINAL_TOOL_AUDIT_TOKEN: &str = "audit-terminal";

pub const MAX_PTY_TABS_PER_AGENT: usize = 6;
pub const PTY_VT100_SCROLLBACK_LINES: usize = 2000;
const PTY_WS_STREAM_CAPACITY: usize = 4096;
const PTY_WS_FRAME_TAG_OUTPUT: u8 = 0x00;
const PTY_WS_FRAME_TAG_SNAPSHOT: u8 = 0x01;
const PTY_RECENT_TAIL_MAX_BYTES: usize = 8192;
pub const MAX_TERMINAL_INPUT_BYTES: usize = 64 * 1024;
pub const MAX_EXEC_HISTORY_PER_AGENT: usize = 12;
pub const DEFAULT_PTY_COLS: u16 = 100;
pub const DEFAULT_PTY_ROWS: u16 = 30;

pub const TERMINAL_TOOL_SYSTEM_HINT: &str = concat!(
    "You also have a `terminal` tool (`action: \"list\" | \"open\" | \"send\" | \"read\" | \"signal\" | \"close\"`) ",
    "that shares persistent interactive PTY shell tabs in your sandbox workspace with the human operator. ",
    "Prefer `shell_exec` for fast, self-contained one-shot commands. ",
    "Use `terminal` when you need to inspect what the user is running in their terminal (`list` / `read`), ",
    "start or interact with a long-running background process (`open` / `send` / `read`), ",
    "or send an interrupt signal (`SIGINT`, `SIGTERM`, `SIGKILL`, `EOF`) to an interactive PTY tab (`signal`). ",
    "When running a local web dev server to inspect in the embedded browser, bind to `127.0.0.1` or `localhost` ",
    "on a free unprivileged port (`1024-65535`, e.g. `4000`, `5173`, `8000`) and avoid reserved internal ports ",
    "(`3000`, `5900`, `8080`, `8443`, `8931`, `9222`)."
);

/// OpenAI-compatible `tools[]` schema for [`TERMINAL_TOOL_NAME`].
pub fn terminal_openai_tool_wire() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": TERMINAL_TOOL_NAME,
            "description": "Inspect or control persistent interactive PTY terminal tabs in your workspace (list tabs, open a tab, send input/commands, read screen scrollback, send signals like SIGINT/EOF, or close a tab).",
            "parameters": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["list", "open", "send", "read", "signal", "close"],
                        "description": "Operation to perform on the agent's interactive PTY tabs."
                    },
                    "tab_id": {
                        "type": "string",
                        "description": "Target PTY tab id (e.g. `main`, `tab-2`). Defaults to `main` for `send`, `read`, and `signal`."
                    },
                    "title": {
                        "type": "string",
                        "description": "Optional tab title when `action` is `open`."
                    },
                    "cwd": {
                        "type": "string",
                        "description": "Optional workspace-relative subdirectory when `action` is `open`."
                    },
                    "input": {
                        "type": "string",
                        "description": "Characters or command line to write to the PTY when `action` is `send` (include `\\n` to press Enter)."
                    },
                    "description": {
                        "type": "string",
                        "description": concat!(
                            "Required when `action` is `send`. ",
                            "One short sentence, in the user's language, describing what the input does and whether it reads or changes anything. Shown to the human on approval cards."
                        )
                    },
                    "lines": {
                        "type": "integer",
                        "description": "Maximum trailing lines to return when `action` is `read` (default 60, max 200)."
                    },
                    "signal": {
                        "type": "string",
                        "enum": ["SIGINT", "SIGTERM", "SIGKILL", "SIGHUP", "EOF"],
                        "description": "Signal to send when `action` is `signal` (default `SIGINT`)."
                    }
                },
                "required": ["action"],
                "additionalProperties": false
            }
        }
    })
}

fn lock_ok<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn rw_read_ok<T>(lock: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(PoisonError::into_inner)
}

fn rw_write_ok<T>(lock: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug, Clone, Serialize)]
pub struct TerminalSnapshotResponse {
    pub agent_id: String,
    pub enabled: bool,
    pub tabs: Vec<TerminalTabView>,
    pub exec_runs: Vec<TerminalExecRunView>,
}

#[derive(Debug, Default, Deserialize)]
pub struct CreateTerminalTabBody {
    pub title: Option<String>,
    pub cwd: Option<String>,
    pub cols: Option<u16>,
    pub rows: Option<u16>,
}

#[derive(Debug, Default, Deserialize)]
pub struct PatchTerminalTabBody {
    pub title: Option<String>,
    pub cols: Option<u16>,
    pub rows: Option<u16>,
}

#[derive(Debug, Default, Deserialize)]
pub struct TerminalInputBody {
    pub data_b64: Option<String>,
    pub data: Option<String>,
}

#[derive(Debug, Clone)]
pub enum PtyStreamFrame {
    Output { seq: u64, bytes: Arc<[u8]> },
    Exited,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyProtoParseState {
    Ground,
    Esc,
    Csi,
    Osc,
    OscEsc,
    Charset,
    StringIgnore,
    StringIgnoreEsc,
}

const KITTY_SUPPORTED_FLAGS_MASK: u8 = 1 | 8;
const KITTY_KEY_STACK_MAX: usize = 32;

/// Tracks Kitty keyboard protocol (`CSI > flags u`, `CSI < n u`, `CSI = flags;mode u`) and
/// `modifyOtherKeys` (`CSI > 4 ; level m`) across main/alternate screens so reconnecting clients
/// receive exact protocol restoration after a `vt100` snapshot.
#[derive(Debug, Clone)]
struct KeyboardProtocolState {
    parse_state: KeyProtoParseState,
    csi_buf: String,
    use_alt: bool,
    main_kitty_stack: Vec<u8>,
    alt_kitty_stack: Vec<u8>,
    modify_other_keys: u8,
}

impl Default for KeyboardProtocolState {
    fn default() -> Self {
        Self {
            parse_state: KeyProtoParseState::Ground,
            csi_buf: String::new(),
            use_alt: false,
            main_kitty_stack: Vec::new(),
            alt_kitty_stack: Vec::new(),
            modify_other_keys: 0,
        }
    }
}

impl KeyboardProtocolState {
    fn active_stack_mut(&mut self) -> &mut Vec<u8> {
        if self.use_alt {
            &mut self.alt_kitty_stack
        } else {
            &mut self.main_kitty_stack
        }
    }

    fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            match self.parse_state {
                KeyProtoParseState::Ground => {
                    if b == 0x1b {
                        self.parse_state = KeyProtoParseState::Esc;
                    }
                }
                KeyProtoParseState::Esc => match b {
                    b'[' => {
                        self.parse_state = KeyProtoParseState::Csi;
                        self.csi_buf.clear();
                    }
                    b']' => {
                        self.parse_state = KeyProtoParseState::Osc;
                    }
                    b'(' | b')' => {
                        self.parse_state = KeyProtoParseState::Charset;
                    }
                    b'P' | b'_' | b'^' | b'X' => {
                        self.parse_state = KeyProtoParseState::StringIgnore;
                    }
                    b'c' => {
                        self.main_kitty_stack.clear();
                        self.alt_kitty_stack.clear();
                        self.use_alt = false;
                        self.modify_other_keys = 0;
                        self.parse_state = KeyProtoParseState::Ground;
                    }
                    _ => {
                        self.parse_state = KeyProtoParseState::Ground;
                    }
                },
                KeyProtoParseState::Charset => {
                    self.parse_state = KeyProtoParseState::Ground;
                }
                KeyProtoParseState::Csi => {
                    if (0x40..=0x7e).contains(&b) {
                        self.handle_csi(b as char);
                        self.parse_state = KeyProtoParseState::Ground;
                    } else if b == 0x18 || b == 0x1a {
                        self.parse_state = KeyProtoParseState::Ground;
                    } else if b == 0x1b {
                        self.parse_state = KeyProtoParseState::Esc;
                    } else if self.csi_buf.len() < 64 {
                        self.csi_buf.push(b as char);
                    } else {
                        self.parse_state = KeyProtoParseState::Ground;
                    }
                }
                KeyProtoParseState::Osc => {
                    if b == 0x07 || b == 0x18 || b == 0x1a {
                        self.parse_state = KeyProtoParseState::Ground;
                    } else if b == 0x1b {
                        self.parse_state = KeyProtoParseState::OscEsc;
                    }
                }
                KeyProtoParseState::OscEsc | KeyProtoParseState::StringIgnoreEsc => {
                    self.parse_state = KeyProtoParseState::Ground;
                }
                KeyProtoParseState::StringIgnore => {
                    if b == 0x18 || b == 0x1a {
                        self.parse_state = KeyProtoParseState::Ground;
                    } else if b == 0x1b {
                        self.parse_state = KeyProtoParseState::StringIgnoreEsc;
                    }
                }
            }
        }
    }

    fn handle_csi(&mut self, final_char: char) {
        let raw = self.csi_buf.as_str();
        let (prefix, body) = match raw.chars().next() {
            Some(c @ ('?' | '>' | '<' | '=')) => (Some(c), &raw[1..]),
            _ => (None, raw),
        };
        let params: Vec<u16> = if body.is_empty() {
            Vec::new()
        } else {
            body.split(';')
                .map(|seg| seg.parse::<u16>().unwrap_or(0))
                .collect()
        };
        let p0 = params.first().copied().unwrap_or(0);
        let p1 = params.get(1).copied().unwrap_or(0);

        match (prefix, final_char) {
            (Some('>'), 'u') => {
                let flags = (p0 as u8) & KITTY_SUPPORTED_FLAGS_MASK;
                let stack = self.active_stack_mut();
                if stack.len() >= KITTY_KEY_STACK_MAX {
                    stack.remove(0);
                }
                stack.push(flags);
            }
            (Some('<'), 'u') => {
                let count = usize::from(p0.max(1));
                let stack = self.active_stack_mut();
                for _ in 0..count {
                    if stack.pop().is_none() {
                        break;
                    }
                }
            }
            (Some('='), 'u') => {
                let flags = (p0 as u8) & KITTY_SUPPORTED_FLAGS_MASK;
                let mode = if params.len() >= 2 { p1 } else { 1 };
                let stack = self.active_stack_mut();
                let cur = stack.last().copied().unwrap_or(0);
                let next = match mode {
                    1 => flags,
                    2 => cur | flags,
                    3 => cur & !flags,
                    _ => cur,
                };
                if let Some(top) = stack.last_mut() {
                    *top = next;
                } else {
                    stack.push(next);
                }
            }
            (Some('>'), 'm') => {
                if params.is_empty() {
                    self.modify_other_keys = 0;
                } else if p0 == 4 {
                    self.modify_other_keys = if params.len() >= 2 {
                        (p1.min(2)) as u8
                    } else {
                        0
                    };
                }
            }
            (Some('?'), 'h' | 'l') => {
                let set_mode = final_char == 'h';
                for mode in params {
                    if matches!(mode, 47 | 1047 | 1049) {
                        if set_mode && !self.use_alt {
                            self.use_alt = true;
                            self.alt_kitty_stack.clear();
                        } else if !set_mode && self.use_alt {
                            self.use_alt = false;
                            self.alt_kitty_stack.clear();
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn emit_main_restore(&self, out: &mut String) {
        for &flags in &self.main_kitty_stack {
            let _ = write!(out, "\x1b[>{flags}u");
        }
    }

    fn emit_alt_restore(&self, out: &mut String) {
        for &flags in &self.alt_kitty_stack {
            let _ = write!(out, "\x1b[>{flags}u");
        }
    }

    fn emit_mok_restore(&self, out: &mut String) {
        if self.modify_other_keys > 0 {
            let _ = write!(out, "\x1b[>4;{}m", self.modify_other_keys);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ScrollbackCellAttrs {
    fg: vt100::Color,
    bg: vt100::Color,
    bold: bool,
    dim: bool,
    italic: bool,
    underline: bool,
    inverse: bool,
}

impl Default for ScrollbackCellAttrs {
    fn default() -> Self {
        Self {
            fg: vt100::Color::Default,
            bg: vt100::Color::Default,
            bold: false,
            dim: false,
            italic: false,
            underline: false,
            inverse: false,
        }
    }
}

impl ScrollbackCellAttrs {
    fn from_cell(cell: &vt100::Cell) -> Self {
        Self {
            fg: cell.fgcolor(),
            bg: cell.bgcolor(),
            bold: cell.bold(),
            dim: cell.dim(),
            italic: cell.italic(),
            underline: cell.underline(),
            inverse: cell.inverse(),
        }
    }

    fn write_sgr(self, out: &mut String) {
        out.push_str("\x1b[0");
        if self.bold {
            out.push_str(";1");
        } else if self.dim {
            out.push_str(";2");
        }
        if self.italic {
            out.push_str(";3");
        }
        if self.underline {
            out.push_str(";4");
        }
        if self.inverse {
            out.push_str(";7");
        }
        match self.fg {
            vt100::Color::Default => {}
            vt100::Color::Idx(idx) if idx < 8 => {
                let _ = write!(out, ";{}", 30 + idx);
            }
            vt100::Color::Idx(idx) if idx < 16 => {
                let _ = write!(out, ";{}", 90 + (idx - 8));
            }
            vt100::Color::Idx(idx) => {
                let _ = write!(out, ";38;5;{idx}");
            }
            vt100::Color::Rgb(r, g, b) => {
                let _ = write!(out, ";38;2;{r};{g};{b}");
            }
        }
        match self.bg {
            vt100::Color::Default => {}
            vt100::Color::Idx(idx) if idx < 8 => {
                let _ = write!(out, ";{}", 40 + idx);
            }
            vt100::Color::Idx(idx) if idx < 16 => {
                let _ = write!(out, ";{}", 100 + (idx - 8));
            }
            vt100::Color::Idx(idx) => {
                let _ = write!(out, ";48;5;{idx}");
            }
            vt100::Color::Rgb(r, g, b) => {
                let _ = write!(out, ";48;2;{r};{g};{b}");
            }
        }
        out.push('m');
    }
}

fn write_vt100_scrollback_row(screen: &vt100::Screen, cols: u16, out: &mut String) {
    let wrapped = screen.row_wrapped(0);
    let limit = if wrapped {
        cols
    } else {
        let mut last = 0u16;
        for c in 0..cols {
            if let Some(cell) = screen.cell(0, c) {
                let has_visual = cell.has_contents()
                    || cell.fgcolor() != vt100::Color::Default
                    || cell.bgcolor() != vt100::Color::Default
                    || cell.underline()
                    || cell.inverse();
                if has_visual {
                    last = c + 1;
                }
            }
        }
        last
    };
    let mut cur_attrs = ScrollbackCellAttrs::default();
    for c in 0..limit {
        let Some(cell) = screen.cell(0, c) else {
            continue;
        };
        if cell.is_wide_continuation() {
            continue;
        }
        let next_attrs = ScrollbackCellAttrs::from_cell(cell);
        if next_attrs != cur_attrs {
            next_attrs.write_sgr(out);
            cur_attrs = next_attrs;
        }
        if cell.has_contents() {
            out.push_str(cell.contents());
        } else {
            out.push(' ');
        }
    }
    if cur_attrs != ScrollbackCellAttrs::default() {
        out.push_str("\x1b[0m");
    }
}

struct PtyTabBuffer {
    parser: vt100::Parser,
    keyboard_protocol: KeyboardProtocolState,
    recent_tail: VecDeque<u8>,
    seq: u64,
    running: bool,
    total_bytes_written: u64,
    #[cfg(any(unix, test))]
    shell_ready_byte_offset: Option<u64>,
}

impl PtyTabBuffer {
    #[cfg(test)]
    fn new(seq: u64) -> Self {
        Self::with_size(seq, DEFAULT_PTY_COLS, DEFAULT_PTY_ROWS)
    }

    fn with_size(seq: u64, cols: u16, rows: u16) -> Self {
        let safe_cols = NonZeroU16::new(cols.max(1)).unwrap_or(vt100::Parser::DEFAULT_COLS);
        let safe_rows = NonZeroU16::new(rows.max(1)).unwrap_or(vt100::Parser::DEFAULT_ROWS);
        Self {
            parser: vt100::Parser::new(safe_rows, safe_cols, PTY_VT100_SCROLLBACK_LINES),
            keyboard_protocol: KeyboardProtocolState::default(),
            recent_tail: VecDeque::with_capacity(1024),
            seq,
            running: true,
            total_bytes_written: 0,
            #[cfg(any(unix, test))]
            shell_ready_byte_offset: None,
        }
    }

    fn push_bytes(&mut self, bytes: &[u8]) {
        self.parser.process(bytes);
        self.keyboard_protocol.feed(bytes);
        for &b in bytes {
            if self.recent_tail.len() >= PTY_RECENT_TAIL_MAX_BYTES {
                self.recent_tail.pop_front();
            }
            self.recent_tail.push_back(b);
        }
        self.total_bytes_written = self.total_bytes_written.saturating_add(bytes.len() as u64);
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        if let (Some(r), Some(c)) = (NonZeroU16::new(rows), NonZeroU16::new(cols)) {
            self.parser.screen_mut().set_size(r, c);
        }
    }

    fn plain_text(&mut self) -> String {
        if self.parser.screen().alternate_screen() {
            return self.parser.screen().contents();
        }
        let sb_len = self.parser.screen().scrollback_len();
        if sb_len == 0 {
            return self.parser.screen().contents();
        }
        let cols = self.parser.screen().size().1.get();
        let mut out = String::new();
        for sb_offset in (1..=sb_len).rev() {
            self.parser.screen_mut().set_scrollback(sb_offset);
            let row_text = self
                .parser
                .screen()
                .rows(0, cols)
                .next()
                .unwrap_or_default();
            let wrapped = self.parser.screen().row_wrapped(0);
            out.push_str(&row_text);
            if !wrapped {
                out.push('\n');
            }
        }
        self.parser.screen_mut().set_scrollback(0);
        out.push_str(&self.parser.screen().contents());
        while out.ends_with('\n') {
            out.pop();
        }
        out
    }

    fn formatted_snapshot_bytes(&mut self) -> Vec<u8> {
        if self.total_bytes_written == 0 {
            return Vec::new();
        }
        let mut out = String::new();
        let use_alt = self.parser.screen().alternate_screen();
        if use_alt {
            self.keyboard_protocol.emit_main_restore(&mut out);
            out.push_str("\x1b[?1049h");
            out.push_str(&self.parser.screen().state_formatted());
            self.keyboard_protocol.emit_alt_restore(&mut out);
        } else {
            let (rows, cols) = {
                let s = self.parser.screen().size();
                (s.0.get(), s.1.get())
            };
            let sb_len = self.parser.screen().scrollback_len();
            if sb_len > 0 {
                let _ = write!(out, "\x1b[{rows};1H");
                for sb_offset in (1..=sb_len).rev() {
                    self.parser.screen_mut().set_scrollback(sb_offset);
                    write_vt100_scrollback_row(self.parser.screen(), cols, &mut out);
                    let wrapped = self.parser.screen().row_wrapped(0);
                    if !wrapped || sb_offset == 1 {
                        out.push_str("\r\n");
                    }
                }
                for _ in 1..rows {
                    out.push_str("\r\n");
                }
                self.parser.screen_mut().set_scrollback(0);
            }
            out.push_str(&self.parser.screen().state_formatted());
            self.keyboard_protocol.emit_main_restore(&mut out);
        }
        self.keyboard_protocol.emit_mok_restore(&mut out);
        out.into_bytes()
    }

    fn current_cursor_line(&self) -> String {
        let screen = self.parser.screen();
        let (row, col) = screen.cursor_position();
        let cols = screen.size().1.get();
        let mut line = screen
            .rows(0, cols)
            .nth(usize::from(row))
            .unwrap_or_default();
        while line.len() < usize::from(col) {
            line.push(' ');
        }
        line
    }
}

#[cfg(unix)]
type PtyMasterWriteFd = Arc<Mutex<Option<std::os::fd::OwnedFd>>>;

struct PtyTabEntry {
    id: String,
    title: String,
    cwd: String,
    cols: u16,
    rows: u16,
    buffer: Arc<Mutex<PtyTabBuffer>>,
    redactor: Arc<RwLock<VaultRedactor>>,
    stream_tx: tokio::sync::broadcast::Sender<PtyStreamFrame>,
    generation: Arc<AtomicU64>,
    secrets_fingerprint: [u8; 32],
    #[cfg(unix)]
    master_write_fd: PtyMasterWriteFd,
    #[cfg(unix)]
    shell_ready: Arc<AtomicBool>,
    #[cfg(unix)]
    prompt_ready: Arc<AtomicBool>,
    #[cfg(unix)]
    has_received_input: Arc<AtomicBool>,
    child_pid: Option<u32>,
}

struct PtyTabSnapshot {
    id: String,
    title: String,
    cwd: String,
    cols: u16,
    rows: u16,
    buffer: Arc<Mutex<PtyTabBuffer>>,
    redactor: Arc<RwLock<VaultRedactor>>,
}

impl PtyTabEntry {
    fn snapshot(&self) -> PtyTabSnapshot {
        PtyTabSnapshot {
            id: self.id.clone(),
            title: self.title.clone(),
            cwd: self.cwd.clone(),
            cols: self.cols,
            rows: self.rows,
            buffer: Arc::clone(&self.buffer),
            redactor: Arc::clone(&self.redactor),
        }
    }
}

fn compute_secrets_fingerprint(secrets: &[ResolvedVaultSecret]) -> [u8; 32] {
    let mut pairs: Vec<(&str, &str, &str)> = secrets
        .iter()
        .map(|s| {
            (
                s.name.as_str(),
                s.value.as_str(),
                s.target_path.as_deref().unwrap_or(""),
            )
        })
        .collect();
    pairs.sort_unstable();
    let mut hasher = Sha256::new();
    for (name, val, path) in pairs {
        hasher.update((name.len() as u64).to_le_bytes());
        hasher.update(name.as_bytes());
        hasher.update((val.len() as u64).to_le_bytes());
        hasher.update(val.as_bytes());
        hasher.update((path.len() as u64).to_le_bytes());
        hasher.update(path.as_bytes());
    }
    hasher.finalize().into()
}

struct ExecRunEntry {
    exec_id: String,
    command: String,
    status: String,
    exit_code: Option<i32>,
    started_at: Instant,
    duration_label: String,
    stdout: String,
    stderr: String,
    stdout_redactor: Arc<Mutex<StreamingVaultRedactor>>,
    stderr_redactor: Arc<Mutex<StreamingVaultRedactor>>,
    killed_by_user: bool,
    kill_tx: Option<tokio::sync::watch::Sender<bool>>,
}

#[derive(Default)]
struct AgentTerminalState {
    next_tab_num: u64,
    tabs: Vec<PtyTabEntry>,
    exec_runs: VecDeque<ExecRunEntry>,
}

/// Seed `TerminalSessionManager::global_seq` from the wall clock so a container restart never
/// resets PTY sequence numbers below a stale `screen.seq` still cached in an open browser tab,
/// while staying well inside JavaScript's `Number.MAX_SAFE_INTEGER` (2^53 - 1).
fn initial_terminal_global_seq() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .and_then(|ms| ms.checked_mul(100))
        .filter(|&v| v > 0)
        .unwrap_or(1)
}

/// Process-wide manager for per-agent persistent PTY tabs and live `shell_exec` runs.
pub struct TerminalSessionManager {
    event_bus: RuntimeEventBus,
    by_agent: Arc<Mutex<BTreeMap<String, AgentTerminalState>>>,
    global_seq: Arc<AtomicU64>,
}

impl std::fmt::Debug for TerminalSessionManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TerminalSessionManager")
            .finish_non_exhaustive()
    }
}

impl Drop for TerminalSessionManager {
    fn drop(&mut self) {
        let drained: Vec<AgentTerminalState> = {
            let mut guard = lock_ok(&self.by_agent);
            std::mem::take(&mut *guard).into_values().collect()
        };
        for mut state in drained {
            for tab in state.tabs.drain(..) {
                tab.generation.store(0, Ordering::SeqCst);
                #[cfg(unix)]
                {
                    let _ = lock_ok(&tab.master_write_fd).take();
                    kill_pty_tab_process(tab.child_pid);
                }
                let _ = tab.child_pid;
            }
            for mut run in state.exec_runs.drain(..) {
                if let Some(kill_tx) = run.kill_tx.take() {
                    let _ = kill_tx.send(true);
                }
            }
        }
    }
}

impl TerminalSessionManager {
    pub fn new(event_bus: RuntimeEventBus) -> Self {
        Self {
            event_bus,
            by_agent: Arc::new(Mutex::new(BTreeMap::new())),
            global_seq: Arc::new(AtomicU64::new(initial_terminal_global_seq())),
        }
    }

    pub fn agent_tab_count(&self, agent_id: &str) -> usize {
        let guard = lock_ok(&self.by_agent);
        guard.get(agent_id).map_or(0, |s| s.tabs.len())
    }

    /// Ensure the default `"main"` PTY tab exists for `agent_id` when `shell_exec` is enabled.
    pub fn ensure_main_tab(
        &self,
        config: &ShellExecConfig,
        agent_id: &str,
        secrets: &[ResolvedVaultSecret],
    ) -> Result<(), String> {
        #[cfg(unix)]
        let pending_boot = {
            let mut guard = lock_ok(&self.by_agent);
            if let Some(state) = guard.get_mut(agent_id) {
                state.tabs.retain(|t| lock_ok(&t.buffer).running);
                if state.tabs.is_empty() {
                    None
                } else {
                    let wait_target = state
                        .tabs
                        .iter()
                        .find(|t| t.id == "main")
                        .or_else(|| state.tabs.first())
                        .and_then(|t| {
                            if t.prompt_ready.load(Ordering::Acquire) {
                                None
                            } else {
                                let seq = lock_ok(&t.buffer).seq;
                                Some((
                                    Arc::clone(&t.buffer),
                                    seq,
                                    Arc::clone(&t.shell_ready),
                                    Arc::clone(&t.prompt_ready),
                                ))
                            }
                        });
                    Some(wait_target)
                }
            } else {
                None
            }
        };
        #[cfg(unix)]
        if let Some(wait_target) = pending_boot {
            if let Some((buffer, prev_seq, shell_ready, prompt_ready)) = wait_target {
                wait_for_tab_output_after(&buffer, prev_seq, &shell_ready, &prompt_ready);
            }
            let _ = self.sync_agent_tabs_secrets(config, agent_id, secrets);
            return Ok(());
        }
        #[cfg(not(unix))]
        {
            let has_tabs = {
                let mut guard = lock_ok(&self.by_agent);
                if let Some(state) = guard.get_mut(agent_id) {
                    state.tabs.retain(|t| lock_ok(&t.buffer).running);
                    !state.tabs.is_empty()
                } else {
                    false
                }
            };
            if has_tabs {
                let _ = self.sync_agent_tabs_secrets(config, agent_id, secrets);
                return Ok(());
            }
        }
        let _ = self
            .open_tab(
                config,
                agent_id,
                Some("main".to_string()),
                Some("main".to_string()),
                None,
                DEFAULT_PTY_COLS,
                DEFAULT_PTY_ROWS,
                secrets,
            )
            .map_err(|err| err.detail())?;
        Ok(())
    }

    /// Synchronize open PTY tabs for `agent_id` when Vault secrets change.
    ///
    /// Materializes any `target_path` secret files and, for each open tab whose secret
    /// fingerprint differs from `secrets`, respawns the interactive PTY shell in-place with
    /// the updated environment while preserving tab id, title, working directory, dimensions,
    /// and scrollback ringbuffer. Returns the number of tabs refreshed.
    pub fn sync_agent_tabs_secrets(
        &self,
        config: &ShellExecConfig,
        agent_id: &str,
        secrets: &[ResolvedVaultSecret],
    ) -> usize {
        let Some(workdir) = AgentWorkdir::parse(agent_id) else {
            return 0;
        };
        let _ = crate::shell_exec::ensure_agent_workspace_dir_sync(
            config.workspace_root(),
            config.workspace_identity(),
            workdir.as_str(),
        );
        for secret in secrets {
            if let Some(rel_path) = secret.target_path.as_deref() {
                let _ = crate::vault::materialize_secret_file_for_agent(
                    config,
                    agent_id,
                    rel_path,
                    &secret.value,
                );
            }
        }
        let next_fp = compute_secrets_fingerprint(secrets);
        let next_redactor = VaultRedactor::new(secrets);

        struct StaleTabSpec {
            id: String,
            cwd: String,
            cols: u16,
            rows: u16,
            buffer: Arc<Mutex<PtyTabBuffer>>,
            redactor: Arc<RwLock<VaultRedactor>>,
            stream_tx: tokio::sync::broadcast::Sender<PtyStreamFrame>,
            generation: Arc<AtomicU64>,
            next_gen: u64,
            prev_fp: [u8; 32],
            #[cfg(unix)]
            old_master_write_fd: PtyMasterWriteFd,
            prev_pid: Option<u32>,
        }

        let stale_tabs: Vec<StaleTabSpec> = {
            let mut guard = lock_ok(&self.by_agent);
            let Some(agent_state) = guard.get_mut(agent_id) else {
                return 0;
            };
            agent_state
                .tabs
                .iter_mut()
                .filter(|t| t.secrets_fingerprint != next_fp)
                .map(|t| {
                    let prev_fp = t.secrets_fingerprint;
                    t.secrets_fingerprint = next_fp;
                    *rw_write_ok(&t.redactor) = next_redactor.clone();
                    let next_gen = t.generation.fetch_add(1, Ordering::SeqCst) + 1;
                    StaleTabSpec {
                        id: t.id.clone(),
                        cwd: t.cwd.clone(),
                        cols: t.cols,
                        rows: t.rows,
                        buffer: Arc::clone(&t.buffer),
                        redactor: Arc::clone(&t.redactor),
                        stream_tx: t.stream_tx.clone(),
                        generation: Arc::clone(&t.generation),
                        next_gen,
                        prev_fp,
                        #[cfg(unix)]
                        old_master_write_fd: Arc::clone(&t.master_write_fd),
                        prev_pid: t.child_pid,
                    }
                })
                .collect()
        };

        if stale_tabs.is_empty() {
            return 0;
        }

        let mut refreshed = 0usize;
        for spec in stale_tabs {
            let _ = (
                &workdir,
                &spec.cwd,
                spec.cols,
                spec.rows,
                &spec.buffer,
                &spec.redactor,
                &spec.generation,
                spec.next_gen,
                spec.prev_fp,
                spec.prev_pid,
            );
            #[cfg(unix)]
            {
                if spec.generation.load(Ordering::SeqCst) != spec.next_gen {
                    continue;
                }
                let effective_cwd = spec
                    .prev_pid
                    .and_then(|pid| {
                        let proc_cwd = std::fs::read_link(format!("/proc/{pid}/cwd")).ok()?;
                        let home = config.workspace_root().join(workdir.as_str());
                        let rel = proc_cwd.strip_prefix(&home).ok()?;
                        sanitize_relative_cwd(&rel.to_string_lossy()).ok()
                    })
                    .unwrap_or_else(|| spec.cwd.clone());

                let _ = lock_ok(&spec.old_master_write_fd).take();
                kill_pty_tab_process(spec.prev_pid);

                let seq_before_spawn = self.prepare_tab_buffer_for_respawn_with_stream(
                    agent_id,
                    &spec.id,
                    &spec.buffer,
                    Some(&spec.stream_tx),
                );
                let new_shell_ready = Arc::new(AtomicBool::new(false));
                let new_prompt_ready = Arc::new(AtomicBool::new(false));
                let new_has_received_input = Arc::new(AtomicBool::new(false));

                match self.spawn_unix_pty_shell(
                    config,
                    &workdir,
                    &effective_cwd,
                    spec.cols,
                    spec.rows,
                    secrets,
                    agent_id,
                    &spec.id,
                    Arc::clone(&spec.buffer),
                    Arc::clone(&spec.redactor),
                    spec.stream_tx.clone(),
                    Arc::clone(&spec.generation),
                    spec.next_gen,
                    Arc::clone(&new_shell_ready),
                    Arc::clone(&new_prompt_ready),
                ) {
                    Ok((new_master_fd, new_pid)) => {
                        {
                            let mut buf = lock_ok(&spec.buffer);
                            buf.running = true;
                        }
                        let committed = {
                            let mut guard = lock_ok(&self.by_agent);
                            if let Some(agent_state) = guard.get_mut(agent_id)
                                && let Some(entry) =
                                    agent_state.tabs.iter_mut().find(|t| t.id == spec.id)
                                && entry.generation.load(Ordering::SeqCst) == spec.next_gen
                            {
                                entry.cwd = effective_cwd;
                                entry.secrets_fingerprint = next_fp;
                                entry.master_write_fd = new_master_fd;
                                entry.shell_ready = Arc::clone(&new_shell_ready);
                                entry.prompt_ready = Arc::clone(&new_prompt_ready);
                                entry.has_received_input = new_has_received_input;
                                entry.child_pid = new_pid;
                                refreshed += 1;
                                true
                            } else {
                                false
                            }
                        };
                        if committed {
                            wait_for_tab_output_after(
                                &spec.buffer,
                                seq_before_spawn,
                                &new_shell_ready,
                                &new_prompt_ready,
                            );
                        } else {
                            spec.generation
                                .fetch_max(spec.next_gen.saturating_add(1), Ordering::SeqCst);
                            kill_pty_tab_process(new_pid);
                        }
                    }
                    Err(_) => {
                        let mut guard = lock_ok(&self.by_agent);
                        if let Some(agent_state) = guard.get_mut(agent_id)
                            && let Some(entry) =
                                agent_state.tabs.iter_mut().find(|t| t.id == spec.id)
                            && entry.generation.load(Ordering::SeqCst) == spec.next_gen
                        {
                            entry.secrets_fingerprint = spec.prev_fp;
                        }
                    }
                }
            }
            #[cfg(not(unix))]
            {
                let _ = self.prepare_tab_buffer_for_respawn_with_stream(
                    agent_id,
                    &spec.id,
                    &spec.buffer,
                    Some(&spec.stream_tx),
                );
                let mut guard = lock_ok(&self.by_agent);
                if let Some(agent_state) = guard.get_mut(agent_id)
                    && let Some(entry) = agent_state.tabs.iter_mut().find(|t| t.id == spec.id)
                    && entry.generation.load(Ordering::SeqCst) == spec.next_gen
                {
                    entry.secrets_fingerprint = next_fp;
                    refreshed += 1;
                }
            }
        }
        refreshed
    }

    /// Emit a line-reset (`\r\x1b[2K`) when the current PTY line is blank or sitting at an idle
    /// shell prompt (or `\r\n` if partial non-prompt output is present) before respawning a shell
    /// into the same [`PtyTabBuffer`], preventing duplicate `~ $ ~ $ ` prompts on Vault updates.
    #[cfg(test)]
    fn prepare_tab_buffer_for_respawn(
        &self,
        agent_id: &str,
        tab_id: &str,
        buffer: &Arc<Mutex<PtyTabBuffer>>,
    ) -> u64 {
        self.prepare_tab_buffer_for_respawn_with_stream(agent_id, tab_id, buffer, None)
    }

    fn prepare_tab_buffer_for_respawn_with_stream(
        &self,
        agent_id: &str,
        tab_id: &str,
        buffer: &Arc<Mutex<PtyTabBuffer>>,
        stream_tx: Option<&tokio::sync::broadcast::Sender<PtyStreamFrame>>,
    ) -> u64 {
        let (reset_bytes, seq) = {
            let mut buf = lock_ok(buffer);
            #[cfg(any(unix, test))]
            {
                buf.shell_ready_byte_offset = None;
            }
            if buf.recent_tail.is_empty() {
                return buf.seq;
            }
            let reset = respawn_line_reset_sequence_from_buffer(&buf);
            if reset.is_empty() {
                return buf.seq;
            }
            buf.push_bytes(reset);
            buf.seq = buf.seq.saturating_add(1);
            self.global_seq
                .fetch_max(buf.seq.saturating_add(1), Ordering::Relaxed);
            (reset, buf.seq)
        };
        if let Some(tx) = stream_tx {
            let _ = tx.send(PtyStreamFrame::Output {
                seq,
                bytes: Arc::<[u8]>::from(reset_bytes),
            });
        }
        let b64 = base64::engine::general_purpose::STANDARD.encode(reset_bytes);
        self.event_bus
            .publish(RuntimeEvent::TerminalUpdated(TerminalUpdated {
                agent_id: agent_id.to_string(),
                status: TerminalEventStatus::PtyOutput,
                tab_id: Some(tab_id.to_string()),
                exec_id: None,
                seq: Some(seq),
                chunk_b64: Some(b64),
            }));
        seq
    }

    #[allow(clippy::too_many_arguments)]
    pub fn open_tab(
        &self,
        config: &ShellExecConfig,
        agent_id: &str,
        explicit_id: Option<String>,
        title: Option<String>,
        cwd_rel: Option<&str>,
        cols: u16,
        rows: u16,
        secrets: &[ResolvedVaultSecret],
    ) -> Result<TerminalTabView, OpenTabError> {
        let workdir = AgentWorkdir::parse(agent_id).ok_or(OpenTabError::InvalidAgent)?;
        let clean_cwd = sanitize_relative_cwd(cwd_rel.unwrap_or(""))?;
        let cols = cols.clamp(20, 300);
        let rows = rows.clamp(8, 120);

        let _ = crate::shell_exec::ensure_agent_workspace_dir_sync(
            config.workspace_root(),
            config.workspace_identity(),
            workdir.as_str(),
        );

        for secret in secrets {
            if let Some(rel_path) = secret.target_path.as_deref() {
                let _ = crate::vault::materialize_secret_file_for_agent(
                    config,
                    agent_id,
                    rel_path,
                    &secret.value,
                );
            }
        }

        let (tab_id, tab_title) = {
            let mut guard = lock_ok(&self.by_agent);
            let agent_state = guard.entry(agent_id.to_string()).or_default();
            if agent_state.tabs.len() >= MAX_PTY_TABS_PER_AGENT {
                return Err(OpenTabError::TabLimitReached);
            }
            let id = match explicit_id {
                Some(id) if !agent_state.tabs.iter().any(|t| t.id == id) => id,
                _ => {
                    if agent_state.tabs.is_empty() {
                        agent_state.next_tab_num = 1;
                        "main".to_string()
                    } else {
                        loop {
                            agent_state.next_tab_num =
                                agent_state.next_tab_num.saturating_add(1).max(2);
                            let candidate = format!("tab-{}", agent_state.next_tab_num);
                            if !agent_state.tabs.iter().any(|t| t.id == candidate) {
                                break candidate;
                            }
                        }
                    }
                }
            };
            let normalized_title = title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.chars().take(36).collect::<String>())
                .unwrap_or_else(|| {
                    if !clean_cwd.is_empty() {
                        clean_cwd
                            .rsplit('/')
                            .next()
                            .unwrap_or(&id)
                            .chars()
                            .take(36)
                            .collect()
                    } else {
                        id.clone()
                    }
                });
            (id, normalized_title)
        };

        let initial_seq = self.global_seq.fetch_add(1, Ordering::Relaxed);
        let buffer = Arc::new(Mutex::new(PtyTabBuffer::with_size(initial_seq, cols, rows)));
        let initial_redactor = VaultRedactor::new(secrets);
        let tab_redactor = Arc::new(RwLock::new(initial_redactor.clone()));
        let (stream_tx, _) = tokio::sync::broadcast::channel(PTY_WS_STREAM_CAPACITY);
        let generation = Arc::new(AtomicU64::new(1));
        let secrets_fingerprint = compute_secrets_fingerprint(secrets);
        #[cfg(unix)]
        let shell_ready = Arc::new(AtomicBool::new(false));
        #[cfg(unix)]
        let prompt_ready = Arc::new(AtomicBool::new(false));
        #[cfg(unix)]
        let has_received_input = Arc::new(AtomicBool::new(false));

        #[cfg(unix)]
        let (master_write_fd, child_pid) = self.spawn_unix_pty_shell(
            config,
            &workdir,
            &clean_cwd,
            cols,
            rows,
            secrets,
            agent_id,
            &tab_id,
            Arc::clone(&buffer),
            Arc::clone(&tab_redactor),
            stream_tx.clone(),
            Arc::clone(&generation),
            1,
            Arc::clone(&shell_ready),
            Arc::clone(&prompt_ready),
        )?;

        #[cfg(not(unix))]
        let child_pid: Option<u32> = {
            let _ = &workdir;
            None
        };

        #[cfg(unix)]
        let shell_ready_for_wait = Arc::clone(&shell_ready);
        #[cfg(unix)]
        let prompt_ready_for_wait = Arc::clone(&prompt_ready);

        let snapshot = {
            let mut guard = lock_ok(&self.by_agent);
            let agent_state = guard.entry(agent_id.to_string()).or_default();
            if let Some(existing) = agent_state.tabs.iter().find(|t| t.id == tab_id) {
                generation.store(0, Ordering::SeqCst);
                #[cfg(unix)]
                kill_pty_tab_process(child_pid);
                let snap = existing.snapshot();
                #[cfg(unix)]
                let existing_wait = if existing.prompt_ready.load(Ordering::Acquire) {
                    None
                } else {
                    let existing_seq = lock_ok(&existing.buffer).seq;
                    Some((
                        Arc::clone(&existing.buffer),
                        existing_seq,
                        Arc::clone(&existing.shell_ready),
                        Arc::clone(&existing.prompt_ready),
                    ))
                };
                drop(guard);
                #[cfg(unix)]
                if let Some((buf, prev_seq, s_ready, p_ready)) = existing_wait {
                    wait_for_tab_output_after(&buf, prev_seq, &s_ready, &p_ready);
                }
                return Ok(tab_snapshot_to_view(&snap, &initial_redactor));
            }
            if agent_state.tabs.len() >= MAX_PTY_TABS_PER_AGENT {
                generation.store(0, Ordering::SeqCst);
                #[cfg(unix)]
                kill_pty_tab_process(child_pid);
                return Err(OpenTabError::TabLimitReached);
            }
            let entry = PtyTabEntry {
                id: tab_id.clone(),
                title: tab_title,
                cwd: clean_cwd,
                cols,
                rows,
                buffer,
                redactor: tab_redactor,
                stream_tx,
                generation,
                secrets_fingerprint,
                #[cfg(unix)]
                master_write_fd,
                #[cfg(unix)]
                shell_ready,
                #[cfg(unix)]
                prompt_ready,
                #[cfg(unix)]
                has_received_input,
                child_pid,
            };
            let snap = entry.snapshot();
            agent_state.tabs.push(entry);
            snap
        };
        self.event_bus
            .publish(RuntimeEvent::TerminalUpdated(TerminalUpdated {
                agent_id: agent_id.to_string(),
                status: TerminalEventStatus::TabOpened,
                tab_id: Some(tab_id),
                exec_id: None,
                seq: Some(initial_seq),
                chunk_b64: None,
            }));

        #[cfg(unix)]
        wait_for_tab_output_after(
            &snapshot.buffer,
            initial_seq,
            &shell_ready_for_wait,
            &prompt_ready_for_wait,
        );

        let view = tab_snapshot_to_view(&snapshot, &initial_redactor);

        Ok(view)
    }

    #[cfg(unix)]
    #[allow(clippy::too_many_arguments)]
    fn spawn_unix_pty_shell(
        &self,
        config: &ShellExecConfig,
        workdir: &AgentWorkdir,
        clean_cwd: &str,
        cols: u16,
        rows: u16,
        secrets: &[ResolvedVaultSecret],
        agent_id: &str,
        tab_id: &str,
        buffer: Arc<Mutex<PtyTabBuffer>>,
        tab_redactor: Arc<RwLock<VaultRedactor>>,
        stream_tx: tokio::sync::broadcast::Sender<PtyStreamFrame>,
        generation: Arc<AtomicU64>,
        expected_gen: u64,
        shell_ready: Arc<AtomicBool>,
        prompt_ready: Arc<AtomicBool>,
    ) -> Result<(PtyMasterWriteFd, Option<u32>), OpenTabError> {
        use std::os::fd::AsRawFd;
        use std::process::Stdio;

        let (master_fd, slave_fd) = open_cloexec_pty(rows, cols)?;

        let master_read_fd = master_fd
            .try_clone()
            .map_err(|err| OpenTabError::Spawn(format!("clone master fd: {err}")))?;
        let master_write_fd = Arc::new(Mutex::new(Some(master_fd)));

        let slave_stdin = std::fs::File::from(slave_fd);
        let slave_stdout = slave_stdin
            .try_clone()
            .map_err(|err| OpenTabError::Spawn(format!("clone slave stdout: {err}")))?;
        let slave_stderr = slave_stdin
            .try_clone()
            .map_err(|err| OpenTabError::Spawn(format!("clone slave stderr: {err}")))?;

        let home = config.workspace_root().join(workdir.as_str());
        let target_dir = if clean_cwd.is_empty() {
            home.clone()
        } else {
            home.join(clean_cwd)
        };
        let homebrew_cache = homebrew_cache_dir(config.workspace_root());
        let mut env = vec![
            (
                "PATH".to_string(),
                SHELL_EXEC_PASSTHROUGH_PATH(config, &home),
            ),
            ("HOME".to_string(), home.to_string_lossy().into_owned()),
            ("USER".to_string(), workdir.as_str().to_string()),
            ("LOGNAME".to_string(), workdir.as_str().to_string()),
            ("TERM".to_string(), "xterm-256color".to_string()),
            ("COLORTERM".to_string(), "truecolor".to_string()),
            ("SHELL".to_string(), "/bin/bash".to_string()),
            (
                "XDG_DATA_DIRS".to_string(),
                DEFAULT_PTY_XDG_DATA_DIRS.to_string(),
            ),
            ("HOMEBREW_NO_ANALYTICS".to_string(), "1".to_string()),
            ("HOMEBREW_NO_ENV_HINTS".to_string(), "1".to_string()),
            (
                "HOMEBREW_CACHE".to_string(),
                homebrew_cache.to_string_lossy().into_owned(),
            ),
            ("HOMEBREW_NO_AUTO_UPDATE".to_string(), "1".to_string()),
        ];
        let proxy_active = crate::shell_exec::has_active_proxy_env(|name| std::env::var(name).ok());
        for name in SHELL_EXEC_PASSTHROUGH_ENV {
            if (*name == "NO_PROXY" || *name == "no_proxy") && !proxy_active {
                continue;
            }
            if let Ok(val) = std::env::var(name)
                && !val.trim().is_empty()
                && !env.iter().any(|(k, _)| k == name)
            {
                env.push(((*name).to_string(), val));
            }
        }
        for secret in secrets {
            if crate::vault::validate_secret_name(&secret.name).is_ok() {
                if let Some(existing) = env.iter_mut().find(|(k, _)| k == &secret.name) {
                    existing.1 = secret.value.clone();
                } else {
                    env.push((secret.name.clone(), secret.value.clone()));
                }
            }
        }
        let (brew_proxy_token, brew_proxy_lease) =
            crate::shell_exec::acquire_pty_brew_lease(config.identity());
        env.retain(|(k, _)| k != crate::shell_exec::KREWOS_BREW_PROXY_TOKEN_ENV);
        env.push((
            crate::shell_exec::KREWOS_BREW_PROXY_TOKEN_ENV.to_string(),
            brew_proxy_token,
        ));

        let bootstrap_script = pty_bootstrap_script(SHELL_EXEC_NOFILE_MAX, DEFAULT_PTY_PS1);

        let mut command = std::process::Command::new("/bin/bash");
        command
            .args([
                "-c",
                &bootstrap_script,
                "krewos-pty",
                &target_dir.to_string_lossy(),
            ])
            .env_clear()
            .envs(env.iter().map(|(k, v)| (k, v)))
            .current_dir(config.workspace_root())
            .stdin(Stdio::from(slave_stdin))
            .stdout(Stdio::from(slave_stdout))
            .stderr(Stdio::from(slave_stderr));

        {
            use std::os::unix::process::CommandExt;
            let nproc_limit = config.nproc_max();
            if let SandboxIdentity::SwitchTo { uid, gid } = config.identity() {
                command.gid(gid.get()).uid(uid.get());
            }
            // SAFETY: `setrlimit`, `setsid`, and `ioctl(0, TIOCSCTTY, 0)` are async-signal-safe
            // syscalls applying resource caps, creating the session, and attaching the slave PTY.
            unsafe {
                command.pre_exec(move || {
                    lower_nofile_rlimit(u64::from(SHELL_EXEC_NOFILE_MAX));
                    if let Some(nproc) = nproc_limit {
                        lower_nproc_rlimit(u64::from(nproc));
                    }
                    let _ = libc::setsid();
                    let _ = libc::ioctl(0, libc::TIOCSCTTY as _, 0);
                    Ok(())
                });
            }
        }

        let mut child = command
            .spawn()
            .map_err(|err| OpenTabError::Spawn(format!("spawn bash PTY failed: {err}")))?;
        // Close parent copies of the slave PTY descriptors immediately so only the child holds them.
        drop(command);
        brew_proxy_lease.bind_pty_root_pid(child.id());
        let child_pid = Some(child.id());

        let bus = self.event_bus.clone();
        let agent_owned = agent_id.to_string();
        let tab_owned = tab_id.to_string();
        let buffer_for_reader = Arc::clone(&buffer);
        let by_agent_for_reader = Arc::clone(&self.by_agent);
        let master_write_for_reader = Arc::clone(&master_write_fd);
        let global_seq_for_reader = Arc::clone(&self.global_seq);

        // Dedicated reader thread for the master PTY fd.
        std::thread::Builder::new()
            .name(format!("pty-read-{agent_id}-{tab_id}"))
            .spawn(move || {
                let _brew_lease = brew_proxy_lease;
                let raw_fd = master_read_fd.as_raw_fd();
                let mut chunk = [0u8; 4096];
                let mut stream_redactor = crate::vault::StreamingVaultRedactor::default();
                let emit_scrubbed = |scrubbed: &[u8]| {
                    if scrubbed.is_empty() {
                        return;
                    }
                    let seq = {
                        let mut buf = lock_ok(&buffer_for_reader);
                        buf.push_bytes(scrubbed);
                        buf.seq = buf.seq.saturating_add(1);
                        global_seq_for_reader
                            .fetch_max(buf.seq.saturating_add(1), Ordering::Relaxed);
                        if !prompt_ready.load(Ordering::Acquire)
                            && let Some(ready_offset) = buf.shell_ready_byte_offset
                            && tail_has_visible_text(&buf, ready_offset)
                        {
                            prompt_ready.store(true, Ordering::Release);
                        }
                        buf.seq
                    };
                    let _ = stream_tx.send(PtyStreamFrame::Output {
                        seq,
                        bytes: Arc::<[u8]>::from(scrubbed),
                    });
                    let b64 = base64::engine::general_purpose::STANDARD.encode(scrubbed);
                    bus.publish(RuntimeEvent::TerminalUpdated(TerminalUpdated {
                        agent_id: agent_owned.clone(),
                        status: TerminalEventStatus::PtyOutput,
                        tab_id: Some(tab_owned.clone()),
                        exec_id: None,
                        seq: Some(seq),
                        chunk_b64: Some(b64),
                    }));
                };

                loop {
                    if stream_redactor.has_pending() {
                        let mut pfd = libc::pollfd {
                            fd: raw_fd,
                            events: libc::POLLIN | libc::POLLHUP | libc::POLLERR,
                            revents: 0,
                        };
                        // SAFETY: `pfd` is a valid stack `pollfd` for the open `master_read_fd`.
                        let poll_rc = unsafe { libc::poll(&mut pfd, 1, 20) };
                        if poll_rc == 0 {
                            if generation.load(Ordering::SeqCst) != expected_gen {
                                break;
                            }
                            let flushed = {
                                let red = rw_read_ok(&tab_redactor);
                                stream_redactor.flush(&red)
                            };
                            emit_scrubbed(&flushed);
                            continue;
                        }
                    }

                    // SAFETY: `master_read_fd` is owned by this closure for the duration of the loop.
                    let n = unsafe {
                        libc::read(
                            raw_fd,
                            chunk.as_mut_ptr().cast::<libc::c_void>(),
                            chunk.len(),
                        )
                    };
                    if n <= 0 {
                        if n < 0 {
                            let err = std::io::Error::last_os_error();
                            if err.kind() == std::io::ErrorKind::Interrupted {
                                continue;
                            }
                        }
                        break;
                    }
                    if generation.load(Ordering::SeqCst) != expected_gen {
                        break;
                    }
                    if !shell_ready.load(Ordering::Acquire) && pty_is_noncanonical(raw_fd) {
                        {
                            let mut buf = lock_ok(&buffer_for_reader);
                            if buf.shell_ready_byte_offset.is_none() {
                                buf.shell_ready_byte_offset = Some(buf.total_bytes_written);
                            }
                        }
                        shell_ready.store(true, Ordering::Release);
                    }
                    let count = n as usize;
                    let bytes = &chunk[..count];
                    let scrubbed = {
                        let red = rw_read_ok(&tab_redactor);
                        stream_redactor.push_chunk(bytes, &red)
                    };
                    emit_scrubbed(&scrubbed);
                }
                let _ = child.wait();
                if generation.load(Ordering::SeqCst) != expected_gen {
                    return;
                }
                let trailing = {
                    let red = rw_read_ok(&tab_redactor);
                    stream_redactor.flush(&red)
                };
                emit_scrubbed(&trailing);
                let _ = lock_ok(&master_write_for_reader).take();
                let seq = {
                    let mut buf = lock_ok(&buffer_for_reader);
                    buf.running = false;
                    buf.seq = buf.seq.saturating_add(1);
                    global_seq_for_reader.fetch_max(buf.seq.saturating_add(1), Ordering::Relaxed);
                    buf.seq
                };
                {
                    let mut guard = lock_ok(&by_agent_for_reader);
                    if let Some(agent_state) = guard.get_mut(&agent_owned) {
                        agent_state.tabs.retain(|t| {
                            !(t.id == tab_owned
                                && t.generation.load(Ordering::SeqCst) == expected_gen)
                        });
                    }
                }
                let _ = stream_tx.send(PtyStreamFrame::Exited);
                bus.publish(RuntimeEvent::TerminalUpdated(TerminalUpdated {
                    agent_id: agent_owned,
                    status: TerminalEventStatus::TabExited,
                    tab_id: Some(tab_owned),
                    exec_id: None,
                    seq: Some(seq),
                    chunk_b64: None,
                }));
            })
            .map_err(|err| OpenTabError::Spawn(format!("spawn pty reader thread: {err}")))?;

        Ok((master_write_fd, child_pid))
    }

    pub fn patch_tab(
        &self,
        agent_id: &str,
        tab_id: &str,
        title: Option<&str>,
        cols: Option<u16>,
        rows: Option<u16>,
        redactor: &VaultRedactor,
    ) -> Option<TerminalTabView> {
        let snap = {
            let mut guard = lock_ok(&self.by_agent);
            let agent_state = guard.get_mut(agent_id)?;
            let entry = agent_state.tabs.iter_mut().find(|t| t.id == tab_id)?;
            if let Some(new_title) = title.map(str::trim).filter(|s| !s.is_empty()) {
                entry.title = new_title.chars().take(36).collect();
            }
            let next_cols = cols.map(|c| c.clamp(20, 300)).unwrap_or(entry.cols);
            let next_rows = rows.map(|r| r.clamp(8, 120)).unwrap_or(entry.rows);
            if next_cols != entry.cols || next_rows != entry.rows {
                entry.cols = next_cols;
                entry.rows = next_rows;
                lock_ok(&entry.buffer).resize(next_cols, next_rows);
                #[cfg(unix)]
                resize_unix_pty(
                    &entry.master_write_fd,
                    entry.child_pid,
                    next_cols,
                    next_rows,
                );
            }
            entry.snapshot()
        };
        Some(tab_snapshot_to_view(&snap, redactor))
    }

    pub fn resize_tab(&self, agent_id: &str, tab_id: &str, cols: u16, rows: u16) -> bool {
        let mut guard = lock_ok(&self.by_agent);
        let Some(agent_state) = guard.get_mut(agent_id) else {
            return false;
        };
        let Some(entry) = agent_state.tabs.iter_mut().find(|t| t.id == tab_id) else {
            return false;
        };
        let next_cols = cols.clamp(20, 300);
        let next_rows = rows.clamp(8, 120);
        if next_cols != entry.cols || next_rows != entry.rows {
            entry.cols = next_cols;
            entry.rows = next_rows;
            lock_ok(&entry.buffer).resize(next_cols, next_rows);
            #[cfg(unix)]
            resize_unix_pty(
                &entry.master_write_fd,
                entry.child_pid,
                next_cols,
                next_rows,
            );
        }
        true
    }

    fn subscribe_tab_stream(
        &self,
        agent_id: &str,
        tab_id: &str,
    ) -> Option<TerminalTabStreamHandle> {
        let guard = lock_ok(&self.by_agent);
        let agent_state = guard.get(agent_id)?;
        let entry = agent_state.tabs.iter().find(|t| t.id == tab_id)?;
        Some(TerminalTabStreamHandle {
            buffer: Arc::clone(&entry.buffer),
            redactor: Arc::clone(&entry.redactor),
            stream_rx: entry.stream_tx.subscribe(),
            cols: entry.cols,
            rows: entry.rows,
        })
    }

    pub fn tab_seq(&self, agent_id: &str, tab_id: &str) -> Option<u64> {
        let guard = lock_ok(&self.by_agent);
        let agent_state = guard.get(agent_id)?;
        let entry = agent_state.tabs.iter().find(|t| t.id == tab_id)?;
        let buf = lock_ok(&entry.buffer);
        Some(buf.seq)
    }

    pub fn tab_view(
        &self,
        agent_id: &str,
        tab_id: &str,
        redactor: &VaultRedactor,
    ) -> Option<TerminalTabView> {
        let snap = {
            let guard = lock_ok(&self.by_agent);
            let agent_state = guard.get(agent_id)?;
            let entry = agent_state.tabs.iter().find(|t| t.id == tab_id)?;
            entry.snapshot()
        };
        Some(tab_snapshot_to_view(&snap, redactor))
    }

    pub fn write_tab_input(
        &self,
        agent_id: &str,
        tab_id: &str,
        bytes: &[u8],
    ) -> Result<(), TabIoError> {
        if bytes.is_empty() {
            return Ok(());
        }
        let normalized = normalize_pty_input_crlf(bytes);
        let bytes = normalized.as_ref();
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;

            let (write_fd_arc, buffer, shell_ready, has_received_input) = {
                let guard = lock_ok(&self.by_agent);
                let agent_state = guard.get(agent_id).ok_or(TabIoError::NotFound)?;
                let entry = agent_state
                    .tabs
                    .iter()
                    .find(|t| t.id == tab_id)
                    .ok_or(TabIoError::NotFound)?;
                (
                    Arc::clone(&entry.master_write_fd),
                    Arc::clone(&entry.buffer),
                    Arc::clone(&entry.shell_ready),
                    Arc::clone(&entry.has_received_input),
                )
            };
            if bytes.contains(&0x04)
                && !shell_ready.load(Ordering::Acquire)
                && !has_received_input.load(Ordering::Acquire)
            {
                wait_for_pty_shell_ready(&write_fd_arc, &buffer, &shell_ready);
            }
            if bytes.iter().any(|&b| b != 0x04) {
                has_received_input.store(true, Ordering::Release);
            }
            let fd_guard = lock_ok(&write_fd_arc);
            let Some(ref owned_fd) = *fd_guard else {
                return Err(TabIoError::Closed);
            };
            let raw_fd = owned_fd.as_raw_fd();
            let mut offset = 0;
            while offset < bytes.len() {
                // SAFETY: `owned_fd` is held under `fd_guard` for the duration of the write.
                let written = unsafe {
                    libc::write(
                        raw_fd,
                        bytes[offset..].as_ptr().cast::<libc::c_void>(),
                        bytes.len() - offset,
                    )
                };
                if written < 0 {
                    let err = std::io::Error::last_os_error();
                    if err.kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(TabIoError::Io(err.to_string()));
                }
                if written == 0 {
                    break;
                }
                offset += written as usize;
            }
            Ok(())
        }
        #[cfg(not(unix))]
        {
            let _ = (agent_id, tab_id, bytes);
            Err(TabIoError::Closed)
        }
    }

    pub fn signal_tab(
        &self,
        agent_id: &str,
        tab_id: &str,
        signal_name: &str,
    ) -> Result<(), TabIoError> {
        let upper = signal_name.trim().to_ascii_uppercase();
        if upper == "EOF" {
            return self.write_tab_input(agent_id, tab_id, b"\x04");
        }
        if upper == "SIGINT" || upper == "INT" {
            let _ = self.write_tab_input(agent_id, tab_id, b"\x03");
        }
        #[cfg(unix)]
        {
            use nix::sys::signal::{Signal, killpg};
            use nix::unistd::Pid;

            let pid = {
                let guard = lock_ok(&self.by_agent);
                let agent_state = guard.get(agent_id).ok_or(TabIoError::NotFound)?;
                let entry = agent_state
                    .tabs
                    .iter()
                    .find(|t| t.id == tab_id)
                    .ok_or(TabIoError::NotFound)?;
                entry.child_pid
            };
            let sig = match upper.as_str() {
                "SIGINT" | "INT" => Signal::SIGINT,
                "SIGTERM" | "TERM" => Signal::SIGTERM,
                "SIGKILL" | "KILL" => Signal::SIGKILL,
                "SIGHUP" | "HUP" => Signal::SIGHUP,
                _ => Signal::SIGINT,
            };
            if let Some(raw_pid) = pid.and_then(|p| i32::try_from(p).ok()) {
                let _ = killpg(Pid::from_raw(raw_pid), sig);
            }
            Ok(())
        }
        #[cfg(not(unix))]
        {
            let _ = (agent_id, tab_id);
            Err(TabIoError::Closed)
        }
    }

    pub fn close_tab(&self, agent_id: &str, tab_id: &str) -> bool {
        let removed = {
            let mut guard = lock_ok(&self.by_agent);
            let Some(agent_state) = guard.get_mut(agent_id) else {
                return false;
            };
            let Some(pos) = agent_state.tabs.iter().position(|t| t.id == tab_id) else {
                return false;
            };
            agent_state.tabs.remove(pos)
        };
        #[cfg(unix)]
        {
            let _ = lock_ok(&removed.master_write_fd).take();
            kill_pty_tab_process(removed.child_pid);
        }
        let _ = removed.stream_tx.send(PtyStreamFrame::Exited);
        let _ = removed.child_pid;
        self.event_bus
            .publish(RuntimeEvent::TerminalUpdated(TerminalUpdated {
                agent_id: agent_id.to_string(),
                status: TerminalEventStatus::TabClosed,
                tab_id: Some(tab_id.to_string()),
                exec_id: None,
                seq: None,
                chunk_b64: None,
            }));
        true
    }

    pub async fn close_agent_sessions(&self, agent_id: &str) {
        let removed_state = {
            let mut guard = lock_ok(&self.by_agent);
            guard.remove(agent_id)
        };
        if let Some(mut state) = removed_state {
            for tab in state.tabs.drain(..) {
                #[cfg(unix)]
                {
                    let _ = lock_ok(&tab.master_write_fd).take();
                    kill_pty_tab_process(tab.child_pid);
                }
                let _ = tab.stream_tx.send(PtyStreamFrame::Exited);
                let _ = tab.child_pid;
            }
            for mut run in state.exec_runs.drain(..) {
                if let Some(kill_tx) = run.kill_tx.take() {
                    let _ = kill_tx.send(true);
                }
            }
        }
    }

    /// Collect root shell PIDs for all currently open interactive PTY tabs belonging to `agent_id`.
    pub fn active_pty_pids_for_agent(&self, agent_id: &str) -> Vec<u32> {
        let guard = lock_ok(&self.by_agent);
        let Some(state) = guard.get(agent_id) else {
            return Vec::new();
        };
        state.tabs.iter().filter_map(|tab| tab.child_pid).collect()
    }

    /// Register a new live `shell_exec` execution and return hooks for stdout/stderr streaming
    /// and external termination.
    pub fn begin_exec_run(
        self: &Arc<Self>,
        agent_id: &str,
        exec_id: &str,
        command: &str,
        redactor: &VaultRedactor,
    ) -> ShellExecLiveHooks {
        let (kill_tx, kill_rx) = tokio::sync::watch::channel(false);
        let scrubbed_cmd = redactor.redact_text(command);
        let stdout_redactor = Arc::new(Mutex::new(StreamingVaultRedactor::default()));
        let stderr_redactor = Arc::new(Mutex::new(StreamingVaultRedactor::default()));

        {
            let mut guard = lock_ok(&self.by_agent);
            let agent_state = guard.entry(agent_id.to_string()).or_default();
            while agent_state.exec_runs.len() >= MAX_EXEC_HISTORY_PER_AGENT {
                if let Some(pos) = agent_state
                    .exec_runs
                    .iter()
                    .rposition(|r| r.status != "running")
                {
                    agent_state.exec_runs.remove(pos);
                } else {
                    break;
                }
            }
            agent_state.exec_runs.push_front(ExecRunEntry {
                exec_id: exec_id.to_string(),
                command: scrubbed_cmd,
                status: "running".to_string(),
                exit_code: None,
                started_at: Instant::now(),
                duration_label: "running".to_string(),
                stdout: String::new(),
                stderr: String::new(),
                stdout_redactor: Arc::clone(&stdout_redactor),
                stderr_redactor: Arc::clone(&stderr_redactor),
                killed_by_user: false,
                kill_tx: Some(kill_tx),
            });
        }

        self.event_bus
            .publish(RuntimeEvent::TerminalUpdated(TerminalUpdated {
                agent_id: agent_id.to_string(),
                status: TerminalEventStatus::ExecStarted,
                tab_id: None,
                exec_id: Some(exec_id.to_string()),
                seq: Some(self.global_seq.fetch_add(1, Ordering::Relaxed)),
                chunk_b64: None,
            }));

        let mgr_stdout = Arc::clone(self);
        let agent_out = agent_id.to_string();
        let exec_out = exec_id.to_string();
        let redactor_out = redactor.clone();
        let stream_out = Arc::clone(&stdout_redactor);
        let on_stdout = Arc::new(move |chunk: &[u8]| {
            mgr_stdout.append_exec_output(
                &agent_out,
                &exec_out,
                chunk,
                false,
                &redactor_out,
                &stream_out,
            );
        });

        let mgr_stderr = Arc::clone(self);
        let agent_err = agent_id.to_string();
        let exec_err = exec_id.to_string();
        let redactor_err = redactor.clone();
        let stream_err = Arc::clone(&stderr_redactor);
        let on_stderr = Arc::new(move |chunk: &[u8]| {
            mgr_stderr.append_exec_output(
                &agent_err,
                &exec_err,
                chunk,
                true,
                &redactor_err,
                &stream_err,
            );
        });

        ShellExecLiveHooks {
            kill_rx,
            on_stdout: Some(on_stdout),
            on_stderr: Some(on_stderr),
        }
    }

    fn append_exec_output(
        &self,
        agent_id: &str,
        exec_id: &str,
        chunk: &[u8],
        is_stderr: bool,
        redactor: &VaultRedactor,
        stream_redactor: &Mutex<StreamingVaultRedactor>,
    ) {
        if chunk.is_empty() {
            return;
        }
        let scrubbed_bytes = lock_ok(stream_redactor).push_chunk(chunk, redactor);
        if scrubbed_bytes.is_empty() {
            return;
        }
        let scrubbed = String::from_utf8_lossy(&scrubbed_bytes);
        self.emit_scrubbed_exec_chunk(agent_id, exec_id, scrubbed.as_ref(), is_stderr);
    }

    fn emit_scrubbed_exec_chunk(
        &self,
        agent_id: &str,
        exec_id: &str,
        scrubbed: &str,
        is_stderr: bool,
    ) {
        if scrubbed.is_empty() {
            return;
        }
        {
            let mut guard = lock_ok(&self.by_agent);
            if let Some(agent_state) = guard.get_mut(agent_id)
                && let Some(run) = agent_state
                    .exec_runs
                    .iter_mut()
                    .find(|r| r.exec_id == exec_id)
            {
                let target = if is_stderr {
                    &mut run.stderr
                } else {
                    &mut run.stdout
                };
                if target.len() < 32_768 {
                    target.push_str(scrubbed);
                    if target.len() > 32_768 {
                        target.truncate(target.floor_char_boundary(32_768));
                    }
                }
            }
        }
        let b64 = base64::engine::general_purpose::STANDARD.encode(scrubbed.as_bytes());
        self.event_bus
            .publish(RuntimeEvent::TerminalUpdated(TerminalUpdated {
                agent_id: agent_id.to_string(),
                status: TerminalEventStatus::ExecOutput,
                tab_id: None,
                exec_id: Some(exec_id.to_string()),
                seq: Some(self.global_seq.fetch_add(1, Ordering::Relaxed)),
                chunk_b64: Some(b64),
            }));
    }

    pub fn finish_exec_run(
        &self,
        agent_id: &str,
        exec_id: &str,
        outcome: Result<&ShellExecOutcome, &crate::shell_exec::ShellExecError>,
        redactor: &VaultRedactor,
    ) {
        let (flushed_out, flushed_err) = {
            let mut guard = lock_ok(&self.by_agent);
            let mut flushed_out = Vec::new();
            let mut flushed_err = Vec::new();
            if let Some(agent_state) = guard.get_mut(agent_id)
                && let Some(run) = agent_state
                    .exec_runs
                    .iter_mut()
                    .find(|r| r.exec_id == exec_id)
            {
                run.kill_tx = None;
                flushed_out = lock_ok(&run.stdout_redactor).flush(redactor);
                flushed_err = lock_ok(&run.stderr_redactor).flush(redactor);
                let elapsed = run.started_at.elapsed();
                run.duration_label = if elapsed.as_millis() < 1000 {
                    format!("{}ms", elapsed.as_millis())
                } else {
                    format!("{:.1}s", elapsed.as_secs_f64())
                };
                match outcome {
                    Ok(out) => {
                        run.exit_code = out.exit_code;
                        run.stdout = redactor.redact_text(&out.stdout);
                        run.stderr = redactor.redact_text(&out.stderr);
                        run.status = if run.killed_by_user {
                            "killed".to_string()
                        } else if out.timed_out {
                            "timed_out".to_string()
                        } else if out.succeeded() {
                            "succeeded".to_string()
                        } else {
                            "failed".to_string()
                        };
                    }
                    Err(err) => {
                        if !flushed_out.is_empty() && run.stdout.len() < 32_768 {
                            let s = String::from_utf8_lossy(&flushed_out);
                            run.stdout.push_str(&s);
                            if run.stdout.len() > 32_768 {
                                run.stdout.truncate(run.stdout.floor_char_boundary(32_768));
                            }
                        }
                        if !flushed_err.is_empty() && run.stderr.len() < 32_768 {
                            let s = String::from_utf8_lossy(&flushed_err);
                            run.stderr.push_str(&s);
                            if run.stderr.len() > 32_768 {
                                run.stderr.truncate(run.stderr.floor_char_boundary(32_768));
                            }
                        }
                        run.status = if run.killed_by_user {
                            "killed".to_string()
                        } else {
                            "failed".to_string()
                        };
                        if run.stderr.is_empty() {
                            run.stderr = redactor.redact_text(&err.to_string());
                        }
                    }
                }
            }
            (flushed_out, flushed_err)
        };
        if !flushed_out.is_empty() {
            let b64 = base64::engine::general_purpose::STANDARD.encode(&flushed_out);
            self.event_bus
                .publish(RuntimeEvent::TerminalUpdated(TerminalUpdated {
                    agent_id: agent_id.to_string(),
                    status: TerminalEventStatus::ExecOutput,
                    tab_id: None,
                    exec_id: Some(exec_id.to_string()),
                    seq: Some(self.global_seq.fetch_add(1, Ordering::Relaxed)),
                    chunk_b64: Some(b64),
                }));
        }
        if !flushed_err.is_empty() {
            let b64 = base64::engine::general_purpose::STANDARD.encode(&flushed_err);
            self.event_bus
                .publish(RuntimeEvent::TerminalUpdated(TerminalUpdated {
                    agent_id: agent_id.to_string(),
                    status: TerminalEventStatus::ExecOutput,
                    tab_id: None,
                    exec_id: Some(exec_id.to_string()),
                    seq: Some(self.global_seq.fetch_add(1, Ordering::Relaxed)),
                    chunk_b64: Some(b64),
                }));
        }
        self.event_bus
            .publish(RuntimeEvent::TerminalUpdated(TerminalUpdated {
                agent_id: agent_id.to_string(),
                status: TerminalEventStatus::ExecFinished,
                tab_id: None,
                exec_id: Some(exec_id.to_string()),
                seq: Some(self.global_seq.fetch_add(1, Ordering::Relaxed)),
                chunk_b64: None,
            }));
    }

    pub fn kill_exec_run(&self, agent_id: &str, exec_id: &str) -> Result<(), TabIoError> {
        let kill_tx = {
            let mut guard = lock_ok(&self.by_agent);
            let agent_state = guard.get_mut(agent_id).ok_or(TabIoError::NotFound)?;
            let run = agent_state
                .exec_runs
                .iter_mut()
                .find(|r| r.exec_id == exec_id)
                .ok_or(TabIoError::NotFound)?;
            run.killed_by_user = true;
            run.kill_tx.clone().ok_or(TabIoError::Closed)?
        };
        let _ = kill_tx.send(true);
        Ok(())
    }

    pub fn abort_running_exec_runs_for_agent(&self, agent_id: &str) {
        let mut finished_ids = Vec::new();
        {
            let mut guard = lock_ok(&self.by_agent);
            if let Some(agent_state) = guard.get_mut(agent_id) {
                for run in &mut agent_state.exec_runs {
                    if run.status == "running" {
                        run.killed_by_user = true;
                        if let Some(kill_tx) = run.kill_tx.take() {
                            let _ = kill_tx.send(true);
                        }
                        let elapsed = run.started_at.elapsed();
                        run.duration_label = if elapsed.as_millis() < 1000 {
                            format!("{}ms", elapsed.as_millis())
                        } else {
                            format!("{:.1}s", elapsed.as_secs_f64())
                        };
                        run.status = "killed".to_string();
                        finished_ids.push(run.exec_id.clone());
                    }
                }
            }
        }
        for exec_id in finished_ids {
            self.event_bus
                .publish(RuntimeEvent::TerminalUpdated(TerminalUpdated {
                    agent_id: agent_id.to_string(),
                    status: TerminalEventStatus::ExecFinished,
                    tab_id: None,
                    exec_id: Some(exec_id),
                    seq: Some(self.global_seq.fetch_add(1, Ordering::Relaxed)),
                    chunk_b64: None,
                }));
        }
    }

    pub fn snapshot_for_agent(
        &self,
        agent_id: &str,
        enabled: bool,
        redactor: &VaultRedactor,
    ) -> TerminalSnapshotResponse {
        let (tab_snaps, exec_runs) = {
            let guard = lock_ok(&self.by_agent);
            let Some(agent_state) = guard.get(agent_id) else {
                return TerminalSnapshotResponse {
                    agent_id: agent_id.to_string(),
                    enabled,
                    tabs: Vec::new(),
                    exec_runs: Vec::new(),
                };
            };
            let tab_snaps: Vec<PtyTabSnapshot> =
                agent_state.tabs.iter().map(PtyTabEntry::snapshot).collect();
            let exec_runs: Vec<TerminalExecRunView> = agent_state
                .exec_runs
                .iter()
                .map(|r| TerminalExecRunView {
                    exec_id: r.exec_id.clone(),
                    command: r.command.clone(),
                    status: r.status.clone(),
                    exit_code: r.exit_code,
                    duration_label: r.duration_label.clone(),
                    stdout: r.stdout.clone(),
                    stderr: r.stderr.clone(),
                })
                .collect();
            (tab_snaps, exec_runs)
        };
        let tabs = tab_snaps
            .iter()
            .map(|snap| tab_snapshot_to_view(snap, redactor))
            .collect();
        TerminalSnapshotResponse {
            agent_id: agent_id.to_string(),
            enabled,
            tabs,
            exec_runs,
        }
    }

    /// Execute the built-in `terminal` LLM tool (`list`, `open`, `send`, `read`, `signal`, `close`).
    /// All output returned to the LLM is scrubbed through `redactor`.
    pub async fn execute_llm_tool(
        &self,
        config: &ShellExecConfig,
        agent_id: &str,
        arguments: &Value,
        secrets: &[ResolvedVaultSecret],
        redactor: &VaultRedactor,
    ) -> (bool, Value) {
        let action = arguments
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let _ = self.ensure_main_tab(config, agent_id, secrets);

        match action {
            "list" => {
                let snap = self.snapshot_for_agent(agent_id, true, redactor);
                let tabs: Vec<Value> = snap
                    .tabs
                    .iter()
                    .map(|t| {
                        json!({
                            "id": t.id,
                            "title": t.title,
                            "cwd": t.cwd,
                            "running": t.running,
                            "cols": t.cols,
                            "rows": t.rows,
                        })
                    })
                    .collect();
                (true, json!({ "tabs": tabs }))
            }
            "open" => {
                let title = arguments
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let cwd = arguments.get("cwd").and_then(Value::as_str);
                match self.open_tab(
                    config,
                    agent_id,
                    None,
                    title,
                    cwd,
                    DEFAULT_PTY_COLS,
                    DEFAULT_PTY_ROWS,
                    secrets,
                ) {
                    Ok(tab) => (
                        true,
                        json!({
                            "tab": {
                                "id": tab.id,
                                "title": tab.title,
                                "cwd": tab.cwd,
                                "running": tab.running,
                            }
                        }),
                    ),
                    Err(err) => (
                        false,
                        json!({
                            "error": err.code(),
                            "detail": err.detail(),
                        }),
                    ),
                }
            }
            "send" => {
                let tab_id = arguments
                    .get("tab_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("main");
                let Some(input) = arguments.get("input").and_then(Value::as_str) else {
                    return (
                        false,
                        json!({
                            "error": "terminal_missing_input",
                            "detail": "`input` string is required when `action` is `send`."
                        }),
                    );
                };
                match self.write_tab_input(agent_id, tab_id, input.as_bytes()) {
                    Ok(()) => {
                        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
                        (
                            true,
                            json!({
                                "tab_id": tab_id,
                                "bytes_sent": input.len(),
                            }),
                        )
                    }
                    Err(err) => (
                        false,
                        json!({
                            "error": err.code(),
                            "detail": err.detail(),
                        }),
                    ),
                }
            }
            "read" => {
                let tab_id = arguments
                    .get("tab_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("main");
                let max_lines = arguments
                    .get("lines")
                    .and_then(Value::as_u64)
                    .unwrap_or(60)
                    .clamp(1, 200) as usize;
                let snap = self.snapshot_for_agent(agent_id, true, redactor);
                let Some(tab) = snap.tabs.into_iter().find(|t| t.id == tab_id) else {
                    return (
                        false,
                        json!({
                            "error": "terminal_tab_not_found",
                            "detail": format!("PTY tab `{tab_id}` does not exist.")
                        }),
                    );
                };
                let all_lines: Vec<&str> = tab.screen_text.lines().collect();
                let start = all_lines.len().saturating_sub(max_lines);
                let tail = all_lines[start..].join("\n");
                let scrubbed_output = redactor.redact_text(&tail);
                (
                    true,
                    json!({
                        "tab_id": tab.id,
                        "title": tab.title,
                        "running": tab.running,
                        "output": scrubbed_output,
                    }),
                )
            }
            "signal" => {
                let tab_id = arguments
                    .get("tab_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("main");
                let sig = arguments
                    .get("signal")
                    .and_then(Value::as_str)
                    .unwrap_or("SIGINT");
                match self.signal_tab(agent_id, tab_id, sig) {
                    Ok(()) => (
                        true,
                        json!({
                            "tab_id": tab_id,
                            "signal": sig,
                        }),
                    ),
                    Err(err) => (
                        false,
                        json!({
                            "error": err.code(),
                            "detail": err.detail(),
                        }),
                    ),
                }
            }
            "close" => {
                let tab_id = arguments
                    .get("tab_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("");
                if tab_id.is_empty() {
                    return (
                        false,
                        json!({
                            "error": "terminal_missing_tab_id",
                            "detail": "`tab_id` is required when `action` is `close`."
                        }),
                    );
                }
                if self.close_tab(agent_id, tab_id) {
                    (true, json!({ "closed": tab_id }))
                } else {
                    (
                        false,
                        json!({
                            "error": "terminal_tab_not_found",
                            "detail": format!("PTY tab `{tab_id}` does not exist.")
                        }),
                    )
                }
            }
            other => (
                false,
                json!({
                    "error": "terminal_invalid_action",
                    "detail": format!("Unsupported terminal action `{other}`.")
                }),
            ),
        }
    }
}

#[cfg(unix)]
#[allow(non_snake_case)]
fn SHELL_EXEC_PASSTHROUGH_PATH(config: &ShellExecConfig, home: &Path) -> String {
    if let Ok(raw) = std::env::var(crate::shell_exec::KREWOS_SHELL_EXEC_PATH_ENV) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    crate::shell_exec::agent_sandbox_path(home, config)
}

#[derive(Debug)]
pub enum OpenTabError {
    InvalidAgent,
    InvalidCwd(String),
    TabLimitReached,
    Spawn(String),
}

impl OpenTabError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidAgent => "invalid_agent_id",
            Self::InvalidCwd(_) => "invalid_terminal_cwd",
            Self::TabLimitReached => "terminal_tab_limit_reached",
            Self::Spawn(_) => "terminal_spawn_failed",
        }
    }

    pub fn detail(&self) -> String {
        match self {
            Self::InvalidAgent => "Invalid agent identifier.".to_string(),
            Self::InvalidCwd(msg) => msg.clone(),
            Self::TabLimitReached => format!(
                "Maximum of {MAX_PTY_TABS_PER_AGENT} concurrent PTY tabs per agent reached. Close an unused tab first."
            ),
            Self::Spawn(msg) => msg.clone(),
        }
    }
}

#[derive(Debug)]
pub enum TabIoError {
    NotFound,
    Closed,
    Io(String),
}

impl TabIoError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotFound => "terminal_target_not_found",
            Self::Closed => "terminal_target_closed",
            Self::Io(_) => "terminal_io_failed",
        }
    }

    pub fn detail(&self) -> String {
        match self {
            Self::NotFound => "Requested terminal tab or command was not found.".to_string(),
            Self::Closed => "Terminal stream is already closed.".to_string(),
            Self::Io(msg) => msg.clone(),
        }
    }
}

fn sanitize_relative_cwd(raw: &str) -> Result<String, OpenTabError> {
    let trimmed = raw.trim().trim_start_matches('/');
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let mut parts = Vec::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_str().ok_or_else(|| {
                    OpenTabError::InvalidCwd("Directory path must be valid UTF-8.".into())
                })?;
                if s.contains('\0') {
                    return Err(OpenTabError::InvalidCwd(
                        "Directory path must not contain NUL bytes.".into(),
                    ));
                }
                parts.push(s);
            }
            Component::CurDir => {}
            _ => {
                return Err(OpenTabError::InvalidCwd(
                    "Directory path must stay inside the agent workspace.".into(),
                ));
            }
        }
    }
    Ok(parts.join("/"))
}

struct TerminalTabStreamHandle {
    buffer: Arc<Mutex<PtyTabBuffer>>,
    redactor: Arc<RwLock<VaultRedactor>>,
    stream_rx: tokio::sync::broadcast::Receiver<PtyStreamFrame>,
    cols: u16,
    rows: u16,
}

fn tab_snapshot_to_view(snap: &PtyTabSnapshot, caller_redactor: &VaultRedactor) -> TerminalTabView {
    let (raw_bytes, plain, seq, running) = {
        let mut buf = lock_ok(&snap.buffer);
        let bytes = buf.formatted_snapshot_bytes();
        let text = buf.plain_text();
        (bytes, text, buf.seq, buf.running)
    };
    let mut scrubbed_bytes = {
        let entry_red = rw_read_ok(&snap.redactor);
        entry_red.redact_bytes(&raw_bytes)
    };
    if !caller_redactor.is_empty() {
        scrubbed_bytes = caller_redactor.redact_bytes(&scrubbed_bytes);
    }
    let buffer_b64 = base64::engine::general_purpose::STANDARD.encode(&scrubbed_bytes);
    let mut screen_text = {
        let entry_red = rw_read_ok(&snap.redactor);
        entry_red.redact_text(&plain)
    };
    if !caller_redactor.is_empty() {
        screen_text = caller_redactor.redact_text(&screen_text);
    }
    TerminalTabView {
        id: snap.id.clone(),
        title: snap.title.clone(),
        cwd: snap.cwd.clone(),
        running,
        cols: snap.cols,
        rows: snap.rows,
        seq,
        buffer_b64,
        screen_text,
    }
}

fn snapshot_ws_payload(
    buffer: &Arc<Mutex<PtyTabBuffer>>,
    entry_redactor: &Arc<RwLock<VaultRedactor>>,
    caller_redactor: &VaultRedactor,
) -> (u64, u16, u16, Vec<u8>) {
    let (raw_bytes, seq, cols, rows) = {
        let mut buf = lock_ok(buffer);
        let bytes = buf.formatted_snapshot_bytes();
        let (r, c) = buf.parser.screen().size();
        (bytes, buf.seq, c.get(), r.get())
    };
    let mut scrubbed = {
        let entry_red = rw_read_ok(entry_redactor);
        entry_red.redact_bytes(&raw_bytes)
    };
    if !caller_redactor.is_empty() {
        scrubbed = caller_redactor.redact_bytes(&scrubbed);
    }
    (seq, cols, rows, scrubbed)
}

#[cfg(test)]
fn tab_entry_to_view(entry: &PtyTabEntry, redactor: &VaultRedactor) -> TerminalTabView {
    tab_snapshot_to_view(&entry.snapshot(), redactor)
}

#[cfg(any(unix, test))]
const DEFAULT_PTY_PS1: &str = "\\w \\$ ";

#[cfg(any(unix, test))]
const DEFAULT_PTY_XDG_DATA_DIRS: &str =
    "/home/linuxbrew/.linuxbrew/share:/usr/local/share:/usr/share";

/// Build the bootstrap script that starts an interactive PTY bash shell using `--rcfile /dev/fd/3`
/// rather than deferring `$HOME/.bashrc` sourcing to `PROMPT_COMMAND`.
///
/// Running system + Homebrew `bash-completion` and `$HOME/.bashrc` during Bash's native rc
/// initialization phase ensures that programmable completion helpers (such as
/// `_get_comp_words_by_ref` and `_init_completion`, required by `kubectl`/`helm`/etc. completions)
/// and `PROMPT_COMMAND`-driven prompts (such as Starship, Oh My Posh, direnv, and bash-preexec)
/// are ready before the very first prompt is rendered, while `unset PROMPT_COMMAND` and
/// `PS1='\w \$ '` neutralize `/etc/bash.bashrc` defaults (such as `I have no name!`) beforehand.
#[cfg(any(unix, test))]
fn pty_bootstrap_script(nofile_max: u32, default_ps1: &str) -> String {
    format!(
        "umask 0007; ulimit -n {nofile_max} 2>/dev/null || true; \
         mkdir -p -- \"$HOME\" \"$1\" && \
         {{ mkdir -p -- \"$HOMEBREW_CACHE\" 2>/dev/null || unset HOMEBREW_CACHE; }} && \
         cd -- \"$1\" && \
         exec /bin/bash --noprofile --rcfile /dev/fd/3 -i 3<<'__KREWOS_RC__'\n\
         exec 3<&-\n\
         unset PROMPT_COMMAND\n\
         PS1='{default_ps1}'\n\
         if ! shopt -oq posix; then\n\
           __krewos_brew_compat=1\n\
           if [ -r /usr/share/bash-completion/bash_completion ]; then\n\
             . /usr/share/bash-completion/bash_completion\n\
           elif [ -r /etc/bash_completion ]; then\n\
             . /etc/bash_completion\n\
           elif [ -r /home/linuxbrew/.linuxbrew/etc/profile.d/bash_completion.sh ]; then\n\
             . /home/linuxbrew/.linuxbrew/etc/profile.d/bash_completion.sh\n\
             __krewos_brew_compat=0\n\
           fi\n\
           if [ \"$__krewos_brew_compat\" = 1 ] && [ -d /home/linuxbrew/.linuxbrew/etc/bash_completion.d ]; then\n\
             for __krewos_comp in /home/linuxbrew/.linuxbrew/etc/bash_completion.d/*; do\n\
               if [ -f \"$__krewos_comp\" ] && [ -r \"$__krewos_comp\" ]; then\n\
                 . \"$__krewos_comp\"\n\
               fi\n\
             done\n\
             unset __krewos_comp\n\
           fi\n\
           unset __krewos_brew_compat\n\
         fi\n\
         if [ -r \"$HOME/.bashrc\" ]; then . \"$HOME/.bashrc\"; fi\n\
         __KREWOS_RC__\n"
    )
}

fn is_idle_shell_prompt_line(line: &str) -> bool {
    let trimmed_spaces = line.trim_end_matches(' ');
    if trimmed_spaces.trim().is_empty() {
        return true;
    }
    line.ends_with(' ')
        && matches!(
            trimmed_spaces.chars().last(),
            Some('$' | '#' | '%' | '>' | '❯' | '›' | '→' | '➜' | 'λ')
        )
}

fn respawn_line_reset_sequence_from_buffer(buf: &PtyTabBuffer) -> &'static [u8] {
    if buf.total_bytes_written == 0 {
        return b"";
    }
    let line = buf.current_cursor_line();
    if is_idle_shell_prompt_line(&line) {
        b"\r\x1b[2K"
    } else {
        b"\r\n"
    }
}

#[cfg(target_os = "linux")]
fn open_cloexec_pty(
    rows: u16,
    cols: u16,
) -> Result<(std::os::fd::OwnedFd, std::os::fd::OwnedFd), OpenTabError> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    // SAFETY: `posix_openpt` with `O_CLOEXEC` atomically allocates a PTY master fd that cannot
    // leak into concurrently spawned child processes (`shell_exec`, other PTYs, MCP servers).
    let master_raw = unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC) };
    if master_raw < 0 {
        let err = std::io::Error::last_os_error();
        return Err(OpenTabError::Spawn(format!("posix_openpt failed: {err}")));
    }
    // SAFETY: `master_raw` is a newly opened valid file descriptor owned exclusively here.
    let master = unsafe { OwnedFd::from_raw_fd(master_raw) };

    // SAFETY: `master` is an open PTY master fd.
    if unsafe { libc::grantpt(master.as_raw_fd()) } != 0 {
        let err = std::io::Error::last_os_error();
        return Err(OpenTabError::Spawn(format!("grantpt failed: {err}")));
    }
    // SAFETY: `master` is an open PTY master fd.
    if unsafe { libc::unlockpt(master.as_raw_fd()) } != 0 {
        let err = std::io::Error::last_os_error();
        return Err(OpenTabError::Spawn(format!("unlockpt failed: {err}")));
    }

    // Open the slave side atomically with `O_CLOEXEC` via `TIOCGPTPEER` when supported,
    // falling back to `ptsname_r` + `open(..., O_CLOEXEC)` on kernels/seccomp profiles without it.
    let slave_raw = {
        // SAFETY: `TIOCGPTPEER` takes the open flags as an integer argument on Linux.
        let peer_fd = unsafe {
            libc::ioctl(
                master.as_raw_fd(),
                libc::TIOCGPTPEER as _,
                libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC,
            )
        };
        if peer_fd >= 0 {
            peer_fd
        } else {
            let mut name_buf = [0 as libc::c_char; 128];
            // SAFETY: `name_buf` is a valid writable buffer of length `name_buf.len()`.
            let rc = unsafe {
                libc::ptsname_r(master.as_raw_fd(), name_buf.as_mut_ptr(), name_buf.len())
            };
            if rc != 0 {
                let err = if rc > 0 {
                    std::io::Error::from_raw_os_error(rc)
                } else {
                    std::io::Error::last_os_error()
                };
                return Err(OpenTabError::Spawn(format!("ptsname_r failed: {err}")));
            }
            // SAFETY: `name_buf` is NUL-terminated by `ptsname_r`.
            let fd = unsafe {
                libc::open(
                    name_buf.as_ptr(),
                    libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC,
                )
            };
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                return Err(OpenTabError::Spawn(format!("open pty slave failed: {err}")));
            }
            fd
        }
    };
    // SAFETY: `slave_raw` is a newly opened valid file descriptor owned exclusively here.
    let slave = unsafe { OwnedFd::from_raw_fd(slave_raw) };

    let ws = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: `ws` is a valid initialized `libc::winsize` for the newly opened PTY slave fd.
    let _ = unsafe { libc::ioctl(slave.as_raw_fd(), libc::TIOCSWINSZ, &ws) };

    Ok((master, slave))
}

#[cfg(all(unix, not(target_os = "linux")))]
fn open_cloexec_pty(
    rows: u16,
    cols: u16,
) -> Result<(std::os::fd::OwnedFd, std::os::fd::OwnedFd), OpenTabError> {
    use std::os::fd::AsRawFd;

    let winsize = nix::pty::Winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let pty = nix::pty::openpty(Some(&winsize), None)
        .map_err(|err| OpenTabError::Spawn(format!("openpty failed: {err}")))?;
    for fd in [pty.master.as_raw_fd(), pty.slave.as_raw_fd()] {
        // SAFETY: `fd` is a valid open PTY descriptor owned by `pty`.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        if flags >= 0 {
            // SAFETY: setting `FD_CLOEXEC` on an owned descriptor.
            let _ = unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) };
        }
    }
    Ok((pty.master, pty.slave))
}

#[cfg(unix)]
fn pty_is_noncanonical(raw_fd: libc::c_int) -> bool {
    let mut tio = std::mem::MaybeUninit::<libc::termios>::uninit();
    // SAFETY: `raw_fd` is an open PTY fd and `tio` is a valid writable `termios` pointer.
    if unsafe { libc::tcgetattr(raw_fd, tio.as_mut_ptr()) } == 0 {
        // SAFETY: `tcgetattr` initialized `tio` on returning 0.
        let tio = unsafe { tio.assume_init() };
        return (tio.c_lflag & libc::ICANON) == 0;
    }
    false
}

/// Wait briefly for a newly spawned interactive bash PTY to switch out of canonical mode
/// (`ICANON`) into GNU Readline before writing `Ctrl+D` (`0x04`).
///
/// On Linux, writing `0x04` (`VEOF`) while `ICANON` is still enabled queues a kernel NUL EOF
/// marker in `n_tty` that is later read as a literal NUL (`set-mark`) instead of EOF once
/// readline disables `ICANON`.
#[cfg(unix)]
fn wait_for_pty_shell_ready(
    master_write_fd: &PtyMasterWriteFd,
    buffer: &Arc<Mutex<PtyTabBuffer>>,
    shell_ready: &Arc<AtomicBool>,
) {
    use std::os::fd::AsRawFd;

    let deadline = Instant::now() + std::time::Duration::from_secs(2);
    while !shell_ready.load(Ordering::Acquire) {
        if !lock_ok(buffer).running {
            break;
        }
        let noncanon = {
            let fd_guard = lock_ok(master_write_fd);
            match *fd_guard {
                Some(ref fd) => pty_is_noncanonical(fd.as_raw_fd()),
                None => break,
            }
        };
        if noncanon {
            shell_ready.store(true, Ordering::Release);
            break;
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[cfg(any(unix, test))]
const INITIAL_PROMPT_WAIT_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(800);
#[cfg(any(unix, test))]
const EMPTY_PS1_GRACE_AFTER_READY: std::time::Duration = std::time::Duration::from_millis(80);

#[cfg(any(unix, test))]
fn tail_has_visible_text(buf: &PtyTabBuffer, since_byte_offset: u64) -> bool {
    let delta = buf.total_bytes_written.saturating_sub(since_byte_offset) as usize;
    if delta == 0 {
        return false;
    }
    let take = delta.min(buf.recent_tail.len());
    let start = buf.recent_tail.len().saturating_sub(take);
    let tail: Vec<u8> = buf.recent_tail.iter().skip(start).copied().collect();
    !strip_ansi_for_screen_text(&tail).trim().is_empty()
}

#[cfg(any(unix, test))]
fn wait_for_tab_output_after(
    buffer: &Arc<Mutex<PtyTabBuffer>>,
    prev_seq: u64,
    shell_ready: &Arc<AtomicBool>,
    prompt_ready: &Arc<AtomicBool>,
) {
    wait_for_tab_output_after_with_timeouts(
        buffer,
        prev_seq,
        shell_ready,
        prompt_ready,
        INITIAL_PROMPT_WAIT_TIMEOUT,
        EMPTY_PS1_GRACE_AFTER_READY,
    );
}

#[cfg(any(unix, test))]
fn wait_for_tab_output_after_with_timeouts(
    buffer: &Arc<Mutex<PtyTabBuffer>>,
    prev_seq: u64,
    shell_ready: &Arc<AtomicBool>,
    prompt_ready: &Arc<AtomicBool>,
    max_wait: std::time::Duration,
    empty_prompt_grace: std::time::Duration,
) {
    let started = Instant::now();
    let deadline = started + max_wait;
    let mut ready_since: Option<Instant> = None;
    loop {
        if prompt_ready.load(Ordering::Acquire) {
            break;
        }
        let (running, advanced) = {
            let buf = lock_ok(buffer);
            (buf.running, buf.seq > prev_seq)
        };
        if !running {
            break;
        }
        let now = Instant::now();
        if shell_ready.load(Ordering::Acquire) && advanced {
            let since = *ready_since.get_or_insert(now);
            if now.saturating_duration_since(since) >= empty_prompt_grace {
                break;
            }
        }
        if now >= deadline {
            break;
        }
        let step = if now.saturating_duration_since(started) < std::time::Duration::from_millis(100)
        {
            std::time::Duration::from_millis(2)
        } else {
            std::time::Duration::from_millis(5)
        };
        std::thread::sleep(step.min(deadline.saturating_duration_since(now)));
    }
}

fn parse_first_csi_param(params: &[char], default: usize) -> usize {
    if params.first() == Some(&'?') {
        return default;
    }
    let mut val: usize = 0;
    let mut has_digit = false;
    for &c in params {
        if let Some(d) = c.to_digit(10) {
            has_digit = true;
            val = val.saturating_mul(10).saturating_add(d as usize);
        } else {
            break;
        }
    }
    if has_digit { val } else { default }
}

fn apply_csi_to_screen_lines(
    lines: &mut Vec<Vec<char>>,
    col: &mut usize,
    params: &[char],
    cmd: char,
) {
    if params.first() == Some(&'?') {
        return;
    }
    match cmd {
        'K' => {
            let mode = parse_first_csi_param(params, 0);
            if let Some(last) = lines.last_mut() {
                match mode {
                    0 => {
                        if *col < last.len() {
                            last.truncate(*col);
                        }
                    }
                    1 => {
                        if !last.is_empty() {
                            let end = (*col).min(last.len() - 1);
                            for slot in last.iter_mut().take(end + 1) {
                                *slot = ' ';
                            }
                        }
                    }
                    2 => {
                        last.clear();
                    }
                    _ => {}
                }
            }
        }
        'J' => {
            let mode = parse_first_csi_param(params, 0);
            match mode {
                0 => {
                    if let Some(last) = lines.last_mut()
                        && *col < last.len()
                    {
                        last.truncate(*col);
                    }
                }
                2 | 3 => {
                    lines.clear();
                    lines.push(Vec::new());
                    *col = 0;
                }
                _ => {}
            }
        }
        'G' => {
            let one_based = parse_first_csi_param(params, 1).max(1);
            *col = one_based - 1;
        }
        _ => {}
    }
}

/// Convert raw PTY bytes (including ANSI CSI/OSC sequences, `\r`, and backspaces) into readable plain text.
pub fn strip_ansi_for_screen_text(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut lines: Vec<Vec<char>> = vec![Vec::new()];
    let mut col: usize = 0;
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '\x1b' {
            if i + 1 < chars.len() {
                match chars[i + 1] {
                    '[' => {
                        i += 2;
                        let param_start = i;
                        let mut final_char = None;
                        while i < chars.len() {
                            let c = chars[i];
                            i += 1;
                            if ('\x40'..='\x7e').contains(&c) {
                                final_char = Some((param_start, i - 1, c));
                                break;
                            }
                        }
                        if let Some((start, end, cmd)) = final_char {
                            apply_csi_to_screen_lines(
                                &mut lines,
                                &mut col,
                                &chars[start..end],
                                cmd,
                            );
                        }
                        continue;
                    }
                    ']' => {
                        i += 2;
                        while i < chars.len() {
                            if chars[i] == '\x07' {
                                i += 1;
                                break;
                            }
                            if chars[i] == '\x1b' && i + 1 < chars.len() && chars[i + 1] == '\\' {
                                i += 2;
                                break;
                            }
                            i += 1;
                        }
                        continue;
                    }
                    '(' | ')' => {
                        i += 3;
                        continue;
                    }
                    _ => {
                        i += 2;
                        continue;
                    }
                }
            }
            i += 1;
            continue;
        }
        match ch {
            '\n' => {
                lines.push(Vec::new());
                col = 0;
            }
            '\r' => {
                col = 0;
            }
            '\x08' => {
                col = col.saturating_sub(1);
            }
            '\x07' => {}
            c if c >= ' ' || c == '\t' => {
                if let Some(last) = lines.last_mut() {
                    let char_count = last.len();
                    if col >= char_count {
                        last.resize(col, ' ');
                        last.push(c);
                    } else {
                        last[col] = c;
                    }
                    col += 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    let mut out = String::with_capacity(bytes.len());
    for (idx, line) in lines.into_iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        out.extend(line);
    }
    out
}

/// Collapse Windows CRLF (`\r\n`) sequences into LF (`\n`) before writing to the POSIX PTY master.
///
/// Because POSIX PTY `termios` has `ICRNL` enabled (`\r` → `\n`), writing raw `\r\n` to the PTY
/// master translates into `\n\n` (an extra blank line between every pasted line). Standalone `\r`
/// (Enter key) and standalone `\n` remain untouched.
fn normalize_pty_input_crlf(bytes: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    if !bytes.windows(2).any(|w| w == b"\r\n") {
        return std::borrow::Cow::Borrowed(bytes);
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
            out.push(b'\n');
            i += 2;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    std::borrow::Cow::Owned(out)
}

#[cfg(unix)]
fn resize_unix_pty(
    master_write_fd: &PtyMasterWriteFd,
    child_pid: Option<u32>,
    cols: u16,
    rows: u16,
) {
    use nix::sys::signal::{Signal, killpg};
    use nix::unistd::Pid;
    use std::os::fd::AsRawFd;

    let ws = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let guard = lock_ok(master_write_fd);
    let mut notified = false;
    if let Some(ref fd) = *guard {
        // SAFETY: `TIOCSWINSZ` updates the kernel terminal window size for the open PTY master fd
        // and automatically delivers `SIGWINCH` to the foreground process group when size changes.
        unsafe {
            notified = libc::ioctl(fd.as_raw_fd(), libc::TIOCSWINSZ, &ws) == 0;
        }
    }
    if !notified && let Some(raw_pid) = child_pid.and_then(|p| i32::try_from(p).ok()) {
        let _ = killpg(Pid::from_raw(raw_pid), Signal::SIGWINCH);
    }
}

#[cfg(unix)]
unsafe fn lower_nofile_rlimit(desired: u64) {
    let mut cur = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `cur` is a valid stack `libc::rlimit`.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut cur) } == 0 {
        let cap = (desired as libc::rlim_t).min(cur.rlim_max);
        let next = libc::rlimit {
            rlim_cur: cap,
            rlim_max: cap,
        };
        // SAFETY: `next` is bounded by `cur.rlim_max`.
        let _ = unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &next) };
    }
}

#[cfg(unix)]
unsafe fn lower_nproc_rlimit(desired: u64) {
    let mut cur = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `cur` is a valid stack `libc::rlimit`.
    if unsafe { libc::getrlimit(libc::RLIMIT_NPROC, &mut cur) } == 0 {
        let cap = (desired as libc::rlim_t).min(cur.rlim_max);
        let next = libc::rlimit {
            rlim_cur: cap,
            rlim_max: cap,
        };
        // SAFETY: `next` is bounded by `cur.rlim_max`.
        let _ = unsafe { libc::setrlimit(libc::RLIMIT_NPROC, &next) };
    }
}

#[cfg(unix)]
fn kill_pty_tab_process(child_pid: Option<u32>) {
    use nix::sys::signal::{Signal, killpg};
    use nix::unistd::Pid;

    if let Some(raw_pid) = child_pid.and_then(|p| i32::try_from(p).ok()) {
        let _ = killpg(Pid::from_raw(raw_pid), Signal::SIGHUP);
        let _ = killpg(Pid::from_raw(raw_pid), Signal::SIGKILL);
    }
}

async fn resolve_agent_secrets_and_redactor(
    state: &RuntimeApiState,
    agent_id: &str,
) -> Result<(Vec<ResolvedVaultSecret>, VaultRedactor), StoreError> {
    if !state.has_sqlite_store() {
        return Ok((Vec::new(), VaultRedactor::default()));
    }
    let agent_owned = agent_id.to_string();
    let secrets = state
        .call_store(move |store| {
            store.resolve_vault_secrets_for_agent(&agent_owned, &VaultKey::from_env())
        })
        .await?;
    let redactor = VaultRedactor::new(&secrets);
    Ok((secrets, redactor))
}

async fn verify_agent_exists(state: &RuntimeApiState, agent_id: &str) -> Result<(), Box<Response>> {
    let id_owned = agent_id.to_string();
    match state
        .call_store(move |store| store.get_agent(&id_owned))
        .await
    {
        Ok(_) => Ok(()),
        Err(StoreError::NotFound { .. }) => Err(Box::new(api_error(
            StatusCode::NOT_FOUND,
            "agent_not_found",
            format!("Agent `{agent_id}` does not exist."),
        ))),
        Err(err) => Err(Box::new(store_error_response(err))),
    }
}

fn input_too_large_error() -> Box<Response> {
    Box::new(api_error(
        StatusCode::PAYLOAD_TOO_LARGE,
        "terminal_input_too_large",
        format!("Terminal input exceeds the {MAX_TERMINAL_INPUT_BYTES} byte limit."),
    ))
}

fn decode_input_payload(body: &TerminalInputBody) -> Result<Vec<u8>, Box<Response>> {
    if let Some(ref b64) = body.data_b64 {
        let trimmed = b64.trim();
        if trimmed.len() > MAX_TERMINAL_INPUT_BYTES * 2 {
            return Err(input_too_large_error());
        }
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(trimmed)
            .map_err(|_| {
                Box::new(api_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_base64",
                    "`data_b64` must be valid standard Base64.",
                ))
            })?;
        if decoded.len() > MAX_TERMINAL_INPUT_BYTES {
            return Err(input_too_large_error());
        }
        return Ok(decoded);
    }
    if let Some(ref raw) = body.data {
        if raw.len() > MAX_TERMINAL_INPUT_BYTES {
            return Err(input_too_large_error());
        }
        return Ok(raw.as_bytes().to_vec());
    }
    Err(Box::new(api_error(
        StatusCode::BAD_REQUEST,
        "missing_terminal_input",
        "Provide `data_b64` or `data`.",
    )))
}

/// `GET /api/agents/:agent_id/terminal`
pub async fn get_api_terminal(
    State(state): State<RuntimeApiState>,
    ApiPath(agent_id): ApiPath<String>,
) -> Response {
    if let Err(resp) = verify_agent_exists(&state, &agent_id).await {
        return *resp;
    }
    let (secrets, redactor) = match resolve_agent_secrets_and_redactor(&state, &agent_id).await {
        Ok(pair) => pair,
        Err(err) => return store_error_response(err),
    };
    let enabled = if let Some(cfg) = state.shell_exec_config_for_agent(&agent_id).await {
        let mgr = Arc::clone(state.terminal_manager());
        let agent_for_tab = agent_id.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let _ = mgr.ensure_main_tab(&cfg, &agent_for_tab, &secrets);
        })
        .await;
        true
    } else {
        false
    };
    let snap = state
        .terminal_manager()
        .snapshot_for_agent(&agent_id, enabled, &redactor);
    (StatusCode::OK, Json(snap)).into_response()
}

/// `POST /api/agents/:agent_id/terminal/tabs`
pub async fn post_api_terminal_tab(
    State(state): State<RuntimeApiState>,
    ApiPath(agent_id): ApiPath<String>,
    body_bytes: Bytes,
) -> Response {
    let body: CreateTerminalTabBody = if body_bytes.is_empty() {
        CreateTerminalTabBody::default()
    } else {
        match parse_json_body(&body_bytes) {
            Ok(parsed) => parsed,
            Err(resp) => return *resp,
        }
    };
    if let Err(resp) = verify_agent_exists(&state, &agent_id).await {
        return *resp;
    }
    let Some(cfg) = state.shell_exec_config_for_agent(&agent_id).await else {
        return api_error(
            StatusCode::CONFLICT,
            "terminal_disabled",
            "Interactive terminal requires KREWOS_SHELL_EXEC=1.",
        );
    };
    let (secrets, redactor) = match resolve_agent_secrets_and_redactor(&state, &agent_id).await {
        Ok(pair) => pair,
        Err(err) => return store_error_response(err),
    };
    let cols = body.cols.unwrap_or(DEFAULT_PTY_COLS);
    let rows = body.rows.unwrap_or(DEFAULT_PTY_ROWS);
    let mgr = Arc::clone(state.terminal_manager());
    let agent_for_open = agent_id.clone();
    let title = body.title;
    let cwd = body.cwd;
    let open_res = tokio::task::spawn_blocking(move || {
        let _ = mgr.ensure_main_tab(&cfg, &agent_for_open, &secrets);
        mgr.open_tab(
            &cfg,
            &agent_for_open,
            None,
            title,
            cwd.as_deref(),
            cols,
            rows,
            &secrets,
        )
    })
    .await;

    let open_res = match open_res {
        Ok(r) => r,
        Err(err) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "terminal_spawn_failed",
                err.to_string(),
            );
        }
    };

    match open_res {
        Ok(tab) => {
            let initial_seq = tab.seq;
            for _ in 0..15 {
                if state
                    .terminal_manager()
                    .tab_seq(&agent_id, &tab.id)
                    .unwrap_or(0)
                    > initial_seq
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            }
            let fresh_tab = state
                .terminal_manager()
                .tab_view(&agent_id, &tab.id, &redactor)
                .unwrap_or(tab);
            (StatusCode::OK, Json(fresh_tab)).into_response()
        }
        Err(OpenTabError::TabLimitReached) => api_error(
            StatusCode::CONFLICT,
            OpenTabError::TabLimitReached.code(),
            OpenTabError::TabLimitReached.detail(),
        ),
        Err(err) => api_error(StatusCode::BAD_REQUEST, err.code(), err.detail()),
    }
}

/// `PATCH /api/agents/:agent_id/terminal/tabs/:tab_id`
pub async fn patch_api_terminal_tab(
    State(state): State<RuntimeApiState>,
    ApiPath((agent_id, tab_id)): ApiPath<(String, String)>,
    body_bytes: Bytes,
) -> Response {
    let body: PatchTerminalTabBody = match parse_json_body(&body_bytes) {
        Ok(parsed) => parsed,
        Err(resp) => return *resp,
    };
    if let Err(resp) = verify_agent_exists(&state, &agent_id).await {
        return *resp;
    }
    let (_secrets, redactor) = match resolve_agent_secrets_and_redactor(&state, &agent_id).await {
        Ok(pair) => pair,
        Err(err) => return store_error_response(err),
    };
    match state.terminal_manager().patch_tab(
        &agent_id,
        &tab_id,
        body.title.as_deref(),
        body.cols,
        body.rows,
        &redactor,
    ) {
        Some(tab) => (StatusCode::OK, Json(tab)).into_response(),
        None => api_error(
            StatusCode::NOT_FOUND,
            "terminal_tab_not_found",
            format!("PTY tab `{tab_id}` does not exist."),
        ),
    }
}

/// `DELETE /api/agents/:agent_id/terminal/tabs/:tab_id`
pub async fn delete_api_terminal_tab(
    State(state): State<RuntimeApiState>,
    ApiPath((agent_id, tab_id)): ApiPath<(String, String)>,
) -> Response {
    if let Err(resp) = verify_agent_exists(&state, &agent_id).await {
        return *resp;
    }
    if state.terminal_manager().close_tab(&agent_id, &tab_id) {
        StatusCode::NO_CONTENT.into_response()
    } else {
        api_error(
            StatusCode::NOT_FOUND,
            "terminal_tab_not_found",
            format!("PTY tab `{tab_id}` does not exist."),
        )
    }
}

/// `POST /api/agents/:agent_id/terminal/tabs/:tab_id/input`
pub async fn post_api_terminal_tab_input(
    State(state): State<RuntimeApiState>,
    ApiPath((agent_id, tab_id)): ApiPath<(String, String)>,
    body_bytes: Bytes,
) -> Response {
    let body: TerminalInputBody = match parse_json_body(&body_bytes) {
        Ok(parsed) => parsed,
        Err(resp) => return *resp,
    };
    if let Err(resp) = verify_agent_exists(&state, &agent_id).await {
        return *resp;
    }
    let bytes = match decode_input_payload(&body) {
        Ok(b) => b,
        Err(resp) => return *resp,
    };
    let (secrets, redactor) = match resolve_agent_secrets_and_redactor(&state, &agent_id).await {
        Ok(pair) => pair,
        Err(err) => return store_error_response(err),
    };
    let cfg_opt = state.shell_exec_config_for_agent(&agent_id).await;
    let mgr_for_write = Arc::clone(state.terminal_manager());
    let agent_for_write = agent_id.clone();
    let tab_for_write = tab_id.clone();
    let bytes_for_write = bytes.clone();
    let write_res = tokio::task::spawn_blocking(move || {
        if let Some(cfg) = cfg_opt {
            let _ = mgr_for_write.ensure_main_tab(&cfg, &agent_for_write, &secrets);
        }
        let before_seq = mgr_for_write
            .tab_seq(&agent_for_write, &tab_for_write)
            .unwrap_or(0);
        let res = mgr_for_write.write_tab_input(&agent_for_write, &tab_for_write, &bytes_for_write);
        (before_seq, res)
    })
    .await;

    let (before_seq, write_res) = match write_res {
        Ok(pair) => pair,
        Err(err) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "terminal_io_failed",
                err.to_string(),
            );
        }
    };

    match write_res {
        Ok(()) => {
            for _ in 0..12 {
                match state.terminal_manager().tab_seq(&agent_id, &tab_id) {
                    Some(seq) if seq > before_seq => break,
                    None => break,
                    _ => {}
                }
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            }
            if bytes.contains(&0x04) {
                for _ in 0..15 {
                    if state
                        .terminal_manager()
                        .tab_seq(&agent_id, &tab_id)
                        .is_none()
                    {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
                }
            }
            let tab = state
                .terminal_manager()
                .tab_view(&agent_id, &tab_id, &redactor);
            let exited = tab.is_none();
            (
                StatusCode::OK,
                Json(json!({ "ok": true, "tab": tab, "exited": exited })),
            )
                .into_response()
        }
        Err(TabIoError::NotFound) => api_error(
            StatusCode::NOT_FOUND,
            TabIoError::NotFound.code(),
            TabIoError::NotFound.detail(),
        ),
        Err(err) => api_error(StatusCode::CONFLICT, err.code(), err.detail()),
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum TerminalWsClientMsg {
    Resize { cols: u16, rows: u16 },
    Input { data: String },
}

/// `GET /api/agents/:agent_id/terminal/tabs/:tab_id/ws`
pub async fn get_api_terminal_tab_ws(
    State(state): State<RuntimeApiState>,
    ApiPath((agent_id, tab_id)): ApiPath<(String, String)>,
    session: Option<axum::Extension<crate::auth::VerifiedSessionHandle>>,
    ws: WebSocketUpgrade,
) -> Response {
    if let Err(resp) = verify_agent_exists(&state, &agent_id).await {
        return *resp;
    }
    let (secrets, redactor) = match resolve_agent_secrets_and_redactor(&state, &agent_id).await {
        Ok(pair) => pair,
        Err(err) => return store_error_response(err),
    };
    if tab_id == "main"
        && let Some(cfg) = state.shell_exec_config_for_agent(&agent_id).await
    {
        let mgr = Arc::clone(state.terminal_manager());
        let agent_for_tab = agent_id.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let _ = mgr.ensure_main_tab(&cfg, &agent_for_tab, &secrets);
        })
        .await;
    }
    let Some(handle) = state
        .terminal_manager()
        .subscribe_tab_stream(&agent_id, &tab_id)
    else {
        return api_error(
            StatusCode::NOT_FOUND,
            "terminal_tab_not_found",
            format!("PTY tab `{tab_id}` does not exist."),
        );
    };
    let session = session.map(|axum::Extension(handle)| handle);
    ws.max_message_size(MAX_TERMINAL_INPUT_BYTES + 4096)
        .max_frame_size(MAX_TERMINAL_INPUT_BYTES + 4096)
        .on_upgrade(move |socket| {
            handle_terminal_ws(socket, state, agent_id, tab_id, handle, redactor, session)
        })
}

async fn handle_terminal_ws(
    mut socket: WebSocket,
    state: RuntimeApiState,
    agent_id: String,
    tab_id: String,
    mut handle: TerminalTabStreamHandle,
    caller_redactor: VaultRedactor,
    session: Option<crate::auth::VerifiedSessionHandle>,
) {
    let (snapshot_seq, snap_cols, snap_rows, snapshot_bytes) =
        snapshot_ws_payload(&handle.buffer, &handle.redactor, &caller_redactor);
    let cols = if snap_cols > 0 {
        snap_cols
    } else {
        handle.cols
    };
    let rows = if snap_rows > 0 {
        snap_rows
    } else {
        handle.rows
    };
    let meta = json!({
        "type": "meta",
        "cols": cols,
        "rows": rows,
        "seq": snapshot_seq,
    })
    .to_string();
    if socket.send(Message::Text(meta)).await.is_err() {
        return;
    }
    let mut initial_frame = Vec::with_capacity(1 + snapshot_bytes.len());
    initial_frame.push(PTY_WS_FRAME_TAG_SNAPSHOT);
    initial_frame.extend_from_slice(&snapshot_bytes);
    if socket.send(Message::Binary(initial_frame)).await.is_err() {
        return;
    }

    let mut last_sent_seq = snapshot_seq;
    let mut keepalive = tokio::time::interval(std::time::Duration::from_secs(30));
    keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Consume the immediate first tick so keepalive fires 30s after attach.
    keepalive.tick().await;

    loop {
        tokio::select! {
            recv_res = handle.stream_rx.recv() => {
                match recv_res {
                    Ok(PtyStreamFrame::Output { seq, bytes }) => {
                        if seq <= last_sent_seq || bytes.is_empty() {
                            continue;
                        }
                        last_sent_seq = seq;
                        let mut frame = Vec::with_capacity(1 + bytes.len());
                        frame.push(PTY_WS_FRAME_TAG_OUTPUT);
                        frame.extend_from_slice(&bytes);
                        if socket.send(Message::Binary(frame)).await.is_err() {
                            break;
                        }
                    }
                    Ok(PtyStreamFrame::Exited)
                    | Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        let exited = json!({ "type": "exited" }).to_string();
                        let _ = socket.send(Message::Text(exited)).await;
                        let _ = socket.close().await;
                        break;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        let (next_seq, _, _, snap_bytes) =
                            snapshot_ws_payload(&handle.buffer, &handle.redactor, &caller_redactor);
                        last_sent_seq = next_seq;
                        let mut frame = Vec::with_capacity(1 + snap_bytes.len());
                        frame.push(PTY_WS_FRAME_TAG_SNAPSHOT);
                        frame.extend_from_slice(&snap_bytes);
                        if socket.send(Message::Binary(frame)).await.is_err() {
                            break;
                        }
                    }
                }
            }
            msg_opt = socket.recv() => {
                match msg_opt {
                    Some(Ok(Message::Binary(data))) => {
                        if data.first().copied() == Some(PTY_WS_FRAME_TAG_OUTPUT) {
                            let payload_len = data.len().saturating_sub(1);
                            if payload_len > 0 && payload_len <= MAX_TERMINAL_INPUT_BYTES {
                                let mgr = Arc::clone(state.terminal_manager());
                                let agent = agent_id.clone();
                                let tab = tab_id.clone();
                                let input = data[1..].to_vec();
                                let _ = tokio::task::spawn_blocking(move || {
                                    let _ = mgr.write_tab_input(&agent, &tab, &input);
                                })
                                .await;
                            }
                        }
                    }
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(parsed) = serde_json::from_str::<TerminalWsClientMsg>(&text) {
                            match parsed {
                                TerminalWsClientMsg::Resize { cols, rows } => {
                                    let _ = state.terminal_manager().resize_tab(
                                        &agent_id,
                                        &tab_id,
                                        cols,
                                        rows,
                                    );
                                }
                                TerminalWsClientMsg::Input { data } => {
                                    if !data.is_empty() && data.len() <= MAX_TERMINAL_INPUT_BYTES {
                                        let mgr = Arc::clone(state.terminal_manager());
                                        let agent = agent_id.clone();
                                        let tab = tab_id.clone();
                                        let input = data.into_bytes();
                                        let _ = tokio::task::spawn_blocking(move || {
                                            let _ = mgr.write_tab_input(&agent, &tab, &input);
                                        })
                                        .await;
                                    }
                                }
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => {
                        break;
                    }
                }
            }
            _ = keepalive.tick() => {
                if let Some(ref handle) = session
                    && !handle.is_valid().await
                {
                    let _ = socket.close().await;
                    break;
                }
                if socket.send(Message::Ping(Vec::new())).await.is_err() {
                    break;
                }
            }
        }
    }
}

/// `POST /api/agents/:agent_id/terminal/exec/:exec_id/kill`
pub async fn post_api_terminal_exec_kill(
    State(state): State<RuntimeApiState>,
    ApiPath((agent_id, exec_id)): ApiPath<(String, String)>,
) -> Response {
    if let Err(resp) = verify_agent_exists(&state, &agent_id).await {
        return *resp;
    }
    match state.terminal_manager().kill_exec_run(&agent_id, &exec_id) {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": true }))).into_response(),
        Err(TabIoError::NotFound) => api_error(
            StatusCode::NOT_FOUND,
            TabIoError::NotFound.code(),
            TabIoError::NotFound.detail(),
        ),
        Err(err) => api_error(StatusCode::CONFLICT, err.code(), err.detail()),
    }
}

/// Build [`TerminalConsoleModel`] for `GET /ui/terminal`.
pub async fn load_terminal_console_model(
    state: &RuntimeApiState,
    bootstrap: &ShellBootstrap,
    requested_agent: &str,
    requested_tab: Option<&str>,
    requested_dir: Option<&str>,
    drawer_open: Option<bool>,
    notice: Option<String>,
) -> TerminalConsoleModel {
    let selected_agent_id =
        if !requested_agent.is_empty() && bootstrap.agent(requested_agent).is_some() {
            requested_agent.to_string()
        } else {
            TerminalConsoleModel::from_bootstrap(bootstrap).selected_agent_id
        };

    let default_drawer = drawer_open.unwrap_or(true);
    if selected_agent_id.is_empty() {
        return TerminalConsoleModel {
            selected_agent_id: String::new(),
            enabled: state.shell_exec_config().is_some(),
            active_tab_id: "main".to_string(),
            tabs: Vec::new(),
            exec_runs: Vec::new(),
            drawer_open: default_drawer,
            notice,
        };
    }

    let (secrets, redactor) = match resolve_agent_secrets_and_redactor(state, &selected_agent_id)
        .await
    {
        Ok(pair) => pair,
        Err(_) => {
            return TerminalConsoleModel {
                selected_agent_id,
                enabled: state.shell_exec_config().is_some(),
                active_tab_id: "main".to_string(),
                tabs: Vec::new(),
                exec_runs: Vec::new(),
                drawer_open: default_drawer,
                notice: Some("Terminal output unavailable while Vault store is busy.".to_string()),
            };
        }
    };
    let mut dir_tab_id: Option<String> = None;
    let enabled = if let Some(cfg) = state.shell_exec_config_for_agent(&selected_agent_id).await {
        let dir_opt = requested_dir
            .and_then(|d| sanitize_relative_cwd(d).ok())
            .filter(|d| !d.is_empty());
        let mgr = Arc::clone(state.terminal_manager());
        let agent_for_tabs = selected_agent_id.clone();
        let redactor_for_tabs = redactor.clone();
        if let Ok(found_dir_tab) = tokio::task::spawn_blocking(move || {
            let _ = mgr.ensure_main_tab(&cfg, &agent_for_tabs, &secrets);
            if let Some(dir) = dir_opt {
                let existing = mgr
                    .snapshot_for_agent(&agent_for_tabs, true, &redactor_for_tabs)
                    .tabs
                    .into_iter()
                    .find(|t| t.cwd == dir)
                    .map(|t| t.id);
                if existing.is_some() {
                    return existing;
                }
                if let Ok(opened) = mgr.open_tab(
                    &cfg,
                    &agent_for_tabs,
                    None,
                    None,
                    Some(&dir),
                    DEFAULT_PTY_COLS,
                    DEFAULT_PTY_ROWS,
                    &secrets,
                ) {
                    return Some(opened.id);
                }
            }
            None
        })
        .await
        {
            dir_tab_id = found_dir_tab;
        }
        true
    } else {
        false
    };
    let snap = state
        .terminal_manager()
        .snapshot_for_agent(&selected_agent_id, enabled, &redactor);
    let requested_tab_str = requested_tab.or(dir_tab_id.as_deref()).unwrap_or("");
    let active_tab_id =
        if !requested_tab_str.is_empty() && snap.tabs.iter().any(|t| t.id == requested_tab_str) {
            requested_tab_str.to_string()
        } else {
            snap.tabs
                .first()
                .map(|t| t.id.clone())
                .unwrap_or_else(|| "main".to_string())
        };

    TerminalConsoleModel {
        selected_agent_id,
        enabled,
        active_tab_id,
        tabs: snap.tabs,
        exec_runs: snap.exec_runs,
        drawer_open: default_drawer,
        notice,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::VaultScope;

    #[test]
    fn tab_entry_to_view_redacts_buffer_b64_and_screen_text() {
        let secret = "sk_live_pty_raw_secret_777";
        let redactor = VaultRedactor::new(&[ResolvedVaultSecret {
            scope: VaultScope::Agent("helios".into()),
            name: "STRIPE_KEY".into(),
            label: "Stripe".into(),
            target_path: None,
            value: secret.into(),
        }]);
        let payload = format!("\x1b[32mOUT:\x1b[0m {secret}\r\n");
        let mut tab_buf = PtyTabBuffer::new(7);
        tab_buf.push_bytes(payload.as_bytes());
        let buffer = Arc::new(Mutex::new(tab_buf));
        let (stream_tx, _) = tokio::sync::broadcast::channel(PTY_WS_STREAM_CAPACITY);
        let entry = PtyTabEntry {
            id: "main".into(),
            title: "main".into(),
            cwd: String::new(),
            cols: 100,
            rows: 30,
            buffer,
            redactor: Arc::new(RwLock::new(VaultRedactor::default())),
            stream_tx,
            generation: Arc::new(AtomicU64::new(1)),
            secrets_fingerprint: [0u8; 32],
            #[cfg(unix)]
            master_write_fd: Arc::new(Mutex::new(None)),
            #[cfg(unix)]
            shell_ready: Arc::new(AtomicBool::new(true)),
            #[cfg(unix)]
            prompt_ready: Arc::new(AtomicBool::new(true)),
            #[cfg(unix)]
            has_received_input: Arc::new(AtomicBool::new(false)),
            child_pid: None,
        };

        let view = tab_entry_to_view(&entry, &redactor);
        assert!(!view.screen_text.contains(secret));
        assert!(view.screen_text.contains("[REDACTED:STRIPE_KEY]"));

        let decoded = base64::engine::general_purpose::STANDARD
            .decode(&view.buffer_b64)
            .expect("valid b64");
        let decoded_str = String::from_utf8_lossy(&decoded);
        assert!(
            !decoded_str.contains(secret),
            "buffer_b64 must never expose raw Vault secret bytes: {decoded_str}"
        );
        assert!(decoded_str.contains("[REDACTED:STRIPE_KEY]"));
    }

    #[test]
    fn strip_ansi_for_screen_text_handles_64kib_carriage_return_overwrites_linearly() {
        let mut raw = Vec::with_capacity(65_536);
        let bar = "=".repeat(400);
        for _ in 0..160 {
            raw.extend_from_slice(bar.as_bytes());
            raw.push(b'\r');
        }
        raw.extend_from_slice(b"DONE");
        let start = Instant::now();
        let text = strip_ansi_for_screen_text(&raw);
        assert!(
            start.elapsed() < std::time::Duration::from_millis(250),
            "strip_ansi_for_screen_text took {:?}",
            start.elapsed()
        );
        assert!(text.starts_with("DONE===="));
        assert_eq!(text.len(), 400);
    }

    #[test]
    fn decode_input_payload_rejects_oversized_terminal_input() {
        let huge = "a".repeat(128 * 1024);
        let body = TerminalInputBody {
            data_b64: None,
            data: Some(huge),
        };
        let err_resp = decode_input_payload(&body).expect_err("oversized terminal input must fail");
        assert_eq!(err_resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[test]
    fn prepare_tab_buffer_for_respawn_erases_idle_prompt_instead_of_doubling_prompt() {
        let bus = RuntimeEventBus::new();
        let mgr = TerminalSessionManager::new(bus);

        // 1. Fresh idle PTY tab (`\x1b[?2004h~ $ `) respawned after Vault secret addition:
        let mut init_buf = PtyTabBuffer::new(2);
        init_buf.push_bytes(b"\x1b[?2004h~ $ ");
        let buffer = Arc::new(Mutex::new(init_buf));
        let seq_after = mgr.prepare_tab_buffer_for_respawn("casey", "main", &buffer);
        assert_eq!(seq_after, 3);
        {
            let mut buf = lock_ok(&buffer);
            buf.push_bytes(b"\x1b[?2004h~ $ ");
            buf.seq += 1;
        }
        assert_eq!(lock_ok(&buffer).plain_text(), "~ $ ");

        // 2. Tab with prior command history ending at an idle prompt (`~/tooling $ ` -> `~ $ `):
        let mut hist_init = PtyTabBuffer::new(5);
        hist_init.push_bytes(b"\x1b[?2004h~ $ cd tooling\r\n~/tooling $ ");
        let history_buf = Arc::new(Mutex::new(hist_init));
        mgr.prepare_tab_buffer_for_respawn("casey", "main", &history_buf);
        {
            let mut buf = lock_ok(&history_buf);
            buf.push_bytes(b"\x1b[?2004h~/tooling $ ");
        }
        assert_eq!(
            lock_ok(&history_buf).plain_text(),
            "~ $ cd tooling\n~/tooling $ "
        );

        // 3. Tab with partial non-prompt output without newline preserves output on its own line:
        let mut partial_init = PtyTabBuffer::new(8);
        partial_init.push_bytes(b"downloading 50%");
        let partial_buf = Arc::new(Mutex::new(partial_init));
        mgr.prepare_tab_buffer_for_respawn("casey", "main", &partial_buf);
        {
            let mut buf = lock_ok(&partial_buf);
            buf.push_bytes(b"\x1b[?2004h~ $ ");
        }
        assert_eq!(lock_ok(&partial_buf).plain_text(), "downloading 50%\n~ $ ");

        // 4. Idle custom prompts (Starship / Oh My Posh glyphs like `→`, `➜`, `›`, `λ`, `>`)
        //    erase the current line cleanly instead of duplicating the prompt:
        for prompt in [
            "\x1b[?2004h\x1b[36mk-zero-rpr\x1b[0m in ~ \x1b[32m→\x1b[0m ",
            "\x1b[?2004h~ ➜ ",
            "\x1b[?2004h~ › ",
            "\x1b[?2004h~ λ ",
            "\x1b[?2004h~ > ",
        ] {
            let mut custom_init = PtyTabBuffer::new(10);
            custom_init.push_bytes(prompt.as_bytes());
            let custom_buf = Arc::new(Mutex::new(custom_init));
            mgr.prepare_tab_buffer_for_respawn("ash", "main", &custom_buf);
            {
                let mut buf = lock_ok(&custom_buf);
                buf.push_bytes(prompt.as_bytes());
            }
            let expected = strip_ansi_for_screen_text(prompt.as_bytes());
            assert_eq!(
                lock_ok(&custom_buf).plain_text(),
                expected,
                "idle custom prompt {expected:?} must be overwritten cleanly on respawn"
            );
        }
    }

    #[test]
    fn strip_ansi_for_screen_text_handles_csi_erase_line_and_sigwinch_redraw() {
        // Bash SIGWINCH redraw when prompt shrinks (`~/very/long/path $ ` -> `~ $ `)
        let sigwinch = b"\x1b[?2004h~/very/long/path $ \r\x1b[K\r~ $ ";
        assert_eq!(strip_ansi_for_screen_text(sigwinch), "~ $ ");

        // CSI 2K erases full line, CSI 2J clears display
        let cleared = b"stale\r\nnoise\x1b[2Jfresh\r\nlong_line\r\x1b[2Kok";
        assert_eq!(strip_ansi_for_screen_text(cleared), "fresh\nok");
    }

    #[test]
    fn pty_bootstrap_script_sources_bashrc_via_rcfile_and_closes_fd() {
        let script = pty_bootstrap_script(1024, DEFAULT_PTY_PS1);
        assert!(
            script.contains("exec /bin/bash --noprofile --rcfile /dev/fd/3 -i 3<<'__KREWOS_RC__'")
        );
        let lines: Vec<&str> = script.lines().collect();
        assert_eq!(lines.get(1).copied(), Some("exec 3<&-"));
        assert_eq!(lines.get(2).copied(), Some("unset PROMPT_COMMAND"));
        assert_eq!(lines.get(3).copied(), Some("PS1='\\w \\$ '"));
        assert_eq!(
            lines.get(lines.len().saturating_sub(2)).copied(),
            Some("if [ -r \"$HOME/.bashrc\" ]; then . \"$HOME/.bashrc\"; fi")
        );
        assert_eq!(lines.last().copied(), Some("__KREWOS_RC__"));
        assert!(script.ends_with('\n'));
    }

    #[test]
    fn pty_bootstrap_script_loads_bash_completion_and_homebrew_completions_before_bashrc() {
        let script = pty_bootstrap_script(1024, DEFAULT_PTY_PS1);
        let posix_guard_pos = script
            .find("if ! shopt -oq posix; then")
            .expect("posix guard before sourcing bash-completion");
        let system_comp_pos = script
            .find("/usr/share/bash-completion/bash_completion")
            .expect("system bash-completion path");
        let etc_comp_pos = script
            .find("/etc/bash_completion")
            .expect("fallback /etc/bash_completion path");
        let brew_profile_pos = script
            .find("/home/linuxbrew/.linuxbrew/etc/profile.d/bash_completion.sh")
            .expect("homebrew bash_completion.sh fallback");
        let brew_compat_pos = script
            .find("/home/linuxbrew/.linuxbrew/etc/bash_completion.d/*")
            .expect("homebrew legacy bash_completion.d glob");
        let bashrc_pos = script
            .find("if [ -r \"$HOME/.bashrc\" ]; then . \"$HOME/.bashrc\"; fi")
            .expect("user .bashrc sourcing");

        assert!(posix_guard_pos < system_comp_pos);
        assert!(system_comp_pos < etc_comp_pos);
        assert!(etc_comp_pos < brew_profile_pos);
        assert!(brew_profile_pos < brew_compat_pos);
        assert!(
            brew_compat_pos < bashrc_pos,
            "bash-completion and Homebrew completions must be sourced BEFORE $HOME/.bashrc"
        );
        assert!(
            script.contains("unset __krewos_comp") && script.contains("unset __krewos_brew_compat"),
            "bootstrap must clean up temporary completion variables"
        );
        assert_eq!(
            DEFAULT_PTY_XDG_DATA_DIRS,
            "/home/linuxbrew/.linuxbrew/share:/usr/local/share:/usr/share"
        );
    }

    #[test]
    fn dockerfile_installs_bash_completion_in_rootfs_builder() {
        let dockerfile = include_str!("../../../Dockerfile");
        let rootfs_stage = dockerfile
            .split("AS rootfs-builder")
            .nth(1)
            .and_then(|rest| rest.split("AS runtime").next())
            .expect("rootfs-builder stage in Dockerfile");
        assert!(
            rootfs_stage.contains("\n        bash-completion \\\n")
                || rootfs_stage.contains("\r\n        bash-completion \\\r\n"),
            "Dockerfile rootfs-builder must install the `bash-completion` Debian package"
        );
    }

    #[cfg(unix)]
    #[test]
    fn open_cloexec_pty_sets_fd_cloexec_on_master_and_slave() {
        use std::os::fd::AsRawFd;

        let (master, slave) = open_cloexec_pty(30, 100).expect("open cloexec pty");
        let master_flags = unsafe { libc::fcntl(master.as_raw_fd(), libc::F_GETFD) };
        let slave_flags = unsafe { libc::fcntl(slave.as_raw_fd(), libc::F_GETFD) };
        assert!(master_flags >= 0, "fcntl(master, F_GETFD) failed");
        assert!(slave_flags >= 0, "fcntl(slave, F_GETFD) failed");
        assert_ne!(
            master_flags & libc::FD_CLOEXEC,
            0,
            "PTY master fd must have FD_CLOEXEC set"
        );
        assert_ne!(
            slave_flags & libc::FD_CLOEXEC,
            0,
            "PTY slave fd must have FD_CLOEXEC set"
        );
    }

    #[test]
    fn terminal_session_manager_seq_is_monotonic_across_restarts_and_js_safe() {
        const JS_MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;
        let first = TerminalSessionManager::new(RuntimeEventBus::new());
        let first_seq = first.global_seq.load(Ordering::Relaxed);
        assert!(
            first_seq > 1,
            "expected wall-clock seeded seq, got {first_seq}"
        );
        assert!(
            first_seq < JS_MAX_SAFE_INTEGER / 10,
            "initial global_seq {first_seq} must stay comfortably inside JS Number.MAX_SAFE_INTEGER"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
        let restarted = TerminalSessionManager::new(RuntimeEventBus::new());
        let restarted_seq = restarted.global_seq.load(Ordering::Relaxed);
        assert!(
            restarted_seq > first_seq,
            "restarted TerminalSessionManager seq ({restarted_seq}) must strictly exceed previous instance seq ({first_seq})"
        );
    }

    #[test]
    fn wait_for_tab_output_waits_for_visible_prompt_after_ansi_only_chunk() {
        let buffer = Arc::new(Mutex::new(PtyTabBuffer::new(10)));
        let shell_ready = Arc::new(AtomicBool::new(false));
        let prompt_ready = Arc::new(AtomicBool::new(false));

        let buf_writer = Arc::clone(&buffer);
        let shell_writer = Arc::clone(&shell_ready);
        let prompt_writer = Arc::clone(&prompt_ready);
        let handle = std::thread::spawn(move || {
            // 1. First read after readline disables ICANON contains only bracketed-paste ANSI.
            std::thread::sleep(std::time::Duration::from_millis(15));
            {
                let mut buf = lock_ok(&buf_writer);
                buf.shell_ready_byte_offset = Some(buf.total_bytes_written);
                buf.push_bytes(b"\x1b[?2004h");
                buf.seq += 1;
                assert!(
                    !tail_has_visible_text(&buf, buf.shell_ready_byte_offset.unwrap_or(0)),
                    "ANSI-only bracketed paste enable must not be mistaken for a visible prompt"
                );
            }
            shell_writer.store(true, Ordering::Release);

            // 2. Visible prompt arrives in a subsequent read 35ms later.
            std::thread::sleep(std::time::Duration::from_millis(35));
            {
                let mut buf = lock_ok(&buf_writer);
                buf.push_bytes(b"~ $ ");
                buf.seq += 1;
                assert!(tail_has_visible_text(
                    &buf,
                    buf.shell_ready_byte_offset.unwrap_or(0)
                ));
            }
            prompt_writer.store(true, Ordering::Release);
        });

        wait_for_tab_output_after(&buffer, 10, &shell_ready, &prompt_ready);
        handle.join().expect("writer thread");

        assert_eq!(lock_ok(&buffer).plain_text(), "~ $ ");
        assert!(prompt_ready.load(Ordering::Acquire));

        // 3. Empty `PS1=""` (shell_ready + ANSI-only output, no visible chars) exits after the
        //    short empty-prompt grace window instead of blocking for the full max_wait timeout.
        let empty_ps1_buf = Arc::new(Mutex::new({
            let mut b = PtyTabBuffer::new(20);
            b.shell_ready_byte_offset = Some(0);
            b.push_bytes(b"\x1b[?2004h");
            b.seq = 21;
            b
        }));
        let started = Instant::now();
        wait_for_tab_output_after_with_timeouts(
            &empty_ps1_buf,
            20,
            &Arc::new(AtomicBool::new(true)),
            &Arc::new(AtomicBool::new(false)),
            std::time::Duration::from_millis(500),
            std::time::Duration::from_millis(25),
        );
        assert!(
            started.elapsed() < std::time::Duration::from_millis(250),
            "empty PS1 grace wait should return promptly instead of waiting full max_wait"
        );
    }

    #[test]
    fn vt100_handles_differential_csi_sequences_pending_wrap_and_unicode() {
        let mut buf = PtyTabBuffer::with_size(1, 80, 24);
        // HPA (`\x1b[nG` and `\x1b[n``), omitted-row CUP (`\x1b[;nH` -> row 1), REP (`\x1b[nb`), and UTF-8 wide chars.
        buf.push_bytes(b"d\xc3\xa9p\x1b[20`iler NAI1\x1b[;35HCOL35");
        buf.push_bytes(b"\x1b[2;1HX\x1b[4b!");
        buf.push_bytes(b"\x1b[3;1HROW3\x1b[10GCOL10");
        buf.push_bytes(b"\x1b[4;1H");
        buf.push_bytes(&[b'A'; 80]);
        buf.push_bytes(b"\r\nB"); // pending-wrap + CRLF must NOT insert a blank line before B
        buf.push_bytes(b"\x1b[6;1H\xf0\x9f\xa6\x80rust");

        let screen = buf.parser.screen();
        let row0 = screen.rows(0, 80).next().unwrap_or_default();
        let row1 = screen.rows(0, 80).nth(1).unwrap_or_default();
        let row2 = screen.rows(0, 80).nth(2).unwrap_or_default();
        let row3 = screen.rows(0, 80).nth(3).unwrap_or_default();
        let row4 = screen.rows(0, 80).nth(4).unwrap_or_default();
        let row5 = screen.rows(0, 80).nth(5).unwrap_or_default();

        assert!(row0.starts_with("dép"), "expected dép at row 0: {row0:?}");
        assert_eq!(
            row0.chars().nth(19),
            Some('i'),
            "HPA `` ` `` col 20: {row0:?}"
        );
        assert!(row0.contains("iler NAI1"), "{row0:?}");
        assert_eq!(
            row0.chars().nth(34),
            Some('C'),
            "CUP `;35H` on row 1: {row0:?}"
        );
        assert_eq!(row1, "XXXXX!", "REP sequence: {row1:?}");
        assert!(row2.starts_with("ROW3"), "{row2:?}");
        assert_eq!(&row2[9..14], "COL10", "HPA `G` col 10 on row 3: {row2:?}");
        assert_eq!(row3.len(), 80);
        assert_eq!(
            row4, "B",
            "pending wrap + CRLF must land on row 5: {row4:?}"
        );
        assert_eq!(row5, "🦀rust", "wide emoji cell alignment: {row5:?}");
    }

    #[test]
    fn vt100_formatted_snapshot_round_trips_scrollback_alt_screen_and_large_output() {
        // 1. Scrollback + cursor + large >128 KiB stream round-trip.
        let mut buf = PtyTabBuffer::with_size(1, 80, 24);
        for i in 1..=2500 {
            let line = format!(
                "\x1b[36mLINE-{i:04}\x1b[0m payload-0123456789abcdef0123456789abcdef0123456789\r\n"
            );
            buf.push_bytes(line.as_bytes());
        }
        buf.push_bytes(b"\x1b[12;34H");
        let snap = buf.formatted_snapshot_bytes();
        let mut restored = vt100::Parser::new(
            std::num::NonZeroU16::new(24).expect("non-zero"),
            std::num::NonZeroU16::new(80).expect("non-zero"),
            PTY_VT100_SCROLLBACK_LINES,
        );
        restored.process(&snap);

        assert_eq!(restored.screen().contents(), buf.parser.screen().contents());
        assert_eq!(
            restored.screen().cursor_position(),
            buf.parser.screen().cursor_position()
        );
        assert!(restored.screen().contents().contains("LINE-2500"));
        assert_eq!(
            restored.screen().scrollback_len(),
            buf.parser.screen().scrollback_len(),
            "restored parser must preserve full scrollback depth"
        );
        restored.screen_mut().set_scrollback(100);
        let mut with_scrollback = String::new();
        for row in restored.screen().rows(0, 80) {
            with_scrollback.push_str(&row);
            with_scrollback.push('\n');
        }
        assert!(
            with_scrollback.contains("LINE-2400"),
            "scrollback rows must survive formatted_snapshot_bytes() round-trip, got: {with_scrollback:?}"
        );

        // 2. Alternate screen preservation (`?1049h` is emitted explicitly by formatted_snapshot_bytes).
        let mut alt = PtyTabBuffer::with_size(2, 80, 24);
        alt.push_bytes(b"MAIN-SCREEN\r\n");
        alt.push_bytes(b"\x1b[?1049h\x1b[5;10H\x1b[33mALT-ACTIVE\x1b[0m");
        let alt_snap = alt.formatted_snapshot_bytes();
        let mut alt_restored = vt100::Parser::new(
            std::num::NonZeroU16::new(24).expect("non-zero"),
            std::num::NonZeroU16::new(80).expect("non-zero"),
            PTY_VT100_SCROLLBACK_LINES,
        );
        alt_restored.process(&alt_snap);
        assert!(alt_restored.screen().alternate_screen());
        assert!(alt_restored.screen().contents().contains("ALT-ACTIVE"));
    }

    #[test]
    fn keyboard_protocol_state_tracks_kitty_and_modify_other_keys_across_alt_screen() {
        let mut buf = PtyTabBuffer::with_size(1, 80, 24);
        buf.push_bytes(b"\x1b[>1u\x1b[>4;2m");
        assert_eq!(
            buf.keyboard_protocol.main_kitty_stack.last().copied(),
            Some(1)
        );
        assert_eq!(buf.keyboard_protocol.modify_other_keys, 2);

        // Enter alt screen, push different Kitty flags, then leave alt screen -> restores main stack.
        buf.push_bytes(b"\x1b[?1049h\x1b[>9u");
        assert!(buf.keyboard_protocol.use_alt);
        assert_eq!(
            buf.keyboard_protocol.alt_kitty_stack.last().copied(),
            Some(9)
        );
        buf.push_bytes(b"\x1b[?1049l");
        assert!(!buf.keyboard_protocol.use_alt);
        assert_eq!(
            buf.keyboard_protocol.main_kitty_stack.last().copied(),
            Some(1)
        );
        assert_eq!(buf.keyboard_protocol.modify_other_keys, 2);

        let snap = String::from_utf8_lossy(&buf.formatted_snapshot_bytes()).into_owned();
        assert!(
            snap.contains("\x1b[>1u"),
            "expected Kitty restore sequence: {snap:?}"
        );
        assert!(
            snap.contains("\x1b[>4;2m"),
            "expected modifyOtherKeys restore sequence: {snap:?}"
        );

        buf.push_bytes(b"\x1b[<u\x1b[>4;0m");
        assert!(buf.keyboard_protocol.main_kitty_stack.is_empty());
        assert_eq!(buf.keyboard_protocol.modify_other_keys, 0);
    }

    #[tokio::test]
    async fn terminal_websocket_streams_snapshot_live_output_lag_recovery_resize_and_exit() {
        use axum::Router;
        use axum::routing::get;
        use futures::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message as WsMsg;

        let dir = tempfile::tempdir().expect("tempdir");
        let store =
            crate::store::SqliteStore::open(dir.path().join("ws_test.sqlite")).expect("store");
        store.migrate().expect("migrate");
        let helios = store.create_agent("Helios").expect("create helios");
        let state =
            crate::api_state::RuntimeApiState::with_sqlite_store(RuntimeEventBus::new(), store);
        let mgr = state.terminal_manager();

        let mut init_buf = PtyTabBuffer::with_size(10, 100, 30);
        init_buf.push_bytes(b"~ $ ");
        let buffer = Arc::new(Mutex::new(init_buf));
        let (stream_tx, _) = tokio::sync::broadcast::channel(4);

        {
            let mut guard = lock_ok(&mgr.by_agent);
            guard.insert(
                helios.id.clone(),
                AgentTerminalState {
                    next_tab_num: 1,
                    tabs: vec![PtyTabEntry {
                        id: "main".to_string(),
                        title: "main".to_string(),
                        cwd: String::new(),
                        cols: 100,
                        rows: 30,
                        buffer: Arc::clone(&buffer),
                        redactor: Arc::new(RwLock::new(VaultRedactor::default())),
                        stream_tx: stream_tx.clone(),
                        generation: Arc::new(AtomicU64::new(1)),
                        secrets_fingerprint: [0u8; 32],
                        #[cfg(unix)]
                        master_write_fd: Arc::new(Mutex::new(None)),
                        #[cfg(unix)]
                        shell_ready: Arc::new(AtomicBool::new(true)),
                        #[cfg(unix)]
                        prompt_ready: Arc::new(AtomicBool::new(true)),
                        #[cfg(unix)]
                        has_received_input: Arc::new(AtomicBool::new(false)),
                        child_pid: None,
                    }],
                    exec_runs: VecDeque::new(),
                },
            );
        }

        let app = Router::new()
            .route(
                "/api/agents/:agent_id/terminal/tabs/:tab_id/ws",
                get(get_api_terminal_tab_ws),
            )
            .with_state(state.clone());

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let url = format!("ws://{addr}/api/agents/{}/terminal/tabs/main/ws", helios.id);
        let (mut ws, _) = tokio_tungstenite::connect_async(&url)
            .await
            .expect("ws connect");

        // 1. Initial meta text frame + [0x01] snapshot frame.
        let meta_msg = ws.next().await.expect("meta msg").expect("ws ok");
        let WsMsg::Text(meta_json) = meta_msg else {
            panic!("expected meta text frame, got {meta_msg:?}");
        };
        let meta: serde_json::Value = serde_json::from_str(&meta_json).expect("json");
        assert_eq!(meta["type"], "meta");
        assert_eq!(meta["cols"], 100);
        assert_eq!(meta["rows"], 30);
        assert_eq!(meta["seq"], 10);

        let snap_msg = ws.next().await.expect("snap msg").expect("ws ok");
        let WsMsg::Binary(snap_frame) = snap_msg else {
            panic!("expected snapshot binary frame, got {snap_msg:?}");
        };
        assert_eq!(snap_frame.first().copied(), Some(PTY_WS_FRAME_TAG_SNAPSHOT));
        assert!(String::from_utf8_lossy(&snap_frame[1..]).contains("~ $"));

        // 2. Live output -> [0x00] binary frame.
        {
            let mut b = lock_ok(&buffer);
            b.seq = 11;
            b.push_bytes(b"live-chunk");
        }
        stream_tx
            .send(PtyStreamFrame::Output {
                seq: 11,
                bytes: Arc::from(b"live-chunk".as_slice()),
            })
            .expect("send live");
        let live_msg = ws.next().await.expect("live msg").expect("ws ok");
        let WsMsg::Binary(live_frame) = live_msg else {
            panic!("expected live binary frame, got {live_msg:?}");
        };
        assert_eq!(live_frame.first().copied(), Some(PTY_WS_FRAME_TAG_OUTPUT));
        assert_eq!(&live_frame[1..], b"live-chunk");

        // 3. Broadcast lag (>4 messages sent rapidly before draining) -> [0x01] recovery snapshot.
        for i in 12..=18_u64 {
            let text = if i == 18 {
                "\r\nLAGGED-RECOVERED".to_string()
            } else {
                format!(" burst-{i}")
            };
            {
                let mut b = lock_ok(&buffer);
                b.seq = i;
                b.push_bytes(text.as_bytes());
            }
            let _ = stream_tx.send(PtyStreamFrame::Output {
                seq: i,
                bytes: Arc::from(text.into_bytes()),
            });
        }
        let mut saw_lag_snapshot = false;
        for _ in 0..8 {
            if let Some(Ok(WsMsg::Binary(frame))) = ws.next().await
                && frame.first().copied() == Some(PTY_WS_FRAME_TAG_SNAPSHOT)
                && String::from_utf8_lossy(&frame[1..]).contains("LAGGED-RECOVERED")
            {
                saw_lag_snapshot = true;
                break;
            }
        }
        assert!(
            saw_lag_snapshot,
            "lagged WS consumer must automatically receive a fresh [0x01] snapshot frame"
        );

        // 4. Client resize message updates server tab cols/rows and vt100 Parser.
        ws.send(WsMsg::Text(
            json!({ "type": "resize", "cols": 120, "rows": 36 }).to_string(),
        ))
        .await
        .expect("send resize");
        let mut resized = false;
        for _ in 0..40 {
            let done = {
                let guard = lock_ok(&mgr.by_agent);
                if let Some(tab) = guard.get(&helios.id).and_then(|a| a.tabs.first())
                    && tab.cols == 120
                    && tab.rows == 36
                {
                    let (r, c) = lock_ok(&tab.buffer).parser.screen().size();
                    c.get() == 120 && r.get() == 36
                } else {
                    false
                }
            };
            if done {
                resized = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(
            resized,
            "WS resize frame must update server tab and vt100 parser dimensions"
        );

        // 5. Exited event notifies client with {"type":"exited"} JSON text frame.
        let _ = stream_tx.send(PtyStreamFrame::Exited);
        let exited_msg = ws.next().await.expect("exited msg").expect("ws ok");
        let WsMsg::Text(exited_json) = exited_msg else {
            panic!("expected exited text frame, got {exited_msg:?}");
        };
        let exited: serde_json::Value = serde_json::from_str(&exited_json).expect("json");
        assert_eq!(exited["type"], "exited");

        server_task.abort();
    }

    #[tokio::test]
    async fn begin_exec_run_streaming_redacts_secrets_split_across_chunks() {
        use futures::StreamExt;

        let bus = RuntimeEventBus::new();
        let mut rx = Box::pin(bus.subscribe_with_loss());
        let mgr = Arc::new(TerminalSessionManager::new(bus));
        let redactor = VaultRedactor::new(&[ResolvedVaultSecret {
            scope: VaultScope::Agent("helios".into()),
            name: "SPLIT_TOK".into(),
            label: "Split".into(),
            target_path: None,
            value: "secret_split_token_999".into(),
        }]);
        let hooks = mgr.begin_exec_run("helios", "exec-1", "echo test", &redactor);
        let out_cb = hooks.on_stdout.expect("stdout hook");
        out_cb(b"VAL=secret_split_");
        out_cb(b"token_999\n");

        let mut captured = String::new();
        while let Ok(Some(item)) =
            tokio::time::timeout(std::time::Duration::from_millis(20), rx.next()).await
        {
            if let crate::tool_bus::BusRecvItem::Event(env) = item
                && let RuntimeEvent::TerminalUpdated(ev) = env.event
                && ev.status == TerminalEventStatus::ExecOutput
                && let Some(b64) = ev.chunk_b64
            {
                let raw = base64::engine::general_purpose::STANDARD
                    .decode(b64)
                    .expect("b64");
                captured.push_str(&String::from_utf8_lossy(&raw));
            }
        }
        assert!(
            !captured.contains("secret_split_token_999"),
            "split secret must never appear in ExecOutput SSE chunks: {captured}"
        );
        assert!(
            captured.contains("[REDACTED:SPLIT_TOK]"),
            "expected redacted marker in ExecOutput chunks: {captured}"
        );
    }
}
