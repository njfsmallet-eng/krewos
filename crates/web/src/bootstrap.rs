//! Server facts for one render of the cosmos shell.
//!
//! The runtime fills a [`ShellBootstrap`] from the store and the live presence registry and
//! provides it as Leptos context; every region of the page renders from it alone. Nothing here
//! performs I/O, so SSR tests build bootstraps by hand.

use std::collections::BTreeMap;

use krewos_events::Presence;

use crate::agents_model::AgentListItem;
use crate::sigil::CrewRank;

/// Which part of the cosmos the URL addresses (`/`, `/?agent=<id>`, `/?circle=<thread_id>`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum CosmosView {
    /// Every agent floating free.
    #[default]
    Field,
    /// One agent up close, with its DM transcript.
    Intimate(String),
    /// A group canal: its members in a row, with the thread's transcript.
    Circle(String),
}

impl CosmosView {
    /// Parse the view query; a circle wins over an agent; blank values are ignored.
    pub fn from_query(agent: Option<&str>, circle: Option<&str>) -> Self {
        let pick = |value: Option<&str>| {
            value
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_string)
        };
        match (pick(circle), pick(agent)) {
            (Some(circle), _) => Self::Circle(circle),
            (None, Some(agent)) => Self::Intimate(agent),
            (None, None) => Self::Field,
        }
    }

    /// `data-view` name.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Field => "field",
            Self::Intimate(_) => "intimate",
            Self::Circle(_) => "circle",
        }
    }

    /// Canonical URL of the view.
    pub fn href(&self) -> String {
        match self {
            Self::Field => "/".to_string(),
            Self::Intimate(agent_id) => agent_href(agent_id),
            Self::Circle(thread_id) => circle_href(thread_id),
        }
    }

    /// The view again, with `error=<code>` so SSR renders the notice.
    pub fn rejected_href(&self, notice: UiNotice) -> String {
        let href = self.href();
        let separator = if href.contains('?') { '&' } else { '?' };
        format!("{href}{separator}error={}", notice.code())
    }

    /// URL of an older transcript page (`?before=<cursor_id>`) for the current view.
    pub fn before_href(&self, cursor_id: &str) -> String {
        let href = self.href();
        let separator = if href.contains('?') { '&' } else { '?' };
        format!("{href}{separator}before={}", query_escape(cursor_id))
    }
}

pub fn agent_href(agent_id: &str) -> String {
    format!("/?agent={}", query_escape(agent_id))
}

pub fn circle_href(thread_id: &str) -> String {
    format!("/?circle={}", query_escape(thread_id))
}

/// Percent-encode everything outside the URL unreserved set.
pub fn query_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Server-computed presence of one agent.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PresenceView {
    pub presence: Presence,
    /// Set only while [`Presence::Tool`].
    pub tool_name: Option<String>,
}

/// Text streamed so far for an assistant message that is not persisted yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftView {
    pub message_id: String,
    pub text: String,
}

/// One agent at work for the view, from its first thought to its stored reply: a single line in
/// the stream that changes in place, so the conversation does not jump while the agent works.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveTurnView {
    pub agent_id: String,
    /// What the agent has said so far, once it speaks.
    pub draft: Option<DraftView>,
    /// The tool it runs right now, named where its reply will land.
    pub tool_name: Option<String>,
}

/// What a live line shows: a tool in use, else words being said, else a thought.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LivePhase {
    Thinking,
    Tool,
    Speaking,
}

impl LivePhase {
    /// Value of `data-live-phase`.
    pub fn name(self) -> &'static str {
        match self {
            LivePhase::Thinking => "thinking",
            LivePhase::Tool => "tool",
            LivePhase::Speaking => "speaking",
        }
    }
}

impl LiveTurnView {
    pub fn phase(&self) -> LivePhase {
        match (&self.tool_name, &self.draft) {
            (Some(_), _) => LivePhase::Tool,
            (None, Some(_)) => LivePhase::Speaking,
            (None, None) => LivePhase::Thinking,
        }
    }
}

