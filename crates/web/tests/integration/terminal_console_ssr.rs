use krewos_events::Presence;
use krewos_web::agents_model::AgentListItem;
use krewos_web::bootstrap::{CosmosView, PresenceView, ShellBootstrap};
use krewos_web::cosmos::cosmos_html;
use krewos_web::persona::Persona;
use krewos_web::shell_progressive::SHELL_JS_MODULES;
use krewos_web::styles::APP_CSS_PARTS;
use krewos_web::terminal::{
    TerminalConsoleModel, TerminalExecRunView, TerminalTabView, UI_TERMINAL_PATH,
    terminal_console_html,
};
use krewos_web::workspace::{WorkspaceConsoleModel, workspace_console_html};

fn sample_bootstrap(view: CosmosView) -> ShellBootstrap {
    let agent = |id: &str, name: &str| AgentListItem {
        id: id.into(),
        name: name.into(),
        title: "Architect".into(),
        description: "Builds systems".into(),
        persona: Persona::derived_from_seed(id),
    };
    ShellBootstrap {
        view,
        agents: vec![agent("helios", "Helios"), agent("nyx", "Nyx")],
        ..Default::default()
    }
}

#[test]
fn cosmos_renders_terminal_meridian_station_and_modal_dialog() {
    let mut bootstrap = sample_bootstrap(CosmosView::Intimate("nyx".into()));
    let nyx_hue = bootstrap.agent("nyx").unwrap().persona.hue().get();
    bootstrap.presence.insert(
        "nyx".into(),
        PresenceView {
            presence: Presence::Tool,
            tool_name: Some("terminal".into()),
        },
    );

    let html = cosmos_html(&bootstrap);

    let browser_pos = html
        .find("data-circles-browser")
        .expect("Meridian must include Browser station");
    let ws_pos = html
        .find("data-circles-workspace")
        .expect("Meridian must include Explorer station");
    let routines_pos = html
        .find("data-circles-routines")
        .expect("Meridian must include Routines station");
    let term_pos = html
        .find("data-circles-terminal")
        .expect("Meridian must include Terminal station");
    let vault_pos = html
        .find("data-circles-vault")
        .expect("Meridian must include Vault station");

    assert!(
        browser_pos < ws_pos
            && ws_pos < routines_pos
            && routines_pos < term_pos
            && term_pos < vault_pos,
        "Meridian station order must be Browser, Explorer, Routines, Terminal, Vault"
    );
    assert!(
        html.contains("meridian__glyph--terminal")
            && html.contains("data-inscription=\"Terminal\""),
        "Terminal station must render its astral prompt glyph and Terminal inscription"
    );
    assert_eq!(bootstrap.terminal_tool_hue(), Some(nyx_hue));

    let term_tag_start = html[..term_pos].rfind('<').unwrap();
    let term_tag_end = term_pos + html[term_pos..].find('>').unwrap();
    let term_tag = &html[term_tag_start..term_tag_end];
    assert!(term_tag.contains("data-tool-state=\"busy\""), "{term_tag}");
    assert!(
        term_tag.contains(&format!("--sigil-hue:{nyx_hue}")),
        "{term_tag}"
    );

    assert!(
        html.contains("data-terminal-dialog")
            && !html.contains("data-terminal-fullscreen")
            && html.contains(&format!("data-terminal-ui-path=\"{UI_TERMINAL_PATH}\""))
            && html.contains("data-terminal-console")
            && html.contains("data-terminal-agent=\"nyx\""),
        "main.cosmos must include the Frameless Split Terminal dialog pre-selecting the intimate agent without obsolete fullscreen attribute"
    );

    let ws_model = WorkspaceConsoleModel::from_bootstrap(&bootstrap);
    let ws_html = workspace_console_html(&bootstrap, &ws_model);
    assert!(
        !ws_html.contains("data-workspace-open-terminal"),
        "Explorer must not include the redundant Open in Terminal button"
    );

    bootstrap.presence.insert(
        "nyx".into(),
        PresenceView {
            presence: Presence::Tool,
            tool_name: Some("shell_exec".into()),
        },
    );
    assert_eq!(
        bootstrap.terminal_tool_hue(),
        Some(nyx_hue),
        "shell_exec must light up the Meridian Terminal station in Nyx's intimate view"
    );
    assert_eq!(
        bootstrap.workspace_tool_hue(),
        None,
        "shell_exec must not light up the Meridian Explorer station"
    );

    let mut field_bootstrap = bootstrap.clone();
    field_bootstrap.view = CosmosView::Field;
    assert_eq!(
        field_bootstrap.terminal_tool_hue(),
        None,
        "Cosmos (field) view must never light up the Meridian Terminal station"
    );
    let mut circle_bootstrap = bootstrap.clone();
    circle_bootstrap.view = CosmosView::Circle("t1".into());
    assert_eq!(
        circle_bootstrap.terminal_tool_hue(),
        None,
        "Circle view must never light up the Meridian Terminal station"
    );
    let mut other_bootstrap = bootstrap.clone();
    other_bootstrap.view = CosmosView::Intimate("helios".into());
    assert_eq!(
        other_bootstrap.terminal_tool_hue(),
        None,
        "Helios intimate view must not show Nyx's Terminal activity"
    );

    let circles_js = SHELL_JS_MODULES
        .iter()
        .find(|(name, _)| *name == "90_circles.js")
        .map(|(_, src)| *src)
        .expect("90_circles.js module");
    assert!(
        circles_js.contains("isTerminalToolName")
            && circles_js.contains("name === \"terminal\" || name === \"shell_exec\""),
        "90_circles.js must light up the Terminal meridian station on both `terminal` and `shell_exec`"
    );
}

