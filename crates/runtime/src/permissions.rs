//! Deterministic per-agent `cmd *` shell governance control plane: scoped rules & grants,
//! multi-command bash structural analyzer, pure policy evaluator/simulator, silent sandbox/SSRF
//! guardrails, and durable Park & Resume approval & workspace edit-journal types.

pub mod engine;
pub mod http;
pub mod impact;
pub mod shell_parser;

use serde::{Deserialize, Serialize};

/// Per-agent rule/grant scope (`agent:<id>`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum PermissionScope {
    Agent(String),
}

impl PermissionScope {
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        let agent_id = trimmed.strip_prefix("agent:")?.trim();
        if agent_id.is_empty() || agent_id.len() > 128 || agent_id.chars().any(char::is_control) {
            return None;
        }
        Some(Self::Agent(agent_id.to_string()))
    }

    #[must_use]
    pub fn as_str(&self) -> String {
        match self {
            Self::Agent(id) => format!("agent:{id}"),
        }
    }

    #[must_use]
    pub fn agent_id(&self) -> Option<&str> {
        match self {
            Self::Agent(id) => Some(id.as_str()),
        }
    }
}

impl TryFrom<String> for PermissionScope {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value).ok_or_else(|| format!("invalid permission scope `{value}`"))
    }
}

impl From<PermissionScope> for String {
    fn from(scope: PermissionScope) -> Self {
        scope.as_str()
    }
}

/// Execution vector classified by the control plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionVector {
    Workspace,
    Shell,
    Browser,
    Mcp,
    Routine,
}

impl PermissionVector {
    pub const ALL: [Self; 5] = [
        Self::Workspace,
        Self::Shell,
        Self::Browser,
        Self::Mcp,
        Self::Routine,
    ];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Workspace => "workspace",
            Self::Shell => "shell",
            Self::Browser => "browser",
            Self::Mcp => "mcp",
            Self::Routine => "routine",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "workspace" => Some(Self::Workspace),
            "shell" => Some(Self::Shell),
            "browser" => Some(Self::Browser),
            "mcp" => Some(Self::Mcp),
            "routine" => Some(Self::Routine),
            _ => None,
        }
    }
}

/// Policy verdict (`Deny > Ask > Allow`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionEffect {
    Allow,
    Ask,
    Deny,
}

impl PermissionEffect {
    pub const ALL: [Self; 3] = [Self::Allow, Self::Ask, Self::Deny];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Ask => "ask",
            Self::Deny => "deny",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "allow" => Some(Self::Allow),
            "ask" => Some(Self::Ask),
            "deny" => Some(Self::Deny),
            _ => None,
        }
    }

    /// Strictness rank (`Deny(2) > Ask(1) > Allow(0)`).
    #[must_use]
    pub const fn strictness(self) -> u8 {
        match self {
            Self::Allow => 0,
            Self::Ask => 1,
            Self::Deny => 2,
        }
    }

    #[must_use]
    pub const fn strictest(self, other: Self) -> Self {
        if self.strictness() >= other.strictness() {
            self
        } else {
            other
        }
    }
}

/// Risk classification of a tool or sub-command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskTier {
    Tier0Read,
    Tier1LocalWrite,
    Tier2ExternalWrite,
    Tier3Destructive,
}

impl RiskTier {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tier0Read => "tier0_read",
            Self::Tier1LocalWrite => "tier1_local_write",
            Self::Tier2ExternalWrite => "tier2_external_write",
            Self::Tier3Destructive => "tier3_destructive",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "tier0_read" => Some(Self::Tier0Read),
            "tier1_local_write" => Some(Self::Tier1LocalWrite),
            "tier2_external_write" => Some(Self::Tier2ExternalWrite),
            "tier3_destructive" => Some(Self::Tier3Destructive),
            _ => None,
        }
    }
}

/// MCP `ToolAnnotations` hints extracted from `rmcp::model::Tool`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct McpToolHints {
    pub read_only_hint: Option<bool>,
    pub destructive_hint: Option<bool>,
    pub idempotent_hint: Option<bool>,
    pub open_world_hint: Option<bool>,
}

/// Stored rule or timed capability grant (`permission_rules` table).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionRuleRow {
    pub id: String,
    pub scope: PermissionScope,
    pub vector: PermissionVector,
    pub matcher: String,
    pub effect: PermissionEffect,
    pub thread_id: Option<String>,
    pub expires_at_ms: Option<i64>,
    pub source: String,
    pub description: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

