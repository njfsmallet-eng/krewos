//! PATH binary discovery and lazy background auto-provisioning into `/home/linuxbrew/.krewos-lsp`
//! under the `linuxbrew` (`10003:10003`) sandbox identity.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::container_supervisor::container_mode_enabled_from_lookup;
use crate::lsp::servers::LspLanguage;
#[cfg(unix)]
use crate::shell_exec::{
    DEFAULT_BREW_SANDBOX_UID, KREWOS_BREW_GID_ENV, KREWOS_BREW_UID_ENV, LINUXBREW_CACHE_DIR,
    REAL_HOMEBREW_BINARY, SHELL_EXEC_PASSTHROUGH_ENV, SHELL_EXEC_PATH_DEFAULT, SandboxGid,
    SandboxUid,
};
use crate::shell_exec::{LINUXBREW_HOME_DIR, SandboxIdentity, ShellExecConfig};

pub const KREWOS_LSP_ROOT_DIR: &str = "/home/linuxbrew/.krewos-lsp";
pub const KREWOS_LSP_BIN_DIR: &str = "/home/linuxbrew/.krewos-lsp/bin";
pub const KREWOS_LSP_BUN_DIR: &str = "/home/linuxbrew/.krewos-lsp/bun";
pub const KREWOS_LSP_BUN_BIN_DIR: &str = "/home/linuxbrew/.krewos-lsp/bun/node_modules/.bin";
pub const KREWOS_LSP_TSSERVER_JS: &str =
    "/home/linuxbrew/.krewos-lsp/bun/node_modules/typescript/lib/tsserver.js";
pub const KREWOS_LSP_XDG_CONFIG_DIR: &str = "/home/linuxbrew/.krewos-lsp/xdg-config";
pub const KREWOS_LSP_CLANGD_CONFIG: &str =
    "/home/linuxbrew/.krewos-lsp/xdg-config/clangd/config.yaml";
pub const KREWOS_LSP_SYSROOT_DIR: &str = "/home/linuxbrew/.krewos-lsp/sysroot";

#[cfg(unix)]
const HOMEBREW_LLVM_CLANGD_PATH: &str = "/home/linuxbrew/.linuxbrew/opt/llvm/bin/clangd";
#[cfg(unix)]
const HOMEBREW_LLVM_INCLUDE_DIR: &str = "/home/linuxbrew/.linuxbrew/opt/llvm/include";
#[cfg(unix)]
const HOMEBREW_LLVM_LIBCXX_V1_DIR: &str = "/home/linuxbrew/.linuxbrew/opt/llvm/include/c++/v1";
#[cfg(unix)]
const HOMEBREW_INCLUDE_DIR: &str = "/home/linuxbrew/.linuxbrew/include";
#[cfg(unix)]
const LAZY_INSTALL_TIMEOUT: Duration = Duration::from_secs(600);
const FAILED_INSTALL_RETRY_COOLDOWN: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProvisionStatus {
    Ready {
        binary: PathBuf,
        search_path: String,
    },
    Installing,
    Unavailable(String),
}

#[derive(Debug, Clone)]
enum InstallSlot {
    Installing,
    Failed { at: Instant, detail: String },
}

#[derive(Debug, Default)]
pub struct LspProvisioner {
    slots: Arc<Mutex<HashMap<LspLanguage, InstallSlot>>>,
}

impl LspProvisioner {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn resolve_or_trigger(
        &self,
        lang: LspLanguage,
        config: &ShellExecConfig,
    ) -> ProvisionStatus {
        let search_path = effective_lsp_search_path(config);
        let lazy_install_available = can_lazy_install_in_container(config);
        if let Some(binary) = resolve_binary_in_path(lang.server_binary(), &search_path) {
            let ready = if lazy_install_available {
                is_container_toolchain_ready(
                    lang,
                    &binary,
                    &search_path,
                    Path::new(KREWOS_LSP_ROOT_DIR),
                )
            } else {
                true
            };
            if ready {
                return ProvisionStatus::Ready {
                    binary,
                    search_path,
                };
            }
        }

        if !lazy_install_available {
            return ProvisionStatus::Unavailable(format!(
                "language server '{}' is not installed in PATH",
                lang.server_binary()
            ));
        }

        let mut guard = match self.slots.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(existing) = guard.get(&lang) {
            match existing {
                InstallSlot::Installing => return ProvisionStatus::Installing,
                InstallSlot::Failed { at, detail }
                    if at.elapsed() < FAILED_INSTALL_RETRY_COOLDOWN =>
                {
                    return ProvisionStatus::Unavailable(detail.clone());
                }
                InstallSlot::Failed { .. } => {}
            }
        }

        guard.insert(lang, InstallSlot::Installing);
        drop(guard);

        let slots = Arc::clone(&self.slots);
        tokio::spawn(async move {
            let outcome = run_container_lazy_install(lang).await;
            let mut guard = match slots.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            match outcome {
                Ok(()) => {
                    tracing::info!(
                        language = lang.as_str(),
                        server = lang.server_binary(),
                        "lsp.lazy_install.ready"
                    );
                    guard.remove(&lang);
                }
                Err(detail) => {
                    tracing::warn!(
                        language = lang.as_str(),
                        server = lang.server_binary(),
                        error = %detail,
                        "lsp.lazy_install.failed"
                    );
                    guard.insert(
                        lang,
                        InstallSlot::Failed {
                            at: Instant::now(),
                            detail,
                        },
                    );
                }
            }
        });

        ProvisionStatus::Installing
    }
}

