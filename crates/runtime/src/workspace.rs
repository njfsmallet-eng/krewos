//! Per-agent workspace file explorer HTTP routes (`/api/agents/{agent_id}/workspace/*`).
//!
//! Security boundary:
//! - Every request validates `agent_id` against [`AgentWorkdir`] and verifies the agent exists in SQLite.
//! - Relative paths are strictly validated component-by-component: no `..`, `.`, empty segments,
//!   backslashes, or control characters; `symlink_metadata` is checked at every directory level
//!   so symbolic links can never be traversed out of `<workspace_root>/<agent_id>`.
//! - When [`SandboxIdentity::SwitchTo`] is active (container root with `cap_drop: ALL` and only
//!   `SETUID`/`SETGID`/`KILL`, no `CAP_DAC_OVERRIDE`), filesystem mutations and permission
//!   normalizations run in a short-lived child process under the sandbox `uid:gid` (`10001:10001`).

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::extract::rejection::BytesRejection;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use krewos_web::bootstrap::query_escape;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::api_http_errors::{ApiPath, ApiQuery, api_error, parse_json_body, store_error_response};
use crate::api_state::RuntimeApiState;
use crate::attachments::sniff_image_mime;
use crate::shell_exec::{AgentWorkdir, SandboxIdentity};

/// Maximum accepted file upload size in the workspace explorer (16 MiB, aligned with nginx).
pub const WORKSPACE_UPLOAD_MAX_BYTES: usize = 16 * 1024 * 1024;

/// Route-level body limit for `POST /api/agents/{agent_id}/workspace/file` so oversize uploads
/// reach our handler and return a structured JSON `file_too_large` error.
pub const WORKSPACE_UPLOAD_ROUTE_BODY_LIMIT_BYTES: usize = WORKSPACE_UPLOAD_MAX_BYTES + 64 * 1024;

/// Maximum bytes read for inline text/Markdown preview (`512 KiB`).
pub const WORKSPACE_PREVIEW_MAX_BYTES: usize = 512 * 1024;

/// Maximum bytes served for raw file download or inline image preview (`64 MiB`).
pub const WORKSPACE_DOWNLOAD_MAX_BYTES: usize = 64 * 1024 * 1024;

/// Maximum relative path byte length.
pub const WORKSPACE_PATH_MAX_LEN: usize = 1024;

/// Maximum single path segment byte length.
pub const WORKSPACE_SEGMENT_MAX_LEN: usize = 255;

/// Maximum directory nesting depth inside an agent workspace.
pub const WORKSPACE_MAX_DEPTH: usize = 32;

/// Timeout for short-lived sandboxed filesystem helper invocations.
pub const WORKSPACE_SANDBOX_OP_TIMEOUT: Duration = Duration::from_secs(15);

const BASH_PROGRAM: &str = "/bin/bash";
const WORKSPACE_OP_ARGV0: &str = "krewos_workspace_op";
const WORKSPACE_OP_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

const SCRIPT_ENSURE_AND_LIST: &str = concat!(
    "umask 0007; ",
    "mkdir -p -m 2770 -- \"$1\" && ",
    "[ ! -L \"$1\" ] && [ -d \"$1\" ] && ",
    "chmod 2770 -- \"$1\" 2>/dev/null || true; ",
    "if [ -e \"$2\" ] && [ ! -L \"$2\" ] && [ -d \"$2\" ]; then ",
    "chmod u+rwX,g+rwX,o-rwx -- \"$2\" 2>/dev/null || true; ",
    "find \"$2\" -maxdepth 1 -mindepth 1 -not -type l ",
    "\\( -perm /0007 -o \\( -type d -perm /0077 ! -perm -0550 \\) ",
    "-o \\( -type f -perm /0077 ! -perm -0440 \\) \\) ",
    "-exec chmod u+rX,g+rX,o-rwx -- {} + 2>/dev/null || true; ",
    "fi"
);

#[cfg(unix)]
const SCRIPT_LIST_DIR: &str = concat!(
    "set -f; ",
    "root=\"$1\"; shift; ",
    "if [ -L \"$root\" ]; then exit 3; fi; ",
    "if [ ! -e \"$root\" ]; then exit 4; fi; ",
    "if [ ! -d \"$root\" ]; then exit 3; fi; ",
    "cur=\"$root\"; ",
    "while [ \"$#\" -gt 0 ]; do ",
    "cur=\"$cur/$1\"; ",
    "if [ -L \"$cur\" ]; then exit 3; fi; ",
    "if [ ! -e \"$cur\" ]; then exit 4; fi; ",
    "if [ ! -d \"$cur\" ]; then exit 3; fi; ",
    "shift; ",
    "done; ",
    "exec find \"$cur\" -maxdepth 1 -mindepth 1 -printf '%y\\t%s\\t%T@\\t%f\\0'"
);

#[cfg(unix)]
const WORKSPACE_SANDBOX_LIST_MAX_BYTES: usize = 4 * 1024 * 1024;

const SCRIPT_PREPARE_FILE_READ: &str = concat!(
    "[ ! -L \"$1\" ] && [ -d \"$1\" ] && ",
    "if [ -e \"$2\" ] && [ ! -L \"$2\" ] && [ -f \"$2\" ]; then ",
    "chmod u+r,g+r,o-rwx -- \"$2\" 2>/dev/null || true; ",
    "fi"
);

const SCRIPT_MKDIR: &str = concat!(
    "umask 0007; ",
    "mkdir -p -m 2770 -- \"$1\" && ",
    "[ ! -L \"$1\" ] && [ -d \"$1\" ] && ",
    "chmod 2770 -- \"$1\" 2>/dev/null || true; ",
    "[ ! -L \"$2\" ] && [ -d \"$2\" ] && ",
    "[ ! -L \"$3\" ] && [ ! -e \"$3\" ] && ",
    "mkdir -m 2770 -- \"$3\" && chmod 2770 -- \"$3\""
);

const SCRIPT_UPLOAD_FILE: &str = concat!(
    "umask 0007; ",
    "mkdir -p -m 2770 -- \"$1\" && ",
    "[ ! -L \"$1\" ] && [ -d \"$1\" ] && ",
    "chmod 2770 -- \"$1\" 2>/dev/null || true; ",
    "[ ! -L \"$2\" ] && [ -d \"$2\" ] && ",
    "[ ! -L \"$3\" ] && [ ! -d \"$3\" ] && ",
    "rand=$(od -An -N16 -tx1 /dev/urandom 2>/dev/null | tr -d ' \\n') && ",
    "[ -n \"$rand\" ] && ",
    "tmp=\"$2/.krewos-upload-$$-$rand.tmp\" && ",
    "(set -C; cat > \"$tmp\") && ",
    "{ chmod 0660 -- \"$tmp\" && mv -f -- \"$tmp\" \"$3\" || { rm -f -- \"$tmp\" 2>/dev/null; exit 1; }; }"
);

#[cfg(unix)]
const SCRIPT_READ_FILE: &str = concat!(
    "set -f; ",
    "root=\"$1\"; max_bytes=\"$2\"; limit=\"$3\"; enforce=\"$4\"; shift 4; ",
    "[ \"$#\" -ge 1 ] || exit 3; ",
    "if [ -L \"$root\" ]; then exit 3; fi; ",
    "if [ ! -e \"$root\" ]; then exit 4; fi; ",
    "if [ ! -d \"$root\" ]; then exit 3; fi; ",
    "cur=\"$root\"; ",
    "while [ \"$#\" -gt 1 ]; do ",
    "cur=\"$cur/$1\"; ",
    "if [ -L \"$cur\" ]; then exit 3; fi; ",
    "if [ ! -e \"$cur\" ]; then exit 4; fi; ",
    "if [ ! -d \"$cur\" ]; then exit 3; fi; ",
    "shift; ",
    "done; ",
    "target=\"$cur/$1\"; ",
    "if [ -L \"$target\" ]; then exit 3; fi; ",
    "if [ ! -e \"$target\" ]; then exit 4; fi; ",
    "if [ ! -f \"$target\" ]; then exit 3; fi; ",
    "meta=$(stat -c '%s %Y' -- \"$target\" 2>/dev/null || stat -f '%z %m' \"$target\" 2>/dev/null) || exit 5; ",
    "size=${meta%% *}; ",
    "if [ \"$enforce\" = \"1\" ] && [ \"$size\" -gt \"$max_bytes\" ]; then exit 6; fi; ",
    "printf '%s\\n' \"$meta\" && ",
    "exec head -c \"$limit\" -- \"$target\""
);

const SCRIPT_DELETE_ENTRY: &str = concat!(
    "[ ! -L \"$1\" ] && [ -d \"$1\" ] && ",
    "[ ! -L \"$2\" ] && [ -d \"$2\" ] && ",
    "if [ -L \"$3\" ] || [ -f \"$3\" ]; then ",
    "rm -f -- \"$3\"; ",
    "elif [ -d \"$3\" ]; then ",
    "chmod -R u+rwX -- \"$3\" 2>/dev/null || true; ",
    "rm -rf -- \"$3\"; ",
    "else exit 2; fi"
);

/// Sandboxed filesystem operation executed when [`SandboxIdentity::SwitchTo`] is configured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceSandboxOp<'a> {
    EnsureAndList {
        agent_root: &'a Path,
        target_dir: &'a Path,
    },
    PrepareFileRead {
        agent_root: &'a Path,
        target_file: &'a Path,
    },
    Mkdir {
        agent_root: &'a Path,
        parent_dir: &'a Path,
        target_dir: &'a Path,
    },
    UploadFile {
        agent_root: &'a Path,
        parent_dir: &'a Path,
        target_file: &'a Path,
    },
    DeleteEntry {
        agent_root: &'a Path,
        parent_dir: &'a Path,
        target_entry: &'a Path,
    },
}

/// Pure child invocation for workspace operations under [`SandboxIdentity`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceSandboxSpec {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: PathBuf,
    pub agent_root: PathBuf,
    pub identity: SandboxIdentity,
    pub timeout: Duration,
}

