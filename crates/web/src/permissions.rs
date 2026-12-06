//! Per-Agent Shell-Only Permissions console (`<dialog data-permissions-dialog>`, `GET /ui/permissions`),
//! inline chat shell approval cards (`article[data-permission-approval-card]`), and compact
//! workspace file-mutation diff/revert pills (`details[data-workspace-edit-pill]`).

use leptos::prelude::*;

use crate::bootstrap::{
    PermissionApprovalCardView, ShellBootstrap, WorkspaceEditPillView, query_escape,
};
use crate::meridian::{PERMISSIONS_GLYPH, inscription};
use crate::sigil::sigil_style_vars;
use crate::ssr_render::ssr_render_to_html;

/// SSR HTML fragment route for the Permissions console.
pub const UI_PERMISSIONS_PATH: &str = "/ui/permissions";

/// Base JSON API path for permissions state and policy queries.
pub const PERMISSIONS_API_PATH: &str = "/api/permissions";

/// JSON API path for creating/updating/deleting `cmd *` permission rules.
pub const PERMISSIONS_RULES_API_PATH: &str = "/api/permissions/rules";

/// JSON API path for atomic batch upsert / declarative replace of `cmd *` permission rules.
pub const PERMISSIONS_RULES_BATCH_API_PATH: &str = "/api/permissions/rules/batch";

/// Maximum number of deduplicated rules accepted in one plain-text batch submission.
pub const MAX_WEB_PERMISSION_RULES_BATCH: usize = 1_000;

/// Maximum UTF-8 character length of a normalized permission rule matcher.
pub const MAX_WEB_PERMISSION_MATCHER_CHARS: usize = 256;

pub fn permission_approval_approve_api_path(request_id: &str) -> String {
    format!(
        "{PERMISSIONS_API_PATH}/approvals/{}/approve",
        query_escape(request_id)
    )
}

pub fn permission_approval_reject_api_path(request_id: &str) -> String {
    format!(
        "{PERMISSIONS_API_PATH}/approvals/{}/reject",
        query_escape(request_id)
    )
}

pub fn workspace_revert_api_path(agent_id: &str, entry_id: &str) -> String {
    format!(
        "/api/agents/{}/workspace/revert/{}",
        query_escape(agent_id),
        query_escape(entry_id)
    )
}

/// Reserved matcher for the built-in per-agent opt-in `READ-ONLY` shell auto-approval rule.
pub const WEB_READ_ONLY_SHELL_MATCHER: &str = "@read-only";

/// Normalize a user-entered command pattern into canonical `cmd *` form.
pub fn normalize_web_cmd_matcher(raw: &str) -> String {
    let stripped = raw.trim().strip_prefix("cmd:").unwrap_or(raw).trim();
    let collapsed: String = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.eq_ignore_ascii_case(WEB_READ_ONLY_SHELL_MATCHER)
        || collapsed.eq_ignore_ascii_case("@read-only *")
    {
        return WEB_READ_ONLY_SHELL_MATCHER.to_string();
    }
    if collapsed.is_empty() || collapsed == "*" {
        return "*".to_string();
    }
    if collapsed.contains('*') {
        return collapsed;
    }
    format!("{collapsed} *")
}

/// One validated, deduplicated rule line parsed from plain text (`allow|ask|deny <pattern>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedWebPermissionRuleLine {
    pub line_number: usize,
    pub matcher: String,
    pub decision: String,
}

fn split_web_effect_keyword(
    trimmed_line: &str,
    line_number: usize,
) -> Result<Option<(&'static str, &str)>, String> {
    for kw in ["allow", "ask", "deny"] {
        let Some(head) = trimmed_line.get(..kw.len()) else {
            continue;
        };
        if !head.eq_ignore_ascii_case(kw) {
            continue;
        }
        let after = &trimmed_line[kw.len()..];
        if after.is_empty() {
            return Err(format!(
                "Line {line_number}: missing command pattern after \"{kw}\""
            ));
        }
        if let Some(after_colon) = after.strip_prefix(':') {
            let rest = after_colon.trim();
            if rest.is_empty() {
                return Err(format!(
                    "Line {line_number}: missing command pattern after \"{kw}\""
                ));
            }
            return Ok(Some((kw, rest)));
        }
        if after.chars().next().is_some_and(char::is_whitespace) {
            let rest = after.trim();
            if rest.is_empty() {
                return Err(format!(
                    "Line {line_number}: missing command pattern after \"{kw}\""
                ));
            }
            return Ok(Some((kw, rest)));
        }
    }
    Ok(None)
}

