//! Registry of supported zero-conf LSP languages and workspace-confined `project_root` detection.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum LspLanguage {
    Python,
    TypeScript,
    Rust,
    Go,
    Cpp,
    Bash,
}

impl LspLanguage {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Python => "python",
            Self::TypeScript => "typescript",
            Self::Rust => "rust",
            Self::Go => "go",
            Self::Cpp => "cpp",
            Self::Bash => "bash",
        }
    }

    pub const fn server_binary(self) -> &'static str {
        match self {
            Self::Python => "ty",
            Self::TypeScript => "typescript-language-server",
            Self::Rust => "rust-analyzer",
            Self::Go => "gopls",
            Self::Cpp => "clangd",
            Self::Bash => "bash-language-server",
        }
    }

    pub const fn server_args(self) -> &'static [&'static str] {
        match self {
            Self::Python => &["server"],
            Self::TypeScript => &["--stdio"],
            Self::Rust => &[],
            Self::Go => &["serve"],
            Self::Cpp => &[
                "--background-index=false",
                "--header-insertion=never",
                "--query-driver=/home/linuxbrew/.linuxbrew/bin/*,/home/linuxbrew/.linuxbrew/opt/llvm/bin/*,/usr/bin/*",
            ],
            Self::Bash => &["start"],
        }
    }
}

/// Map a file extension to `(LspLanguage, lsp_document_language_id)`.
pub fn detect_lsp_language(path: &Path) -> Option<(LspLanguage, &'static str)> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "py" | "pyi" => Some((LspLanguage::Python, "python")),
        "ts" | "mts" | "cts" => Some((LspLanguage::TypeScript, "typescript")),
        "tsx" => Some((LspLanguage::TypeScript, "typescriptreact")),
        "js" | "mjs" | "cjs" => Some((LspLanguage::TypeScript, "javascript")),
        "jsx" => Some((LspLanguage::TypeScript, "javascriptreact")),
        "rs" => Some((LspLanguage::Rust, "rust")),
        "go" => Some((LspLanguage::Go, "go")),
        "c" => Some((LspLanguage::Cpp, "c")),
        "h" | "cpp" | "hpp" | "cc" | "cxx" | "hxx" => Some((LspLanguage::Cpp, "cpp")),
        "sh" | "bash" => Some((LspLanguage::Bash, "shellscript")),
        _ => None,
    }
}

/// Detect project manifest / compiler configuration files whose creation or edit can re-anchor a
/// language server's `project_root` or require `workspace/didChangeWatchedFiles` reload.
pub fn detect_manifest_language(path: &Path) -> Option<LspLanguage> {
    let name = path.file_name()?.to_str()?;
    match name {
        "Cargo.toml" | "Cargo.lock" => Some(LspLanguage::Rust),
        "go.mod" | "go.sum" | "go.work" | "go.work.sum" => Some(LspLanguage::Go),
        "tsconfig.json" | "jsconfig.json" | "package.json" => Some(LspLanguage::TypeScript),
        "pyproject.toml" | "ty.toml" | "uv.lock" | "requirements.txt" | "setup.py" => {
            Some(LspLanguage::Python)
        }
        ".clangd"
        | "compile_commands.json"
        | "compile_flags.txt"
        | "CMakeLists.txt"
        | "Makefile" => Some(LspLanguage::Cpp),
        other if other.starts_with("tsconfig.") && other.ends_with(".json") => {
            Some(LspLanguage::TypeScript)
        }
        _ => None,
    }
}

fn canonicalize_existing_dir_or_ancestor(path: &Path) -> Option<PathBuf> {
    let mut cur = Some(path);
    while let Some(candidate) = cur {
        if let Ok(canon) = fs::canonicalize(candidate) {
            if canon.is_dir() {
                return Some(canon);
            }
            if let Some(parent) = canon.parent() {
                return Some(parent.to_path_buf());
            }
        }
        cur = candidate.parent();
    }
    None
}

fn has_any_marker(dir: &Path, markers: &[&str]) -> bool {
    markers
        .iter()
        .any(|name| fs::symlink_metadata(dir.join(name)).is_ok())
}

fn cargo_toml_declares_workspace(dir: &Path) -> bool {
    let manifest = dir.join("Cargo.toml");
    let Ok(meta) = fs::symlink_metadata(&manifest) else {
        return false;
    };
    if !meta.file_type().is_file() {
        return false;
    }
    #[cfg(unix)]
    let open_res = {
        use nix::libc;
        use std::os::unix::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&manifest)
    };
    #[cfg(not(unix))]
    let open_res = fs::File::open(&manifest);
    let Ok(file) = open_res else {
        return false;
    };
    let mut buf = String::new();
    if file.take(64 * 1024).read_to_string(&mut buf).is_err() {
        return false;
    }
    buf.lines().any(|line| line.trim() == "[workspace]")
}