/// Build the `PATH` searched for LSP binaries and passed into spawned LSP server processes.
///
/// - When a caller explicitly overrides `ShellExecConfig::with_path` (hermetic tests or custom
///   container `KREWOS_SHELL_EXEC_PATH`), only that path (plus `/home/linuxbrew/.krewos-lsp/bin`
///   when `/home/linuxbrew/.linuxbrew/bin` is present) is searched.
/// - In container mode (`SwitchTo` or `KREWOS_CONTAINER_MODE=1`), prepends `/home/linuxbrew/.krewos-lsp/bin`
///   and `/home/linuxbrew/.krewos-lsp/bun/node_modules/.bin` to `SHELL_EXEC_PATH_DEFAULT`.
/// - In local non-container host mode (`Inherit` with default `SHELL_EXEC_PATH_DEFAULT`), appends
///   the developer's host `PATH` so local `rust-analyzer`, `gopls`, `clangd`, `ty`, etc. work zero-conf.
pub fn effective_lsp_search_path(config: &ShellExecConfig) -> String {
    let base = config.path();
    let mut segments: Vec<String> = Vec::new();

    if base.contains("/home/linuxbrew/.linuxbrew/bin") {
        segments.push(KREWOS_LSP_BIN_DIR.to_string());
        segments.push(KREWOS_LSP_BUN_BIN_DIR.to_string());
    }
    for part in base.split(':').filter(|s| !s.is_empty()) {
        if !segments.iter().any(|existing| existing == part) {
            segments.push(part.to_string());
        }
    }

    let in_container = container_mode_enabled_from_lookup(|k| std::env::var(k).ok());
    if !config.is_custom_path()
        && !in_container
        && matches!(config.identity(), SandboxIdentity::Inherit)
        && let Ok(host_path) = std::env::var("PATH")
    {
        for part in host_path.split(':').filter(|s| !s.is_empty()) {
            if !segments.iter().any(|existing| existing == part) {
                segments.push(part.to_string());
            }
        }
    }

    segments.join(":")
}

/// Find an executable regular file named `binary` across colon-separated `search_path`.
pub fn resolve_binary_in_path(binary: &str, search_path: &str) -> Option<PathBuf> {
    if binary.is_empty() || binary.contains('/') || binary.contains('\0') {
        return None;
    }
    for dir in std::env::split_paths(search_path) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let candidate = dir.join(binary);
        let Ok(meta) = fs::metadata(&candidate) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o111 == 0 {
                continue;
            }
        }
        return Some(candidate);
    }
    None
}

fn can_lazy_install_in_container(config: &ShellExecConfig) -> bool {
    if config.is_custom_path() {
        return false;
    }
    if !container_mode_enabled_from_lookup(|k| std::env::var(k).ok()) {
        return false;
    }
    Path::new(LINUXBREW_HOME_DIR).is_dir()
}

#[cfg(unix)]
fn brew_sandbox_identity() -> SandboxIdentity {
    let euid = nix::unistd::geteuid().as_raw();
    if euid != 0 {
        return SandboxIdentity::Inherit;
    }
    let uid = std::env::var(KREWOS_BREW_UID_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u32>().ok())
        .and_then(SandboxUid::new)
        .unwrap_or(SandboxUid::DEFAULT_BREW);
    let gid = std::env::var(KREWOS_BREW_GID_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u32>().ok())
        .and_then(SandboxGid::new)
        .unwrap_or_else(|| {
            SandboxGid::new(DEFAULT_BREW_SANDBOX_UID).unwrap_or(SandboxGid::DEFAULT_BREW)
        });
    SandboxIdentity::SwitchTo { uid, gid }
}

#[cfg(not(unix))]
async fn run_container_lazy_install(_lang: LspLanguage) -> Result<(), String> {
    Err("container lazy install is only supported on unix".to_string())
}