/// One group canal in the circles navigation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CircleSummary {
    pub id: String,
    /// Stored title override; empty means "name it after its members".
    pub title: String,
    pub member_ids: Vec<String>,
}

/// One discovered skill offered by the composer `/` autocomplete for the current view.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct ComposerSkillView {
    pub id: String,
    pub description: String,
    /// Display names of circle members that own this skill (empty in 1:1 agent DM).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub member_names: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscriptRole {
    User,
    Assistant,
}

/// One image attached to a user message (id + mime for SSR and bus-shaped rows).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MessageAttachmentView {
    pub id: String,
    pub mime: String,
}

/// One persisted transcript row of the selected view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptRow {
    pub id: String,
    pub role: TranscriptRole,
    pub body: String,
    /// Speaking agent of an assistant row.
    pub agent_id: Option<String>,
    /// Store instant (`<secs>.<nanos>Z`); orders the row among the circle's whispers.
    pub created_at: String,
    /// When set on a user row, the turn did not complete (e.g. upstream LLM failure).
    pub turn_status: Option<String>,
    /// User message images in send order; empty when none.
    pub attachments: Vec<MessageAttachmentView>,
}

impl Default for TranscriptRow {
    fn default() -> Self {
        Self {
            id: String::new(),
            role: TranscriptRole::User,
            body: String::new(),
            agent_id: None,
            created_at: String::new(),
            turn_status: None,
            attachments: Vec::new(),
        }
    }
}

/// `turn_status` values that mean the user's message never reached the model.
/// Banner when the configured model rejects image input (502 `upstream_rejected_images`).
pub const UPSTREAM_REJECTED_IMAGES_NOTICE: &str =
    "The model rejected this request; it may not support images.";

pub fn upstream_turn_failure_code(turn_status: Option<&str>) -> Option<&str> {
    match turn_status {
        Some(
            "upstream_failed"
            | "upstream_unauthorized"
            | "upstream_rate_limited"
            | "upstream_unreachable"
            | "upstream_rejected_images"
            | "interrupted",
        ) => turn_status,
        _ => None,
    }
}

/// User-facing banner for a persisted or live upstream turn failure, when specialized.
pub fn upstream_turn_failure_banner(code: &str) -> Option<&'static str> {
    match code {
        "upstream_rejected_images" => Some(UPSTREAM_REJECTED_IMAGES_NOTICE),
        _ => None,
    }
}

/// One private peer message inside the selected circle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhisperView {
    pub id: String,
    pub from_agent_id: String,
    pub to_agent_id: String,
    pub body: String,
    pub created_at: String,
}

/// One secret input item inside a [`VaultSecretRequestView`] card in the conversation stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultRequestItemView {
    pub name: String,
    pub label: String,
    pub description: Option<String>,
    pub required: bool,
}

impl Default for VaultRequestItemView {
    fn default() -> Self {
        Self {
            name: String::new(),
            label: String::new(),
            description: None,
            required: true,
        }
    }
}

/// An inline pending `request_secret` card rendered in the conversation stream.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VaultSecretRequestView {
    pub id: String,
    pub agent_id: String,
    pub prompt: Option<String>,
    pub items: Vec<VaultRequestItemView>,
}

/// An inline pending write-permission *Diff & Steer* approval card rendered in the stream or console.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PermissionApprovalCardView {
    pub id: String,
    pub agent_id: String,
    pub thread_id: String,
    pub tool_name: String,
    pub vector: String,
    pub risk_tier: String,
    pub rule_id: String,
    pub reason: String,
    pub arguments_pretty: String,
    /// Agent-written, plain-text, Vault-scrubbed one-sentence summary of what the command does.
    pub description: Option<String>,
    /// Deterministic display-only impact token: `read_only`, `modifies`, or `unknown`.
    pub impact: String,
    pub diff_preview: Option<String>,
    pub origin_label: Option<String>,
    pub suggested_matcher: Option<String>,
    pub suggested_matchers: Vec<String>,
}

