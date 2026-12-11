//! Interactive PTY & Live Agent Activity Terminal console: SSR view (`<dialog data-terminal-dialog>`)
//! and `/ui/terminal` HTML fragment.
//!
//! Styled as an Obsidian Glass Console tinted with the selected agent's `--sigil-hue`, combining:
//! 1. Multi-tab persistent PTY shells (`main`, `+`, rename, close) rendered via vendored
//!    `@xterm/xterm` (`[data-terminal-xterm-host]`) with a screen-reader/no-JS `<pre>` fallback.
//! 2. Synchronized **"Agent Activity"** split drawer (`[data-terminal-drawer]`) streaming live
//!    `shell_exec` runs with `Stop (Ctrl+C)` and recent run history.

use leptos::prelude::*;

use crate::bootstrap::{ShellBootstrap, query_escape};
use crate::meridian::{ACTIVITY_GLYPH, COPY_GLYPH, TERMINAL_GLYPH, inscription};
use crate::sigil::sigil_style_vars;
use crate::ssr_render::ssr_render_to_html;

/// Fragment route returning `.terminal__console` for an agent and its active PTY tab.
pub const UI_TERMINAL_PATH: &str = "/ui/terminal";

/// Vendored `@xterm/xterm` + addons in `assets/vendor/xterm/` (MIT, see `LICENSE*` there).
pub const XTERM_VERSION: &str = "6.0.0";
pub const XTERM_FIT_VERSION: &str = "0.11.0";
pub const XTERM_UNICODE11_VERSION: &str = "0.9.0";

pub const XTERM_MODULE_PATH: &str = "/vendor/xterm-6.0.0/xterm.mjs";
pub const XTERM_FIT_PATH: &str = "/vendor/xterm-6.0.0/addon-fit.mjs";
pub const XTERM_UNICODE11_PATH: &str = "/vendor/xterm-6.0.0/addon-unicode11.mjs";
pub const XTERM_CSS_PATH: &str = "/vendor/xterm-6.0.0/xterm.css";

pub const XTERM_MODULE_JS: &str = include_str!("../assets/vendor/xterm/xterm.mjs");
pub const XTERM_FIT_JS: &str = include_str!("../assets/vendor/xterm/addon-fit.mjs");
pub const XTERM_UNICODE11_JS: &str = include_str!("../assets/vendor/xterm/addon-unicode11.mjs");
pub const XTERM_CSS: &str = include_str!("../assets/vendor/xterm/xterm.css");
pub const XTERM_LICENSE: &str = include_str!("../assets/vendor/xterm/LICENSE");

/// Maximum persistent PTY tabs per agent.
pub const MAX_TERMINAL_TABS_PER_AGENT: usize = 6;

pub fn terminal_api_path(agent_id: &str) -> String {
    format!("/api/agents/{}/terminal", query_escape(agent_id))
}

pub fn terminal_tabs_api_path(agent_id: &str) -> String {
    format!("/api/agents/{}/terminal/tabs", query_escape(agent_id))
}

pub fn terminal_tab_item_api_path(agent_id: &str, tab_id: &str) -> String {
    format!(
        "/api/agents/{}/terminal/tabs/{}",
        query_escape(agent_id),
        query_escape(tab_id)
    )
}

pub fn terminal_tab_input_api_path(agent_id: &str, tab_id: &str) -> String {
    format!(
        "/api/agents/{}/terminal/tabs/{}/input",
        query_escape(agent_id),
        query_escape(tab_id)
    )
}

pub fn terminal_tab_ws_api_path(agent_id: &str, tab_id: &str) -> String {
    format!(
        "/api/agents/{}/terminal/tabs/{}/ws",
        query_escape(agent_id),
        query_escape(tab_id)
    )
}

