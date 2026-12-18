//! `shell_exec`: run an agent shell command as an unprivileged sandbox user.
//!
//! Security boundary inside the single KrewOS container: the runtime keeps secrets (env) and
//! data (`KREWOS_DATA_DIR`, root-only); agent commands run under a distinct non-zero UID with
//! a cleared environment, their own process group, rlimits, a wall-clock timeout, and capped
//! output. Disabled unless `KREWOS_SHELL_EXEC=1` (fail-closed).

use std::collections::VecDeque;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use thiserror::Error;

pub const SHELL_EXEC_TOOL_NAME: &str = "shell_exec";

/// Audit token recorded before a sandboxed command runs.
pub const SHELL_EXEC_AUDIT_TOKEN: &str = "audit-shell-exec";

/// Homebrew `bin` directory, as a macro so it can be spliced into `concat!` literals below.
macro_rules! homebrew_bin_dir {
    () => {
        "/home/linuxbrew/.linuxbrew/bin"
    };
}

/// Where `brew install` puts executables (appended after standard Debian system directories in [`SHELL_EXEC_PATH_DEFAULT`]).
pub const HOMEBREW_BIN_DIR: &str = homebrew_bin_dir!();

/// System hint so the model knows it can run commands in its sandbox workspace.
pub const SHELL_EXEC_TOOL_SYSTEM_HINT: &str = concat!(
    "You can run shell commands with the shell_exec tool. ",
    "Each call runs `bash -c` in your own persistent workspace directory as an unprivileged sandbox user, ",
    "with outbound network access and Homebrew (`brew install <formula>`) available. There is no sudo. ",
    "A complete Rust and C/C++ build toolchain is already pre-installed in `/usr/local/bin` and `/usr/bin` ",
    "(`rustc`, `cargo`, `clippy`, `rustfmt`, `rust-analyzer`, `rustup`, `cargo-binstall`, ",
    "`wasm32-unknown-unknown` target, `gcc`, `g++`, `mold`, `make`, `cmake`, `ninja`, `pkg-config`, ",
    "`protoc`, `libclang`, and standard `-dev` headers/libraries); use them directly without reinstalling ",
    "via `brew` (and use `rustup` or `cargo-binstall` when you need extra Rust targets or Cargo binaries in `$HOME/.cargo`). ",
    "Prefer Homebrew (`brew install <formula>`, or third-party taps via `brew tap <owner/repo>` and `brew trust <owner/repo>`) ",
    "as the primary way to install software so tools stay managed and shared. ",
    "Never use `apt-get`, `apt`, `dpkg`, or `sudo` (the root filesystem is read-only and there is no sudo). ",
    "If a tool or required version is not available via Homebrew, you may install it directly into your own workspace ",
    "(e.g. download a Linux release binary or archive into `$HOME/.local/bin` with `mkdir -p \"$HOME/.local/bin\"` and `chmod +x`, ",
    "or use user-local installers such as `uv tool` / `cargo-binstall` / `go install`); ",
    "never try to write into `/usr/local/bin` or other system paths. ",
    "Commands run in the same KrewOS container the user operates (not a separate machine): ",
    "whatever you install stays in that container. Homebrew executables live in `",
    homebrew_bin_dir!(),
    "` and workspace-local executables in `$HOME/.local/bin` and `$HOME/.cargo/bin` (all are on your `PATH`); ",
    "when telling the user how to run them from their own shell (e.g. `docker exec`), ",
    "give that full path. Only claim a command ran if you actually called shell_exec. ",
    "Commands are killed after a timeout and stdout/stderr are each truncated (keeping head and tail, default 16,000 chars per stream); ",
    "prefer short, non-interactive commands and filter verbose output upfront (e.g. `jq`, `--query`, `grep`, `head`/`tail`) ",
    "to avoid truncation and extra round-trips. ",
    "To create or update a personal workspace skill for `/<slug>`, write `.agents/skills/<slug>/SKILL.md` ",
    "(`slug` matching `[a-zA-Z0-9_-]{1,64}`) starting with mandatory YAML frontmatter ",
    "(`---\\nname: <slug>\\ndescription: <short summary>\\n---`) where `name` exactly equals `<slug>`, ",
    "followed by a non-empty Markdown body."
);

pub const KREWOS_SHELL_EXEC_ENV: &str = "KREWOS_SHELL_EXEC";
pub const KREWOS_SHELL_EXEC_UID_ENV: &str = "KREWOS_SHELL_EXEC_UID";
pub const KREWOS_SHELL_EXEC_GID_ENV: &str = "KREWOS_SHELL_EXEC_GID";
pub const KREWOS_SHELL_EXEC_WORKSPACE_ENV: &str = "KREWOS_SHELL_EXEC_WORKSPACE";
pub const KREWOS_SHELL_EXEC_PATH_ENV: &str = "KREWOS_SHELL_EXEC_PATH";
pub const KREWOS_SHELL_EXEC_TIMEOUT_SECS_ENV: &str = "KREWOS_SHELL_EXEC_TIMEOUT_SECS";
pub const KREWOS_SHELL_EXEC_OUTPUT_MAX_CHARS_ENV: &str = "KREWOS_SHELL_EXEC_OUTPUT_MAX_CHARS";
pub const KREWOS_SHELL_EXEC_NPROC_MAX_ENV: &str = "KREWOS_SHELL_EXEC_NPROC_MAX";
/// Per-invocation marker inherited by all sandbox descendants (timeout cleanup sweep).
pub const KREWOS_SHELL_EXEC_ID_ENV: &str = "KREWOS_SHELL_EXEC_ID";
/// Ephemeral capability token authorizing `/tmp/.krewos-brew.sock` requests for an approved `brew` command or operator PTY.
pub const KREWOS_BREW_PROXY_TOKEN_ENV: &str = "KREWOS_BREW_PROXY_TOKEN";
/// Dedicated UID/GID for the `linuxbrew` user (`10003:10003`) that owns `/home/linuxbrew`.
pub const KREWOS_BREW_UID_ENV: &str = "KREWOS_BREW_UID";
pub const KREWOS_BREW_GID_ENV: &str = "KREWOS_BREW_GID";
pub const DEFAULT_BREW_SANDBOX_UID: u32 = 10_003;
/// Local Unix domain socket used by the `/home/linuxbrew/.linuxbrew/bin/brew` wrapper (`krewos --brew-proxy`).
pub const BREW_PROXY_SOCKET_PATH: &str = "/tmp/.krewos-brew.sock";
/// Underlying Homebrew binary symlink in `HOMEBREW_PREFIX/bin` (`10003:10003` `linuxbrew`) so
/// Homebrew resolves `HOMEBREW_PREFIX=/home/linuxbrew/.linuxbrew` and pours pre-built bottles.
pub const REAL_HOMEBREW_BINARY: &str = "/home/linuxbrew/.linuxbrew/bin/.brew-real";
pub const LINUXBREW_HOME_DIR: &str = "/home/linuxbrew";
pub const LINUXBREW_CACHE_DIR: &str = "/home/linuxbrew/.cache";

pub const SHELL_EXEC_WORKSPACE_DEFAULT: &str = "/workspace";
/// Debian and `/usr/local` SDK directories first, followed by Homebrew so shared formulae can never
/// hijack core system or Rust/C++ toolchain binaries across agent sandboxes.
pub const SHELL_EXEC_PATH_DEFAULT: &str = concat!(
    "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:",
    homebrew_bin_dir!(),
    ":/home/linuxbrew/.linuxbrew/sbin"
);
pub const SHELL_EXEC_TIMEOUT_SECS_DEFAULT: u64 = 600;
pub const SHELL_EXEC_TIMEOUT_SECS_MAX: u64 = 3600;
pub const SHELL_EXEC_OUTPUT_MAX_CHARS_DEFAULT: usize = 16_000;
pub const SHELL_EXEC_OUTPUT_MAX_CHARS_MIN: usize = 256;
pub const SHELL_EXEC_OUTPUT_MAX_CHARS_MAX: usize = 200_000;
/// Per-stream capture ceiling used when recording full out-of-context `tool_archives` entries.
pub const SHELL_EXEC_ARCHIVE_STREAM_MAX_CHARS: usize = 65_536;
pub const SHELL_EXEC_NPROC_MAX_DEFAULT: u32 = 2048;
pub const SHELL_EXEC_NPROC_MAX_LIMIT: u32 = 65_536;
/// Open files per sandboxed process.
pub const SHELL_EXEC_NOFILE_MAX: u32 = 4096;
/// Shared Homebrew download cache under [`ShellExecConfig::workspace_root`] (all agents).
pub const HOMEBREW_CACHE_DIR_NAME: &str = ".homebrew-cache";
/// Returned when a `brew` command could not acquire the app-level brew lock in time.
pub const BREW_LOCK_BUSY_MESSAGE: &str = "another brew command is running, retry later";
/// Maximum accepted `command` length (bytes).
pub const SHELL_EXEC_COMMAND_MAX_BYTES: usize = 64 * 1024;

/// Parent variables copied into the sandbox env (everything else is dropped, secrets included).
pub const SHELL_EXEC_PASSTHROUGH_ENV: &[&str] = &[
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "ALL_PROXY",
    "http_proxy",
    "https_proxy",
    "no_proxy",
    "all_proxy",
    "LANG",
    "LC_ALL",
    "TZ",
    // TLS / CA bundle hints (corporate proxies; not secrets).
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "CURL_CA_BUNDLE",
    // Optional Homebrew overrides (e.g. HOMEBREW_NO_INSTALL_FROM_API=1 if *.brew.sh is blocked).
    "HOMEBREW_NO_INSTALL_FROM_API",
    "HOMEBREW_NO_AUTO_UPDATE",
    "HOMEBREW_API_DOMAIN",
    "HOMEBREW_BOTTLE_DOMAIN",
    "HOMEBREW_ARTIFACT_DOMAIN",
    "HOMEBREW_CURL_RETRIES",
    // Container Rust / C toolchain hints (`mold` host linker wrapper & `bindgen` libclang dir).
    "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER",
    "CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER",
    "LIBCLANG_PATH",
];

/// Wrapper that applies per-UID rlimits before `bash` starts (util-linux).
const PRLIMIT_PROGRAM: &str = "prlimit";
const BASH_PROGRAM: &str = "/bin/bash";
/// `$HOME` is the agent workdir; the command arrives as `$1` and is never spliced into the script.
/// Directories are created here, as the sandbox UID: the runtime may be a capability-less root
/// that cannot write into the agent-owned workspace. An uncreatable shared Homebrew cache is
/// dropped so Homebrew falls back to its per-`$HOME` default.
const SANDBOX_BOOTSTRAP_SCRIPT: &str = r#"umask 0007; mkdir -p -- "$HOME" && { mkdir -p -- "$HOMEBREW_CACHE" 2>/dev/null || unset HOMEBREW_CACHE; } && cd -- "$HOME" && exec /bin/bash -c "$1""#;
/// `$0` for the bootstrap script.
const SANDBOX_ARGV0: &str = "shell_exec";
/// After the child exits, how long to wait for its pipes to drain.
const OUTPUT_DRAIN_GRACE: Duration = Duration::from_secs(2);

static BREW_COMMAND_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
#[cfg(unix)]
static BREW_PROXY_EXEC_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Serialize background Homebrew formula installs (e.g. `LspProvisioner`) with agent `brew` calls.
#[cfg(unix)]
pub(crate) async fn run_with_brew_locks<F, Fut, T>(timeout: Duration, f: F) -> Result<T, String>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<T, String>>,
{
    let deadline = tokio::time::Instant::now() + timeout;
    let _outer = tokio::time::timeout_at(deadline, BREW_COMMAND_LOCK.lock())
        .await
        .map_err(|_| BREW_LOCK_BUSY_MESSAGE.to_string())?;
    let _inner = tokio::time::timeout_at(deadline, BREW_PROXY_EXEC_LOCK.lock())
        .await
        .map_err(|_| BREW_LOCK_BUSY_MESSAGE.to_string())?;
    f().await
}

#[derive(Default)]
struct ActiveBrewLockOwner {
    exec_id: Option<String>,
    pgid: Option<u32>,
}

static ACTIVE_BREW_LOCK_OWNER: Mutex<ActiveBrewLockOwner> = Mutex::new(ActiveBrewLockOwner {
    exec_id: None,
    pgid: None,
});

struct ActiveBrewLockOwnerGuard;

impl ActiveBrewLockOwnerGuard {
    fn acquire(exec_id: &str) -> Self {
        if let Ok(mut owner) = ACTIVE_BREW_LOCK_OWNER.lock() {
            owner.exec_id = Some(exec_id.to_string());
            owner.pgid = None;
        }
        Self
    }
}

impl Drop for ActiveBrewLockOwnerGuard {
    fn drop(&mut self) {
        if let Ok(mut owner) = ACTIVE_BREW_LOCK_OWNER.lock() {
            owner.exec_id = None;
            owner.pgid = None;
        }
    }
}

fn set_active_brew_lock_pgid(exec_id: &str, pgid: Option<u32>) {
    if let Ok(mut owner) = ACTIVE_BREW_LOCK_OWNER.lock()
        && owner.exec_id.as_deref() == Some(exec_id)
    {
        owner.pgid = pgid;
    }
}

#[cfg(unix)]
fn caller_holds_brew_command_lock(
    req_exec_id: Option<&str>,
    peer_pid: Option<nix::libc::pid_t>,
) -> bool {
    let Ok(owner) = ACTIVE_BREW_LOCK_OWNER.lock() else {
        return false;
    };
    if let (Some(req_id), Some(active_id)) = (req_exec_id, owner.exec_id.as_deref())
        && !req_id.is_empty()
        && req_id == active_id
    {
        return true;
    }
    if let (Some(pid), Some(active_pgid)) = (peer_pid, owner.pgid)
        && pid > 0
    {
        // SAFETY: `getpgid` is a thread-safe kernel query on a positive process ID.
        let peer_pgid = unsafe { nix::libc::getpgid(pid) };
        if peer_pgid > 0 && (peer_pgid as u32) == active_pgid {
            return true;
        }
    }
    false
}

/// Non-root UID agent commands run as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SandboxUid(NonZeroU32);

impl SandboxUid {
    pub const DEFAULT_BREW: Self =
        Self(NonZeroU32::MIN.saturating_add(DEFAULT_BREW_SANDBOX_UID - 1));

    /// `None` for UID 0: the sandbox can never run as root.
    pub fn new(raw: u32) -> Option<Self> {
        NonZeroU32::new(raw).map(Self)
    }

    pub fn get(self) -> u32 {
        self.0.get()
    }
}

/// Non-root GID agent commands run as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SandboxGid(NonZeroU32);

impl SandboxGid {
    pub const DEFAULT_BREW: Self =
        Self(NonZeroU32::MIN.saturating_add(DEFAULT_BREW_SANDBOX_UID - 1));

    /// `None` for GID 0.
    pub fn new(raw: u32) -> Option<Self> {
        NonZeroU32::new(raw).map(Self)
    }

    pub fn get(self) -> u32 {
        self.0.get()
    }
}

/// Which identity the sandboxed child runs under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxIdentity {
    /// Drop to this UID/GID (runtime must be root in the container).
    SwitchTo { uid: SandboxUid, gid: SandboxGid },
    /// Keep the runtime identity: only allowed when the runtime itself is not root (dev, tests).
    Inherit,
}

/// Validated `shell_exec` settings (present only when the tool is enabled).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellExecConfig {
    identity: SandboxIdentity,
    workspace_gid: Option<SandboxGid>,
    workspace_root: PathBuf,
    path: String,
    timeout: Duration,
    output_max_chars: usize,
    nproc_max: Option<u32>,
    lsp_enabled: bool,
    lsp_manager: crate::lsp::SharedLspManager,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ShellExecConfigError {
    #[error("{var} must be a positive integer between {min} and {max} (got {value:?})")]
    OutOfRange {
        var: &'static str,
        value: String,
        min: u64,
        max: u64,
    },
    #[error("{var} must be a non-zero numeric id (got {value:?})")]
    InvalidId { var: &'static str, value: String },
    #[error(
        "{KREWOS_SHELL_EXEC_ENV}=1 while the runtime runs as root requires {KREWOS_SHELL_EXEC_UID_ENV} and {KREWOS_SHELL_EXEC_GID_ENV} (non-zero)"
    )]
    RootWithoutSandboxIdentity,
    #[error("{KREWOS_SHELL_EXEC_UID_ENV} and {KREWOS_SHELL_EXEC_GID_ENV} must be set together")]
    PartialSandboxIdentity,
    #[error("{KREWOS_SHELL_EXEC_WORKSPACE_ENV} must be an absolute path (got {0:?})")]
    RelativeWorkspace(String),
    #[error("{KREWOS_SHELL_EXEC_ENV} must be 0 or 1 (got {0:?})")]
    InvalidToggle(String),
    #[error("{0}")]
    InvalidLspToggle(String),
}

