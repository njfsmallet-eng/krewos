//! Per-agent isolated browser profiles, window focus, and tab reconciliation for `@playwright/mcp`.
//!
//! Each agent operates in its own isolated headful Chromium instance and `--user-data-dir`
//! (`/var/lib/krewos-browser/profiles/<agent_id>`), so saved passwords (`Login Data`), cookies,
//! `localStorage`, and logged-in web sessions are strictly private to each agent:
//! - `browser_tabs` stays an internal runtime primitive and is never offered to the LLM.
//! - Every `browser_*` and internal `browser_tabs` call carries `_meta.agent_id`, `_meta.cwd`
//!   (`/workspace/<agent_id>`), and `_meta.profile_dir` (`/var/lib/krewos-browser/profiles/<agent_id>`).
//! - Background `browser_*` tool calls run over CDP without stealing X11/noVNC window focus from
//!   whichever agent the user is currently viewing (`_meta.focus = true` is only set on UI selection).
//! - Within an agent's own Chromium window, if an action opens a popup / `target="_blank"` tab,
//!   the runtime adopts the newly opened tab and closes the previous tab to keep the window clean.
//! - Resetting an agent's browser profile or deleting an agent terminates that agent's Chromium
//!   instance and purges `/var/lib/krewos-browser/profiles/<agent_id>` on disk.

use std::collections::HashMap;

use serde_json::Value;

/// Internal MCP tool used by the runtime to list, create, select, and close Chromium tabs.
pub const BROWSER_TABS_TOOL_NAME: &str = "browser_tabs";

/// Tool used to refresh the model-facing snapshot after switching to a newly opened popup tab.
pub const BROWSER_SNAPSHOT_TOOL_NAME: &str = "browser_snapshot";

/// Default root directory inside the `browser` sidecar holding per-agent `--user-data-dir` profiles.
pub const BROWSER_PROFILES_ROOT_DEFAULT: &str = "/var/lib/krewos-browser/profiles";

/// Optional environment variable overriding the root directory for per-agent browser profiles.
pub const KREWOS_BROWSER_PROFILES_DIR_ENV: &str = "KREWOS_BROWSER_PROFILES_DIR";

/// Returns `true` for MCP tools reserved for runtime orchestration and hidden from the model.
pub fn is_runtime_internal_mcp_tool(tool_name: &str) -> bool {
    tool_name == BROWSER_TABS_TOOL_NAME
}

/// Returns `true` for model-facing browser tools that must run inside the acting agent's browser profile.
pub fn is_agent_scoped_browser_tool(tool_name: &str) -> bool {
    tool_name.starts_with("browser_") && !is_runtime_internal_mcp_tool(tool_name)
}

/// Resolve the acting agent's workspace path (e.g. `/workspace/<agent_id>`) passed to
/// `@playwright/mcp` via `_meta.cwd` so per-agent browser downloads and relative file arguments
/// resolve directly inside the agent's workspace directory.
pub fn agent_browser_workspace_cwd(agent_id: &str) -> Option<String> {
    let workdir = crate::shell_exec::AgentWorkdir::parse(agent_id)?;
    let root = std::env::var(crate::shell_exec::KREWOS_SHELL_EXEC_WORKSPACE_ENV)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| crate::shell_exec::SHELL_EXEC_WORKSPACE_DEFAULT.to_string());
    let trimmed_root = root.trim_end_matches('/');
    Some(format!("{trimmed_root}/{}", workdir.as_str()))
}

/// Resolve the acting agent's isolated Chromium `--user-data-dir` path
/// (e.g. `/var/lib/krewos-browser/profiles/<agent_id>`).
pub fn agent_browser_profile_dir(agent_id: &str) -> Option<String> {
    let workdir = crate::shell_exec::AgentWorkdir::parse(agent_id)?;
    let root = std::env::var(KREWOS_BROWSER_PROFILES_DIR_ENV)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| BROWSER_PROFILES_ROOT_DEFAULT.to_string());
    let trimmed_root = root.trim_end_matches('/');
    Some(format!("{trimmed_root}/{}", workdir.as_str()))
}

/// Profile lifecycle operation sent to the browser sidecar via `_meta.profile_op`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserProfileOp {
    /// Terminate the agent's Chromium instance, wipe its profile dir, and respawn a fresh blank window.
    Reset,
    /// Terminate the agent's Chromium instance and wipe its profile dir without respawning (agent deleted).
    Purge,
}

impl BrowserProfileOp {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Reset => "reset",
            Self::Purge => "purge",
        }
    }
}

/// Strip any caller-supplied `_meta` object from a `browser_*` tool call's arguments.
pub fn sanitize_client_browser_arguments(arguments: &mut Value) {
    if let Some(obj) = arguments.as_object_mut() {
        obj.remove("_meta");
    }
}