impl WorkspaceSandboxSpec {
    /// Build a command spec where every path arrives as a positional argument (`$1`, `$2`, `$3`)
    /// and is never interpolated into the shell script text.
    pub fn build(identity: SandboxIdentity, op: WorkspaceSandboxOp<'_>) -> Self {
        let (script, agent_root, paths): (&str, &Path, Vec<&Path>) = match op {
            WorkspaceSandboxOp::EnsureAndList {
                agent_root,
                target_dir,
            } => (
                SCRIPT_ENSURE_AND_LIST,
                agent_root,
                vec![agent_root, target_dir],
            ),
            WorkspaceSandboxOp::PrepareFileRead {
                agent_root,
                target_file,
            } => (
                SCRIPT_PREPARE_FILE_READ,
                agent_root,
                vec![agent_root, target_file],
            ),
            WorkspaceSandboxOp::Mkdir {
                agent_root,
                parent_dir,
                target_dir,
            } => (
                SCRIPT_MKDIR,
                agent_root,
                vec![agent_root, parent_dir, target_dir],
            ),
            WorkspaceSandboxOp::UploadFile {
                agent_root,
                parent_dir,
                target_file,
            } => (
                SCRIPT_UPLOAD_FILE,
                agent_root,
                vec![agent_root, parent_dir, target_file],
            ),
            WorkspaceSandboxOp::DeleteEntry {
                agent_root,
                parent_dir,
                target_entry,
            } => (
                SCRIPT_DELETE_ENTRY,
                agent_root,
                vec![agent_root, parent_dir, target_entry],
            ),
        };
        let mut args = Vec::with_capacity(3 + paths.len());
        args.push("-c".to_string());
        args.push(script.to_string());
        args.push(WORKSPACE_OP_ARGV0.to_string());
        for p in paths {
            args.push(p.to_string_lossy().into_owned());
        }
        Self {
            program: BASH_PROGRAM.to_string(),
            args,
            env: vec![("PATH".to_string(), WORKSPACE_OP_PATH.to_string())],
            cwd: PathBuf::from("/"),
            agent_root: agent_root.to_path_buf(),
            identity,
            timeout: WORKSPACE_SANDBOX_OP_TIMEOUT,
        }
    }
}

pub(crate) async fn run_workspace_sandbox_spec(
    spec: &WorkspaceSandboxSpec,
    stdin_bytes: Option<&[u8]>,
) -> Result<(), WorkspaceOpError> {
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;

    if matches!(spec.identity, SandboxIdentity::SwitchTo { .. }) {
        let root_for_provision = spec.agent_root.clone();
        let identity = spec.identity;
        tokio::task::spawn_blocking(move || {
            crate::shell_exec::ensure_workspace_target_dir_sync(&root_for_provision, identity)
        })
        .await
        .map_err(|err| WorkspaceOpError::Io(err.to_string()))?
        .map_err(|err| WorkspaceOpError::Io(err.to_string()))?;
    }

    let mut command = tokio::process::Command::new(&spec.program);
    command
        .args(&spec.args)
        .env_clear()
        .envs(spec.env.iter().map(|(k, v)| (k, v)))
        .current_dir(&spec.cwd)
        .stdin(if stdin_bytes.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    {
        command.process_group(0);
        if let SandboxIdentity::SwitchTo { uid, gid } = spec.identity {
            crate::shell_exec::ensure_runtime_in_workspace_group(gid);
            command.gid(gid.get()).uid(uid.get());
        }
    }

    let mut child = command
        .spawn()
        .map_err(|err| WorkspaceOpError::Io(err.to_string()))?;
    if let Some(payload) = stdin_bytes
        && let Some(mut stdin) = child.stdin.take()
    {
        stdin
            .write_all(payload)
            .await
            .map_err(|err| WorkspaceOpError::Io(err.to_string()))?;
        stdin
            .shutdown()
            .await
            .map_err(|err| WorkspaceOpError::Io(err.to_string()))?;
    }
    let output = tokio::time::timeout(spec.timeout, child.wait_with_output())
        .await
        .map_err(|_| WorkspaceOpError::Io("workspace sandbox operation timed out".to_string()))?
        .map_err(|err| WorkspaceOpError::Io(err.to_string()))?;

    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        Err(WorkspaceOpError::Io(if detail.is_empty() {
            format!("workspace operation exited with {}", output.status)
        } else {
            format!("workspace operation failed: {detail}")
        }))
    }
}

/// Validated relative path inside an agent's workspace (`""` for the root, or `"a/b/c"`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceRelPath {
    normalized: String,
    segments: Vec<String>,
}

impl WorkspaceRelPath {
    pub fn parse(raw: &str) -> Result<Self, WorkspaceOpError> {
        if raw.len() > WORKSPACE_PATH_MAX_LEN {
            return Err(WorkspaceOpError::InvalidPath(
                "workspace path exceeds maximum length".to_string(),
            ));
        }
        if raw.is_empty() {
            return Ok(Self {
                normalized: String::new(),
                segments: Vec::new(),
            });
        }
        if raw.starts_with('/') || raw.ends_with('/') {
            return Err(WorkspaceOpError::InvalidPath(
                "workspace path must be relative without leading or trailing slashes".to_string(),
            ));
        }
        let mut segments = Vec::new();
        for part in raw.split('/') {
            if part.is_empty()
                || part == "."
                || part == ".."
                || part.len() > WORKSPACE_SEGMENT_MAX_LEN
                || part.chars().any(|c| c == '\\' || c.is_control())
            {
                return Err(WorkspaceOpError::InvalidPath(
                    "invalid workspace path component".to_string(),
                ));
            }
            segments.push(part.to_string());
            if segments.len() > WORKSPACE_MAX_DEPTH {
                return Err(WorkspaceOpError::InvalidPath(
                    "workspace path exceeds maximum nesting depth".to_string(),
                ));
            }
        }
        Ok(Self {
            normalized: segments.join("/"),
            segments,
        })
    }

    pub fn is_root(&self) -> bool {
        self.segments.is_empty()
    }

    pub fn as_str(&self) -> &str {
        &self.normalized
    }

    pub fn segments(&self) -> &[String] {
        &self.segments
    }

    pub fn file_name(&self) -> Option<&str> {
        self.segments.last().map(String::as_str)
    }

    pub fn parent_path_string(&self) -> Option<String> {
        if self.segments.is_empty() {
            return None;
        }
        if self.segments.len() == 1 {
            return Some(String::new());
        }
        Some(self.segments[..self.segments.len() - 1].join("/"))
    }

    pub fn resolve_under(&self, agent_root: &Path) -> PathBuf {
        let mut out = agent_root.to_path_buf();
        for seg in &self.segments {
            out.push(seg);
        }
        out
    }

    pub fn parent_under(&self, agent_root: &Path) -> PathBuf {
        let mut out = agent_root.to_path_buf();
        if self.segments.len() > 1 {
            for seg in &self.segments[..self.segments.len() - 1] {
                out.push(seg);
            }
        }
        out
    }
}