impl ShellExecConfig {
    /// Defaults with an explicit identity and workspace (tests and embedding).
    pub fn new(identity: SandboxIdentity, workspace_root: impl Into<PathBuf>) -> Self {
        let workspace_gid = match identity {
            SandboxIdentity::SwitchTo { gid, .. } => Some(gid),
            SandboxIdentity::Inherit => None,
        };
        Self {
            identity,
            workspace_gid,
            workspace_root: workspace_root.into(),
            path: SHELL_EXEC_PATH_DEFAULT.to_string(),
            timeout: Duration::from_secs(SHELL_EXEC_TIMEOUT_SECS_DEFAULT),
            output_max_chars: SHELL_EXEC_OUTPUT_MAX_CHARS_DEFAULT,
            nproc_max: Some(SHELL_EXEC_NPROC_MAX_DEFAULT),
            lsp_enabled: true,
            lsp_manager: crate::lsp::SharedLspManager::default(),
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn with_output_max_chars(mut self, max: usize) -> Self {
        self.output_max_chars = max;
        self
    }

    /// `None` skips `RLIMIT_NPROC` (needed when [`SandboxIdentity::Inherit`] shares a busy UID).
    pub fn with_nproc_max(mut self, nproc_max: Option<u32>) -> Self {
        self.nproc_max = nproc_max;
        self
    }

    pub fn with_path(mut self, path: impl Into<String>) -> Self {
        self.path = path.into();
        self
    }

    pub fn with_lsp_enabled(mut self, enabled: bool) -> Self {
        self.lsp_enabled = enabled;
        self
    }

    pub fn with_lsp_manager(mut self, manager: crate::lsp::LspManager) -> Self {
        self.lsp_manager = crate::lsp::SharedLspManager::new(manager);
        self
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn is_custom_path(&self) -> bool {
        self.path != SHELL_EXEC_PATH_DEFAULT
    }

    pub fn lsp_enabled(&self) -> bool {
        self.lsp_enabled
    }

    pub fn lsp_manager(&self) -> &Arc<crate::lsp::LspManager> {
        self.lsp_manager.get()
    }

    pub fn identity(&self) -> SandboxIdentity {
        self.identity
    }

    pub fn workspace_gid(&self) -> Option<SandboxGid> {
        self.workspace_gid
    }

    /// Identity used to create, inspect, or remove `<workspace_root>/<agent_id>`:
    /// pairs the agent's `uid` with the shared workspace group (`KREWOS_SHELL_EXEC_GID`, e.g. `10002` `browser`)
    /// so the child can create `2770` directories inside `/workspace` (`0:10002`, mode `1775`).
    pub fn workspace_identity(&self) -> SandboxIdentity {
        match self.identity {
            SandboxIdentity::SwitchTo { uid, gid } => SandboxIdentity::SwitchTo {
                uid,
                gid: self.workspace_gid.unwrap_or(gid),
            },
            SandboxIdentity::Inherit => SandboxIdentity::Inherit,
        }
    }

    /// Return a copy of this config specialized for a specific agent's `sandbox_uid`.
    ///
    /// When [`SandboxIdentity::SwitchTo`] is active, the agent process runs with
    /// `uid = agent_uid` and primary `gid = agent_uid` (`<sandbox_uid>:<sandbox_uid>`),
    /// while [`Self::workspace_identity`] retains the shared workspace group (`workspace_gid`,
    /// e.g. `10002` `browser`) for provisioning `<workspace_root>/<agent_id>` with mode `2770`.
    pub fn for_agent_uid(&self, agent_uid: u32) -> Self {
        let mut copy = self.clone();
        if let SandboxIdentity::SwitchTo {
            uid: base_uid,
            gid: base_gid,
        } = self.identity
        {
            let resolved_uid = SandboxUid::new(agent_uid).unwrap_or(base_uid);
            let resolved_gid = SandboxGid::new(agent_uid).unwrap_or(base_gid);
            copy.identity = SandboxIdentity::SwitchTo {
                uid: resolved_uid,
                gid: resolved_gid,
            };
            copy.workspace_gid = self.workspace_gid.or(Some(base_gid));
        }
        copy
    }

    pub fn workspace_root(&self) -> &Path {
        &self.workspace_root
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    pub fn output_max_chars(&self) -> usize {
        self.output_max_chars
    }

    pub fn nproc_max(&self) -> Option<u32> {
        self.nproc_max
    }

    /// `Ok(None)` when disabled. `runtime_euid` decides whether a sandbox UID is mandatory.
    pub fn from_lookup(
        lookup: impl Fn(&str) -> Option<String>,
        runtime_euid: u32,
    ) -> Result<Option<Self>, ShellExecConfigError> {
        let get = |name: &str| {
            lookup(name)
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
        };
        match get(KREWOS_SHELL_EXEC_ENV).as_deref() {
            None | Some("0") => return Ok(None),
            Some("1") => {}
            Some(other) => return Err(ShellExecConfigError::InvalidToggle(other.to_string())),
        }

        let uid = get(KREWOS_SHELL_EXEC_UID_ENV)
            .map(|raw| parse_id(KREWOS_SHELL_EXEC_UID_ENV, &raw, SandboxUid::new))
            .transpose()?;
        let gid = get(KREWOS_SHELL_EXEC_GID_ENV)
            .map(|raw| parse_id(KREWOS_SHELL_EXEC_GID_ENV, &raw, SandboxGid::new))
            .transpose()?;
        let identity = match (uid, gid) {
            (Some(uid), Some(gid)) => SandboxIdentity::SwitchTo { uid, gid },
            (None, None) if runtime_euid == 0 => {
                return Err(ShellExecConfigError::RootWithoutSandboxIdentity);
            }
            (None, None) => SandboxIdentity::Inherit,
            _ => return Err(ShellExecConfigError::PartialSandboxIdentity),
        };

        let workspace_root = get(KREWOS_SHELL_EXEC_WORKSPACE_ENV)
            .unwrap_or_else(|| SHELL_EXEC_WORKSPACE_DEFAULT.to_string());
        if !Path::new(&workspace_root).is_absolute() {
            return Err(ShellExecConfigError::RelativeWorkspace(workspace_root));
        }

        let timeout_secs = parse_ranged(
            KREWOS_SHELL_EXEC_TIMEOUT_SECS_ENV,
            get(KREWOS_SHELL_EXEC_TIMEOUT_SECS_ENV),
            SHELL_EXEC_TIMEOUT_SECS_DEFAULT,
            1,
            SHELL_EXEC_TIMEOUT_SECS_MAX,
        )?;
        let output_max_chars = parse_ranged(
            KREWOS_SHELL_EXEC_OUTPUT_MAX_CHARS_ENV,
            get(KREWOS_SHELL_EXEC_OUTPUT_MAX_CHARS_ENV),
            SHELL_EXEC_OUTPUT_MAX_CHARS_DEFAULT as u64,
            SHELL_EXEC_OUTPUT_MAX_CHARS_MIN as u64,
            SHELL_EXEC_OUTPUT_MAX_CHARS_MAX as u64,
        )?;
        let nproc_max = match get(KREWOS_SHELL_EXEC_NPROC_MAX_ENV) {
            None if matches!(identity, SandboxIdentity::Inherit) => None,
            env_raw => {
                let nproc = parse_ranged(
                    KREWOS_SHELL_EXEC_NPROC_MAX_ENV,
                    env_raw,
                    u64::from(SHELL_EXEC_NPROC_MAX_DEFAULT),
                    1,
                    u64::from(SHELL_EXEC_NPROC_MAX_LIMIT),
                )?;
                u32::try_from(nproc).ok()
            }
        };

        let lsp_enabled = crate::lsp::lsp_enabled_from_lookup(&lookup)
            .map_err(ShellExecConfigError::InvalidLspToggle)?;

        let mut config = Self::new(identity, workspace_root)
            .with_timeout(Duration::from_secs(timeout_secs))
            .with_output_max_chars(usize::try_from(output_max_chars).unwrap_or(usize::MAX))
            .with_nproc_max(nproc_max)
            .with_lsp_enabled(lsp_enabled);
        if let Some(path) = get(KREWOS_SHELL_EXEC_PATH_ENV) {
            config = config.with_path(path);
        }
        Ok(Some(config))
    }
}

fn parse_id<T>(
    var: &'static str,
    raw: &str,
    make: impl Fn(u32) -> Option<T>,
) -> Result<T, ShellExecConfigError> {
    raw.parse::<u32>()
        .ok()
        .and_then(make)
        .ok_or_else(|| ShellExecConfigError::InvalidId {
            var,
            value: raw.to_string(),
        })
}

fn parse_ranged(
    var: &'static str,
    raw: Option<String>,
    default: u64,
    min: u64,
    max: u64,
) -> Result<u64, ShellExecConfigError> {
    let Some(raw) = raw else {
        return Ok(default);
    };
    raw.parse::<u64>()
        .ok()
        .filter(|value| (min..=max).contains(value))
        .ok_or(ShellExecConfigError::OutOfRange {
            var,
            value: raw,
            min,
            max,
        })
}

/// Per-agent directory name under the workspace root (validated agent id).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentWorkdir(String);

impl AgentWorkdir {
    /// Letters, digits, `-`, `_` only (no separators, no dot segments), 1–128 chars.
    pub fn parse(agent_id: &str) -> Option<Self> {
        let valid = (1..=128).contains(&agent_id.len())
            && agent_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        valid.then(|| Self(agent_id.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Fully resolved child invocation (pure; see [`run_sandboxed`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxCommandSpec {
    pub program: String,
    pub args: Vec<String>,
    /// Complete child environment (the child starts from an empty env).
    pub env: Vec<(String, String)>,
    pub cwd: PathBuf,
    pub identity: SandboxIdentity,
    /// Identity (`<agent_uid>:<workspace_gid>`) used to provision `$HOME` as `2770` before spawning.
    pub workspace_identity: SandboxIdentity,
    pub timeout: Duration,
    pub output_max_chars: usize,
    /// Optional larger per-stream capture limit for out-of-context `tool_archives` storage.
    pub archive_output_max_chars: Option<usize>,
    /// Original agent command line (for timeout hints).
    pub user_command: String,
    /// Unique marker for [`KREWOS_SHELL_EXEC_ID_ENV`] (post-timeout `/proc` sweep).
    pub exec_id: String,
    /// Only processes with this real UID are killed during the env-marker sweep.
    pub marker_kill_uid: u32,
}

/// Returns `true` when at least one upstream HTTP/HTTPS/ALL proxy variable is non-empty.
pub fn has_active_proxy_env(lookup: impl Fn(&str) -> Option<String>) -> bool {
    [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
    ]
    .iter()
    .any(|name| lookup(name).is_some_and(|v| !v.trim().is_empty()))
}

/// Effective sandbox `PATH` for an agent home directory: prepends `<home>/.local/bin` and
/// `<home>/.cargo/bin` ahead of [`SHELL_EXEC_PATH_DEFAULT`] unless the caller explicitly
/// overrode `ShellExecConfig::with_path` / `KREWOS_SHELL_EXEC_PATH`.
pub(crate) fn agent_sandbox_path(home: &Path, config: &ShellExecConfig) -> String {
    if config.is_custom_path() {
        config.path().to_string()
    } else {
        format!(
            "{}:{}:{}",
            home.join(".local").join("bin").display(),
            home.join(".cargo").join("bin").display(),
            config.path()
        )
    }
}

impl SandboxCommandSpec {
    /// Pure command resolution (no filesystem). `HOMEBREW_CACHE` always points at the shared
    /// workspace cache; the sandboxed child creates it (see [`SANDBOX_BOOTSTRAP_SCRIPT`]).
    pub fn build(
        config: &ShellExecConfig,
        workdir: &AgentWorkdir,
        command: &str,
        parent_env: impl Fn(&str) -> Option<String>,
    ) -> Self {
        let home = config.workspace_root.join(workdir.as_str());
        let homebrew_cache = homebrew_cache_dir(&config.workspace_root);
        let mut env = vec![
            ("PATH".to_string(), agent_sandbox_path(&home, config)),
            ("HOME".to_string(), home.to_string_lossy().into_owned()),
            ("USER".to_string(), workdir.as_str().to_string()),
            ("LOGNAME".to_string(), workdir.as_str().to_string()),
            ("SHELL".to_string(), BASH_PROGRAM.to_string()),
            ("HOMEBREW_NO_ANALYTICS".to_string(), "1".to_string()),
            ("HOMEBREW_NO_ENV_HINTS".to_string(), "1".to_string()),
            (
                "HOMEBREW_CACHE".to_string(),
                homebrew_cache.to_string_lossy().into_owned(),
            ),
        ];
        let proxy_active = has_active_proxy_env(&parent_env);
        env.extend(SHELL_EXEC_PASSTHROUGH_ENV.iter().filter_map(|name| {
            if (*name == "NO_PROXY" || *name == "no_proxy") && !proxy_active {
                return None;
            }
            parent_env(name).map(|value| (name.to_string(), value))
        }));
        if !env.iter().any(|(key, _)| key == "HOMEBREW_NO_AUTO_UPDATE") {
            env.push(("HOMEBREW_NO_AUTO_UPDATE".to_string(), "1".to_string()));
        }
        let exec_id = new_shell_exec_id();
        env.push((KREWOS_SHELL_EXEC_ID_ENV.to_string(), exec_id.clone()));
        let marker_kill_uid = marker_kill_uid_for_identity(config.identity);

        let mut args = Vec::new();
        if let Some(nproc) = config.nproc_max {
            args.push(format!("--nproc={nproc}"));
        }
        args.push(format!("--nofile={SHELL_EXEC_NOFILE_MAX}"));
        args.extend(
            [
                "--",
                BASH_PROGRAM,
                "-c",
                SANDBOX_BOOTSTRAP_SCRIPT,
                SANDBOX_ARGV0,
                command,
            ]
            .map(str::to_string),
        );

        Self {
            program: PRLIMIT_PROGRAM.to_string(),
            args,
            env,
            cwd: config.workspace_root.clone(),
            identity: config.identity,
            workspace_identity: config.workspace_identity(),
            timeout: config.timeout,
            output_max_chars: config.output_max_chars,
            archive_output_max_chars: None,
            user_command: command.to_string(),
            exec_id,
            marker_kill_uid,
        }
    }

    pub fn env_var(&self, name: &str) -> Option<&str> {
        self.env
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    /// Enable extended per-stream output capture for SQLite `tool_archives` without changing the
    /// model-facing `output_max_chars` truncation ceiling.
    pub fn with_archive_output_max_chars(&mut self, max_chars: usize) {
        self.archive_output_max_chars = Some(max_chars.max(self.output_max_chars));
    }

    /// Inject resolved Vault secrets into the child environment (never overriding reserved keys).
    pub fn with_vault_env(&mut self, secrets: &[crate::vault::ResolvedVaultSecret]) {
        for secret in secrets {
            if crate::vault::validate_secret_name(&secret.name).is_err() {
                continue;
            }
            if let Some(existing) = self.env.iter_mut().find(|(k, _)| k == &secret.name) {
                existing.1 = secret.value.clone();
            } else {
                self.env.push((secret.name.clone(), secret.value.clone()));
            }
        }
    }
}

/// Path to the shared Homebrew cache directory for a workspace root.
pub fn homebrew_cache_dir(workspace_root: &Path) -> PathBuf {
    workspace_root.join(HOMEBREW_CACHE_DIR_NAME)
}

/// Wall-clock timeout for removing `<workspace_root>/<agent_id>` when an agent is deleted.
pub const WORKSPACE_CLEANUP_TIMEOUT: Duration = Duration::from_secs(10);

const WORKSPACE_CLEANUP_SCRIPT: &str = r#"if [ -e "$1" ] || [ -L "$1" ]; then chmod -R u+rwX -- "$1" 2>/dev/null || true; rm -rf -- "$1"; fi"#;
const WORKSPACE_CLEANUP_ARGV0: &str = "shell_exec_cleanup";
const WORKSPACE_CLEANUP_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
const WORKSPACE_PROVISION_SCRIPT: &str =
    r#"if [ -L "$1" ]; then exit 2; fi; mkdir -p -m 2770 -- "$1" && chmod 2770 -- "$1""#;
const WORKSPACE_PROVISION_ARGV0: &str = "krewos_workspace_provision";
#[cfg(unix)]
const WORKSPACE_ADOPT_ARGV0: &str = "krewos_workspace_adopt";
#[cfg(unix)]
const WORKSPACE_ADOPT_STAGE_SCRIPT: &str = concat!(
    "if [ -L \"$1\" ] || [ ! -d \"$1\" ] || [ -e \"$2\" ] || [ -L \"$2\" ]; then exit 2; fi; ",
    "mv -- \"$1\" \"$2\" && ",
    "chmod 0750 \"$2\" && ",
    "find \"$2\" -mindepth 1 -not -type l -exec chmod u+rwX,g+rX,o-rwx {} +"
);
#[cfg(unix)]
const WORKSPACE_ADOPT_RECREATE_SCRIPT: &str = concat!(
    "umask 0007; ",
    "if [ -L \"$1\" ] || [ ! -d \"$2\" ] || [ -L \"$2\" ]; then exit 2; fi; ",
    "mkdir -p -m 2770 \"$1\" && ",
    "chmod 2770 \"$1\" && ",
    "find \"$2\" -mindepth 1 -maxdepth 1 -exec cp -RP -- {} \"$1/\" \\;"
);
#[cfg(unix)]
const WORKSPACE_ADOPT_ROLLBACK_SCRIPT: &str = concat!(
    "if [ ! -e \"$1\" ] && [ ! -L \"$1\" ] && [ -d \"$2\" ] && [ ! -L \"$2\" ]; then ",
    "mv -- \"$2\" \"$1\"; ",
    "fi"
);
#[cfg(unix)]
const WORKSPACE_ADOPT_CLEANUP_SCRIPT: &str = concat!(
    "if [ ! -L \"$1\" ] && [ -d \"$1\" ]; then ",
    "chmod -R u+rwX \"$1\" 2>/dev/null || true; ",
    "rm -rf -- \"$1\"; ",
    "fi"
);

/// Ensure the `krewos` runtime process (when running as root with `CAP_SETGID`) includes
/// `workspace_gid` (`10002` `browser`) in its supplementary groups so in-process `std::fs`
/// calls (`skills`, `workspace`) can traverse and read `2770` (`<agent_uid>:<workspace_gid>`)
/// agent directories without `CAP_DAC_OVERRIDE`.
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios"))))]
pub fn ensure_runtime_in_workspace_group(workspace_gid: SandboxGid) {
    use nix::unistd::{Gid, getgroups, setgroups};
    use std::sync::atomic::{AtomicU32, Ordering};

    static LAST_ENSURED_GID: AtomicU32 = AtomicU32::new(0);
    let target = workspace_gid.get();
    if LAST_ENSURED_GID.load(Ordering::Relaxed) == target {
        return;
    }
    if !nix::unistd::geteuid().is_root() {
        return;
    }
    let Ok(mut groups) = getgroups() else {
        return;
    };
    let target_gid = Gid::from_raw(target);
    if !groups.contains(&target_gid) {
        groups.push(target_gid);
        if setgroups(&groups).is_err() {
            return;
        }
    }
    LAST_ENSURED_GID.store(target, Ordering::Relaxed);
}

#[cfg(not(all(unix, not(any(target_os = "macos", target_os = "ios")))))]
pub fn ensure_runtime_in_workspace_group(_workspace_gid: SandboxGid) {}

/// Provision a workspace directory as `uid:workspace_gid` with mode `2770` (`drwxrws---`).
pub fn ensure_workspace_target_dir_sync(
    target: &Path,
    workspace_identity: SandboxIdentity,
) -> std::io::Result<()> {
    match workspace_identity {
        SandboxIdentity::SwitchTo { uid, gid } => {
            let _ = uid;
            ensure_runtime_in_workspace_group(gid);
            #[cfg(unix)]
            if let Some(parent) = target.parent() {
                use std::os::unix::fs::{MetadataExt, PermissionsExt};
                use std::os::unix::process::CommandExt;
                if let Ok(meta) = std::fs::metadata(parent)
                    && (meta.mode() & 0o1777) != 0o1775
                    && nix::unistd::geteuid().is_root()
                {
                    let owner_uid = meta.uid();
                    if owner_uid == 0 {
                        let _ = std::fs::set_permissions(
                            parent,
                            std::fs::Permissions::from_mode(0o1775),
                        );
                    } else {
                        let _ = std::process::Command::new("chmod")
                            .args(["1775", "--", &parent.to_string_lossy()])
                            .env_clear()
                            .env("PATH", WORKSPACE_CLEANUP_PATH)
                            .current_dir("/")
                            .gid(gid.get())
                            .uid(owner_uid)
                            .status();
                    }
                }
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if let Ok(meta) = std::fs::symlink_metadata(target) {
                    if meta.file_type().is_symlink() {
                        return Err(std::io::Error::other(format!(
                            "refusing to provision symbolic link workspace target {}",
                            target.display()
                        )));
                    }
                    // Fast path: already provisioned with exact owner `uid:gid` and mode `2770`.
                    if meta.file_type().is_dir()
                        && meta.uid() == uid.get()
                        && meta.gid() == gid.get()
                        && (meta.mode() & 0o7777) == 0o2770
                    {
                        return Ok(());
                    }
                    if meta.file_type().is_dir()
                        && nix::unistd::geteuid().is_root()
                        && meta.uid() != uid.get()
                        && meta.uid() == gid.get()
                        && let Some(owner_uid) = SandboxUid::new(gid.get())
                    {
                        static WORKSPACE_ADOPT_LOCK: std::sync::Mutex<()> =
                            std::sync::Mutex::new(());
                        let _guard = WORKSPACE_ADOPT_LOCK
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if let Ok(recheck) = std::fs::symlink_metadata(target)
                            && recheck.file_type().is_dir()
                            && !recheck.file_type().is_symlink()
                            && recheck.uid() != uid.get()
                            && recheck.uid() == gid.get()
                        {
                            let owner_identity = SandboxIdentity::SwitchTo {
                                uid: owner_uid,
                                gid,
                            };
                            relocate_and_recreate_workspace_dir_sync(
                                target,
                                owner_identity,
                                workspace_identity,
                            )?;
                            tracing::info!(
                                workspace = %target.display(),
                                previous_uid = gid.get(),
                                adopted_uid = uid.get(),
                                "workspace.adopted_sidecar_dir"
                            );
                        }
                    }
                }
            }
            use std::process::Stdio;
            let mut cmd = std::process::Command::new(BASH_PROGRAM);
            cmd.args([
                "-c",
                WORKSPACE_PROVISION_SCRIPT,
                WORKSPACE_PROVISION_ARGV0,
                &target.to_string_lossy(),
            ])
            .env_clear()
            .env("PATH", WORKSPACE_CLEANUP_PATH)
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                cmd.gid(gid.get()).uid(uid.get());
            }
            let output = cmd.output()?;
            if output.status.success() {
                Ok(())
            } else {
                let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
                Err(std::io::Error::other(format!(
                    "provisioning agent workspace {} failed ({}): {}",
                    target.display(),
                    output.status,
                    detail
                )))
            }
        }
        SandboxIdentity::Inherit => {
            std::fs::create_dir_all(target)?;
            Ok(())
        }
    }
}

/// Ensure `<workspace_root>/<agent_id>` exists with owner `uid:workspace_gid` and mode `2770`
/// (`drwxrws---`) before an agent process running as `uid:uid` starts.
pub fn ensure_agent_workspace_dir_sync(
    workspace_root: &Path,
    workspace_identity: SandboxIdentity,
    agent_id: &str,
) -> std::io::Result<()> {
    let Some(workdir) = AgentWorkdir::parse(agent_id.trim()) else {
        return Ok(());
    };
    let target = workspace_root.join(workdir.as_str());
    ensure_workspace_target_dir_sync(&target, workspace_identity)
}

#[cfg(unix)]
fn run_adopt_helper_sync(
    identity: SandboxIdentity,
    script: &str,
    argv0: &str,
    positional_paths: &[&Path],
) -> std::io::Result<std::process::Output> {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;

    let mut args = Vec::with_capacity(3 + positional_paths.len());
    args.push("-c".to_string());
    args.push(script.to_string());
    args.push(argv0.to_string());
    for p in positional_paths {
        args.push(p.to_string_lossy().into_owned());
    }

    let mut cmd = std::process::Command::new(BASH_PROGRAM);
    cmd.args(&args)
        .env_clear()
        .env("PATH", WORKSPACE_CLEANUP_PATH)
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    if let SandboxIdentity::SwitchTo { uid, gid } = identity {
        cmd.gid(gid.get()).uid(uid.get());
    }
    cmd.output()
}

/// Adopt an existing workspace directory created by the shared `browser` sidecar (`owner_identity`)
/// into `target_identity` (`<agent_uid>:<workspace_gid>`, mode `2770`) using only `CAP_SETUID` and
/// `CAP_SETGID` (no `CAP_CHOWN`, `CAP_DAC_OVERRIDE`, or `CAP_FOWNER`).
#[cfg(unix)]
pub(crate) fn relocate_and_recreate_workspace_dir_sync(
    target: &Path,
    owner_identity: SandboxIdentity,
    target_identity: SandboxIdentity,
) -> std::io::Result<()> {
    if !target.is_absolute() {
        return Err(std::io::Error::other(format!(
            "workspace target {} must be an absolute path",
            target.display()
        )));
    }
    let parent = target.parent().ok_or_else(|| {
        std::io::Error::other(format!(
            "workspace target {} has no parent directory",
            target.display()
        ))
    })?;
    let dir_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .ok_or_else(|| {
            std::io::Error::other(format!(
                "workspace target {} has invalid file name",
                target.display()
            ))
        })?;
    let meta = std::fs::symlink_metadata(target)?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(std::io::Error::other(format!(
            "refusing to adopt non-directory workspace target {}",
            target.display()
        )));
    }

    let mut nonce = [0u8; 16];
    getrandom::getrandom(&mut nonce)
        .map_err(|err| std::io::Error::other(format!("csprng unavailable: {err}")))?;
    let hex_nonce: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
    let staging = parent.join(format!(".krewos-adopt-{dir_name}-{hex_nonce}"));

    let stage_out = run_adopt_helper_sync(
        owner_identity,
        WORKSPACE_ADOPT_STAGE_SCRIPT,
        WORKSPACE_ADOPT_ARGV0,
        &[target, &staging],
    )?;
    if !stage_out.status.success() {
        let detail = String::from_utf8_lossy(&stage_out.stderr)
            .trim()
            .to_string();
        return Err(std::io::Error::other(format!(
            "staging sidecar workspace {} failed ({}): {}",
            target.display(),
            stage_out.status,
            detail
        )));
    }

    let recreate_out = run_adopt_helper_sync(
        target_identity,
        WORKSPACE_ADOPT_RECREATE_SCRIPT,
        WORKSPACE_ADOPT_ARGV0,
        &[target, &staging],
    );
    match recreate_out {
        Ok(out) if out.status.success() => {
            let _ = run_adopt_helper_sync(
                owner_identity,
                WORKSPACE_ADOPT_CLEANUP_SCRIPT,
                WORKSPACE_ADOPT_ARGV0,
                &[&staging],
            );
            Ok(())
        }
        Ok(out) => {
            let detail = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let _ = run_adopt_helper_sync(
                target_identity,
                WORKSPACE_CLEANUP_SCRIPT,
                WORKSPACE_CLEANUP_ARGV0,
                &[target],
            );
            let _ = run_adopt_helper_sync(
                owner_identity,
                WORKSPACE_ADOPT_ROLLBACK_SCRIPT,
                WORKSPACE_ADOPT_ARGV0,
                &[target, &staging],
            );
            Err(std::io::Error::other(format!(
                "recreating adopted workspace {} failed ({}): {}",
                target.display(),
                out.status,
                detail
            )))
        }
        Err(err) => {
            let _ = run_adopt_helper_sync(
                target_identity,
                WORKSPACE_CLEANUP_SCRIPT,
                WORKSPACE_CLEANUP_ARGV0,
                &[target],
            );
            let _ = run_adopt_helper_sync(
                owner_identity,
                WORKSPACE_ADOPT_ROLLBACK_SCRIPT,
                WORKSPACE_ADOPT_ARGV0,
                &[target, &staging],
            );
            Err(err)
        }
    }
}

/// Resolve sandbox identity from `KREWOS_SHELL_EXEC_UID` and `KREWOS_SHELL_EXEC_GID`
/// when both are valid non-zero integers, otherwise [`SandboxIdentity::Inherit`].
pub fn sandbox_identity_from_lookup(lookup: impl Fn(&str) -> Option<String>) -> SandboxIdentity {
    let get = |name: &str| {
        lookup(name)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };
    let uid = get(KREWOS_SHELL_EXEC_UID_ENV)
        .and_then(|raw| raw.parse::<u32>().ok())
        .and_then(SandboxUid::new);
    let gid = get(KREWOS_SHELL_EXEC_GID_ENV)
        .and_then(|raw| raw.parse::<u32>().ok())
        .and_then(SandboxGid::new);
    match (uid, gid) {
        (Some(uid), Some(gid)) => SandboxIdentity::SwitchTo { uid, gid },
        _ => SandboxIdentity::Inherit,
    }
}

/// Pure child invocation for removing `<workspace_root>/<agent_id>` under the sandbox identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceCleanupSpec {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: PathBuf,
    pub identity: SandboxIdentity,
    pub timeout: Duration,
    pub target_dir: PathBuf,
}

impl WorkspaceCleanupSpec {
    /// Pure command resolution (no filesystem). Target directory arrives as `$1` and is never
    /// interpolated into the shell script.
    pub fn build(workspace_root: &Path, identity: SandboxIdentity, workdir: &AgentWorkdir) -> Self {
        let target_dir = workspace_root.join(workdir.as_str());
        let target_arg = target_dir.to_string_lossy().into_owned();
        Self {
            program: BASH_PROGRAM.to_string(),
            args: vec![
                "-c".to_string(),
                WORKSPACE_CLEANUP_SCRIPT.to_string(),
                WORKSPACE_CLEANUP_ARGV0.to_string(),
                target_arg,
            ],
            env: vec![("PATH".to_string(), WORKSPACE_CLEANUP_PATH.to_string())],
            cwd: PathBuf::from("/"),
            identity,
            timeout: WORKSPACE_CLEANUP_TIMEOUT,
            target_dir,
        }
    }
}

/// Execute a [`WorkspaceCleanupSpec`] in a scrubbed child process (dropping to `uid:gid` when
/// [`SandboxIdentity::SwitchTo`] is configured).
pub async fn run_workspace_cleanup_spec(spec: &WorkspaceCleanupSpec) -> std::io::Result<()> {
    use std::process::Stdio;

    let mut command = tokio::process::Command::new(&spec.program);
    command
        .args(&spec.args)
        .env_clear()
        .envs(spec.env.iter().map(|(k, v)| (k, v)))
        .current_dir(&spec.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    {
        command.process_group(0);
        if let SandboxIdentity::SwitchTo { uid, gid } = spec.identity {
            command.gid(gid.get()).uid(uid.get());
        }
    }

    let mut child = command.spawn()?;
    let pgid = child.id();
    let stderr = child
        .stderr
        .take()
        .map(|pipe| spawn_capped_output_reader(pipe, 4096));

    let status = match tokio::time::timeout(spec.timeout, child.wait()).await {
        Ok(res) => res?,
        Err(_) => {
            kill_process_group(pgid);
            #[cfg(not(unix))]
            let _ = child.start_kill();
            let _ = child.wait().await;
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!(
                    "timed out removing agent workspace {}",
                    spec.target_dir.display()
                ),
            ));
        }
    };
    kill_process_group(pgid);
    let (stderr_text, _) = collect_output(stderr, 1024).await;
    if status.success() {
        Ok(())
    } else {
        let detail = stderr_text.trim();
        let msg = if detail.is_empty() {
            format!(
                "removing agent workspace {} exited with {}",
                spec.target_dir.display(),
                status
            )
        } else {
            format!(
                "removing agent workspace {} exited with {}: {}",
                spec.target_dir.display(),
                status,
                detail
            )
        };
        Err(std::io::Error::other(msg))
    }
}

/// Remove `<workspace_root>/<agent_id>` once an agent is deleted; missing or invalid `agent_id` is fine.
///
/// When [`SandboxIdentity::SwitchTo`] is configured (container root with `cap_drop: [ALL]` and
/// `SETUID`/`SETGID` only, no `CAP_DAC_OVERRIDE`), runs the removal in a child process under
/// the sandbox `uid:gid` so `0700`/`0500` subdirectories owned by the sandbox user do not fail
/// with `EACCES`. When [`SandboxIdentity::Inherit`] is used (local dev and tests), normalizes
/// permissions and removes the directory tree in-process.
pub async fn remove_agent_workspace_dir(
    workspace_root: &Path,
    identity: SandboxIdentity,
    agent_id: &str,
) -> std::io::Result<()> {
    let Some(workdir) = AgentWorkdir::parse(agent_id.trim()) else {
        return Ok(());
    };
    match identity {
        SandboxIdentity::SwitchTo { .. } => {
            let spec = WorkspaceCleanupSpec::build(workspace_root, identity, &workdir);
            run_workspace_cleanup_spec(&spec).await
        }
        SandboxIdentity::Inherit => {
            let target = workspace_root.join(workdir.as_str());
            tokio::task::spawn_blocking(move || remove_dir_tree_inherit(&target))
                .await
                .map_err(std::io::Error::other)?
        }
    }
}

fn remove_dir_tree_inherit(target: &Path) -> std::io::Result<()> {
    let meta = match std::fs::symlink_metadata(target) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    if meta.file_type().is_symlink() {
        return match std::fs::remove_file(target) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => match std::fs::remove_dir(target) {
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                other => other,
            },
        };
    }
    make_tree_user_writable(target);
    match std::fs::remove_dir_all(target) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

fn make_tree_user_writable(path: &Path) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_symlink() {
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode();
        let needed = if meta.is_dir() { 0o700 } else { 0o600 };
        if (mode & needed) != needed {
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode | needed));
        }
    }
    #[cfg(not(unix))]
    {
        let mut perms = meta.permissions();
        if perms.readonly() {
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            let _ = std::fs::set_permissions(path, perms);
        }
    }
    if meta.is_dir()
        && let Ok(entries) = std::fs::read_dir(path)
    {
        for entry in entries.flatten() {
            make_tree_user_writable(&entry.path());
        }
    }
}

/// Build the spec and run it in the sandbox.
pub async fn run_prepared_sandboxed(
    config: &ShellExecConfig,
    workdir: &AgentWorkdir,
    command: &str,
    parent_env: impl Fn(&str) -> Option<String>,
) -> Result<ShellExecOutcome, ShellExecError> {
    let spec = SandboxCommandSpec::build(config, workdir, command, parent_env);
    run_sandboxed(&spec).await
}

/// Whether the sandbox command line invokes Homebrew anywhere in the shell pipeline.
pub fn command_invokes_brew(command: &str) -> bool {
    split_shell_segments(command)
        .iter()
        .any(|segment| segment_invokes_brew(segment))
}

fn command_invokes_brew_any_subcommand(command: &str) -> bool {
    if command_invokes_brew(command) {
        return true;
    }
    match crate::permissions::shell_parser::parse_shell_command(command) {
        crate::permissions::shell_parser::ShellParseOutcome::Parsed { subcommands }
        | crate::permissions::shell_parser::ShellParseOutcome::Malformed {
            partial_subcommands: subcommands,
            ..
        } => subcommands
            .iter()
            .any(|sub| sub.program_basename() == "brew"),
    }
}

fn command_allows_third_party_brew_taps(command: &str) -> bool {
    let subcommands = match crate::permissions::shell_parser::parse_shell_command(command) {
        crate::permissions::shell_parser::ShellParseOutcome::Parsed { subcommands } => subcommands,
        crate::permissions::shell_parser::ShellParseOutcome::Malformed {
            partial_subcommands,
            ..
        } => partial_subcommands,
    };
    subcommands.iter().any(|sub| {
        if sub.program_basename() != "brew" {
            return false;
        }
        if !crate::permissions::shell_parser::brew_argv_third_party_taps(&sub.argv).is_empty() {
            return true;
        }
        sub.concrete_argv_variants.iter().any(|var| {
            !crate::permissions::shell_parser::brew_argv_third_party_taps(var).is_empty()
        }) || (sub.has_dynamic_expansion
            && crate::permissions::shell_parser::brew_subcommand_can_reference_tap(&sub.argv))
    })
}

fn brew_args_use_third_party_tap(args: &[String]) -> bool {
    let mut full_argv = Vec::with_capacity(args.len() + 1);
    full_argv.push("brew".to_string());
    full_argv.extend(args.iter().cloned());
    !crate::permissions::shell_parser::brew_argv_third_party_taps(&full_argv).is_empty()
}

#[derive(Debug, Clone)]
enum AuthorizedBrewScope {
    ShellExec {
        exec_id: String,
        allow_third_party_taps: bool,
    },
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    InteractivePty { root_pid: Option<u32> },
}

#[derive(Debug, Clone)]
struct AuthorizedBrewLease {
    id: u64,
    token: String,
    expected_uid: Option<u32>,
    scope: AuthorizedBrewScope,
}

static AUTHORIZED_BREW_LEASES: std::sync::LazyLock<Mutex<Vec<AuthorizedBrewLease>>> =
    std::sync::LazyLock::new(|| Mutex::new(Vec::new()));
static NEXT_BREW_LEASE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Scoped capability lease authorizing `/tmp/.krewos-brew.sock` invocations until dropped.
pub(crate) struct BrewProxyLeaseGuard {
    id: u64,
}

impl BrewProxyLeaseGuard {
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn bind_pty_root_pid(&self, pid: u32) {
        if let Ok(mut leases) = AUTHORIZED_BREW_LEASES.lock()
            && let Some(entry) = leases.iter_mut().find(|l| l.id == self.id)
            && let AuthorizedBrewScope::InteractivePty { root_pid } = &mut entry.scope
        {
            *root_pid = Some(pid);
        }
    }
}

impl Drop for BrewProxyLeaseGuard {
    fn drop(&mut self) {
        if let Ok(mut leases) = AUTHORIZED_BREW_LEASES.lock() {
            leases.retain(|l| l.id != self.id);
        }
    }
}

fn generate_brew_proxy_token() -> String {
    let mut bytes = [0u8; 32];
    if getrandom::getrandom(&mut bytes).is_err() {
        let fallback = format!(
            "{}-{}-{}",
            new_shell_exec_id(),
            new_shell_exec_id(),
            NEXT_BREW_LEASE_ID.load(std::sync::atomic::Ordering::Relaxed)
        );
        return fallback;
    }
    let mut out = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn acquire_shell_exec_brew_lease(
    exec_id: &str,
    identity: SandboxIdentity,
    command: &str,
) -> (String, BrewProxyLeaseGuard) {
    let id = NEXT_BREW_LEASE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let token = generate_brew_proxy_token();
    let expected_uid = match identity {
        SandboxIdentity::SwitchTo { uid, .. } => Some(uid.get()),
        SandboxIdentity::Inherit => None,
    };
    let allow_third_party_taps = command_allows_third_party_brew_taps(command);
    if let Ok(mut leases) = AUTHORIZED_BREW_LEASES.lock() {
        leases.push(AuthorizedBrewLease {
            id,
            token: token.clone(),
            expected_uid,
            scope: AuthorizedBrewScope::ShellExec {
                exec_id: exec_id.to_string(),
                allow_third_party_taps,
            },
        });
    }
    (token, BrewProxyLeaseGuard { id })
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn acquire_pty_brew_lease(identity: SandboxIdentity) -> (String, BrewProxyLeaseGuard) {
    let id = NEXT_BREW_LEASE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let token = generate_brew_proxy_token();
    let expected_uid = match identity {
        SandboxIdentity::SwitchTo { uid, .. } => Some(uid.get()),
        SandboxIdentity::Inherit => None,
    };
    if let Ok(mut leases) = AUTHORIZED_BREW_LEASES.lock() {
        leases.push(AuthorizedBrewLease {
            id,
            token: token.clone(),
            expected_uid,
            scope: AuthorizedBrewScope::InteractivePty { root_pid: None },
        });
    }
    (token, BrewProxyLeaseGuard { id })
}

#[cfg(target_os = "linux")]
pub(crate) fn pid_is_self_or_descendant_of(mut cur_pid: i32, ancestor_pid: u32) -> bool {
    let Ok(target) = i32::try_from(ancestor_pid) else {
        return false;
    };
    if cur_pid <= 0 || target <= 0 {
        return false;
    }
    for _ in 0..32 {
        if cur_pid == target {
            return true;
        }
        if cur_pid <= 1 {
            return false;
        }
        let status_path = format!("/proc/{cur_pid}/status");
        let Ok(status) = std::fs::read_to_string(status_path) else {
            return false;
        };
        let mut next_ppid: Option<i32> = None;
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("PPid:") {
                next_ppid = rest.split_whitespace().next().and_then(|s| s.parse().ok());
                break;
            }
        }
        match next_ppid {
            Some(ppid) if ppid > 0 && ppid != cur_pid => cur_pid = ppid,
            _ => return false,
        }
    }
    false
}

#[cfg(target_os = "linux")]
fn pid_carries_shell_exec_marker(pid: i32, exec_id: &str) -> bool {
    if pid <= 0 {
        return false;
    }
    let environ_path = format!("/proc/{pid}/environ");
    let Ok(environ) = std::fs::read(environ_path) else {
        return false;
    };
    let marker = format!("{KREWOS_SHELL_EXEC_ID_ENV}={exec_id}");
    environ_has_marker(&environ, &marker)
}

#[cfg_attr(not(unix), allow(dead_code))]
fn authorize_brew_proxy_request(
    auth_token: Option<&str>,
    req_exec_id: Option<&str>,
    peer_uid: u32,
    #[cfg_attr(not(target_os = "linux"), allow(unused_variables))] peer_pid: Option<i32>,
    args: &[String],
) -> Result<(), &'static str> {
    use subtle::ConstantTimeEq;

    if peer_uid == 0 {
        return Ok(());
    }
    if args.len() == 1
        && matches!(
            args[0].as_str(),
            "--version"
                | "-v"
                | "--help"
                | "-h"
                | "--prefix"
                | "--cellar"
                | "--repository"
                | "--repo"
                | "--cache"
        )
    {
        return Ok(());
    }
    let Some(provided) = auth_token.filter(|s| !s.is_empty()) else {
        return Err("brew proxy error: direct socket access denied (missing capability token)");
    };
    let snapshot: Vec<AuthorizedBrewLease> = AUTHORIZED_BREW_LEASES
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    let matched = snapshot.into_iter().find(|lease| {
        lease.token.len() == provided.len()
            && bool::from(lease.token.as_bytes().ct_eq(provided.as_bytes()))
    });
    let Some(lease) = matched else {
        return Err("brew proxy error: direct socket access denied (invalid or expired token)");
    };
    if let Some(expected_uid) = lease.expected_uid
        && expected_uid != peer_uid
    {
        return Err("brew proxy error: direct socket access denied (UID mismatch)");
    }
    match lease.scope {
        AuthorizedBrewScope::ShellExec {
            exec_id,
            allow_third_party_taps,
        } => {
            if req_exec_id != Some(exec_id.as_str()) {
                return Err("brew proxy error: exec_id mismatch");
            }
            #[cfg(target_os = "linux")]
            if let Some(pid) = peer_pid
                && !pid_carries_shell_exec_marker(pid, &exec_id)
                && !caller_holds_brew_command_lock(Some(&exec_id), Some(pid))
            {
                return Err(
                    "brew proxy error: caller process is not part of authorized shell_exec",
                );
            }
            if !allow_third_party_taps && brew_args_use_third_party_tap(args) {
                return Err(
                    "brew proxy error: third-party Homebrew tap was not approved for this command",
                );
            }
            Ok(())
        }
        AuthorizedBrewScope::InteractivePty { root_pid } => {
            #[cfg(target_os = "linux")]
            {
                let Some(pty_pid) = root_pid else {
                    return Err("brew proxy error: PTY session not yet bound");
                };
                let Some(caller_pid) = peer_pid else {
                    return Err("brew proxy error: missing peer PID credential");
                };
                if !pid_is_self_or_descendant_of(caller_pid, pty_pid) {
                    return Err(
                        "brew proxy error: caller process is outside the authorized PTY session",
                    );
                }
            }
            #[cfg(not(target_os = "linux"))]
            let _ = root_pid;
            Ok(())
        }
    }
}

fn split_shell_segments(command: &str) -> Vec<String> {
    let mut segments = Vec::new();
    let mut buf = String::new();
    let mut chars = command.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\n' || ch == ';' || ch == '(' {
            push_shell_segment(&mut segments, &mut buf);
            continue;
        }
        if ch == '|' {
            if chars.peek() == Some(&'|') {
                chars.next();
                push_shell_segment(&mut segments, &mut buf);
                continue;
            }
            push_shell_segment(&mut segments, &mut buf);
            continue;
        }
        if ch == '&' && chars.peek() == Some(&'&') {
            chars.next();
            push_shell_segment(&mut segments, &mut buf);
            continue;
        }
        buf.push(ch);
    }
    push_shell_segment(&mut segments, &mut buf);
    segments
}

fn push_shell_segment(segments: &mut Vec<String>, buf: &mut String) {
    let segment = buf.trim();
    if !segment.is_empty() {
        segments.push(segment.to_string());
    }
    buf.clear();
}

fn token_is_shell_var_assignment(token: &str) -> bool {
    token
        .split_once('=')
        .is_some_and(|(name, _value)| token_is_shell_identifier(name))
}

fn lock_poison_ok<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn token_is_shell_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphabetic() && first != '_' {
        return false;
    }
    chars.all(|c| c.is_ascii_alphabetic() || c.is_ascii_digit() || c == '_')
}

fn token_is_nice_adjustment_value(value: &str) -> bool {
    let digits = value
        .strip_prefix('+')
        .or_else(|| value.strip_prefix('-'))
        .unwrap_or(value);
    !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())
}

fn token_is_timeout_duration(token: &str) -> bool {
    if token.is_empty() || token.starts_with('-') {
        return false;
    }
    let mut end = token.len();
    if end > 1 {
        let last = token.as_bytes()[end - 1];
        if matches!(last, b's' | b'S' | b'm' | b'M' | b'h' | b'H' | b'd' | b'D') {
            end -= 1;
        }
    }
    !token[..end].is_empty() && token[..end].parse::<f64>().is_ok()
}

fn skip_time_invocation(tokens: &[&str], start: usize) -> usize {
    let mut index = start + 1;
    if index < tokens.len() && tokens[index] == "-p" {
        index += 1;
    }
    index
}

fn skip_nice_invocation(tokens: &[&str], start: usize) -> usize {
    let mut index = start + 1;
    while index < tokens.len() {
        let token = tokens[index];
        if token == "-n" {
            if index + 1 < tokens.len() {
                index += 2;
                continue;
            }
            break;
        }
        if let Some(level) = token.strip_prefix("-n")
            && !level.is_empty()
            && level.chars().all(|c| c.is_ascii_digit())
        {
            index += 1;
            continue;
        }
        if let Some(level) = token.strip_prefix("--adjustment=")
            && token_is_nice_adjustment_value(level)
        {
            index += 1;
            continue;
        }
        if token.len() >= 2
            && token.starts_with('-')
            && !token.starts_with("--")
            && token[1..].chars().all(|c| c.is_ascii_digit())
        {
            index += 1;
            continue;
        }
        break;
    }
    index
}

fn skip_timeout_invocation(tokens: &[&str], start: usize) -> usize {
    let mut index = start + 1;
    while index < tokens.len() {
        let token = tokens[index];
        match token {
            "--preserve-status" | "--foreground" => {
                index += 1;
            }
            "-s" => {
                if index + 1 < tokens.len() {
                    index += 2;
                } else {
                    break;
                }
            }
            _ if token.len() > 2 && token.starts_with("-s") && !token.starts_with("--") => {
                index += 1;
            }
            "-k" => {
                if index + 1 < tokens.len() && token_is_timeout_duration(tokens[index + 1]) {
                    index += 2;
                } else {
                    break;
                }
            }
            _ if token.starts_with("--signal=") => {
                let signal = token.strip_prefix("--signal=").unwrap_or("");
                if signal.is_empty() {
                    break;
                }
                index += 1;
            }
            _ if token.starts_with("--kill-after=") => {
                let duration = token.strip_prefix("--kill-after=").unwrap_or("");
                if !token_is_timeout_duration(duration) {
                    break;
                }
                index += 1;
            }
            _ if token_is_timeout_duration(token) => {
                return index + 1;
            }
            _ => break,
        }
    }
    index
}

enum EnvSkipOutcome {
    CommandAt(usize),
    /// `env -S` / `env --split-string` — command words are not tokenized here.
    Limit,
}

fn skip_env_invocation(tokens: &[&str], start: usize) -> EnvSkipOutcome {
    let mut index = start + 1;
    while index < tokens.len() {
        let token = tokens[index];
        if token_is_shell_var_assignment(token) {
            break;
        }
        match token {
            "-i" | "-" | "--ignore-environment" | "-0" | "--null" => {
                index += 1;
            }
            "-S" | "--split-string" => return EnvSkipOutcome::Limit,
            "-u" | "--unset" => {
                if index + 1 < tokens.len() {
                    index += 2;
                } else {
                    return EnvSkipOutcome::CommandAt(index);
                }
            }
            "-C" => {
                if index + 1 < tokens.len() {
                    index += 2;
                } else {
                    return EnvSkipOutcome::CommandAt(index);
                }
            }
            _ if token.starts_with("-u") && token.len() > 2 => {
                let name = token.strip_prefix("-u").unwrap_or("");
                if token_is_shell_identifier(name) {
                    index += 1;
                } else {
                    return EnvSkipOutcome::CommandAt(index);
                }
            }
            _ if token.starts_with("--unset=") => {
                let name = token.strip_prefix("--unset=").unwrap_or("");
                if token_is_shell_identifier(name) {
                    index += 1;
                } else {
                    return EnvSkipOutcome::CommandAt(index);
                }
            }
            _ if token.starts_with("--chdir=") => {
                let dir = token.strip_prefix("--chdir=").unwrap_or("");
                if !dir.is_empty() {
                    index += 1;
                } else {
                    return EnvSkipOutcome::CommandAt(index);
                }
            }
            _ => return EnvSkipOutcome::CommandAt(index),
        }
    }
    while index < tokens.len() && token_is_shell_var_assignment(tokens[index]) {
        index += 1;
    }
    EnvSkipOutcome::CommandAt(index)
}

fn skip_sudo_invocation(tokens: &[&str], start: usize) -> usize {
    const FLAG_OPTS: &[&str] = &["-E", "-H", "-n", "-k", "-b", "--preserve-env"];
    const VALUE_OPTS: &[&str] = &["-u", "-g", "-C", "-D", "-h", "-p", "-r", "-t", "-T"];
    let mut index = start + 1;
    while index < tokens.len() {
        let token = tokens[index];
        if FLAG_OPTS.contains(&token) {
            index += 1;
            continue;
        }
        if token.starts_with("--preserve-env=") {
            let list = token.strip_prefix("--preserve-env=").unwrap_or("");
            if !list.is_empty() {
                index += 1;
                continue;
            }
        }
        let mut consumed = false;
        for opt in VALUE_OPTS {
            if token == *opt {
                if index + 1 < tokens.len() {
                    index += 2;
                    consumed = true;
                    break;
                }
                return index;
            }
            if token.len() > opt.len() && token.starts_with(opt) && !token.starts_with("--") {
                index += 1;
                consumed = true;
                break;
            }
        }
        if consumed {
            continue;
        }
        break;
    }
    index
}

fn xargs_token_is_combined_short_flags(token: &str) -> bool {
    token.len() >= 2
        && token.starts_with('-')
        && !token.starts_with("--")
        && token[1..]
            .chars()
            .all(|c| matches!(c, '0' | 'r' | 't' | 'x'))
}

fn skip_xargs_invocation(tokens: &[&str], start: usize) -> usize {
    const FLAG_ONLY: &[&str] = &["-0", "-r", "-t", "-x"];
    const TAKES_VALUE: &[&str] = &["-n", "-I", "-P", "-L", "-d", "-a", "-E", "-s"];
    const LONG_FLAG_ONLY: &[&str] = &["--no-run-if-empty", "--verbose", "--exit", "--null"];
    let mut index = start + 1;
    while index < tokens.len() {
        let token = tokens[index];
        if FLAG_ONLY.contains(&token) || LONG_FLAG_ONLY.contains(&token) {
            index += 1;
            continue;
        }
        if xargs_token_is_combined_short_flags(token) {
            index += 1;
            continue;
        }
        if token == "--replace" {
            if index + 1 < tokens.len() {
                index += 2;
                continue;
            }
            return index;
        }
        if token.starts_with("--max-args=")
            || token.starts_with("--replace=")
            || token.starts_with("--max-procs=")
            || token.starts_with("--delimiter=")
            || token.starts_with("--arg-file=")
        {
            let value = token.split_once('=').map(|(_, v)| v).unwrap_or("");
            if !value.is_empty() {
                index += 1;
                continue;
            }
        }
        let mut consumed = false;
        for opt in TAKES_VALUE {
            if token == *opt {
                if index + 1 < tokens.len() {
                    index += 2;
                    consumed = true;
                    break;
                }
                return index;
            }
            if let Some(rest) = token.strip_prefix(opt)
                && !rest.is_empty()
            {
                index += 1;
                consumed = true;
                break;
            }
        }
        if consumed {
            continue;
        }
        break;
    }
    index
}

/// Returns whether a `;` / `&&` / `||` segment runs Homebrew's `brew`.
///
/// Known limits: `bash -c '...'` / `sh -c`, command substitution `$(...)` /
/// backticks, aliases and shell functions, `env -S` / `env --split-string`,
/// quoted assignments with spaces like `A="x y" brew` (whitespace tokenization
/// does not handle quotes), the `--` end-of-options separator is not skipped
/// after `sudo` or `env` (e.g. `sudo -- brew`, `env -- brew`), `sudo` long
/// options with `=` (e.g. `sudo --user=root brew`) and bundled short options
/// (e.g. `sudo -Eu root brew`) are not recognized, and `sudo -i` / `sudo -s`
/// (login/shell) are not handled.
fn segment_invokes_brew(segment: &str) -> bool {
    let tokens: Vec<&str> = segment.split_whitespace().collect();
    let mut index = 0usize;
    while index < tokens.len() {
        match tokens[index] {
            "command" | "exec" => {
                index += 1;
            }
            "sudo" => {
                index = skip_sudo_invocation(&tokens, index);
            }
            "env" => {
                return match skip_env_invocation(&tokens, index) {
                    EnvSkipOutcome::CommandAt(i) => {
                        i < tokens.len() && token_is_brew_executable(tokens[i])
                    }
                    EnvSkipOutcome::Limit => false,
                };
            }
            "nohup" => {
                index += 1;
            }
            "time" => {
                index = skip_time_invocation(&tokens, index);
            }
            "nice" => {
                index = skip_nice_invocation(&tokens, index);
            }
            "timeout" => {
                index = skip_timeout_invocation(&tokens, index);
            }
            "xargs" => {
                index = skip_xargs_invocation(&tokens, index);
            }
            token => {
                if token_is_shell_var_assignment(token) {
                    index += 1;
                } else {
                    return token_is_brew_executable(token);
                }
            }
        }
    }
    false
}

fn token_is_brew_executable(token: &str) -> bool {
    if token == "brew" {
        return true;
    }
    Path::new(token).file_name().and_then(|name| name.to_str()) == Some("brew")
}

fn brew_lock_busy_outcome() -> ShellExecOutcome {
    ShellExecOutcome {
        exit_code: Some(1),
        signal: None,
        stdout: String::new(),
        stderr: BREW_LOCK_BUSY_MESSAGE.to_string(),
        timed_out: false,
        truncated: false,
        archived_stdout: None,
        archived_stderr: None,
        archived_truncated: false,
    }
}

/// Why a `shell_exec` call was refused before anything ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellExecRejectReason {
    Disabled,
    InvalidArguments,
    InvalidAgent,
}