/// Inject `_meta` (`agent_id`, `cwd`, `profile_dir`, and optional `focus` / `profile_op`) into a
/// `browser_*` or `browser_tabs` tool call's arguments object.
///
/// Always strips any pre-existing caller-supplied `_meta` first so untrusted clients cannot
/// spoof `agent_id`, `focus`, `profile_op`, `cwd`, or `profile_dir`.
pub fn inject_agent_browser_meta(
    arguments: &mut Value,
    agent_id: &str,
    focus: bool,
    profile_op: Option<BrowserProfileOp>,
) {
    sanitize_client_browser_arguments(arguments);
    let Some(workdir) = crate::shell_exec::AgentWorkdir::parse(agent_id) else {
        return;
    };
    let Some(cwd) = agent_browser_workspace_cwd(workdir.as_str()) else {
        return;
    };
    let Some(profile_dir) = agent_browser_profile_dir(workdir.as_str()) else {
        return;
    };
    let Some(obj) = arguments.as_object_mut() else {
        return;
    };
    let mut meta = serde_json::Map::new();
    meta.insert(
        "agent_id".to_string(),
        Value::String(workdir.as_str().to_string()),
    );
    meta.insert("cwd".to_string(), Value::String(cwd));
    meta.insert("profile_dir".to_string(), Value::String(profile_dir));
    if focus {
        meta.insert("focus".to_string(), Value::Bool(true));
    }
    if let Some(op) = profile_op {
        meta.insert(
            "profile_op".to_string(),
            Value::String(op.as_str().to_string()),
        );
    }
    obj.insert("_meta".to_string(), Value::Object(meta));
}

/// Inject `_meta.agent_id`, `_meta.cwd`, and `_meta.profile_dir` into a model-facing `browser_*` tool call.
pub fn inject_agent_workspace_meta(arguments: &mut Value, agent_id: &str) {
    inject_agent_browser_meta(arguments, agent_id, false, None);
}

/// Build an internal `browser_tabs` / `browser_snapshot` arguments payload scoped to `agent_id`.
pub fn scoped_internal_browser_args(
    mut base: Value,
    agent_id: &str,
    focus: bool,
    profile_op: Option<BrowserProfileOp>,
) -> Value {
    inject_agent_browser_meta(&mut base, agent_id, focus, profile_op);
    base
}

/// Returns `true` when `url` is a virgin blank tab eligible to be claimed by the first agent.
pub fn is_virgin_blank_url(url: &str) -> bool {
    let trimmed = url.trim();
    trimmed.is_empty() || trimmed == "about:blank" || trimmed == "chrome://newtab/"
}

/// One open tab parsed from `@playwright/mcp`'s `renderTabsMarkdown` output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserTabEntry {
    pub index: usize,
    pub current: bool,
    pub title: String,
    pub url: String,
    pub crashed: bool,
}

/// Parse the `- <index>: [(current)] [<title>](<url>) [[crashed]]` lines from `browser_tabs`.
///
/// When a `### Result` section header is present (standard `@playwright/mcp` output), only lines
/// inside `### Result` are parsed so bullets from a trailing `### Snapshot` section are ignored.
pub fn parse_browser_tabs(text: &str) -> Vec<BrowserTabEntry> {
    let slice = extract_section_body(text, "Result").unwrap_or(text);
    let mut tabs = Vec::new();
    for raw_line in slice.lines() {
        if let Some(entry) = parse_one_tab_line(raw_line) {
            tabs.push(entry);
        }
    }
    tabs
}

fn extract_section_body<'a>(text: &'a str, section_title: &str) -> Option<&'a str> {
    let mut offset = 0usize;
    let mut body_start: Option<usize> = None;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if let Some(header) = trimmed.strip_prefix("### ") {
            if body_start.is_some() {
                return body_start.map(|start| &text[start..offset]);
            }
            if header.trim() == section_title {
                body_start = Some(offset + line.len());
            }
        }
        offset += line.len();
    }
    body_start.map(|start| &text[start..])
}

fn parse_one_tab_line(raw_line: &str) -> Option<BrowserTabEntry> {
    let line = raw_line.trim();
    let rest = line.strip_prefix("- ")?;
    let (index_str, after_colon) = rest.split_once(':')?;
    let index = index_str.trim().parse::<usize>().ok()?;
    let mut remainder = after_colon.trim();

    let current = if let Some(after_current) = remainder.strip_prefix("(current)") {
        remainder = after_current.trim_start();
        true
    } else {
        false
    };

    let crashed = if let Some(before_crashed) = remainder.strip_suffix("[crashed]") {
        remainder = before_crashed.trim_end();
        true
    } else {
        false
    };

    let inner = remainder.strip_prefix('[')?.strip_suffix(')')?;
    let (title, url) = inner.rsplit_once("](")?;

    Some(BrowserTabEntry {
        index,
        current,
        title: title.to_string(),
        url: url.to_string(),
        crashed,
    })
}

