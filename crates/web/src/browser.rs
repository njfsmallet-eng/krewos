//! Embedded Browser observatory console: SSR view (`<dialog data-browser-dialog>`) and
//! `/ui/browser` HTML fragment.
//!
//! Styled as an Obsidian Glass Console tinted with the selected agent's `--sigil-hue`,
//! embedding the interactive noVNC viewport alongside per-agent tab affinity and clipboard sync.

use leptos::prelude::*;

use crate::bootstrap::{ShellBootstrap, query_escape};
use crate::meridian::{BROWSER_GLYPH, BROWSER_PATH, inscription};
use crate::sigil::sigil_style_vars;
use crate::ssr_render::ssr_render_to_html;

/// Fragment route returning `.browser__console` for an agent and its dedicated Chromium tab.
pub const UI_BROWSER_PATH: &str = "/ui/browser";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserConsoleModel {
    pub selected_agent_id: String,
    pub connected: bool,
    pub tab_index: Option<usize>,
    pub tab_title: String,
    pub tab_url: String,
    pub tab_crashed: bool,
    pub notice: Option<String>,
}

impl BrowserConsoleModel {
    /// Initial shell model from a [`ShellBootstrap`] (pre-selecting the intimate agent,
    /// an agent actively running a `browser_*` tool, or the crew chief).
    pub fn from_bootstrap(bootstrap: &ShellBootstrap) -> Self {
        let busy_browser_agent =
            bootstrap.first_agent_running_tool(ShellBootstrap::is_browser_tool_name);
        let selected_agent_id = bootstrap.resolve_console_agent_id(busy_browser_agent);

        Self {
            selected_agent_id,
            connected: true,
            tab_index: None,
            tab_title: String::new(),
            tab_url: String::new(),
            tab_crashed: false,
            notice: None,
        }
    }
}