#[test]
fn terminal_console_renders_pty_tabs_and_live_agent_activity_drawer() {
    let bootstrap = sample_bootstrap(CosmosView::Field);
    let model = TerminalConsoleModel {
        selected_agent_id: "helios".into(),
        enabled: true,
        active_tab_id: "main".into(),
        tabs: vec![
            TerminalTabView {
                id: "main".into(),
                title: "main".into(),
                cwd: String::new(),
                running: true,
                cols: 100,
                rows: 30,
                seq: 7,
                buffer_b64: "aGVsaW9zOi93b3Jrc3BhY2UvaGVsaW9zICQgbHMK".into(),
                screen_text: "helios:/workspace/helios $ ls\n".into(),
            },
            TerminalTabView {
                id: "tab-2".into(),
                title: "dev-server".into(),
                cwd: "app".into(),
                running: true,
                cols: 100,
                rows: 30,
                seq: 3,
                buffer_b64: String::new(),
                screen_text: "Listening on :8080\n".into(),
            },
        ],
        exec_runs: vec![
            TerminalExecRunView {
                exec_id: "exec-live-1".into(),
                command: "brew install jq && jq --version".into(),
                status: "running".into(),
                exit_code: None,
                duration_label: "running".into(),
                stdout: "==> Downloading jq...\n".into(),
                stderr: String::new(),
            },
            TerminalExecRunView {
                exec_id: "exec-prev-0".into(),
                command: "cargo test --workspace".into(),
                status: "succeeded".into(),
                exit_code: Some(0),
                duration_label: "1.4s".into(),
                stdout: "test result: ok.\n".into(),
                stderr: String::new(),
            },
        ],
        drawer_open: true,
        notice: None,
    };

    let html = terminal_console_html(&bootstrap, &model);
    assert!(
        !html.contains("<span class=\"genesis__eyebrow\">Terminal</span>")
            && !html.contains("Terminal ·"),
        "Terminal must omit the redundant 'Terminal' eyebrow when the left Meridian already shows it"
    );
    assert!(html.contains("data-terminal-tab=\"main\""));
    assert!(html.contains("data-terminal-tab=\"tab-2\""));
    assert!(
        html.contains("data-single-tab=\"false\""),
        "Multi-tab terminal must expose data-single-tab=\"false\" so the [1 2 +] rail stays visible"
    );
    assert!(
        html.contains("<span class=\"terminal__tab-title\">1</span>")
            && html.contains("<span class=\"terminal__tab-title\">2</span>")
            && !html.contains("terminal__tab-dot")
            && !html.contains("terminal__tab-prompt")
            && !html.contains("terminal__tab-close")
            && !html.contains("data-terminal-tab-close")
            && !html.contains("dev-server")
            && !html.contains("Double-click to rename tab")
            && !html.contains("data-terminal-tab-rename-form"),
        "Terminal tabs must use clean 1, 2 numbering in Sora without neon dots, >_ prefixes, close crosses, or manual tab renaming"
    );
    assert!(
        html.contains("data-terminal-tab-new")
            && html.contains(">+</button>")
            && !html.contains("+ Shell"),
        "New tab button must render a concise '+' label instead of '+ Shell'"
    );
    assert!(
        !html.contains("data-terminal-cwd-badge")
            && !html.contains("terminal__cwd-badge")
            && !html.contains("Vault $ENV")
            && !html.contains("terminal__status-meta")
            && !html.contains("terminal__subbar")
            && !html.contains("terminal__stage-head"),
        "Terminal must merge agents and session controls into one single header row without subbar or double top bar"
    );
    let body_pos = html
        .find("class=\"terminal__body\"")
        .expect("terminal body");
    let stage_pos = html
        .find("class=\"terminal__stage\"")
        .expect("terminal stage");
    let chrome_pos = html
        .find("data-terminal-chrome")
        .expect("terminal single top bar");
    let tabs_bar_pos = html
        .find("data-terminal-tabs-bar")
        .expect("terminal inline tabs controls");
    let viewport_pos = html
        .find("data-terminal-viewport")
        .expect("terminal viewport");
    let drawer_pos = html.find("data-terminal-drawer").expect("terminal drawer");
    assert!(
        body_pos < stage_pos
            && stage_pos < chrome_pos
            && chrome_pos < tabs_bar_pos
            && tabs_bar_pos < viewport_pos
            && viewport_pos < drawer_pos,
        "Agent Activity must rise full height beside .terminal__stage, with a single merged top header inside .terminal__stage above the PTY viewport"
    );
    assert!(
        !html.contains("data-terminal-drawer-toggle")
            && !html.contains("data-terminal-search-toggle")
            && !html.contains("data-terminal-search-bar")
            && !html.contains("data-terminal-search-input")
            && !html.contains("data-terminal-search-prev")
            && !html.contains("data-terminal-search-next")
            && !html.contains("data-terminal-search-close")
            && !html.contains("Find in scrollback")
            && !html.contains("data-terminal-clear")
            && !html.contains("data-terminal-ask-agent")
            && !html.contains("data-terminal-fullscreen-toggle")
            && !html.contains("console-fs-btn")
            && !html.contains("⤢ Expand")
            && !html.contains("⤡ Restore")
            && html.contains("data-terminal-close"),
        "Terminal header must keep mobile Close fallback without Expand/Restore or scrollback search"
    );
    assert!(html.contains("data-terminal-viewport"));
    assert!(html.contains("data-terminal-xterm-host"));
    assert!(
        html.contains("data-terminal-active-ws-path=\"/api/agents/helios/terminal/tabs/main/ws\"")
    );
    assert!(
        html.contains("data-terminal-tab-ws-path=\"/api/agents/helios/terminal/tabs/main/ws\"")
    );
    assert!(html.contains("data-xterm-module=\"/vendor/xterm-6.0.0/xterm.mjs\""));
    assert!(html.contains("data-xterm-fit-module=\"/vendor/xterm-6.0.0/addon-fit.mjs\""));
    assert!(html.contains("data-xterm-unicode-module=\"/vendor/xterm-6.0.0/addon-unicode11.mjs\""));
    assert!(
        html.contains("data-terminal-drawer")
            && !html.contains("data-terminal-drawer hidden")
            && html.contains("meridian__glyph--activity")
            && html.contains("<span class=\"terminal__drawer-title\">Agent Activity</span>")
            && !html.contains("⚡")
            && html.contains(
                "<span class=\"terminal__drawer-sub\">Live stream &amp; process control</span>"
            )
            && !html.contains("shell_exec"),
        "Agent Activity drawer must use the monochrome wireframe activity icon instead of an orange emoji and never expose internal shell_exec tool name"
    );
    assert!(html.contains("brew install jq &amp;&amp; jq --version"));
    assert!(
        !html.contains("data-terminal-exec-stdin-form")
            && !html.contains("data-terminal-exec-stdin-input")
            && !html.contains("Send stdin"),
        "Agent Activity rows must not render any Send stdin input or button"
    );
    assert!(html.contains("data-terminal-exec-kill=\"exec-live-1\""));
    assert!(html.contains("data-terminal-exec-rerun"));

    let empty_model = TerminalConsoleModel::from_bootstrap(&bootstrap);
    let empty_html = terminal_console_html(&bootstrap, &empty_model);
    assert!(
        empty_html.contains("data-single-tab=\"true\""),
        "Single-shell terminal must mark data-single-tab=\"true\" so only the discrete '+' control shows until a 2nd shell opens"
    );
    assert!(
        !empty_html.contains("No commands recorded yet")
            && !empty_html.contains("data-terminal-exec-empty")
            && !empty_html.contains("terminal__exec-empty"),
        "Empty Agent Activity drawer must not render the 'No commands recorded yet...' placeholder"
    );

    let term_js = SHELL_JS_MODULES
        .iter()
        .find(|(name, _)| *name == "96_terminal.js")
        .map(|(_, src)| *src)
        .expect("96_terminal.js module");
    assert!(
        !term_js.contains("consoleEl.replaceWith(next)")
            && term_js.contains("copyAttributes(next, consoleEl)")
            && term_js.contains("[data-terminal-chrome]")
            && term_js.contains("[data-terminal-tabs-bar]")
            && term_js.contains("[data-terminal-drawer]")
            && !term_js.contains("data-terminal-fullscreen-toggle")
            && term_js.contains("syncOrbitPause")
            && term_js.contains("buildXtermTheme")
            && term_js.contains("loadXtermModules")
            && term_js.contains("connectTerminalSessionWs")
            && term_js.contains("mountActiveTerminalSession")
            && term_js.contains("disposeTerminalSession")
            && term_js.contains("switchCosmosToAgent(preferredAgent)")
            && term_js.contains("switchCosmosToAgent(nextAgent)"),
        "refreshTerminal must patch chrome, tabs bar, and drawer in place, theme @xterm/xterm cleanly, connect per-tab binary WebSockets, omit obsolete fullscreen toggles, sync orbit pause, and switch the background Cosmos view on modal open and agent click"
    );
    assert!(
        !term_js.contains("event.tabId")
            && term_js.contains("PTY_WS_FRAME_TAG_SNAPSHOT")
            && term_js.contains("PTY_WS_FRAME_TAG_OUTPUT")
            && term_js.contains("isAuxiliaryTerminalInput(document.activeElement)")
            && term_js.contains("handleTerminalTabExited")
            && term_js.contains("terminalRefreshSeq")
            && !term_js.contains("data-terminal-tab-close")
            && !term_js.contains("closeActiveTerminalTab")
            && term_js.contains("14px \"Iosevka Term\"")
            && !term_js.contains("data-terminal-search")
            && !term_js.contains("data-terminal-exec-stdin")
            && !term_js.contains("recomputeSearchMatches")
            && !term_js.contains("terminalSearchQuery")
            && !term_js.contains("terminalSearchMatches")
            && !term_js.contains("terminalSearchIndex"),
        "96_terminal.js must use binary WebSocket frame tags with handleTerminalTabExited, serialize refreshes with terminalRefreshSeq, guard auxiliary inputs, render in 14px Iosevka Term, and omit scrollback search"
    );

    let term_css = APP_CSS_PARTS
        .iter()
        .find(|(name, _)| *name == "79_terminal.css")
        .map(|(_, src)| *src)
        .expect("79_terminal.css");
    assert!(
        term_css.contains("font-family: var(--font-mono);")
            && !term_css.contains("SFMono-Regular")
            && !term_css.contains(".terminal__tab-close")
            && !term_css.contains(".terminal__search-bar")
            && !term_css.contains(".terminal__search-input")
            && !term_css.contains(".terminal__exec-stdin")
            && !term_css.contains(".terminal__subbar")
            && !term_css.contains(".terminal__stage-head")
            && !term_css.contains("data-terminal-fullscreen")
            && term_css.contains("grid-template-columns: minmax(0, 1fr) clamp(21rem, 30%, 34rem);")
            && term_css.contains("height: 2.75rem;")
            && term_css.contains(".terminal__tabs[data-single-tab=\"true\"] .terminal__tab-group")
            && term_css.contains(".terminal__close {\n  display: none;")
            && term_css.contains(".terminal__xterm-host {")
            && term_css.contains(".terminal__stage {")
            && term_css.contains("background: var(--bg-canvas);")
            && term_css.contains(".terminal__drawer {")
            && term_css.contains("background: var(--bg-surface);")
            && term_css.contains("border-left: 1px solid var(--border-subtle);")
            && term_css.contains(".terminal__exec-head {\n  display: flex;\n  flex-direction: column;\n  align-items: stretch;")
            && term_css.contains(".terminal__exec-meta {\n  display: flex;\n  align-items: flex-start;")
            && term_css.contains(".terminal__exec-dot {\n  flex: 0 0 auto;\n  width: 6px;\n  height: 6px;\n  margin-top: 0.42rem;")
            && term_css.contains(".terminal__exec-cmd {\n  color: var(--ink);\n  font-family: var(--font-mono);\n  font-size: 0.84rem;")
            && term_css.contains("overflow-wrap: anywhere;\n  word-break: break-word;")
            && !term_css.contains("word-break: break-all;")
            && term_css.contains(".terminal__exec-duration {\n  margin-right: auto;")
            && term_css.contains(".terminal__exec-output {")
            && term_css.contains("background: var(--bg-recessed);")
            && term_css.contains("border: 1px solid var(--border-subtle);")
            && term_css.contains("font-size: 0.8125rem;"),
        "79_terminal.css must use the unified 5-token obsidian scale (--bg-canvas for PTY, --bg-surface for Agent Activity, --bg-recessed for exec output wells, --bg-active for active tabs), one unified 2.75rem header row across both columns, desktop-hidden close button, and single-tab '+' collapse"
    );

    // Quiet micro-actions (`+` new tab and `▸ Run in PTY`) stay borderless & transparent at rest,
    // and reveal unmistakable hover/focus affordance via `--bg-active` + crisp 18% hairline border.
    for hover_selector in [
        ".terminal__action:hover,\n.terminal__action:focus-visible {",
        ".terminal__tab-new:hover,\n.terminal__tab-new:focus-visible {",
    ] {
        let block = term_css
            .split(hover_selector)
            .nth(1)
            .and_then(|tail| tail.split('}').next())
            .unwrap_or_else(|| panic!("missing hover/focus rule for {hover_selector}"));
        assert!(
            block.contains("color: var(--ink);")
                && block.contains("border-color: rgb(255 255 255 / 0.18);")
                && block.contains("background: var(--bg-active);"),
            "{hover_selector} must upgrade to crisp --bg-active + 18% border contrast on hover/focus: {block}"
        );
    }
}