impl ShellExecRejectReason {
    pub fn refuse_reason(self) -> &'static str {
        match self {
            Self::Disabled => "shell_exec_disabled",
            Self::InvalidArguments => "shell_exec_invalid_arguments",
            Self::InvalidAgent => "shell_exec_invalid_agent",
        }
    }

    pub fn rule_id(self) -> &'static str {
        match self {
            Self::Disabled => "shell_exec.disabled",
            Self::InvalidArguments => "shell_exec.invalid_arguments",
            Self::InvalidAgent => "shell_exec.invalid_agent",
        }
    }
}

/// `command` from tool arguments: non-blank string within [`SHELL_EXEC_COMMAND_MAX_BYTES`].
pub fn shell_exec_command_from_arguments(
    arguments: &Value,
) -> Result<String, ShellExecRejectReason> {
    arguments
        .get("command")
        .and_then(Value::as_str)
        .filter(|command| !command.trim().is_empty())
        .filter(|command| command.len() <= SHELL_EXEC_COMMAND_MAX_BYTES)
        // argv entries are C strings: an interior NUL would make the spawn fail.
        .filter(|command| !command.contains('\0'))
        .map(str::to_string)
        .ok_or(ShellExecRejectReason::InvalidArguments)
}

/// Returns `true` when `arguments.force_rerun` is explicitly `true`.
pub fn shell_exec_force_rerun_from_arguments(arguments: &Value) -> bool {
    arguments
        .get("force_rerun")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// Schema guidance for the human-facing `description` argument of `shell_exec` / `terminal` `send`.
pub const SHELL_COMMAND_DESCRIPTION_PARAM_HINT: &str = "One short sentence, in the user's language, describing what the command does and whether it reads or changes anything. Shown to the human on approval cards.";

/// OpenAI-compatible `tools[]` entry for [`SHELL_EXEC_TOOL_NAME`].
pub fn shell_exec_openai_tool_wire() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": SHELL_EXEC_TOOL_NAME,
            "description": "Run a shell command (bash -c) in your sandbox workspace and return exit code, stdout and stderr.",
            "parameters": {
                "type": "object",
                "properties": {
                    "command": {
                        "type": "string",
                        "description": "Shell command line, e.g. `brew install jq && jq --version`."
                    },
                    "description": {
                        "type": "string",
                        "description": SHELL_COMMAND_DESCRIPTION_PARAM_HINT
                    },
                    "force_rerun": {
                        "type": "boolean",
                        "description": "Optional: set true only when intentionally re-running an identical read-only command to observe live external state changes (e.g. rollout polling)."
                    }
                },
                "required": ["command", "description"],
                "additionalProperties": false
            }
        }
    })
}

/// Result of one sandboxed command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellExecOutcome {
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub truncated: bool,
    pub archived_stdout: Option<String>,
    pub archived_stderr: Option<String>,
    pub archived_truncated: bool,
}

impl ShellExecOutcome {
    /// Exit status 0 within the timeout.
    pub fn succeeded(&self) -> bool {
        self.exit_code == Some(0) && !self.timed_out
    }

    /// `tool.end` result payload (also what the model reads back).
    pub fn to_json(&self) -> Value {
        json!({
            "exit_code": self.exit_code,
            "signal": self.signal,
            "stdout": self.stdout,
            "stderr": self.stderr,
            "timed_out": self.timed_out,
            "truncated": self.truncated,
        })
    }

    /// Combined full text (`stdout` + optional `[stderr]` section) for `tool_archives` persistence.
    pub fn archive_text_and_truncated(&self) -> (String, bool) {
        let out = self.archived_stdout.as_deref().unwrap_or(&self.stdout);
        let err = self.archived_stderr.as_deref().unwrap_or(&self.stderr);
        let arch_trunc = if self.archived_stdout.is_some() || self.archived_stderr.is_some() {
            self.archived_truncated
        } else {
            self.truncated
        };
        let combined = match (out.is_empty(), err.is_empty()) {
            (false, true) => out.to_string(),
            (true, false) => format!("[stderr]\n{err}"),
            (false, false) => format!("{out}\n[stderr]\n{err}"),
            (true, true) => String::new(),
        };
        (combined, arch_trunc)
    }
}

#[derive(Debug, Error)]
pub enum ShellExecError {
    #[error("sandbox spawn failed: {0}")]
    Spawn(#[source] std::io::Error),
    #[error("sandbox wait failed: {0}")]
    Wait(#[source] std::io::Error),
}

/// Callback invoked on each live stdout/stderr byte chunk from `shell_exec`.
pub type ShellExecChunkCallback = Arc<dyn Fn(&[u8]) + Send + Sync>;

/// Live streaming and external kill hooks for an active `shell_exec` run.
pub struct ShellExecLiveHooks {
    pub kill_rx: tokio::sync::watch::Receiver<bool>,
    pub on_stdout: Option<ShellExecChunkCallback>,
    pub on_stderr: Option<ShellExecChunkCallback>,
}

/// Spawn `spec` in its own process group, enforce the timeout, and collect capped output.
pub async fn run_sandboxed(spec: &SandboxCommandSpec) -> Result<ShellExecOutcome, ShellExecError> {
    run_sandboxed_with_hooks(spec, None).await
}

/// Spawn `spec` with optional live streaming and external kill signal.
pub async fn run_sandboxed_with_hooks(
    spec: &SandboxCommandSpec,
    hooks: Option<ShellExecLiveHooks>,
) -> Result<ShellExecOutcome, ShellExecError> {
    let command = spec.args.last().map(String::as_str).unwrap_or("");
    if command_invokes_brew_any_subcommand(command) {
        // Lock wait and run share one deadline so a brew call never exceeds `spec.timeout`.
        let deadline = tokio::time::Instant::now() + spec.timeout;
        let lock_wait = tokio::time::timeout_at(deadline, BREW_COMMAND_LOCK.lock());
        let Ok(guard) = lock_wait.await else {
            return Ok(brew_lock_busy_outcome());
        };
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Ok(brew_lock_busy_outcome());
        }
        let owner_guard = ActiveBrewLockOwnerGuard::acquire(&spec.exec_id);
        let (brew_token, brew_lease) =
            acquire_shell_exec_brew_lease(&spec.exec_id, spec.identity, command);
        let mut bounded_env = spec.env.clone();
        bounded_env.retain(|(k, _)| k != KREWOS_BREW_PROXY_TOKEN_ENV);
        bounded_env.push((KREWOS_BREW_PROXY_TOKEN_ENV.to_string(), brew_token));
        let bounded = SandboxCommandSpec {
            timeout: remaining,
            env: bounded_env,
            ..spec.clone()
        };
        let outcome = run_sandboxed_inner(&bounded, hooks).await;
        drop(brew_lease);
        drop(owner_guard);
        drop(guard);
        return outcome;
    }
    run_sandboxed_inner(spec, hooks).await
}

struct SandboxProcessGuard<'a> {
    pgid: Option<u32>,
    exec_id: &'a str,
    marker_kill_uid: u32,
    full_tree_reaped: bool,
}

impl Drop for SandboxProcessGuard<'_> {
    fn drop(&mut self) {
        if self.full_tree_reaped {
            kill_process_group(self.pgid);
        } else {
            kill_sandbox_process_tree(self.pgid, self.pgid, self.exec_id, self.marker_kill_uid);
        }
    }
}