pub fn terminal_exec_kill_api_path(agent_id: &str, exec_id: &str) -> String {
    format!(
        "/api/agents/{}/terminal/exec/{}/kill",
        query_escape(agent_id),
        query_escape(exec_id)
    )
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TerminalTabView {
    pub id: String,
    pub title: String,
    pub cwd: String,
    pub running: bool,
    pub cols: u16,
    pub rows: u16,
    pub seq: u64,
    pub buffer_b64: String,
    pub screen_text: String,
}

impl Default for TerminalTabView {
    fn default() -> Self {
        Self {
            id: "main".to_string(),
            title: "main".to_string(),
            cwd: String::new(),
            running: true,
            cols: 100,
            rows: 30,
            seq: 0,
            buffer_b64: String::new(),
            screen_text: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TerminalExecRunView {
    pub exec_id: String,
    pub command: String,
    /// `"running"`, `"succeeded"`, `"failed"`, `"timed_out"`, or `"killed"`.
    pub status: String,
    pub exit_code: Option<i32>,
    pub duration_label: String,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalConsoleModel {
    pub selected_agent_id: String,
    pub enabled: bool,
    pub active_tab_id: String,
    pub tabs: Vec<TerminalTabView>,
    pub exec_runs: Vec<TerminalExecRunView>,
    pub drawer_open: bool,
    pub notice: Option<String>,
}

impl TerminalConsoleModel {
    /// Initial shell model from a [`ShellBootstrap`] (pre-selecting the intimate agent,
    /// an agent actively running `shell_exec` or `terminal`, or the crew chief).
    pub fn from_bootstrap(bootstrap: &ShellBootstrap) -> Self {
        let busy_terminal_agent =
            bootstrap.first_agent_running_tool(ShellBootstrap::is_terminal_console_tool_name);
        let selected_agent_id = bootstrap.resolve_console_agent_id(busy_terminal_agent);

        Self {
            selected_agent_id,
            enabled: true,
            active_tab_id: "main".to_string(),
            tabs: vec![TerminalTabView::default()],
            exec_runs: Vec::new(),
            drawer_open: true,
            notice: None,
        }
    }
}

fn render_terminal_tab_pill(
    agent_id: &str,
    tab: &TerminalTabView,
    tab_number: usize,
    selected: bool,
    is_template: bool,
) -> impl IntoView + use<> {
    let tab_agent = agent_id.to_string();
    let group_tab_id = tab.id.clone();
    let button_tab_id = tab.id.clone();
    let tab_title = tab_number.to_string();
    let tab_cwd = tab.cwd.clone();
    let item_path = terminal_tab_item_api_path(agent_id, &tab.id);
    let input_path = terminal_tab_input_api_path(agent_id, &tab.id);
    let ws_path = terminal_tab_ws_api_path(agent_id, &tab.id);

    view! {
        <div
            class="terminal__tab-group"
            data-terminal-tab-group
            data-terminal-tab-agent=tab_agent
            data-terminal-tab-id=group_tab_id
            data-terminal-tab-path=item_path
            data-terminal-tab-input-path=input_path
            data-terminal-tab-ws-path=ws_path
            data-terminal-tab-seq=tab.seq.to_string()
            data-terminal-tab-buffer=tab.buffer_b64.clone()
            data-terminal-tab-cwd=tab_cwd
            hidden=is_template
        >
            <button
                type="button"
                role="tab"
                aria-selected=if selected { "true" } else { "false" }
                class="terminal__tab-pill"
                data-terminal-tab=button_tab_id
                data-chosen=selected.then_some("")
            >
                <span class="terminal__tab-title">{tab_title}</span>
            </button>
        </div>
    }
}

fn render_terminal_exec_row(
    agent_id: &str,
    run: &TerminalExecRunView,
    is_template: bool,
) -> impl IntoView + use<> {
    let is_running = run.status == "running";
    let status_badge_label = match run.status.as_str() {
        "running" => "Running".to_string(),
        "succeeded" => format!("Exit {}", run.exit_code.unwrap_or(0)),
        "timed_out" => "Timed out".to_string(),
        "killed" => "Interrupted".to_string(),
        _ => match run.exit_code {
            Some(code) => format!("Exit {code}"),
            None => "Failed".to_string(),
        },
    };
    let kill_path = terminal_exec_kill_api_path(agent_id, &run.exec_id);
    let mut combined_output = run.stdout.clone();
    if !run.stderr.is_empty() {
        if !combined_output.is_empty() && !combined_output.ends_with('\n') {
            combined_output.push('\n');
        }
        combined_output.push_str(&run.stderr);
    }
    let has_output = !combined_output.trim().is_empty();

    view! {
        <li
            class="terminal__exec-row"
            data-terminal-exec-row
            data-terminal-exec-id=run.exec_id.clone()
            data-terminal-exec-status=run.status.clone()
            hidden=is_template
        >
            <div class="terminal__exec-head">
                <div class="terminal__exec-meta">
                    <span
                        class="terminal__exec-dot"
                        data-lit=is_running.then_some("")
                        aria-hidden="true"
                    ></span>
                    <code class="terminal__exec-cmd">{run.command.clone()}</code>
                </div>
                <div class="terminal__exec-actions">
                    <span class="terminal__exec-badge">{status_badge_label}</span>
                    <span class="terminal__exec-duration">{run.duration_label.clone()}</span>
                    {(is_running || is_template).then(|| view! {
                        <button
                            type="button"
                            class="terminal__action terminal__action--danger"
                            data-terminal-exec-kill=run.exec_id.clone()
                            data-terminal-exec-kill-path=kill_path
                            title="Send SIGINT / kill process group"
                        >
                            {inscription("Stop (Ctrl+C)".to_string())}
                        </button>
                    })}
                    <button
                        type="button"
                        class="terminal__action"
                        data-terminal-exec-rerun=run.command.clone()
                        title="Run this command in your active PTY tab"
                    >
                        {inscription("▸ Run in PTY".to_string())}
                    </button>
                    <button
                        type="button"
                        class="utterance__copy terminal__exec-copy"
                        data-terminal-exec-copy
                        data-terminal-exec-raw=if has_output { combined_output.clone() } else { run.command.clone() }
                        aria-label="Copy command output"
                        title="Copy output"
                    >
                        <span class="meridian__glyph-slot" inner_html=COPY_GLYPH></span>
                    </button>
                </div>
            </div>
            {(is_running || has_output || is_template).then(|| view! {
                <pre
                    class="terminal__exec-output"
                    data-terminal-exec-output=run.exec_id.clone()
                >
                    <code>{if has_output { combined_output } else { "Waiting for output…".to_string() }}</code>
                </pre>
            })}
        </li>
    }
}

/// `.terminal__console`: rendered both inside `<dialog data-terminal-dialog>` on initial SSR and
/// returned by `GET /ui/terminal`.
pub fn terminal_console(
    bootstrap: &ShellBootstrap,
    model: &TerminalConsoleModel,
) -> impl IntoView + use<> {
    let active_agent = bootstrap
        .agent(&model.selected_agent_id)
        .or_else(|| bootstrap.agents.first());
    let agent_id = active_agent
        .map(|a| a.id.clone())
        .unwrap_or_else(|| model.selected_agent_id.clone());
    let agent_name = active_agent
        .map(|a| a.name.clone())
        .unwrap_or_else(|| "Terminal".to_string());
    let agent_hue = active_agent.map(|a| a.persona.hue().get()).unwrap_or(200);
    let console_style = active_agent
        .map(|a| sigil_style_vars(&a.persona))
        .unwrap_or_default();

    let agent_tabs = bootstrap
        .agents
        .iter()
        .map(|agent| {
            let selected = agent.id == agent_id;
            let agent_busy = bootstrap
                .is_agent_running_tool(&agent.id, ShellBootstrap::is_terminal_console_tool_name);
            view! {
                <button
                    type="button"
                    role="tab"
                    aria-selected=if selected { "true" } else { "false" }
                    class="browser__agent-pill terminal__agent-pill"
                    data-terminal-agent=agent.id.clone()
                    data-chosen=selected.then_some("")
                    data-lit=agent_busy.then_some("")
                    style=sigil_style_vars(&agent.persona)
                >
                    <span class="browser__agent-dot terminal__agent-dot" aria-hidden="true"></span>
                    {inscription(agent.name.clone())}
                </button>
            }
        })
        .collect_view();

    let active_tab = model
        .tabs
        .iter()
        .find(|t| t.id == model.active_tab_id)
        .or_else(|| model.tabs.first())
        .cloned()
        .unwrap_or_default();
    let active_tab_id = active_tab.id.clone();
    let can_open_more_tabs = model.tabs.len() < MAX_TERMINAL_TABS_PER_AGENT;
    let single_tab = model.tabs.len() <= 1;

    let session_tabs = model
        .tabs
        .iter()
        .enumerate()
        .map(|(idx, tab)| {
            let is_selected = tab.id == active_tab_id;
            render_terminal_tab_pill(&agent_id, tab, idx + 1, is_selected, false)
        })
        .collect_view();

    let template_tab = TerminalTabView {
        id: "tab-template".to_string(),
        title: "template".to_string(),
        cwd: String::new(),
        running: true,
        cols: 100,
        rows: 30,
        seq: 0,
        buffer_b64: String::new(),
        screen_text: String::new(),
    };
    let template_tab_pill = render_terminal_tab_pill(&agent_id, &template_tab, 1, false, true);

    let exec_rows = model
        .exec_runs
        .iter()
        .map(|run| render_terminal_exec_row(&agent_id, run, false))
        .collect_view();
    let template_exec = TerminalExecRunView {
        exec_id: "exec-template".to_string(),
        command: "echo template".to_string(),
        status: "running".to_string(),
        exit_code: None,
        duration_label: "0.0s".to_string(),
        stdout: String::new(),
        stderr: String::new(),
    };
    let template_exec_row = render_terminal_exec_row(&agent_id, &template_exec, true);

    let notice_text = model.notice.clone().unwrap_or_default();
    let has_notice = model.notice.is_some();

    let api_base = terminal_api_path(&agent_id);
    let tabs_api = terminal_tabs_api_path(&agent_id);
    let active_item_api = terminal_tab_item_api_path(&agent_id, &active_tab_id);
    let active_input_api = terminal_tab_input_api_path(&agent_id, &active_tab_id);
    let active_ws_api = terminal_tab_ws_api_path(&agent_id, &active_tab_id);

    view! {
        <div
            class="genesis__console terminal__console"
            data-terminal-console
            data-terminal-agent=agent_id.clone()
            data-terminal-agent-name=agent_name.clone()
            data-terminal-hue=agent_hue.to_string()
            data-terminal-enabled=if model.enabled { "true" } else { "false" }
            data-terminal-active-tab=active_tab_id.clone()
            data-terminal-api-path=api_base
            data-terminal-tabs-path=tabs_api
            data-terminal-active-item-path=active_item_api
            data-terminal-active-input-path=active_input_api
            data-terminal-active-ws-path=active_ws_api
            data-xterm-module=XTERM_MODULE_PATH
            data-xterm-fit-module=XTERM_FIT_PATH
            data-xterm-unicode-module=XTERM_UNICODE11_PATH
            style=console_style
        >
            <div class="terminal__body">
                <section class="terminal__stage" aria-label="Interactive PTY viewport">
                    <div class="terminal__chrome" data-terminal-chrome>
                        <header class="genesis__header terminal__header">
                            <div class="terminal__title-group">
                                <div class="browser__agents terminal__agents" role="tablist" aria-label="Agent terminals">
                                    {agent_tabs}
                                </div>
                            </div>
                            <div class="terminal__header-actions" data-terminal-tabs-bar>
                                <div
                                    class="terminal__tabs"
                                    role="tablist"
                                    aria-label="PTY shell sessions"
                                    data-single-tab=if single_tab { "true" } else { "false" }
                                >
                                    {session_tabs}
                                    {template_tab_pill}
                                    {can_open_more_tabs.then(|| view! {
                                        <button
                                            type="button"
                                            class="terminal__tab-new"
                                            data-terminal-tab-new
                                            title="Open a new persistent bash PTY tab in this agent's workspace"
                                            aria-label="New PTY tab"
                                        >
                                            "+"
                                        </button>
                                    })}
                                </div>
                                <button
                                    type="button"
                                    class="genesis__close terminal__close"
                                    data-terminal-close
                                    aria-label="Close terminal"
                                >
                                    "×"
                                </button>
                            </div>
                        </header>

                        <p
                            class="browser__notice terminal__notice"
                            role="alert"
                            data-terminal-notice
                            hidden=!has_notice
                        >
                            {notice_text}
                        </p>
                    </div>

                    <div
                        class="terminal__viewport"
                        data-terminal-viewport
                        tabindex="0"
                        role="application"
                        aria-label="Interactive terminal screen"
                    >
                        <div
                            class="terminal__xterm-host"
                            data-terminal-xterm-host
                        ></div>
                        <pre
                            class="terminal__screen-fallback sr-only"
                            data-terminal-screen-fallback
                            aria-live="off"
                        >
                            {active_tab.screen_text}
                        </pre>
                    </div>

                    <div
                        class="browser__offline terminal__offline"
                        data-terminal-offline
                        hidden=model.enabled
                    >
                        <span class="meridian__glyph-slot browser__offline-glyph" inner_html=TERMINAL_GLYPH></span>
                        <p class="browser__offline-title">"Sandbox shell disabled"</p>
                        <p class="browser__offline-hint">
                            "Set KREWOS_SHELL_EXEC=1 in .env to enable interactive PTY sessions."
                        </p>
                    </div>
                </section>

                <aside
                    class="terminal__drawer"
                    data-terminal-drawer
                    aria-label="Agent activity"
                >
                    <header class="terminal__drawer-head">
                        <div class="terminal__drawer-titles">
                            <span
                                class="terminal__drawer-icon"
                                inner_html=ACTIVITY_GLYPH
                                aria-hidden="true"
                            ></span>
                            <span class="terminal__drawer-title">"Agent Activity"</span>
                            <span class="terminal__drawer-sub">
                                "Live stream & process control"
                            </span>
                        </div>
                    </header>
                    <ul class="terminal__exec-list" data-terminal-exec-list role="list">
                        {exec_rows}
                        {template_exec_row}
                    </ul>
                </aside>
            </div>
        </div>
    }
}

/// Modal dialog wrapper rendered in `main.cosmos`.
pub fn terminal_dialog(bootstrap: &ShellBootstrap) -> impl IntoView + use<> {
    let model = TerminalConsoleModel::from_bootstrap(bootstrap);
    view! {
        <dialog
            class="genesis__dialog terminal__dialog"
            data-terminal-dialog
            data-terminal-ui-path=UI_TERMINAL_PATH
            aria-label="Interactive terminal"
        >
            {terminal_console(bootstrap, &model)}
        </dialog>
    }
}

/// Fragment HTML returned by `GET /ui/terminal`.
pub fn terminal_console_html(bootstrap: &ShellBootstrap, model: &TerminalConsoleModel) -> String {
    ssr_render_to_html(|| terminal_console(bootstrap, model))
}