/// Parse a multi-line plain-text ruleset (`allow|ask|deny <pattern>` or bare `<pattern>`),
/// ignoring blank lines and `#` comments, deduplicating identical `(matcher, decision)` pairs,
/// and failing closed with 1-based line numbers on invalid or conflicting rules.
pub fn parse_web_permission_rules_text(
    raw_text: &str,
    default_decision: &str,
) -> Result<Vec<ParsedWebPermissionRuleLine>, String> {
    let fallback = match default_decision.trim() {
        "allow" => "allow",
        "ask" => "ask",
        "deny" => "deny",
        other => {
            return Err(format!(
                "invalid default decision `{other}` (expected `allow`, `ask`, or `deny`)"
            ));
        }
    };
    let mut seen: std::collections::BTreeMap<String, (&str, usize)> =
        std::collections::BTreeMap::new();
    let mut out = Vec::new();

    for (idx, raw_line) in raw_text.split('\n').enumerate() {
        let line_number = idx + 1;
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line).trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        let (decision, raw_pattern) = match split_web_effect_keyword(line, line_number)? {
            Some(pair) => pair,
            None => (fallback, line),
        };

        if raw_pattern.chars().any(char::is_control) {
            return Err(format!(
                "Line {line_number}: permission matcher must not contain control characters"
            ));
        }
        if raw_pattern.starts_with("hard_deny.") {
            return Err(format!(
                "Line {line_number}: system Hard Deny circuit breakers are padlocked and cannot be overridden"
            ));
        }

        let matcher = normalize_web_cmd_matcher(raw_pattern);
        if matcher == WEB_READ_ONLY_SHELL_MATCHER && decision == "deny" {
            return Err(format!(
                "Line {line_number}: \"@read-only\" only supports \"allow\" or \"ask\" (use \"deny *\" to block shell commands)"
            ));
        }
        if matcher.starts_with("hard_deny.") {
            return Err(format!(
                "Line {line_number}: system Hard Deny circuit breakers are padlocked and cannot be overridden"
            ));
        }
        if matcher.chars().count() > MAX_WEB_PERMISSION_MATCHER_CHARS {
            return Err(format!(
                "Line {line_number}: permission matcher must be at most {MAX_WEB_PERMISSION_MATCHER_CHARS} characters"
            ));
        }

        if let Some(&(prev_dec, first_line)) = seen.get(&matcher) {
            if prev_dec == decision {
                continue;
            }
            return Err(format!(
                "Line {line_number}: conflicting verdict for \"{matcher}\" (\"{decision}\" vs \"{prev_dec}\" on line {first_line})"
            ));
        }

        if out.len() >= MAX_WEB_PERMISSION_RULES_BATCH {
            return Err(format!(
                "Line {line_number}: batch exceeds maximum of {MAX_WEB_PERMISSION_RULES_BATCH} rules"
            ));
        }

        seen.insert(matcher.clone(), (decision, line_number));
        out.push(ParsedWebPermissionRuleLine {
            line_number,
            matcher,
            decision: decision.to_string(),
        });
    }

    Ok(out)
}

/// Serialize permanent rules (`badge_label.is_none()`) into canonical `<decision> <matcher>` text.
pub fn format_web_permission_rules_text(rules: &[PermissionRuleRowView]) -> String {
    let mut lines = Vec::with_capacity(rules.len());
    for row in rules {
        if row.badge_label.is_some() {
            continue;
        }
        let dec = match row.decision.as_str() {
            "allow" | "ask" | "deny" => row.decision.as_str(),
            _ => "ask",
        };
        lines.push(format!("{dec} {}", row.matcher));
    }
    if lines.is_empty() {
        "ask *".to_string()
    } else {
        lines.join("\n")
    }
}