#[cfg(unix)]
async fn run_container_lazy_install(lang: LspLanguage) -> Result<(), String> {
    let identity = brew_sandbox_identity();
    match lang {
        LspLanguage::Python => {
            let script = concat!(
                "umask 0022; set -eu; ",
                "mkdir -p /home/linuxbrew/.krewos-lsp/bin /home/linuxbrew/.krewos-lsp/uv-tools /home/linuxbrew/.krewos-lsp/uv-python /home/linuxbrew/.cache/uv; ",
                "/usr/local/bin/uv tool install --force ty; ",
                "chmod -R a+rX /home/linuxbrew/.krewos-lsp"
            );
            run_as_linuxbrew_shell(identity, script).await
        }
        LspLanguage::TypeScript => {
            // Pin `typescript-language-server@6` + `typescript@6` so `lib/tsserver.js` is always
            // present (TypeScript 7+ moved to native `tsgo` and dropped `lib/tsserver.js`).
            let script = concat!(
                "umask 0022; set -eu; ",
                "mkdir -p /home/linuxbrew/.krewos-lsp/bin /home/linuxbrew/.krewos-lsp/bun /home/linuxbrew/.cache/bun; ",
                "if [ ! -e /home/linuxbrew/.krewos-lsp/bin/node ] && [ -x /usr/local/bin/bun ]; then ln -sf /usr/local/bin/bun /home/linuxbrew/.krewos-lsp/bin/node; fi; ",
                "/usr/local/bin/bun add --cwd /home/linuxbrew/.krewos-lsp/bun \"typescript-language-server@6\" \"typescript@6\"; ",
                "test -f /home/linuxbrew/.krewos-lsp/bun/node_modules/typescript/lib/tsserver.js; ",
                "ln -sf /home/linuxbrew/.krewos-lsp/bun/node_modules/.bin/typescript-language-server /home/linuxbrew/.krewos-lsp/bin/typescript-language-server; ",
                "if [ -e /home/linuxbrew/.krewos-lsp/bun/node_modules/.bin/tsserver ]; then ln -sf /home/linuxbrew/.krewos-lsp/bun/node_modules/.bin/tsserver /home/linuxbrew/.krewos-lsp/bin/tsserver; fi; ",
                "chmod -R a+rX /home/linuxbrew/.krewos-lsp"
            );
            run_as_linuxbrew_shell(identity, script).await
        }
        LspLanguage::Rust => {
            // Homebrew `rust-analyzer` declares `rust` as `:build`-only; ensure `cargo` + `rustc`
            // (and sysroot) are also present so Cargo workspaces resolve `std`/`core` cleanly.
            let mut formulae: Vec<&'static str> = Vec::new();
            if resolve_binary_in_path("cargo", SHELL_EXEC_PATH_DEFAULT).is_none()
                || resolve_binary_in_path("rustc", SHELL_EXEC_PATH_DEFAULT).is_none()
            {
                formulae.push("rust");
            }
            if resolve_binary_in_path("rust-analyzer", SHELL_EXEC_PATH_DEFAULT).is_none() {
                formulae.push("rust-analyzer");
            }
            if formulae.is_empty() {
                Ok(())
            } else {
                run_brew_formulae_install(identity, &formulae).await
            }
        }
        LspLanguage::Go => {
            // Homebrew `gopls` declares `go` as `:build`-only; `gopls` requires `go` (`go list` /
            // `go env`) in `PATH` at runtime to load modules and create workspace views.
            let mut formulae: Vec<&'static str> = Vec::new();
            if resolve_binary_in_path("go", SHELL_EXEC_PATH_DEFAULT).is_none() {
                formulae.push("go");
            }
            if resolve_binary_in_path("gopls", SHELL_EXEC_PATH_DEFAULT).is_none() {
                formulae.push("gopls");
            }
            if formulae.is_empty() {
                Ok(())
            } else {
                run_brew_formulae_install(identity, &formulae).await
            }
        }
        LspLanguage::Cpp => {
            if !Path::new(HOMEBREW_LLVM_CLANGD_PATH).is_file() {
                run_brew_formulae_install(identity, &["llvm"]).await?;
            }
            // Distroless purges `/usr/include`, and Debian 13's runtime `glibc` (2.41+) blocks
            // `brew install glibc` via `BrewedGlibcNotOlderRequirement` (2.39 < 2.41). Fetch the
            // SHA256-verified `glibc` + `linux-headers@*` bottles and unpack ONLY their `include/`
            // trees into `/home/linuxbrew/.krewos-lsp/sysroot/usr/include` (zero `.so` binaries).
            if !Path::new(KREWOS_LSP_SYSROOT_DIR)
                .join("usr/include/wchar.h")
                .is_file()
            {
                let sysroot_script = r#"
umask 0022
set -eu
BREW="/home/linuxbrew/.linuxbrew/bin/.brew-real"
TMP_SYSROOT="/home/linuxbrew/.krewos-lsp/sysroot/.tmp-extract"
rm -rf "$TMP_SYSROOT"
mkdir -p "$TMP_SYSROOT/usr/include"
"$BREW" fetch --force-bottle --deps --formula glibc >/dev/null
DEPS="$("$BREW" deps --1 --formula glibc)"
for pkg in $DEPS glibc; do
  TAR="$("$BREW" --cache --force-bottle --formula "$pkg" | tail -n 1)"
  test -n "$TAR" && test -f "$TAR"
  mkdir -p "$TMP_SYSROOT/pkg"
  tar -xzf "$TAR" -C "$TMP_SYSROOT/pkg"
  INC_DIR="$(find "$TMP_SYSROOT/pkg" -mindepth 2 -maxdepth 3 -type d -name include | head -n 1)"
  test -n "$INC_DIR" && test -d "$INC_DIR"
  cp -af "$INC_DIR/." "$TMP_SYSROOT/usr/include/"
  rm -rf "$TMP_SYSROOT/pkg"
done
test -f "$TMP_SYSROOT/usr/include/wchar.h"
test -d "$TMP_SYSROOT/usr/include/linux"
rm -rf /home/linuxbrew/.krewos-lsp/sysroot/usr
mkdir -p /home/linuxbrew/.krewos-lsp/sysroot/usr
mv "$TMP_SYSROOT/usr/include" /home/linuxbrew/.krewos-lsp/sysroot/usr/include
rm -rf "$TMP_SYSROOT"
"#;
                crate::shell_exec::run_with_brew_locks(LAZY_INSTALL_TIMEOUT, move || async move {
                    run_as_linuxbrew_shell(identity, sysroot_script).await
                })
                .await?;
            }

            let sysroot_dir = Path::new(KREWOS_LSP_SYSROOT_DIR);
            let sysroot_opt = sysroot_dir
                .join("usr/include/wchar.h")
                .is_file()
                .then_some(sysroot_dir);
            let cfg_site_dir = find_libcxx_config_site_dir(Path::new(HOMEBREW_LLVM_INCLUDE_DIR));
            let libcxx_v1 = Path::new(HOMEBREW_LLVM_LIBCXX_V1_DIR);
            let libcxx_opt = libcxx_v1.is_dir().then_some(libcxx_v1);
            let brew_inc = Path::new(HOMEBREW_INCLUDE_DIR);
            let brew_inc_opt = brew_inc.is_dir().then_some(brew_inc);
            let config_yaml = render_clangd_config_yaml(
                sysroot_opt,
                cfg_site_dir.as_deref(),
                libcxx_opt,
                brew_inc_opt,
            );

            let link_script = r#"
umask 0022
set -eu
mkdir -p /home/linuxbrew/.krewos-lsp/bin /home/linuxbrew/.krewos-lsp/xdg-config/clangd
test -x /home/linuxbrew/.linuxbrew/opt/llvm/bin/clangd
ln -sf /home/linuxbrew/.linuxbrew/opt/llvm/bin/clangd /home/linuxbrew/.krewos-lsp/bin/clangd
printf '%s' "$1" > /home/linuxbrew/.krewos-lsp/xdg-config/clangd/config.yaml
chmod -R a+rX /home/linuxbrew/.krewos-lsp
"#;
            run_as_linuxbrew_shell_with_args(identity, link_script, &[&config_yaml]).await
        }
        LspLanguage::Bash => {
            let bun_script = concat!(
                "umask 0022; set -eu; ",
                "mkdir -p /home/linuxbrew/.krewos-lsp/bin /home/linuxbrew/.krewos-lsp/bun /home/linuxbrew/.cache/bun; ",
                "if [ ! -e /home/linuxbrew/.krewos-lsp/bin/node ] && [ -x /usr/local/bin/bun ]; then ln -sf /usr/local/bin/bun /home/linuxbrew/.krewos-lsp/bin/node; fi; ",
                "/usr/local/bin/bun add --cwd /home/linuxbrew/.krewos-lsp/bun bash-language-server; ",
                "ln -sf /home/linuxbrew/.krewos-lsp/bun/node_modules/.bin/bash-language-server /home/linuxbrew/.krewos-lsp/bin/bash-language-server; ",
                "chmod -R a+rX /home/linuxbrew/.krewos-lsp"
            );
            run_as_linuxbrew_shell(identity, bun_script).await?;
            if resolve_binary_in_path("shellcheck", SHELL_EXEC_PATH_DEFAULT).is_none() {
                let _ = run_brew_formulae_install(identity, &["shellcheck"]).await;
            }
            Ok(())
        }
    }
}