fn build_sandbox_tokio_command(
    program: &str,
    args: &[String],
    spec: &SandboxCommandSpec,
) -> tokio::process::Command {
    use std::process::Stdio;

    let mut command = tokio::process::Command::new(program);
    command
        .args(args)
        .env_clear()
        .envs(spec.env.iter().map(|(k, v)| (k, v)))
        .current_dir(&spec.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    {
        // Own process group so the timeout can kill every descendant at once.
        command.process_group(0);
        if let SandboxIdentity::SwitchTo { uid, gid } = spec.identity {
            // std sets gid, then uid, and clears supplementary groups when started as root.
            command.gid(gid.get()).uid(uid.get());
        }
    }
    command
}

async fn run_sandboxed_inner(
    spec: &SandboxCommandSpec,
    mut hooks: Option<ShellExecLiveHooks>,
) -> Result<ShellExecOutcome, ShellExecError> {
    #[cfg(unix)]
    use std::os::unix::process::ExitStatusExt;

    if matches!(spec.identity, SandboxIdentity::SwitchTo { .. })
        && let Some(home) = spec.env_var("HOME")
    {
        let home_path = PathBuf::from(home);
        let ws_identity = spec.workspace_identity;
        tokio::task::spawn_blocking(move || {
            ensure_workspace_target_dir_sync(&home_path, ws_identity)
        })
        .await
        .map_err(|err| ShellExecError::Spawn(std::io::Error::other(err)))?
        .map_err(ShellExecError::Spawn)?;
    }

    let mut command = build_sandbox_tokio_command(&spec.program, &spec.args, spec);

    let mut child = match command.spawn() {
        Ok(child) => child,
        #[cfg(not(target_os = "linux"))]
        Err(err)
            if err.kind() == std::io::ErrorKind::NotFound && spec.program == PRLIMIT_PROGRAM =>
        {
            if let Some(sep_idx) = spec.args.iter().position(|arg| arg == "--") {
                if let Some((fallback_prog, fallback_args)) = spec.args[sep_idx + 1..].split_first()
                {
                    let mut fallback =
                        build_sandbox_tokio_command(fallback_prog, fallback_args, spec);
                    fallback.spawn().map_err(ShellExecError::Spawn)?
                } else {
                    return Err(ShellExecError::Spawn(err));
                }
            } else {
                return Err(ShellExecError::Spawn(err));
            }
        }
        Err(err) => return Err(ShellExecError::Spawn(err)),
    };
    let pgid = child.id();
    set_active_brew_lock_pgid(&spec.exec_id, pgid);
    let mut process_guard = SandboxProcessGuard {
        pgid,
        exec_id: &spec.exec_id,
        marker_kill_uid: spec.marker_kill_uid,
        full_tree_reaped: false,
    };

    let on_stdout = hooks.as_mut().and_then(|h| h.on_stdout.take());
    let on_stderr = hooks.as_mut().and_then(|h| h.on_stderr.take());
    let mut kill_rx = hooks.map(|h| h.kill_rx);

    let reader_max_chars = spec
        .archive_output_max_chars
        .map_or(spec.output_max_chars, |arch| {
            arch.max(spec.output_max_chars)
        });
    let byte_cap = reader_max_chars.saturating_mul(4);
    let stdout = child
        .stdout
        .take()
        .map(|pipe| spawn_capped_output_reader_with_hook(pipe, byte_cap, on_stdout));
    let stderr = child
        .stderr
        .take()
        .map(|pipe| spawn_capped_output_reader_with_hook(pipe, byte_cap, on_stderr));

    let wait_outcome = async {
        match kill_rx.as_mut() {
            Some(rx) => {
                tokio::select! {
                    biased;
                    _ = async {
                        while !*rx.borrow_and_update() {
                            if rx.changed().await.is_err() {
                                std::future::pending::<()>().await;
                            }
                        }
                    } => {
                        kill_sandbox_process_tree(pgid, pgid, &spec.exec_id, spec.marker_kill_uid);
                        process_guard.full_tree_reaped = true;
                        #[cfg(not(unix))]
                        let _ = child.start_kill();
                        Ok::<(std::process::ExitStatus, bool), ShellExecError>((
                            child.wait().await.map_err(ShellExecError::Wait)?,
                            false,
                        ))
                    }
                    res = tokio::time::timeout(spec.timeout, child.wait()) => {
                        match res {
                            Ok(status) => {
                                let status = status.map_err(ShellExecError::Wait)?;
                                process_guard.full_tree_reaped = true;
                                Ok((status, false))
                            }
                            Err(_) => {
                                kill_sandbox_process_tree(pgid, pgid, &spec.exec_id, spec.marker_kill_uid);
                                process_guard.full_tree_reaped = true;
                                #[cfg(not(unix))]
                                let _ = child.start_kill();
                                Ok((child.wait().await.map_err(ShellExecError::Wait)?, true))
                            }
                        }
                    }
                }
            }
            None => match tokio::time::timeout(spec.timeout, child.wait()).await {
                Ok(status) => {
                    let status = status.map_err(ShellExecError::Wait)?;
                    process_guard.full_tree_reaped = true;
                    Ok((status, false))
                }
                Err(_) => {
                    kill_sandbox_process_tree(pgid, pgid, &spec.exec_id, spec.marker_kill_uid);
                    process_guard.full_tree_reaped = true;
                    #[cfg(not(unix))]
                    let _ = child.start_kill();
                    Ok((child.wait().await.map_err(ShellExecError::Wait)?, true))
                }
            },
        }
    };

    let (status, timed_out) = wait_outcome.await?;
    // Reap background leftovers (`cmd &`) so they cannot hold the pipes open.
    drop(process_guard);

    let (stdout, stdout_truncated, archived_stdout, arch_out_trunc) =
        collect_output_with_archive(stdout, spec.output_max_chars, spec.archive_output_max_chars)
            .await;
    let (stderr, stderr_truncated, mut archived_stderr, arch_err_trunc) =
        collect_output_with_archive(stderr, spec.output_max_chars, spec.archive_output_max_chars)
            .await;
    let mut stderr = stderr;
    if timed_out {
        append_brew_timeout_notice(&mut stderr, &spec.user_command);
        if let Some(ref mut arch_err) = archived_stderr {
            append_brew_timeout_notice(arch_err, &spec.user_command);
        }
    }
    #[cfg(unix)]
    let signal = status.signal();
    #[cfg(not(unix))]
    let signal = None;
    Ok(ShellExecOutcome {
        exit_code: status.code(),
        signal,
        stdout,
        stderr,
        timed_out,
        truncated: stdout_truncated || stderr_truncated,
        archived_stdout,
        archived_stderr,
        archived_truncated: arch_out_trunc || arch_err_trunc,
    })
}

/// User-facing hint when a brew install command hits the wall-clock timeout.
pub const BREW_TIMEOUT_USER_NOTICE: &str = "The brew command timed out; the install may be incomplete. \
Run `brew reinstall <formula>` (or `brew link <formula>`) before using the tool.";

/// Whether `command` is a brew install-style invocation that deserves [`BREW_TIMEOUT_USER_NOTICE`].
pub fn brew_timeout_notice_for_command(command: &str) -> Option<&'static str> {
    let lower = command.to_ascii_lowercase();
    for needle in ["brew install", "brew upgrade", "brew reinstall"] {
        if lower.contains(needle) {
            return Some(BREW_TIMEOUT_USER_NOTICE);
        }
    }
    None
}

fn append_brew_timeout_notice(stderr: &mut String, command: &str) {
    if let Some(notice) = brew_timeout_notice_for_command(command) {
        if !stderr.is_empty() {
            stderr.push('\n');
        }
        stderr.push_str(notice);
    }
}

fn new_shell_exec_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    let mut bytes = [0u8; 16];
    let random_ok = getrandom::getrandom(&mut bytes).is_ok();
    if random_ok {
        // UUID v4 layout (random per command; not a secret, only a cleanup marker).
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        return format!(
            "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            bytes[0],
            bytes[1],
            bytes[2],
            bytes[3],
            bytes[4],
            bytes[5],
            bytes[6],
            bytes[7],
            bytes[8],
            bytes[9],
            bytes[10],
            bytes[11],
            bytes[12],
            bytes[13],
            bytes[14],
            bytes[15]
        );
    }
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("{}-{}-{}", std::process::id(), millis, seq)
}

#[cfg(unix)]
fn marker_kill_uid_for_identity(identity: SandboxIdentity) -> u32 {
    use nix::unistd::getuid;

    match identity {
        SandboxIdentity::SwitchTo { uid, .. } => uid.get(),
        SandboxIdentity::Inherit => getuid().as_raw(),
    }
}

#[cfg(not(unix))]
fn marker_kill_uid_for_identity(identity: SandboxIdentity) -> u32 {
    match identity {
        SandboxIdentity::SwitchTo { uid, .. } => uid.get(),
        SandboxIdentity::Inherit => 1000,
    }
}

#[cfg(unix)]
fn kill_sandbox_process_tree(
    root_pid: Option<u32>,
    pgid: Option<u32>,
    exec_id: &str,
    marker_kill_uid: u32,
) {
    use nix::sys::signal::{Signal, kill, killpg};
    use nix::unistd::Pid;

    let root = root_pid.and_then(|id| i32::try_from(id).ok());
    let snapshot = root.map(collect_descendant_pids).unwrap_or_default();

    if let Some(pgid) = pgid.and_then(|id| i32::try_from(id).ok()) {
        // ESRCH (group already empty) is the normal case after a clean exit.
        let _ = killpg(Pid::from_raw(pgid), Signal::SIGKILL);
    }

    for pid in snapshot {
        let _ = kill(Pid::from_raw(pid), Signal::SIGKILL);
    }

    kill_processes_by_env_marker(exec_id, marker_kill_uid);
}

#[cfg(not(unix))]
fn kill_sandbox_process_tree(
    _root_pid: Option<u32>,
    _pgid: Option<u32>,
    _exec_id: &str,
    _marker_kill_uid: u32,
) {
}

#[cfg(unix)]
fn kill_process_group(pgid: Option<u32>) {
    use nix::sys::signal::{Signal, killpg};
    use nix::unistd::Pid;

    let Some(pgid) = pgid.and_then(|id| i32::try_from(id).ok()) else {
        return;
    };
    // ESRCH (group already empty) is the normal case after a clean exit.
    let _ = killpg(Pid::from_raw(pgid), Signal::SIGKILL);
}

#[cfg(not(unix))]
fn kill_process_group(_pgid: Option<u32>) {}

#[cfg(target_os = "linux")]
fn collect_descendant_pids(root: i32) -> Vec<i32> {
    use std::collections::{HashSet, VecDeque};

    let mut pending = VecDeque::from([root]);
    let mut seen = HashSet::from([root]);
    let mut descendants = Vec::new();

    while let Some(pid) = pending.pop_front() {
        let task_dir = format!("/proc/{pid}/task");
        let entries = std::fs::read_dir(&task_dir).ok();
        for entry in entries.into_iter().flatten().flatten() {
            let children_path = entry.path().join("children");
            if let Ok(content) = std::fs::read_to_string(children_path) {
                for token in content.split_whitespace() {
                    if let Ok(child) = token.parse::<i32>()
                        && child > 0
                        && seen.insert(child)
                    {
                        descendants.push(child);
                        pending.push_back(child);
                    }
                }
            }
        }
    }
    descendants
}

#[cfg(all(unix, not(target_os = "linux")))]
fn collect_descendant_pids(_root: i32) -> Vec<i32> {
    Vec::new()
}

#[cfg(target_os = "linux")]
fn real_uid_from_proc_status(status: &str) -> Option<u32> {
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            return rest.split_whitespace().next()?.parse().ok();
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn environ_has_marker(environ: &[u8], marker: &str) -> bool {
    environ
        .split(|byte| *byte == 0)
        .any(|entry| entry == marker.as_bytes())
}

/// PIDs under `proc_root` whose real UID matches and whose `environ` contains `marker`.
#[cfg(target_os = "linux")]
fn select_pids_by_env_marker(proc_root: &Path, target_uid: u32, marker: &str) -> Vec<i32> {
    #[cfg(test)]
    test_environ_read_log::clear(proc_root);

    let Ok(entries) = std::fs::read_dir(proc_root) else {
        return Vec::new();
    };
    let mut selected = Vec::new();
    for entry in entries.flatten() {
        let pid = entry
            .file_name()
            .to_string_lossy()
            .parse::<i32>()
            .ok()
            .filter(|pid| *pid > 0);
        let Some(pid) = pid else {
            continue;
        };
        let status_path = proc_root.join(pid.to_string()).join("status");
        let status = std::fs::read_to_string(status_path).ok();
        let Some(status) = status else {
            continue;
        };
        let real_uid = real_uid_from_proc_status(&status);
        if real_uid != Some(target_uid) {
            continue;
        }
        let environ_path = proc_root.join(pid.to_string()).join("environ");
        #[cfg(test)]
        test_environ_read_log::record(proc_root, &environ_path);
        let environ = std::fs::read(environ_path).ok();
        let Some(environ) = environ else {
            continue;
        };
        if environ_has_marker(&environ, marker) {
            selected.push(pid);
        }
    }
    selected
}

/// PIDs from [`select_pids_by_env_marker`] that the runtime may `SIGKILL` (never the runtime itself).
#[cfg(target_os = "linux")]
fn pids_to_kill(selected: &[i32], self_pid: Option<i32>) -> Vec<i32> {
    selected
        .iter()
        .copied()
        .filter(|pid| self_pid != Some(*pid))
        .collect()
}

#[cfg(target_os = "linux")]
fn kill_processes_by_env_marker(exec_id: &str, target_uid: u32) {
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;

    let marker = format!("{}={}", KREWOS_SHELL_EXEC_ID_ENV, exec_id);
    let self_pid = i32::try_from(std::process::id()).ok();
    let selected = select_pids_by_env_marker(Path::new("/proc"), target_uid, &marker);
    for pid in pids_to_kill(&selected, self_pid) {
        let _ = kill(Pid::from_raw(pid), Signal::SIGKILL);
    }
}

#[cfg(all(unix, not(target_os = "linux")))]
fn kill_processes_by_env_marker(_exec_id: &str, _uid: u32) {}

/// Select all PIDs under `proc_root` whose real UID equals `target_uid`.
///
/// Refuses any `target_uid < DEFAULT_AGENT_SANDBOX_UID_BASE` (`20001`) so system services
/// (`root`, `mcp` `10001`, `browser` `10002`, `linuxbrew` `10003`) can never be targeted.
#[cfg(target_os = "linux")]
fn select_pids_by_uid(proc_root: &Path, target_uid: u32) -> Vec<i32> {
    if target_uid < crate::store::DEFAULT_AGENT_SANDBOX_UID_BASE {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(proc_root) else {
        return Vec::new();
    };
    let mut selected = Vec::new();
    for entry in entries.flatten() {
        let pid = entry
            .file_name()
            .to_string_lossy()
            .parse::<i32>()
            .ok()
            .filter(|pid| *pid > 0);
        let Some(pid) = pid else {
            continue;
        };
        let status_path = proc_root.join(pid.to_string()).join("status");
        let Ok(status) = std::fs::read_to_string(status_path) else {
            continue;
        };
        if real_uid_from_proc_status(&status) == Some(target_uid) {
            selected.push(pid);
        }
    }
    selected
}

/// Kill (`SIGKILL`) every process running under `target_uid` (when `target_uid >= 20001`).
#[cfg(target_os = "linux")]
pub fn kill_all_processes_for_uid(target_uid: u32) {
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;

    if target_uid < crate::store::DEFAULT_AGENT_SANDBOX_UID_BASE {
        return;
    }
    let self_pid = i32::try_from(std::process::id()).ok();
    let selected = select_pids_by_uid(Path::new("/proc"), target_uid);
    for pid in pids_to_kill(&selected, self_pid) {
        let _ = kill(Pid::from_raw(pid), Signal::SIGKILL);
    }
}

#[cfg(not(target_os = "linux"))]
pub fn kill_all_processes_for_uid(_target_uid: u32) {}

#[cfg(all(test, target_os = "linux"))]
mod test_environ_read_log {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::{LazyLock, Mutex};

    static LOGS: LazyLock<Mutex<HashMap<PathBuf, Vec<PathBuf>>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));

    pub fn clear(proc_root: &Path) {
        LOGS.lock().expect("log").remove(&proc_root.to_path_buf());
    }

    pub fn record(proc_root: &Path, environ_path: &Path) {
        LOGS.lock()
            .expect("log")
            .entry(proc_root.to_path_buf())
            .or_default()
            .push(environ_path.to_path_buf());
    }

    pub fn snapshot(proc_root: &Path) -> Vec<PathBuf> {
        LOGS.lock()
            .expect("log")
            .get(&proc_root.to_path_buf())
            .cloned()
            .unwrap_or_default()
    }
}

#[cfg(all(test, target_os = "linux"))]
mod env_marker_kill_unit {
    use super::*;
    use nix::unistd::getuid;
    use std::fs;
    use std::path::PathBuf;

    const MARKER_ID: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
    const OTHER_ID: &str = "ffffffff-gggg-4hhh-8iii-jjjjjjjjjjjj";

    fn marker_string(exec_id: &str) -> String {
        format!("{}={}", KREWOS_SHELL_EXEC_ID_ENV, exec_id)
    }

    fn marker_blob(exec_id: &str) -> Vec<u8> {
        format!("PATH=/bin\0{}\0", marker_string(exec_id)).into_bytes()
    }

    struct FakeProc {
        root: PathBuf,
    }

    impl FakeProc {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "krewos-fake-proc-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            ));
            fs::create_dir_all(root.join("proc")).expect("fake proc root");
            Self { root }
        }

        fn proc_root(&self) -> PathBuf {
            self.root.join("proc")
        }

        fn add_pid(&self, pid: i32, uid: u32, environ: Option<&[u8]>) {
            let dir = self.proc_root().join(pid.to_string());
            fs::create_dir_all(&dir).expect("pid dir");
            fs::write(
                dir.join("status"),
                format!("Name:\ttest\nUid:\t{uid}\t{uid}\t{uid}\t{uid}\n"),
            )
            .expect("status");
            if let Some(bytes) = environ {
                fs::write(dir.join("environ"), bytes).expect("environ");
            }
        }
    }

    impl Drop for FakeProc {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn select_from_fake(fake: &FakeProc, target_uid: u32, marker: &str) -> Vec<i32> {
        select_pids_by_env_marker(&fake.proc_root(), target_uid, marker)
    }

    #[test]
    fn marker_kill_uid_switch_uses_sandbox_uid() {
        let uid = SandboxUid::new(10001).expect("non-zero");
        let gid = SandboxGid::new(10002).expect("non-zero");
        assert_eq!(
            marker_kill_uid_for_identity(SandboxIdentity::SwitchTo { uid, gid }),
            10001
        );
    }

    #[test]
    fn marker_kill_uid_inherit_uses_getuid() {
        assert_eq!(
            marker_kill_uid_for_identity(SandboxIdentity::Inherit),
            getuid().as_raw()
        );
    }

    #[test]
    fn select_skips_wrong_uid_without_reading_environ() {
        let fake = FakeProc::new();
        fake.add_pid(100, 10002, Some(&marker_blob(MARKER_ID)));
        let marker = marker_string(MARKER_ID);
        let selected = select_from_fake(&fake, 10001, &marker);
        assert!(selected.is_empty());
        let reads = test_environ_read_log::snapshot(&fake.proc_root());
        assert!(!reads.contains(&fake.proc_root().join("100/environ")));
    }

    #[test]
    fn select_includes_matching_uid_and_marker() {
        let fake = FakeProc::new();
        fake.add_pid(200, 10001, Some(&marker_blob(MARKER_ID)));
        let marker = marker_string(MARKER_ID);
        assert_eq!(select_from_fake(&fake, 10001, &marker), vec![200]);
    }

    #[test]
    fn select_ignores_matching_uid_with_different_marker() {
        let fake = FakeProc::new();
        fake.add_pid(201, 10001, Some(&marker_blob(OTHER_ID)));
        let marker = marker_string(MARKER_ID);
        assert!(select_from_fake(&fake, 10001, &marker).is_empty());
    }

    #[test]
    fn select_skips_vanished_and_unreadable_without_panic() {
        let fake = FakeProc::new();
        fake.add_pid(202, 10001, None);
        fs::create_dir(fake.proc_root().join("203")).expect("no status");
        fs::write(fake.proc_root().join("not-a-pid"), b"x").expect("junk");
        let marker = marker_string(MARKER_ID);
        assert!(select_from_fake(&fake, 10001, &marker).is_empty());
    }

    #[test]
    fn select_includes_own_pid_kill_layer_excludes_it() {
        let fake = FakeProc::new();
        let own_pid = 4242;
        fake.add_pid(own_pid, 10001, Some(&marker_blob(MARKER_ID)));
        let marker = marker_string(MARKER_ID);
        let selected = select_from_fake(&fake, 10001, &marker);
        assert_eq!(selected, vec![own_pid]);
        assert!(pids_to_kill(&selected, Some(own_pid)).is_empty());
        assert_eq!(pids_to_kill(&selected, Some(own_pid + 1)), vec![own_pid]);
    }

    #[test]
    fn select_reads_environ_only_for_matching_uid() {
        let fake = FakeProc::new();
        fake.add_pid(300, 10002, Some(&marker_blob(MARKER_ID)));
        fake.add_pid(301, 10001, Some(&marker_blob(MARKER_ID)));
        let marker = marker_string(MARKER_ID);
        assert_eq!(select_from_fake(&fake, 10001, &marker), vec![301]);
        let reads = test_environ_read_log::snapshot(&fake.proc_root());
        assert!(!reads.contains(&fake.proc_root().join("300/environ")));
        assert!(reads.contains(&fake.proc_root().join("301/environ")));
    }

    #[test]
    fn select_pids_by_uid_targets_only_agent_uid_and_refuses_system_uids() {
        let fake = FakeProc::new();
        fake.add_pid(1, 0, None);
        fake.add_pid(10, 10001, None);
        fake.add_pid(20, 10002, None);
        fake.add_pid(30, 10003, None);
        fake.add_pid(400, 20001, None);
        fake.add_pid(401, 20002, None);

        assert!(select_pids_by_uid(&fake.proc_root(), 0).is_empty());
        assert!(select_pids_by_uid(&fake.proc_root(), 10001).is_empty());
        assert!(select_pids_by_uid(&fake.proc_root(), 10002).is_empty());
        assert!(select_pids_by_uid(&fake.proc_root(), 10003).is_empty());
        assert_eq!(select_pids_by_uid(&fake.proc_root(), 20001), vec![400]);
        assert_eq!(select_pids_by_uid(&fake.proc_root(), 20002), vec![401]);
    }
}

/// Bytes kept after `head_cap` to tell a split UTF-8 scalar from a lone invalid byte at the cut.
const HEAD_LOOKAHEAD_MAX: usize = 3;

/// Bytes read from a child pipe; head + tail ring so the true stream end survives truncation.
///
/// When the stream overflows, retention is the first `head_cap` bytes, up to
/// [`HEAD_LOOKAHEAD_MAX`] bytes immediately after that cut, up to three bytes of
/// `tail_lead_context` before the tail ring, and the last `tail_cap` bytes (effective capture
/// window: `head_cap + HEAD_LOOKAHEAD_MAX + tail_cap` at most, plus tail lead context).
struct CappedOutputInner {
    head_cap: usize,
    tail_cap: usize,
    head: Vec<u8>,
    lookahead: Vec<u8>,
    /// Up to three stream bytes immediately before `tail[0]` (for UTF-8 tail-cut decisions).
    tail_lead_context: Vec<u8>,
    tail: VecDeque<u8>,
    total_read: usize,
    byte_truncated: bool,
}

struct CappedOutputBuffer {
    inner: Mutex<CappedOutputInner>,
}

fn spawn_capped_output_reader(
    reader: impl tokio::io::AsyncRead + Unpin + Send + 'static,
    cap: usize,
) -> (tokio::task::JoinHandle<()>, Arc<CappedOutputBuffer>) {
    spawn_capped_output_reader_with_hook(reader, cap, None)
}

fn spawn_capped_output_reader_with_hook(
    reader: impl tokio::io::AsyncRead + Unpin + Send + 'static,
    cap: usize,
    on_chunk: Option<ShellExecChunkCallback>,
) -> (tokio::task::JoinHandle<()>, Arc<CappedOutputBuffer>) {
    let head_cap = cap / 2;
    let tail_cap = cap.saturating_sub(head_cap);
    debug_assert!(tail_cap > 0, "capped output requires tail_cap > 0");
    let buffer = Arc::new(CappedOutputBuffer {
        inner: Mutex::new(CappedOutputInner {
            head_cap,
            tail_cap,
            head: Vec::new(),
            lookahead: Vec::new(),
            tail_lead_context: Vec::new(),
            tail: VecDeque::with_capacity(tail_cap),
            total_read: 0,
            byte_truncated: false,
        }),
    });
    let buffer_for_task = buffer.clone();
    let handle = tokio::spawn(read_capped_into_buffer(reader, buffer_for_task, on_chunk));
    (handle, buffer)
}

fn append_to_tail_lead_context(ctx: &mut Vec<u8>, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    ctx.extend(bytes);
    if ctx.len() > HEAD_LOOKAHEAD_MAX {
        ctx.drain(..ctx.len() - HEAD_LOOKAHEAD_MAX);
    }
}

/// Append one read chunk; O(chunk) with a single lock (no per-byte `Vec::remove(0)`).
fn push_chunk_to_capped_buffer(inner: &mut CappedOutputInner, chunk: &[u8]) {
    if chunk.is_empty() {
        return;
    }
    inner.total_read += chunk.len();
    let mut offset = 0usize;
    if inner.head.len() < inner.head_cap {
        let room = inner.head_cap - inner.head.len();
        let take = chunk.len().min(room);
        inner.head.extend_from_slice(&chunk[..take]);
        offset = take;
        if offset >= chunk.len() {
            return;
        }
    }
    if inner.lookahead.len() < HEAD_LOOKAHEAD_MAX {
        let room = HEAD_LOOKAHEAD_MAX - inner.lookahead.len();
        let take = (chunk.len() - offset).min(room);
        inner
            .lookahead
            .extend_from_slice(&chunk[offset..offset + take]);
        offset += take;
        if offset >= chunk.len() {
            return;
        }
    }
    let rest = &chunk[offset..];
    if inner.tail.is_empty() && !rest.is_empty() {
        let mut ctx: Vec<u8> = inner
            .head
            .iter()
            .chain(inner.lookahead.iter())
            .copied()
            .collect();
        if ctx.len() > HEAD_LOOKAHEAD_MAX {
            ctx = ctx[ctx.len() - HEAD_LOOKAHEAD_MAX..].to_vec();
        }
        inner.tail_lead_context = ctx;
    }
    if inner.tail_cap == 0 {
        if !rest.is_empty() {
            inner.byte_truncated = true;
        }
        return;
    }
    for &b in rest {
        if inner.tail.len() >= inner.tail_cap
            && let Some(evicted) = inner.tail.pop_front()
        {
            append_to_tail_lead_context(&mut inner.tail_lead_context, &[evicted]);
            inner.byte_truncated = true;
        }
        inner.tail.push_back(b);
    }
}

/// Read to EOF while keeping the first `head_cap` bytes and a ring of the last `tail_cap` bytes.
async fn read_capped_into_buffer(
    mut reader: impl tokio::io::AsyncRead + Unpin,
    buffer: Arc<CappedOutputBuffer>,
    on_chunk: Option<ShellExecChunkCallback>,
) {
    use tokio::io::AsyncReadExt;

    let mut chunk = [0u8; 8192];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                {
                    let mut inner = lock_poison_ok(&buffer.inner);
                    push_chunk_to_capped_buffer(&mut inner, &chunk[..n]);
                }
                if let Some(ref cb) = on_chunk {
                    cb(&chunk[..n]);
                }
            }
        }
    }
}