/// Whether `raw` is safe to offer as a 1-click `Always allow "<cmd *>"` button on an approval card.
pub fn is_safe_web_one_click_grant_matcher(raw: &str) -> bool {
    let norm = normalize_web_cmd_matcher(raw);
    if norm.is_empty() || norm == "*" {
        return false;
    }
    if matches!(norm.as_str(), "command -v *" | "command -V *" | "[ *") {
        return true;
    }
    let Some(prefix) = norm.strip_suffix(" *") else {
        return false;
    };
    let prefix = prefix.trim();
    if prefix.is_empty()
        || prefix.contains('*')
        || prefix.contains('?')
        || prefix.contains('[')
        || prefix.contains('{')
        || prefix.contains('$')
        || prefix.chars().any(char::is_control)
    {
        return false;
    }
    let first = prefix.split_whitespace().next().unwrap_or("");
    if first.is_empty() || first.contains('/') {
        return false;
    }
    if first.starts_with("python") {
        return false;
    }
    !matches!(
        first,
        "sh" | "bash"
            | "zsh"
            | "dash"
            | "ksh"
            | "fish"
            | "ash"
            | "csh"
            | "tcsh"
            | "busybox"
            | "node"
            | "nodejs"
            | "bun"
            | "deno"
            | "ruby"
            | "perl"
            | "php"
            | "lua"
            | "awk"
            | "gawk"
            | "mawk"
            | "nawk"
            | "sed"
            | "eval"
            | "exec"
            | "source"
            | "."
            | "export"
            | "xargs"
            | "parallel"
            | "find"
            | "env"
            | "command"
            | "builtin"
            | "nohup"
            | "nice"
            | "timeout"
            | "watch"
            | "trap"
            | "alias"
            | "enable"
            | "bind"
            | "fc"
            | ":"
            | "true"
            | "false"
            | "exit"
            | "return"
            | "break"
            | "continue"
            | "shift"
            | "set"
            | "shopt"
            | "local"
            | "declare"
            | "typeset"
            | "readonly"
            | "unset"
            | ":redirect"
            | ":redirect_in"
            | ":assign"
            | "(("
            | "[["
    )
}

/// One flat `cmd *` row in an agent's `Permissions` console.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionRuleRowView {
    /// Stored `permission_rules.id` for this agent, if backed by an explicit DB row.
    pub id: Option<String>,
    /// Canonical `cmd *` pattern (e.g. `"git status *"`, `"cargo *"`, `"*"`).
    pub matcher: String,
    /// Verdict (`"allow"`, `"ask"`, or `"deny"`).
    pub decision: String,
    /// True for the final fallback root `*` row.
    pub is_root_wildcard: bool,
    /// Optional provenance/TTL badge (`"Default"`, `"15m grant"`).
    pub badge_label: Option<String>,
}

impl PermissionRuleRowView {
    /// Default built-in `@read-only` row (`Ask` by default, opt-in per agent).
    pub fn read_only_default() -> Self {
        Self {
            id: None,
            matcher: WEB_READ_ONLY_SHELL_MATCHER.to_string(),
            decision: "ask".to_string(),
            is_root_wildcard: false,
            badge_label: None,
        }
    }

    /// True when this row represents the built-in `"Read-only shell commands"` (`@read-only`) rule.
    pub fn is_read_only_builtin(&self) -> bool {
        !self.is_root_wildcard && self.matcher == WEB_READ_ONLY_SHELL_MATCHER
    }
}

impl Default for PermissionRuleRowView {
    fn default() -> Self {
        Self {
            id: None,
            matcher: "*".to_string(),
            decision: "ask".to_string(),
            is_root_wildcard: true,
            badge_label: None,
        }
    }
}

/// Evaluation result rendered by the live shell **Simulate** bar.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PermissionsSimResultView {
    pub decision: String,
    pub rule_id: String,
    pub reason: String,
    /// `(segment, decision, rule_id)` breakdown for compound shell commands.
    pub subcommands: Vec<(String, String, String)>,
}

/// Input + optional output of the live shell **Simulate** bar.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PermissionsSimulatorView {
    pub input: String,
    pub result: Option<PermissionsSimResultView>,
}

/// Complete view model for `.permissions__console` (strictly per-agent, tabless).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PermissionsConsoleModel {
    /// Selected agent scope (`"agent:<id>"`, or empty when the crew has no agents).
    pub active_scope: String,
    /// Flat `cmd *` rules for the selected agent ending with the root `*` row (`Ask` by default).
    pub rules: Vec<PermissionRuleRowView>,
    pub simulator: PermissionsSimulatorView,
    pub notice: Option<String>,
}

impl PermissionsConsoleModel {
    pub fn default_rules() -> Vec<PermissionRuleRowView> {
        vec![
            PermissionRuleRowView::read_only_default(),
            PermissionRuleRowView::default(),
        ]
    }