/// Resolve the LSP `rootUri` directory for `file_abs_path`, strictly confined inside `agent_root`
/// (never traversing into parent `/workspace` or host directories).
pub fn resolve_project_root(agent_root: &Path, file_abs_path: &Path, lang: LspLanguage) -> PathBuf {
    let canon_agent = fs::canonicalize(agent_root).unwrap_or_else(|_| agent_root.to_path_buf());
    let start_candidate = file_abs_path.parent().unwrap_or(agent_root);
    let Some(canon_start) = canonicalize_existing_dir_or_ancestor(start_candidate) else {
        return canon_agent;
    };
    if !canon_start.starts_with(&canon_agent) {
        return canon_agent;
    }

    // Collect confined ancestor chain from innermost `canon_start` up to `canon_agent` (inclusive).
    let mut chain = Vec::new();
    let mut cur = canon_start.as_path();
    loop {
        chain.push(cur.to_path_buf());
        if cur == canon_agent.as_path() {
            break;
        }
        let Some(parent) = cur.parent() else {
            break;
        };
        if !parent.starts_with(&canon_agent) {
            break;
        }
        cur = parent;
    }

    match lang {
        LspLanguage::Rust => {
            if let Some(ws_root) = chain
                .iter()
                .rev()
                .find(|dir| cargo_toml_declares_workspace(dir))
            {
                return ws_root.clone();
            }
            if let Some(crate_root) = chain
                .iter()
                .find(|dir| has_any_marker(dir, &["Cargo.toml"]))
            {
                return crate_root.clone();
            }
            chain
                .iter()
                .find(|dir| has_any_marker(dir, &[".git"]))
                .cloned()
                .unwrap_or(canon_agent)
        }
        LspLanguage::Go => {
            if let Some(work_root) = chain
                .iter()
                .rev()
                .find(|dir| has_any_marker(dir, &["go.work"]))
            {
                return work_root.clone();
            }
            if let Some(mod_root) = chain.iter().find(|dir| has_any_marker(dir, &["go.mod"])) {
                return mod_root.clone();
            }
            chain
                .iter()
                .find(|dir| has_any_marker(dir, &[".git"]))
                .cloned()
                .unwrap_or(canon_agent)
        }
        LspLanguage::TypeScript => {
            if let Some(ts_root) = chain
                .iter()
                .find(|dir| has_any_marker(dir, &["tsconfig.json", "jsconfig.json"]))
            {
                return ts_root.clone();
            }
            if let Some(pkg_root) = chain
                .iter()
                .find(|dir| has_any_marker(dir, &["package.json"]))
            {
                return pkg_root.clone();
            }
            chain
                .iter()
                .find(|dir| has_any_marker(dir, &[".git"]))
                .cloned()
                .unwrap_or(canon_agent)
        }
        LspLanguage::Python => {
            if let Some(py_root) = chain.iter().find(|dir| {
                has_any_marker(
                    dir,
                    &[
                        "pyproject.toml",
                        "ty.toml",
                        "uv.lock",
                        "setup.py",
                        "requirements.txt",
                    ],
                )
            }) {
                return py_root.clone();
            }
            chain
                .iter()
                .find(|dir| has_any_marker(dir, &[".git"]))
                .cloned()
                .unwrap_or(canon_agent)
        }
        LspLanguage::Cpp => {
            if let Some(cpp_root) = chain.iter().find(|dir| {
                has_any_marker(
                    dir,
                    &[
                        "compile_commands.json",
                        "compile_flags.txt",
                        ".clangd",
                        "CMakeLists.txt",
                        "Makefile",
                    ],
                )
            }) {
                return cpp_root.clone();
            }
            chain
                .iter()
                .find(|dir| has_any_marker(dir, &[".git"]))
                .cloned()
                .unwrap_or(canon_agent)
        }
        LspLanguage::Bash => chain
            .iter()
            .find(|dir| has_any_marker(dir, &[".git"]))
            .cloned()
            .unwrap_or(canon_agent),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_all_six_day_one_language_families() {
        assert_eq!(
            detect_lsp_language(Path::new("app/main.py")),
            Some((LspLanguage::Python, "python"))
        );
        assert_eq!(
            detect_lsp_language(Path::new("types.pyi")),
            Some((LspLanguage::Python, "python"))
        );
        assert_eq!(
            detect_lsp_language(Path::new("ui/App.tsx")),
            Some((LspLanguage::TypeScript, "typescriptreact"))
        );
        assert_eq!(
            detect_lsp_language(Path::new("index.mjs")),
            Some((LspLanguage::TypeScript, "javascript"))
        );
        assert_eq!(
            detect_lsp_language(Path::new("src/lib.rs")),
            Some((LspLanguage::Rust, "rust"))
        );
        assert_eq!(
            detect_lsp_language(Path::new("cmd/server.go")),
            Some((LspLanguage::Go, "go"))
        );
        assert_eq!(
            detect_lsp_language(Path::new("include/engine.hpp")),
            Some((LspLanguage::Cpp, "cpp"))
        );
        assert_eq!(
            detect_lsp_language(Path::new("src/kernel.c")),
            Some((LspLanguage::Cpp, "c"))
        );
        assert_eq!(
            detect_lsp_language(Path::new("scripts/deploy.sh")),
            Some((LspLanguage::Bash, "shellscript"))
        );
        assert_eq!(detect_lsp_language(Path::new("README.md")), None);
        assert_eq!(
            detect_manifest_language(Path::new("go-lab/go.mod")),
            Some(LspLanguage::Go)
        );
        assert_eq!(
            detect_manifest_language(Path::new("go.work")),
            Some(LspLanguage::Go)
        );
        assert_eq!(
            detect_manifest_language(Path::new("crates/core/Cargo.toml")),
            Some(LspLanguage::Rust)
        );
        assert_eq!(
            detect_manifest_language(Path::new("apps/web/tsconfig.app.json")),
            Some(LspLanguage::TypeScript)
        );
        assert_eq!(
            detect_manifest_language(Path::new("cpp-lab/.clangd")),
            Some(LspLanguage::Cpp)
        );
        assert_eq!(
            detect_manifest_language(Path::new("cpp-lab/compile_flags.txt")),
            Some(LspLanguage::Cpp)
        );
        assert_eq!(
            detect_manifest_language(Path::new("py-lab/pyproject.toml")),
            Some(LspLanguage::Python)
        );
        assert_eq!(detect_manifest_language(Path::new("README.md")), None);
    }

    #[test]
    fn project_root_upgrades_cargo_workspace_inside_agent_root_and_never_escapes_parent() {
        let base =
            std::env::temp_dir().join(format!("krewos-lsp-root-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).expect("base");
        fs::write(base.join("Cargo.toml"), "[workspace]\nmembers = [\"*\"]\n").expect("decoy");
        fs::write(base.join("tsconfig.json"), "{}").expect("decoy ts");

        let agent_root = base.join("agent-alpha");
        let sub_ts = agent_root.join("apps/web/src");
        fs::create_dir_all(&sub_ts).expect("sub_ts");
        let ts_file = sub_ts.join("index.ts");
        fs::write(&ts_file, "export const x = 1;\n").expect("ts");

        let canon_agent = fs::canonicalize(&agent_root).expect("canon");
        assert_eq!(
            resolve_project_root(&agent_root, &ts_file, LspLanguage::TypeScript),
            canon_agent
        );

        let web_dir = agent_root.join("apps/web");
        fs::write(web_dir.join("tsconfig.json"), "{}").expect("web tsconfig");
        assert_eq!(
            resolve_project_root(&agent_root, &ts_file, LspLanguage::TypeScript),
            fs::canonicalize(&web_dir).expect("canon web")
        );

        let mono = agent_root.join("mono");
        let member_src = mono.join("crates/core/src");
        fs::create_dir_all(&member_src).expect("member_src");
        fs::write(
            mono.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/core\"]\n",
        )
        .expect("ws cargo");
        fs::write(
            mono.join("crates/core/Cargo.toml"),
            "[package]\nname = \"core\"\nversion = \"0.1.0\"\n",
        )
        .expect("member cargo");
        let rs_file = member_src.join("lib.rs");
        fs::write(&rs_file, "pub fn ok() {}\n").expect("rs");

        assert_eq!(
            resolve_project_root(&agent_root, &rs_file, LspLanguage::Rust),
            fs::canonicalize(&mono).expect("canon mono"),
            "member crate must attach to enclosing Cargo [workspace] root inside agent_root"
        );

        let _ = fs::remove_dir_all(&base);
    }
}