#[derive(Debug, Error)]
pub enum WorkspaceOpError {
    #[error("{0}")]
    InvalidPath(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    AlreadyExists(String),
    #[error("{0}")]
    IsADirectory(String),
    #[error("{0}")]
    Forbidden(String),
    #[error("{0}")]
    TooLarge(String),
    #[error("{0}")]
    Io(String),
}

impl WorkspaceOpError {
    fn into_response(self) -> Response {
        match self {
            Self::InvalidPath(detail) => {
                api_error(StatusCode::BAD_REQUEST, "invalid_workspace_path", detail)
            }
            Self::NotFound(detail) => api_error(StatusCode::NOT_FOUND, "not_found", detail),
            Self::AlreadyExists(detail) => {
                api_error(StatusCode::CONFLICT, "already_exists", detail)
            }
            Self::IsADirectory(detail) => api_error(StatusCode::CONFLICT, "is_a_directory", detail),
            Self::Forbidden(detail) => api_error(
                StatusCode::FORBIDDEN,
                "secret_file_download_forbidden",
                detail,
            ),
            Self::TooLarge(detail) => {
                api_error(StatusCode::PAYLOAD_TOO_LARGE, "file_too_large", detail)
            }
            Self::Io(detail) => {
                api_error(StatusCode::INTERNAL_SERVER_ERROR, "workspace_io", detail)
            }
        }
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct WorkspaceListQuery {
    #[serde(default, alias = "dir", alias = "entry")]
    pub path: String,
    #[serde(default)]
    pub sort: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct WorkspaceFileQuery {
    #[serde(default, alias = "dir", alias = "entry")]
    pub path: String,
    #[serde(default)]
    pub download: Option<String>,
    #[serde(default)]
    pub inline: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct WorkspaceMkdirBody {
    pub path: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorkspaceEntryJson {
    pub name: String,
    pub path: String,
    pub kind: &'static str,
    pub size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modified_at: Option<String>,
    pub hidden: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorkspaceListResponse {
    pub agent_id: String,
    pub path: String,
    pub parent_path: Option<String>,
    pub entries: Vec<WorkspaceEntryJson>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorkspaceFilePreviewResponse {
    pub agent_id: String,
    pub name: String,
    pub path: String,
    pub size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modified_at: Option<String>,
    pub preview_kind: &'static str,
    pub content: Option<String>,
    pub truncated: bool,
    pub download_path: String,
    pub inline_path: Option<String>,
}

pub(crate) fn verify_workspace_and_agent_root(
    workspace_root: &Path,
    workdir: &AgentWorkdir,
) -> Result<PathBuf, WorkspaceOpError> {
    if let Ok(ws_meta) = fs::symlink_metadata(workspace_root)
        && (ws_meta.file_type().is_symlink() || !ws_meta.file_type().is_dir())
    {
        return Err(WorkspaceOpError::InvalidPath(
            "workspace root is not a regular directory".to_string(),
        ));
    }
    let agent_root = workspace_root.join(workdir.as_str());
    if let Ok(meta) = fs::symlink_metadata(&agent_root)
        && (meta.file_type().is_symlink() || !meta.file_type().is_dir())
    {
        return Err(WorkspaceOpError::InvalidPath(
            "agent workspace root is not a regular directory".to_string(),
        ));
    }
    Ok(agent_root)
}

enum FsAccessAttemptError {
    PermissionDenied,
    Op(WorkspaceOpError),
}

/// Verify every ancestor component in `segments` is a regular directory (never a symlink),
/// distinguishing `PermissionDenied` so Unix sandboxed callers can fall back to `<agent_uid>`.
fn verify_dir_chain_checked(
    agent_root: &Path,
    segments: &[String],
) -> Result<(), FsAccessAttemptError> {
    let mut cur = agent_root.to_path_buf();
    for seg in segments {
        cur.push(seg);
        let meta = fs::symlink_metadata(&cur).map_err(|err| match err.kind() {
            std::io::ErrorKind::NotFound => FsAccessAttemptError::Op(WorkspaceOpError::NotFound(
                format!("directory not found: {seg}"),
            )),
            std::io::ErrorKind::PermissionDenied => FsAccessAttemptError::PermissionDenied,
            _ => FsAccessAttemptError::Op(WorkspaceOpError::Io(err.to_string())),
        })?;
        if meta.file_type().is_symlink() {
            return Err(FsAccessAttemptError::Op(WorkspaceOpError::InvalidPath(
                "symbolic links cannot be traversed in workspace paths".to_string(),
            )));
        }
        if !meta.file_type().is_dir() {
            return Err(FsAccessAttemptError::Op(WorkspaceOpError::InvalidPath(
                format!("path component '{seg}' is not a directory"),
            )));
        }
    }
    Ok(())
}

/// Verify every ancestor component in `segments` is a regular directory (never a symlink).
pub(crate) fn verify_dir_chain(
    agent_root: &Path,
    segments: &[String],
) -> Result<(), WorkspaceOpError> {
    verify_dir_chain_checked(agent_root, segments).map_err(|err| match err {
        FsAccessAttemptError::PermissionDenied => {
            WorkspaceOpError::Io("permission denied".to_string())
        }
        FsAccessAttemptError::Op(op) => op,
    })
}

const WORKSPACE_RECURSIVE_MTIME_PER_DIR_MAX_VISITED: usize = 1024;
const WORKSPACE_RECURSIVE_MTIME_TOTAL_MAX_VISITED: usize = 4096;

/// Heavy VCS, dependency, and cache directories skipped during recursive `Sort: Recent` walks.
/// Their own directory mtime is still recorded, so recent activity is preserved without
/// stalling on tens of thousands of internal cache/object files.
const WORKSPACE_MTIME_SKIP_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    ".venv",
    "venv",
    "__pycache__",
    ".cargo",
    ".cache",
    ".playwright-mcp",
];

fn is_safe_workspace_entry_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name
            .chars()
            .any(|c| c == '/' || c == '\\' || c.is_control())
}

fn is_noisy_mtime_dir_name(name: &str) -> bool {
    WORKSPACE_MTIME_SKIP_DIRS.contains(&name)
}

fn metadata_modified_duration(meta: &fs::Metadata) -> Option<Duration> {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
}

pub(crate) fn modified_unix_seconds_str(meta: &fs::Metadata) -> Option<String> {
    metadata_modified_duration(meta).map(|d| d.as_secs().to_string())
}

/// Compute the most recent modification timestamp for an entry under `Sort: Recent`.
/// For regular non-noisy directories, walks non-symlink descendants breadth-first up to
/// `max_remaining_depth` (bounded by per-directory and total-listing visit budgets) so
/// activity in nested subfolders bubbles the parent folder's recency timestamp to the top.
fn entry_effective_modified_duration(
    entry_path: &Path,
    entry_name: &str,
    meta: &fs::Metadata,
    max_remaining_depth: usize,
    total_remaining_budget: &mut usize,
) -> Option<Duration> {
    let mut latest = metadata_modified_duration(meta);
    let ft = meta.file_type();
    if ft.is_symlink()
        || !ft.is_dir()
        || max_remaining_depth == 0
        || *total_remaining_budget == 0
        || is_noisy_mtime_dir_name(entry_name)
    {
        return latest;
    }

    let mut queue: std::collections::VecDeque<(PathBuf, usize)> =
        std::collections::VecDeque::from([(entry_path.to_path_buf(), 1)]);
    let mut dir_visited = 0usize;
    while let Some((dir_path, depth)) = queue.pop_front() {
        let Ok(read_dir) = fs::read_dir(&dir_path) else {
            continue;
        };
        for item in read_dir.flatten() {
            if dir_visited >= WORKSPACE_RECURSIVE_MTIME_PER_DIR_MAX_VISITED
                || *total_remaining_budget == 0
            {
                return latest;
            }
            dir_visited += 1;
            *total_remaining_budget -= 1;

            let file_name = item.file_name();
            let Some(name_str) = file_name.to_str() else {
                continue;
            };
            if !is_safe_workspace_entry_name(name_str) {
                continue;
            }
            let child_path = item.path();
            let Ok(child_meta) = fs::symlink_metadata(&child_path) else {
                continue;
            };
            let child_ft = child_meta.file_type();
            if child_ft.is_symlink() {
                continue;
            }
            if let Some(child_dur) = metadata_modified_duration(&child_meta) {
                latest = Some(latest.map_or(child_dur, |cur| cur.max(child_dur)));
            }
            if child_ft.is_dir()
                && depth < max_remaining_depth
                && !is_noisy_mtime_dir_name(name_str)
            {
                queue.push_back((child_path, depth + 1));
            }
        }
    }
    latest
}

#[derive(Debug, Clone)]
struct RawWorkspaceEntry {
    name: String,
    path: String,
    kind: &'static str,
    size: u64,
    modified_dur: Option<Duration>,
    hidden: bool,
}

#[cfg(any(unix, test))]
fn parse_find_epoch_duration(raw: &str) -> Option<Duration> {
    let trimmed = raw.trim();
    let mut parts = trimmed.splitn(2, '.');
    let secs: u64 = parts.next()?.parse().ok()?;
    let nanos: u32 = match parts.next() {
        Some(frac) if !frac.is_empty() => {
            let mut digits = [b'0'; 9];
            for (dst, src) in digits.iter_mut().zip(frac.bytes()) {
                if src.is_ascii_digit() {
                    *dst = src;
                } else {
                    break;
                }
            }
            std::str::from_utf8(&digits)
                .ok()
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(0)
        }
        _ => 0,
    };
    Some(Duration::new(secs, nanos))
}

#[cfg(any(unix, test))]
fn parse_sandbox_list_dir_output(raw: &[u8], rel: &WorkspaceRelPath) -> Vec<RawWorkspaceEntry> {
    let mut entries = Vec::new();
    for record in raw.split(|&b| b == 0) {
        if record.is_empty() {
            continue;
        }
        let Ok(line) = std::str::from_utf8(record) else {
            continue;
        };
        let mut fields = line.splitn(4, '\t');
        let (Some(kind_code), Some(size_str), Some(mtime_str), Some(name_str)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if !is_safe_workspace_entry_name(name_str) {
            continue;
        }
        let (kind, size) = match kind_code {
            "l" => ("symlink", 0),
            "d" => ("dir", 0),
            "f" => ("file", size_str.parse::<u64>().unwrap_or(0)),
            _ => continue,
        };
        let rel_entry_path = if rel.is_root() {
            name_str.to_string()
        } else {
            format!("{}/{name_str}", rel.as_str())
        };
        entries.push(RawWorkspaceEntry {
            name: name_str.to_string(),
            path: rel_entry_path,
            kind,
            size,
            modified_dur: parse_find_epoch_duration(mtime_str),
            hidden: name_str.starts_with('.'),
        });
    }
    entries
}

#[cfg(unix)]
async fn run_workspace_sandbox_list_dir(
    agent_root: &Path,
    rel: &WorkspaceRelPath,
    uid: crate::shell_exec::SandboxUid,
) -> Result<Vec<RawWorkspaceEntry>, WorkspaceOpError> {
    use std::process::Stdio;
    use tokio::io::AsyncReadExt;

    let mut args = Vec::with_capacity(4 + rel.segments().len());
    args.push("-c".to_string());
    args.push(SCRIPT_LIST_DIR.to_string());
    args.push(WORKSPACE_OP_ARGV0.to_string());
    args.push(agent_root.to_string_lossy().into_owned());
    for seg in rel.segments() {
        args.push(seg.clone());
    }

    let mut command = tokio::process::Command::new(BASH_PROGRAM);
    command
        .args(&args)
        .env_clear()
        .env("PATH", WORKSPACE_OP_PATH)
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .process_group(0)
        // Run strictly as <agent_uid>:<agent_uid> (read-only fallback for `0700` dirs without chmod).
        .gid(uid.get())
        .uid(uid.get());

    let mut child = command
        .spawn()
        .map_err(|err| WorkspaceOpError::Io(err.to_string()))?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let io_fut = async {
        let mut raw_out = Vec::new();
        let mut raw_err = Vec::new();
        let out_fut = async {
            if let Some(out) = stdout {
                out.take(WORKSPACE_SANDBOX_LIST_MAX_BYTES as u64)
                    .read_to_end(&mut raw_out)
                    .await
            } else {
                Ok(0)
            }
        };
        let err_fut = async {
            if let Some(err) = stderr {
                err.take(4096).read_to_end(&mut raw_err).await
            } else {
                Ok(0)
            }
        };
        let (out_res, err_res, wait_res) = tokio::join!(out_fut, err_fut, child.wait());
        out_res.map_err(|err| WorkspaceOpError::Io(err.to_string()))?;
        let _ = err_res;
        let status = wait_res.map_err(|err| WorkspaceOpError::Io(err.to_string()))?;
        Ok::<(std::process::ExitStatus, Vec<u8>, Vec<u8>), WorkspaceOpError>((
            status, raw_out, raw_err,
        ))
    };

    let (status, raw_out, raw_err) = tokio::time::timeout(WORKSPACE_SANDBOX_OP_TIMEOUT, io_fut)
        .await
        .map_err(|_| WorkspaceOpError::Io("workspace sandbox operation timed out".to_string()))??;

    if status.success() {
        return Ok(parse_sandbox_list_dir_output(&raw_out, rel));
    }

    match status.code() {
        Some(3) => Err(WorkspaceOpError::InvalidPath(
            "target is not a directory".to_string(),
        )),
        Some(4) => Err(WorkspaceOpError::NotFound(
            "directory not found".to_string(),
        )),
        _ => {
            let stderr_text = String::from_utf8_lossy(&raw_err);
            let detail = stderr_text.trim();
            Err(WorkspaceOpError::Io(if detail.is_empty() {
                format!("workspace directory list exited with {status}")
            } else {
                format!("workspace directory list failed: {detail}")
            }))
        }
    }
}

fn list_workspace_dir_in_process(
    agent_root: &Path,
    rel: &WorkspaceRelPath,
    sort_order: krewos_web::workspace::WorkspaceSortOrder,
) -> Result<Vec<RawWorkspaceEntry>, FsAccessAttemptError> {
    verify_dir_chain_checked(agent_root, rel.segments())?;
    let target_dir = rel.resolve_under(agent_root);
    let read_dir = fs::read_dir(&target_dir).map_err(|err| match err.kind() {
        std::io::ErrorKind::NotFound => FsAccessAttemptError::Op(WorkspaceOpError::NotFound(
            "directory not found".to_string(),
        )),
        std::io::ErrorKind::PermissionDenied => FsAccessAttemptError::PermissionDenied,
        _ => FsAccessAttemptError::Op(WorkspaceOpError::Io(err.to_string())),
    })?;

    let max_remaining_depth = WORKSPACE_MAX_DEPTH.saturating_sub(rel.segments().len() + 1);
    let mut recursive_budget = WORKSPACE_RECURSIVE_MTIME_TOTAL_MAX_VISITED;
    let mut entries = Vec::new();
    for item in read_dir.flatten() {
        let file_name = item.file_name();
        let Some(name_str) = file_name.to_str() else {
            continue;
        };
        if !is_safe_workspace_entry_name(name_str) {
            continue;
        }
        let entry_path = item.path();
        let Ok(meta) = fs::symlink_metadata(&entry_path) else {
            continue;
        };
        let ft = meta.file_type();
        let (kind, size) = if ft.is_symlink() {
            ("symlink", 0)
        } else if ft.is_dir() {
            ("dir", 0)
        } else if ft.is_file() {
            ("file", meta.len())
        } else {
            continue;
        };
        let rel_entry_path = if rel.is_root() {
            name_str.to_string()
        } else {
            format!("{}/{name_str}", rel.as_str())
        };
        let modified_dur = match sort_order {
            krewos_web::workspace::WorkspaceSortOrder::Alpha => metadata_modified_duration(&meta),
            krewos_web::workspace::WorkspaceSortOrder::Recent => entry_effective_modified_duration(
                &entry_path,
                name_str,
                &meta,
                max_remaining_depth,
                &mut recursive_budget,
            ),
        };
        entries.push(RawWorkspaceEntry {
            name: name_str.to_string(),
            path: rel_entry_path,
            kind,
            size,
            modified_dur,
            hidden: name_str.starts_with('.'),
        });
    }
    Ok(entries)
}

async fn list_workspace_directory(
    identity: SandboxIdentity,
    agent_root: PathBuf,
    rel: WorkspaceRelPath,
    sort_order: krewos_web::workspace::WorkspaceSortOrder,
) -> Result<Vec<RawWorkspaceEntry>, WorkspaceOpError> {
    let root_for_list = agent_root.clone();
    let rel_for_list = rel.clone();
    let attempt = tokio::task::spawn_blocking(move || {
        match identity {
            SandboxIdentity::SwitchTo { .. } => {
                crate::shell_exec::ensure_workspace_target_dir_sync(&root_for_list, identity)
                    .map_err(|err| {
                        FsAccessAttemptError::Op(WorkspaceOpError::Io(err.to_string()))
                    })?;
            }
            SandboxIdentity::Inherit => {
                fs::create_dir_all(&root_for_list).map_err(|err| {
                    FsAccessAttemptError::Op(WorkspaceOpError::Io(err.to_string()))
                })?;
            }
        }
        list_workspace_dir_in_process(&root_for_list, &rel_for_list, sort_order)
    })
    .await
    .map_err(|err| WorkspaceOpError::Io(err.to_string()))?;

    let mut entries = match attempt {
        Ok(list) => list,
        #[cfg(unix)]
        Err(FsAccessAttemptError::PermissionDenied) => match identity {
            SandboxIdentity::SwitchTo { uid, .. } => {
                run_workspace_sandbox_list_dir(&agent_root, &rel, uid).await?
            }
            SandboxIdentity::Inherit => {
                return Err(WorkspaceOpError::Io("permission denied".to_string()));
            }
        },
        #[cfg(not(unix))]
        Err(FsAccessAttemptError::PermissionDenied) => {
            return Err(WorkspaceOpError::Io("permission denied".to_string()));
        }
        Err(FsAccessAttemptError::Op(err)) => return Err(err),
    };

    entries.sort_by(|a, b| compare_workspace_entries(sort_order, a, b));
    Ok(entries)
}

fn workspace_entry_group_rank(is_dir: bool, hidden: bool) -> u8 {
    match (is_dir, hidden) {
        (true, false) => 0,
        (true, true) => 1,
        (false, false) => 2,
        (false, true) => 3,
    }
}

fn compare_workspace_entries(
    sort_order: krewos_web::workspace::WorkspaceSortOrder,
    a: &RawWorkspaceEntry,
    b: &RawWorkspaceEntry,
) -> std::cmp::Ordering {
    workspace_entry_group_rank(a.kind == "dir", a.hidden)
        .cmp(&workspace_entry_group_rank(b.kind == "dir", b.hidden))
        .then_with(|| match sort_order {
            krewos_web::workspace::WorkspaceSortOrder::Alpha => std::cmp::Ordering::Equal,
            krewos_web::workspace::WorkspaceSortOrder::Recent => {
                b.modified_dur.cmp(&a.modified_dur)
            }
        })
        .then_with(|| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
        })
        .then_with(|| a.name.cmp(&b.name))
}

#[allow(clippy::result_large_err)]
async fn validate_agent_exists(
    state: &RuntimeApiState,
    raw_agent_id: &str,
) -> Result<(AgentWorkdir, SandboxIdentity), Response> {
    let trimmed = raw_agent_id.trim();
    let Some(workdir) = AgentWorkdir::parse(trimmed) else {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid_agent_id",
            "invalid agent id",
        ));
    };
    let lookup_id = workdir.as_str().to_string();
    match state
        .call_store(move |store| store.get_agent(&lookup_id))
        .await
    {
        Ok(agent) => {
            let identity = state.workspace_sandbox_identity_for_agent_uid(Some(agent.sandbox_uid));
            Ok((workdir, identity))
        }
        Err(err) => Err(store_error_response(err)),
    }
}

/// `GET /api/agents/{agent_id}/workspace?path=<rel>&sort=alpha|recent`
pub async fn get_workspace(
    State(state): State<RuntimeApiState>,
    ApiPath(agent_id): ApiPath<String>,
    ApiQuery(query): ApiQuery<WorkspaceListQuery>,
) -> impl IntoResponse {
    let (workdir, identity) = match validate_agent_exists(&state, &agent_id).await {
        Ok(pair) => pair,
        Err(resp) => return resp,
    };
    let rel = match WorkspaceRelPath::parse(&query.path) {
        Ok(r) => r,
        Err(err) => return err.into_response(),
    };
    let sort_order = krewos_web::workspace::WorkspaceSortOrder::parse(query.sort.as_deref());
    let workspace_root = state.workspace_root().to_path_buf();
    let agent_root = match verify_workspace_and_agent_root(&workspace_root, &workdir) {
        Ok(r) => r,
        Err(err) => return err.into_response(),
    };

    let agent_id_str = workdir.as_str().to_string();
    match list_workspace_directory(identity, agent_root, rel.clone(), sort_order).await {
        Ok(raw_entries) => {
            let entries = raw_entries
                .into_iter()
                .map(|entry| WorkspaceEntryJson {
                    name: entry.name,
                    path: entry.path,
                    kind: entry.kind,
                    size: entry.size,
                    modified_at: entry.modified_dur.map(|d| d.as_secs().to_string()),
                    hidden: entry.hidden,
                })
                .collect();
            (
                StatusCode::OK,
                Json(WorkspaceListResponse {
                    agent_id: agent_id_str,
                    path: rel.as_str().to_string(),
                    parent_path: rel.parent_path_string(),
                    entries,
                }),
            )
                .into_response()
        }
        Err(err) => err.into_response(),
    }
}

fn is_markdown_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".md") || lower.ends_with(".markdown")
}

fn sanitize_disposition_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .filter(|c| c.is_ascii_graphic() && !matches!(c, '"' | '\\' | '/' | ';'))
        .collect();
    if cleaned.is_empty() {
        "download.bin".to_string()
    } else {
        cleaned
    }
}

pub(crate) fn secret_paths_from_resolved_secrets(
    secrets: &[crate::vault::ResolvedVaultSecret],
) -> std::collections::BTreeSet<String> {
    let mut secret_paths = std::collections::BTreeSet::new();
    for secret in secrets {
        if let Some(ref raw_target) = secret.target_path {
            if let Ok(parsed) = WorkspaceRelPath::parse(raw_target.trim())
                && !parsed.is_root()
            {
                secret_paths.insert(parsed.as_str().to_string());
            } else {
                let trimmed = raw_target.trim().trim_matches('/');
                if !trimmed.is_empty() {
                    secret_paths.insert(trimmed.to_string());
                }
            }
        }
    }
    secret_paths
}

async fn load_agent_vault_guard(
    state: &RuntimeApiState,
    agent_id: &str,
) -> Result<
    (
        crate::vault::VaultRedactor,
        std::collections::BTreeSet<String>,
    ),
    crate::store::StoreError,
> {
    if !state.has_sqlite_store() {
        return Ok((
            crate::vault::VaultRedactor::default(),
            std::collections::BTreeSet::new(),
        ));
    }
    let vault_agent = agent_id.to_string();
    let key = crate::vault::VaultKey::from_env();
    let secrets = state
        .call_store(move |store| store.resolve_vault_secrets_for_agent(&vault_agent, &key))
        .await?;
    let secret_paths = secret_paths_from_resolved_secrets(&secrets);
    let redactor = crate::vault::VaultRedactor::new(&secrets);
    Ok((redactor, secret_paths))
}

pub(crate) struct WorkspaceReadResult {
    pub(crate) bytes: Vec<u8>,
    pub(crate) total_size: u64,
    pub(crate) modified_at: Option<String>,
}

impl std::fmt::Debug for WorkspaceReadResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkspaceReadResult")
            .field("bytes_len", &self.bytes.len())
            .field("total_size", &self.total_size)
            .field("modified_at", &self.modified_at)
            .finish()
    }
}