    pub fn from_bootstrap(bootstrap: &ShellBootstrap) -> Self {
        let selected_agent_id = bootstrap.resolve_console_agent_id(None);
        let active_scope = if selected_agent_id.is_empty() {
            String::new()
        } else {
            format!("agent:{selected_agent_id}")
        };
        Self {
            active_scope,
            rules: Self::default_rules(),
            simulator: PermissionsSimulatorView::default(),
            notice: None,
        }
    }
}

fn render_rule_row(row: &PermissionRuleRowView, is_template: bool) -> impl IntoView + use<> {
    let rule_id = row.id.clone().unwrap_or_default();
    let delete_rule_id = rule_id.clone();
    let can_delete = row.id.is_some();
    let badge = row.badge_label.clone().unwrap_or_default();
    let has_badge = !badge.is_empty();
    let is_read_only = row.is_read_only_builtin();
    let is_builtin = row.is_root_wildcard || is_read_only;

    let choice_pairs: &[(&str, &str)] = if is_read_only {
        &[("ask", "Ask"), ("allow", "Allow")]
    } else {
        &[("deny", "Deny"), ("ask", "Ask"), ("allow", "Allow")]
    };
    let choices = choice_pairs
        .iter()
        .copied()
        .map(|(val, label)| {
            let chosen = row.decision == val;
            view! {
                <button
                    type="button"
                    class="permissions__seg-btn"
                    data-permissions-rule-set=val
                    data-permissions-matcher=row.matcher.clone()
                    data-permissions-rule-id=rule_id.clone()
                    data-chosen=chosen.then_some("")
                    aria-pressed=if chosen { "true" } else { "false" }
                >
                    {label}
                </button>
            }
        })
        .collect_view();

    view! {
        <li
            class="permissions__rule-row"
            data-permissions-rule-row
            data-permissions-filtered="false"
            data-permissions-matcher=row.matcher.clone()
            data-permissions-rule-id=(!rule_id.is_empty()).then_some(rule_id.clone())
            data-permissions-builtin=is_builtin.then_some("")
            data-permissions-root=row.is_root_wildcard.then_some("")
            hidden=is_template
        >
            <span class="permissions__lead-slot" aria-hidden="true">
                <span class="permissions__verdict-dot" data-decision=row.decision.clone()></span>
            </span>
            <div class="permissions__row-main">
                <div class="permissions__row-head">
                    {if row.is_root_wildcard {
                        view! {
                            <span class="permissions__row-label">"All other shell commands"</span>
                        }
                        .into_any()
                    } else if is_read_only {
                        view! {
                            <span class="permissions__row-label">"Read-only shell commands"</span>
                        }
                        .into_any()
                    } else {
                        view! {
                            <code class="permissions__cmd-pattern">
                                {row.matcher.clone()}
                            </code>
                        }
                        .into_any()
                    }}
                    {has_badge.then(|| view! {
                        <span class="permissions__grant-note">
                            {badge}
                        </span>
                    })}
                </div>
            </div>
            <div class="permissions__row-controls">
                <div class="permissions__seg" role="group" aria-label="Rule verdict">
                    {choices}
                </div>
                <span class="permissions__trail-slot">
                    {can_delete.then(|| view! {
                        <button
                            type="button"
                            class="routines__icon-btn permissions__delete-btn"
                            data-permissions-rule-delete=delete_rule_id
                            aria-label="Delete rule"
                            title="Delete rule"
                        >
                            "×"
                        </button>
                    })}
                </span>
            </div>
        </li>
    }
}

/// Rule id of the generic `* → Ask` fallback, whose reason is noise for the operator.
const DEFAULT_ASK_RULE_ID: &str = "default.ask";

/// `(css token, label)` of the deterministic impact badge on an approval card.
fn approval_impact_badge(impact: &str) -> (&'static str, &'static str) {
    match impact {
        "read_only" => ("read_only", "Read-only"),
        "modifies" => ("modifies", "Modifies"),
        _ => ("unknown", "Unknown impact"),
    }
}

/// Reason worth showing on an approval card: anything but the generic default `* → Ask`.
fn approval_specific_reason(rule_id: &str, reason: &str) -> Option<String> {
    let reason = reason.trim();
    (rule_id != DEFAULT_ASK_RULE_ID && !reason.is_empty()).then(|| reason.to_string())
}