/// Compact workspace file mutation pill rendered in the conversation stream with 1-click atomic revert.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorkspaceEditPillView {
    pub id: String,
    pub agent_id: String,
    pub path: String,
    pub operation: String,
    pub added_lines: u32,
    pub removed_lines: u32,
    pub after_rev: String,
    pub reversible: bool,
    pub reverted: bool,
    pub diff_preview: String,
    /// Structured hunk diff computed server-side (preferred over plain `diff_preview`).
    pub structured_diff: Option<crate::diff_engine::StructuredDiff>,
    /// Store timestamp (`<secs>.<nanos>Z`) for chronological interleaving in the stream.
    pub created_at: String,
}

/// One ordered checklist step inside an agent's active [`WorkingPlanView`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorkingPlanStepView {
    pub id: String,
    pub title: String,
    /// `"pending"`, `"in_progress"`, `"done"`, `"blocked"`, or `"skipped"`.
    pub status: String,
    pub note: Option<String>,
}

/// One runtime-attested discovery fact rendered inside [`WorkingPlanView`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VerifiedFactView {
    pub key: String,
    pub value: String,
    pub step_id: Option<String>,
    pub badge: String,
    pub ok: bool,
}

/// One agent's active working plan rendered in the discreet checklist dock above the composer.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorkingPlanView {
    pub agent_id: String,
    pub objective: String,
    pub constraints: Vec<String>,
    pub steps: Vec<WorkingPlanStepView>,
    pub verified_facts: Vec<VerifiedFactView>,
    pub notes: String,
    pub updated_at: String,
}

/// Outcome of a no-JS form post, carried back through `?error=<code>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiNotice {
    AgentRejected,
    AgentNameTaken,
    TurnRejected,
    TurnInProgress,
    MissingByok,
    UpstreamRejectedImages,
    CircleRejected,
    StoreUnavailable,
}

impl UiNotice {
    pub const ALL: [UiNotice; 8] = [
        UiNotice::AgentRejected,
        UiNotice::AgentNameTaken,
        UiNotice::TurnRejected,
        UiNotice::TurnInProgress,
        UiNotice::MissingByok,
        UiNotice::UpstreamRejectedImages,
        UiNotice::CircleRejected,
        UiNotice::StoreUnavailable,
    ];

    pub fn code(self) -> &'static str {
        match self {
            Self::AgentRejected => "agent-rejected",
            Self::AgentNameTaken => "agent-name-taken",
            Self::TurnRejected => "turn-rejected",
            Self::TurnInProgress => "turn-in-progress",
            Self::MissingByok => "missing-byok",
            Self::UpstreamRejectedImages => "upstream-rejected-images",
            Self::CircleRejected => "circle-rejected",
            Self::StoreUnavailable => "store-unavailable",
        }
    }

    /// Unknown codes render nothing: the URL never injects text into the page.
    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|notice| notice.code() == code)
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::AgentRejected => {
                "That agent could not be born: check the name, title and description lengths."
            }
            Self::AgentNameTaken => "An agent with this name already exists.",
            Self::TurnRejected => "Your message did not reach the agent. Try again.",
            Self::TurnInProgress => "A reply is already in progress. Try again when it finishes.",
            Self::MissingByok => {
                "No LLM API key is configured on the server: set KREWOS_LLM_API_KEY, then restart KrewOS."
            }
            Self::UpstreamRejectedImages => UPSTREAM_REJECTED_IMAGES_NOTICE,
            Self::CircleRejected => {
                "A circle needs two to six distinct agents, including the crew chief."
            }
            Self::StoreUnavailable => "The crew's memory is unavailable. Try again later.",
        }
    }
}