#[cfg(unix)]
fn build_linuxbrew_env() -> Vec<(String, String)> {
    let mut env = vec![
        (
            "PATH".to_string(),
            format!("{KREWOS_LSP_BIN_DIR}:{SHELL_EXEC_PATH_DEFAULT}"),
        ),
        ("HOME".to_string(), LINUXBREW_HOME_DIR.to_string()),
        ("SHELL".to_string(), "/bin/bash".to_string()),
        ("HOMEBREW_NO_ANALYTICS".to_string(), "1".to_string()),
        ("HOMEBREW_NO_ENV_HINTS".to_string(), "1".to_string()),
        (
            "HOMEBREW_CACHE".to_string(),
            LINUXBREW_CACHE_DIR.to_string(),
        ),
        (
            "XDG_CACHE_HOME".to_string(),
            LINUXBREW_CACHE_DIR.to_string(),
        ),
        (
            "HOMEBREW_LOGS".to_string(),
            format!("{LINUXBREW_CACHE_DIR}/Logs"),
        ),
        (
            "UV_CACHE_DIR".to_string(),
            format!("{LINUXBREW_CACHE_DIR}/uv"),
        ),
        (
            "UV_TOOL_DIR".to_string(),
            format!("{KREWOS_LSP_ROOT_DIR}/uv-tools"),
        ),
        (
            "UV_TOOL_BIN_DIR".to_string(),
            KREWOS_LSP_BIN_DIR.to_string(),
        ),
        (
            "UV_PYTHON_INSTALL_DIR".to_string(),
            format!("{KREWOS_LSP_ROOT_DIR}/uv-python"),
        ),
        ("BUN_INSTALL".to_string(), KREWOS_LSP_BUN_DIR.to_string()),
        (
            "BUN_INSTALL_CACHE_DIR".to_string(),
            format!("{LINUXBREW_CACHE_DIR}/bun"),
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
    env
}

#[cfg(unix)]
async fn run_brew_formulae_install(
    identity: SandboxIdentity,
    formulae: &[&'static str],
) -> Result<(), String> {
    let owned: Vec<&'static str> = formulae.to_vec();
    let label = owned.join(" ");
    crate::shell_exec::run_with_brew_locks(LAZY_INSTALL_TIMEOUT, move || async move {
        let env = build_linuxbrew_env();
        let mut cmd = tokio::process::Command::new(REAL_HOMEBREW_BINARY);
        cmd.arg("install")
            .args(&owned)
            .env_clear()
            .envs(env.iter().map(|(k, v)| (k, v)))
            .current_dir(LINUXBREW_HOME_DIR)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .process_group(0);
        if let SandboxIdentity::SwitchTo { uid, gid } = identity {
            cmd.gid(gid.get()).uid(uid.get());
        }
        let out = tokio::time::timeout(LAZY_INSTALL_TIMEOUT, cmd.output())
            .await
            .map_err(|_| format!("brew install {label} timed out"))?
            .map_err(|e| format!("brew install {label} spawn failed: {e}"))?;
        if out.status.success() {
            Ok(())
        } else {
            let stderr = String::from_utf8_lossy(&out.stderr);
            Err(format!(
                "brew install {label} failed ({}): {}",
                out.status,
                stderr.trim()
            ))
        }
    })
    .await
}

#[cfg(unix)]
async fn run_as_linuxbrew_shell(identity: SandboxIdentity, script: &str) -> Result<(), String> {
    run_as_linuxbrew_shell_with_args(identity, script, &[]).await
}

#[cfg(unix)]
async fn run_as_linuxbrew_shell_with_args(
    identity: SandboxIdentity,
    script: &str,
    positional_args: &[&str],
) -> Result<(), String> {
    let env = build_linuxbrew_env();
    let mut cmd = tokio::process::Command::new("/bin/bash");
    cmd.args(["-c", script, "krewos-lsp-install"])
        .args(positional_args)
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k, v)))
        .current_dir(LINUXBREW_HOME_DIR)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .process_group(0);
    if let SandboxIdentity::SwitchTo { uid, gid } = identity {
        cmd.gid(gid.get()).uid(uid.get());
    }
    let out = tokio::time::timeout(LAZY_INSTALL_TIMEOUT, cmd.output())
        .await
        .map_err(|_| "lsp lazy install timed out".to_string())?
        .map_err(|e| format!("lsp lazy install spawn failed: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr);
        Err(format!(
            "lsp lazy install exited {}: {}",
            out.status,
            stderr.trim()
        ))
    }
}

/// Locate the directory containing `libc++`'s `__config_site` under `llvm_include` (bounded depth).
#[cfg(any(unix, test))]
fn find_libcxx_config_site_dir(llvm_include: &Path) -> Option<PathBuf> {
    fn walk(dir: &Path, depth: usize) -> Option<PathBuf> {
        if depth > 4 {
            return None;
        }
        let entries = fs::read_dir(dir).ok()?;
        let mut subdirs = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if entry.file_name() == "__config_site" && path.is_file() {
                return Some(dir.to_path_buf());
            }
            if path.is_dir() {
                subdirs.push(path);
            }
        }
        subdirs.sort();
        for sub in subdirs {
            if let Some(found) = walk(&sub, depth + 1) {
                return Some(found);
            }
        }
        None
    }
    walk(llvm_include, 0)
}