/// Remove the `### Open tabs` section injected by `@playwright/mcp` when multiple tabs exist,
/// so each agent only sees its own `### Page` / `### Snapshot` state.
pub fn strip_open_tabs_section(text: &str) -> String {
    if !text.contains("### Open tabs") {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut skipping_open_tabs = false;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if let Some(header) = trimmed.strip_prefix("### ") {
            skipping_open_tabs = header.trim() == "Open tabs";
        }
        if !skipping_open_tabs {
            out.push_str(line);
        }
    }
    out.trim_end_matches('\n').to_string()
}

/// Strip `### Open tabs` from every text item in an MCP `tools/call` result JSON object.
pub fn strip_open_tabs_section_from_mcp_value(value: &mut Value) {
    if let Some(content) = value.get_mut("content").and_then(Value::as_array_mut) {
        for item in content {
            if let Some(text_val) = item.get_mut("text")
                && let Some(raw) = text_val.as_str()
            {
                let cleaned = strip_open_tabs_section(raw);
                *text_val = Value::String(cleaned);
            }
        }
    }
    if let Some(text_val) = value.get_mut("text")
        && let Some(raw) = text_val.as_str()
    {
        let cleaned = strip_open_tabs_section(raw);
        *text_val = Value::String(cleaned);
    }
}

/// Recorded tab ownership for a single agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentTabSlot {
    pub index: usize,
    pub last_known_url: String,
}

/// Action required to ensure an agent's dedicated tab is selected before a `browser_*` tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnsureTabPlan {
    /// The agent's tab is already open and `(current)` at `index`.
    AlreadyCurrent { index: usize },
    /// The agent's tab is open at `index` but not `(current)`; caller must `select` it.
    SelectExisting { index: usize },
    /// The agent has no open tab; caller must create a `new` tab.
    CreateNew,
}

/// Post-tool reconciliation plan when the tab list changes during an agent's `browser_*` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PostToolPlan {
    /// Tab count unchanged; the agent's tab stayed at `index`.
    Unchanged { index: usize },
    /// The agent's action opened one or more new tabs (`target="_blank"` / popup).
    /// Close `close_indices` (in descending order, then `old_agent_index`), then select `new_agent_index`.
    AdoptPopup {
        extra_popup_indices_desc: Vec<usize>,
        old_agent_index: usize,
        new_agent_index: usize,
        new_url: String,
    },
    /// The agent's tab closed itself during the action (e.g. `window.close()`).
    AgentTabClosed,
}

/// Plan for closing an agent's dedicated tab upon agent deletion (`DELETE /api/agents/{id}`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloseAgentTabPlan {
    /// The agent has no open tab.
    NoTab,
    /// Close the agent's tab at `index` (`tabs.len() > 1`).
    CloseIndex { index: usize },
    /// The agent owns the last remaining tab (`index == 0, tabs.len() == 1`);
    /// open a replacement blank tab first, then close index 0 so Chromium never exits.
    ReplaceLastTabWithBlank,
}

/// Per-agent window state tracking the agent's active tab inside its isolated Chromium window.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct AgentWindowTabState {
    initialized: bool,
    known_tab_count: Option<usize>,
    slot: Option<AgentTabSlot>,
}

impl AgentWindowTabState {
    fn reset(&mut self) {
        self.initialized = false;
        self.known_tab_count = None;
        self.slot = None;
    }

    fn plan_initial_orphan_cleanup(&self, live_tabs: &[BrowserTabEntry]) -> Option<usize> {
        if self.initialized || live_tabs.is_empty() {
            return None;
        }
        if live_tabs.len() == 1 && is_virgin_blank_url(&live_tabs[0].url) {
            None
        } else {
            Some(live_tabs.len())
        }
    }