/// Everything one render of the cosmos needs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ShellBootstrap {
    pub view: CosmosView,
    /// Roster in store order.
    pub agents: Vec<AgentListItem>,
    /// Agents absent from the map are idle.
    pub presence: BTreeMap<String, PresenceView>,
    /// Agents at work for the view, one line each, in roster order.
    pub live: Vec<LiveTurnView>,
    pub circles: Vec<CircleSummary>,
    /// Persisted transcript of the view (empty on the field).
    pub transcript: Vec<TranscriptRow>,
    /// Whispers of the selected circle (empty elsewhere).
    pub whispers: Vec<WhisperView>,
    pub notice: Option<UiNotice>,
    /// Monotonic outbox sequence cursor at snapshot time.
    pub event_cursor: u64,
    /// Oldest loaded transcript message id when earlier messages exist (`?before=<id>`).
    pub older_cursor: Option<String>,
    /// Discovered skills available in the composer `/` autocomplete for the current view.
    pub skills: Vec<ComposerSkillView>,
    /// Number of scheduled (`active`) routines in the store at snapshot time.
    pub active_routines_count: usize,
    /// Number of routines actively executing a wake at snapshot time.
    pub running_routines_count: usize,
    /// Optional sigil hue of the primary active/running routine target.
    pub routines_hue: Option<crate::persona::Hue>,
    /// Pending `request_secret` cards for the selected conversation view (DM or Circle).
    pub pending_secret_requests: Vec<VaultSecretRequestView>,
    /// Total number of encrypted secrets stored in the Vault at snapshot time.
    pub vault_secrets_count: usize,
    /// Total number of pending secret requests across all threads at snapshot time.
    pub pending_vault_requests_count: usize,
    /// Optional sigil hue of the primary agent associated with a pending request or stored secret.
    pub vault_hue: Option<crate::persona::Hue>,
    /// Canonical thread id of the active DM or Circle view (or `"dm:<agent_id>"` before first turn).
    pub active_thread_id: Option<String>,
    /// Pending write-permission approval cards for the active conversation view.
    pub pending_approval_requests: Vec<PermissionApprovalCardView>,
    /// Total number of pending write-permission approvals across the crew at snapshot time.
    pub pending_approvals_count: usize,
    /// Optional sigil hue of the primary agent awaiting write approval.
    pub permissions_hue: Option<crate::persona::Hue>,
    /// Recent workspace file edits in the active conversation view for inline diff & 1-click revert.
    pub recent_workspace_edits: Vec<WorkspaceEditPillView>,
    /// Active working plan(s) persisted for the current DM or Circle view (Vault-scrubbed).
    pub active_working_plans: Vec<WorkingPlanView>,
}

impl ShellBootstrap {
    pub fn agent(&self, agent_id: &str) -> Option<&AgentListItem> {
        self.agents.iter().find(|agent| agent.id == agent_id)
    }

    /// Built-in native workspace file tool names that light up the Meridian Explorer station.
    pub const WORKSPACE_TOOL_NAMES: [&str; 6] = [
        "list_files",
        "search_files",
        "read_file",
        "write_file",
        "edit_file",
        "lsp",
    ];

    /// Whether `name` is one of the 6 native workspace tools (`list_files`, `search_files`,
    /// `read_file`, `write_file`, `edit_file`, `lsp`).
    pub fn is_workspace_tool_name(name: &str) -> bool {
        Self::WORKSPACE_TOOL_NAMES.contains(&name)
    }

    /// Whether `name` is an interactive browser tool that lights up the Browser observatory.
    pub fn is_browser_tool_name(name: &str) -> bool {
        name.starts_with("browser_") && name != "browser_tabs"
    }

    /// Whether `name` is a command/PTY tool that lights up an agent pill in the Terminal console.
    pub fn is_terminal_console_tool_name(name: &str) -> bool {
        name == "shell_exec" || name == "terminal"
    }