fn open_workspace_regular_file_checked(
    path: &Path,
) -> Result<(fs::File, fs::Metadata), FsAccessAttemptError> {
    let sym_meta = fs::symlink_metadata(path).map_err(|err| match err.kind() {
        std::io::ErrorKind::NotFound => {
            FsAccessAttemptError::Op(WorkspaceOpError::NotFound("file not found".to_string()))
        }
        std::io::ErrorKind::PermissionDenied => FsAccessAttemptError::PermissionDenied,
        _ => FsAccessAttemptError::Op(WorkspaceOpError::Io(err.to_string())),
    })?;
    if sym_meta.file_type().is_symlink() || !sym_meta.file_type().is_file() {
        return Err(FsAccessAttemptError::Op(WorkspaceOpError::InvalidPath(
            "target is not a regular file".to_string(),
        )));
    }

    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use nix::libc;
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
    }
    let file = opts.open(path).map_err(|err| {
        #[cfg(unix)]
        if err.raw_os_error() == Some(nix::libc::ELOOP) {
            return FsAccessAttemptError::Op(WorkspaceOpError::InvalidPath(
                "target is not a regular file".to_string(),
            ));
        }
        match err.kind() {
            std::io::ErrorKind::NotFound => {
                FsAccessAttemptError::Op(WorkspaceOpError::NotFound("file not found".to_string()))
            }
            std::io::ErrorKind::PermissionDenied => FsAccessAttemptError::PermissionDenied,
            _ => FsAccessAttemptError::Op(WorkspaceOpError::Io(err.to_string())),
        }
    })?;
    let meta = file
        .metadata()
        .map_err(|err| FsAccessAttemptError::Op(WorkspaceOpError::Io(err.to_string())))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(FsAccessAttemptError::Op(WorkspaceOpError::InvalidPath(
            "target is not a regular file".to_string(),
        )));
    }
    Ok((file, meta))
}