impl PermissionRuleRow {
    #[must_use]
    pub fn is_active_at(&self, active_thread_id: Option<&str>, now_ms: i64) -> bool {
        if let Some(exp) = self.expires_at_ms
            && now_ms >= exp
        {
            return false;
        }
        if let Some(ref rule_thread) = self.thread_id
            && active_thread_id != Some(rule_thread.as_str())
        {
            return false;
        }
        true
    }
}

/// Maximum number of deduplicated rules accepted in a single batch submission.
pub const MAX_PERMISSION_RULES_BATCH: usize = 1_000;

/// Batch mutation strategy for `POST /api/permissions/rules/batch`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionBatchMode {
    /// Add new rules and update matching patterns while keeping unmentioned rules intact (`+` Quick-Add).
    Upsert,
    /// Declaratively synchronize all permanent shell rules for the agent (`Text` editor `Save`).
    Replace,
}

impl PermissionBatchMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Upsert => "upsert",
            Self::Replace => "replace",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "upsert" => Some(Self::Upsert),
            "replace" => Some(Self::Replace),
            _ => None,
        }
    }
}

/// One validated, deduplicated line from a plain-text permission ruleset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedPermissionRuleLine {
    pub line_number: usize,
    pub matcher: String,
    pub effect: PermissionEffect,
}

fn split_leading_effect_keyword(
    trimmed_line: &str,
    line_number: usize,
) -> Result<Option<(PermissionEffect, &str)>, String> {
    for (kw, effect) in [
        ("allow", PermissionEffect::Allow),
        ("ask", PermissionEffect::Ask),
        ("deny", PermissionEffect::Deny),
    ] {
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
            return Ok(Some((effect, rest)));
        }
        if after.chars().next().is_some_and(char::is_whitespace) {
            let rest = after.trim();
            if rest.is_empty() {
                return Err(format!(
                    "Line {line_number}: missing command pattern after \"{kw}\""
                ));
            }
            return Ok(Some((effect, rest)));
        }
    }
    Ok(None)
}

/// Parse a multi-line plain-text ruleset (`allow|ask|deny <pattern>` or bare `<pattern>`),
/// ignoring blank lines and `#` comments, silently deduplicating identical `(matcher, effect)`
/// lines, and failing closed with 1-based line numbers on invalid or conflicting rules.
pub fn parse_permission_rules_text(
    raw_text: &str,
    default_effect: PermissionEffect,
) -> Result<Vec<ParsedPermissionRuleLine>, String> {
    let mut seen: std::collections::BTreeMap<String, (PermissionEffect, usize)> =
        std::collections::BTreeMap::new();
    let mut out = Vec::new();

    for (idx, raw_line) in raw_text.split('\n').enumerate() {
        let line_number = idx + 1;
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line).trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        let (effect, raw_pattern) = match split_leading_effect_keyword(line, line_number)? {
            Some(pair) => pair,
            None => (default_effect, line),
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

        let matcher = shell_parser::normalize_cmd_matcher(raw_pattern);
        if matcher == shell_parser::READ_ONLY_SHELL_MATCHER && effect == PermissionEffect::Deny {
            return Err(format!(
                "Line {line_number}: \"@read-only\" only supports \"allow\" or \"ask\" (use \"deny *\" to block shell commands)"
            ));
        }
        if matcher.starts_with("hard_deny.") {
            return Err(format!(
                "Line {line_number}: system Hard Deny circuit breakers are padlocked and cannot be overridden"
            ));
        }
        if matcher.chars().count() > crate::store::MAX_PERMISSION_MATCHER_CHARS {
            return Err(format!(
                "Line {line_number}: permission matcher must be at most {} characters",
                crate::store::MAX_PERMISSION_MATCHER_CHARS
            ));
        }

        if let Some(&(prev_effect, first_line)) = seen.get(&matcher) {
            if prev_effect == effect {
                continue;
            }
            return Err(format!(
                "Line {line_number}: conflicting verdict for \"{matcher}\" (\"{}\" vs \"{}\" on line {first_line})",
                effect.as_str(),
                prev_effect.as_str()
            ));
        }

        if out.len() >= MAX_PERMISSION_RULES_BATCH {
            return Err(format!(
                "Line {line_number}: batch exceeds maximum of {MAX_PERMISSION_RULES_BATCH} rules"
            ));
        }

        seen.insert(matcher.clone(), (effect, line_number));
        out.push(ParsedPermissionRuleLine {
            line_number,
            matcher,
            effect,
        });
    }

    Ok(out)
}