    /// Console identifier (`"workspace"`, `"terminal"`, `"browser"`, `"routines"`, or `"vault"`) opened when clicking a live tool pill.
    pub fn tool_console_target(name: &str) -> Option<&'static str> {
        if Self::is_workspace_tool_name(name) {
            Some("workspace")
        } else if Self::is_terminal_console_tool_name(name) {
            Some("terminal")
        } else if name.starts_with("browser_") {
            Some("browser")
        } else if name.starts_with("routine_") {
            Some("routines")
        } else if name == "request_secret" || name.starts_with("vault_") {
            Some("vault")
        } else {
            None
        }
    }

    /// Whether `agent_id` is currently in `Presence::Tool` with a tool matching `predicate`.
    pub fn is_agent_running_tool(&self, agent_id: &str, predicate: impl Fn(&str) -> bool) -> bool {
        self.presence.get(agent_id).is_some_and(|p| {
            p.presence == Presence::Tool && p.tool_name.as_deref().is_some_and(predicate)
        })
    }

    /// ID of the first roster agent currently executing a tool matching `predicate`.
    pub fn first_agent_running_tool(&self, predicate: impl Fn(&str) -> bool) -> Option<&str> {
        self.agents
            .iter()
            .find(|agent| self.is_agent_running_tool(&agent.id, &predicate))
            .map(|agent| agent.id.as_str())
    }

    /// Pre-selected agent ID for a console: the active intimate agent (if in roster),
    /// otherwise `preferred_agent_id` (e.g. a tool-busy agent), otherwise the crew chief.
    pub fn resolve_console_agent_id(&self, preferred_agent_id: Option<&str>) -> String {
        match &self.view {
            CosmosView::Intimate(id) if self.agent(id).is_some() => id.clone(),
            _ => preferred_agent_id
                .map(str::to_string)
                .or_else(|| self.agents.first().map(|a| a.id.clone()))
                .unwrap_or_default(),
        }
    }

    /// Resolve `requested_agent_id` in the roster, falling back to the active intimate agent
    /// or the crew chief (`self.agents.first()`).
    pub fn resolve_active_agent(&self, requested_agent_id: &str) -> Option<&AgentListItem> {
        self.agent(requested_agent_id)
            .or_else(|| match &self.view {
                CosmosView::Intimate(id) => self.agent(id),
                _ => None,
            })
            .or_else(|| self.agents.first())
    }

    /// Sigil hue of the first agent currently executing a native workspace file tool, if any.
    ///
    /// Raw `shell_exec` commands do not light up the Meridian Explorer station.
    pub fn workspace_tool_hue(&self) -> Option<u16> {
        self.tool_hue_matching(Self::is_workspace_tool_name)
    }

    /// Sigil hue of the first agent currently executing the interactive `terminal` PTY tool, if any.
    pub fn terminal_tool_hue(&self) -> Option<u16> {
        self.tool_hue_matching(|name| name == "terminal")
    }

    /// Sigil hue of the first agent currently executing a `browser_*` tool, if any.
    pub fn browser_tool_hue(&self) -> Option<u16> {
        self.tool_hue_matching(Self::is_browser_tool_name)
    }

    /// Meridian activity state (`"busy"` or `"scheduled"`) and optional `--sigil-hue` for Routines.
    pub fn routines_tool_activity(&self) -> (Option<&'static str>, Option<u16>) {
        if let Some(hue) = self.tool_hue_matching(|name| name.starts_with("routine_")) {
            return (Some("busy"), Some(hue));
        }
        if self.running_routines_count > 0 {
            return (Some("busy"), self.routines_hue.map(|h| h.get()));
        }
        if self.active_routines_count > 0 {
            return (Some("scheduled"), self.routines_hue.map(|h| h.get()));
        }
        (None, None)
    }

    /// Meridian activity state (`"busy"` when awaiting a secret or running `request_secret`)
    /// and optional `--sigil-hue` for Vault. Stored secrets at rest keep the station quiet.
    pub fn vault_tool_activity(&self) -> (Option<&'static str>, Option<u16>) {
        if let Some(hue) = self.tool_hue_matching(|name| name == "request_secret") {
            return (Some("busy"), Some(hue));
        }
        if self.pending_vault_requests_count > 0 || !self.pending_secret_requests.is_empty() {
            let hue = self
                .pending_secret_requests
                .first()
                .and_then(|req| self.agent(&req.agent_id))
                .map(|a| a.persona.hue().get())
                .or_else(|| self.vault_hue.map(|h| h.get()));
            return (Some("busy"), hue);
        }
        (None, None)
    }

    /// Meridian activity state for Permissions (always quiet at rest; approvals surface directly
    /// on the waiting agent's planet and inline in its chat stream).
    pub fn permissions_tool_activity(&self) -> (Option<&'static str>, Option<u16>) {
        (None, None)
    }

    fn tool_hue_matching(&self, predicate: impl Fn(&str) -> bool) -> Option<u16> {
        for agent in &self.agents {
            if let Some(p) = self.presence.get(&agent.id)
                && p.presence == Presence::Tool
                && p.tool_name.as_deref().is_some_and(&predicate)
            {
                return Some(agent.persona.hue().get());
            }
        }
        for (agent_id, p) in &self.presence {
            if p.presence == Presence::Tool && p.tool_name.as_deref().is_some_and(&predicate) {
                let hue = self.agent(agent_id).map_or(200, |a| a.persona.hue().get());
                return Some(hue);
            }
        }
        None
    }

    /// The first agent of the roster is the crew's sun; every other one, known or not, orbits it.
    pub fn rank_of(&self, agent_id: &str) -> CrewRank {
        if self
            .agents
            .first()
            .is_some_and(|agent| agent.id == agent_id)
        {
            CrewRank::Sun
        } else {
            CrewRank::Orbiter
        }
    }

    /// Rank the next agent born would take.
    pub fn newborn_rank(&self) -> CrewRank {
        CrewRank::of_roster_index(self.agents.len())
    }

    pub fn presence_of(&self, agent_id: &str) -> PresenceView {
        self.presence.get(agent_id).cloned().unwrap_or_default()
    }

    /// Display name, or the raw id for an agent that left the roster.
    pub fn display_name(&self, agent_id: &str) -> String {
        self.agent(agent_id)
            .map_or_else(|| agent_id.to_string(), |agent| agent.name.clone())
    }

    pub fn circle(&self, thread_id: &str) -> Option<&CircleSummary> {
        self.circles.iter().find(|circle| circle.id == thread_id)
    }

    /// Visible circle name: its title override, else its members' names.
    pub fn circle_label(&self, circle: &CircleSummary) -> String {
        if !circle.title.trim().is_empty() {
            return circle.title.trim().to_string();
        }
        self.circle_auto_label(circle)
    }

    /// The name a circle falls back to without a title: its members, in order.
    pub fn circle_auto_label(&self, circle: &CircleSummary) -> String {
        circle
            .member_ids
            .iter()
            .map(|id| self.display_name(id))
            .collect::<Vec<_>>()
            .join(" · ")
    }

    /// Circles in Meridian display order: natural, case-insensitive, diacritic-folded alphabetical
    /// order over [`Self::circle_label`], with deterministic exact-label and ID tie-breakers.
    pub fn sorted_circles(&self) -> Vec<&CircleSummary> {
        let mut keyed: Vec<(&CircleSummary, String)> = self
            .circles
            .iter()
            .map(|circle| (circle, self.circle_label(circle)))
            .collect();
        keyed.sort_by(|(a, a_label), (b, b_label)| {
            compare_circle_labels(a_label, &a.id, b_label, &b.id)
        });
        keyed.into_iter().map(|(circle, _)| circle).collect()
    }
}