pub(crate) fn open_workspace_regular_file(
    path: &Path,
) -> Result<(fs::File, fs::Metadata), WorkspaceOpError> {
    open_workspace_regular_file_checked(path).map_err(|err| match err {
        FsAccessAttemptError::PermissionDenied => {
            WorkspaceOpError::Io("permission denied".to_string())
        }
        FsAccessAttemptError::Op(op) => op,
    })
}

fn read_workspace_file_in_process(
    agent_root: &Path,
    rel: &WorkspaceRelPath,
    max_bytes: usize,
    enforce_max_size: bool,
) -> Result<WorkspaceReadResult, FsAccessAttemptError> {
    let parent_segs = &rel.segments()[..rel.segments().len() - 1];
    verify_dir_chain_checked(agent_root, parent_segs)?;
    let target_file = rel.resolve_under(agent_root);
    let (file, meta) = open_workspace_regular_file_checked(&target_file)?;
    let mut total_size = meta.len();
    if enforce_max_size && total_size > max_bytes as u64 {
        return Err(FsAccessAttemptError::Op(WorkspaceOpError::TooLarge(
            format!("file exceeds the {max_bytes} byte download limit"),
        )));
    }
    let initial_cap = usize::try_from(total_size.min(max_bytes as u64))
        .unwrap_or(0)
        .min(64 * 1024);
    let mut buf = Vec::with_capacity(initial_cap);
    file.take((max_bytes + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|err| FsAccessAttemptError::Op(WorkspaceOpError::Io(err.to_string())))?;
    if buf.len() > max_bytes {
        if enforce_max_size {
            return Err(FsAccessAttemptError::Op(WorkspaceOpError::TooLarge(
                format!("file exceeds the {max_bytes} byte download limit"),
            )));
        }
        buf.truncate(max_bytes);
        total_size = total_size.max((max_bytes + 1) as u64);
    }
    let modified_at = modified_unix_seconds_str(&meta);
    Ok(WorkspaceReadResult {
        bytes: buf,
        total_size,
        modified_at,
    })
}

fn read_workspace_file_inherit(
    agent_root: &Path,
    rel: &WorkspaceRelPath,
    max_bytes: usize,
    enforce_max_size: bool,
) -> Result<WorkspaceReadResult, WorkspaceOpError> {
    read_workspace_file_in_process(agent_root, rel, max_bytes, enforce_max_size).map_err(|err| {
        match err {
            FsAccessAttemptError::PermissionDenied => {
                WorkspaceOpError::Io("permission denied".to_string())
            }
            FsAccessAttemptError::Op(op) => op,
        }
    })
}

#[cfg(unix)]
async fn run_workspace_sandbox_read_file(
    agent_root: &Path,
    rel: &WorkspaceRelPath,
    max_bytes: usize,
    enforce_max_size: bool,
    uid: crate::shell_exec::SandboxUid,
) -> Result<WorkspaceReadResult, WorkspaceOpError> {
    use std::process::Stdio;
    use tokio::io::AsyncReadExt;

    let mut args = Vec::with_capacity(7 + rel.segments().len());
    args.push("-c".to_string());
    args.push(SCRIPT_READ_FILE.to_string());
    args.push(WORKSPACE_OP_ARGV0.to_string());
    args.push(agent_root.to_string_lossy().into_owned());
    args.push(max_bytes.to_string());
    args.push(max_bytes.saturating_add(1).to_string());
    args.push(if enforce_max_size { "1" } else { "0" }.to_string());
    for seg in rel.segments() {
        args.push(seg.clone());
    }

    let mut command = tokio::process::Command::new(BASH_PROGRAM);
    command
        .args(&args)
        .env_clear()
        .env("PATH", WORKSPACE_OP_PATH)
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .process_group(0)
        // Run strictly as <agent_uid>:<agent_uid> (never uid 0 and never shared group 10002).
        .gid(uid.get())
        .uid(uid.get());

    let mut child = command
        .spawn()
        .map_err(|err| WorkspaceOpError::Io(err.to_string()))?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let io_fut = async {
        let mut raw_out = Vec::new();
        let mut raw_err = Vec::new();
        let out_fut = async {
            if let Some(out) = stdout {
                out.take(max_bytes.saturating_add(128) as u64)
                    .read_to_end(&mut raw_out)
                    .await
            } else {
                Ok(0)
            }
        };
        let err_fut = async {
            if let Some(err) = stderr {
                err.take(4096).read_to_end(&mut raw_err).await
            } else {
                Ok(0)
            }
        };
        let (out_res, err_res, wait_res) = tokio::join!(out_fut, err_fut, child.wait());
        out_res.map_err(|err| WorkspaceOpError::Io(err.to_string()))?;
        let _ = err_res;
        let status = wait_res.map_err(|err| WorkspaceOpError::Io(err.to_string()))?;
        Ok::<(std::process::ExitStatus, Vec<u8>, Vec<u8>), WorkspaceOpError>((
            status, raw_out, raw_err,
        ))
    };

    let (status, mut raw_out, raw_err) = tokio::time::timeout(WORKSPACE_SANDBOX_OP_TIMEOUT, io_fut)
        .await
        .map_err(|_| WorkspaceOpError::Io("workspace sandbox operation timed out".to_string()))??;

    if status.success() {
        let nl_idx = raw_out
            .iter()
            .position(|&b| b == b'\n')
            .ok_or_else(|| WorkspaceOpError::Io("malformed sandbox read header".to_string()))?;
        let header_str = std::str::from_utf8(&raw_out[..nl_idx]).map_err(|_| {
            WorkspaceOpError::Io("invalid UTF-8 in sandbox read header".to_string())
        })?;
        let mut parts = header_str.split_whitespace();
        let size_str = parts.next().ok_or_else(|| {
            WorkspaceOpError::Io("missing file size in sandbox header".to_string())
        })?;
        let mut total_size: u64 = size_str
            .parse()
            .map_err(|_| WorkspaceOpError::Io("invalid file size in sandbox header".to_string()))?;
        let modified_at = parts
            .next()
            .and_then(|s| s.parse::<u64>().ok())
            .map(|v| v.to_string());
        raw_out.drain(..=nl_idx);

        if enforce_max_size && (total_size > max_bytes as u64 || raw_out.len() > max_bytes) {
            return Err(WorkspaceOpError::TooLarge(format!(
                "file exceeds the {max_bytes} byte download limit"
            )));
        }
        if !enforce_max_size && raw_out.len() > max_bytes {
            raw_out.truncate(max_bytes);
            total_size = total_size.max((max_bytes + 1) as u64);
        }
        return Ok(WorkspaceReadResult {
            bytes: raw_out,
            total_size,
            modified_at,
        });
    }

    match status.code() {
        Some(3) => Err(WorkspaceOpError::InvalidPath(
            "target is not a regular file".to_string(),
        )),
        Some(4) => Err(WorkspaceOpError::NotFound("file not found".to_string())),
        Some(6) => Err(WorkspaceOpError::TooLarge(format!(
            "file exceeds the {max_bytes} byte download limit"
        ))),
        _ => {
            let stderr_text = String::from_utf8_lossy(&raw_err);
            let detail = stderr_text.trim();
            Err(WorkspaceOpError::Io(if detail.is_empty() {
                format!("workspace file read exited with {status}")
            } else {
                format!("workspace file read failed: {detail}")
            }))
        }
    }
}

pub(crate) async fn read_workspace_file_bounded(
    identity: SandboxIdentity,
    agent_root: PathBuf,
    rel: WorkspaceRelPath,
    max_bytes: usize,
    enforce_max_size: bool,
) -> Result<WorkspaceReadResult, WorkspaceOpError> {
    match identity {
        #[cfg(unix)]
        SandboxIdentity::SwitchTo { uid, gid } => {
            if gid.get() != uid.get() {
                let root_for_fast = agent_root.clone();
                let rel_for_fast = rel.clone();
                let fast_attempt = tokio::task::spawn_blocking(move || {
                    crate::shell_exec::ensure_workspace_target_dir_sync(&root_for_fast, identity)
                        .map_err(|err| {
                        FsAccessAttemptError::Op(WorkspaceOpError::Io(err.to_string()))
                    })?;
                    read_workspace_file_in_process(
                        &root_for_fast,
                        &rel_for_fast,
                        max_bytes,
                        enforce_max_size,
                    )
                })
                .await
                .map_err(|err| WorkspaceOpError::Io(err.to_string()))?;
                match fast_attempt {
                    Ok(result) => return Ok(result),
                    Err(FsAccessAttemptError::PermissionDenied) => {}
                    Err(FsAccessAttemptError::Op(err)) => return Err(err),
                }
            }
            run_workspace_sandbox_read_file(&agent_root, &rel, max_bytes, enforce_max_size, uid)
                .await
        }
        #[cfg(not(unix))]
        SandboxIdentity::SwitchTo { .. } => Err(WorkspaceOpError::Io(
            "SwitchTo workspace sandbox is only supported on Unix".to_string(),
        )),
        SandboxIdentity::Inherit => tokio::task::spawn_blocking(move || {
            read_workspace_file_inherit(&agent_root, &rel, max_bytes, enforce_max_size)
        })
        .await
        .map_err(|err| WorkspaceOpError::Io(err.to_string()))?,
    }
}

/// Treat files containing NUL bytes as binary; otherwise decode UTF-8 (or truncated UTF-8 prefix)
/// and scrub with `redactor`.
fn decode_redacted_preview_text(
    buf: &[u8],
    truncated: bool,
    redactor: &crate::vault::VaultRedactor,
) -> Option<String> {
    if buf.contains(&0) {
        return None;
    }
    let text = match std::str::from_utf8(buf) {
        Ok(s) => s.to_string(),
        Err(err) if truncated && err.valid_up_to() > 0 => {
            std::str::from_utf8(&buf[..err.valid_up_to()])
                .ok()
                .map(str::to_string)?
        }
        Err(_) => return None,
    };
    Some(if redactor.is_empty() {
        text
    } else {
        redactor.redact_text(&text)
    })
}

/// `GET /api/agents/{agent_id}/workspace/file?path=<rel>&download=1&inline=1`
pub async fn get_workspace_file(
    State(state): State<RuntimeApiState>,
    ApiPath(agent_id): ApiPath<String>,
    ApiQuery(query): ApiQuery<WorkspaceFileQuery>,
) -> impl IntoResponse {
    let (workdir, identity) = match validate_agent_exists(&state, &agent_id).await {
        Ok(pair) => pair,
        Err(resp) => return resp,
    };
    let rel = match WorkspaceRelPath::parse(&query.path) {
        Ok(r) if !r.is_root() => r,
        Ok(_) => {
            return WorkspaceOpError::InvalidPath("file path cannot be empty".to_string())
                .into_response();
        }
        Err(err) => return err.into_response(),
    };
    let workspace_root = state.workspace_root().to_path_buf();
    let agent_root = match verify_workspace_and_agent_root(&workspace_root, &workdir) {
        Ok(r) => r,
        Err(err) => return err.into_response(),
    };
    let want_download = matches!(query.download.as_deref(), Some("1" | "true"));
    let want_inline = matches!(query.inline.as_deref(), Some("1" | "true"));
    let agent_id_str = workdir.as_str().to_string();

    let (redactor, secret_paths) = match load_agent_vault_guard(&state, &agent_id_str).await {
        Ok(pair) => pair,
        Err(err) => return store_error_response(err),
    };
    let is_secret_file = secret_paths.contains(rel.as_str());

    if want_download || want_inline {
        if is_secret_file {
            return WorkspaceOpError::Forbidden(
                "raw download of Vault materialized secret files is forbidden".to_string(),
            )
            .into_response();
        }

        let file_name = rel.file_name().unwrap_or("file").to_string();
        let read_res = read_workspace_file_bounded(
            identity,
            agent_root,
            rel,
            WORKSPACE_DOWNLOAD_MAX_BYTES,
            true,
        )
        .await;
        let bytes = match read_res {
            Ok(out) => out.bytes,
            Err(err) => return err.into_response(),
        };

        if want_inline {
            let Some(mime) = sniff_image_mime(&bytes) else {
                return WorkspaceOpError::InvalidPath(
                    "inline preview is only supported for safe raster images".to_string(),
                )
                .into_response();
            };
            let mut resp = Response::new(Body::from(bytes));
            *resp.status_mut() = StatusCode::OK;
            let headers = resp.headers_mut();
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
            headers.insert(
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            );
            headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            return resp;
        }

        let safe_name = sanitize_disposition_filename(&file_name);
        let disposition = format!("attachment; filename=\"{safe_name}\"");
        let mut resp = Response::new(Body::from(bytes));
        *resp.status_mut() = StatusCode::OK;
        let headers = resp.headers_mut();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/octet-stream"),
        );
        if let Ok(val) = HeaderValue::from_str(&disposition) {
            headers.insert(header::CONTENT_DISPOSITION, val);
        }
        headers.insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return resp;
    }

    let file_name = rel.file_name().unwrap_or("file").to_string();
    let rel_str = rel.as_str().to_string();
    let read_res = read_workspace_file_bounded(
        identity,
        agent_root,
        rel,
        WORKSPACE_PREVIEW_MAX_BYTES,
        false,
    )
    .await;
    let WorkspaceReadResult {
        bytes: buf,
        total_size,
        modified_at,
    } = match read_res {
        Ok(out) => out,
        Err(err) => return err.into_response(),
    };

    let encoded_path = query_escape(&rel_str);
    let encoded_agent = query_escape(&agent_id_str);
    let download_path =
        format!("/api/agents/{encoded_agent}/workspace/file?path={encoded_path}&download=1");
    let truncated = total_size > WORKSPACE_PREVIEW_MAX_BYTES as u64;

    if !is_secret_file && sniff_image_mime(&buf).is_some() {
        let inline_path = Some(format!(
            "/api/agents/{encoded_agent}/workspace/file?path={encoded_path}&inline=1"
        ));
        return (
            StatusCode::OK,
            Json(WorkspaceFilePreviewResponse {
                agent_id: agent_id_str,
                name: file_name,
                path: rel_str,
                size: total_size,
                modified_at,
                preview_kind: "image",
                content: None,
                truncated: false,
                download_path,
                inline_path,
            }),
        )
            .into_response();
    }

    let (preview_kind, content) = match decode_redacted_preview_text(&buf, truncated, &redactor) {
        Some(scrubbed) => {
            let kind = if is_markdown_filename(&file_name) {
                "markdown"
            } else {
                "text"
            };
            (kind, Some(scrubbed))
        }
        None => ("binary", None),
    };

    (
        StatusCode::OK,
        Json(WorkspaceFilePreviewResponse {
            agent_id: agent_id_str,
            name: file_name,
            path: rel_str,
            size: total_size,
            modified_at,
            preview_kind,
            content,
            truncated,
            download_path,
            inline_path: None,
        }),
    )
        .into_response()
}