/// Input to create or upsert a rule/grant in SQLite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewPermissionRule {
    pub scope: PermissionScope,
    pub vector: PermissionVector,
    pub matcher: String,
    pub effect: PermissionEffect,
    pub thread_id: Option<String>,
    pub expires_at_ms: Option<i64>,
    pub source: String,
    pub description: Option<String>,
}

/// Lifecycle status of a parked `Ask` ticket (`tool_approval_requests`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolApprovalStatus {
    Pending,
    Approved,
    Edited,
    Rejected,
    Superseded,
}

impl ToolApprovalStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Edited => "edited",
            Self::Rejected => "rejected",
            Self::Superseded => "superseded",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "pending" => Some(Self::Pending),
            "approved" => Some(Self::Approved),
            "edited" => Some(Self::Edited),
            "rejected" => Some(Self::Rejected),
            "superseded" => Some(Self::Superseded),
            _ => None,
        }
    }
}

/// Summary of an `Allow` tool call completed earlier in the same multi-tool LLM pass before parking.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PriorBatchToolSummary {
    pub tool_name: String,
    pub ok: bool,
    pub summary: String,
}

/// Durable parked approval ticket (`tool_approval_requests`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolApprovalRequestRow {
    pub id: String,
    pub thread_id: String,
    pub turn_id: Option<String>,
    pub routine_id: Option<String>,
    pub routine_title: Option<String>,
    pub call_id: String,
    pub audit_seq: Option<u64>,
    pub agent_id: String,
    pub origin_agent_id: Option<String>,
    pub tool_name: String,
    pub vector: PermissionVector,
    pub risk_tier: RiskTier,
    pub rule_id: String,
    pub reason: String,
    pub suggested_matcher: Option<String>,
    pub arguments_json: String,
    pub edited_arguments_json: Option<String>,
    pub status: ToolApprovalStatus,
    pub steer_note: Option<String>,
    pub checkpoint_json: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

impl ToolApprovalRequestRow {
    /// Returns all deduplicated safe 1-click grant matchers persisted with this approval
    /// (`checkpoint_json.suggested_matchers`, falling back to legacy `suggested_matcher`).
    #[must_use]
    pub fn suggested_matchers(&self) -> Vec<String> {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&self.checkpoint_json)
            && let Some(arr) = val
                .get("suggested_matchers")
                .and_then(serde_json::Value::as_array)
        {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr.iter().filter_map(serde_json::Value::as_str) {
                let trimmed = item.trim();
                if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
                    out.push(trimmed.to_string());
                }
            }
            if !out.is_empty() {
                return out;
            }
        }
        self.suggested_matcher
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| vec![s.to_string()])
            .unwrap_or_default()
    }
}

/// Input to persist a new `pending` approval ticket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewToolApprovalRequest {
    pub thread_id: String,
    pub turn_id: Option<String>,
    pub routine_id: Option<String>,
    pub routine_title: Option<String>,
    pub call_id: String,
    pub audit_seq: Option<u64>,
    pub agent_id: String,
    pub origin_agent_id: Option<String>,
    pub tool_name: String,
    pub vector: PermissionVector,
    pub risk_tier: RiskTier,
    pub rule_id: String,
    pub reason: String,
    pub suggested_matcher: Option<String>,
    pub arguments_json: String,
    pub checkpoint_json: String,
}

/// Bounded before/after workspace snapshot for 1-click revert (`workspace_edit_journal`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceEditJournalRow {
    pub id: String,
    pub turn_id: Option<String>,
    pub thread_id: Option<String>,
    pub call_id: String,
    pub agent_id: String,
    pub tool_name: String,
    pub path: String,
    pub existed_before: bool,
    pub before_content: Option<String>,
    pub after_content: Option<String>,
    pub added_lines: u32,
    pub removed_lines: u32,
    pub after_rev: String,
    pub reversible: bool,
    pub reverted_at_ms: Option<i64>,
    pub created_at_ms: i64,
}

/// Input to record a workspace edit journal row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewWorkspaceEditJournalEntry {
    pub turn_id: Option<String>,
    pub thread_id: Option<String>,
    pub call_id: String,
    pub agent_id: String,
    pub tool_name: String,
    pub path: String,
    pub existed_before: bool,
    pub before_content: Option<String>,
    pub after_content: Option<String>,
    pub added_lines: u32,
    pub removed_lines: u32,
    pub after_rev: String,
    pub reversible: bool,
}