/// Compare two Meridian circle display labels in natural, case-insensitive, diacritic-folded
/// alphabetical order, breaking ties deterministically by exact label then circle ID.
pub fn compare_circle_labels(
    a_label: &str,
    a_id: &str,
    b_label: &str,
    b_id: &str,
) -> std::cmp::Ordering {
    let a_folded = fold_for_alphabetical_sort(a_label);
    let b_folded = fold_for_alphabetical_sort(b_label);
    compare_natural_folded(&a_folded, &b_folded)
        .then_with(|| a_label.cmp(b_label))
        .then_with(|| a_id.cmp(b_id))
}

fn fold_for_alphabetical_sort(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        for lower in ch.to_lowercase() {
            match lower {
                '\u{0300}'..='\u{036F}' => {}
                'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => out.push('a'),
                'æ' => out.push_str("ae"),
                'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => out.push('c'),
                'ď' | 'đ' => out.push('d'),
                'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => out.push('e'),
                'ĝ' | 'ğ' | 'ġ' | 'ģ' => out.push('g'),
                'ĥ' | 'ħ' => out.push('h'),
                'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => out.push('i'),
                'ĵ' => out.push('j'),
                'ķ' => out.push('k'),
                'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => out.push('l'),
                'ñ' | 'ń' | 'ņ' | 'ň' => out.push('n'),
                'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => out.push('o'),
                'œ' => out.push_str("oe"),
                'ŕ' | 'ŗ' | 'ř' => out.push('r'),
                'ś' | 'ŝ' | 'ş' | 'š' => out.push('s'),
                'ß' => out.push_str("ss"),
                'ţ' | 'ť' | 'ŧ' => out.push('t'),
                'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => {
                    out.push('u')
                }
                'ŵ' => out.push('w'),
                'ý' | 'ÿ' | 'ŷ' => out.push('y'),
                'ź' | 'ż' | 'ž' => out.push('z'),
                other => out.push(other),
            }
        }
    }
    out
}