/// `POST /api/agents/{agent_id}/workspace/file?path=<rel>`
pub async fn post_workspace_file(
    State(state): State<RuntimeApiState>,
    ApiPath(agent_id): ApiPath<String>,
    ApiQuery(query): ApiQuery<WorkspaceListQuery>,
    body: Result<Bytes, BytesRejection>,
) -> impl IntoResponse {
    let bytes = match body {
        Ok(b) => b,
        Err(_) => {
            return api_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "file_too_large",
                format!("file exceeds the {WORKSPACE_UPLOAD_MAX_BYTES} byte upload limit"),
            );
        }
    };
    if bytes.len() > WORKSPACE_UPLOAD_MAX_BYTES {
        return api_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "file_too_large",
            format!("file exceeds the {WORKSPACE_UPLOAD_MAX_BYTES} byte upload limit"),
        );
    }

    let (workdir, identity) = match validate_agent_exists(&state, &agent_id).await {
        Ok(pair) => pair,
        Err(resp) => return resp,
    };
    let rel = match WorkspaceRelPath::parse(&query.path) {
        Ok(r) if !r.is_root() => r,
        Ok(_) => {
            return WorkspaceOpError::InvalidPath("file path cannot be empty".to_string())
                .into_response();
        }
        Err(err) => return err.into_response(),
    };
    let workspace_root = state.workspace_root().to_path_buf();
    let agent_root = match verify_workspace_and_agent_root(&workspace_root, &workdir) {
        Ok(r) => r,
        Err(err) => return err.into_response(),
    };
    let parent_dir = rel.parent_under(&agent_root);
    let target_file = rel.resolve_under(&agent_root);

    let existed = fs::symlink_metadata(&target_file).ok();
    if let Some(ref meta) = existed {
        if meta.file_type().is_symlink() {
            return WorkspaceOpError::InvalidPath("cannot overwrite a symbolic link".to_string())
                .into_response();
        }
        if meta.file_type().is_dir() {
            return WorkspaceOpError::IsADirectory(
                "a directory with that name already exists".to_string(),
            )
            .into_response();
        }
    }
    let overwritten = existed.is_some();
    let size = bytes.len();
    let file_name = rel.file_name().unwrap_or("file").to_string();
    let rel_str = rel.as_str().to_string();
    let agent_id_str = workdir.as_str().to_string();

    match identity {
        SandboxIdentity::SwitchTo { .. } => {
            let parent_segs = &rel.segments()[..rel.segments().len() - 1];
            if !parent_segs.is_empty()
                && let Err(err) = verify_dir_chain(&agent_root, parent_segs)
            {
                return err.into_response();
            }
            let spec = WorkspaceSandboxSpec::build(
                identity,
                WorkspaceSandboxOp::UploadFile {
                    agent_root: &agent_root,
                    parent_dir: &parent_dir,
                    target_file: &target_file,
                },
            );
            if let Err(err) = run_workspace_sandbox_spec(&spec, Some(&bytes)).await {
                return err.into_response();
            }
        }
        SandboxIdentity::Inherit => {
            let res = tokio::task::spawn_blocking(move || -> Result<(), WorkspaceOpError> {
                fs::create_dir_all(&agent_root)
                    .map_err(|err| WorkspaceOpError::Io(err.to_string()))?;
                let parent_segs = &rel.segments()[..rel.segments().len() - 1];
                verify_dir_chain(&agent_root, parent_segs)?;

                let mut nonce = [0u8; 16];
                getrandom::getrandom(&mut nonce)
                    .map_err(|err| WorkspaceOpError::Io(format!("csprng unavailable: {err}")))?;
                let hex_nonce: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
                let tmp_path = parent_dir.join(format!(".krewos-upload-{hex_nonce}.tmp"));
                {
                    let mut tmp_file = fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&tmp_path)
                        .map_err(|err| WorkspaceOpError::Io(err.to_string()))?;
                    tmp_file
                        .write_all(&bytes)
                        .and_then(|_| tmp_file.sync_all())
                        .map_err(|err| {
                            let _ = fs::remove_file(&tmp_path);
                            WorkspaceOpError::Io(err.to_string())
                        })?;
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o644));
                }
                fs::rename(&tmp_path, &target_file).map_err(|err| {
                    let _ = fs::remove_file(&tmp_path);
                    WorkspaceOpError::Io(err.to_string())
                })?;
                Ok(())
            })
            .await;

            match res {
                Ok(Ok(())) => {}
                Ok(Err(err)) => return err.into_response(),
                Err(err) => return WorkspaceOpError::Io(err.to_string()).into_response(),
            }
        }
    }

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "agent_id": agent_id_str,
            "name": file_name,
            "path": rel_str,
            "size": size,
            "overwritten": overwritten,
        })),
    )
        .into_response()
}