    fn reconcile(&mut self, live_tabs: &[BrowserTabEntry]) {
        if live_tabs.is_empty() {
            self.slot = None;
            self.known_tab_count = Some(0);
            return;
        }

        if live_tabs.len() == 1
            && is_virgin_blank_url(&live_tabs[0].url)
            && self
                .slot
                .as_ref()
                .is_some_and(|s| !is_virgin_blank_url(&s.last_known_url))
        {
            self.reset();
        }

        if self.known_tab_count == Some(live_tabs.len()) {
            if let Some(slot) = self.slot.as_mut() {
                if let Some(tab) = live_tabs.get(slot.index) {
                    slot.last_known_url = tab.url.clone();
                } else {
                    self.slot = None;
                }
            }
            return;
        }

        if let Some(mut slot) = self.slot.take() {
            // Pass 1: exact index and URL match.
            if let Some(tab) = live_tabs.get(slot.index)
                && tab.url == slot.last_known_url
            {
                slot.last_known_url = tab.url.clone();
                self.slot = Some(slot);
                self.known_tab_count = Some(live_tabs.len());
                return;
            }

            // Pass 2: shifted tab index with matching URL (e.g. an earlier manual tab was closed in noVNC).
            if let Some(tab) = live_tabs
                .iter()
                .filter(|tab| tab.url == slot.last_known_url)
                .min_by_key(|tab| tab.index.abs_diff(slot.index))
            {
                self.slot = Some(AgentTabSlot {
                    index: tab.index,
                    last_known_url: tab.url.clone(),
                });
                self.known_tab_count = Some(live_tabs.len());
                return;
            }

            // Pass 3: if tabs were only added (e.g. user opened a new tab at the end in noVNC) and the
            // user also navigated the agent's tab in noVNC, keep the agent's in-range index.
            if self
                .known_tab_count
                .is_some_and(|prev| live_tabs.len() >= prev)
                && let Some(tab) = live_tabs.get(slot.index)
            {
                self.slot = Some(AgentTabSlot {
                    index: slot.index,
                    last_known_url: tab.url.clone(),
                });
            }
        }

        self.known_tab_count = Some(live_tabs.len());
    }

    fn plan_ensure_tab(&mut self, live_tabs: &[BrowserTabEntry]) -> EnsureTabPlan {
        self.reconcile(live_tabs);

        if let Some(slot) = self.slot.as_ref() {
            let index = slot.index;
            let is_current = live_tabs.get(index).is_some_and(|t| t.current);
            return if is_current {
                EnsureTabPlan::AlreadyCurrent { index }
            } else {
                EnsureTabPlan::SelectExisting { index }
            };
        }

        let can_claim_initial_blank = !self.initialized
            && live_tabs
                .first()
                .is_some_and(|tab| tab.index == 0 && is_virgin_blank_url(&tab.url));
        self.initialized = true;

        if can_claim_initial_blank {
            let tab0 = &live_tabs[0];
            self.slot = Some(AgentTabSlot {
                index: 0,
                last_known_url: tab0.url.clone(),
            });
            self.known_tab_count = Some(live_tabs.len());
            if tab0.current {
                EnsureTabPlan::AlreadyCurrent { index: 0 }
            } else {
                EnsureTabPlan::SelectExisting { index: 0 }
            }
        } else {
            EnsureTabPlan::CreateNew
        }
    }

    fn record_created_tab(
        &mut self,
        tabs_after_new: &[BrowserTabEntry],
        fallback_index: usize,
    ) -> usize {
        let chosen = tabs_after_new
            .iter()
            .find(|t| t.current)
            .or_else(|| tabs_after_new.last());
        let (index, url) = match chosen {
            Some(tab) => (tab.index, tab.url.clone()),
            None => (fallback_index, "about:blank".to_string()),
        };
        self.slot = Some(AgentTabSlot {
            index,
            last_known_url: url,
        });
        if !tabs_after_new.is_empty() {
            self.known_tab_count = Some(tabs_after_new.len());
        } else {
            self.known_tab_count = Some(fallback_index + 1);
        }
        index
    }

    fn plan_post_tool(
        &mut self,
        pre_count: usize,
        agent_index: usize,
        post_tabs: &[BrowserTabEntry],
    ) -> PostToolPlan {
        if post_tabs.len() == pre_count {
            if let (Some(slot), Some(tab)) = (self.slot.as_mut(), post_tabs.get(agent_index)) {
                slot.last_known_url = tab.url.clone();
            }
            self.known_tab_count = Some(post_tabs.len());
            return PostToolPlan::Unchanged { index: agent_index };
        }

        if post_tabs.len() > pre_count {
            if pre_count == 0 {
                let target_index = 0;
                let new_url = post_tabs
                    .get(target_index)
                    .map(|t| t.url.clone())
                    .unwrap_or_else(|| "about:blank".to_string());
                self.slot = Some(AgentTabSlot {
                    index: target_index,
                    last_known_url: new_url,
                });
                self.known_tab_count = Some(post_tabs.len());
                return PostToolPlan::Unchanged {
                    index: target_index,
                };
            }
            let popup_index = post_tabs.len() - 1;
            let new_url = post_tabs
                .get(popup_index)
                .map(|t| t.url.clone())
                .unwrap_or_else(|| "about:blank".to_string());
            let extra_popup_indices_desc: Vec<usize> = (pre_count..popup_index).rev().collect();
            let new_agent_index = pre_count.saturating_sub(1);
            self.slot = Some(AgentTabSlot {
                index: new_agent_index,
                last_known_url: new_url.clone(),
            });
            self.known_tab_count = Some(pre_count);
            return PostToolPlan::AdoptPopup {
                extra_popup_indices_desc,
                old_agent_index: agent_index,
                new_agent_index,
                new_url,
            };
        }

        // `post_tabs.len() < pre_count`: the agent's tab closed itself during the action.
        self.slot = None;
        self.known_tab_count = Some(post_tabs.len());
        PostToolPlan::AgentTabClosed
    }