/// Render an inline shell approval card inside `section.stream`.
pub fn permission_approval_card(
    bootstrap: &ShellBootstrap,
    req: &PermissionApprovalCardView,
    is_template: bool,
) -> impl IntoView + use<> {
    let agent_name = bootstrap.display_name(&req.agent_id);
    let plain_speaker = agent_name.clone();
    let style = bootstrap
        .agent(&req.agent_id)
        .map(|a| sigil_style_vars(&a.persona))
        .unwrap_or_default();
    let approve_path = permission_approval_approve_api_path(&req.id);
    let reject_path = permission_approval_reject_api_path(&req.id);
    let raw_grant_candidates: Vec<String> = if !req.suggested_matchers.is_empty() {
        req.suggested_matchers
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(normalize_web_cmd_matcher)
            .collect()
    } else {
        req.suggested_matcher
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| vec![normalize_web_cmd_matcher(s)])
            .unwrap_or_default()
    };
    let mut safe_matchers: Vec<String> = Vec::new();
    let all_candidates_safe = !raw_grant_candidates.is_empty()
        && raw_grant_candidates
            .iter()
            .all(|m| is_safe_web_one_click_grant_matcher(m));
    if all_candidates_safe {
        for m in raw_grant_candidates {
            if !safe_matchers.contains(&m) {
                safe_matchers.push(m);
            }
        }
    }
    let has_safe_grant = !safe_matchers.is_empty();
    let has_multi_grant = safe_matchers.len() >= 2;
    let suggested_matcher_attr = if safe_matchers.len() == 1 {
        safe_matchers[0].clone()
    } else {
        String::new()
    };
    let suggested_matchers_attr = safe_matchers.join("\n");
    let always_allow_label = match safe_matchers.as_slice() {
        [only] => format!("Always allow \"{only}\""),
        many if many.len() >= 2 => format!("Always allow {} rules", many.len()),
        _ => "Always allow".to_string(),
    };
    let grant_preview_pills = safe_matchers
        .iter()
        .map(|matcher| {
            view! {
                <code class="permissions-card__grant-rule">{matcher.clone()}</code>
            }
        })
        .collect_view();
    let origin = req.origin_label.clone().unwrap_or_default();
    let has_origin = !origin.is_empty();
    let (impact_token, impact_label) = approval_impact_badge(&req.impact);
    let description_text = req
        .description
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .map(str::to_string);
    let description_missing = description_text.is_none();
    let description =
        description_text.unwrap_or_else(|| "No description provided by the agent.".to_string());
    let specific_reason = approval_specific_reason(&req.rule_id, &req.reason);

    view! {
        <article
            class="utterance utterance--agent vault-card permissions-card"
            data-permission-approval-card
            data-permission-approval-id=req.id.clone()
            data-permission-approval-agent=req.agent_id.clone()
            style=style
            hidden=is_template
        >
            <header class="vault-card__header permissions-card__header">
                <h3 class="utterance__speaker inscription" data-inscription=agent_name>
                    <span class="inscription__plain">{plain_speaker}</span>
                </h3>
                <div class="permissions-card__badges">
                    {has_origin.then(|| view! {
                        <span class="permissions-card__origin">{origin}</span>
                    })}
                    <span class="vault-card__badge permissions-card__badge">
                        <span class="meridian__glyph-slot" inner_html=PERMISSIONS_GLYPH></span>
                        "Shell Approval"
                    </span>
                </div>
            </header>

            <div class="permissions-card__summary">
                <span
                    class="permissions-card__impact"
                    data-permission-impact=impact_token
                >
                    {impact_label}
                </span>
                <span
                    class="permissions-card__impact"
                    data-permission-impact="edited"
                    data-permission-impact-edited
                    hidden
                >
                    "Edited"
                </span>
                <span
                    class="permissions-card__description"
                    data-permission-description
                    data-permission-description-missing=description_missing
                >
                    {description}
                </span>
            </div>

            <div
                class="vault-card__form permissions-card__form"
                data-permission-approve-path=approve_path
                data-permission-reject-path=reject_path
                data-permission-suggested-matcher=suggested_matcher_attr
                data-permission-suggested-matchers=suggested_matchers_attr
            >
                <textarea
                    rows="1"
                    class="permissions-card__args"
                    aria-label="Shell command"
                    aria-keyshortcuts="Enter"
                    title="Enter to approve once · Shift+Enter for a new line"
                    data-permission-approval-args
                    data-permission-initial-args=req.arguments_pretty.clone()
                    spellcheck="false"
                    autocomplete="off"
                    autocapitalize="off"
                >
                    {req.arguments_pretty.clone()}
                </textarea>

                {specific_reason.map(|why| view! {
                    <p class="permissions-card__reason" data-permission-reason>{why}</p>
                })}

                <div
                    class="permissions-card__grant-preview"
                    data-permission-grant-preview
                    hidden=!has_multi_grant
                >
                    <span class="permissions-card__grant-preview-label">"Rules:"</span>
                    <div class="permissions-card__grant-rules">
                        {grant_preview_pills}
                    </div>
                </div>

                <div class="permissions-card__controls">
                    <div class="permissions-card__primary-actions">
                        <button
                            type="button"
                            class="routines__action routines__action--primary"
                            data-permission-approve-once
                            title="Approve once (Enter)"
                        >
                            {inscription("Approve once".to_string())}
                        </button>
                        <button
                            type="button"
                            class="routines__action"
                            data-permission-approve-grant
                            hidden=!has_safe_grant
                        >
                            {inscription(always_allow_label)}
                        </button>
                    </div>
                    <button
                        type="button"
                        class="routines__action routines__action--danger"
                        data-permission-reject
                    >
                        {inscription("Reject".to_string())}
                    </button>
                </div>

                <p
                    class="routines__notice vault-card__error"
                    role="alert"
                    data-permission-approval-error
                    hidden
                >
                    "Command could not be approved (check syntax or workspace sandbox boundaries)."
                </p>
                <p
                    class="routines__notice vault-card__error"
                    role="alert"
                    data-permission-approval-transient-error
                    hidden
                >
                    "Request could not be completed right now. Please try again."
                </p>
            </div>
        </article>
    }
}