/// Render a multi-document `clangd` user configuration (`$XDG_CONFIG_HOME/clangd/config.yaml`)
/// scoping `libc++` flags to non-`.c` sources and C/sysroot flags (plus `-std=c++*` stripping)
/// to `.c` sources.
#[cfg(any(unix, test))]
fn render_clangd_config_yaml(
    sysroot_dir: Option<&Path>,
    cfg_site_dir: Option<&Path>,
    libcxx_v1_dir: Option<&Path>,
    brew_include_dir: Option<&Path>,
) -> String {
    let mut out = String::from("If:\n  PathExclude: ['.*\\.c$']\nCompileFlags:\n  Add:\n");
    if let Some(sysroot) = sysroot_dir {
        out.push_str(&format!("    - \"--sysroot={}\"\n", sysroot.display()));
    }
    out.push_str("    - \"-stdlib=libc++\"\n");
    out.push_str("    - \"-nostdinc++\"\n");
    if let Some(cfg_dir) = cfg_site_dir
        && Some(cfg_dir) != libcxx_v1_dir
    {
        out.push_str(&format!("    - \"-isystem{}\"\n", cfg_dir.display()));
    }
    if let Some(cxx_dir) = libcxx_v1_dir {
        out.push_str(&format!("    - \"-isystem{}\"\n", cxx_dir.display()));
    }
    if let Some(brew_inc) = brew_include_dir {
        out.push_str(&format!("    - \"-isystem{}\"\n", brew_inc.display()));
    }

    out.push_str("---\nIf:\n  PathMatch: ['.*\\.c$']\nCompileFlags:\n  Remove:\n");
    out.push_str("    - \"-std=c++*\"\n");
    out.push_str("    - \"-std=gnu++*\"\n");
    if sysroot_dir.is_some() || brew_include_dir.is_some() {
        out.push_str("  Add:\n");
        if let Some(sysroot) = sysroot_dir {
            out.push_str(&format!("    - \"--sysroot={}\"\n", sysroot.display()));
        }
        if let Some(brew_inc) = brew_include_dir {
            out.push_str(&format!("    - \"-isystem{}\"\n", brew_inc.display()));
        }
    }
    out
}