/// `.browser__console`: rendered both inside `<dialog data-browser-dialog>` on initial SSR and
/// returned by `GET /ui/browser`.
pub fn browser_console(
    bootstrap: &ShellBootstrap,
    model: &BrowserConsoleModel,
) -> impl IntoView + use<> {
    let active_agent = bootstrap
        .agent(&model.selected_agent_id)
        .or_else(|| bootstrap.agents.first());
    let agent_id = active_agent
        .map(|a| a.id.clone())
        .unwrap_or_else(|| model.selected_agent_id.clone());
    let active_agent_name = active_agent
        .map(|a| a.name.clone())
        .unwrap_or_else(|| agent_id.clone());
    let reset_path = format!("/api/agents/{}/browser/reset", query_escape(&agent_id));
    let console_style = active_agent
        .map(|a| sigil_style_vars(&a.persona))
        .unwrap_or_default();

    let agent_tabs = bootstrap
        .agents
        .iter()
        .map(|agent| {
            let selected = agent.id == agent_id;
            let agent_busy =
                bootstrap.is_agent_running_tool(&agent.id, ShellBootstrap::is_browser_tool_name);
            view! {
                <button
                    type="button"
                    role="tab"
                    aria-selected=if selected { "true" } else { "false" }
                    class="browser__agent-pill"
                    data-browser-agent=agent.id.clone()
                    data-chosen=selected.then_some("")
                    data-lit=agent_busy.then_some("")
                    style=sigil_style_vars(&agent.persona)
                >
                    <span class="browser__agent-dot" aria-hidden="true"></span>
                    {inscription(agent.name.clone())}
                </button>
            }
        })
        .collect_view();

    let notice_text = model.notice.clone().unwrap_or_default();
    let has_notice = model.notice.is_some();

    view! {
        <div
            class="genesis__console browser__console"
            data-browser-console
            data-browser-agent=agent_id
            data-browser-connected=if model.connected { "true" } else { "false" }
            style=console_style
        >
            <div class="browser__chrome" data-browser-chrome>
                <header class="genesis__header browser__header">
                    <div class="browser__title-group">
                        <span class="genesis__eyebrow">"Browser"</span>
                        <div class="browser__agents" role="tablist" aria-label="Agent browser tabs">
                            {agent_tabs}
                        </div>
                    </div>
                    <div class="browser__header-actions">
                        <div class="browser__reset" data-browser-reset>
                            <button
                                type="button"
                                class="browser__action browser__reset-ask"
                                data-browser-reset-ask
                                title=format!("Clear saved passwords, cookies, and sessions for {active_agent_name}")
                                aria-label=format!("Reset browser profile for {active_agent_name}")
                            >
                                {inscription("Reset profile".to_string())}
                            </button>
                            <div
                                class="browser__reset-confirm"
                                data-browser-reset-confirm
                                hidden
                            >
                                <span class="browser__reset-prompt">
                                    {format!("Clear {active_agent_name}'s passwords & sessions?")}
                                </span>
                                <button
                                    type="button"
                                    class="browser__reset-keep"
                                    data-browser-reset-keep
                                >
                                    "Cancel"
                                </button>
                                <button
                                    type="button"
                                    class="browser__reset-yes"
                                    data-browser-reset-yes
                                    data-browser-reset-path=reset_path
                                >
                                    "Reset"
                                </button>
                            </div>
                        </div>
                        <button
                            type="button"
                            class="browser__action console-fs-btn"
                            data-browser-fullscreen-toggle
                            aria-pressed="false"
                            title="Toggle fullscreen browser"
                            aria-label="Toggle fullscreen browser"
                        >
                            <span class="console-fs-expand">{inscription("⤢ Expand".to_string())}</span>
                            <span class="console-fs-restore">{inscription("⤡ Restore".to_string())}</span>
                        </button>
                        <button
                            type="button"
                            class="genesis__close browser__close"
                            data-browser-close
                            aria-label="Close browser"
                        >
                            "×"
                        </button>
                    </div>
                </header>

                <p
                    class="browser__notice"
                    role="alert"
                    data-browser-notice
                    hidden=!has_notice
                >
                    {notice_text}
                </p>

                <div
                    class="browser__offline"
                    data-browser-offline
                    hidden=model.connected
                >
                    <span class="meridian__glyph-slot browser__offline-glyph" inner_html=BROWSER_GLYPH></span>
                    <p class="browser__offline-title">"Browser observatory is offline"</p>
                    <p class="browser__offline-hint">
                        "Start the browser sidecar container or check the MCP browser transport, then select an agent above to retry."
                    </p>
                </div>
            </div>

            <div
                class="browser__viewport"
                data-browser-viewport
                hidden=!model.connected
            >
                <iframe
                    class="browser__frame"
                    data-browser-frame
                    data-browser-src=BROWSER_PATH
                    src="about:blank"
                    allow="clipboard-read; clipboard-write"
                    title="Browser observatory"
                ></iframe>
            </div>
        </div>
    }
}

/// Modal dialog wrapper rendered in `main.cosmos`.
pub fn browser_dialog(bootstrap: &ShellBootstrap) -> impl IntoView + use<> {
    let model = BrowserConsoleModel::from_bootstrap(bootstrap);
    view! {
        <dialog
            class="genesis__dialog browser__dialog"
            data-browser-dialog
            data-browser-ui-path=UI_BROWSER_PATH
            data-browser-fullscreen="false"
            aria-label="Browser observatory"
        >
            {browser_console(bootstrap, &model)}
        </dialog>
    }
}

/// Fragment HTML returned by `GET /ui/browser`.
pub fn browser_console_html(bootstrap: &ShellBootstrap, model: &BrowserConsoleModel) -> String {
    ssr_render_to_html(|| browser_console(bootstrap, model))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_console_escapes_agent_id_in_reset_path() {
        let bootstrap = ShellBootstrap::default();
        let mut model = BrowserConsoleModel::from_bootstrap(&bootstrap);
        model.selected_agent_id = "rook/../../etc?x=1".to_string();
        let html = browser_console_html(&bootstrap, &model);
        assert!(
            html.contains(
                "data-browser-reset-path=\"/api/agents/rook%2F..%2F..%2Fetc%3Fx%3D1/browser/reset\""
            ),
            "expected percent-encoded agent_id in data-browser-reset-path, got: {html}"
        );
    }
}