/// Compact workspace file diff & 1-click atomic revert card rendered in `section.stream`.
pub fn workspace_edit_pill(
    bootstrap: &ShellBootstrap,
    edit: &WorkspaceEditPillView,
    is_template: bool,
) -> impl IntoView + use<> {
    crate::diff::workspace_edit_card(bootstrap, edit, is_template)
}

/// Render `.permissions__console` (strictly per-agent, tabless).
pub fn permissions_console(
    bootstrap: &ShellBootstrap,
    model: &PermissionsConsoleModel,
) -> impl IntoView + use<> {
    let requested_agent_id = model
        .active_scope
        .strip_prefix("agent:")
        .unwrap_or(model.active_scope.as_str())
        .trim();
    let active_agent = bootstrap.resolve_active_agent(requested_agent_id);
    let active_scope = active_agent
        .map(|a| format!("agent:{}", a.id))
        .unwrap_or_default();
    let console_style = active_agent
        .map(|a| sigil_style_vars(&a.persona))
        .unwrap_or_default();
    let crew_empty = bootstrap.agents.is_empty();

    let agent_pills = bootstrap
        .agents
        .iter()
        .map(|agent| {
            let scope_val = format!("agent:{}", agent.id);
            let chosen = active_scope == scope_val;
            view! {
                <button
                    type="button"
                    role="tab"
                    aria-selected=if chosen { "true" } else { "false" }
                    class="routines__filter-pill"
                    data-permissions-scope=scope_val
                    data-permissions-agent=agent.id.clone()
                    data-chosen=chosen.then_some("")
                    style=sigil_style_vars(&agent.persona)
                >
                    <span class="routines__target-dot" aria-hidden="true"></span>
                    {inscription(agent.name.clone())}
                </button>
            }
        })
        .collect_view();

    let template_agent_pill = crew_empty.then(|| {
        view! {
            <button
                type="button"
                class="routines__filter-pill"
                data-permissions-scope="agent:template"
                data-permissions-agent="template"
                hidden
            >
                "Template"
            </button>
        }
    });

    let sim_res = model
        .simulator
        .result
        .clone()
        .unwrap_or(PermissionsSimResultView {
            decision: "ask".to_string(),
            rule_id: "default.ask".to_string(),
            reason: "Enter a shell command above to simulate its verdict.".to_string(),
            subcommands: Vec::new(),
        });
    let has_sim_res = model.simulator.result.is_some();
    let sim_subs = sim_res
        .subcommands
        .iter()
        .map(|(seg, dec, rule)| {
            view! {
                <li class="permissions__sim-sub">
                    <span class="permissions__decision-badge" data-decision=dec.clone()>{dec.clone()}</span>
                    <code>{seg.clone()}</code>
                    <span class="permissions__row-source">{rule.clone()}</span>
                </li>
            }
        })
        .collect_view();

    let effective_rules = if model.rules.is_empty() {
        PermissionsConsoleModel::default_rules()
    } else {
        model.rules.clone()
    };
    let text_rules_value = format_web_permission_rules_text(&effective_rules);
    let rule_rows = effective_rules
        .iter()
        .map(|r| render_rule_row(r, false))
        .collect_view();
    let template_rule = render_rule_row(
        &PermissionRuleRowView {
            id: Some("prule_template".to_string()),
            matcher: "git status *".to_string(),
            decision: "allow".to_string(),
            is_root_wildcard: false,
            badge_label: None,
        },
        true,
    );

    let add_choices = [("deny", "Deny"), ("ask", "Ask"), ("allow", "Allow")]
        .into_iter()
        .map(|(val, label)| {
            let chosen = val == "allow";
            view! {
                <button
                    type="button"
                    class="permissions__seg-btn"
                    data-permissions-add-decision=val
                    data-chosen=chosen.then_some("")
                    aria-pressed=if chosen { "true" } else { "false" }
                >
                    {label}
                </button>
            }
        })
        .collect_view();

    let notice_text = model.notice.clone().unwrap_or_default();
    let has_notice = model.notice.is_some();

    view! {
        <div
            class="genesis__console routines__console permissions__console"
            data-permissions-console
            data-permissions-view="list"
            data-permissions-active-scope=active_scope
            data-permissions-api-path=PERMISSIONS_API_PATH
            data-permissions-rules-path=PERMISSIONS_RULES_API_PATH
            data-permissions-batch-path=PERMISSIONS_RULES_BATCH_API_PATH
            style=console_style
        >
            <header class="genesis__header routines__header permissions__header">
                <div class="routines__title-group permissions__title-group">
                    <div class="routines__filters permissions__filters" role="tablist" aria-label="Agent permissions">
                        {agent_pills}
                        {template_agent_pill}
                    </div>
                </div>
                <div class="permissions__header-right">
                    <button
                        type="button"
                        class="routines__action permissions__mode-btn"
                        data-permissions-mode-toggle
                        aria-pressed="false"
                        hidden=crew_empty
                        title="Toggle plain-text rule editor"
                        aria-label="Toggle plain-text rule editor"
                    >
                        <span class="permissions__mode-label-text">{inscription("Text".to_string())}</span>
                        <span class="permissions__mode-label-list">{inscription("List".to_string())}</span>
                    </button>
                    <button
                        type="button"
                        class="genesis__close routines__close"
                        data-permissions-close
                        aria-label="Close permissions"
                    >
                        "×"
                    </button>
                </div>
            </header>

            <p
                class="routines__notice permissions__notice"
                role="alert"
                data-permissions-notice
                hidden=!has_notice
            >
                {notice_text}
            </p>

            {crew_empty.then(|| view! {
                <p class="routines__empty">"Create an agent to configure its shell permissions."</p>
            })}

            <section
                class="permissions__panel"
                data-permissions-panel="rules"
                hidden=crew_empty
                aria-label="Shell command rules and simulator"
            >
                <form
                    class="permissions__quick-add"
                    data-permissions-rule-form
                    data-permissions-multiline="false"
                    autocomplete="off"
                >
                    <span class="permissions__lead-slot" aria-hidden="true">
                        <span class="permissions__lead-glyph">"+"</span>
                    </span>
                    <textarea
                        rows="1"
                        class="permissions__bare-input permissions__quick-add-input"
                        data-permissions-input-matcher
                        placeholder="Add or filter command patterns (1 per line to bulk add)…"
                        aria-label="Command pattern (cmd *)"
                        autocomplete="off"
                        autocapitalize="off"
                        spellcheck="false"
                        required
                    ></textarea>
                    <div class="permissions__row-controls">
                        <input type="hidden" data-permissions-input-decision value="allow" />
                        <div class="permissions__seg" role="group" aria-label="New rule verdict">
                            {add_choices}
                        </div>
                        <span class="permissions__trail-slot permissions__trail-slot--add">
                            <button
                                type="submit"
                                class="routines__action permissions__add-btn"
                                data-permissions-add-submit
                                data-permissions-batch-count=""
                            >
                                {inscription("Add".to_string())}
                            </button>
                        </span>
                    </div>
                </form>

                <div class="permissions__rules-scroll" data-permissions-rules-scroll>
                    <ul class="permissions__rules-list" data-permissions-rules-list role="list">
                        {rule_rows}
                        {template_rule}
                    </ul>
                </div>

                <form class="permissions__simulator" data-permissions-sim-form autocomplete="off">
                    <div
                        class="permissions__sim-result"
                        data-permissions-sim-result
                        hidden=!has_sim_res
                    >
                        <div class="permissions__sim-summary">
                            <span
                                class="permissions__verdict-dot"
                                data-decision=sim_res.decision.clone()
                                aria-hidden="true"
                            ></span>
                            <span
                                class="permissions__decision-badge"
                                data-decision=sim_res.decision.clone()
                            >
                                {sim_res.decision.clone()}
                            </span>
                            <code class="permissions__sim-rule-id">{sim_res.rule_id.clone()}</code>
                            <span class="permissions__sim-reason">{sim_res.reason.clone()}</span>
                        </div>
                        {(!sim_res.subcommands.is_empty()).then(|| view! {
                            <ul class="permissions__sim-subs" role="list">{sim_subs}</ul>
                        })}
                    </div>
                    <div class="permissions__sim-row">
                        <span class="permissions__lead-slot" aria-hidden="true">
                            <span class="permissions__lead-glyph permissions__sim-glyph">"❯"</span>
                        </span>
                        <input
                            type="text"
                            class="permissions__bare-input permissions__sim-input"
                            data-permissions-sim-input
                            value=model.simulator.input.clone()
                            placeholder="Test a shell command (e.g. cargo test && git status)…"
                            aria-label="Test a shell command"
                            autocomplete="off"
                            spellcheck="false"
                        />
                        <button
                            type="submit"
                            class="routines__action permissions__sim-btn"
                        >
                            {inscription("Simulate".to_string())}
                        </button>
                    </div>
                </form>
            </section>

            <section
                class="permissions__panel permissions__text-panel"
                data-permissions-text-panel
                hidden
                aria-label="Edit shell rules as plain text"
            >
                <textarea
                    class="permissions__bare-input permissions__text-editor"
                    data-permissions-text-editor
                    aria-label="Plain-text shell permission rules"
                    placeholder="# One rule per line: allow|ask|deny <cmd *> (bare lines default to allow)"
                    autocomplete="off"
                    autocapitalize="off"
                    spellcheck="false"
                >
                    {text_rules_value}
                </textarea>
                <footer class="permissions__text-footer">
                    <span class="permissions__text-hint" data-permissions-text-meta>
                        "1 rule per line · allow | ask | deny <pattern> (bare lines default to allow · # comments ignored)"
                    </span>
                    <div
                        class="permissions__discard-guard"
                        data-permissions-discard-guard
                        hidden
                    >
                        <span class="permissions__discard-prompt">"Unsaved changes in text editor."</span>
                        <button
                            type="button"
                            class="routines__confirm-yes"
                            data-permissions-discard-confirm
                        >
                            {inscription("Discard".to_string())}
                        </button>
                        <button
                            type="button"
                            class="routines__confirm-keep"
                            data-permissions-discard-cancel
                        >
                            {inscription("Keep editing".to_string())}
                        </button>
                    </div>
                    <div class="permissions__text-actions">
                        <button
                            type="button"
                            class="routines__action"
                            data-permissions-text-cancel
                        >
                            {inscription("Cancel".to_string())}
                        </button>
                        <button
                            type="button"
                            class="routines__action routines__action--primary"
                            data-permissions-text-save
                            title="Save rules (Ctrl+Enter)"
                        >
                            {inscription("Save".to_string())}
                        </button>
                    </div>
                </footer>
            </section>
        </div>
    }
}

/// Modal dialog wrapper rendered in `main.cosmos`.
pub fn permissions_dialog(bootstrap: &ShellBootstrap) -> impl IntoView + use<> {
    let model = PermissionsConsoleModel::from_bootstrap(bootstrap);
    view! {
        <dialog
            class="genesis__dialog routines__dialog permissions__dialog"
            data-permissions-dialog
            data-permissions-ui-path=UI_PERMISSIONS_PATH
            aria-label="Permissions console"
        >
            {permissions_console(bootstrap, &model)}
        </dialog>
    }
}

/// Fragment HTML returned by `GET /ui/permissions`.
pub fn permissions_console_html(
    bootstrap: &ShellBootstrap,
    model: &PermissionsConsoleModel,
) -> String {
    ssr_render_to_html(|| permissions_console(bootstrap, model))
}