/// `POST /api/agents/{agent_id}/workspace/mkdir`
pub async fn post_workspace_mkdir(
    State(state): State<RuntimeApiState>,
    ApiPath(agent_id): ApiPath<String>,
    body: Bytes,
) -> impl IntoResponse {
    let parsed: WorkspaceMkdirBody = match parse_json_body(&body) {
        Ok(b) => b,
        Err(resp) => return *resp,
    };
    let (workdir, identity) = match validate_agent_exists(&state, &agent_id).await {
        Ok(pair) => pair,
        Err(resp) => return resp,
    };
    let rel = match WorkspaceRelPath::parse(&parsed.path) {
        Ok(r) if !r.is_root() => r,
        Ok(_) => {
            return WorkspaceOpError::InvalidPath("directory path cannot be empty".to_string())
                .into_response();
        }
        Err(err) => return err.into_response(),
    };
    let workspace_root = state.workspace_root().to_path_buf();
    let agent_root = match verify_workspace_and_agent_root(&workspace_root, &workdir) {
        Ok(r) => r,
        Err(err) => return err.into_response(),
    };
    let parent_dir = rel.parent_under(&agent_root);
    let target_dir = rel.resolve_under(&agent_root);

    if fs::symlink_metadata(&target_dir).is_ok() {
        return WorkspaceOpError::AlreadyExists(
            "an entry with that name already exists".to_string(),
        )
        .into_response();
    }

    let dir_name = rel.file_name().unwrap_or("dir").to_string();
    let rel_str = rel.as_str().to_string();
    let agent_id_str = workdir.as_str().to_string();

    match identity {
        SandboxIdentity::SwitchTo { .. } => {
            let parent_segs = &rel.segments()[..rel.segments().len() - 1];
            if !parent_segs.is_empty()
                && let Err(err) = verify_dir_chain(&agent_root, parent_segs)
            {
                return err.into_response();
            }
            let spec = WorkspaceSandboxSpec::build(
                identity,
                WorkspaceSandboxOp::Mkdir {
                    agent_root: &agent_root,
                    parent_dir: &parent_dir,
                    target_dir: &target_dir,
                },
            );
            if let Err(err) = run_workspace_sandbox_spec(&spec, None).await {
                return err.into_response();
            }
        }
        SandboxIdentity::Inherit => {
            let res = tokio::task::spawn_blocking(move || -> Result<(), WorkspaceOpError> {
                fs::create_dir_all(&agent_root)
                    .map_err(|err| WorkspaceOpError::Io(err.to_string()))?;
                let parent_segs = &rel.segments()[..rel.segments().len() - 1];
                verify_dir_chain(&agent_root, parent_segs)?;
                match fs::create_dir(&target_dir) {
                    Ok(()) => {
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::PermissionsExt;
                            let _ =
                                fs::set_permissions(&target_dir, fs::Permissions::from_mode(0o755));
                        }
                        Ok(())
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                        Err(WorkspaceOpError::AlreadyExists(
                            "an entry with that name already exists".to_string(),
                        ))
                    }
                    Err(err) => Err(WorkspaceOpError::Io(err.to_string())),
                }
            })
            .await;

            match res {
                Ok(Ok(())) => {}
                Ok(Err(err)) => return err.into_response(),
                Err(err) => return WorkspaceOpError::Io(err.to_string()).into_response(),
            }
        }
    }

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "agent_id": agent_id_str,
            "name": dir_name,
            "path": rel_str,
        })),
    )
        .into_response()
}

/// `DELETE /api/agents/{agent_id}/workspace/entry?path=<rel>`
pub async fn delete_workspace_entry(
    State(state): State<RuntimeApiState>,
    ApiPath(agent_id): ApiPath<String>,
    ApiQuery(query): ApiQuery<WorkspaceListQuery>,
) -> impl IntoResponse {
    let (workdir, identity) = match validate_agent_exists(&state, &agent_id).await {
        Ok(pair) => pair,
        Err(resp) => return resp,
    };
    let rel = match WorkspaceRelPath::parse(&query.path) {
        Ok(r) if !r.is_root() => r,
        Ok(_) => {
            return WorkspaceOpError::InvalidPath(
                "cannot delete the root of an agent workspace".to_string(),
            )
            .into_response();
        }
        Err(err) => return err.into_response(),
    };
    let workspace_root = state.workspace_root().to_path_buf();
    let agent_root = match verify_workspace_and_agent_root(&workspace_root, &workdir) {
        Ok(r) => r,
        Err(err) => return err.into_response(),
    };
    let parent_dir = rel.parent_under(&agent_root);
    let target_entry = rel.resolve_under(&agent_root);

    let rel_str = rel.as_str().to_string();
    let agent_id_str = workdir.as_str().to_string();

    match identity {
        SandboxIdentity::SwitchTo { .. } => {
            let parent_segs = &rel.segments()[..rel.segments().len() - 1];
            if let Err(err) = verify_dir_chain(&agent_root, parent_segs) {
                return err.into_response();
            }
            if fs::symlink_metadata(&target_entry).is_err() {
                return WorkspaceOpError::NotFound("entry not found".to_string()).into_response();
            }
            let spec = WorkspaceSandboxSpec::build(
                identity,
                WorkspaceSandboxOp::DeleteEntry {
                    agent_root: &agent_root,
                    parent_dir: &parent_dir,
                    target_entry: &target_entry,
                },
            );
            if let Err(err) = run_workspace_sandbox_spec(&spec, None).await {
                return err.into_response();
            }
        }
        SandboxIdentity::Inherit => {
            let res = tokio::task::spawn_blocking(move || -> Result<(), WorkspaceOpError> {
                let parent_segs = &rel.segments()[..rel.segments().len() - 1];
                verify_dir_chain(&agent_root, parent_segs)?;
                let meta = fs::symlink_metadata(&target_entry).map_err(|err| {
                    if err.kind() == std::io::ErrorKind::NotFound {
                        WorkspaceOpError::NotFound("entry not found".to_string())
                    } else {
                        WorkspaceOpError::Io(err.to_string())
                    }
                })?;
                let ft = meta.file_type();
                if ft.is_symlink() {
                    if fs::remove_file(&target_entry).is_err() {
                        fs::remove_dir(&target_entry)
                            .map_err(|err| WorkspaceOpError::Io(err.to_string()))?;
                    }
                } else if ft.is_dir() {
                    fs::remove_dir_all(&target_entry)
                        .map_err(|err| WorkspaceOpError::Io(err.to_string()))?;
                } else {
                    fs::remove_file(&target_entry)
                        .map_err(|err| WorkspaceOpError::Io(err.to_string()))?;
                }
                Ok(())
            })
            .await;

            match res {
                Ok(Ok(())) => {}
                Ok(Err(err)) => return err.into_response(),
                Err(err) => return WorkspaceOpError::Io(err.to_string()).into_response(),
            }
        }
    }

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "agent_id": agent_id_str,
            "path": rel_str,
            "deleted": true,
        })),
    )
        .into_response()
}