#[test]
fn terminal_exec_output_sticky_bottom_autoscroll_contract() {
    use std::path::PathBuf;
    use std::process::Command;

    let term_js = SHELL_JS_MODULES
        .iter()
        .find(|(name, _)| *name == "96_terminal.js")
        .map(|(_, src)| *src)
        .expect("96_terminal.js module");

    assert!(
        term_js.contains("terminalExecScrollState")
            && term_js.contains("syncTerminalExecOutputs")
            && term_js.contains("appendExecOutputChunk")
            && term_js.contains("event.status === \"exec_output\""),
        "96_terminal.js must implement sticky-bottom auto-scroll for Agent Activity command outputs and live exec_output chunk streaming"
    );

    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let script = r#"
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";

const src = fs.readFileSync(path.join(process.cwd(), "src/js/96_terminal.js"), "utf8");

function makePre(execId, scrollHeight, clientHeight = 160) {
  const listeners = new Map();
  const codeNode = {
    textContent: "line 1\n",
    replaceChildren(str) {
      this.textContent = String(str ?? "");
    },
    append(str) {
      this.textContent += String(str ?? "");
    },
  };
  return {
    execId,
    scrollTop: 0,
    scrollHeight,
    clientHeight,
    getAttribute(attr) {
      if (attr === "data-terminal-exec-output") return execId;
      return null;
    },
    hasAttribute(attr) {
      return false;
    },
    addEventListener(type, fn) {
      listeners.set(type, fn);
    },
    triggerScroll(newTop) {
      this.scrollTop = newTop;
      const fn = listeners.get("scroll");
      if (fn) fn({ currentTarget: this, target: this });
    },
    codeNode,
  };
}

const copyButtons = new Map();
let pres = [
  makePre("exec-running", 500),
  makePre("exec-done", 320),
];
const execList = { scrollTop: 0, scrollHeight: 600, clientHeight: 400 };
const consoleEl = {
  attrs: new Map([
    ["data-terminal-agent", "helios"],
    ["data-terminal-active-tab", "main"],
  ]),
  getAttribute(k) { return this.attrs.get(k) || ""; },
  setAttribute(k, v) { this.attrs.set(k, String(v)); },
  removeAttribute(k) { this.attrs.delete(k); },
};

const sandbox = {
  console,
  Map,
  Set,
  WeakSet,
  Element: Object,
  CSS: { escape: (s) => s },
  TextDecoder,
  TextEncoder,
  Uint8Array,
  atob: (b64) => Buffer.from(b64, "base64").toString("binary"),
  btoa: (bin) => Buffer.from(bin, "binary").toString("base64"),
  requestAnimationFrame: (cb) => { cb(); return 1; },
  window: { addEventListener() {}, devicePixelRatio: 1 },
  document: { addEventListener() {}, activeElement: null },
  $: (sel, root) => {
    if (sel === "[data-terminal-console]") return consoleEl;
    if (sel === "[data-terminal-exec-list]") return execList;
    if (sel === "code" && root && root.codeNode) return root.codeNode;
    const mOut = sel.match(/\[data-terminal-exec-output="([^"]+)"\]/);
    if (mOut) return pres.find((p) => p.execId === mOut[1]) || null;
    const mCopy = sel.match(/\[data-terminal-exec-id="([^"]+)"\].*\[data-terminal-exec-copy\]/);
    if (mCopy) return copyButtons.get(mCopy[1]) || null;
    return null;
  },
  $$: (sel) => {
    if (sel.includes("[data-terminal-exec-output]")) return pres;
    return [];
  },
  onEvent() {},
};

vm.runInNewContext(
  src + "\n;globalThis.__test = { syncTerminalExecOutputs, appendExecOutputChunk, resetTerminalExecScrollState };",
  sandbox
);

const { syncTerminalExecOutputs, appendExecOutputChunk, resetTerminalExecScrollState } = sandbox.__test;

// 1. Initial sync scrolls all command outputs (both running and finished) to bottom
resetTerminalExecScrollState();
syncTerminalExecOutputs(consoleEl);
assert.equal(pres[0].scrollTop, 500, "running command output must start scrolled to bottom");
assert.equal(pres[1].scrollTop, 320, "completed command output must start scrolled to bottom");

// 2. Live exec_output chunk appends text and auto-scrolls while pinned
pres[0].scrollHeight = 640;
appendExecOutputChunk(
  consoleEl,
  "exec-running",
  Buffer.from("line 2\n", "utf8").toString("base64")
);
assert.equal(pres[0].codeNode.textContent, "line 1\nline 2\n");
assert.equal(pres[0].scrollTop, 640, "pinned output must follow new scrollHeight to bottom");

// 3. User scrolls up manually -> unpins; subsequent updates preserve user's scrollTop
pres[0].triggerScroll(120);
pres[0].scrollHeight = 800;
// Simulate DOM replacement during refreshTerminal creating new <pre> nodes for the same execIds
pres = [
  makePre("exec-running", 800),
  makePre("exec-done", 320),
];
syncTerminalExecOutputs(consoleEl);
assert.equal(pres[0].scrollTop, 120, "unpinned output must preserve manual scrollTop across refresh");
assert.equal(pres[1].scrollTop, 320, "pinned output stays at bottom across refresh");

// 4. User scrolls back to bottom -> re-pins; next update auto-scrolls to new bottom
pres[0].triggerScroll(800 - 160); // distance from bottom = 0 <= slack
pres[0].scrollHeight = 950;
syncTerminalExecOutputs(consoleEl);
assert.equal(pres[0].scrollTop, 950, "re-pinned output must auto-scroll to new bottom");
"#;

    let output = match Command::new("node")
        .arg("--input-type=module")
        .arg("-e")
        .arg(script)
        .current_dir(&manifest)
        .output()
    {
        Ok(out) => out,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
        Err(err) => panic!("failed to run node: {err}"),
    };
    assert!(
        output.status.success(),
        "node harness failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn terminal_xterm_ws_snapshot_replay_barrier_live_output_and_in_place_drawer_refresh() {
    use std::path::PathBuf;
    use std::process::Command;

    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let script = r##"
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";

const termSrc = fs.readFileSync(path.join(process.cwd(), "src/js/96_terminal.js"), "utf8");

class MockElement {
  constructor(tag, attrs = {}, children = []) {
    this.tagName = tag.toUpperCase();
    this.attrs = new Map(Object.entries(attrs));
    this.childNodes = [];
    this.scrollTop = 0;
    this.scrollHeight = 120;
    this.clientHeight = 120;
    for (const c of children) this.append(c);
  }
  append(...nodes) {
    for (const n of nodes) {
      if (n && typeof n === "object") n.parentNode = this;
      this.childNodes.push(n);
    }
  }
  replaceChildren(...nodes) {
    this.childNodes = [];
    this.append(...nodes);
  }
  contains(node) {
    let cur = node;
    while (cur) {
      if (cur === this) return true;
      cur = cur.parentNode || null;
    }
    return false;
  }
  matches(sel) {
    if (sel === "[data-terminal-dialog]") return this.attrs.has("data-terminal-dialog");
    if (sel === "[data-terminal-console]") return this.attrs.has("data-terminal-console");
    if (sel === "[data-terminal-chrome]") return this.attrs.has("data-terminal-chrome");
    if (sel === "[data-terminal-tabs-bar]") return this.attrs.has("data-terminal-tabs-bar");
    if (sel === "[data-terminal-drawer]") return this.attrs.has("data-terminal-drawer");
    if (sel === "[data-terminal-viewport]") return this.attrs.has("data-terminal-viewport");
    if (sel === "[data-terminal-xterm-host]") return this.attrs.has("data-terminal-xterm-host");
    if (sel === "[data-terminal-exec-list]") return this.attrs.has("data-terminal-exec-list");
    if (sel === "[data-terminal-exec-output]") return this.attrs.has("data-terminal-exec-output");
    const attrEq = sel.match(/^\[([a-z0-9_-]+)="([^"]*)"\]$/i);
    if (attrEq) return this.attrs.get(attrEq[1]) === attrEq[2];
    if (sel.toUpperCase() === this.tagName) return true;
    return false;
  }
  closest(sel) {
    let cur = this;
    while (cur) {
      if (cur.matches && cur.matches(sel)) return cur;
      cur = cur.parentNode || null;
    }
    return null;
  }
  query(sel) {
    const parts = sel.split(/\s+/).filter(Boolean);
    const matchesChain = (node) => {
      let cur = node;
      for (let i = parts.length - 1; i >= 0; i -= 1) {
        if (!cur || !cur.matches || !cur.matches(parts[i])) {
          if (i === parts.length - 1) return false;
          while (cur && (!cur.matches || !cur.matches(parts[i]))) {
            cur = cur.parentNode || null;
          }
          if (!cur) return false;
        }
        cur = cur.parentNode || null;
      }
      return true;
    };
    const visit = (node) => {
      for (const c of node.childNodes || []) {
        if (!c || typeof c !== "object") continue;
        if (matchesChain(c)) return c;
        const found = visit(c);
        if (found) return found;
      }
      return null;
    };
    return visit(this);
  }
  queryAll(sel) {
    const out = [];
    const visit = (node) => {
      for (const c of node.childNodes || []) {
        if (!c || typeof c !== "object") continue;
        if (c.matches && c.matches(sel)) out.push(c);
        visit(c);
      }
    };
    visit(this);
    return out;
  }
  getAttribute(k) { return this.attrs.has(k) ? this.attrs.get(k) : null; }
  setAttribute(k, v) { this.attrs.set(k, String(v)); }
  removeAttribute(k) { this.attrs.delete(k); }
  hasAttribute(k) { return this.attrs.has(k); }
  toggleAttribute(k, force) {
    if (force) this.setAttribute(k, "");
    else this.removeAttribute(k);
  }
  addEventListener() {}
  focus() {}
  getBoundingClientRect() { return { left: 0, top: 0, width: 900, height: 600 }; }
}

const sockets = [];
class MockWebSocket {
  constructor(url) {
    this.url = url;
    this.readyState = 0;
    this.binaryType = "arraybuffer";
    this.sent = [];
    this.closed = false;
    this.onopen = null;
    this.onmessage = null;
    this.onerror = null;
    this.onclose = null;
    sockets.push(this);
  }
  send(data) {
    this.sent.push(data);
  }
  close() {
    this.closed = true;
    this.readyState = 3;
  }
  triggerOpen() {
    this.readyState = 1;
    if (this.onopen) this.onopen({});
  }
  triggerServerBinary(tag, textOrBytes) {
    const payload =
      typeof textOrBytes === "string"
        ? new TextEncoder().encode(textOrBytes)
        : new Uint8Array(textOrBytes);
    const frame = new Uint8Array(1 + payload.length);
    frame[0] = tag;
    frame.set(payload, 1);
    if (this.onmessage) this.onmessage({ data: frame.buffer });
  }
}

const xtermInstances = [];
let pendingWriteCb = null;
class MockXterm {
  constructor(opts) {
    this.opts = opts;
    this.options = { ...opts };
    this.cols = 100;
    this.rows = 30;
    this.resetCalls = 0;
    this.writes = [];
    this.disposed = false;
    this.csiHandlers = [];
    this.unicode = { activeVersion: "6" };
    this.parser = {
      registerCsiHandler: (id, fn) => {
        this.csiHandlers.push({ id, fn });
        return { dispose() {} };
      },
    };
    xtermInstances.push(this);
  }
  loadAddon() {}
  attachCustomKeyEventHandler() {}
  onData() {}
  onResize() {}
  open(host) { this.host = host; }
  focus() {}
  reset() { this.resetCalls += 1; }
  write(data, cb) {
    const txt = typeof data === "string" ? data : Buffer.from(data).toString("utf8");
    this.writes.push(txt);
    // Simulate xterm CSI parser dispatching queries inside `.write()` before `cb` runs.
    if (txt.includes("\x1b[?u")) {
      const h = this.csiHandlers.find((x) => x.id.prefix === "?" && x.id.final === "u");
      if (h) h.fn([]);
    }
    if (txt.includes("\x1b[?4m")) {
      const h = this.csiHandlers.find((x) => x.id.prefix === "?" && x.id.final === "m");
      if (h) h.fn([4]);
    }
    if (typeof cb === "function") pendingWriteCb = cb;
  }
  dispose() { this.disposed = true; }
}
class MockFitAddon { fit() {} }
class MockUnicode11Addon {}

function makeConsole(tabId, execText = "old\n") {
  const host = new MockElement("div", { "data-terminal-xterm-host": "" });
  const viewport = new MockElement("div", { "data-terminal-viewport": "" }, [host]);
  const tabsBar = new MockElement("div", { "data-terminal-tabs-bar": "" }, [
    new MockElement("button", { "data-terminal-tab": tabId }),
  ]);
  const chrome = new MockElement("div", { "data-terminal-chrome": "" }, [tabsBar]);
  const execCode = new MockElement("code", {}, [execText]);
  const execPre = new MockElement("pre", { "data-terminal-exec-output": "exec-1" }, [execCode]);
  const copyBtn = new MockElement("button", { "data-terminal-exec-id": "exec-1", "data-terminal-exec-copy": "", "data-terminal-exec-raw": execText });
  const execList = new MockElement("div", { "data-terminal-exec-list": "" }, [copyBtn, execPre]);
  const drawer = new MockElement("aside", { "data-terminal-drawer": "" }, [execList]);
  return new MockElement(
    "div",
    {
      "data-terminal-console": "",
      "data-terminal-agent": "helios",
      "data-terminal-active-tab": tabId,
      "data-terminal-active-ws-path": `/api/agents/helios/terminal/tabs/${tabId}/ws`,
      "data-terminal-active-input-path": `/api/agents/helios/terminal/tabs/${tabId}/input`,
      "data-terminal-hue": "200",
      "data-xterm-module": "/vendor/xterm-6.0.0/xterm.mjs",
      "data-xterm-fit-module": "/vendor/xterm-6.0.0/addon-fit.mjs",
      "data-xterm-unicode-module": "/vendor/xterm-6.0.0/addon-unicode11.mjs",
    },
    [chrome, viewport, drawer],
  );
}

let currentConsole = makeConsole("main", "line-1\n");
const dialog = new MockElement("dialog", { "data-terminal-dialog": "", "data-terminal-ui-path": "/ui/terminal" }, [currentConsole]);
dialog.open = true;

let sseTerminalHandler = null;
const sandbox = {
  console,
  Map,
  Set,
  WeakSet,
  URL,
  URLSearchParams,
  Uint8Array,
  ArrayBuffer,
  TextEncoder,
  TextDecoder,
  CSS: { escape: (s) => s },
  Element: MockElement,
  WebSocket: MockWebSocket,
  document: { activeElement: null, addEventListener() {} },
  window: { location: { origin: "https://krewos.localhost" }, addEventListener() {} },
  navigator: {},
  requestAnimationFrame: (fn) => { fn(); return 1; },
  setTimeout: () => 1,
  clearTimeout() {},
  $: (sel, root) => (root || dialog).query(sel) || (dialog.matches(sel) ? dialog : null),
  $$: (sel, root) => (root || dialog).queryAll(sel),
  copyAttributes(src, dst) {
    for (const [k, v] of src.attrs.entries()) dst.setAttribute(k, v);
  },
  ensureEventsConnected() {},
  onEventsReconnected() {},
  syncOrbitPause() {},
  syncMeridianToolStations() {},
  switchCosmosToAgent: async () => true,
  focusComposerMessage() {},
  postJson: async () => ({ ok: true, json: {} }),
  getHtml: async () => {
    const refreshed = makeConsole("main", "line-1\nline-2\n");
    return new MockElement("div", {}, [refreshed]);
  },
  onEvent(name, fn) {
    if (name === "terminal.updated") sseTerminalHandler = fn;
  },
  __krewosXtermLoader: async () => ({
    Terminal: MockXterm,
    FitAddon: MockFitAddon,
    Unicode11Addon: MockUnicode11Addon,
  }),
};

vm.createContext(sandbox);
vm.runInContext(
  `(() => {\n${termSrc}\nwireTerminal();\nglobalThis.__test = { mountActiveTerminalSession, refreshTerminal, getSession: () => activeTerminalSession };\n})();`,
  sandbox,
);

await sandbox.__test.mountActiveTerminalSession();
assert.equal(xtermInstances.length, 1);
assert.equal(sockets.length, 1);
const term = xtermInstances[0];
const ws = sockets[0];
const session = sandbox.__test.getSession();
ws.triggerOpen();
ws.sent.length = 0;

// 1. `[0x01]` snapshot resets xterm and suppresses CSI query replies until `.write` callback fires.
ws.triggerServerBinary(0x01, "\x1b[?u\x1b[?4m\x1b[?2004h~ $ ");
assert.equal(term.resetCalls, 1);
assert.equal(session.keyProto.replayingSnapshot, true, "replayingSnapshot stays true until xterm write callback completes");
assert.equal(ws.sent.length, 0, "snapshot replay must suppress terminal query replies");
assert.ok(pendingWriteCb);
pendingWriteCb();
pendingWriteCb = null;
assert.equal(session.keyProto.replayingSnapshot, false);

// 2. `[0x00]` live output appends without reset and allows CSI query replies.
ws.triggerServerBinary(0x00, "\x1b[?u\x1b[?4m");
assert.equal(term.resetCalls, 1, "live output must never call term.reset()");
assert.equal(ws.sent.length, 2, "live CSI keyboard queries must reply once snapshot barrier clears");
assert.equal(Buffer.from(ws.sent[0].subarray(1)).toString("utf8"), "\x1b[?0u");
assert.equal(Buffer.from(ws.sent[1].subarray(1)).toString("utf8"), "\x1b[>4;0m");

// 3. SSE exec_output updates drawer in-place without tearing down WS or xterm.
assert.ok(sseTerminalHandler);
sseTerminalHandler({
  agent_id: "helios",
  status: "exec_output",
  exec_id: "exec-1",
  chunk_b64: Buffer.from("stream-line\n", "utf8").toString("base64"),
});
assert.equal(term.disposed, false);
assert.equal(ws.closed, false);

// 4. refreshTerminal on the same agent + tab preserves [data-terminal-xterm-host], xterm, and WS.
const hostBefore = dialog.query("[data-terminal-xterm-host]");
await sandbox.__test.refreshTerminal({});
assert.equal(dialog.query("[data-terminal-xterm-host]"), hostBefore, "refreshTerminal must keep xterm host intact");
assert.equal(xtermInstances.length, 1, "xterm instance must be reused across metadata refreshes");
assert.equal(sockets.length, 1, "WebSocket must stay connected across same-tab refreshes");
assert.equal(term.resetCalls, 1);
"##;

    let output = match Command::new("node")
        .arg("--input-type=module")
        .arg("-e")
        .arg(script)
        .current_dir(&manifest)
        .output()
    {
        Ok(out) => out,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
        Err(err) => panic!("failed to run node: {err}"),
    };
    assert!(
        output.status.success(),
        "xterm snapshot barrier / live stream harness failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn terminal_xterm_input_crlf_normalization_32kib_ws_chunking_and_resize() {
    use std::path::PathBuf;
    use std::process::Command;

    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let script = r##"
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";

const termSrc = fs.readFileSync(path.join(process.cwd(), "src/js/96_terminal.js"), "utf8");

let createdTerm = null;
let createdFit = null;
class MockXterm {
  constructor() {
    this.cols = 80;
    this.rows = 24;
    this.unicode = { activeVersion: "6" };
    this.parser = { registerCsiHandler: () => ({ dispose() {} }) };
    this._onResize = null;
    createdTerm = this;
  }
  loadAddon(addon) { if (addon instanceof MockFitAddon) createdFit = addon; }
  attachCustomKeyEventHandler() {}
  onData() {}
  onResize(fn) { this._onResize = fn; }
  open() {}
  focus() {}
  dispose() {}
}
class MockFitAddon {
  fit() {
    if (createdTerm) {
      createdTerm.cols = 132;
      createdTerm.rows = 42;
      if (createdTerm._onResize) createdTerm._onResize({ cols: 132, rows: 42 });
    }
  }
}

const wsSent = [];
class MockWebSocket {
  constructor(url) {
    this.url = url;
    this.readyState = 0;
    this.onopen = null;
    this.onmessage = null;
    this.onerror = null;
    this.onclose = null;
    MockWebSocket.last = this;
  }
  send(d) { wsSent.push(d); }
  close() { this.readyState = 3; }
}

const httpPosts = [];
const host = { replaceChildren() {}, contains: () => false, getBoundingClientRect: () => ({ width: 900, height: 600 }) };
const consoleEl = {
  getAttribute(k) {
    return {
      "data-terminal-agent": "helios",
      "data-terminal-active-tab": "main",
      "data-terminal-active-ws-path": "/api/agents/helios/terminal/tabs/main/ws",
      "data-terminal-active-input-path": "/api/agents/helios/terminal/tabs/main/input",
    }[k] || null;
  },
};
const dialog = { open: true };

const sandbox = {
  console,
  Map,
  Set,
  WeakSet,
  URL,
  Uint8Array,
  TextEncoder,
  TextDecoder,
  atob: (s) => Buffer.from(s, "base64").toString("binary"),
  btoa: (s) => Buffer.from(s, "binary").toString("base64"),
  WebSocket: MockWebSocket,
  Element: Object,
  CSS: { escape: (s) => s },
  document: { activeElement: null, addEventListener() {} },
  window: { location: { origin: "https://krewos.localhost" }, addEventListener() {} },
  navigator: {},
  $: (sel) => {
    if (sel === "[data-terminal-dialog]") return dialog;
    if (sel === "[data-terminal-console]") return consoleEl;
    if (sel === "[data-terminal-xterm-host]") return host;
    return null;
  },
  $$: () => [],
  postJson: async (url, body) => {
    httpPosts.push({ url, data: Buffer.from(body.data_b64, "base64").toString("utf8") });
    return { ok: true, json: {} };
  },
  __krewosXtermLoader: async () => ({ Terminal: MockXterm, FitAddon: MockFitAddon, Unicode11Addon: null }),
};

vm.createContext(sandbox);
vm.runInContext(
  `(() => {\n${termSrc}\nglobalThis.__test = { mountActiveTerminalSession, sendPtyInput, disposeTerminalSession, getSession: () => activeTerminalSession };\n})();`,
  sandbox,
);

await sandbox.__test.mountActiveTerminalSession();
const ws = MockWebSocket.last;
ws.readyState = 1;
ws.onopen();

// 1. Exactly one deduplicated resize JSON message sent on fit/open.
const resizeMsgs = wsSent.filter((x) => typeof x === "string").map((s) => JSON.parse(s));
assert.deepEqual(resizeMsgs, [{ type: "resize", cols: 132, rows: 42 }]);

// 2. CRLF normalization over WS binary [0x00, ...] frame.
await sandbox.__test.sendPtyInput("echo 1\r\necho 2\r\n");
const bin1 = wsSent.filter((x) => x instanceof Uint8Array);
assert.equal(bin1.length, 1);
assert.equal(bin1[0][0], 0x00);
assert.equal(Buffer.from(bin1[0].subarray(1)).toString("utf8"), "echo 1\necho 2\n");

// 3. Large 80 KiB paste splits into <= 32 KiB [0x00, ...] binary WS frames without truncation.
wsSent.length = 0;
const large = ("line-0123456789abcdef\r\n").repeat(3600);
await sandbox.__test.sendPtyInput(large);
const chunks = wsSent.filter((x) => x instanceof Uint8Array);
assert.ok(chunks.length >= 2, `expected multi-chunk WS send, got ${chunks.length}`);
for (const frame of chunks) {
  assert.equal(frame[0], 0x00);
  assert.ok(frame.length - 1 <= 32 * 1024, `payload ${frame.length - 1} exceeds 32 KiB cap`);
}
const reassembled = Buffer.concat(chunks.map((f) => Buffer.from(f.subarray(1)))).toString("utf8");
assert.equal(reassembled, large.replace(/\r\n/g, "\n"));

// 4. Disconnected fallback over HTTP /input also chunks <= 32 KiB.
sandbox.__test.disposeTerminalSession(sandbox.__test.getSession());
await sandbox.__test.sendPtyInput(large);
assert.ok(httpPosts.length >= 2);
for (const req of httpPosts) {
  assert.ok(Buffer.byteLength(req.data, "utf8") <= 32 * 1024);
}
assert.equal(httpPosts.map((r) => r.data).join(""), large.replace(/\r\n/g, "\n"));
"##;

    let output = match Command::new("node")
        .arg("--input-type=module")
        .arg("-e")
        .arg(script)
        .current_dir(&manifest)
        .output()
    {
        Ok(out) => out,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
        Err(err) => panic!("failed to run node: {err}"),
    };
    assert!(
        output.status.success(),
        "xterm input CRLF / WS 32KiB chunking / resize harness failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn ctrl_j_toggles_current_or_last_meridian_panel_and_chat_while_ctrl_backtick_toggles_terminal() {
    use std::path::PathBuf;
    use std::process::Command;

    let circles_js = SHELL_JS_MODULES
        .iter()
        .find(|(name, _)| *name == "90_circles.js")
        .map(|(_, src)| *src)
        .expect("90_circles.js");
    let term_js = SHELL_JS_MODULES
        .iter()
        .find(|(name, _)| *name == "96_terminal.js")
        .map(|(_, src)| *src)
        .expect("96_terminal.js");
    assert!(
        circles_js.contains("rememberMeridianToolPanel")
            && circles_js.contains("toggleMeridianToolPanel")
            && !term_js.contains("toggleMeridianToolPanel"),
        "90_circles.js must own global Ctrl+J panel<->chat toggling while 96_terminal.js only lets Ctrl+J bubble out of xterm"
    );

    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let script = r##"
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";

const circlesSrc = fs.readFileSync(path.join(process.cwd(), "src/js/90_circles.js"), "utf8");
const browserSrc = fs.readFileSync(path.join(process.cwd(), "src/js/93_browser.js"), "utf8");

function makeDialog(selector, initialOpen = false) {
  return {
    selector,
    open: initialOpen,
    modal: false,
    showModal() { this.open = true; this.modal = true; },
    close() { this.open = false; this.modal = false; },
    setAttribute(k) { if (k === "open") this.open = true; },
    removeAttribute(k) { if (k === "open") { this.open = false; this.modal = false; } },
    matches(sel) { return sel === ":modal" && this.open && this.modal; },
  };
}

const dialogs = {
  "[data-workspace-dialog]": makeDialog("[data-workspace-dialog]"),
  "[data-browser-dialog]": makeDialog("[data-browser-dialog]"),
  "[data-routines-dialog]": makeDialog("[data-routines-dialog]"),
  "[data-vault-dialog]": makeDialog("[data-vault-dialog]"),
  "[data-terminal-dialog]": makeDialog("[data-terminal-dialog]"),
  "[data-permissions-dialog]": makeDialog("[data-permissions-dialog]"),
  "[data-diff-dialog]": makeDialog("[data-diff-dialog]"),
  // Matches SSR (`<dialog data-genesis-dialog open>` inside folded `<details data-genesis>`):
  // `open` is true inline, while `:modal` is only true when opened via `showModal()`.
  "[data-genesis-dialog]": makeDialog("[data-genesis-dialog]", true),
  "[data-agent-edit-dialog]": makeDialog("[data-agent-edit-dialog]"),
};

const docListeners = [];
const winListeners = [];
const log = [];

const sandbox = {
  console,
  Map,
  Set,
  WeakSet,
  Element: Object,
  URLSearchParams,
  $: (sel) => dialogs[sel] || null,
  $$: () => [],
  onEvent: () => {},
  cosmosData: (attr) => (attr === "data-crew-empty" ? "false" : ""),
  focusComposerMessage: () => log.push("focus-composer"),
  syncOrbitPause: () => {},
  syncMeridianToolStations: () => {},
  switchCosmosToAgent: async () => {},
  copyAttributes: () => {},
  getHtml: async () => ({}),
  postJson: async () => ({ ok: true, json: {} }),
  openWorkspaceModal: async () => {
    sandbox.__test.rememberMeridianToolPanel("workspace");
    dialogs["[data-workspace-dialog]"].open = true;
    log.push("open:workspace");
  },
  closeWorkspaceModal: (moveFocus = true) => {
    dialogs["[data-workspace-dialog]"].open = false;
    log.push(`close:workspace:${moveFocus}`);
    if (moveFocus) log.push("focus-composer");
  },
  openRoutinesModal: async () => {
    sandbox.__test.rememberMeridianToolPanel("routines");
    dialogs["[data-routines-dialog]"].open = true;
    log.push("open:routines");
  },
  closeRoutinesModal: (moveFocus = true) => {
    dialogs["[data-routines-dialog]"].open = false;
    log.push(`close:routines:${moveFocus}`);
  },
  openVaultModal: async () => {
    sandbox.__test.rememberMeridianToolPanel("vault");
    dialogs["[data-vault-dialog]"].open = true;
    log.push("open:vault");
  },
  closeVaultModal: (moveFocus = true) => {
    dialogs["[data-vault-dialog]"].open = false;
    log.push(`close:vault:${moveFocus}`);
  },
  openTerminalModal: async () => {
    sandbox.__test.rememberMeridianToolPanel("terminal");
    dialogs["[data-terminal-dialog]"].open = true;
    log.push("open:terminal");
  },
  closeTerminalModal: (moveFocus = true) => {
    dialogs["[data-terminal-dialog]"].open = false;
    log.push(`close:terminal:${moveFocus}`);
  },
  openPermissionsModal: async () => {
    sandbox.__test.rememberMeridianToolPanel("permissions");
    dialogs["[data-permissions-dialog]"].open = true;
    log.push("open:permissions");
  },
  closePermissionsModal: (moveFocus = true) => {
    dialogs["[data-permissions-dialog]"].open = false;
    log.push(`close:permissions:${moveFocus}`);
  },
  requestClosePermissionsModal: (moveFocus = true) => {
    log.push(`guarded-close:permissions:${moveFocus}`);
    dialogs["[data-permissions-dialog]"].open = false;
  },
  closeDiffModal: (moveFocus = true) => {
    dialogs["[data-diff-dialog]"].open = false;
    log.push(`close:diff:${moveFocus}`);
  },
  document: {
    addEventListener(type, fn) { docListeners.push({ type, fn }); },
    getElementById() { return null; },
  },
  window: {
    location: { origin: "https://krewos.localhost" },
    addEventListener(type, fn) { winListeners.push({ type, fn }); },
  },
  navigator: {},
};

vm.createContext(sandbox);
vm.runInContext(
  `(() => {\n${circlesSrc}\n${browserSrc}\nglobalThis.__test = { wireCircles, wireBrowser, rememberMeridianToolPanel, toggleMeridianToolPanel, openBrowserModal, closeBrowserModal };\n})();`,
  sandbox,
);

sandbox.__test.wireCircles();
sandbox.__test.wireBrowser();

async function pressKey(opts) {
  let prevented = false;
  const ev = Object.assign(
    {
      key: "",
      ctrlKey: false,
      metaKey: false,
      altKey: false,
      shiftKey: false,
      isComposing: false,
      defaultPrevented: false,
      preventDefault() {
        prevented = true;
        this.defaultPrevented = true;
      },
      getModifierState() { return false; },
    },
    opts,
  );
  for (const l of docListeners) {
    if (l.type === "keydown") await l.fn(ev);
  }
  return prevented;
}

// 1. Fresh state with no prior panel: Ctrl+J defaults to opening Terminal.
assert.equal(await pressKey({ key: "j", ctrlKey: true }), true);
assert.equal(dialogs["[data-terminal-dialog]"].open, true);

// 2. Pressing Ctrl+J again closes Terminal and returns focus to chat.
assert.equal(await pressKey({ key: "j", ctrlKey: true }), true);
assert.equal(dialogs["[data-terminal-dialog]"].open, false);

// 3. Ctrl+Shift+J must NOT be hijacked (preserves browser DevTools shortcut).
assert.equal(await pressKey({ key: "J", ctrlKey: true, shiftKey: true }), false);
assert.equal(dialogs["[data-terminal-dialog]"].open, false);

// 4. Open Explorer -> Ctrl+J closes Explorer -> Ctrl+J reopens Explorer (remembers last Meridian panel).
await sandbox.openWorkspaceModal();
assert.equal(dialogs["[data-workspace-dialog]"].open, true);
assert.equal(await pressKey({ key: "j", ctrlKey: true }), true);
assert.equal(dialogs["[data-workspace-dialog]"].open, false);
assert.equal(await pressKey({ key: "j", ctrlKey: true }), true);
assert.equal(dialogs["[data-workspace-dialog]"].open, true);
dialogs["[data-workspace-dialog]"].open = false;

// 5. Permissions open -> Ctrl+J goes through requestClosePermissionsModal so dirty Text edits are guarded.
await sandbox.openPermissionsModal();
log.length = 0;
assert.equal(await pressKey({ key: "j", ctrlKey: true }), true);
assert.ok(log.includes("guarded-close:permissions:true"), `expected guarded close, got ${JSON.stringify(log)}`);

// 6. Browser iframe forwarding krewos:toggle-panel closes Browser and Ctrl+J reopens Browser.
dialogs["[data-browser-dialog]"].open = true;
sandbox.__test.rememberMeridianToolPanel("browser");
for (const l of winListeners) {
  if (l.type === "message") {
    await l.fn({
      origin: "https://krewos.localhost",
      data: { type: "krewos:toggle-panel", shortcut: "j" },
    });
  }
}
assert.equal(dialogs["[data-browser-dialog]"].open, false);

// 7. Browser iframe forwarding Ctrl+` opens Terminal directly even though last panel was Browser.
for (const l of winListeners) {
  if (l.type === "message") {
    await l.fn({
      origin: "https://krewos.localhost",
      data: { type: "krewos:toggle-panel", shortcut: "`" },
    });
  }
}
assert.equal(dialogs["[data-terminal-dialog]"].open, true);

// 8. When Genesis dialog is actually open as a modal (`:modal`), Ctrl+J stays suppressed.
dialogs["[data-terminal-dialog]"].open = false;
dialogs["[data-genesis-dialog]"].showModal();
assert.equal(await pressKey({ key: "j", ctrlKey: true }), true);
assert.equal(dialogs["[data-terminal-dialog]"].open, false);
dialogs["[data-genesis-dialog]"].close();
dialogs["[data-genesis-dialog]"].open = true; // folded back inline via `dialog.show()`
assert.equal(await pressKey({ key: "j", ctrlKey: true }), true);
assert.equal(dialogs["[data-terminal-dialog]"].open, true);
"##;

    let output = match Command::new("node")
        .arg("--input-type=module")
        .arg("-e")
        .arg(script)
        .current_dir(&manifest)
        .output()
    {
        Ok(out) => out,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
        Err(err) => panic!("failed to run node: {err}"),
    };
    assert!(
        output.status.success(),
        "Ctrl+J panel toggle harness failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn meridian_renders_dynamic_ctrl_j_obsidian_keycap_and_persists_last_panel_across_reloads() {
    use std::path::PathBuf;
    use std::process::Command;

    let bootstrap = sample_bootstrap(CosmosView::Intimate("helios".into()));
    let html = cosmos_html(&bootstrap);

    for tool in [
        "browser",
        "workspace",
        "permissions",
        "routines",
        "terminal",
        "vault",
    ] {
        assert!(
            html.contains(&format!("data-meridian-tool=\"{tool}\"")),
            "Meridian must tag the {tool} station with data-meridian-tool=\"{tool}\""
        );
    }
    assert_eq!(
        html.matches("class=\"meridian__shortcut\"").count(),
        6,
        "all 6 Meridian tool stations must render the obsidian <kbd class=\"meridian__shortcut\"> slot"
    );
    assert!(
        html.contains("data-meridian-shortcut-os=\"default\"")
            && html.contains("<span class=\"meridian__shortcut-default\">Ctrl+J</span>")
            && html.contains("<span class=\"meridian__shortcut-mac\">⌘J</span>")
            && html.contains("data-tool-shortcut-target")
            && html.contains("aria-keyshortcuts=\"Control+J Meta+J\""),
        "SSR Meridian must render server-owned Ctrl+J and ⌘J keycap variants and mark the default target (Terminal) with data-tool-shortcut-target"
    );

    let circles_css = APP_CSS_PARTS
        .iter()
        .find(|(name, _)| *name == "70_circles.css")
        .map(|(_, src)| *src)
        .expect("70_circles.css");
    let keycap_rule = circles_css
        .split(".meridian__shortcut {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect(".meridian__shortcut rule");
    assert!(
        keycap_rule.contains("display: none;")
            && keycap_rule.contains("margin-left: auto;")
            && keycap_rule.contains("background: var(--bg-recessed);")
            && keycap_rule.contains("font-family: var(--font-mono);")
            && keycap_rule.contains("opacity: 0.42;")
            && !circles_css.contains("width: fit-content;")
            && circles_css.contains(":root[data-scripted]")
            && circles_css.contains("[data-tool-shortcut-target]")
            && circles_css.contains(".meridian__station[data-tool-open] .meridian__shortcut")
            && circles_css.contains("opacity: 0.78;")
            && circles_css.contains("@media (hover: none), (max-width: 720px)"),
        "70_circles.css must standardize all Meridian station widths to 100% (no fit-content) and right-align .meridian__shortcut via margin-left: auto as a recessed obsidian micro-keycap: {keycap_rule}"
    );

    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let script = r##"
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";

const circlesSrc = fs.readFileSync(path.join(process.cwd(), "src/js/90_circles.js"), "utf8");

function makeStation(tool) {
  const attrs = new Map([["data-meridian-tool", tool]]);
  if (tool === "terminal") attrs.set("data-tool-shortcut-target", "");
  return {
    tool,
    attrs,
    getAttribute(k) { return attrs.has(k) ? attrs.get(k) : null; },
    setAttribute(k, v) { attrs.set(k, String(v)); },
    removeAttribute(k) { attrs.delete(k); },
    hasAttribute(k) { return attrs.has(k); },
  };
}

function runSession(platform, storageBacking) {
  const stations = ["browser", "workspace", "permissions", "routines", "terminal", "vault"].map(makeStation);
  const toolsAttrs = new Map([["data-meridian-shortcut-os", "default"]]);
  const toolsGroup = {
    getAttribute(k) { return toolsAttrs.has(k) ? toolsAttrs.get(k) : null; },
    setAttribute(k, v) { toolsAttrs.set(k, String(v)); },
  };
  const storage = {
    getItem(k) { return storageBacking.has(k) ? storageBacking.get(k) : null; },
    setItem(k, v) { storageBacking.set(k, String(v)); },
  };
  const sandbox = {
    console,
    Map,
    Set,
    WeakSet,
    Element: Object,
    sessionStorage: storage,
    navigator: { platform },
    onEvent: () => {},
    cosmosData: () => "false",
    $: (sel) => (sel === "[data-circles-tools]" ? toolsGroup : null),
    $$: (sel) => (sel === "[data-meridian-tool]" ? stations : []),
    document: {
      addEventListener() {},
      getElementById() { return null; },
    },
    window: {
      location: { origin: "https://krewos.localhost" },
      addEventListener() {},
    },
  };
  vm.createContext(sandbox);
  vm.runInContext(
    `(() => {\n${circlesSrc}\nglobalThis.__test = { wireCircles, rememberMeridianToolPanel, syncMeridianShortcutCue };\n})();`,
    sandbox,
  );
  sandbox.__test.wireCircles();
  return { stations, toolsGroup, test: sandbox.__test };
}

const backing = new Map();

// 1. Fresh Win32 session defaults to Terminal with "default" OS (Ctrl+J).
const win = runSession("Win32", backing);
const winTerm = win.stations.find((s) => s.tool === "terminal");
const winWs = win.stations.find((s) => s.tool === "workspace");
assert.equal(win.toolsGroup.getAttribute("data-meridian-shortcut-os"), "default");
assert.equal(winTerm.hasAttribute("data-tool-shortcut-target"), true);
assert.equal(winTerm.getAttribute("title"), "Toggle Terminal / Chat (Ctrl+J)");
assert.equal(winTerm.getAttribute("aria-keyshortcuts"), "Control+J Meta+J");
assert.equal(winWs.hasAttribute("data-tool-shortcut-target"), false);

// 2. Switching to Explorer moves the cue and persists "workspace" in sessionStorage.
win.test.rememberMeridianToolPanel("workspace");
assert.equal(winTerm.hasAttribute("data-tool-shortcut-target"), false);
assert.equal(winTerm.hasAttribute("aria-keyshortcuts"), false);
assert.equal(winWs.hasAttribute("data-tool-shortcut-target"), true);
assert.equal(winWs.getAttribute("title"), "Toggle Explorer / Chat (Ctrl+J)");
assert.equal(backing.get("krewos.lastToolPanel"), "workspace");

// 3. Reload on macOS restores "workspace" from sessionStorage and switches keycap OS to "mac" (⌘J).
const mac = runSession("MacIntel", backing);
const macWs = mac.stations.find((s) => s.tool === "workspace");
const macTerm = mac.stations.find((s) => s.tool === "terminal");
assert.equal(mac.toolsGroup.getAttribute("data-meridian-shortcut-os"), "mac");
assert.equal(macWs.hasAttribute("data-tool-shortcut-target"), true);
assert.equal(macWs.getAttribute("title"), "Toggle Explorer / Chat (⌘J)");
assert.equal(macTerm.hasAttribute("data-tool-shortcut-target"), false);
"##;

    let output = match Command::new("node")
        .arg("--input-type=module")
        .arg("-e")
        .arg(script)
        .current_dir(&manifest)
        .output()
    {
        Ok(out) => out,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
        Err(err) => panic!("failed to run node: {err}"),
    };
    assert!(
        output.status.success(),
        "Meridian Ctrl+J shortcut cue harness failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn terminal_xterm_keyboard_protocol_modified_enter_ctrl_c_v_altgr_and_shortcuts() {
    use std::path::PathBuf;
    use std::process::Command;

    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let script = r##"
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";

const termSrc = fs.readFileSync(path.join(process.cwd(), "src/js/96_terminal.js"), "utf8");

const docListeners = [];
const copied = [];
const wsInputs = [];
let dialogOpenCount = 0;

class MockXterm {
  constructor() {
    this.cols = 100;
    this.rows = 30;
    this.csiHandlers = [];
    this.customKeyHandler = null;
    this.onDataFn = null;
    this.selected = "";
    this.unicode = { activeVersion: "6" };
    this.parser = {
      registerCsiHandler: (id, fn) => {
        this.csiHandlers.push({ id, fn });
        return { dispose() {} };
      },
      registerEscHandler: () => ({ dispose() {} }),
    };
  }
  loadAddon() {}
  attachCustomKeyEventHandler(fn) { this.customKeyHandler = fn; }
  onData(fn) { this.onDataFn = fn; }
  onResize() {}
  open() {}
  focus() {}
  hasSelection() { return this.selected.length > 0; }
  getSelection() { return this.selected; }
  clearSelection() { this.selected = ""; }
  dispose() {}
  fireCsi(prefix, finalChar, params) {
    for (const h of this.csiHandlers) {
      if (h.id.prefix === prefix && h.id.final === finalChar) {
        h.fn(params);
      }
    }
  }
}

class MockWebSocket {
  constructor() {
    this.readyState = 1;
    MockWebSocket.last = this;
  }
  send(d) {
    if (d instanceof Uint8Array && d[0] === 0x00) {
      wsInputs.push(Buffer.from(d.subarray(1)).toString("utf8"));
    }
  }
  close() {}
}

const dialog = {
  open: false,
  showModal() { this.open = true; dialogOpenCount += 1; },
  close() { this.open = false; },
  matches: (sel) => sel === "[data-terminal-dialog]",
};
const consoleEl = {
  getAttribute(k) {
    return {
      "data-terminal-agent": "helios",
      "data-terminal-active-tab": "main",
      "data-terminal-active-ws-path": "/api/agents/helios/terminal/tabs/main/ws",
      "data-terminal-active-input-path": "/api/agents/helios/terminal/tabs/main/input",
    }[k] || null;
  },
  setAttribute() {},
  removeAttribute() {},
  hasAttribute: () => false,
};
const host = { replaceChildren() {}, contains: () => false, getBoundingClientRect: () => ({ width: 800, height: 500 }) };

const sandbox = {
  console,
  Map,
  Set,
  WeakSet,
  URL,
  URLSearchParams,
  Uint8Array,
  TextEncoder,
  TextDecoder,
  WebSocket: MockWebSocket,
  Element: Object,
  CSS: { escape: (s) => s },
  document: {
    activeElement: null,
    addEventListener(type, fn) { docListeners.push({ type, fn }); },
  },
  window: {
    location: { origin: "https://krewos.localhost" },
    getSelection: () => ({ isCollapsed: true, toString: () => "" }),
    addEventListener() {},
  },
  navigator: { clipboard: { writeText: async (t) => { copied.push(t); } } },
  requestAnimationFrame: (fn) => { fn(); return 1; },
  setTimeout: () => 1,
  clearTimeout() {},
  $: (sel) => {
    if (sel === "[data-terminal-dialog]") return dialog;
    if (sel === "[data-terminal-console]") return consoleEl;
    if (sel === "[data-terminal-xterm-host]") return host;
    return null;
  },
  $$: () => [],
  getHtml: async () => ({}),
  postJson: async () => ({ ok: true, json: {} }),
  onEvent() {},
  onEventsReconnected() {},
  ensureEventsConnected() {},
  syncOrbitPause() {},
  focusComposerMessage() {},
  __krewosXtermLoader: async () => ({
    Terminal: MockXterm,
    FitAddon: class { fit() {} },
    Unicode11Addon: null,
  }),
};

vm.createContext(sandbox);
vm.runInContext(
  `(() => {\n${termSrc}\nwireTerminal();\nglobalThis.__test = { mountActiveTerminalSession, translateModifiedEnterToAnsi, getSession: () => activeTerminalSession };\n})();`,
  sandbox,
);

dialog.showModal();
await sandbox.__test.mountActiveTerminalSession();
const session = sandbox.__test.getSession();
const term = session.term;
const kp = session.keyProto;
MockWebSocket.last.onopen();
wsInputs.length = 0;

// 1. Legacy modified Enter sequences
const ev = (extra) => ({ type: "keydown", key: "Enter", shiftKey: false, ctrlKey: false, altKey: false, metaKey: false, defaultPrevented: false, preventDefault() { this.defaultPrevented = true; }, getModifierState: () => false, ...extra });
assert.equal(sandbox.__test.translateModifiedEnterToAnsi(ev({}), kp), null);
assert.equal(sandbox.__test.translateModifiedEnterToAnsi(ev({ shiftKey: true }), kp), "\n");
assert.equal(sandbox.__test.translateModifiedEnterToAnsi(ev({ ctrlKey: true }), kp), "\n");
assert.equal(sandbox.__test.translateModifiedEnterToAnsi(ev({ altKey: true }), kp), "\x1b\r");

// 2. Kitty push >1u, query ?u, alt-screen isolation, pop <u
term.fireCsi(">", "u", [1]);
term.fireCsi("?", "u", []);
assert.equal(wsInputs.pop(), "\x1b[?1u");
assert.equal(sandbox.__test.translateModifiedEnterToAnsi(ev({ shiftKey: true }), kp), "\x1b[13;2u");
assert.equal(sandbox.__test.translateModifiedEnterToAnsi(ev({ altKey: true }), kp), "\x1b[13;3u");
assert.equal(sandbox.__test.translateModifiedEnterToAnsi(ev({ ctrlKey: true }), kp), "\x1b[13;5u");

term.fireCsi("?", "h", [1049]);
term.fireCsi("?", "u", []);
assert.equal(wsInputs.pop(), "\x1b[?0u", "alt-screen must start with isolated empty Kitty stack");
term.fireCsi("=", "u", [8, 1]);
assert.equal(sandbox.__test.translateModifiedEnterToAnsi(ev({}), kp), "\x1b[13u");
term.fireCsi("?", "l", [1049]);
term.fireCsi("?", "u", []);
assert.equal(wsInputs.pop(), "\x1b[?1u", "leaving alt-screen must restore main Kitty stack");
term.fireCsi("<", "u", [1]);
assert.equal(kp.kittyKeyFlags(), 0);

// 3. modifyOtherKeys >4;2m and query ?4m
term.fireCsi(">", "m", [4, 2]);
term.fireCsi("?", "m", [4]);
assert.equal(wsInputs.pop(), "\x1b[>4;2m");
assert.equal(sandbox.__test.translateModifiedEnterToAnsi(ev({ shiftKey: true }), kp), "\x1b[27;2;13~");
term.fireCsi(">", "m", [4, 0]);

// 4. Ctrl+C selection copy vs SIGINT, Ctrl+V passthrough, AltGr passthrough, Ctrl+`/Ctrl+J bubbling
wsInputs.length = 0;
term.selected = "copy-me";
const copyEv = ev({ key: "c", ctrlKey: true });
assert.equal(term.customKeyHandler(copyEv), false, "Ctrl+C with xterm selection must copy and suppress xterm SIGINT");
assert.equal(copyEv.defaultPrevented, true);
assert.deepEqual(copied, ["copy-me"]);
assert.equal(term.hasSelection(), false);

assert.equal(term.customKeyHandler(ev({ key: "c", ctrlKey: true })), true, "Ctrl+C without selection passes to xterm for SIGINT");
assert.equal(term.customKeyHandler(ev({ key: "v", ctrlKey: true })), false, "Ctrl+V passes through to browser native paste");
assert.equal(term.customKeyHandler(ev({ key: "]", ctrlKey: true, altKey: true })), true, "Windows Ctrl+Alt AltGr passes cleanly to xterm");
assert.equal(term.customKeyHandler(ev({ key: "`", ctrlKey: true })), false, "Ctrl+` bubbles to global toggle listener");
assert.equal(term.customKeyHandler(ev({ key: "j", ctrlKey: true })), false, "Ctrl+J bubbles to 90_circles.js toggle listener");

// Document Ctrl+` listener closes open Terminal dialog
const keydownListeners = docListeners.filter((l) => l.type === "keydown");
const backtickEv = ev({ key: "`", ctrlKey: true });
for (const l of keydownListeners) await l.fn(backtickEv);
assert.equal(backtickEv.defaultPrevented, true);
assert.equal(dialog.open, false);
assert.ok(dialogOpenCount >= 1);
"##;

    let output = match Command::new("node")
        .arg("--input-type=module")
        .arg("-e")
        .arg(script)
        .current_dir(&manifest)
        .output()
    {
        Ok(out) => out,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
        Err(err) => panic!("failed to run node: {err}"),
    };
    assert!(
        output.status.success(),
        "xterm keyboard protocol & shortcut harness failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn terminal_xterm_session_lifecycle_tab_switch_exit_ws_backoff_and_palette_contrast() {
    use std::path::PathBuf;
    use std::process::Command;

    let term_js = SHELL_JS_MODULES
        .iter()
        .find(|(name, _)| *name == "96_terminal.js")
        .map(|(_, src)| *src)
        .expect("96_terminal.js");
    assert!(
        !term_js.contains("CSS.escape("),
        "96_terminal.js must use safe cssEscape wrapper instead of calling bare CSS.escape()"
    );

    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let script = r##"
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";

const termSrc = fs.readFileSync(path.join(process.cwd(), "src/js/96_terminal.js"), "utf8");

function hexRelLum(hex) {
  const m = hex.match(/^#([0-9a-f]{2})([0-9a-f]{2})([0-9a-f]{2})$/i);
  const chan = [m[1], m[2], m[3]].map((h) => {
    const v = parseInt(h, 16) / 255;
    return v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * chan[0] + 0.7152 * chan[1] + 0.0722 * chan[2];
}

class MockElement {
  constructor(tag, attrs = {}, children = []) {
    this.tagName = tag.toUpperCase();
    this.attrs = new Map(Object.entries(attrs));
    this.childNodes = [];
    for (const c of children) this.append(c);
  }
  append(...nodes) {
    for (const n of nodes) {
      if (n && typeof n === "object") n.parentNode = this;
      this.childNodes.push(n);
    }
  }
  replaceChildren(...nodes) {
    this.childNodes = [];
    this.append(...nodes);
  }
  matches(sel) {
    if (sel === "[data-terminal-dialog]") return this.attrs.has("data-terminal-dialog");
    if (sel === "[data-terminal-console]") return this.attrs.has("data-terminal-console");
    if (sel === "[data-terminal-chrome]") return this.attrs.has("data-terminal-chrome");
    if (sel === "[data-terminal-tabs-bar]") return this.attrs.has("data-terminal-tabs-bar");
    if (sel === "[data-terminal-drawer]") return this.attrs.has("data-terminal-drawer");
    if (sel === "[data-terminal-viewport]") return this.attrs.has("data-terminal-viewport");
    if (sel === "[data-terminal-xterm-host]") return this.attrs.has("data-terminal-xterm-host");
    return false;
  }
  closest() { return null; }
  contains(node) {
    let cur = node;
    while (cur) { if (cur === this) return true; cur = cur.parentNode || null; }
    return false;
  }
  query(sel) {
    for (const c of this.childNodes) {
      if (c && typeof c === "object") {
        if (c.matches && c.matches(sel)) return c;
        if (c.query) { const r = c.query(sel); if (r) return r; }
      }
    }
    return null;
  }
  queryAll() { return []; }
  getAttribute(k) { return this.attrs.has(k) ? this.attrs.get(k) : null; }
  setAttribute(k, v) { this.attrs.set(k, String(v)); }
  removeAttribute(k) { this.attrs.delete(k); }
  hasAttribute(k) { return this.attrs.has(k); }
  getBoundingClientRect() { return { width: 800, height: 500 }; }
}

function makeFragment(tabId) {
  const host = new MockElement("div", { "data-terminal-xterm-host": "" });
  const viewport = new MockElement("div", { "data-terminal-viewport": "" }, [host]);
  const tabsBar = new MockElement("div", { "data-terminal-tabs-bar": "" });
  const chrome = new MockElement("div", { "data-terminal-chrome": "" }, [tabsBar]);
  const drawer = new MockElement("aside", { "data-terminal-drawer": "" });
  return new MockElement(
    "div",
    {
      "data-terminal-console": "",
      "data-terminal-agent": "helios",
      "data-terminal-active-tab": tabId,
      "data-terminal-active-ws-path": `/api/agents/helios/terminal/tabs/${tabId}/ws`,
      "data-terminal-active-input-path": `/api/agents/helios/terminal/tabs/${tabId}/input`,
      "data-terminal-hue": "200",
      "data-xterm-module": "/vendor/xterm-6.0.0/xterm.mjs",
      "data-xterm-fit-module": "/vendor/xterm-6.0.0/addon-fit.mjs",
      "data-xterm-unicode-module": "/vendor/xterm-6.0.0/addon-unicode11.mjs",
    },
    [chrome, viewport, drawer],
  );
}

const sockets = [];
class MockWebSocket {
  constructor(url) {
    this.url = url;
    this.readyState = 1;
    this.closed = false;
    this.onopen = null;
    this.onmessage = null;
    this.onerror = null;
    this.onclose = null;
    sockets.push(this);
  }
  send() {}
  close() { this.closed = true; this.readyState = 3; }
}

const terms = [];
class MockXterm {
  constructor() {
    this.cols = 100;
    this.rows = 30;
    this.disposed = false;
    this.unicode = { activeVersion: "6" };
    this.parser = { registerCsiHandler: () => ({ dispose() {} }) };
    terms.push(this);
  }
  loadAddon() {}
  attachCustomKeyEventHandler() {}
  onData() {}
  onResize() {}
  open() {}
  focus() {}
  dispose() { this.disposed = true; }
}

let timerSeq = 1;
const scheduledTimers = new Map();
let refreshCount = 0;
let resyncCb = null;
let resyncEventCb = null;
const consoleEl = makeFragment("main");
const dialog = new MockElement("dialog", { "data-terminal-dialog": "", "data-terminal-ui-path": "/ui/terminal" }, [consoleEl]);
dialog.open = true;
dialog.close = () => { dialog.open = false; };

const sandbox = {
  console,
  Map,
  Set,
  WeakSet,
  URL,
  URLSearchParams,
  WebSocket: MockWebSocket,
  Element: MockElement,
  CSS: { escape: (s) => s },
  document: { activeElement: null, addEventListener() {} },
  window: { location: { origin: "https://krewos.localhost" }, addEventListener() {} },
  navigator: {},
  requestAnimationFrame: (fn) => { fn(); return 1; },
  setTimeout: (fn, delay) => {
    const id = timerSeq++;
    scheduledTimers.set(id, { fn, delay });
    return id;
  },
  clearTimeout: (id) => { scheduledTimers.delete(id); },
  $: (sel, root) => (root || dialog).query(sel) || (dialog.matches(sel) ? dialog : null),
  $$: () => [],
  copyAttributes(src, dst) { for (const [k, v] of src.attrs.entries()) dst.setAttribute(k, v); },
  ensureEventsConnected() {},
  onEventsReconnected(fn) { resyncCb = fn; },
  syncOrbitPause() {},
  syncMeridianToolStations() {},
  switchCosmosToAgent: async () => true,
  focusComposerMessage() {},
  getHtml: async (url) => {
    refreshCount += 1;
    const u = new URL(url, "https://krewos.localhost");
    const tab = u.searchParams.get("tab") || "main";
    return new MockElement("div", {}, [makeFragment(tab)]);
  },
  onEvent(name, fn) {
    if (name === "events.resync_required") resyncEventCb = fn;
  },
  __krewosXtermLoader: async () => ({
    Terminal: MockXterm,
    FitAddon: class { fit() {} },
    Unicode11Addon: null,
  }),
};

vm.createContext(sandbox);
vm.runInContext(
  `(() => {\n${termSrc}\nwireTerminal();\nglobalThis.__test = { mountActiveTerminalSession, refreshTerminal, closeTerminalModal, ANSI_PALETTE, getSession: () => activeTerminalSession };\n})();`,
  sandbox,
);

// 1. ANSI_PALETTE WCAG AA contrast against --bg-canvas (#111114)
const bgLum = hexRelLum("#111114");
for (let i = 1; i < sandbox.__test.ANSI_PALETTE.length; i += 1) {
  const lum = hexRelLum(sandbox.__test.ANSI_PALETTE[i]);
  const ratio = (Math.max(lum, bgLum) + 0.05) / (Math.min(lum, bgLum) + 0.05);
  assert.ok(ratio >= 4.5, `ANSI_PALETTE[${i}] (${sandbox.__test.ANSI_PALETTE[i]}) contrast ${ratio.toFixed(2)} < 4.5`);
}

// 2. Tab switching disposes previous session and opens new tab WS.
await sandbox.__test.mountActiveTerminalSession();
assert.equal(sockets.length, 1);
assert.ok(sockets[0].url.endsWith("/tabs/main/ws"));
await sandbox.__test.refreshTerminal({ tab: "tab-2" });
assert.equal(terms[0].disposed, true, "switching tabs must dispose old xterm instance");
assert.equal(sockets[0].closed, true, "switching tabs must close old WS");
assert.equal(sockets.length, 2);
assert.ok(sockets[1].url.endsWith("/tabs/tab-2/ws"));

// 3. Unexpected WS close while dialog is open schedules exponential backoff reconnect.
sockets[1].onclose();
assert.equal(scheduledTimers.size, 1);
const firstTimer = [...scheduledTimers.entries()][0];
assert.equal(firstTimer[1].delay, 300);
scheduledTimers.delete(firstTimer[0]);
firstTimer[1].fn();
assert.equal(sockets.length, 3, "reconnect timer must open fresh WS");
sockets[2].onopen();
assert.equal(sandbox.__test.getSession().reconnectAttempt, 0, "successful open resets reconnectAttempt");

// 4. EventSource reconnect & resync_required trigger refreshTerminal when modal is open.
const beforeResync = refreshCount;
resyncCb();
resyncEventCb();
assert.ok(refreshCount > beforeResync);

// 5. Server {"type":"exited"} notifies handleTerminalTabExited on active tab.
const s3 = sandbox.__test.getSession();
sockets[2].onmessage({ data: JSON.stringify({ type: "exited" }) });
assert.equal(s3.exited, true);
assert.equal(terms[1].disposed, true);
"##;

    let output = match Command::new("node")
        .arg("--input-type=module")
        .arg("-e")
        .arg(script)
        .current_dir(&manifest)
        .output()
    {
        Ok(out) => out,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
        Err(err) => panic!("failed to run node: {err}"),
    };
    assert!(
        output.status.success(),
        "xterm lifecycle / backoff / contrast harness failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