fn is_utf8_continuation_byte(b: u8) -> bool {
    (b & 0xC0) == 0x80
}

/// Skip leading continuation bytes only when they complete a scalar whose lead lies in `lead_context`.
fn trim_utf8_continuation_prefix<'a>(lead_context: &[u8], tail: &'a [u8]) -> &'a [u8] {
    let start = trim_utf8_continuation_prefix_len(lead_context, tail);
    &tail[start..]
}

fn trim_utf8_continuation_prefix_len(lead_context: &[u8], tail: &[u8]) -> usize {
    if tail.is_empty() {
        return 0;
    }
    let window: Vec<u8> = lead_context.iter().chain(tail.iter()).copied().collect();
    let tail_start = lead_context.len();
    let max_trim = 3.min(tail.len());
    for trim in 1..=max_trim {
        if !tail[..trim].iter().all(|b| is_utf8_continuation_byte(*b)) {
            return 0;
        }
        for lead_idx in lead_context.len().saturating_sub(3)..=lead_context.len() {
            if lead_idx >= window.len() || is_utf8_continuation_byte(window[lead_idx]) {
                continue;
            }
            let suffix = &window[lead_idx..];
            let char_len = match std::str::from_utf8(suffix) {
                Ok(s) => s.chars().next().map(|c| c.len_utf8()).unwrap_or(0),
                Err(e) if e.valid_up_to() > 0 => std::str::from_utf8(&suffix[..e.valid_up_to()])
                    .ok()
                    .and_then(|s| s.chars().next().map(|c| c.len_utf8()))
                    .unwrap_or(0),
                Err(_) => 0,
            };
            if char_len == 0 {
                continue;
            }
            let char_end = lead_idx + char_len;
            if char_end > tail_start {
                let tail_used = char_end - tail_start;
                if tail_used == trim {
                    return trim;
                }
            }
        }
    }
    0
}

/// Head side of a byte-level cut when middle bytes were dropped from the ring.
#[derive(Debug)]
struct HeadAtCut {
    text: String,
    /// Stream byte positions covered by `text` (from `head` plus consumed `lookahead`).
    stream_bytes: usize,
}

/// Decode only the first scalar that may straddle `head` and `lookahead` (never the whole lookahead).
fn utf8_lossy_head_at_byte_cut(head: &[u8], lookahead: &[u8]) -> HeadAtCut {
    if head.is_empty() {
        return HeadAtCut {
            text: String::new(),
            stream_bytes: 0,
        };
    }
    if std::str::from_utf8(head).is_ok() {
        return HeadAtCut {
            text: String::from_utf8_lossy(head).into_owned(),
            stream_bytes: head.len(),
        };
    }
    let len = head.len();
    let scan_start = len.saturating_sub(3);
    for i in scan_start..len {
        if is_utf8_continuation_byte(head[i]) {
            continue;
        }
        let head_suffix_len = len - i;
        let extended: Vec<u8> = head[i..].iter().chain(lookahead.iter()).copied().collect();
        match std::str::from_utf8(&extended) {
            Ok(completed) => {
                if let Some(ch) = completed.chars().next() {
                    let n = ch.len_utf8();
                    if n > head_suffix_len {
                        let prefix = String::from_utf8_lossy(&head[..i]);
                        return HeadAtCut {
                            text: format!("{prefix}{ch}"),
                            stream_bytes: i + n,
                        };
                    }
                }
            }
            Err(err) => {
                let valid = err.valid_up_to();
                if valid > 0
                    && let Ok(prefix_str) = std::str::from_utf8(&extended[..valid])
                    && let Some(ch) = prefix_str.chars().next()
                {
                    let n = ch.len_utf8();
                    if n > head_suffix_len && n <= valid {
                        let prefix = String::from_utf8_lossy(&head[..i]);
                        return HeadAtCut {
                            text: format!("{prefix}{ch}"),
                            stream_bytes: i + n,
                        };
                    }
                }
                if err.error_len().is_none() && err.valid_up_to() == 0 {
                    return HeadAtCut {
                        text: String::from_utf8_lossy(&head[..i]).into_owned(),
                        stream_bytes: i,
                    };
                }
            }
        }
    }
    HeadAtCut {
        text: String::from_utf8_lossy(head).into_owned(),
        stream_bytes: head.len(),
    }
}

/// Capped stream text split around the byte-ring omission, before the `max_chars` cut.
struct AssembledStream {
    head: String,
    tail: String,
    /// Stream bytes dropped between `head` and `tail` (`None`: `head` is the whole stream).
    omitted_bytes: Option<usize>,
}

fn assemble_capped_stream(buffer: &CappedOutputBuffer) -> AssembledStream {
    let inner = lock_poison_ok(&buffer.inner);
    let head = inner.head.clone();
    let lookahead = inner.lookahead.clone();
    let tail_lead_context = inner.tail_lead_context.clone();
    let mut tail_deque = inner.tail.clone();
    let tail = tail_deque.make_contiguous();
    let total = inner.total_read;
    let middle_omitted = inner.byte_truncated;
    let head_cap = inner.head_cap;
    if total <= head_cap {
        return AssembledStream {
            head: String::from_utf8_lossy(&head).into_owned(),
            tail: String::new(),
            omitted_bytes: None,
        };
    }
    if !middle_omitted {
        let mut combined = head;
        combined.extend(&lookahead);
        combined.extend_from_slice(tail);
        return AssembledStream {
            head: String::from_utf8_lossy(&combined).into_owned(),
            tail: String::new(),
            omitted_bytes: None,
        };
    }
    let head_cut = utf8_lossy_head_at_byte_cut(&head, &lookahead);
    let tail_trimmed = trim_utf8_continuation_prefix(&tail_lead_context, tail);
    let tail_text = String::from_utf8_lossy(tail_trimmed).into_owned();
    let tail_trim = trim_utf8_continuation_prefix_len(&tail_lead_context, tail);
    // `tail_lead_context` bytes are retained for UTF-8 decisions only and count as omitted.
    let displayed_stream_bytes = head_cut.stream_bytes + (tail.len() - tail_trim);
    AssembledStream {
        head: head_cut.text,
        tail: tail_text,
        omitted_bytes: Some(total.saturating_sub(displayed_stream_bytes)),
    }
}

#[cfg(test)]
fn assemble_capped_stream_text(buffer: &CappedOutputBuffer) -> (String, bool) {
    let stream = assemble_capped_stream(buffer);
    match stream.omitted_bytes {
        Some(omitted) => (
            format!("{}{}{}", stream.head, omission_marker(omitted), stream.tail),
            true,
        ),
        None => (stream.head, false),
    }
}

fn omission_marker(omitted_bytes: usize) -> String {
    format!("\n[... {omitted_bytes} bytes omitted ...]\n")
}

/// Keep the front of `head` and the back of `tail` around one omission marker within `max_chars`.
/// `already_omitted` counts bytes dropped between `head` and `tail` before this cut.
fn join_head_tail_within(
    head: &str,
    tail: &str,
    already_omitted: usize,
    max_chars: usize,
) -> String {
    let head_total = head.chars().count();
    let tail_total = tail.chars().count();
    let mut head_n = (max_chars / 2).min(head_total);
    let mut tail_n = max_chars.saturating_sub(head_n).min(tail_total);
    loop {
        let kept_head: String = head.chars().take(head_n).collect();
        let kept_tail: String = tail.chars().skip(tail_total - tail_n).collect();
        let omitted =
            already_omitted + (head.len() - kept_head.len()) + (tail.len() - kept_tail.len());
        let candidate = format!("{kept_head}{}{kept_tail}", omission_marker(omitted));
        if candidate.chars().count() <= max_chars || head_n + tail_n == 0 {
            return candidate;
        }
        if head_n > tail_n {
            head_n -= 1;
        } else {
            tail_n -= 1;
        }
    }
}

/// When `text` exceeds `max_chars`, keep head and tail with a middle omission marker (UTF-8 scalar boundaries).
fn cap_text_head_and_tail(text: &str, max_chars: usize) -> (String, bool) {
    let char_count = text.chars().count();
    if char_count <= max_chars {
        return (text.to_string(), false);
    }
    let mid = text
        .char_indices()
        .nth(char_count / 2)
        .map_or(text.len(), |(idx, _)| idx);
    let (head, tail) = text.split_at(mid);
    (join_head_tail_within(head, tail, 0, max_chars), true)
}

/// Byte-capped stream → at most `max_chars`, with a single marker counting every omitted byte.
fn capped_stream_output(buffer: &CappedOutputBuffer, max_chars: usize) -> (String, bool) {
    let stream = assemble_capped_stream(buffer);
    match stream.omitted_bytes {
        None => cap_text_head_and_tail(&stream.head, max_chars),
        Some(omitted) => (
            join_head_tail_within(&stream.head, &stream.tail, omitted, max_chars),
            true,
        ),
    }
}

/// Await a pipe reader for a short grace period, then cap to `max_chars` (plus optional `archive_max_chars`).
async fn collect_output_with_archive(
    reader: Option<(tokio::task::JoinHandle<()>, Arc<CappedOutputBuffer>)>,
    max_chars: usize,
    archive_max_chars: Option<usize>,
) -> (String, bool, Option<String>, bool) {
    let Some((mut handle, buffer)) = reader else {
        return (
            String::new(),
            false,
            archive_max_chars.map(|_| String::new()),
            false,
        );
    };
    let drain_timed_out = match tokio::time::timeout(OUTPUT_DRAIN_GRACE, &mut handle).await {
        Ok(Ok(())) => false,
        // A descendant escaped the process group (`setsid`) and still holds the pipe.
        Ok(Err(_)) | Err(_) => {
            handle.abort();
            true
        }
    };
    let (text, truncated) = capped_stream_output(&buffer, max_chars);
    let (archived_text, archived_truncated) = match archive_max_chars {
        Some(arch_max) => {
            let (arch, arch_trunc) = capped_stream_output(&buffer, arch_max.max(max_chars));
            (Some(arch), arch_trunc || drain_timed_out)
        }
        None => (None, false),
    };
    (
        text,
        truncated || drain_timed_out,
        archived_text,
        archived_truncated,
    )
}

async fn collect_output(
    reader: Option<(tokio::task::JoinHandle<()>, Arc<CappedOutputBuffer>)>,
    max_chars: usize,
) -> (String, bool) {
    let (text, truncated, _, _) = collect_output_with_archive(reader, max_chars, None).await;
    (text, truncated)
}

const ALLOWED_BREW_SUBCOMMANDS: &[&str] = &[
    "install",
    "reinstall",
    "upgrade",
    "uninstall",
    "remove",
    "rm",
    "list",
    "ls",
    "info",
    "abv",
    "search",
    "deps",
    "uses",
    "leaves",
    "outdated",
    "pin",
    "unpin",
    "link",
    "ln",
    "unlink",
    "cleanup",
    "doctor",
    "dr",
    "config",
    "env",
    "update",
    "fetch",
    "desc",
    "home",
    "options",
    "log",
    "cat",
    "commands",
    "help",
    "autoremove",
    "casks",
    "formulae",
    "shellenv",
    "tap",
    "untap",
    "tap-info",
    "trust",
    "untrust",
];

const ALLOWED_BREW_STANDALONE_FLAGS: &[&str] = &[
    "--version",
    "-v",
    "--help",
    "-h",
    "--prefix",
    "--cellar",
    "--repository",
    "--repo",
    "--cache",
    "--config",
    "--env",
    "-S",
];

const FORBIDDEN_BREW_FLAGS: &[&str] = &[
    "--interactive",
    "-i",
    "--debug",
    "-d",
    "--pry",
    "--git",
    "--build-from-source",
    "-s",
    "--cc",
    "--head",
    "--eval-all",
    "--bottle-arch",
    "--custom-bottle",
    "--custom-remote",
    "--sandbox",
];

const FORBIDDEN_BREW_SHORT_FLAG_CHARS: &[u8] = b"ids";

fn is_valid_brew_tap_segment(segment: &str) -> bool {
    let bytes = segment.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && bytes[0].is_ascii_alphanumeric()
        && bytes[bytes.len() - 1].is_ascii_alphanumeric()
        && !segment.contains("..")
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Normalize and validate a canonical GitHub Homebrew tap name (`owner/repo`).
///
/// Mirrors Homebrew's tap normalization (lowercasing and stripping an optional `homebrew-`
/// prefix on the repository segment, e.g. `HashiCorp/homebrew-tap` -> `hashicorp/tap`) while
/// rejecting wildcards, custom URLs, filesystem paths, `.rb` files, and `.git` suffixes.
pub fn normalize_brew_tap_name(raw: &str) -> Option<String> {
    if raw.is_empty()
        || raw.len() > 128
        || raw.starts_with('/')
        || raw.starts_with('.')
        || raw.starts_with('~')
        || raw.starts_with('-')
        || raw.contains("..")
        || raw.contains("://")
        || raw.contains('\\')
        || raw
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return None;
    }
    let mut parts = raw.split('/');
    let owner_raw = parts.next()?;
    let repo_raw = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let owner = owner_raw.to_ascii_lowercase();
    let repo_lower = repo_raw.to_ascii_lowercase();
    if repo_lower.ends_with(".rb") || repo_lower.ends_with(".git") {
        return None;
    }
    let repo = repo_lower.strip_prefix("homebrew-").unwrap_or(&repo_lower);
    if !is_valid_brew_tap_segment(&owner) || !is_valid_brew_tap_segment(repo) {
        return None;
    }
    Some(format!("{owner}/{repo}"))
}

/// Validate `brew` CLI arguments before delegating execution to the `linuxbrew` (`10003:10003`)
/// user so an unprivileged agent (`20001+`) can install/query official or canonical GitHub tap
/// formulae without executing arbitrary Ruby scripts, external tap commands, or local `.rb` files
/// as `linuxbrew`.
pub fn validate_brew_proxy_args(args: &[String]) -> Result<(), String> {
    if args.is_empty() {
        return Err("brew requires at least one subcommand or flag".to_string());
    }
    if args.len() > 128 {
        return Err("too many arguments passed to brew".to_string());
    }
    for arg in args {
        if arg.is_empty() || arg.len() > 256 {
            return Err("invalid brew argument length".to_string());
        }
        if arg.bytes().any(|b| b == 0 || b == b'\r' || b == b'\n') {
            return Err("brew arguments must not contain control characters".to_string());
        }
    }

    let first = args[0].as_str();
    let is_standalone_flag = ALLOWED_BREW_STANDALONE_FLAGS.contains(&first);
    let is_allowed_subcommand = ALLOWED_BREW_SUBCOMMANDS.contains(&first);
    if !is_standalone_flag && !is_allowed_subcommand {
        return Err(format!(
            "brew subcommand {first:?} is not permitted in the sandbox"
        ));
    }

    let mut after_double_dash = false;
    let mut desc_search_mode = false;
    let mut positionals: Vec<&str> = Vec::new();
    for arg in &args[1..] {
        let token = arg.as_str();
        if !after_double_dash && token == "--" {
            after_double_dash = true;
            continue;
        }
        if !after_double_dash && token.starts_with('-') {
            let flag_name = token.split_once('=').map_or(token, |(name, _)| name);
            let flag_lower = flag_name.to_ascii_lowercase();
            if FORBIDDEN_BREW_FLAGS.contains(&flag_lower.as_str()) {
                return Err(format!("brew flag {flag_name:?} is not permitted"));
            }
            if matches!(first, "trust" | "untrust")
                && matches!(flag_lower.as_str(), "--command" | "--commands")
            {
                return Err(format!(
                    "brew flag {flag_name:?} is not permitted in the sandbox"
                ));
            }
            if first == "desc"
                && matches!(
                    flag_lower.as_str(),
                    "--search" | "--name" | "--description" | "-n"
                )
            {
                desc_search_mode = true;
            }
            if !flag_name.starts_with("--") {
                if flag_name.len() < 2 {
                    return Err(format!("invalid short brew flag {token:?}"));
                }
                if flag_name.as_bytes()[1..]
                    .iter()
                    .any(|b| FORBIDDEN_BREW_SHORT_FLAG_CHARS.contains(b))
                {
                    return Err(format!("brew flag {flag_name:?} is not permitted"));
                }
            }
            if !token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'='))
            {
                return Err(format!("invalid characters in brew flag {token:?}"));
            }
            continue;
        }
        positionals.push(token);
    }

    match first {
        "tap" => {
            if positionals.len() > 1 {
                return Err(
                    "brew tap accepts at most one tap argument (custom tap URLs are forbidden)"
                        .to_string(),
                );
            }
            if let Some(&token) = positionals.first()
                && normalize_brew_tap_name(token).is_none()
            {
                return Err(format!(
                    "brew tap argument {token:?} is not a valid canonical tap name (expected owner/repo; custom URLs, paths, and .rb files are forbidden)"
                ));
            }
            Ok(())
        }
        "untap" => {
            if positionals.is_empty() {
                return Err("brew untap requires at least one tap argument".to_string());
            }
            for token in positionals {
                let Some(normalized) = normalize_brew_tap_name(token) else {
                    return Err(format!(
                        "brew untap argument {token:?} is not a valid canonical tap name (expected owner/repo)"
                    ));
                };
                if normalized.starts_with("homebrew/") {
                    return Err(format!(
                        "untapping official Homebrew tap {normalized:?} is not permitted in the sandbox"
                    ));
                }
            }
            Ok(())
        }
        "tap-info" => {
            for token in positionals {
                if normalize_brew_tap_name(token).is_none() {
                    return Err(format!(
                        "brew tap-info argument {token:?} is not a valid canonical tap name (expected owner/repo)"
                    ));
                }
            }
            Ok(())
        }
        "trust" => {
            for token in positionals {
                validate_brew_trust_target(token)?;
            }
            Ok(())
        }
        "untrust" => {
            for token in positionals {
                let normalized_tap = validate_brew_trust_target(token)?;
                if normalized_tap.starts_with("homebrew/") {
                    return Err(format!(
                        "untrusting official Homebrew tap {normalized_tap:?} is not permitted in the sandbox"
                    ));
                }
            }
            Ok(())
        }
        "search" | "-S" => {
            for token in positionals {
                validate_brew_search_query(token)?;
            }
            Ok(())
        }
        "desc" if desc_search_mode => {
            for token in positionals {
                validate_brew_search_query(token)?;
            }
            Ok(())
        }
        _ => {
            for token in positionals {
                validate_brew_formula_token(token)?;
            }
            Ok(())
        }
    }
}

fn validate_brew_search_query(token: &str) -> Result<(), String> {
    if token.is_empty() || token.bytes().any(|b| b.is_ascii_control()) {
        return Err(format!("invalid brew search query {token:?}"));
    }
    Ok(())
}

fn validate_brew_trust_target(token: &str) -> Result<String, String> {
    if token.is_empty()
        || token.starts_with('/')
        || token.starts_with('.')
        || token.starts_with('~')
        || token.contains("..")
        || token.contains("://")
        || token.contains('\\')
        || token.to_ascii_lowercase().ends_with(".rb")
    {
        return Err(format!(
            "brew trust argument {token:?} is not a valid canonical tap or tap formula/cask name (expected owner/repo or owner/repo/name)"
        ));
    }
    let parts: Vec<&str> = token.split('/').collect();
    match parts.as_slice() {
        [owner, repo] => normalize_brew_tap_name(&format!("{owner}/{repo}")).ok_or_else(|| {
            format!(
                "brew trust argument {token:?} is not a valid canonical tap or tap formula/cask name (expected owner/repo or owner/repo/name)"
            )
        }),
        [owner, repo, item] if is_valid_brew_formula_name(item) => {
            normalize_brew_tap_name(&format!("{owner}/{repo}")).ok_or_else(|| {
                format!(
                    "brew trust argument {token:?} is not a valid canonical tap or tap formula/cask name (expected owner/repo or owner/repo/name)"
                )
            })
        }
        _ => Err(format!(
            "brew trust argument {token:?} is not a valid canonical tap or tap formula/cask name (expected owner/repo or owner/repo/name)"
        )),
    }
}

fn is_valid_brew_formula_name(formula: &str) -> bool {
    !formula.is_empty()
        && !formula.starts_with('.')
        && !formula.starts_with('-')
        && !formula.contains("..")
        && !formula.to_ascii_lowercase().ends_with(".rb")
        && formula
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'@' | b'+'))
}

fn validate_brew_formula_token(token: &str) -> Result<(), String> {
    if token.is_empty()
        || token.starts_with('/')
        || token.starts_with('.')
        || token.starts_with('~')
        || token.contains("..")
        || token.contains("://")
        || token.contains('\\')
        || token.to_ascii_lowercase().ends_with(".rb")
    {
        return Err(format!(
            "brew argument {token:?} is not a valid official or canonical tap formula name (paths, URLs, and .rb files are forbidden)"
        ));
    }
    let parts: Vec<&str> = token.split('/').collect();
    match parts.as_slice() {
        [formula] if is_valid_brew_formula_name(formula) => Ok(()),
        [owner, repo, formula] if is_valid_brew_formula_name(formula) => {
            let candidate_tap = format!("{owner}/{repo}");
            if normalize_brew_tap_name(&candidate_tap).is_some() {
                Ok(())
            } else {
                Err(format!(
                    "brew argument {token:?} is not a valid official or canonical tap formula name (paths, URLs, and .rb files are forbidden)"
                ))
            }
        }
        _ => Err(format!(
            "brew argument {token:?} is not a valid official or canonical tap formula name (paths, URLs, and .rb files are forbidden)"
        )),
    }
}

#[cfg(unix)]
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct BrewProxyRequest {
    args: Vec<String>,
    #[serde(default)]
    exec_id: Option<String>,
    #[serde(default)]
    auth_token: Option<String>,
}

#[cfg(unix)]
#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum BrewProxyFrame {
    Stdout { data_hex: String },
    Stderr { data_hex: String },
    Exit { code: i32 },
}

#[cfg(unix)]
fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

#[cfg(unix)]
fn decode_hex(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    for chunk in hex.as_bytes().chunks(2) {
        let s = std::str::from_utf8(chunk).ok()?;
        out.push(u8::from_str_radix(s, 16).ok()?);
    }
    Some(out)
}

/// Start the background Unix domain socket listener that executes validated `brew` commands
/// as `10003:10003` (`linuxbrew`) on behalf of unprivileged agent sandboxes (`20001+`).
#[cfg(unix)]
pub fn spawn_brew_proxy_server() {
    if !nix::unistd::geteuid().is_root() {
        return;
    }
    let brew_uid = std::env::var(KREWOS_BREW_UID_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u32>().ok())
        .and_then(SandboxUid::new)
        .unwrap_or(SandboxUid::DEFAULT_BREW);
    let brew_gid = std::env::var(KREWOS_BREW_GID_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u32>().ok())
        .and_then(SandboxGid::new)
        .unwrap_or(SandboxGid::DEFAULT_BREW);

    let sock_path = Path::new(BREW_PROXY_SOCKET_PATH);
    let _ = std::fs::remove_file(sock_path);
    let listener = match tokio::net::UnixListener::bind(sock_path) {
        Ok(l) => l,
        Err(err) => {
            tracing::warn!(error = %err, path = BREW_PROXY_SOCKET_PATH, "failed to bind brew proxy socket");
            return;
        }
    };
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(sock_path, std::fs::Permissions::from_mode(0o666));
    }

    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                continue;
            };
            tokio::spawn(handle_brew_proxy_connection(stream, brew_uid, brew_gid));
        }
    });
}

#[cfg(not(unix))]
pub fn spawn_brew_proxy_server() {}

#[cfg(unix)]
async fn handle_brew_proxy_connection(
    stream: tokio::net::UnixStream,
    brew_uid: SandboxUid,
    brew_gid: SandboxGid,
) {
    handle_brew_proxy_connection_inner(
        stream,
        SandboxIdentity::SwitchTo {
            uid: brew_uid,
            gid: brew_gid,
        },
        Path::new(REAL_HOMEBREW_BINARY),
        Path::new(LINUXBREW_HOME_DIR),
        Path::new(LINUXBREW_CACHE_DIR),
    )
    .await;
}