/// Build the [`krewos_web::workspace::WorkspaceConsoleModel`] for `GET /ui/workspace`.
pub async fn load_workspace_console_model(
    state: &RuntimeApiState,
    selected_agent_id: &str,
    raw_dir: &str,
    raw_file: Option<&str>,
    show_hidden: bool,
    sort_order: krewos_web::workspace::WorkspaceSortOrder,
    notice: Option<String>,
) -> krewos_web::workspace::WorkspaceConsoleModel {
    use krewos_web::workspace::{
        WorkspaceConsoleModel, WorkspaceEntryView, WorkspacePreviewBody, WorkspacePreviewView,
        format_workspace_bytes, format_workspace_timestamp,
    };

    let mut base = WorkspaceConsoleModel {
        selected_agent_id: selected_agent_id.to_string(),
        current_path: String::new(),
        parent_path: None,
        show_hidden,
        sort_order,
        entries: Vec::new(),
        selected_file: None,
        preview: None,
        notice,
    };

    let Some(workdir) = AgentWorkdir::parse(selected_agent_id.trim()) else {
        return base;
    };
    let dir_rel = WorkspaceRelPath::parse(raw_dir).unwrap_or_else(|_| WorkspaceRelPath {
        normalized: String::new(),
        segments: Vec::new(),
    });
    let file_rel = raw_file
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| WorkspaceRelPath::parse(s).ok())
        .filter(|r| !r.is_root());

    let workspace_root = state.workspace_root().to_path_buf();
    let Ok(agent_root) = verify_workspace_and_agent_root(&workspace_root, &workdir) else {
        return base;
    };
    let agent_uid = state.agent_sandbox_uid(workdir.as_str()).await;
    let identity = state.workspace_sandbox_identity_for_agent_uid(agent_uid);

    let agent_id_str = workdir.as_str().to_string();
    let mut prebuilt_selected_file = None;
    let mut prebuilt_preview = None;
    let mut vault_guard_notice = None;
    if let Some(f_rel) = file_rel {
        match load_agent_vault_guard(state, &agent_id_str).await {
            Ok((redactor, secret_paths)) => {
                let is_secret_file = secret_paths.contains(f_rel.as_str());
                let file_name = f_rel.file_name().unwrap_or("file").to_string();
                let rel_str = f_rel.as_str().to_string();
                if let Ok(WorkspaceReadResult {
                    bytes: buf,
                    total_size,
                    modified_at,
                }) = read_workspace_file_bounded(
                    identity,
                    agent_root.clone(),
                    f_rel,
                    WORKSPACE_PREVIEW_MAX_BYTES,
                    false,
                )
                .await
                {
                    let modified_label = modified_at
                        .map(|s| format_workspace_timestamp(&s))
                        .unwrap_or_default();
                    let download_href =
                        krewos_web::workspace::workspace_download_href(&agent_id_str, &rel_str);
                    let truncated = total_size > WORKSPACE_PREVIEW_MAX_BYTES as u64;
                    let (copy_text, body) = if !is_secret_file && sniff_image_mime(&buf).is_some() {
                        (
                            None,
                            WorkspacePreviewBody::Image {
                                inline_href: krewos_web::workspace::workspace_inline_href(
                                    &agent_id_str,
                                    &rel_str,
                                ),
                            },
                        )
                    } else {
                        match decode_redacted_preview_text(&buf, truncated, &redactor) {
                            Some(txt) => {
                                let b = if is_markdown_filename(&file_name) {
                                    WorkspacePreviewBody::Markdown(txt.clone())
                                } else {
                                    WorkspacePreviewBody::Text(txt.clone())
                                };
                                (Some(txt), b)
                            }
                            None => (None, WorkspacePreviewBody::Binary),
                        }
                    };
                    prebuilt_selected_file = Some(rel_str.clone());
                    prebuilt_preview = Some(WorkspacePreviewView {
                        name: file_name,
                        path: rel_str,
                        size_label: format_workspace_bytes(total_size),
                        modified_label,
                        truncated,
                        download_href,
                        copy_text,
                        body,
                    });
                }
            }
            Err(_) => {
                vault_guard_notice =
                    Some("File preview unavailable while Vault store is unavailable.".to_string());
            }
        }
    }

    let (effective_dir, raw_entries) =
        match list_workspace_directory(identity, agent_root.clone(), dir_rel.clone(), sort_order)
            .await
        {
            Ok(list) => (dir_rel, list),
            Err(_) if !dir_rel.is_root() => {
                let root_rel = WorkspaceRelPath {
                    normalized: String::new(),
                    segments: Vec::new(),
                };
                let list =
                    list_workspace_directory(identity, agent_root, root_rel.clone(), sort_order)
                        .await
                        .unwrap_or_default();
                (root_rel, list)
            }
            Err(_) => (dir_rel, Vec::new()),
        };

    let entries: Vec<WorkspaceEntryView> = raw_entries
        .into_iter()
        .map(|entry| {
            let modified_label = entry
                .modified_dur
                .map(|d| format_workspace_timestamp(&d.as_secs().to_string()))
                .unwrap_or_default();
            WorkspaceEntryView {
                name: entry.name,
                path: entry.path,
                kind: entry.kind.to_string(),
                size_label: format_workspace_bytes(entry.size),
                modified_label,
                hidden: entry.hidden,
            }
        })
        .collect();

    base.current_path = effective_dir.as_str().to_string();
    base.parent_path = effective_dir.parent_path_string();
    base.entries = entries;
    base.selected_file = prebuilt_selected_file;
    base.preview = prebuilt_preview;
    if let Some(notice) = vault_guard_notice {
        base.notice = Some(notice);
    }
    base
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    use crate::store::SqliteStore;
    use crate::tool_bus::RuntimeEventBus;
    use crate::vault::{VaultKey, VaultScope};

    #[tokio::test]
    async fn workspace_blocks_raw_download_of_vault_secret_file_and_fails_closed_on_corrupt_vault()
    {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = SqliteStore::open(":memory:").expect("sqlite");
        store.migrate().expect("migrate");
        let helios = store.create_agent("Helios").expect("helios");

        let scope = VaultScope::Agent(helios.id.clone());
        let secret_val = "aws_secret_access_key_ultra_sensitive_999";
        let ct = VaultKey::from_env()
            .encrypt(&scope, "AWS_SECRET", secret_val)
            .expect("encrypt");
        let (saved, _, _) = store
            .save_vault_secret(
                None,
                &scope,
                "AWS_SECRET",
                "AWS Secret",
                None,
                Some(".aws/credentials"),
                &ct,
                None,
            )
            .expect("save secret");

        let aws_dir = temp.path().join(&helios.id).join(".aws");
        fs::create_dir_all(&aws_dir).expect("mkdir .aws");
        fs::write(
            aws_dir.join("credentials"),
            format!("[default]\naws_secret_access_key = {secret_val}\n"),
        )
        .expect("write credentials");

        let state = RuntimeApiState::new(RuntimeEventBus::default())
            .with_workspace_root(temp.path())
            .with_attached_sqlite_store(store);
        let app = crate::store_api_test_router(state.clone());

        // 1. JSON preview succeeds with redacted content
        let preview_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!(
                        "/api/agents/{}/workspace/file?path=.aws/credentials",
                        helios.id
                    ))
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("resp");
        assert_eq!(preview_resp.status(), StatusCode::OK);
        let preview_bytes = preview_resp
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        let preview_str = String::from_utf8_lossy(&preview_bytes);
        assert!(!preview_str.contains(secret_val));
        assert!(preview_str.contains("[REDACTED:AWS_SECRET]"));

        // 2. Raw download=1 on materialized secret target_path must be rejected with 403 Forbidden
        let dl_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!(
                        "/api/agents/{}/workspace/file?path=.aws/credentials&download=1",
                        helios.id
                    ))
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("resp");
        assert_eq!(dl_resp.status(), StatusCode::FORBIDDEN);

        // 3. Corrupting Vault ciphertext must fail closed (500/503), never serving unredacted preview
        fs::write(
            temp.path().join(&helios.id).join("leak.txt"),
            format!("plain={secret_val}\n"),
        )
        .expect("write leak.txt");
        state
            .call_store({
                let id = saved.id.clone();
                let scope = scope.clone();
                move |s| {
                    s.save_vault_secret(
                        Some(&id),
                        &scope,
                        "AWS_SECRET",
                        "AWS Secret",
                        None,
                        Some(".aws/credentials"),
                        "v1:corrupted-not-valid-base64!!!",
                        None,
                    )
                    .map(|_| ())
                }
            })
            .await
            .expect("corrupt ciphertext");

        let leak_resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!(
                        "/api/agents/{}/workspace/file?path=leak.txt",
                        helios.id
                    ))
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("resp");
        assert!(
            leak_resp.status().is_server_error(),
            "corrupted vault must fail closed instead of leaking unredacted file preview, got {}",
            leak_resp.status()
        );
    }

    #[test]
    fn read_workspace_file_inherit_enforces_download_cap_and_truncates_preview() {
        let temp = tempfile::tempdir().expect("tempdir");
        let agent_root = temp.path().join("helios");
        fs::create_dir_all(&agent_root).expect("mkdir");
        fs::write(agent_root.join("big.bin"), vec![b'A'; 512]).expect("write");

        let rel = WorkspaceRelPath::parse("big.bin").expect("rel");
        let dl_err = read_workspace_file_inherit(&agent_root, &rel, 128, true)
            .expect_err("must reject file above download cap");
        assert!(matches!(dl_err, WorkspaceOpError::TooLarge(_)));

        let preview_ok = read_workspace_file_inherit(&agent_root, &rel, 128, false)
            .expect("preview should truncate cleanly");
        assert_eq!(preview_ok.bytes.len(), 128);
        assert_eq!(preview_ok.total_size, 512);
    }

    #[test]
    fn ensure_and_list_script_is_shallow_and_skips_compliant_entries() {
        let uid = crate::shell_exec::SandboxUid::new(20001).expect("uid");
        let gid = crate::shell_exec::SandboxGid::new(10002).expect("gid");
        let identity = SandboxIdentity::SwitchTo { uid, gid };
        let root = Path::new("/workspace/ash");
        let spec = WorkspaceSandboxSpec::build(
            identity,
            WorkspaceSandboxOp::EnsureAndList {
                agent_root: root,
                target_dir: root,
            },
        );
        let script = &spec.args[1];
        assert!(
            !script.contains("-maxdepth 32"),
            "EnsureAndList must not recursively walk 32 levels on every listing: {script}"
        );
        assert!(
            script.contains("-maxdepth 1"),
            "EnsureAndList must stay shallow (-maxdepth 1): {script}"
        );
        assert!(
            !script.contains("-perm /0077 -exec"),
            "EnsureAndList must not match already-compliant group-readable entries with bare `-perm /0077 -exec`: {script}"
        );
    }

    #[test]
    fn parse_sandbox_list_dir_output_parses_types_sizes_mtimes_and_filters_unsafe_names() {
        let raw = concat!(
            "d\t4096\t1795102784.6375256210\tflux\0",
            "f\t1860\t1795107045.3926139190\tAGENTS.md\0",
            "l\t12\t1795100000.0000000000\tlink.txt\0",
            "s\t0\t1795100000.0000000000\tsock\0",
            "f\t5\t1795100000.0000000000\tbad\nname\0",
            "f\t5\t1795100000.0000000000\t.hidden\0",
        )
        .as_bytes();
        let rel = WorkspaceRelPath::parse("sub").expect("rel");
        let parsed = parse_sandbox_list_dir_output(raw, &rel);
        let summary: Vec<_> = parsed
            .iter()
            .map(|e| {
                (
                    e.name.as_str(),
                    e.path.as_str(),
                    e.kind,
                    e.size,
                    e.modified_dur.map(|d| d.as_secs()),
                    e.hidden,
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                ("flux", "sub/flux", "dir", 0, Some(1_795_102_784), false),
                (
                    "AGENTS.md",
                    "sub/AGENTS.md",
                    "file",
                    1860,
                    Some(1_795_107_045),
                    false
                ),
                (
                    "link.txt",
                    "sub/link.txt",
                    "symlink",
                    0,
                    Some(1_795_100_000),
                    false
                ),
                (
                    ".hidden",
                    "sub/.hidden",
                    "file",
                    5,
                    Some(1_795_100_000),
                    true
                ),
            ]
        );
    }

    #[test]
    fn compare_workspace_entries_groups_four_categories_in_alpha_and_recent_sort() {
        use krewos_web::workspace::WorkspaceSortOrder;

        let make = |name: &str, kind: &'static str, hidden: bool, secs: u64| RawWorkspaceEntry {
            name: name.to_string(),
            path: name.to_string(),
            kind,
            size: 0,
            modified_dur: Some(Duration::from_secs(secs)),
            hidden,
        };

        let mut entries = [
            make(".z_link", "symlink", true, 900),
            make("a_link", "symlink", false, 200),
            make(".b_file", "file", true, 850),
            make("b_file", "file", false, 500),
            make(".b_dir", "dir", true, 999),
            make("b_dir", "dir", false, 400),
            make("a_dir", "dir", false, 100),
            make(".a_dir", "dir", true, 300),
        ];

        entries.sort_by(|a, b| compare_workspace_entries(WorkspaceSortOrder::Alpha, a, b));
        let alpha_names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            alpha_names,
            vec![
                "a_dir", "b_dir", ".a_dir", ".b_dir", "a_link", "b_file", ".b_file", ".z_link",
            ]
        );

        entries.sort_by(|a, b| compare_workspace_entries(WorkspaceSortOrder::Recent, a, b));
        let recent_names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            recent_names,
            vec![
                "b_dir", "a_dir", ".b_dir", ".a_dir", "b_file", "a_link", ".z_link", ".b_file",
            ]
        );
    }
}