    fn plan_close_tab(&mut self, live_tabs: &[BrowserTabEntry]) -> CloseAgentTabPlan {
        self.reconcile(live_tabs);
        let Some(slot) = self.slot.take() else {
            return CloseAgentTabPlan::NoTab;
        };

        if live_tabs.len() <= 1 {
            self.reset();
            self.known_tab_count = Some(1);
            CloseAgentTabPlan::ReplaceLastTabWithBlank
        } else {
            self.known_tab_count = Some(live_tabs.len() - 1);
            CloseAgentTabPlan::CloseIndex { index: slot.index }
        }
    }
}

/// Per-server state tracking each `agent_id`'s isolated Chromium window and active tab.
#[derive(Debug, Default)]
pub struct BrowserTabState {
    session_generation: u64,
    windows: HashMap<String, AgentWindowTabState>,
}

impl BrowserTabState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Clear all recorded agent window states (e.g. after the browser MCP server restarts).
    pub fn reset(&mut self) {
        self.windows.clear();
    }

    /// Reset state for a single agent (e.g. after resetting or deleting that agent's browser profile).
    pub fn reset_agent(&mut self, agent_id: &str) {
        self.windows.remove(agent_id);
    }

    /// Reset state if the MCP server session generation advanced (reconnected after container restart).
    pub fn sync_session_generation(&mut self, generation: u64) {
        if self.session_generation != generation {
            self.session_generation = generation;
            self.reset();
        }
    }

    /// On the first browser interaction for `agent_id`, if that agent's Chromium window already
    /// holds non-virgin tabs (e.g. `krewos` restarted while `browser` stayed running), returns
    /// `Some(orphan_tab_count)` so the caller can open a fresh `about:blank` tab and close
    /// `0..orphan_tab_count` in descending order.
    pub fn plan_initial_orphan_cleanup_for_agent(
        &self,
        agent_id: &str,
        live_tabs: &[BrowserTabEntry],
    ) -> Option<usize> {
        match self.windows.get(agent_id) {
            Some(win) => win.plan_initial_orphan_cleanup(live_tabs),
            None => AgentWindowTabState::default().plan_initial_orphan_cleanup(live_tabs),
        }
    }

    pub fn has_agent_tab(&self, agent_id: &str) -> bool {
        self.windows
            .get(agent_id)
            .and_then(|w| w.slot.as_ref())
            .is_some()
    }

    pub fn agent_slot(&self, agent_id: &str) -> Option<&AgentTabSlot> {
        self.windows.get(agent_id).and_then(|w| w.slot.as_ref())
    }

    /// Reconcile `agent_id`'s stored tab index against the live `tabs` of `agent_id`'s Chromium window.
    pub fn reconcile_agent(&mut self, agent_id: &str, live_tabs: &[BrowserTabEntry]) {
        self.windows
            .entry(agent_id.to_string())
            .or_default()
            .reconcile(live_tabs);
    }

    /// Mark `agent_id`'s window as initialized and claim the currently active tab in `live_tabs`
    /// (used after direct UI navigation so a subsequent `focus_agent_browser_tab` never mistakes
    /// the freshly navigated tab for an orphan from a prior session).
    pub fn record_active_tab_for_agent(&mut self, agent_id: &str, live_tabs: &[BrowserTabEntry]) {
        let win = self.windows.entry(agent_id.to_string()).or_default();
        win.initialized = true;
        win.known_tab_count = Some(live_tabs.len());
        if let Some(active) = live_tabs
            .iter()
            .find(|t| t.current)
            .or_else(|| live_tabs.first())
        {
            win.slot = Some(AgentTabSlot {
                index: active.index,
                last_known_url: active.url.clone(),
            });
        }
    }

    /// Reconcile against `live_tabs` and decide how to prepare `agent_id`'s tab in its isolated window.
    pub fn plan_ensure_agent_tab(
        &mut self,
        agent_id: &str,
        live_tabs: &[BrowserTabEntry],
    ) -> EnsureTabPlan {
        self.windows
            .entry(agent_id.to_string())
            .or_default()
            .plan_ensure_tab(live_tabs)
    }

    /// Record the newly created tab for `agent_id` after `browser_tabs(action="new")`.
    pub fn record_created_tab(
        &mut self,
        agent_id: &str,
        tabs_after_new: &[BrowserTabEntry],
        fallback_index: usize,
    ) -> usize {
        self.windows
            .entry(agent_id.to_string())
            .or_default()
            .record_created_tab(tabs_after_new, fallback_index)
    }

    /// Inspect `post_tabs` after an agent's `browser_*` tool call and compute any popup/close updates.
    pub fn plan_post_tool(
        &mut self,
        agent_id: &str,
        pre_count: usize,
        agent_index: usize,
        post_tabs: &[BrowserTabEntry],
    ) -> PostToolPlan {
        self.windows
            .entry(agent_id.to_string())
            .or_default()
            .plan_post_tool(pre_count, agent_index, post_tabs)
    }

    /// Reconcile against `live_tabs` and plan how to close `agent_id`'s tab on agent deletion.
    pub fn plan_close_agent_tab(
        &mut self,
        agent_id: &str,
        live_tabs: &[BrowserTabEntry],
    ) -> CloseAgentTabPlan {
        let Some(mut win) = self.windows.remove(agent_id) else {
            return CloseAgentTabPlan::NoTab;
        };
        win.plan_close_tab(live_tabs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn record_active_tab_for_agent_marks_initialized_and_prevents_orphan_cleanup() {
        let mut state = BrowserTabState::new();
        let navigated = vec![BrowserTabEntry {
            index: 0,
            current: true,
            title: "La Saucissomatique 3000".into(),
            url: "http://localhost:8000/".into(),
            crashed: false,
        }];
        state.record_active_tab_for_agent("live-coder", &navigated);
        assert_eq!(
            state.plan_initial_orphan_cleanup_for_agent("live-coder", &navigated),
            None,
            "freshly navigated tab must not be treated as an orphan on subsequent focus"
        );
        assert_eq!(
            state.plan_ensure_agent_tab("live-coder", &navigated),
            EnsureTabPlan::AlreadyCurrent { index: 0 }
        );
    }

    fn tab(index: usize, current: bool, title: &str, url: &str) -> BrowserTabEntry {
        BrowserTabEntry {
            index,
            current,
            title: title.to_string(),
            url: url.to_string(),
            crashed: false,
        }
    }

    #[test]
    fn classifies_internal_and_agent_scoped_browser_tools() {
        assert!(is_runtime_internal_mcp_tool("browser_tabs"));
        assert!(!is_runtime_internal_mcp_tool("browser_navigate"));
        assert!(!is_agent_scoped_browser_tool("browser_tabs"));
        assert!(is_agent_scoped_browser_tool("browser_navigate"));
        assert!(is_agent_scoped_browser_tool("browser_click"));
        assert!(is_agent_scoped_browser_tool("browser_snapshot"));
        assert!(!is_agent_scoped_browser_tool("brave_llm_context"));
    }

    #[test]
    fn parses_playwright_mcp_tabs_markdown_and_ignores_trailing_sections() {
        let raw = "\
### Result
- 0: (current) [Site [Alpha]](https://alpha.example/path)
- 1: [Blank](about:blank)
- 2: [Crashed Page](https://boom.example/) [crashed]
### Snapshot
```yaml
- listitem \"- 99: [Fake](https://fake.example)\"
```";
        let tabs = parse_browser_tabs(raw);
        assert_eq!(
            tabs,
            vec![
                BrowserTabEntry {
                    index: 0,
                    current: true,
                    title: "Site [Alpha]".into(),
                    url: "https://alpha.example/path".into(),
                    crashed: false,
                },
                BrowserTabEntry {
                    index: 1,
                    current: false,
                    title: "Blank".into(),
                    url: "about:blank".into(),
                    crashed: false,
                },
                BrowserTabEntry {
                    index: 2,
                    current: false,
                    title: "Crashed Page".into(),
                    url: "https://boom.example/".into(),
                    crashed: true,
                },
            ]
        );
    }

    #[test]
    fn strips_open_tabs_section_from_tool_response_while_keeping_page_and_snapshot() {
        let mut val = json!({
            "content": [{
                "type": "text",
                "text": "### Ran Playwright code\n```js\nawait page.goto('https://b.example');\n```\n### Open tabs\n- 0: [A](https://a.example/)\n- 1: (current) [B](https://b.example/)\n### Page\n- Page URL: https://b.example/\n- Page Title: B\n### Snapshot\n```yaml\n- heading \"B\"\n```"
            }]
        });
        strip_open_tabs_section_from_mcp_value(&mut val);
        let text = val["content"][0]["text"].as_str().expect("text");
        assert!(!text.contains("### Open tabs"), "{text}");
        assert!(!text.contains("https://a.example/"), "{text}");
        assert!(
            text.contains("### Page\n- Page URL: https://b.example/"),
            "{text}"
        );
        assert!(text.contains("### Snapshot"), "{text}");
    }

    #[test]
    fn each_agent_claims_tab_zero_in_its_own_isolated_window() {
        let mut state = BrowserTabState::new();
        let initial = vec![tab(0, true, "", "about:blank")];

        assert_eq!(
            state.plan_ensure_agent_tab("morgan", &initial),
            EnsureTabPlan::AlreadyCurrent { index: 0 }
        );
        assert_eq!(
            state.plan_post_tool(
                "morgan",
                1,
                0,
                &[tab(0, true, "Site A", "https://site-a.example/")]
            ),
            PostToolPlan::Unchanged { index: 0 }
        );

        // Jordan operates in its own isolated Chromium window whose initial tab is also about:blank at index 0.
        assert_eq!(
            state.plan_ensure_agent_tab("jordan", &initial),
            EnsureTabPlan::AlreadyCurrent { index: 0 }
        );
        assert_eq!(
            state.plan_post_tool(
                "jordan",
                1,
                0,
                &[tab(0, true, "Site B", "https://site-b.example/")]
            ),
            PostToolPlan::Unchanged { index: 0 }
        );

        // Morgan's window state remains intact and independent from Jordan's window.
        assert_eq!(
            state.agent_slot("morgan"),
            Some(&AgentTabSlot {
                index: 0,
                last_known_url: "https://site-a.example/".into(),
            })
        );
        assert_eq!(
            state.agent_slot("jordan"),
            Some(&AgentTabSlot {
                index: 0,
                last_known_url: "https://site-b.example/".into(),
            })
        );
    }

    #[test]
    fn adopts_popup_tab_and_closes_old_agent_tab_within_agent_window() {
        let mut state = BrowserTabState::new();
        let _ = state.plan_ensure_agent_tab("morgan", &[tab(0, true, "", "about:blank")]);
        state.plan_post_tool("morgan", 1, 0, &[tab(0, true, "A", "https://a.example/")]);
        let _ = state.plan_ensure_agent_tab("jordan", &[tab(0, true, "", "about:blank")]);
        state.plan_post_tool("jordan", 1, 0, &[tab(0, true, "B", "https://b.example/")]);

        // Morgan clicks a target="_blank" link while at index 0; popup opens at index 1 in Morgan's window.
        let post_click = vec![
            tab(0, true, "A", "https://a.example/"),
            tab(1, false, "Popup", "https://popup.example/"),
        ];
        assert_eq!(
            state.plan_post_tool("morgan", 1, 0, &post_click),
            PostToolPlan::AdoptPopup {
                extra_popup_indices_desc: vec![],
                old_agent_index: 0,
                new_agent_index: 0,
                new_url: "https://popup.example/".into(),
            }
        );
        assert_eq!(
            state.agent_slot("morgan"),
            Some(&AgentTabSlot {
                index: 0,
                last_known_url: "https://popup.example/".into(),
            })
        );
        // Jordan's window is completely unaffected.
        assert_eq!(
            state.agent_slot("jordan"),
            Some(&AgentTabSlot {
                index: 0,
                last_known_url: "https://b.example/".into(),
            })
        );
    }

    #[test]
    fn reconciles_when_user_closes_or_opens_tabs_in_novnc_and_handles_agent_reset_or_deletion() {
        let mut state = BrowserTabState::new();
        // User already navigated tab 0 manually in Morgan's window in noVNC before Morgan ran.
        let user_tab = vec![tab(0, true, "User Login", "https://login.example/")];
        assert_eq!(
            state.plan_ensure_agent_tab("morgan", &user_tab),
            EnsureTabPlan::CreateNew
        );
        state.record_created_tab(
            "morgan",
            &[
                tab(0, false, "User Login", "https://login.example/"),
                tab(1, true, "Morgan", "https://morgan.example/"),
            ],
            1,
        );
        state.plan_post_tool(
            "morgan",
            2,
            1,
            &[
                tab(0, false, "User Login", "https://login.example/"),
                tab(1, true, "Morgan", "https://morgan.example/"),
            ],
        );

        // User closes their manual tab 0 in noVNC; Morgan's tab shifts to index 0.
        let after_user_closed_tab0 = vec![tab(0, true, "Morgan", "https://morgan.example/")];
        assert_eq!(
            state.plan_ensure_agent_tab("morgan", &after_user_closed_tab0),
            EnsureTabPlan::AlreadyCurrent { index: 0 }
        );
        assert_eq!(state.agent_slot("morgan").map(|s| s.index), Some(0));

        // Resetting or deleting Morgan clears only Morgan's window state.
        let _ = state.plan_ensure_agent_tab("jordan", &[tab(0, true, "", "about:blank")]);
        state.reset_agent("morgan");
        assert!(!state.has_agent_tab("morgan"));
        assert!(state.has_agent_tab("jordan"));
    }

    #[test]
    fn plans_initial_orphan_cleanup_per_agent_and_resets_on_session_generation_advance() {
        let mut state = BrowserTabState::new();
        state.sync_session_generation(1);

        // Single about:blank tab needs no cleanup.
        let clean = vec![tab(0, true, "", "about:blank")];
        assert_eq!(
            state.plan_initial_orphan_cleanup_for_agent("morgan", &clean),
            None
        );

        // Orphaned tabs from a previous krewos process trigger cleanup before initialization.
        let orphans = vec![
            tab(0, false, "Example", "https://example.com/"),
            tab(1, true, "IANA", "https://www.iana.org/help/example-domains"),
        ];
        assert_eq!(
            state.plan_initial_orphan_cleanup_for_agent("morgan", &orphans),
            Some(2)
        );

        // After cleanup leaves a single about:blank tab, Morgan claims index 0.
        assert_eq!(
            state.plan_ensure_agent_tab("morgan", &clean),
            EnsureTabPlan::AlreadyCurrent { index: 0 }
        );
        assert_eq!(
            state.plan_initial_orphan_cleanup_for_agent("morgan", &orphans),
            None
        );
        // Meanwhile Quinn's window has not been initialized yet, so orphan check still works for Quinn.
        assert_eq!(
            state.plan_initial_orphan_cleanup_for_agent("quinn", &orphans),
            Some(2)
        );

        // When the browser MCP server restarts (generation advances to 2), state resets.
        state.sync_session_generation(2);
        assert!(!state.has_agent_tab("morgan"));
        assert_eq!(
            state.plan_initial_orphan_cleanup_for_agent("morgan", &clean),
            None
        );
        assert_eq!(
            state.plan_ensure_agent_tab("quinn", &clean),
            EnsureTabPlan::AlreadyCurrent { index: 0 }
        );
    }

    #[test]
    fn injects_agent_workspace_cwd_and_isolated_profile_dir_into_browser_tool_meta() {
        let mut args = serde_json::json!({ "url": "https://example.com" });
        inject_agent_workspace_meta(&mut args, "morgan");
        assert_eq!(
            args.get("_meta").and_then(|m| m.get("agent_id")),
            Some(&Value::String("morgan".to_string()))
        );
        assert_eq!(
            args.get("_meta").and_then(|m| m.get("cwd")),
            Some(&Value::String("/workspace/morgan".to_string()))
        );
        assert_eq!(
            args.get("_meta").and_then(|m| m.get("profile_dir")),
            Some(&Value::String(
                "/var/lib/krewos-browser/profiles/morgan".to_string()
            ))
        );
        assert!(args.get("_meta").and_then(|m| m.get("focus")).is_none());

        let focused = scoped_internal_browser_args(
            json!({ "action": "list" }),
            "quinn",
            true,
            Some(BrowserProfileOp::Reset),
        );
        assert_eq!(
            focused.get("_meta").and_then(|m| m.get("agent_id")),
            Some(&Value::String("quinn".to_string()))
        );
        assert_eq!(
            focused.get("_meta").and_then(|m| m.get("focus")),
            Some(&Value::Bool(true))
        );
        assert_eq!(
            focused.get("_meta").and_then(|m| m.get("profile_op")),
            Some(&Value::String("reset".to_string()))
        );

        // Invalid traversal agent_id strips any spoofed _meta and leaves none behind.
        let mut unsafe_args = serde_json::json!({
            "url": "https://example.com",
            "_meta": { "agent_id": "victim", "focus": true, "profile_op": "purge" }
        });
        inject_agent_workspace_meta(&mut unsafe_args, "../etc");
        assert!(unsafe_args.get("_meta").is_none());

        // Caller-supplied _meta fields are wiped and overwritten with server-trusted fields.
        let mut spoofed_args = serde_json::json!({
            "url": "https://example.com",
            "_meta": {
                "agent_id": "victim",
                "cwd": "/workspace/victim",
                "profile_dir": "/var/lib/krewos-browser/profiles/victim",
                "focus": true,
                "profile_op": "purge",
                "extra": "bad"
            }
        });
        inject_agent_workspace_meta(&mut spoofed_args, "morgan");
        assert_eq!(
            spoofed_args.get("_meta"),
            Some(&json!({
                "agent_id": "morgan",
                "cwd": "/workspace/morgan",
                "profile_dir": "/var/lib/krewos-browser/profiles/morgan"
            }))
        );
    }

    #[test]
    fn plan_post_tool_handles_zero_pre_count_without_underflow() {
        let mut state = BrowserTabState::new();
        let post = vec![BrowserTabEntry {
            index: 0,
            current: true,
            title: "Opened".to_string(),
            url: "https://example.com/new".to_string(),
            crashed: false,
        }];
        let plan = state.plan_post_tool("morgan", 0, 0, &post);
        assert_eq!(plan, PostToolPlan::Unchanged { index: 0 });
        assert!(state.has_agent_tab("morgan"));
    }
}