#[cfg(unix)]
async fn handle_brew_proxy_connection_inner(
    stream: tokio::net::UnixStream,
    brew_identity: SandboxIdentity,
    real_brew_binary: &Path,
    brew_home_dir: &Path,
    brew_cache_dir: &Path,
) {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};

    let (peer_uid, peer_pid) = match stream.peer_cred() {
        Ok(cred) => (cred.uid(), cred.pid()),
        Err(_) => return,
    };
    if let SandboxIdentity::SwitchTo { uid: brew_uid, .. } = brew_identity
        && peer_uid != 0
        && peer_uid != brew_uid.get()
        && peer_uid < crate::store::DEFAULT_AGENT_SANDBOX_UID_BASE
    {
        return;
    }

    let (read_half, write_half) = stream.into_split();
    let writer = Arc::new(tokio::sync::Mutex::new(write_half));
    let mut line = String::new();
    let mut reader = BufReader::new(read_half.take(64 * 1024));
    if reader.read_line(&mut line).await.is_err() {
        return;
    }
    let req: BrewProxyRequest = match serde_json::from_str(line.trim()) {
        Ok(r) => r,
        Err(err) => {
            let _ = send_brew_proxy_frame(
                &writer,
                &BrewProxyFrame::Stderr {
                    data_hex: encode_hex(format!("brew proxy error: {err}\n").as_bytes()),
                },
            )
            .await;
            let _ = send_brew_proxy_frame(&writer, &BrewProxyFrame::Exit { code: 2 }).await;
            return;
        }
    };

    if let Err(denial) = authorize_brew_proxy_request(
        req.auth_token.as_deref(),
        req.exec_id.as_deref(),
        peer_uid,
        peer_pid,
        &req.args,
    ) {
        let _ = send_brew_proxy_frame(
            &writer,
            &BrewProxyFrame::Stderr {
                data_hex: encode_hex(format!("{denial}\n").as_bytes()),
            },
        )
        .await;
        let _ = send_brew_proxy_frame(&writer, &BrewProxyFrame::Exit { code: 1 }).await;
        return;
    }

    if let Err(reason) = validate_brew_proxy_args(&req.args) {
        let _ = send_brew_proxy_frame(
            &writer,
            &BrewProxyFrame::Stderr {
                data_hex: encode_hex(format!("Error: {reason}\n").as_bytes()),
            },
        )
        .await;
        let _ = send_brew_proxy_frame(&writer, &BrewProxyFrame::Exit { code: 1 }).await;
        return;
    }

    let timeout = Duration::from_secs(SHELL_EXEC_TIMEOUT_SECS_DEFAULT);
    let deadline = tokio::time::Instant::now() + timeout;
    let _outer_guard = if caller_holds_brew_command_lock(req.exec_id.as_deref(), peer_pid) {
        None
    } else {
        let Ok(guard) = tokio::time::timeout_at(deadline, BREW_COMMAND_LOCK.lock()).await else {
            let _ = send_brew_proxy_frame(
                &writer,
                &BrewProxyFrame::Stderr {
                    data_hex: encode_hex(format!("{BREW_LOCK_BUSY_MESSAGE}\n").as_bytes()),
                },
            )
            .await;
            let _ = send_brew_proxy_frame(&writer, &BrewProxyFrame::Exit { code: 1 }).await;
            return;
        };
        Some(guard)
    };
    let Ok(_exec_guard) = tokio::time::timeout_at(deadline, BREW_PROXY_EXEC_LOCK.lock()).await
    else {
        let _ = send_brew_proxy_frame(
            &writer,
            &BrewProxyFrame::Stderr {
                data_hex: encode_hex(format!("{BREW_LOCK_BUSY_MESSAGE}\n").as_bytes()),
            },
        )
        .await;
        let _ = send_brew_proxy_frame(&writer, &BrewProxyFrame::Exit { code: 1 }).await;
        return;
    };

    let mut env = vec![
        ("PATH".to_string(), SHELL_EXEC_PATH_DEFAULT.to_string()),
        (
            "HOME".to_string(),
            brew_home_dir.to_string_lossy().into_owned(),
        ),
        ("SHELL".to_string(), BASH_PROGRAM.to_string()),
        ("HOMEBREW_NO_ANALYTICS".to_string(), "1".to_string()),
        ("HOMEBREW_NO_ENV_HINTS".to_string(), "1".to_string()),
        (
            "HOMEBREW_CACHE".to_string(),
            brew_cache_dir.to_string_lossy().into_owned(),
        ),
        (
            "XDG_CACHE_HOME".to_string(),
            brew_cache_dir.to_string_lossy().into_owned(),
        ),
        (
            "HOMEBREW_LOGS".to_string(),
            brew_cache_dir.join("Logs").to_string_lossy().into_owned(),
        ),
    ];
    for &name in SHELL_EXEC_PASSTHROUGH_ENV {
        if let Ok(val) = std::env::var(name)
            && !val.trim().is_empty()
        {
            env.push((name.to_string(), val));
        }
    }
    if !env.iter().any(|(k, _)| k == "HOMEBREW_NO_AUTO_UPDATE") {
        env.push(("HOMEBREW_NO_AUTO_UPDATE".to_string(), "1".to_string()));
    }

    let mut cmd = tokio::process::Command::new(real_brew_binary);
    cmd.args(&req.args)
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k, v)))
        .current_dir(brew_home_dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .process_group(0);
    if let SandboxIdentity::SwitchTo { uid, gid } = brew_identity {
        cmd.gid(gid.get()).uid(uid.get());
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            let _ = send_brew_proxy_frame(
                &writer,
                &BrewProxyFrame::Stderr {
                    data_hex: encode_hex(format!("brew spawn failed: {err}\n").as_bytes()),
                },
            )
            .await;
            let _ = send_brew_proxy_frame(&writer, &BrewProxyFrame::Exit { code: 1 }).await;
            return;
        }
    };
    let pgid = child.id();

    let stdout_task = child.stdout.take().map(|mut pipe| {
        let writer = Arc::clone(&writer);
        tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            while let Ok(n) = pipe.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                if send_brew_proxy_frame(
                    &writer,
                    &BrewProxyFrame::Stdout {
                        data_hex: encode_hex(&buf[..n]),
                    },
                )
                .await
                .is_err()
                {
                    break;
                }
            }
        })
    });
    let stderr_task = child.stderr.take().map(|mut pipe| {
        let writer = Arc::clone(&writer);
        tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            while let Ok(n) = pipe.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                if send_brew_proxy_frame(
                    &writer,
                    &BrewProxyFrame::Stderr {
                        data_hex: encode_hex(&buf[..n]),
                    },
                )
                .await
                .is_err()
                {
                    break;
                }
            }
        })
    });

    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
    let mut eof_buf = [0u8; 1];
    let exit_code = tokio::select! {
        res = tokio::time::timeout(remaining, child.wait()) => match res {
            Ok(Ok(status)) => status.code().unwrap_or(1),
            _ => {
                kill_process_group(pgid);
                let _ = child.wait().await;
                124
            }
        },
        _ = reader.read(&mut eof_buf) => {
            kill_process_group(pgid);
            let _ = child.wait().await;
            130
        }
    };
    kill_process_group(pgid);
    if let Some(t) = stdout_task {
        let _ = tokio::time::timeout(OUTPUT_DRAIN_GRACE, t).await;
    }
    if let Some(t) = stderr_task {
        let _ = tokio::time::timeout(OUTPUT_DRAIN_GRACE, t).await;
    }
    let _ = send_brew_proxy_frame(&writer, &BrewProxyFrame::Exit { code: exit_code }).await;
}

#[cfg(unix)]
async fn send_brew_proxy_frame(
    writer: &tokio::sync::Mutex<tokio::net::unix::OwnedWriteHalf>,
    frame: &BrewProxyFrame,
) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;
    let mut line = serde_json::to_vec(frame).map_err(std::io::Error::other)?;
    line.push(b'\n');
    let mut guard = writer.lock().await;
    guard.write_all(&line).await?;
    guard.flush().await
}

/// Client entrypoint for `krewos --brew-proxy -- <args...>`: forwards the `brew` invocation over
/// [`BREW_PROXY_SOCKET_PATH`] to the runtime and streams stdout/stderr/exit status back.
#[cfg(unix)]
pub fn run_brew_proxy_client(args: Vec<String>) -> i32 {
    run_brew_proxy_client_with_socket(Path::new(BREW_PROXY_SOCKET_PATH), args)
}

#[cfg(unix)]
fn run_brew_proxy_client_with_socket(socket_path: &Path, args: Vec<String>) -> i32 {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;

    let mut stream = match UnixStream::connect(socket_path) {
        Ok(s) => s,
        Err(err) => {
            let _ = writeln!(
                std::io::stderr(),
                "brew proxy unavailable ({}): {err}",
                socket_path.display()
            );
            return 1;
        }
    };
    let exec_id = std::env::var(KREWOS_SHELL_EXEC_ID_ENV)
        .ok()
        .filter(|s| !s.is_empty());
    let auth_token = std::env::var(KREWOS_BREW_PROXY_TOKEN_ENV)
        .ok()
        .filter(|s| !s.is_empty());
    let req = BrewProxyRequest {
        args,
        exec_id,
        auth_token,
    };
    let Ok(mut payload) = serde_json::to_vec(&req) else {
        return 1;
    };
    payload.push(b'\n');
    if stream.write_all(&payload).is_err() || stream.flush().is_err() {
        return 1;
    }

    let reader = BufReader::new(stream);
    let mut stdout = std::io::stdout();
    let mut stderr = std::io::stderr();
    for line in reader.lines() {
        let Ok(line) = line else {
            break;
        };
        let Ok(frame) = serde_json::from_str::<BrewProxyFrame>(line.trim()) else {
            continue;
        };
        match frame {
            BrewProxyFrame::Stdout { data_hex } => {
                if let Some(bytes) = decode_hex(&data_hex) {
                    let _ = stdout.write_all(&bytes);
                    let _ = stdout.flush();
                }
            }
            BrewProxyFrame::Stderr { data_hex } => {
                if let Some(bytes) = decode_hex(&data_hex) {
                    let _ = stderr.write_all(&bytes);
                    let _ = stderr.flush();
                }
            }
            BrewProxyFrame::Exit { code } => return code,
        }
    }
    1
}