/// Verify that container-managed LSP servers also have their companion runtime toolchain files
/// (`typescript/lib/tsserver.js` for TS, `go` for `gopls`, `cargo`+`rustc` for `rust-analyzer`,
/// and `xdg-config/clangd/config.yaml` + `sysroot/usr/include/wchar.h` for `clangd`).
fn is_container_toolchain_ready(
    lang: LspLanguage,
    binary: &Path,
    search_path: &str,
    lsp_root: &Path,
) -> bool {
    match lang {
        LspLanguage::TypeScript => is_managed_typescript_ready(binary, lsp_root),
        LspLanguage::Go => resolve_binary_in_path("go", search_path).is_some(),
        LspLanguage::Rust => {
            resolve_binary_in_path("cargo", search_path).is_some()
                && resolve_binary_in_path("rustc", search_path).is_some()
        }
        LspLanguage::Cpp => {
            lsp_root.join("xdg-config/clangd/config.yaml").is_file()
                && lsp_root.join("sysroot/usr/include/wchar.h").is_file()
        }
        LspLanguage::Python | LspLanguage::Bash => true,
    }
}

/// Verify that a KrewOS-managed `typescript-language-server` install inside `lsp_root` also has
/// a companion `bun/node_modules/typescript/lib/tsserver.js` (triggers automatic self-healing if
/// an older unpinned install pulled TypeScript 7+ without `lib/tsserver.js`).
fn is_managed_typescript_ready(binary: &Path, lsp_root: &Path) -> bool {
    if !binary.starts_with(lsp_root) {
        return true;
    }
    lsp_root
        .join("bun/node_modules/typescript/lib/tsserver.js")
        .is_file()
}