/// Natural comparison over already-folded strings.
///
/// Isomorphic to lexicographic order over elements where each maximal ASCII digit run is a single
/// canonical unsigned integer ordered between chars `< '0'` and chars `> '9'`, guaranteeing a
/// strict total order with no integer-overflow edge cases.
fn compare_natural_folded(a: &str, b: &str) -> std::cmp::Ordering {
    let mut ai = 0;
    let mut bi = 0;
    while ai < a.len() && bi < b.len() {
        let a_rest = &a[ai..];
        let b_rest = &b[bi..];
        let (Some(ca), Some(cb)) = (a_rest.chars().next(), b_rest.chars().next()) else {
            break;
        };
        if ca.is_ascii_digit() && cb.is_ascii_digit() {
            let a_len = a_rest
                .bytes()
                .take_while(|byte| byte.is_ascii_digit())
                .count();
            let b_len = b_rest
                .bytes()
                .take_while(|byte| byte.is_ascii_digit())
                .count();
            let a_num = a_rest[..a_len].trim_start_matches('0');
            let b_num = b_rest[..b_len].trim_start_matches('0');
            let ord = a_num.len().cmp(&b_num.len()).then_with(|| a_num.cmp(b_num));
            if ord != std::cmp::Ordering::Equal {
                return ord;
            }
            ai += a_len;
            bi += b_len;
        } else {
            let ord = ca.cmp(&cb);
            if ord != std::cmp::Ordering::Equal {
                return ord;
            }
            ai += ca.len_utf8();
            bi += cb.len_utf8();
        }
    }
    (a.len() - ai).cmp(&(b.len() - bi))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_query_parsing_prefers_circle_and_ignores_blanks() {
        assert_eq!(CosmosView::from_query(None, None), CosmosView::Field);
        assert_eq!(
            CosmosView::from_query(Some("  "), Some("")),
            CosmosView::Field
        );
        assert_eq!(
            CosmosView::from_query(Some("nova"), None),
            CosmosView::Intimate("nova".into())
        );
        assert_eq!(
            CosmosView::from_query(Some("nova"), Some("t1")),
            CosmosView::Circle("t1".into())
        );
    }

    #[test]
    fn hrefs_escape_ids() {
        assert_eq!(CosmosView::Field.href(), "/");
        assert_eq!(agent_href("nova-2"), "/?agent=nova-2");
        assert_eq!(circle_href("a b&c"), "/?circle=a%20b%26c");
    }

    #[test]
    fn rejected_hrefs_keep_the_view_and_append_the_code() {
        assert_eq!(
            CosmosView::Field.rejected_href(UiNotice::AgentRejected),
            "/?error=agent-rejected"
        );
        assert_eq!(
            CosmosView::Intimate("nova".into()).rejected_href(UiNotice::TurnRejected),
            "/?agent=nova&error=turn-rejected"
        );
    }

    #[test]
    fn notice_codes_round_trip_and_unknown_codes_are_ignored() {
        for notice in UiNotice::ALL {
            assert_eq!(UiNotice::from_code(notice.code()), Some(notice));
        }
        assert_eq!(UiNotice::from_code("<script>"), None);
    }

    #[test]
    fn upstream_rejected_images_is_a_turn_failure_with_image_banner() {
        assert_eq!(
            upstream_turn_failure_code(Some("upstream_rejected_images")),
            Some("upstream_rejected_images")
        );
        assert_eq!(
            upstream_turn_failure_banner("upstream_rejected_images"),
            Some(UPSTREAM_REJECTED_IMAGES_NOTICE)
        );
    }

    #[test]
    fn upstream_rejected_images_notice_constant_and_query_error_ssr() {
        const EXPECTED: &str = "The model rejected this request; it may not support images.";
        assert_eq!(UPSTREAM_REJECTED_IMAGES_NOTICE, EXPECTED);
        let notice = UiNotice::from_code("upstream-rejected-images").expect("query code");
        assert_eq!(notice, UiNotice::UpstreamRejectedImages);
        let bootstrap = ShellBootstrap {
            view: CosmosView::Intimate("nova".into()),
            notice: Some(notice),
            ..Default::default()
        };
        let html = crate::cosmos::cosmos_html(&bootstrap);
        assert!(
            html.contains(EXPECTED),
            "SSR banner for ?error=upstream-rejected-images must show notice text"
        );
    }

    #[test]
    fn compare_circle_labels_is_a_natural_diacritic_folded_strict_total_order() {
        let samples = [
            ("a ", "1"),
            ("a!", "1"),
            ("a01", "1"),
            ("a1", "1"),
            ("a2", "1"),
            ("a10", "1"),
            ("a999999999999999999999999999999", "1"),
            ("a1000000000000000000000000000000", "1"),
            ("aa", "1"),
            ("Alpha", "c-a"),
            ("Alpha", "c-b"),
            ("Coder", "1"),
            ("coder", "1"),
            ("CursorHacked", "1"),
            ("Equipe", "1"),
            ("Équipe", "1"),
            ("e\u{0301}tude", "1"),
            ("Java4Shell", "1"),
            ("Kubecost", "1"),
            ("Lab02", "1"),
            ("Lab2", "1"),
            ("Lab10", "1"),
            ("Nginx2Root", "1"),
            ("Oeuvre", "1"),
            ("Œuvre", "1"),
        ];

        // Verify strict total order axioms (reflexivity, antisymmetry, transitivity) across all triples.
        for (i, &(la, ia)) in samples.iter().enumerate() {
            assert_eq!(
                compare_circle_labels(la, ia, la, ia),
                std::cmp::Ordering::Equal
            );
            for (j, &(lb, ib)) in samples.iter().enumerate() {
                let ab = compare_circle_labels(la, ia, lb, ib);
                let ba = compare_circle_labels(lb, ib, la, ia);
                assert_eq!(ab, ba.reverse(), "antisymmetry failed for ({la}, {lb})");
                if i < j {
                    assert_eq!(
                        ab,
                        std::cmp::Ordering::Less,
                        "expected `{la}` ({ia}) < `{lb}` ({ib})"
                    );
                }
            }
        }
    }
}