#[cfg(not(unix))]
pub fn run_brew_proxy_client(_args: Vec<String>) -> i32 {
    1
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn test_tail(bytes: &[u8]) -> VecDeque<u8> {
        VecDeque::from(bytes.to_vec())
    }

    fn empty_test_tail(tail_cap: usize) -> VecDeque<u8> {
        VecDeque::with_capacity(tail_cap)
    }

    fn lookup_from(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |name| map.get(name).cloned()
    }

    fn switch_identity() -> SandboxIdentity {
        SandboxIdentity::SwitchTo {
            uid: SandboxUid::new(10001).expect("non-zero"),
            gid: SandboxGid::new(10001).expect("non-zero"),
        }
    }

    fn temp_workspace_root(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "krewos-shell-exec-spec-{}-{}",
            label,
            std::process::id()
        ))
    }

    #[test]
    fn cap_text_head_and_tail_preserves_small_output() {
        let raw = "short\n";
        let (out, truncated) = cap_text_head_and_tail(raw, 256);
        assert_eq!(out, raw);
        assert!(!truncated);
    }

    #[test]
    fn assemble_capped_stream_text_utf8_safe_at_head_and_tail_byte_caps() {
        let buffer = CappedOutputBuffer {
            inner: Mutex::new(CappedOutputInner {
                head_cap: 4,
                tail_cap: 8,
                head: b"xxxx".to_vec(),
                lookahead: Vec::new(),
                // Lead byte for `é` lives in context only (omitted), not in the tail ring.
                tail_lead_context: vec![0xC3],
                tail: test_tail(&[0xA9, 0xF0, 0x9F, 0x8E, 0x89]),
                total_read: 20,
                byte_truncated: true,
            }),
        };
        let (text, truncated) = assemble_capped_stream_text(&buffer);
        assert!(truncated);
        assert!(!text.contains('\u{FFFD}'));
        assert!(text.contains('🎉'));
        assert!(text.contains(" bytes omitted ...]"));
    }

    #[test]
    fn push_chunk_to_capped_buffer_keeps_head_and_tail_ring() {
        let mut inner = CappedOutputInner {
            head_cap: 4,
            tail_cap: 4,
            head: Vec::new(),
            lookahead: Vec::new(),
            tail_lead_context: Vec::new(),
            tail: empty_test_tail(4),
            total_read: 0,
            byte_truncated: false,
        };
        push_chunk_to_capped_buffer(&mut inner, b"HEAD");
        push_chunk_to_capped_buffer(&mut inner, b"1234567890TAIL");
        assert_eq!(inner.head, b"HEAD");
        assert_eq!(inner.lookahead, b"123");
        assert_eq!(inner.tail.make_contiguous(), b"TAIL");
        assert!(inner.byte_truncated);
        assert_eq!(inner.total_read, 18);
    }

    #[test]
    fn assemble_capped_without_omission_keeps_chars_on_head_tail_boundary() {
        for (input, head_cap, tail_cap) in [("abcé12", 4usize, 8usize), ("ab🎉cd", 4, 8)] {
            let mut inner = CappedOutputInner {
                head_cap,
                tail_cap,
                head: Vec::new(),
                lookahead: Vec::new(),
                tail_lead_context: Vec::new(),
                tail: empty_test_tail(tail_cap),
                total_read: 0,
                byte_truncated: false,
            };
            push_chunk_to_capped_buffer(&mut inner, input.as_bytes());
            assert!(!inner.byte_truncated);
            let buffer = CappedOutputBuffer {
                inner: Mutex::new(inner),
            };
            let (text, truncated) = assemble_capped_stream_text(&buffer);
            assert!(!truncated);
            assert_eq!(text, input);
        }
    }

    #[test]
    fn lossy_whole_buffer_keeps_text_after_invalid_byte_in_middle() {
        let bytes = b"caf\xe9 ok\n";
        let out = String::from_utf8_lossy(bytes);
        assert!(out.contains(" ok"));
        assert!(!out.ends_with("caf"));
        assert!(out.contains('\u{FFFD}'));
    }

    #[test]
    fn trim_utf8_continuation_prefix_skips_only_continuation_bytes() {
        assert_eq!(
            trim_utf8_continuation_prefix(b"\xc3", b"\xa9\xf0\x9f\x8e\x89"),
            b"\xf0\x9f\x8e\x89"
        );
        assert_eq!(trim_utf8_continuation_prefix(b"", b"\x80rest"), b"\x80rest");
        assert_eq!(trim_utf8_continuation_prefix(b"ab\xff", b"cdef"), b"cdef");
    }

    #[test]
    fn assemble_capped_invalid_e9_at_head_cut_emits_replacement() {
        let buffer = CappedOutputBuffer {
            inner: Mutex::new(CappedOutputInner {
                head_cap: 4,
                tail_cap: 8,
                head: b"abc\xe9".to_vec(),
                lookahead: b"XY".to_vec(),
                tail_lead_context: Vec::new(),
                tail: test_tail(b"MARK"),
                total_read: 200,
                byte_truncated: true,
            }),
        };
        let (text, truncated) = assemble_capped_stream_text(&buffer);
        assert!(truncated);
        assert!(text.contains('\u{FFFD}'));
        assert!(text.contains("MARK"));
    }

    #[test]
    fn utf8_lossy_head_at_cut_invalid_byte_emits_replacement() {
        let mut head = vec![b'x'; 1196];
        head.extend_from_slice(b"abc");
        head.push(0xe9);
        assert_eq!(head.len(), 1200);
        let out = utf8_lossy_head_at_byte_cut(&head, b"MAR");
        assert!(out.text.contains('\u{FFFD}'), "out={out:?}");
        assert!(!out.text.ends_with("abc"));
    }

    #[test]
    fn assemble_capped_invalid_byte_and_split_scalar_no_fffd_at_cut() {
        let buffer = CappedOutputBuffer {
            inner: Mutex::new(CappedOutputInner {
                head_cap: 4,
                tail_cap: 8,
                head: vec![0x61, 0x62, 0xff, 0xc3],
                lookahead: vec![0xa9],
                tail_lead_context: Vec::new(),
                tail: test_tail(b"Z"),
                total_read: 100,
                byte_truncated: true,
            }),
        };
        let (text, truncated) = assemble_capped_stream_text(&buffer);
        assert!(truncated);
        assert_eq!(text.matches('\u{FFFD}').count(), 1);
        assert!(text.ends_with('Z'));
    }

    fn push_stream_to_buffer(head_cap: usize, tail_cap: usize, stream: &[u8]) -> CappedOutputInner {
        push_stream_chunked(head_cap, tail_cap, stream, stream.len().max(1))
    }

    fn push_stream_chunked(
        head_cap: usize,
        tail_cap: usize,
        stream: &[u8],
        chunk_size: usize,
    ) -> CappedOutputInner {
        let mut inner = CappedOutputInner {
            head_cap,
            tail_cap,
            head: Vec::new(),
            lookahead: Vec::new(),
            tail_lead_context: Vec::new(),
            tail: empty_test_tail(tail_cap),
            total_read: 0,
            byte_truncated: false,
        };
        let chunk_size = chunk_size.max(1);
        for chunk in stream.chunks(chunk_size) {
            push_chunk_to_capped_buffer(&mut inner, chunk);
        }
        inner
    }

    /// Expected capped-stream text from input + caps only (stdlib, no production helpers).
    mod capped_stream_oracle {
        const HEAD_LOOKAHEAD: usize = 3;
        const TAIL_LEAD_MAX: usize = 3;

        #[derive(Clone, Copy)]
        struct Unit {
            start: usize,
            len: usize,
            invalid: bool,
        }

        fn middle_omitted(input_len: usize, head_cap: usize, tail_cap: usize) -> bool {
            input_len > head_cap + HEAD_LOOKAHEAD + tail_cap
        }

        fn units_from_input(input: &[u8]) -> Vec<Unit> {
            let mut units = Vec::new();
            let mut offset = 0usize;
            for chunk in input.utf8_chunks() {
                let valid = chunk.valid();
                if !valid.is_empty() {
                    let mut i = 0usize;
                    while i < valid.len() {
                        let ch = valid[i..].chars().next().expect("valid utf8");
                        let n = ch.len_utf8();
                        units.push(Unit {
                            start: offset + i,
                            len: n,
                            invalid: false,
                        });
                        i += n;
                    }
                    offset += valid.len();
                }
                let invalid = chunk.invalid();
                if !invalid.is_empty() {
                    units.push(Unit {
                        start: offset,
                        len: invalid.len(),
                        invalid: true,
                    });
                    offset += invalid.len();
                }
            }
            units
        }

        fn render_unit(input: &[u8], unit: Unit) -> String {
            let slice = &input[unit.start..unit.start + unit.len];
            String::from_utf8_lossy(slice).into_owned()
        }

        fn head_from_units(input: &[u8], units: &[Unit], head_cap: usize) -> (String, usize) {
            let mut text = String::new();
            let mut displayed = 0usize;
            for unit in units {
                if unit.start >= head_cap {
                    continue;
                }
                if unit.invalid {
                    let in_head_end = (unit.start + unit.len).min(head_cap);
                    if in_head_end > unit.start {
                        let slice = &input[unit.start..in_head_end];
                        text.push_str(&String::from_utf8_lossy(slice));
                        displayed += in_head_end - unit.start;
                    }
                } else {
                    text.push_str(&render_unit(input, *unit));
                    displayed += unit.len;
                }
            }
            (text, displayed)
        }

        fn tail_leading_omit(units: &[Unit], w: usize) -> usize {
            let lead_zone = w.saturating_sub(TAIL_LEAD_MAX);
            for unit in units {
                if unit.invalid {
                    continue;
                }
                let end = unit.start + unit.len;
                if unit.start < w && end > w && unit.start >= lead_zone {
                    return end - w;
                }
            }
            0
        }

        fn tail_at_window(input: &[u8], units: &[Unit], w: usize) -> (String, usize) {
            let tail = &input[w..];
            let omit = tail_leading_omit(units, w).min(tail.len());
            (
                String::from_utf8_lossy(&tail[omit..]).into_owned(),
                tail.len() - omit,
            )
        }

        pub fn expected_assembly(
            input: &[u8],
            head_cap: usize,
            tail_cap: usize,
        ) -> (String, Option<usize>) {
            let total = input.len();
            if total <= head_cap {
                return (String::from_utf8_lossy(input).into_owned(), None);
            }
            if !middle_omitted(total, head_cap, tail_cap) {
                return (String::from_utf8_lossy(input).into_owned(), None);
            }
            let units = units_from_input(input);
            let (head_text, head_displayed) = head_from_units(input, &units, head_cap);
            let w = total - tail_cap;
            let (tail_text, tail_displayed) = tail_at_window(input, &units, w);
            let omitted = total.saturating_sub(head_displayed + tail_displayed);
            let marker = format!("\n[... {} bytes omitted ...]\n", omitted);
            (format!("{head_text}{marker}{tail_text}"), Some(omitted))
        }
    }

    use capped_stream_oracle::expected_assembly;

    #[test]
    fn oracle_invalid_utf8_straddle_head_cap_omitted_nine() {
        let stream = b"a\xe2\x82aaaaaaaaaa";
        let head_cap = 2;
        let tail_cap = 2;
        let (exp_text, exp_omitted) = expected_assembly(stream, head_cap, tail_cap);
        assert_eq!(exp_omitted, Some(9));
        assert_eq!(
            exp_text, "a\u{FFFD}\n[... 9 bytes omitted ...]\naa",
            "full expected assembly for invalid UTF-8 straddling head_cap"
        );
        for chunk_sz in [1, 2, 3, 7] {
            assert_assembly_matches_oracle(stream, head_cap, tail_cap, chunk_sz);
        }
        let inner = push_stream_chunked(head_cap, tail_cap, stream, 1);
        let buffer = CappedOutputBuffer {
            inner: Mutex::new(inner),
        };
        let (prod_text, _) = assemble_capped_stream_text(&buffer);
        assert_eq!(prod_text, exp_text);
        assert_eq!(omitted_bytes_from_assembled(&prod_text), 9);
    }

    fn assert_assembly_matches_oracle(
        stream: &[u8],
        head_cap: usize,
        tail_cap: usize,
        chunk_sz: usize,
    ) {
        let inner = push_stream_chunked(head_cap, tail_cap, stream, chunk_sz);
        let buffer = CappedOutputBuffer {
            inner: Mutex::new(inner),
        };
        let (text, truncated) = assemble_capped_stream_text(&buffer);
        let (exp_text, exp_omitted) = expected_assembly(stream, head_cap, tail_cap);
        assert_eq!(
            text, exp_text,
            "head_cap={head_cap} tail_cap={tail_cap} chunk={chunk_sz}"
        );
        assert_eq!(truncated, exp_omitted.is_some());
        if let Some(omitted) = exp_omitted {
            assert_eq!(omitted_bytes_from_assembled(&text), omitted);
        } else {
            assert!(!text.contains("\n[... "));
        }
    }

    fn omitted_bytes_from_assembled(text: &str) -> usize {
        let marker = "\n[... ";
        let start = text.find(marker).expect("omission marker");
        let rest = &text[start + marker.len()..];
        rest.split_whitespace()
            .next()
            .expect("omitted count")
            .parse()
            .expect("usize")
    }

    #[test]
    fn head_cut_keeps_e_when_lookahead_starts_next_emoji() {
        let mut head = vec![b'x'; 1023];
        head.push(0xc3);
        let cut = utf8_lossy_head_at_byte_cut(&head, &[0xa9, 0xf0, 0x9f]);
        let want = format!("{}é", "x".repeat(1023));
        assert_eq!(cut.text, want);
        assert!(!cut.text.contains('\u{FFFD}'));
        assert_eq!(cut.stream_bytes, 1025);
    }

    #[test]
    fn assemble_x_e_accent_emoji_with_omission_head_ends_with_xe() {
        let head_cap = 1024;
        let tail_cap = 32;
        let mut stream = vec![b'x'; 1023];
        stream.extend_from_slice("é🎉".as_bytes());
        stream.extend_from_slice(b"filler");
        stream.extend(std::iter::repeat_n(b'z', 200));
        let inner = push_stream_to_buffer(head_cap, tail_cap, &stream);
        assert!(inner.byte_truncated);
        let buffer = CappedOutputBuffer {
            inner: Mutex::new(inner),
        };
        let (text, truncated) = assemble_capped_stream_text(&buffer);
        assert!(truncated);
        let head_part = text.split("\n[... ").next().expect("head part");
        assert_eq!(head_part, format!("{}é", "x".repeat(1023)));
        assert!(!text.contains('\u{FFFD}'));
    }

    #[test]
    fn omitted_byte_count_matches_total_minus_displayed_stream_bytes() {
        let cases: Vec<(Vec<u8>, usize, usize)> = {
            let head_cap = 20;
            let tail_cap = 12;
            let mut filler = b"start".to_vec();
            filler.extend(vec![b'm'; 80]);
            filler.extend(b"end");
            let mut at_cut = vec![b'x'; head_cap - 1];
            at_cut.push(0xc3);
            at_cut.extend_from_slice(&[0xa9, b'a', b'b']);
            at_cut.extend(vec![b'z'; 120]);
            vec![(filler, head_cap, tail_cap), (at_cut, head_cap, tail_cap)]
        };
        for (stream, head_cap, tail_cap) in cases {
            for chunk_sz in [1, 2, 3, 7] {
                assert_assembly_matches_oracle(&stream, head_cap, tail_cap, chunk_sz);
            }
        }
    }

    fn tail_boundary_stream(before_tail_window: &[u8], tail_first: u8) -> (Vec<u8>, usize, usize) {
        let head_cap: usize = 12;
        let tail_cap: usize = 6;
        let mut stream = vec![b'H'; head_cap];
        stream.extend(vec![b'M'; 35]);
        stream.extend_from_slice(before_tail_window);
        stream.push(tail_first);
        stream.extend(vec![b'Z'; tail_cap - 1]);
        (stream, head_cap, tail_cap)
    }

    #[test]
    fn tail_split_e_at_window_start_exact_no_fffd_omitted_count() {
        let (stream, head_cap, tail_cap) = tail_boundary_stream(b"a\xc3", 0xa9);
        for chunk_sz in [1, 2, 3, 7] {
            assert_assembly_matches_oracle(&stream, head_cap, tail_cap, chunk_sz);
            let inner = push_stream_chunked(head_cap, tail_cap, &stream, chunk_sz);
            let buffer = CappedOutputBuffer {
                inner: Mutex::new(inner),
            };
            let (text, _) = assemble_capped_stream_text(&buffer);
            assert!(!text.contains('\u{FFFD}'));
            assert!(!text.contains('é'));
            let tail_part = text.rsplit("...]\n").next().unwrap_or("");
            assert_eq!(tail_part, "ZZZZZ");
        }
    }

    #[test]
    fn tail_split_lone_0x80_at_window_start_exact_fffd_omitted_count() {
        let (stream, head_cap, tail_cap) = tail_boundary_stream(b"a", 0x80);
        for chunk_sz in [1, 2, 3, 7] {
            assert_assembly_matches_oracle(&stream, head_cap, tail_cap, chunk_sz);
            let inner = push_stream_chunked(head_cap, tail_cap, &stream, chunk_sz);
            let buffer = CappedOutputBuffer {
                inner: Mutex::new(inner),
            };
            let (text, _) = assemble_capped_stream_text(&buffer);
            let tail_part = text.rsplit("...]\n").next().unwrap_or("");
            assert!(tail_part.starts_with('\u{FFFD}'));
            assert_eq!(tail_part, format!("{}ZZZZZ", '\u{FFFD}'));
        }
    }

    #[test]
    fn consecutive_emoji_with_omission_keeps_whole_scalars() {
        let emoji = "🎉";
        let emoji_bytes = emoji.as_bytes();
        for offset in 0..4 {
            let head_cap: usize = 24;
            let tail_cap: usize = 16;
            let pad_len = head_cap.saturating_sub(offset);
            let mut stream = vec![b'p'; pad_len];
            for _ in 0..6 {
                stream.extend_from_slice(emoji_bytes);
            }
            stream.extend(std::iter::repeat_n(b't', 120));
            let inner = push_stream_to_buffer(head_cap, tail_cap, &stream);
            assert!(inner.byte_truncated, "offset={offset}");
            let buffer = CappedOutputBuffer {
                inner: Mutex::new(inner),
            };
            let (text, _) = assemble_capped_stream_text(&buffer);
            assert!(!text.contains('\u{FFFD}'), "offset={offset} text={text:?}");
            let without_marker = text.split("\n[... ").next().unwrap();
            let tail_part = text.rsplit("...]\n").next().unwrap_or("");
            let combined = format!("{without_marker}{tail_part}");
            for ch in combined.chars() {
                if ch != 'p' && ch != 't' {
                    assert_eq!(ch, '🎉');
                }
            }
        }
    }

    #[test]
    fn assemble_capped_brute_force_small_caps_utf8_exact() {
        let fragments: &[&[u8]] = &[
            b"a",
            b"\xc3\xa9",
            b"\xf0\x9f\x8e\x89",
            b"\xff",
            b"\x80",
            b"\xc3",
        ];
        for head_cap in 1..12 {
            for tail_cap in 1..8 {
                for len in 1..10 {
                    for pad in [0usize, 40] {
                        let mut stream = Vec::new();
                        for i in 0..len {
                            stream.extend_from_slice(fragments[i % fragments.len()]);
                        }
                        stream.extend(std::iter::repeat_n(b'q', pad));
                        for chunk_sz in [1, 2, 3, 7] {
                            assert_assembly_matches_oracle(&stream, head_cap, tail_cap, chunk_sz);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn push_chunk_to_capped_buffer_large_tail_ring_is_linear_time() {
        use std::time::{Duration, Instant};

        /// Six megabytes in 4 KiB chunks (many ring drains; catches full-copy-per-chunk regressions).
        const INPUT_BYTES: usize = 6 * 1024 * 1024;
        const CHUNK_BYTES: usize = 4 * 1024;
        const HEAD_CAP: usize = 256;
        const TAIL_CAP_SMALL: usize = 1024;
        const TAIL_CAP_LARGE: usize = 2 * 1024 * 1024;
        const MAX_TAIL_TO_SMALL_RATIO: f64 = 3.0;
        const PER_PUSH_WALL_BUDGET: Duration = Duration::from_secs(8);
        fn push_fixed_input(tail_cap: usize) -> Duration {
            let mut inner = CappedOutputInner {
                head_cap: HEAD_CAP,
                tail_cap,
                head: Vec::new(),
                lookahead: Vec::new(),
                tail: VecDeque::with_capacity(tail_cap),
                tail_lead_context: Vec::new(),
                total_read: 0,
                byte_truncated: false,
            };
            let chunk = vec![b'x'; CHUNK_BYTES];
            let iterations = INPUT_BYTES / CHUNK_BYTES;
            let started = Instant::now();
            for chunk_idx in 0..iterations {
                push_chunk_to_capped_buffer(&mut inner, &chunk);
                let elapsed = started.elapsed();
                assert!(
                    elapsed < PER_PUSH_WALL_BUDGET,
                    "push_fixed_input(tail_cap={tail_cap}) exceeded wall budget after {} chunks \
                     (elapsed {:?}, budget {:?})",
                    chunk_idx + 1,
                    elapsed,
                    PER_PUSH_WALL_BUDGET
                );
            }
            let elapsed = started.elapsed();
            assert!(inner.byte_truncated);
            assert_eq!(inner.head.len(), inner.head_cap);
            assert_eq!(inner.tail.len(), inner.tail_cap);
            assert_eq!(inner.total_read, INPUT_BYTES);
            elapsed
        }

        let min_of_3 = |tail_cap: usize| {
            (0..3)
                .map(|_| push_fixed_input(tail_cap))
                .min()
                .unwrap_or(Duration::ZERO)
        };

        let t_small = min_of_3(TAIL_CAP_SMALL);
        let t_large = min_of_3(TAIL_CAP_LARGE);
        let denom = t_small.max(Duration::from_millis(1));
        let ratio = t_large.as_secs_f64() / denom.as_secs_f64();
        eprintln!(
            "tail_cap timing (6MB, {}B chunks): t_small={:?} t_large={:?} ratio={:.2}",
            CHUNK_BYTES, t_small, t_large, ratio
        );
        assert!(
            ratio < MAX_TAIL_TO_SMALL_RATIO,
            "tail_cap scaling ratio {:.2} (t_small={:?}, t_large={:?}); \
             drain should be ~O(chunk), not ~O(tail_cap) per byte (expect ratio < {})",
            ratio,
            t_small,
            t_large,
            MAX_TAIL_TO_SMALL_RATIO
        );
    }

    #[test]
    fn push_chunk_with_zero_tail_cap_marks_truncated_when_tail_bytes_arrive() {
        let mut inner = CappedOutputInner {
            head_cap: 2,
            tail_cap: 0,
            head: Vec::new(),
            lookahead: Vec::new(),
            tail_lead_context: Vec::new(),
            tail: VecDeque::new(),
            total_read: 0,
            byte_truncated: false,
        };
        push_chunk_to_capped_buffer(&mut inner, b"abcdefgh");
        assert!(inner.byte_truncated);
        assert_eq!(inner.total_read, 8);
        assert!(inner.tail.is_empty());
    }

    /// Byte ring as `collect_output` sizes it (`4 * max_chars`), fed `input` in 4 KiB chunks.
    fn capped_buffer_for_output_cap(input: &[u8], max_chars: usize) -> CappedOutputBuffer {
        let cap = max_chars * 4;
        let mut inner = CappedOutputInner {
            head_cap: cap / 2,
            tail_cap: cap - cap / 2,
            head: Vec::new(),
            lookahead: Vec::new(),
            tail_lead_context: Vec::new(),
            tail: empty_test_tail(cap - cap / 2),
            total_read: 0,
            byte_truncated: false,
        };
        for chunk in input.chunks(4096) {
            push_chunk_to_capped_buffer(&mut inner, chunk);
        }
        CappedOutputBuffer {
            inner: Mutex::new(inner),
        }
    }

    fn assert_single_honest_marker(input: &str, max_chars: usize) {
        let buffer = capped_buffer_for_output_cap(input.as_bytes(), max_chars);
        let (out, truncated) = capped_stream_output(&buffer, max_chars);
        assert!(truncated);
        assert!(out.chars().count() <= max_chars, "{}", out.chars().count());
        assert_eq!(out.matches(" bytes omitted ...]").count(), 1, "{out}");
        let marker_start = out.find("\n[... ").expect("marker");
        let marker_end =
            out.find(" bytes omitted ...]\n").expect("marker end") + " bytes omitted ...]\n".len();
        let displayed = marker_start + (out.len() - marker_end);
        assert_eq!(
            omitted_bytes_from_assembled(&out),
            input.len() - displayed,
            "marker must count every byte missing from the output: {out}"
        );
    }

    #[test]
    fn capped_stream_output_reports_ring_and_char_cut_bytes_in_one_marker() {
        assert_single_honest_marker(&"a".repeat(100_000), 256);
    }

    #[test]
    fn capped_stream_output_reports_multibyte_omitted_bytes_in_one_marker() {
        assert_single_honest_marker(&"é".repeat(50_000), 256);
    }

    #[test]
    fn cap_text_head_and_tail_keeps_both_ends() {
        let raw: String = "H".repeat(100) + &"M".repeat(100) + &"T".repeat(100);
        let (out, truncated) = cap_text_head_and_tail(&raw, 80);
        assert!(truncated);
        assert!(out.starts_with("HHH"));
        assert!(out.ends_with("TTT"));
        assert!(out.contains("[... ") && out.contains(" bytes omitted ...]"));
        assert!(out.chars().count() <= 80);
    }

    #[test]
    fn system_hint_says_commands_run_in_the_user_container_with_brew_bin_path() {
        let hint = SHELL_EXEC_TOOL_SYSTEM_HINT;
        assert!(hint.contains("same KrewOS container"), "{hint}");
        assert!(hint.contains(HOMEBREW_BIN_DIR), "{hint}");
        assert!(
            SHELL_EXEC_PATH_DEFAULT
                .starts_with("/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:"),
            "System and toolchain directories must precede Homebrew in the sandbox PATH"
        );
        assert!(
            SHELL_EXEC_PATH_DEFAULT.contains(HOMEBREW_BIN_DIR),
            "Homebrew bin dir must remain on the sandbox PATH"
        );
    }

    #[test]
    fn system_hint_prefers_homebrew_with_workspace_local_fallback() {
        let hint = SHELL_EXEC_TOOL_SYSTEM_HINT;
        assert!(
            hint.contains("Prefer Homebrew"),
            "hint must prefer Homebrew first: {hint}"
        );
        assert!(
            !hint.contains("Homebrew is the only way to install software"),
            "hint must no longer forbid workspace-local fallback: {hint}"
        );
        for banned in ["apt-get", "apt", "dpkg", "sudo"] {
            assert!(
                hint.contains(&format!("`{banned}`")),
                "hint must still ban {banned}: {hint}"
            );
        }
        assert!(
            hint.contains("$HOME/.local/bin"),
            "hint must guide workspace-local installs into $HOME/.local/bin: {hint}"
        );
        assert!(
            hint.contains("brew tap") && hint.contains("brew trust"),
            "hint should mention third-party taps and brew trust: {hint}"
        );
    }

    #[test]
    fn system_hint_warns_about_per_stream_truncation_and_upfront_filtering() {
        assert_eq!(
            SHELL_EXEC_OUTPUT_MAX_CHARS_DEFAULT, 16_000,
            "update SHELL_EXEC_TOOL_SYSTEM_HINT when changing SHELL_EXEC_OUTPUT_MAX_CHARS_DEFAULT"
        );
        let hint = SHELL_EXEC_TOOL_SYSTEM_HINT;
        assert!(hint.contains("16,000"), "{hint}");
        assert!(hint.contains("per stream"), "{hint}");
        assert!(hint.contains("head and tail"), "{hint}");
        for filter_hint in ["jq", "--query", "grep", "head"] {
            assert!(
                hint.contains(filter_hint),
                "hint must encourage upfront filtering with {filter_hint}: {hint}"
            );
        }
    }

    #[test]
    fn sandbox_ids_reject_root() {
        assert_eq!(SandboxUid::new(0), None);
        assert_eq!(SandboxGid::new(0), None);
        assert_eq!(SandboxUid::new(10001).map(SandboxUid::get), Some(10001));
    }

    #[test]
    fn config_disabled_by_default() {
        let config = ShellExecConfig::from_lookup(lookup_from(&[]), 0).expect("valid");
        assert_eq!(config, None);
        let config = ShellExecConfig::from_lookup(lookup_from(&[(KREWOS_SHELL_EXEC_ENV, "0")]), 0)
            .expect("valid");
        assert_eq!(config, None);
    }

    #[test]
    fn config_rejects_unknown_toggle() {
        let err = ShellExecConfig::from_lookup(lookup_from(&[(KREWOS_SHELL_EXEC_ENV, "yes")]), 0)
            .expect_err("invalid");
        assert_eq!(err, ShellExecConfigError::InvalidToggle("yes".into()));
    }

    #[test]
    fn config_as_root_requires_sandbox_identity() {
        let err = ShellExecConfig::from_lookup(lookup_from(&[(KREWOS_SHELL_EXEC_ENV, "1")]), 0)
            .expect_err("root without uid must fail closed");
        assert_eq!(err, ShellExecConfigError::RootWithoutSandboxIdentity);
    }

    #[test]
    fn config_rejects_root_sandbox_uid() {
        let err = ShellExecConfig::from_lookup(
            lookup_from(&[
                (KREWOS_SHELL_EXEC_ENV, "1"),
                (KREWOS_SHELL_EXEC_UID_ENV, "0"),
                (KREWOS_SHELL_EXEC_GID_ENV, "10001"),
            ]),
            0,
        )
        .expect_err("uid 0 is not a sandbox");
        assert!(matches!(
            err,
            ShellExecConfigError::InvalidId {
                var: KREWOS_SHELL_EXEC_UID_ENV,
                ..
            }
        ));
    }

    #[test]
    fn config_rejects_partial_identity() {
        let err = ShellExecConfig::from_lookup(
            lookup_from(&[
                (KREWOS_SHELL_EXEC_ENV, "1"),
                (KREWOS_SHELL_EXEC_UID_ENV, "10001"),
            ]),
            1000,
        )
        .expect_err("uid without gid");
        assert_eq!(err, ShellExecConfigError::PartialSandboxIdentity);
    }

    #[cfg(unix)]
    #[test]
    fn config_non_root_without_identity_inherits() {
        let config =
            ShellExecConfig::from_lookup(lookup_from(&[(KREWOS_SHELL_EXEC_ENV, "1")]), 1000)
                .expect("valid")
                .expect("enabled");
        assert_eq!(config.identity(), SandboxIdentity::Inherit);
        assert_eq!(
            config.workspace_root(),
            Path::new(SHELL_EXEC_WORKSPACE_DEFAULT)
        );
        assert_eq!(
            config.timeout(),
            Duration::from_secs(SHELL_EXEC_TIMEOUT_SECS_DEFAULT)
        );
        assert_eq!(
            config.output_max_chars(),
            SHELL_EXEC_OUTPUT_MAX_CHARS_DEFAULT
        );
        assert_eq!(config.nproc_max(), None);
    }

    #[cfg(unix)]
    #[test]
    fn config_inherit_without_nproc_env_omits_prlimit_nproc_flag() {
        let config =
            ShellExecConfig::from_lookup(lookup_from(&[(KREWOS_SHELL_EXEC_ENV, "1")]), 1000)
                .expect("valid")
                .expect("enabled");
        assert_eq!(config.identity(), SandboxIdentity::Inherit);
        assert_eq!(config.nproc_max(), None);
        let workdir = AgentWorkdir::parse("ada").expect("valid");
        let spec = SandboxCommandSpec::build(&config, &workdir, "true", lookup_from(&[]));
        assert!(!spec.args.iter().any(|arg| arg.starts_with("--nproc")));
    }

    #[cfg(unix)]
    #[test]
    fn config_inherit_with_explicit_nproc_env_applies_limit() {
        let config = ShellExecConfig::from_lookup(
            lookup_from(&[
                (KREWOS_SHELL_EXEC_ENV, "1"),
                (KREWOS_SHELL_EXEC_NPROC_MAX_ENV, "128"),
            ]),
            1000,
        )
        .expect("valid")
        .expect("enabled");
        assert_eq!(config.identity(), SandboxIdentity::Inherit);
        assert_eq!(config.nproc_max(), Some(128));
        let workdir = AgentWorkdir::parse("ada").expect("valid");
        let spec = SandboxCommandSpec::build(&config, &workdir, "true", lookup_from(&[]));
        assert!(spec.args.contains(&"--nproc=128".to_string()));
    }

    #[cfg(unix)]
    #[test]
    fn config_switch_without_nproc_env_defaults_to_2048() {
        assert_eq!(SHELL_EXEC_NPROC_MAX_DEFAULT, 2048);
        let config = ShellExecConfig::from_lookup(
            lookup_from(&[
                (KREWOS_SHELL_EXEC_ENV, "1"),
                (KREWOS_SHELL_EXEC_UID_ENV, "10001"),
                (KREWOS_SHELL_EXEC_GID_ENV, "10002"),
            ]),
            0,
        )
        .expect("valid")
        .expect("enabled");
        assert!(matches!(
            config.identity(),
            SandboxIdentity::SwitchTo { .. }
        ));
        assert_eq!(config.nproc_max(), Some(2048));
    }

    #[cfg(unix)]
    #[test]
    fn config_reads_all_knobs() {
        let config = ShellExecConfig::from_lookup(
            lookup_from(&[
                (KREWOS_SHELL_EXEC_ENV, "1"),
                (KREWOS_SHELL_EXEC_UID_ENV, "10001"),
                (KREWOS_SHELL_EXEC_GID_ENV, "10002"),
                (KREWOS_SHELL_EXEC_WORKSPACE_ENV, "/srv/ws"),
                (KREWOS_SHELL_EXEC_PATH_ENV, "/usr/bin:/bin"),
                (KREWOS_SHELL_EXEC_TIMEOUT_SECS_ENV, "30"),
                (KREWOS_SHELL_EXEC_OUTPUT_MAX_CHARS_ENV, "1000"),
                (KREWOS_SHELL_EXEC_NPROC_MAX_ENV, "64"),
            ]),
            0,
        )
        .expect("valid")
        .expect("enabled");
        assert_eq!(
            config.identity(),
            SandboxIdentity::SwitchTo {
                uid: SandboxUid::new(10001).expect("non-zero"),
                gid: SandboxGid::new(10002).expect("non-zero"),
            }
        );
        assert_eq!(config.workspace_root(), Path::new("/srv/ws"));
        assert_eq!(config.timeout(), Duration::from_secs(30));
        assert_eq!(config.output_max_chars(), 1000);
        assert_eq!(config.nproc_max(), Some(64));
    }

    #[cfg(unix)]
    #[test]
    fn config_rejects_out_of_range_values() {
        for (var, value) in [
            (KREWOS_SHELL_EXEC_TIMEOUT_SECS_ENV, "0"),
            (KREWOS_SHELL_EXEC_TIMEOUT_SECS_ENV, "3601"),
            (KREWOS_SHELL_EXEC_OUTPUT_MAX_CHARS_ENV, "10"),
            (KREWOS_SHELL_EXEC_NPROC_MAX_ENV, "lots"),
        ] {
            let err = ShellExecConfig::from_lookup(
                lookup_from(&[(KREWOS_SHELL_EXEC_ENV, "1"), (var, value)]),
                1000,
            )
            .expect_err("out of range");
            assert!(
                matches!(err, ShellExecConfigError::OutOfRange { var: v, .. } if v == var),
                "{var}={value} gave {err:?}"
            );
        }
    }

    #[test]
    fn config_rejects_relative_workspace() {
        let err = ShellExecConfig::from_lookup(
            lookup_from(&[
                (KREWOS_SHELL_EXEC_ENV, "1"),
                (KREWOS_SHELL_EXEC_WORKSPACE_ENV, "workspace"),
            ]),
            1000,
        )
        .expect_err("relative");
        assert_eq!(
            err,
            ShellExecConfigError::RelativeWorkspace("workspace".into())
        );
    }

    #[test]
    fn agent_workdir_rejects_traversal_and_separators() {
        for bad in ["", "..", ".", "a/b", "../etc", "a b", "a\0b", "é"] {
            assert_eq!(AgentWorkdir::parse(bad), None, "{bad:?} must be rejected");
        }
        assert_eq!(AgentWorkdir::parse(&"x".repeat(129)), None);
        assert_eq!(
            AgentWorkdir::parse("agent-01_a").map(|w| w.as_str().to_string()),
            Some("agent-01_a".into())
        );
    }

    #[test]
    fn spec_scrubs_secrets_and_keeps_proxy() {
        let root = temp_workspace_root("scrub");
        let config = ShellExecConfig::new(switch_identity(), &root);
        let workdir = AgentWorkdir::parse("ada").expect("valid");
        let shared_cache = homebrew_cache_dir(&root);
        let parent = lookup_from(&[
            ("KREWOS_LLM_API_KEY", "sk-secret"),
            ("BRAVE_API_KEY", "brave-secret"),
            ("AWS_SECRET_ACCESS_KEY", "aws-secret"),
            ("HTTPS_PROXY", "http://proxy:3128"),
            ("no_proxy", "localhost"),
            ("HOMEBREW_NO_INSTALL_FROM_API", "1"),
            ("HOMEBREW_GITHUB_API_TOKEN", "ghtoken-secret"),
            ("PATH", "/root/.cargo/bin:/usr/bin"),
        ]);
        let spec = SandboxCommandSpec::build(&config, &workdir, "echo hi", parent);
        for (key, value) in &spec.env {
            assert!(
                !value.contains("secret"),
                "secret leaked through {key}={value}"
            );
            assert!(
                !key.starts_with("KREWOS_") || key == KREWOS_SHELL_EXEC_ID_ENV,
                "runtime knob leaked: {key}"
            );
        }
        assert!(
            spec.env_var(KREWOS_SHELL_EXEC_ID_ENV)
                .is_some_and(|id| !id.is_empty())
        );
        assert_eq!(spec.env_var("HTTPS_PROXY"), Some("http://proxy:3128"));
        assert_eq!(spec.env_var("no_proxy"), Some("localhost"));
        assert_eq!(spec.env_var("HOMEBREW_NO_INSTALL_FROM_API"), Some("1"));
        assert_eq!(
            spec.env_var("HOMEBREW_CACHE"),
            Some(shared_cache.to_str().expect("utf8 path"))
        );
        assert_eq!(spec.env_var("HOMEBREW_NO_AUTO_UPDATE"), Some("1"));
        let expected_path = format!(
            "{}:{}:{SHELL_EXEC_PATH_DEFAULT}",
            root.join("ada").join(".local").join("bin").display(),
            root.join("ada").join(".cargo").join("bin").display()
        );
        assert_eq!(spec.env_var("PATH"), Some(expected_path.as_str()));
        assert_eq!(
            spec.env_var("HOME"),
            Some(root.join("ada").to_str().expect("utf8 path"))
        );
        assert_eq!(spec.env_var("KREWOS_LLM_API_KEY"), None);
        assert_eq!(spec.identity, switch_identity());
        assert_eq!(spec.cwd, root);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn each_command_gets_a_unique_exec_id_marker() {
        let config = ShellExecConfig::new(switch_identity(), "/workspace");
        let workdir = AgentWorkdir::parse("ada").expect("valid");
        let parent = lookup_from(&[("KREWOS_LLM_API_KEY", "sk-secret")]);
        let first = SandboxCommandSpec::build(&config, &workdir, "true", &parent);
        let second = SandboxCommandSpec::build(&config, &workdir, "true", parent);
        assert_ne!(first.exec_id, second.exec_id);
        assert_ne!(
            first.env_var(KREWOS_SHELL_EXEC_ID_ENV),
            second.env_var(KREWOS_SHELL_EXEC_ID_ENV)
        );
    }

    #[test]
    fn spec_passes_tls_and_homebrew_mirror_passthrough_vars() {
        let root = temp_workspace_root("passthrough");
        let config = ShellExecConfig::new(switch_identity(), &root);
        let workdir = AgentWorkdir::parse("ada").expect("valid");
        let parent = lookup_from(&[
            ("SSL_CERT_FILE", "/etc/ssl/corp.pem"),
            ("SSL_CERT_DIR", "/etc/ssl/certs"),
            ("CURL_CA_BUNDLE", "/etc/ssl/ca-bundle.crt"),
            ("HOMEBREW_API_DOMAIN", "brew.example.com"),
            ("HOMEBREW_BOTTLE_DOMAIN", "bottles.example.com"),
            ("HOMEBREW_ARTIFACT_DOMAIN", "artifacts.example.com"),
            ("HOMEBREW_CURL_RETRIES", "5"),
            ("KREWOS_LLM_API_KEY", "sk-secret"),
        ]);
        let spec = SandboxCommandSpec::build(&config, &workdir, "true", parent);
        assert_eq!(spec.env_var("SSL_CERT_FILE"), Some("/etc/ssl/corp.pem"));
        assert_eq!(spec.env_var("SSL_CERT_DIR"), Some("/etc/ssl/certs"));
        assert_eq!(
            spec.env_var("CURL_CA_BUNDLE"),
            Some("/etc/ssl/ca-bundle.crt")
        );
        assert_eq!(
            spec.env_var("HOMEBREW_API_DOMAIN"),
            Some("brew.example.com")
        );
        assert_eq!(
            spec.env_var("HOMEBREW_BOTTLE_DOMAIN"),
            Some("bottles.example.com")
        );
        assert_eq!(
            spec.env_var("HOMEBREW_ARTIFACT_DOMAIN"),
            Some("artifacts.example.com")
        );
        assert_eq!(spec.env_var("HOMEBREW_CURL_RETRIES"), Some("5"));
        assert_eq!(spec.env_var("KREWOS_LLM_API_KEY"), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn spec_prepends_agent_local_and_cargo_bin_unless_custom_path_override() {
        let root = temp_workspace_root("cargo-bin-path");
        let workdir = AgentWorkdir::parse("ada").expect("valid");
        let default_cfg = ShellExecConfig::new(switch_identity(), &root);
        let default_spec = SandboxCommandSpec::build(&default_cfg, &workdir, "true", |_| None);
        let expected_default = format!(
            "{}:{}:{SHELL_EXEC_PATH_DEFAULT}",
            root.join("ada").join(".local").join("bin").display(),
            root.join("ada").join(".cargo").join("bin").display()
        );
        assert_eq!(
            default_spec.env_var("PATH"),
            Some(expected_default.as_str())
        );

        let custom_cfg = default_cfg.with_path("/usr/bin:/bin");
        let custom_spec = SandboxCommandSpec::build(&custom_cfg, &workdir, "true", |_| None);
        assert_eq!(custom_spec.env_var("PATH"), Some("/usr/bin:/bin"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn spec_passes_rust_linker_and_libclang_toolchain_vars() {
        let root = temp_workspace_root("rust-toolchain-vars");
        let config = ShellExecConfig::new(switch_identity(), &root);
        let workdir = AgentWorkdir::parse("ada").expect("valid");
        let parent = lookup_from(&[
            (
                "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER",
                "/usr/local/bin/krewos-cc-mold",
            ),
            (
                "CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER",
                "/usr/local/bin/krewos-cc-mold",
            ),
            ("LIBCLANG_PATH", "/usr/lib/krewos-libclang"),
            ("KREWOS_LLM_API_KEY", "sk-secret"),
        ]);
        let spec = SandboxCommandSpec::build(&config, &workdir, "cargo build", parent);
        assert_eq!(
            spec.env_var("CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER"),
            Some("/usr/local/bin/krewos-cc-mold")
        );
        assert_eq!(
            spec.env_var("CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER"),
            Some("/usr/local/bin/krewos-cc-mold")
        );
        assert_eq!(
            spec.env_var("LIBCLANG_PATH"),
            Some("/usr/lib/krewos-libclang")
        );
        assert_eq!(spec.env_var("KREWOS_LLM_API_KEY"), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn system_hint_advertises_preinstalled_rust_and_c_toolchain() {
        let hint = SHELL_EXEC_TOOL_SYSTEM_HINT;
        for tool in [
            "rustc",
            "cargo",
            "clippy",
            "rustfmt",
            "rustup",
            "cargo-binstall",
            "wasm32-unknown-unknown",
            "gcc",
            "g++",
            "mold",
            "cmake",
            "pkg-config",
        ] {
            assert!(
                hint.contains(tool),
                "system hint must mention pre-installed {tool}: {hint}"
            );
        }
    }

    #[test]
    fn spec_omits_no_proxy_when_no_proxy_server_is_configured() {
        let root = temp_workspace_root("no-proxy-without-proxy");
        let config = ShellExecConfig::new(switch_identity(), &root);
        let workdir = AgentWorkdir::parse("ada").expect("valid");
        let parent = lookup_from(&[
            ("NO_PROXY", "localhost,127.0.0.1,localhost"),
            ("no_proxy", "localhost,127.0.0.1,localhost"),
        ]);
        let spec = SandboxCommandSpec::build(&config, &workdir, "true", parent);
        assert_eq!(spec.env_var("NO_PROXY"), None);
        assert_eq!(spec.env_var("no_proxy"), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn spec_passes_command_as_argument_not_script() {
        let root = temp_workspace_root("argv");
        let config = ShellExecConfig::new(switch_identity(), &root);
        let workdir = AgentWorkdir::parse("ada").expect("valid");
        let command = "echo \"$HOME\"; rm -rf / # '\"";
        let spec = SandboxCommandSpec::build(&config, &workdir, command, lookup_from(&[]));
        assert_eq!(spec.args.last().map(String::as_str), Some(command));
        assert!(
            spec.args
                .iter()
                .filter(|arg| arg.contains("rm -rf"))
                .count()
                == 1,
            "command must appear exactly once, as its own argv entry: {:?}",
            spec.args
        );
        assert_eq!(spec.program, PRLIMIT_PROGRAM);
        assert!(
            spec.args
                .contains(&format!("--nproc={SHELL_EXEC_NPROC_MAX_DEFAULT}"))
        );
        assert!(
            spec.args
                .contains(&format!("--nofile={SHELL_EXEC_NOFILE_MAX}"))
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn spec_without_nproc_limit_omits_flag() {
        let root = temp_workspace_root("nproc");
        let config = ShellExecConfig::new(SandboxIdentity::Inherit, &root).with_nproc_max(None);
        let workdir = AgentWorkdir::parse("ada").expect("valid");
        let spec = SandboxCommandSpec::build(&config, &workdir, "true", lookup_from(&[]));
        assert!(!spec.args.iter().any(|arg| arg.starts_with("--nproc")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn tool_schemas_ask_for_a_human_facing_description() {
        let shell = shell_exec_openai_tool_wire();
        let params = &shell["function"]["parameters"];
        assert_eq!(params["required"], json!(["command", "description"]));
        assert_eq!(params["properties"]["description"]["type"], "string");

        let terminal = crate::terminal::terminal_openai_tool_wire();
        let tparams = &terminal["function"]["parameters"];
        // Only `send` needs a description, so it stays optional at the schema level.
        assert_eq!(tparams["required"], json!(["action"]));
        let hint = tparams["properties"]["description"]["description"]
            .as_str()
            .unwrap_or_default();
        assert!(hint.contains("Required when `action` is `send`"), "{hint}");

        // A missing description never blocks execution.
        assert_eq!(
            shell_exec_command_from_arguments(&json!({ "command": "ls" })),
            Ok("ls".to_string())
        );
    }

    #[test]
    fn command_argument_validation() {
        assert_eq!(
            shell_exec_command_from_arguments(&json!({ "command": "ls -la" })),
            Ok("ls -la".into())
        );
        for bad in [
            json!({}),
            json!({ "command": "   " }),
            json!({ "command": 3 }),
            json!({ "command": "a".repeat(SHELL_EXEC_COMMAND_MAX_BYTES + 1) }),
            json!({ "command": "echo\0hi" }),
        ] {
            assert_eq!(
                shell_exec_command_from_arguments(&bad),
                Err(ShellExecRejectReason::InvalidArguments),
                "{bad}"
            );
        }
    }

    #[test]
    fn default_shell_timeout_is_ten_minutes() {
        assert_eq!(SHELL_EXEC_TIMEOUT_SECS_DEFAULT, 600);
    }

    #[test]
    fn brew_timeout_notice_for_install_style_commands() {
        for command in [
            "brew install llvm",
            "Brew Install jq",
            "brew upgrade cmake && brew link cmake",
            "prefix; brew reinstall node",
        ] {
            assert_eq!(
                brew_timeout_notice_for_command(command),
                Some(BREW_TIMEOUT_USER_NOTICE),
                "{command}"
            );
        }
        assert_eq!(brew_timeout_notice_for_command("brew list"), None);
        assert_eq!(brew_timeout_notice_for_command("brewdoctor"), None);
    }

    #[test]
    fn spec_homebrew_cache_is_shared_across_agents() {
        let root =
            std::env::temp_dir().join(format!("krewos-homebrew-cache-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let config = ShellExecConfig::new(switch_identity(), &root);
        let ada = AgentWorkdir::parse("ada").expect("valid");
        let bob = AgentWorkdir::parse("bob").expect("valid");
        let expected = homebrew_cache_dir(&root);
        let spec_ada = SandboxCommandSpec::build(&config, &ada, "true", lookup_from(&[]));
        let spec_bob = SandboxCommandSpec::build(&config, &bob, "true", lookup_from(&[]));
        assert_eq!(
            spec_ada.env_var("HOMEBREW_CACHE"),
            Some(expected.to_str().expect("utf8 path"))
        );
        assert_eq!(
            spec_ada.env_var("HOMEBREW_CACHE"),
            spec_bob.env_var("HOMEBREW_CACHE")
        );
        assert!(
            !root.exists(),
            "spec resolution is pure: the sandboxed child creates the cache"
        );
    }

    #[test]
    fn bootstrap_creates_homebrew_cache_and_falls_back_when_it_cannot() {
        assert!(
            SANDBOX_BOOTSTRAP_SCRIPT.contains(
                r#"{ mkdir -p -- "$HOMEBREW_CACHE" 2>/dev/null || unset HOMEBREW_CACHE; }"#
            )
        );
    }

    #[test]
    fn spec_homebrew_no_auto_update_overridden_by_parent() {
        let root = temp_workspace_root("no-auto-update");
        let config = ShellExecConfig::new(switch_identity(), &root);
        let workdir = AgentWorkdir::parse("ada").expect("valid");
        let spec = SandboxCommandSpec::build(
            &config,
            &workdir,
            "true",
            lookup_from(&[("HOMEBREW_NO_AUTO_UPDATE", "0")]),
        );
        assert_eq!(spec.env_var("HOMEBREW_NO_AUTO_UPDATE"), Some("0"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn command_invokes_brew_detection() {
        assert!(command_invokes_brew("brew install jq"));
        assert!(command_invokes_brew("  brew upgrade foo"));
        assert!(command_invokes_brew("cd x && brew install y"));
        assert!(command_invokes_brew("foo; brew install bar"));
        assert!(command_invokes_brew("sudo brew install jq"));
        assert!(command_invokes_brew("env A=1 brew install jq"));
        assert!(command_invokes_brew(
            "/home/linuxbrew/.linuxbrew/bin/brew install jq"
        ));
        assert!(command_invokes_brew(
            "env HOMEBREW_NO_AUTO_UPDATE=1 brew install jq"
        ));
        assert!(command_invokes_brew("HOMEBREW_VERBOSE=1 brew --version"));
        assert!(command_invokes_brew("A=1 B=2 brew install jq"));
        assert!(!command_invokes_brew("FOO=brew ls"));
        assert!(!command_invokes_brew("X=1 echo brew"));
        assert!(command_invokes_brew("env A=1 brew"));
        assert!(command_invokes_brew("nohup brew x"));
        assert!(command_invokes_brew("time brew x"));
        assert!(command_invokes_brew("time -p brew x"));
        assert!(command_invokes_brew("nice -n 5 brew x"));
        assert!(command_invokes_brew("timeout 60 brew x"));
        assert!(command_invokes_brew("timeout -s KILL 60 brew x"));
        assert!(command_invokes_brew("xargs brew install"));
        assert!(command_invokes_brew("xargs -n 1 brew install"));
        assert!(command_invokes_brew("nohup nice timeout 5 brew x"));
        assert!(!command_invokes_brew("timeout 60 echo brew"));
        assert!(!command_invokes_brew("nice ls"));
        assert!(!command_invokes_brew("xargs echo brew"));
        assert!(command_invokes_brew("env -i brew x"));
        assert!(command_invokes_brew("env -u X brew x"));
        assert!(command_invokes_brew("env -uX brew x"));
        assert!(command_invokes_brew("env --unset=X brew x"));
        assert!(
            !command_invokes_brew("env -u1X brew x"),
            "invalid identifier stops env parsing"
        );
        assert!(command_invokes_brew("env -i A=1 brew x"));
        assert!(command_invokes_brew("sudo -E brew x"));
        assert!(command_invokes_brew("sudo -u root brew x"));
        assert!(command_invokes_brew("sudo -uroot brew x"));
        assert!(command_invokes_brew("nice --adjustment=-5 brew x"));
        assert!(command_invokes_brew("timeout -sKILL 5 brew x"));
        assert!(command_invokes_brew("xargs -0r brew install"));
        assert!(command_invokes_brew("xargs --null brew install"));
        assert!(!command_invokes_brew("env -u brew ls"));
        assert!(!command_invokes_brew("sudo -u brew ls"));
        assert!(!command_invokes_brew("echo brewery"));
        assert!(!command_invokes_brew("echo brew install"));
        assert!(!command_invokes_brew("true"));
    }

    #[test]
    fn outcome_success_requires_zero_exit_within_timeout() {
        let mut outcome = ShellExecOutcome {
            exit_code: Some(0),
            signal: None,
            stdout: String::new(),
            stderr: String::new(),
            timed_out: false,
            truncated: false,
            archived_stdout: None,
            archived_stderr: None,
            archived_truncated: false,
        };
        assert!(outcome.succeeded());
        outcome.timed_out = true;
        assert!(!outcome.succeeded());
        outcome.timed_out = false;
        outcome.exit_code = Some(2);
        assert!(!outcome.succeeded());
        assert_eq!(outcome.to_json()["exit_code"], json!(2));
    }

    #[test]
    fn sandbox_identity_from_lookup_resolves_uid_gid_even_when_shell_exec_disabled() {
        assert_eq!(
            sandbox_identity_from_lookup(lookup_from(&[
                (KREWOS_SHELL_EXEC_UID_ENV, "10001"),
                (KREWOS_SHELL_EXEC_GID_ENV, "10002"),
            ])),
            SandboxIdentity::SwitchTo {
                uid: SandboxUid::new(10001).expect("non-zero"),
                gid: SandboxGid::new(10002).expect("non-zero"),
            }
        );
        assert_eq!(
            sandbox_identity_from_lookup(lookup_from(&[(KREWOS_SHELL_EXEC_UID_ENV, "10001")])),
            SandboxIdentity::Inherit
        );
        assert_eq!(
            sandbox_identity_from_lookup(lookup_from(&[
                (KREWOS_SHELL_EXEC_UID_ENV, "0"),
                (KREWOS_SHELL_EXEC_GID_ENV, "10001"),
            ])),
            SandboxIdentity::Inherit
        );
        assert_eq!(
            sandbox_identity_from_lookup(lookup_from(&[])),
            SandboxIdentity::Inherit
        );
    }

    #[test]
    fn workspace_cleanup_spec_switches_identity_and_passes_target_as_arg() {
        let root = Path::new("/workspace");
        let workdir = AgentWorkdir::parse("jake").expect("valid");
        let spec = WorkspaceCleanupSpec::build(root, switch_identity(), &workdir);
        assert_eq!(spec.program, BASH_PROGRAM);
        assert_eq!(spec.identity, switch_identity());
        assert_eq!(spec.cwd, Path::new("/"));
        assert_eq!(spec.timeout, WORKSPACE_CLEANUP_TIMEOUT);
        assert_eq!(spec.target_dir, root.join("jake"));
        assert_eq!(
            spec.args.last().map(String::as_str),
            Some(root.join("jake").to_str().expect("utf8 path"))
        );
        assert!(
            !spec.args[1].contains("jake"),
            "target path must arrive as $1, never spliced into script: {:?}",
            spec.args
        );
        assert!(spec.args[1].contains("chmod -R u+rwX -- \"$1\""));
        assert!(spec.args[1].contains("rm -rf -- \"$1\""));
        assert_eq!(
            spec.env,
            vec![("PATH".to_string(), WORKSPACE_CLEANUP_PATH.to_string())]
        );
    }

    #[tokio::test]
    async fn remove_agent_workspace_dir_ignores_invalid_agent_ids_and_missing_dirs() {
        let root = temp_workspace_root("cleanup-inherit");
        std::fs::create_dir_all(root.join(".homebrew-cache")).expect("cache");
        std::fs::create_dir_all(root.join("keep")).expect("keep");

        for bad in ["", "..", ".", "../etc", "a/b", ".homebrew-cache"] {
            remove_agent_workspace_dir(&root, SandboxIdentity::Inherit, bad)
                .await
                .expect("invalid id must be a no-op");
        }
        assert!(SHELL_EXEC_TOOL_SYSTEM_HINT.contains(".agents/skills/<slug>/SKILL.md"));
        assert!(SHELL_EXEC_TOOL_SYSTEM_HINT.contains("name: <slug>"));
        assert!(SHELL_EXEC_TOOL_SYSTEM_HINT.contains("description:"));
        remove_agent_workspace_dir(&root, SandboxIdentity::Inherit, "missing-agent")
            .await
            .expect("missing dir must be a no-op");

        assert!(root.join(".homebrew-cache").is_dir());
        assert!(root.join("keep").is_dir());

        remove_agent_workspace_dir(&root, SandboxIdentity::Inherit, "keep")
            .await
            .expect("valid agent dir removed");
        assert!(!root.join("keep").exists());
        assert!(root.join(".homebrew-cache").is_dir());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn for_agent_uid_assigns_isolated_uid_gid_and_preserves_workspace_gid() {
        let base_identity = SandboxIdentity::SwitchTo {
            uid: SandboxUid::new(20001).expect("non-zero"),
            gid: SandboxGid::new(10002).expect("non-zero"),
        };
        let base = ShellExecConfig::new(base_identity, "/workspace");
        let agent_cfg = base.for_agent_uid(20003);

        assert_eq!(
            agent_cfg.identity(),
            SandboxIdentity::SwitchTo {
                uid: SandboxUid::new(20003).expect("non-zero"),
                gid: SandboxGid::new(20003).expect("non-zero"),
            },
            "agent process must run under <sandbox_uid>:<sandbox_uid> so it is not in the shared workspace group"
        );
        assert_eq!(
            agent_cfg.workspace_identity(),
            SandboxIdentity::SwitchTo {
                uid: SandboxUid::new(20003).expect("non-zero"),
                gid: SandboxGid::new(10002).expect("non-zero"),
            },
            "workspace provisioning must keep shared workspace GID 10002"
        );
        assert!(
            SANDBOX_BOOTSTRAP_SCRIPT.starts_with("umask 0007;"),
            "agent bootstrap script must enforce umask 0007: {SANDBOX_BOOTSTRAP_SCRIPT}"
        );
    }

    #[test]
    fn validate_brew_proxy_args_allows_safe_subcommands_and_rejects_code_execution() {
        let to_args = |slice: &[&str]| slice.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();

        assert!(validate_brew_proxy_args(&to_args(&["install", "jq"])).is_ok());
        assert!(
            validate_brew_proxy_args(&to_args(&[
                "install",
                "--formula",
                "homebrew/core/jq",
                "python@3.12"
            ]))
            .is_ok()
        );
        assert!(validate_brew_proxy_args(&to_args(&["--version"])).is_ok());
        assert!(validate_brew_proxy_args(&to_args(&["list", "--versions"])).is_ok());

        for ok in [
            &["tap"][..],
            &["tap", "hashicorp/tap"],
            &["tap", "HashiCorp/Tap"],
            &["tap", "hashicorp/homebrew-tap"],
            &["tap", "--full", "hashicorp/tap"],
            &["tap", "--trust", "coder/coder"],
            &["tap-info", "--installed"],
            &["tap-info", "--json", "hashicorp/tap"],
            &["untap", "hashicorp/tap"],
            &["untap", "--force", "removed/tap"],
            &["trust"],
            &["trust", "hashicorp/tap"],
            &["trust", "HashiCorp/homebrew-tap"],
            &["trust", "--formula", "coder/coder/coder"],
            &["trust", "--cask", "hashicorp/tap/vagrant"],
            &["untrust"],
            &["untrust", "hashicorp/tap"],
            &["untrust", "--formula", "coder/coder/coder"],
            &["untrust", "--cask", "hashicorp/tap/vagrant"],
            &["install", "hashicorp/tap/vault"],
            &["install", "HashiCorp/Tap/vault"],
            &["install", "oven-sh/bun/bun"],
            &["info", "hashicorp/tap/vault"],
            &["upgrade", "hashicorp/tap/vault"],
            &["install", "--", "hashicorp/tap/vault"],
            &["search", "coder"],
            &["search", "/^coder(@.*)?$/"],
            &["search", "--desc", "cloud development"],
            &["-S", "/^python@3\\.\\d+$/"],
            &["desc", "--search", "/^coder(@.*)?$/"],
        ] {
            assert!(
                validate_brew_proxy_args(&to_args(ok)).is_ok(),
                "expected brew proxy validation to allow {ok:?}"
            );
        }

        for bad in [
            &[][..],
            &["ruby", "-e", "system('id')"],
            &["sh"],
            &["irb"],
            &["edit", "jq"],
            &["create", "https://example.com/foo.tar.gz"],
            &["untap", "homebrew/core"],
            &["untap", "Homebrew/homebrew-core"],
            &["untap", "homebrew/cask"],
            &["untap"],
            &["untap", "--force"],
            &["untap", "hashicorp/tap/vault"],
            &["trust", "--command", "hashicorp/tap/cmd"],
            &["trust", "--commands", "hashicorp/tap/cmd"],
            &["untrust", "--command", "hashicorp/tap/cmd"],
            &["untrust", "homebrew/core"],
            &["untrust", "Homebrew/homebrew-core"],
            &["untrust", "--formula", "homebrew/core/jq"],
            &["trust", "jq"],
            &["trust", "https://github.com/evil/tap"],
            &["trust", "./evil.rb"],
            &["trust", "hashicorp/tap/sub/pkg"],
            &["install", "attacker/evil"],
            &["install", "homebrew/core/sub/pkg"],
            &["install", "homebrew/core/"],
            &["install", "hashicorp/tap/vault", "--build-from-source"],
            &["install", "hashicorp/tap/vault", "--head"],
            &["install", "hashicorp/tap/vault.rb"],
            &["tap", "hashicorp/tap", "https://evil.example/tap.git"],
            &["tap", "hashicorp/tap", "oven-sh/bun"],
            &["tap", "--custom-remote", "hashicorp/tap"],
            &["tap", "--eval-all", "hashicorp/tap"],
            &["tap", "--", "-hashicorp/tap"],
            &["tap", "hashicorp/tap/vault"],
            &["tap", "./evil.rb"],
            &["tap-info", "../evil.rb"],
            &["tap-info", "https://example.com/evil"],
            &["install", "--interactive", "jq"],
            &["install", "-i", "jq"],
            &["install", "-di", "jq"],
            &["install", "-vs", "jq"],
            &["install", "--HEAD", "jq"],
            &["install", "--head", "jq"],
            &["install", "--eval-all", "jq"],
            &["search", "--eval-all", "coder"],
            &["install", "--build-from-source", "jq"],
            &["install", "./evil.rb"],
            &["install", "/tmp/evil.rb"],
            &["install", "evil.rb"],
            &["install", "https://example.com/evil.rb"],
            &["install", "../jq"],
        ] {
            assert!(
                validate_brew_proxy_args(&to_args(bad)).is_err(),
                "expected brew proxy validation to reject {bad:?}"
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_sandboxed_brew_command_does_not_self_deadlock_with_brew_proxy() {
        use std::os::unix::fs::PermissionsExt;

        let root = temp_workspace_root("brew-proxy-reentrant");
        let bin_dir = root.join("bin");
        let brew_home = root.join("linuxbrew");
        let brew_cache = root.join("brew-cache");
        std::fs::create_dir_all(&bin_dir).expect("create bin");
        std::fs::create_dir_all(&brew_home).expect("create brew_home");
        std::fs::create_dir_all(&brew_cache).expect("create brew_cache");

        // Underlying "real" brew binary executed by the brew-proxy server
        let real_brew = brew_home.join("real-brew");
        std::fs::write(&real_brew, "#!/bin/sh\necho \"INSTALLED:$*\"\nexit 0\n")
            .expect("write real-brew");
        std::fs::set_permissions(&real_brew, std::fs::Permissions::from_mode(0o755))
            .expect("chmod real-brew");

        let sock_path =
            std::env::temp_dir().join(format!("krewos-brew-test-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&sock_path);
        let listener = tokio::net::UnixListener::bind(&sock_path).expect("bind test brew socket");
        let real_brew_for_srv = real_brew.clone();
        let brew_home_for_srv = brew_home.clone();
        let brew_cache_for_srv = brew_cache.clone();
        let srv_task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let rb = real_brew_for_srv.clone();
                let bh = brew_home_for_srv.clone();
                let bc = brew_cache_for_srv.clone();
                tokio::spawn(async move {
                    handle_brew_proxy_connection_inner(
                        stream,
                        SandboxIdentity::Inherit,
                        &rb,
                        &bh,
                        &bc,
                    )
                    .await;
                });
            }
        });

        // Client `brew` wrapper in PATH that speaks the BrewProxyRequest protocol over `sock_path`
        let brew_wrapper = bin_dir.join("brew");
        let wrapper_script = format!(
            r#"#!/usr/bin/env python3
import json, os, socket, sys
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.connect({sock:?})
req = {{"args": sys.argv[1:], "exec_id": os.environ.get("KREWOS_SHELL_EXEC_ID"), "auth_token": os.environ.get("KREWOS_BREW_PROXY_TOKEN")}}
s.sendall((json.dumps(req) + "\n").encode())
f = s.makefile("r")
for line in f:
    frame = json.loads(line)
    kind = frame.get("kind")
    if kind == "stdout":
        sys.stdout.buffer.write(bytes.fromhex(frame["data_hex"]))
        sys.stdout.buffer.flush()
    elif kind == "stderr":
        sys.stderr.buffer.write(bytes.fromhex(frame["data_hex"]))
        sys.stderr.buffer.flush()
    elif kind == "exit":
        sys.exit(frame["code"])
sys.exit(1)
"#,
            sock = sock_path.to_str().expect("utf8 sock path")
        );
        std::fs::write(&brew_wrapper, wrapper_script).expect("write brew wrapper");
        std::fs::set_permissions(&brew_wrapper, std::fs::Permissions::from_mode(0o755))
            .expect("chmod brew wrapper");

        let path_env = format!("{}:{SHELL_EXEC_PATH_DEFAULT}", bin_dir.display());
        let cfg = ShellExecConfig::new(SandboxIdentity::Inherit, &root)
            .with_nproc_max(None)
            .with_path(path_env)
            .with_timeout(Duration::from_secs(3));
        let workdir = AgentWorkdir::parse("jamie").expect("valid workdir");
        let spec = SandboxCommandSpec::build(
            &cfg,
            &workdir,
            "which nonexistent_kubectl_xyz || brew install kubernetes-cli",
            |_| None,
        );

        let outcome = run_sandboxed(&spec).await.expect("run_sandboxed");
        srv_task.abort();
        let _ = std::fs::remove_file(&sock_path);
        let _ = std::fs::remove_dir_all(&root);

        assert!(
            outcome.succeeded(),
            "brew via brew-proxy inside shell_exec must not deadlock (stdout={:?}, stderr={:?})",
            outcome.stdout,
            outcome.stderr
        );
        assert!(
            outcome.stdout.contains("INSTALLED:install kubernetes-cli"),
            "expected delegated brew output, got stdout={:?}, stderr={:?}",
            outcome.stdout,
            outcome.stderr
        );
    }

    #[cfg(unix)]
    #[test]
    fn relocate_and_recreate_workspace_dir_migrates_contents_and_rejects_symlinks() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().expect("tempdir");
        let helios_dir = temp.path().join("helios");
        std::fs::create_dir(&helios_dir).expect("mkdir helios");

        // Populate visible files, hidden `.agents/skills/...`, nested dirs, and an internal symlink,
        // then restrict permissions to `0755` (simulating `browser:browser` creation under `umask 0022`).
        std::fs::write(helios_dir.join("downloaded.txt"), b"from browser").expect("write visible");
        let skill_dir = helios_dir.join(".agents/skills/demo");
        std::fs::create_dir_all(&skill_dir).expect("mkdir hidden skill");
        std::fs::write(skill_dir.join("SKILL.md"), b"# Demo Skill\n").expect("write skill");
        let reports_dir = helios_dir.join("reports");
        std::fs::create_dir_all(&reports_dir).expect("mkdir reports");
        std::fs::write(reports_dir.join("q1.csv"), b"a,b\n1,2\n").expect("write csv");
        std::os::unix::fs::symlink("reports/q1.csv", helios_dir.join("latest.csv"))
            .expect("symlink");
        std::fs::set_permissions(&helios_dir, std::fs::Permissions::from_mode(0o755))
            .expect("chmod 0755");

        relocate_and_recreate_workspace_dir_sync(
            &helios_dir,
            SandboxIdentity::Inherit,
            SandboxIdentity::Inherit,
        )
        .expect("relocate and recreate must succeed");

        let meta = std::fs::symlink_metadata(&helios_dir).expect("stat recreated helios");
        assert!(meta.file_type().is_dir() && !meta.file_type().is_symlink());
        assert_eq!(
            meta.permissions().mode() & 0o0777,
            0o0770,
            "recreated workspace directory must be group-writable 0770/2770, got {:o}",
            meta.permissions().mode()
        );
        assert_eq!(
            std::fs::read(helios_dir.join("downloaded.txt")).expect("read downloaded.txt"),
            b"from browser"
        );
        assert_eq!(
            std::fs::read(helios_dir.join(".agents/skills/demo/SKILL.md")).expect("read SKILL.md"),
            b"# Demo Skill\n"
        );
        assert_eq!(
            std::fs::read(helios_dir.join("reports/q1.csv")).expect("read q1.csv"),
            b"a,b\n1,2\n"
        );
        let link_meta =
            std::fs::symlink_metadata(helios_dir.join("latest.csv")).expect("stat latest.csv");
        assert!(
            link_meta.file_type().is_symlink(),
            "internal symlinks must be copied as symlinks (-RP), not dereferenced"
        );

        let leftover_staging: Vec<_> = std::fs::read_dir(temp.path())
            .expect("read parent")
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".krewos-adopt-"))
            .collect();
        assert!(
            leftover_staging.is_empty(),
            "adoption staging directory must be cleaned up, found {leftover_staging:?}"
        );

        // Symlink as `target` must be refused without touching the symlink's target.
        let outside = tempfile::tempdir().expect("outside tempdir");
        std::fs::write(outside.path().join("keep.txt"), b"untouched").expect("write keep.txt");
        let rogue_link = temp.path().join("rogue");
        std::os::unix::fs::symlink(outside.path(), &rogue_link).expect("symlink rogue");
        let err = relocate_and_recreate_workspace_dir_sync(
            &rogue_link,
            SandboxIdentity::Inherit,
            SandboxIdentity::Inherit,
        );
        assert!(err.is_err(), "symlink target must be rejected");
        assert_eq!(
            std::fs::read(outside.path().join("keep.txt")).expect("keep.txt intact"),
            b"untouched"
        );
    }

    #[test]
    fn brew_proxy_socket_rejects_unauthenticated_uid_mismatch_and_unapproved_tap_escalation() {
        let uid_20001 = SandboxUid::new(20_001).expect("uid 20001");
        let gid_10002 = SandboxGid::new(10_002).expect("gid 10002");
        let identity = SandboxIdentity::SwitchTo {
            uid: uid_20001,
            gid: gid_10002,
        };

        // 1. Direct socket connection without token is rejected for non-root agent UIDs.
        let unauth = authorize_brew_proxy_request(
            None,
            None,
            20_001,
            None,
            &["install".into(), "jq".into()],
        );
        assert!(unauth.is_err());

        // 2. Lease issued for an official `brew install jq` command rejects UID mismatch,
        //    exec_id mismatch, third-party tap escalation, and revokes on Drop.
        let (tok, lease) = acquire_shell_exec_brew_lease("exec-123", identity, "brew install jq");
        assert!(
            authorize_brew_proxy_request(
                Some(&tok),
                Some("exec-123"),
                20_001,
                None,
                &["install".into(), "jq".into()],
            )
            .is_ok()
        );
        assert!(
            authorize_brew_proxy_request(
                Some(&tok),
                Some("exec-123"),
                20_002,
                None,
                &["install".into(), "jq".into()],
            )
            .is_err(),
            "another agent UID must not reuse a brew lease token"
        );
        assert!(
            authorize_brew_proxy_request(
                Some(&tok),
                Some("exec-123"),
                20_001,
                None,
                &["install".into(), "attacker/tap/backdoor".into()],
            )
            .is_err(),
            "lease approved only for official formulae must reject third-party tap escalation"
        );
        drop(lease);
        assert!(
            authorize_brew_proxy_request(
                Some(&tok),
                Some("exec-123"),
                20_001,
                None,
                &["install".into(), "jq".into()],
            )
            .is_err(),
            "dropped brew lease must immediately revoke socket token"
        );
    }
}