/// Locate a fallback `typescript/lib/tsserver.js` relative to `ts_ls_binary` (or inside
/// `/home/linuxbrew/.krewos-lsp/bun`) so zero-conf TypeScript workspaces without their own
/// `node_modules/typescript` initialize cleanly via `initializationOptions.tsserver.fallbackPath`.
pub fn resolve_tsserver_fallback_path(ts_ls_binary: &Path) -> Option<PathBuf> {
    const RELATIVE_CANDIDATES: &[&str] = &[
        "typescript/lib/tsserver.js",
        "node_modules/typescript/lib/tsserver.js",
        "bun/node_modules/typescript/lib/tsserver.js",
        "lib/node_modules/typescript/lib/tsserver.js",
        "libexec/lib/node_modules/typescript/lib/tsserver.js",
    ];

    let mut seeds = Vec::with_capacity(2);
    if let Ok(canon) = fs::canonicalize(ts_ls_binary) {
        seeds.push(canon);
    }
    if !seeds.iter().any(|p| p == ts_ls_binary) {
        seeds.push(ts_ls_binary.to_path_buf());
    }

    for seed in seeds {
        let mut dir_opt = seed.parent();
        for _ in 0..6 {
            let Some(dir) = dir_opt else {
                break;
            };
            // Never probe directly off `/` filesystem root.
            if dir.parent().is_none() {
                break;
            }
            for rel in RELATIVE_CANDIDATES {
                let candidate = dir.join(rel);
                if candidate.is_file() {
                    return Some(fs::canonicalize(&candidate).unwrap_or(candidate));
                }
            }
            dir_opt = dir.parent();
        }
    }

    if ts_ls_binary.starts_with(KREWOS_LSP_ROOT_DIR) {
        let managed = Path::new(KREWOS_LSP_TSSERVER_JS);
        if managed.is_file() {
            return Some(managed.to_path_buf());
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(unix)]
    fn resolves_tsserver_fallback_and_detects_incomplete_managed_install() {
        let base =
            std::env::temp_dir().join(format!("krewos-lsp-prov-unit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);

        // 1. Managed `.krewos-lsp` layout using Bun `.bun/` isolated store symlink:
        let lsp_root = base.join("krewos-lsp");
        let bin_dir = lsp_root.join("bin");
        let bun_store_cli = lsp_root.join(
            "bun/node_modules/.bun/typescript-language-server@6.1.0/node_modules/typescript-language-server/lib",
        );
        fs::create_dir_all(&bin_dir).expect("bin_dir");
        fs::create_dir_all(&bun_store_cli).expect("bun_store_cli");
        let cli_mjs = bun_store_cli.join("cli.mjs");
        fs::write(&cli_mjs, "#!/usr/bin/env node\n").expect("cli.mjs");
        let bin_link = bin_dir.join("typescript-language-server");
        std::os::unix::fs::symlink(&cli_mjs, &bin_link).expect("symlink");

        // Before `typescript/lib/tsserver.js` exists: managed install is incomplete and fallback is None!
        assert!(!is_managed_typescript_ready(&bin_link, &lsp_root));
        assert_eq!(resolve_tsserver_fallback_path(&bin_link), None);

        // Once `bun/node_modules/typescript/lib/tsserver.js` exists: ready + resolves cleanly!
        let ts_lib = lsp_root.join("bun/node_modules/typescript/lib");
        fs::create_dir_all(&ts_lib).expect("ts_lib");
        let tsserver_js = ts_lib.join("tsserver.js");
        fs::write(&tsserver_js, "// tsserver\n").expect("tsserver.js");

        assert!(is_managed_typescript_ready(&bin_link, &lsp_root));
        assert_eq!(
            resolve_tsserver_fallback_path(&bin_link),
            Some(fs::canonicalize(&tsserver_js).expect("canon tsserver"))
        );

        // 2. Standard global npm prefix (`<prefix>/bin/typescript-language-server` + `<prefix>/lib/node_modules/...`):
        let npm_prefix = base.join("npm-global");
        fs::create_dir_all(npm_prefix.join("bin")).expect("npm bin");
        fs::create_dir_all(npm_prefix.join("lib/node_modules/typescript/lib")).expect("npm ts");
        let npm_bin = npm_prefix.join("bin/typescript-language-server");
        let npm_ts = npm_prefix.join("lib/node_modules/typescript/lib/tsserver.js");
        fs::write(&npm_bin, "#!/usr/bin/env node\n").expect("npm_bin");
        fs::write(&npm_ts, "// npm tsserver\n").expect("npm_ts");
        assert_eq!(
            resolve_tsserver_fallback_path(&npm_bin),
            Some(fs::canonicalize(&npm_ts).expect("canon npm tsserver"))
        );

        // 3. Container companion checks (`go` for `gopls`, `cargo`+`rustc` for `rust-analyzer`,
        //    and `xdg-config/clangd/config.yaml` for managed `clangd`):
        let tool_bin = base.join("tool-bin");
        fs::create_dir_all(&tool_bin).expect("tool_bin");
        let search = tool_bin.to_string_lossy().into_owned();
        let write_exec = |dir: &Path, name: &str| -> PathBuf {
            use std::os::unix::fs::PermissionsExt;
            let p = dir.join(name);
            fs::write(&p, "#!/bin/sh\nexit 0\n").expect("write exec");
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).expect("chmod exec");
            p
        };

        let gopls_bin = write_exec(&tool_bin, "gopls");
        assert!(
            !is_container_toolchain_ready(LspLanguage::Go, &gopls_bin, &search, &lsp_root),
            "gopls without runtime go binary must trigger self-healing"
        );
        write_exec(&tool_bin, "go");
        assert!(is_container_toolchain_ready(
            LspLanguage::Go,
            &gopls_bin,
            &search,
            &lsp_root
        ));

        let ra_bin = write_exec(&tool_bin, "rust-analyzer");
        assert!(!is_container_toolchain_ready(
            LspLanguage::Rust,
            &ra_bin,
            &search,
            &lsp_root
        ));
        write_exec(&tool_bin, "cargo");
        write_exec(&tool_bin, "rustc");
        assert!(is_container_toolchain_ready(
            LspLanguage::Rust,
            &ra_bin,
            &search,
            &lsp_root
        ));

        let clangd_managed = write_exec(&bin_dir, "clangd");
        let linuxbrew_home = base.join("linuxbrew-home");
        let brew_bin = linuxbrew_home.join(".linuxbrew/bin");
        fs::create_dir_all(&brew_bin).expect("brew_bin");
        let clangd_brew = write_exec(&brew_bin, "clangd");

        // On Linux, Homebrew links `clangd` directly into `/home/linuxbrew/.linuxbrew/bin/clangd`
        // (outside `lsp_root`!). Both `.linuxbrew/bin/clangd` and `.krewos-lsp/bin/clangd` must
        // stay NOT ready until BOTH `xdg-config/clangd/config.yaml` AND `sysroot/usr/include/wchar.h` exist!
        assert!(
            !is_container_toolchain_ready(LspLanguage::Cpp, &clangd_brew, &search, &lsp_root),
            "linuxbrew-linked clangd without config.yaml + sysroot must trigger self-healing"
        );
        assert!(
            !is_container_toolchain_ready(LspLanguage::Cpp, &clangd_managed, &search, &lsp_root),
            "managed clangd without xdg-config/clangd/config.yaml must regenerate config"
        );
        let clangd_cfg_dir = lsp_root.join("xdg-config/clangd");
        fs::create_dir_all(&clangd_cfg_dir).expect("clangd_cfg_dir");
        fs::write(clangd_cfg_dir.join("config.yaml"), "CompileFlags: {}\n").expect("config.yaml");
        assert!(
            !is_container_toolchain_ready(LspLanguage::Cpp, &clangd_managed, &search, &lsp_root),
            "managed clangd without extracted sysroot/usr/include/wchar.h must still self-heal"
        );
        let sysroot_inc = lsp_root.join("sysroot/usr/include");
        fs::create_dir_all(&sysroot_inc).expect("sysroot_inc");
        fs::write(
            sysroot_inc.join("wchar.h"),
            "typedef struct {} mbstate_t;\n",
        )
        .expect("wchar.h");
        assert!(is_container_toolchain_ready(
            LspLanguage::Cpp,
            &clangd_managed,
            &search,
            &lsp_root
        ));
        assert!(is_container_toolchain_ready(
            LspLanguage::Cpp,
            &clangd_brew,
            &search,
            &lsp_root
        ));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn renders_clangd_config_yaml_for_mixed_cpp_and_pure_c() {
        let base =
            std::env::temp_dir().join(format!("krewos-lsp-clangd-cfg-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);

        // Case A: `__config_site` in per-target subdir (`include/aarch64-unknown-linux-gnu/c++/v1`)
        let llvm_inc = base.join("opt/llvm/include");
        let target_cxx = llvm_inc.join("aarch64-unknown-linux-gnu/c++/v1");
        let generic_cxx = llvm_inc.join("c++/v1");
        fs::create_dir_all(&target_cxx).expect("target_cxx");
        fs::create_dir_all(&generic_cxx).expect("generic_cxx");
        fs::write(
            target_cxx.join("__config_site"),
            "#define _LIBCPP_ABI_VERSION 1\n",
        )
        .expect("__config_site");

        let found_site = find_libcxx_config_site_dir(&llvm_inc);
        assert_eq!(found_site.as_deref(), Some(target_cxx.as_path()));

        let sysroot = Path::new("/home/linuxbrew/.krewos-lsp/sysroot");
        let brew_inc = Path::new("/home/linuxbrew/.linuxbrew/include");
        let yaml = render_clangd_config_yaml(
            Some(sysroot),
            found_site.as_deref(),
            Some(&generic_cxx),
            Some(brew_inc),
        );
        assert!(yaml.contains("PathExclude: ['.*\\.c$']"));
        assert!(yaml.contains("\"--sysroot=/home/linuxbrew/.krewos-lsp/sysroot\""));
        assert!(yaml.contains("\"-stdlib=libc++\""));
        assert!(yaml.contains("\"-nostdinc++\""));
        assert!(yaml.contains(&format!("\"-isystem{}\"", target_cxx.display())));
        assert!(yaml.contains(&format!("\"-isystem{}\"", generic_cxx.display())));
        assert!(yaml.contains("PathMatch: ['.*\\.c$']"));
        assert!(yaml.contains("\"-std=c++*\""));
        assert!(yaml.contains("\"-std=gnu++*\""));

        // Case B: `__config_site` colocated inside `c++/v1` (`PER_TARGET_RUNTIME_DIR=OFF`) must deduplicate:
        let yaml_dedup = render_clangd_config_yaml(
            Some(sysroot),
            Some(&generic_cxx),
            Some(&generic_cxx),
            Some(brew_inc),
        );
        let needle = format!("\"-isystem{}\"", generic_cxx.display());
        assert_eq!(yaml_dedup.matches(&needle).count(), 1);

        let _ = fs::remove_dir_all(&base);
    }
}
