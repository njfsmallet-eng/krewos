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
        None,
        "shell_exec must not light up the Meridian Terminal station"
    );
    assert_eq!(
        bootstrap.workspace_tool_hue(),
        None,
        "shell_exec must not light up the Meridian Explorer station"
    );

    let circles_js = SHELL_JS_MODULES
        .iter()
        .find(|(name, _)| *name == "90_circles.js")
        .map(|(_, src)| *src)
        .expect("90_circles.js module");
    assert!(
        !circles_js.contains("shell_exec") && circles_js.contains("entry.name === \"terminal\""),
        "90_circles.js must only light up the Terminal meridian station on the interactive `terminal` tool, never on `shell_exec`"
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
    assert!(html.contains("data-terminal-canvas"));
    assert!(html.contains("data-terminal-key-sink"));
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
            && term_js.contains("resolveTerminalCellColors")
            && term_js.contains("switchCosmosToAgent(preferredAgent)")
            && term_js.contains("switchCosmosToAgent(nextAgent)"),
        "refreshTerminal must patch chrome, tabs bar, and drawer in place, harmonize inverse video via resolveTerminalCellColors, omit obsolete fullscreen toggles, sync orbit pause, and switch the background Cosmos view on modal open and agent click"
    );
    assert!(
        !term_js.contains("event.tabId")
            && term_js.contains("curr.tabId === event.tab_id")
            && term_js.contains("!sinkWasFocused")
            && term_js.contains("isAuxiliaryTerminalInput(document.activeElement)")
            && term_js.contains("if (key === \"d\") return \"\\x04\";")
            && term_js.contains("handleTerminalTabExited")
            && term_js.contains("terminalRefreshSeq")
            && !term_js.contains("data-terminal-tab-close")
            && !term_js.contains("closeActiveTerminalTab")
            && term_js.contains("rowLastContentCol")
            && term_js.contains("cellWInt")
            && term_js.contains("14px \"Iosevka Term\"")
            && term_js.contains("Math.max(6, measured.width || 7)")
            && !term_js.contains("data-terminal-search")
            && !term_js.contains("data-terminal-exec-stdin")
            && !term_js.contains("recomputeSearchMatches")
            && !term_js.contains("terminalSearchQuery")
            && !term_js.contains("terminalSearchMatches")
            && !term_js.contains("terminalSearchIndex"),
        "96_terminal.js must match snake_case event.tab_id, send native EOF (\\x04) on Ctrl+D and close the tab or modal when the shell exits via handleTerminalTabExited, serialize refreshes with terminalRefreshSeq, capture printable keys directly when the dialog is open, clamp selections to non-empty cells, align cell fills to integer pixels, render in 14px Iosevka Term, and omit scrollback search"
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
fn terminal_paste_normalizes_windows_crlf_line_endings() {
    use std::path::PathBuf;
    use std::process::Command;

    let term_js = SHELL_JS_MODULES
        .iter()
        .find(|(name, _)| *name == "96_terminal.js")
        .map(|(_, src)| *src)
        .expect("96_terminal.js module");

    assert!(
        term_js.contains("rawText.replace(/\\r\\n?/g, \"\\n\")")
            && term_js.contains("String(rawText).replace(/\\r\\n/g, \"\\n\")"),
        "96_terminal.js must normalize Windows CRLF line endings on paste and in sendPtyInput"
    );

    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let script = r#"
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";

const src = fs.readFileSync(path.join(process.cwd(), "src/js/96_terminal.js"), "utf8");

const docListeners = new Map();
const postedInputs = [];
const dialogEl = { open: true, getAttribute: () => "/ui/terminal" };
const consoleEl = {
  attrs: new Map([
    ["data-terminal-agent", "helios"],
    ["data-terminal-active-tab", "main"],
    ["data-terminal-active-input-path", "/api/agents/helios/terminal/tabs/main/input"],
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
  Element: class Element {},
  HTMLTextAreaElement: class HTMLTextAreaElement {},
  CSS: { escape: (s) => s },
  TextDecoder,
  TextEncoder,
  Uint8Array,
  atob: (b64) => Buffer.from(b64, "base64").toString("binary"),
  btoa: (bin) => Buffer.from(bin, "binary").toString("base64"),
  requestAnimationFrame: () => 1,
  postJson: async (url, body) => {
    postedInputs.push({
      url,
      decoded: Buffer.from(body.data_b64, "base64").toString("utf8"),
    });
    return { ok: true, json: {} };
  },
  window: { addEventListener() {}, devicePixelRatio: 1 },
  document: {
    activeElement: null,
    addEventListener(type, fn) {
      docListeners.set(type, fn);
    },
  },
  $: (sel) => {
    if (sel === "[data-terminal-dialog]") return dialogEl;
    if (sel === "[data-terminal-console]") return consoleEl;
    return null;
  },
  $$: () => [],
  onEvent() {},
};

vm.runInNewContext(
  src + "\n;wireTerminal(); globalThis.__test = { getOrSeedScreen, sendPtyInput };",
  sandbox
);

const pasteHandler = docListeners.get("paste");
assert.equal(typeof pasteHandler, "function", "wireTerminal must register a paste handler");

// 1. Non-bracketed paste (e.g. `cat > test` reading from canonical PTY with ICRNL):
// Windows clipboard text uses CRLF (\r\n); must be normalized to LF (\n) so PTY ICRNL
// does not turn each \r\n into \n\n (an extra empty line between every line).
let prevented = false;
await pasteHandler({
  clipboardData: {
    getData(mime) {
      return mime === "text/plain" ? "line 1\r\nline 2\r\nline 3\r\n" : "";
    },
  },
  preventDefault() {
    prevented = true;
  },
});
assert.equal(prevented, true);
assert.equal(postedInputs.length, 1);
assert.equal(
  postedInputs[0].decoded,
  "line 1\nline 2\nline 3\n",
  "Windows CRLF paste in non-bracketed mode (cat > test) must normalize \\r\\n to \\n"
);

// 2. Bracketed paste (interactive shell prompt with ?2004h enabled):
const screen = sandbox.__test.getOrSeedScreen("helios", "main");
screen.feedText("\x1b[?2004h");
assert.equal(screen.bracketedPaste, true);

await pasteHandler({
  clipboardData: {
    getData(mime) {
      return mime === "text/plain" ? "alpha\r\nbeta\r\n" : "";
    },
  },
  preventDefault() {},
});
assert.equal(postedInputs.length, 2);
assert.equal(
  postedInputs[1].decoded,
  "\x1b[200~alpha\nbeta\n\x1b[201~",
  "Windows CRLF paste in bracketed mode must normalize \\r\\n to \\n inside 200~/201~"
);

// 3. Single Enter key (\r) must remain \r while CRLF (\r\n) in sendPtyInput is normalized:
await sandbox.__test.sendPtyInput("\r");
assert.equal(postedInputs.length, 3);
assert.equal(postedInputs[2].decoded, "\r", "Enter key \\r must remain untouched");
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
fn terminal_screen_seeding_prevents_double_prompt_during_pending_refresh() {
    use std::path::PathBuf;
    use std::process::Command;

    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let script = r#"
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";

const src = fs.readFileSync(path.join(process.cwd(), "src/js/96_terminal.js"), "utf8");

let sseHandler = null;
const tabGroupAttrs = new Map([
  ["data-terminal-tab-id", "main"],
  ["data-terminal-tab-seq", "5"],
  ["data-terminal-tab-buffer", Buffer.from("~ $ ", "utf8").toString("base64")],
]);
const tabGroupEl = {
  getAttribute(k) { return tabGroupAttrs.get(k) || ""; },
  setAttribute(k, v) { tabGroupAttrs.set(k, String(v)); },
};
const consoleEl = {
  attrs: new Map([
    ["data-terminal-agent", "morgan"],
    ["data-terminal-active-tab", "main"],
    ["data-pending", ""],
  ]),
  getAttribute(k) { return this.attrs.get(k) || ""; },
  hasAttribute(k) { return this.attrs.has(k); },
  setAttribute(k, v) { this.attrs.set(k, String(v)); },
  removeAttribute(k) { this.attrs.delete(k); },
};

const sandbox = {
  console,
  Map,
  Set,
  WeakSet,
  Element: class Element {},
  HTMLTextAreaElement: class HTMLTextAreaElement {},
  CSS: { escape: (s) => s },
  TextDecoder,
  TextEncoder,
  Uint8Array,
  atob: (b64) => Buffer.from(b64, "base64").toString("binary"),
  btoa: (bin) => Buffer.from(bin, "binary").toString("base64"),
  requestAnimationFrame: () => 1,
  window: { addEventListener() {}, devicePixelRatio: 1 },
  document: { activeElement: null, addEventListener() {} },
  $: (sel) => {
    if (sel === "[data-terminal-console]") return consoleEl;
    if (sel.includes("[data-terminal-tab-group]")) return tabGroupEl;
    return null;
  },
  $$: () => [],
  onEvent(name, fn) {
    if (name === "terminal.updated") sseHandler = fn;
  },
};

vm.runInNewContext(
  src + "\n;wireTerminal(); globalThis.__test = { getOrSeedScreen, seedScreenFromBuffer };",
  sandbox
);

assert.equal(typeof sseHandler, "function");

// While consoleEl has `data-pending` (in-flight refresh), an incoming SSE pty_output event
// for the newly selected agent must NOT seed from the previous agent's DOM tabGroup first
// and then append the new prompt on top of it (which would produce `~ $ ~ $ `).
sseHandler({
  agent_id: "morgan",
  status: "pty_output",
  tab_id: "main",
  seq: 6,
  chunk_b64: Buffer.from("~ $ ", "utf8").toString("base64"),
});

const screen = sandbox.__test.getOrSeedScreen("morgan", "main");
assert.equal(
  screen.tailText(5),
  "~ $",
  "prompt must appear once (`~ $`), never duplicated (`~ $ ~ $`)"
);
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
fn terminal_screen_reconciles_unseeded_sse_chunks_vault_respawn_and_stale_agent_dom() {
    let bootstrap = sample_bootstrap(CosmosView::Field);
    let model = TerminalConsoleModel {
        selected_agent_id: "helios".into(),
        enabled: true,
        active_tab_id: "main".into(),
        tabs: vec![TerminalTabView::default()],
        exec_runs: Vec::new(),
        drawer_open: true,
        notice: None,
    };
    let html = terminal_console_html(&bootstrap, &model);
    assert!(
        html.contains("data-terminal-tab-agent=\"helios\""),
        "SSR tab group must stamp data-terminal-tab-agent to prevent cross-agent buffer seeding"
    );

    use std::path::PathBuf;
    use std::process::Command;

    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let script = r#"
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";

const src = fs.readFileSync(path.join(process.cwd(), "src/js/96_terminal.js"), "utf8");

let sseHandler = null;
const tabGroupAttrs = new Map([
  ["data-terminal-tab-agent", "jamie"],
  ["data-terminal-tab-id", "main"],
  ["data-terminal-tab-seq", "5"],
  ["data-terminal-tab-buffer", Buffer.from("\x1b[?2004h~ $ ", "utf8").toString("base64")],
]);
const tabGroupEl = {
  getAttribute(k) { return tabGroupAttrs.get(k) || ""; },
  setAttribute(k, v) { tabGroupAttrs.set(k, String(v)); },
};
const consoleEl = {
  attrs: new Map([
    ["data-terminal-agent", "casey"],
    ["data-terminal-active-tab", "main"],
  ]),
  getAttribute(k) { return this.attrs.get(k) || ""; },
  hasAttribute(k) { return this.attrs.has(k); },
  setAttribute(k, v) { this.attrs.set(k, String(v)); },
  removeAttribute(k) { this.attrs.delete(k); },
};

const sandbox = {
  console,
  Map,
  Set,
  WeakSet,
  Element: class Element {},
  HTMLTextAreaElement: class HTMLTextAreaElement {},
  CSS: { escape: (s) => s },
  TextDecoder,
  TextEncoder,
  Uint8Array,
  atob: (b64) => Buffer.from(b64, "base64").toString("binary"),
  btoa: (bin) => Buffer.from(bin, "binary").toString("base64"),
  requestAnimationFrame: () => 1,
  window: { addEventListener() {}, devicePixelRatio: 1 },
  document: { activeElement: null, addEventListener() {} },
  $: (sel) => {
    if (sel === "[data-terminal-console]") return consoleEl;
    if (sel.includes("[data-terminal-tab-group]")) return tabGroupEl;
    return null;
  },
  $$: () => [],
  onEvent(name, fn) {
    if (name === "terminal.updated") sseHandler = fn;
  },
};

vm.runInNewContext(
  src + "\n;wireTerminal(); globalThis.__test = { getOrSeedScreen, seedScreenFromBuffer };",
  sandbox
);

// 1. Even if `data-pending` is absent (e.g. after a failed refresh), a stale DOM tabGroup stamped
//    for `jamie` must NEVER seed `casey`'s screen before `casey`'s SSE prompt arrives.
sseHandler({
  agent_id: "casey",
  status: "pty_output",
  tab_id: "main",
  seq: 6,
  chunk_b64: Buffer.from("\x1b[?2004h~ $ ", "utf8").toString("base64"),
});
let caseyScreen = sandbox.__test.getOrSeedScreen("casey", "main");
assert.equal(
  caseyScreen.tailText(5),
  "~ $",
  "casey must never inherit jamie's prompt and double into `~ $ ~ $`"
);

// 2. Suppose a browser reload happened when `riley`'s tab already had history up to seq=10,
//    then an incremental SSE chunk seq=11 arrived while unseeded, and then `/ui/terminal`
//    delivered the authoritative snapshot at seq=11 (or seq=10 while seq=11 already arrived).
sseHandler({
  agent_id: "riley",
  status: "pty_output",
  tab_id: "main",
  seq: 11,
  chunk_b64: Buffer.from("~ $ ", "utf8").toString("base64"),
});
// Server snapshot captured at seq=10 (`echo ok\r\n`), while SSE seq=11 (`~ $ `) already arrived:
tabGroupAttrs.set("data-terminal-tab-agent", "riley");
tabGroupAttrs.set("data-terminal-tab-seq", "10");
tabGroupAttrs.set(
  "data-terminal-tab-buffer",
  Buffer.from("\x1b[?2004h~ $ echo ok\r\nok\r\n", "utf8").toString("base64")
);
consoleEl.setAttribute("data-terminal-agent", "riley");
const rileyScreen = sandbox.__test.getOrSeedScreen("riley", "main");
assert.equal(
  rileyScreen.tailText(5),
  "~ $ echo ok\nok\n~ $",
  "unseeded screen must seed full snapshot at seq=10 and replay strictly newer SSE chunk seq=11 once"
);
assert.equal(rileyScreen.seq, 11);

// 3. Vault secret respawn sequence (`\x1b[?2004h~ $ ` + `\r\x1b[2K` + `\x1b[?2004h~ $ `)
//    renders a single `~ $` both via live SSE chunks and via full snapshot seeding.
sseHandler({
  agent_id: "casey",
  status: "pty_output",
  tab_id: "main",
  seq: 7,
  chunk_b64: Buffer.from("\r\x1b[2K", "utf8").toString("base64"),
});
sseHandler({
  agent_id: "casey",
  status: "pty_output",
  tab_id: "main",
  seq: 8,
  chunk_b64: Buffer.from("\x1b[?2004h~ $ ", "utf8").toString("base64"),
});
caseyScreen = sandbox.__test.getOrSeedScreen("casey", "main");
assert.equal(caseyScreen.tailText(5), "~ $", "live Vault respawn must not duplicate `~ $`");

const seededRespawn = sandbox.__test.seedScreenFromBuffer(
  "casey",
  "main",
  8,
  Buffer.from("\x1b[?2004h~ $ \r\x1b[2K\x1b[?2004h~ $ ", "utf8").toString("base64")
);
assert.equal(seededRespawn.tailText(5), "~ $", "snapshot after Vault respawn must render `~ $` once");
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
fn terminal_windows_altgr_and_dead_key_tilde_sequences_send_expected_pty_input() {
    use std::path::PathBuf;
    use std::process::Command;

    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let script = r#"
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";

const src = fs.readFileSync(path.join(process.cwd(), "src/js/96_terminal.js"), "utf8");

class Element {
  matches() { return false; }
  closest() { return null; }
}
class HTMLTextAreaElement extends Element {}

const sinkEl = new HTMLTextAreaElement();
sinkEl.value = "";
sinkEl.focus = () => { sandbox.document.activeElement = sinkEl; };
sinkEl.matches = (sel) => sel === "[data-terminal-key-sink]";

const dialogEl = new Element();
dialogEl.open = true;
dialogEl.close = () => { dialogEl.open = false; };
dialogEl.removeAttribute = (k) => { if (k === "open") dialogEl.open = false; };

const tabGroupAttrs = new Map([
  ["data-terminal-tab-id", "main"],
  ["data-terminal-tab-seq", "1"],
  ["data-terminal-tab-buffer", Buffer.from("~ $ ", "utf8").toString("base64")],
]);
const tabGroupEl = {
  getAttribute(k) { return tabGroupAttrs.get(k) || ""; },
  setAttribute(k, v) { tabGroupAttrs.set(k, String(v)); },
};

const consoleEl = {
  attrs: new Map([
    ["data-terminal-agent", "morgan"],
    ["data-terminal-active-tab", "main"],
    ["data-terminal-active-input-path", "/api/agents/morgan/terminal/tabs/main/input"],
  ]),
  getAttribute(k) { return this.attrs.get(k) || ""; },
  hasAttribute(k) { return this.attrs.has(k); },
  setAttribute(k, v) { this.attrs.set(k, String(v)); },
  removeAttribute(k) { this.attrs.delete(k); },
};

const listeners = new Map();
const sentInputs = [];

const sandbox = {
  console,
  Map,
  Set,
  WeakSet,
  Element,
  HTMLTextAreaElement,
  CSS: { escape: (s) => s },
  TextDecoder,
  TextEncoder,
  Uint8Array,
  setTimeout,
  clearTimeout,
  atob: (b64) => Buffer.from(b64, "base64").toString("binary"),
  btoa: (bin) => Buffer.from(bin, "binary").toString("base64"),
  requestAnimationFrame: () => 1,
  window: { addEventListener() {}, devicePixelRatio: 1 },
  document: {
    activeElement: sinkEl,
    addEventListener(type, fn) {
      listeners.set(type, fn);
    },
  },
  $: (sel) => {
    if (sel === "[data-terminal-dialog]") return dialogEl;
    if (sel === "[data-terminal-console]") return consoleEl;
    if (sel === "[data-terminal-key-sink]") return sinkEl;
    if (sel.includes("[data-terminal-tab-group]")) return tabGroupEl;
    return null;
  },
  $$: () => [],
  onEvent() {},
  postJson: async (_path, body) => {
    const decoded = Buffer.from(body.data_b64, "base64").toString("utf8");
    sentInputs.push(decoded);
    return { ok: true, json: {} };
  },
};

vm.runInNewContext(src + "\n;wireTerminal();", sandbox);

const onKeydown = listeners.get("keydown");
const onInput = listeners.get("input");
assert.equal(typeof onKeydown, "function");
assert.equal(typeof onInput, "function");

function makeKeyEvent(props) {
  let defaultPrevented = false;
  return {
    key: "",
    code: "",
    ctrlKey: false,
    altKey: false,
    shiftKey: false,
    metaKey: false,
    isComposing: false,
    keyCode: 0,
    get defaultPrevented() { return defaultPrevented; },
    preventDefault() { defaultPrevented = true; },
    getModifierState(mod) {
      if (mod === "AltGraph") return Boolean(this.ctrlKey && this.altKey);
      return false;
    },
    ...props,
  };
}

// 1. Windows AZERTY in Chromium: pressing AltGr + 2 dispatches `keydown` with `event.key === "é"`
//    (or "Dead") and `ctrlKey: true, altKey: true`, followed by Space (`event.key === " "`).
//    When `sink` is focused, `keydown` must NEVER call `preventDefault()` or send "é" / " ",
//    allowing the native `<textarea data-terminal-key-sink>` `input` event to emit "~".
sentInputs.length = 0;
const altGr2First = makeKeyEvent({ key: "é", code: "Digit2", ctrlKey: true, altKey: true, keyCode: 50 });
await onKeydown(altGr2First);
assert.equal(altGr2First.defaultPrevented, false, "AltGr+2 keydown must not call preventDefault()");
assert.deepEqual(sentInputs, [], "AltGr+2 keydown must never send 'é'");

const spaceAfterDead = makeKeyEvent({ key: " ", code: "Space", ctrlKey: false, altKey: false, keyCode: 32 });
await onKeydown(spaceAfterDead);
assert.equal(
  spaceAfterDead.defaultPrevented,
  false,
  "Space keydown when sink is focused must not call preventDefault() and cancel native WM_CHAR '~'"
);
sinkEl.value = "~";
await onInput({ target: sinkEl, isComposing: false });
assert.deepEqual(sentInputs, ["~"], "AltGr+2 then Space must send '~', never 'é' or ' '");

// 2. Windows AZERTY repeated AltGr + 2 (`~~~~~~~~`): 8 presses of AltGr + 2 (4 pairs),
//    where Chromium fires `keydown` with `key: "é", ctrlKey: true, altKey: true` on each press
//    and Windows `TranslateMessage` emits `"~~"` into `sink` on every 2nd press.
//    Must produce `"~~~~~~~~"` and NEVER `"éé~éé~éé~"`.
sentInputs.length = 0;
for (let pair = 0; pair < 4; pair += 1) {
  const press1 = makeKeyEvent({ key: "é", code: "Digit2", ctrlKey: true, altKey: true, keyCode: 50 });
  await onKeydown(press1);
  assert.equal(press1.defaultPrevented, false);

  const press2 = makeKeyEvent({ key: "é", code: "Digit2", ctrlKey: true, altKey: true, keyCode: 50 });
  await onKeydown(press2);
  assert.equal(press2.defaultPrevented, false);

  sinkEl.value = "~~";
  await onInput({ target: sinkEl, isComposing: false });
}
assert.equal(sentInputs.join(""), "~~~~~~~~", "8 presses of AltGr+2 must produce '~~~~~~~~', never 'éé~éé~éé~'");

// 3. Windows AZERTY: AltGr + 2 followed by '/' (e.g. `cd ~/`) -> browser fires `input` with "~/"
sentInputs.length = 0;
await onKeydown(makeKeyEvent({ key: "Dead", code: "Digit2", ctrlKey: true, altKey: true, keyCode: 50 }));
const slashAfterDead = makeKeyEvent({ key: "/", code: "Slash", ctrlKey: false, altKey: false, keyCode: 191 });
await onKeydown(slashAfterDead);
assert.equal(slashAfterDead.defaultPrevented, false);
sinkEl.value = "~/";
await onInput({ target: sinkEl, isComposing: false });
assert.deepEqual(sentInputs, ["~/"], "AltGr+2 then '/' must send '~/'");

// 4. AltGr + 7 producing backtick (`ctrlKey: true, altKey: true, key: "\`"`) must NOT close the terminal modal
sentInputs.length = 0;
const altGrBacktick = makeKeyEvent({ key: "`", code: "Digit7", ctrlKey: true, altKey: true });
await onKeydown(altGrBacktick);
assert.equal(dialogEl.open, true, "AltGr + ` must not trigger Ctrl+` modal close");
sinkEl.value = "`";
await onInput({ target: sinkEl, isComposing: false });
assert.deepEqual(sentInputs, ["`"]);

// 5. Fallback when `sink` was not yet focused before `keydown`: focuses `sink` and sends plain key
sentInputs.length = 0;
sandbox.document.activeElement = dialogEl;
const unfocusedPlainKey = makeKeyEvent({ key: "a", code: "KeyA", ctrlKey: false, altKey: false });
await onKeydown(unfocusedPlainKey);
assert.equal(sandbox.document.activeElement, sinkEl, "keydown must focus sink when unfocused");
assert.equal(unfocusedPlainKey.defaultPrevented, true);
assert.deepEqual(sentInputs, ["a"]);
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
fn vt_screen_clamps_pathological_csi_repeat_counts_and_avoids_bare_css_escape() {
    use std::path::PathBuf;
    use std::process::Command;

    let term_js = SHELL_JS_MODULES
        .iter()
        .find(|(name, _)| *name == "96_terminal.js")
        .map(|(_, src)| *src)
        .expect("96_terminal.js");
    assert!(
        !term_js.contains("CSS.escape("),
        "96_terminal.js must use cssEscape() from 10_core.js instead of bare CSS.escape()"
    );

    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let script = r#"
import assert from "node:assert/strict";
import fs from "node:fs";
import vm from "node:vm";

const js96 = fs.readFileSync("src/js/96_terminal.js", "utf8");

class Element {}
class HTMLTextAreaElement extends Element {}

const queriedSelectors = [];
const sandbox = {
  console,
  Map,
  Set,
  WeakSet,
  Element,
  HTMLTextAreaElement,
  CSS: undefined,
  TextDecoder,
  TextEncoder,
  Uint8Array,
  setTimeout,
  clearTimeout,
  atob: (b64) => Buffer.from(b64, "base64").toString("binary"),
  btoa: (bin) => Buffer.from(bin, "binary").toString("base64"),
  requestAnimationFrame: () => 1,
  window: { addEventListener() {}, devicePixelRatio: 1 },
  document: { activeElement: null, addEventListener() {} },
  $: (sel) => {
    queriedSelectors.push(sel);
    return null;
  },
  $$: () => [],
  onEvent() {},
  postJson: async () => ({ ok: true, json: {} }),
};

const api = vm.runInNewContext(`${js96}\n;({ VtScreen, appendExecOutputChunk });`, sandbox);
const vt = new api.VtScreen(120, 36);
const start = Date.now();
vt.feedText("hello\r\n");
vt.feedText("\x1b[999999999S");
vt.feedText("\x1b[999999999T");
vt.feedText("\x1b[999999999L");
vt.feedText("\x1b[999999999M");
vt.feedText("\x1b[999999999@");
const elapsedMs = Date.now() - start;
assert.ok(elapsedMs < 500, `pathological CSI repeat took too long: ${elapsedMs}ms`);
assert.equal(vt.grid.length, 36);
assert.equal(vt.grid[0].length, 120);

// Also verify selector escaping works when global `CSS` is undefined:
api.appendExecOutputChunk({}, 'exec"quote\\1', "aGk=");
assert.equal(queriedSelectors[0], '[data-terminal-exec-output="exec\\"quote\\\\1"]');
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
        "vt_screen CSI bounds harness failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn terminal_paste_chunks_large_payloads_under_server_input_cap() {
    use std::path::PathBuf;
    use std::process::Command;

    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let script = r#"
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";

const src = fs.readFileSync(path.join(process.cwd(), "src/js/96_terminal.js"), "utf8");

const MAX_SERVER_INPUT_BYTES = 64 * 1024;
const EXPECTED_CLIENT_CHUNK_MAX_BYTES = 32 * 1024;

const docListeners = new Map();
const postedInputs = [];
const rejectedInputs = [];
let postHook = null;

const dialogEl = { open: true, getAttribute: () => "/ui/terminal" };
const consoleEl = {
  attrs: new Map([
    ["data-terminal-agent", "helios"],
    ["data-terminal-active-tab", "main"],
    ["data-terminal-active-input-path", "/api/agents/helios/terminal/tabs/main/input"],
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
  Element: class Element {},
  HTMLTextAreaElement: class HTMLTextAreaElement {},
  CSS: { escape: (s) => s },
  TextDecoder,
  TextEncoder,
  Uint8Array,
  atob: (b64) => Buffer.from(b64, "base64").toString("binary"),
  btoa: (bin) => Buffer.from(bin, "binary").toString("base64"),
  requestAnimationFrame: () => 1,
  postJson: async (url, body) => {
    const rawBytes = Buffer.from(body.data_b64, "base64");
    if (postHook) {
      const hookReply = await postHook(url, rawBytes);
      if (hookReply) return hookReply;
    }
    if (body.data_b64.length > MAX_SERVER_INPUT_BYTES * 2 || rawBytes.length > MAX_SERVER_INPUT_BYTES) {
      rejectedInputs.push({ url, byteLength: rawBytes.length });
      return {
        ok: false,
        status: 413,
        json: { error: { code: "terminal_input_too_large" } },
      };
    }
    postedInputs.push({
      url,
      rawBytes,
      byteLength: rawBytes.length,
      decoded: rawBytes.toString("utf8"),
    });
    return { ok: true, json: {} };
  },
  window: { addEventListener() {}, devicePixelRatio: 1 },
  document: {
    activeElement: null,
    addEventListener(type, fn) {
      docListeners.set(type, fn);
    },
  },
  $: (sel) => {
    if (sel === "[data-terminal-dialog]") return dialogEl;
    if (sel === "[data-terminal-console]") return consoleEl;
    return null;
  },
  $$: () => [],
  onEvent() {},
};

vm.runInNewContext(
  src + "\n;wireTerminal(); globalThis.__test = { getOrSeedScreen, sendPtyInput };",
  sandbox
);

const pasteHandler = docListeners.get("paste");
assert.equal(typeof pasteHandler, "function", "wireTerminal must register a paste handler");

// Build a synthetic 23-cluster ~/.kube/config (> 180 KiB) with multi-byte UTF-8 characters
// (4-byte surrogate-pair emoji 🔑, 3-byte box drawing ─, 2-byte é) straddling 32 KiB boundaries.
const boundaryBlockA = "a".repeat(EXPECTED_CLIENT_CHUNK_MAX_BYTES - 2) + "🔑" + "\r\n"; // 4-byte char at offset 32766
const boundaryBlockB = "b".repeat(EXPECTED_CLIENT_CHUNK_MAX_BYTES - 2) + "─" + "\r\n";  // 3-byte char at offset 32766
const boundaryBlockC = "c".repeat(EXPECTED_CLIENT_CHUNK_MAX_BYTES - 1) + "é" + "\r\n";  // 2-byte char at offset 32767
const clusters = [];
for (let i = 1; i <= 23; i += 1) {
  clusters.push(
    `- cluster:\r\n` +
    `    # région-eu-${i} ── clé 🔑\r\n` +
    `    certificate-authority-data: ${"LS0tLS1CRUdJTiBDRVJUSUZJQ0FURS0tLS0t".repeat(120)}\r\n` +
    `    server: https://k8s-cluster-${i}.internal.example:6443\r\n` +
    `  name: cluster-${i}\r\n`
  );
}
const rawKubeconfig =
  `apiVersion: v1\r\nkind: Config\r\n# ${boundaryBlockA}# ${boundaryBlockB}# ${boundaryBlockC}clusters:\r\n` +
  clusters.join("");
const expectedKubeconfig = rawKubeconfig.replace(/\r\n?/g, "\n");
assert.ok(
  Buffer.byteLength(expectedKubeconfig, "utf8") > 180 * 1024,
  "synthetic 23-cluster kubeconfig must exceed 180 KiB"
);

// 1. Non-bracketed paste (`cat > ~/.kube/config`):
await pasteHandler({
  clipboardData: {
    getData(mime) {
      return mime === "text/plain" ? rawKubeconfig : "";
    },
  },
  preventDefault() {},
});

assert.equal(rejectedInputs.length, 0, "no chunk may exceed the 64 KiB server input cap");
assert.ok(postedInputs.length >= 6, `expected >= 6 chunks, got ${postedInputs.length}`);
for (const [idx, item] of postedInputs.entries()) {
  assert.ok(
    item.byteLength > 0 && item.byteLength <= EXPECTED_CLIENT_CHUNK_MAX_BYTES,
    `chunk ${idx} byteLength ${item.byteLength} exceeded ${EXPECTED_CLIENT_CHUNK_MAX_BYTES}`
  );
  assert.equal(
    item.decoded.includes("\uFFFD"),
    false,
    `chunk ${idx} corrupted a multi-byte UTF-8 sequence across chunk boundary`
  );
}
const reassembled = Buffer.concat(postedInputs.map((p) => p.rawBytes)).toString("utf8");
assert.equal(reassembled, expectedKubeconfig, "concatenated chunks must match kubeconfig byte-for-byte");

// 2. Bracketed paste (?2004h) > 96 KiB:
postedInputs.length = 0;
const screen = sandbox.__test.getOrSeedScreen("helios", "main");
screen.feedText("\x1b[?2004h");
assert.equal(screen.bracketedPaste, true);

const bracketedBody = ("cluster-entry-🔑-é-─-" + "x".repeat(90) + "\r\n").repeat(950);
const expectedBracketedBody = bracketedBody.replace(/\r\n?/g, "\n");
await pasteHandler({
  clipboardData: {
    getData(mime) {
      return mime === "text/plain" ? bracketedBody : "";
    },
  },
  preventDefault() {},
});

assert.equal(rejectedInputs.length, 0);
assert.ok(postedInputs.length >= 3, `expected >= 3 chunks in bracketed mode, got ${postedInputs.length}`);
for (const item of postedInputs) {
  assert.ok(item.byteLength <= EXPECTED_CLIENT_CHUNK_MAX_BYTES);
  assert.equal(item.decoded.includes("\uFFFD"), false);
}
assert.ok(postedInputs[0].decoded.startsWith("\x1b[200~"), "first chunk must open bracketed paste");
assert.ok(
  postedInputs[postedInputs.length - 1].decoded.endsWith("\x1b[201~"),
  "last chunk must close bracketed paste"
);
assert.equal(
  Buffer.concat(postedInputs.map((p) => p.rawBytes)).toString("utf8"),
  `\x1b[200~${expectedBracketedBody}\x1b[201~`
);

// 3. FIFO ordering when Ctrl+D (\x04) is pressed while chunk 1 is in flight:
postedInputs.length = 0;
screen.feedText("\x1b[?2004l");
let injectedEof = false;
postHook = async () => {
  if (!injectedEof) {
    injectedEof = true;
    // Enqueue Ctrl+D while chunk 1's HTTP request is still awaiting completion.
    void sandbox.__test.sendPtyInput("\x04");
  }
  return null;
};
const fifoBody = "z".repeat(70 * 1024) + "\n";
await sandbox.__test.sendPtyInput(fifoBody);
postHook = null;

assert.ok(postedInputs.length >= 3);
assert.equal(
  Buffer.concat(postedInputs.map((p) => p.rawBytes)).toString("utf8"),
  fifoBody + "\x04",
  "concurrent Ctrl+D must be flushed strictly after all paste chunks"
);

// 4. Failed chunk aborts remaining queued chunks of that paste instead of writing partial tail:
postedInputs.length = 0;
let callCount = 0;
postHook = async () => {
  callCount += 1;
  if (callCount === 1) {
    return { ok: false, status: 503, json: { error: { code: "store_busy" } } };
  }
  return null;
};
await sandbox.__test.sendPtyInput("q".repeat(80 * 1024));
postHook = null;
assert.equal(callCount, 1, "failed chunk must abort remaining queued paste chunks");
assert.equal(postedInputs.length, 0);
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
        "terminal paste chunking node harness failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn terminal_dark_ui_inverse_video_and_in_place_tabs_bar_refresh() {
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
    for (const c of children) this.append(c);
  }
  append(...nodes) {
    for (const n of nodes) {
      if (n && typeof n === "object") {
        if (n.parentNode && Array.isArray(n.parentNode.childNodes)) {
          const idx = n.parentNode.childNodes.indexOf(n);
          if (idx >= 0) n.parentNode.childNodes.splice(idx, 1);
        }
        n.parentNode = this;
      }
      this.childNodes.push(n);
    }
  }
  contains(target) {
    if (!target) return false;
    let cur = target;
    while (cur) {
      if (cur === this) return true;
      cur = cur.parentNode || null;
    }
    return false;
  }
  replaceChildren(...nodes) {
    for (const old of this.childNodes) {
      if (old && typeof old === "object" && old.parentNode === this) {
        old.parentNode = null;
      }
    }
    this.childNodes = [];
    this.append(...nodes);
  }
  getAttribute(name) {
    return this.attrs.has(name) ? String(this.attrs.get(name)) : null;
  }
  setAttribute(name, val) {
    this.attrs.set(name, String(val));
  }
  removeAttribute(name) {
    this.attrs.delete(name);
  }
  hasAttribute(name) {
    return this.attrs.has(name);
  }
  matches(sel) {
    const attrs = sel.match(/\[[^\]]+\]/g);
    if (!attrs || attrs.join("") !== sel) return false;
    for (const part of attrs) {
      const inner = part.slice(1, -1);
      const eq = inner.indexOf("=");
      if (eq < 0) {
        if (!this.hasAttribute(inner)) return false;
      } else {
        const key = inner.slice(0, eq);
        const val = inner.slice(eq + 1).replace(/^"|"$/g, "");
        if (this.getAttribute(key) !== val) return false;
      }
    }
    return true;
  }
  query(sel) {
    const parts = sel.split(",").map((s) => s.trim());
    const walk = (node) => {
      if (!node || typeof node !== "object") return null;
      for (const p of parts) {
        if (node.matches && node.matches(p)) return node;
      }
      for (const c of node.childNodes || []) {
        const hit = walk(c);
        if (hit) return hit;
      }
      return null;
    };
    return walk(this);
  }
}

const fillRectCalls = [];
const fillTextCalls = [];
const mockCtx = {
  font: "",
  fillStyle: "",
  strokeStyle: "",
  lineWidth: 1,
  globalAlpha: 1,
  textBaseline: "top",
  save() {},
  restore() {},
  scale() {},
  clearRect() {},
  measureText() {
    return { width: 7 };
  },
  fillRect(x, y, w, h) {
    fillRectCalls.push({ fillStyle: this.fillStyle, x, y, w, h });
  },
  fillText(ch, x, y) {
    fillTextCalls.push({ ch, fillStyle: this.fillStyle, x, y });
  },
  strokeRect() {},
};

const canvas = new MockElement("canvas", { "data-terminal-canvas": "" });
canvas.width = 800;
canvas.height = 400;
canvas.getContext = () => mockCtx;

const viewport = new MockElement("div", { "data-terminal-viewport": "" }, [canvas]);
viewport.getBoundingClientRect = () => ({ width: 800, height: 400 });

const tabsBar = new MockElement("div", { "data-terminal-tabs-bar": "" }, ["old-tabs"]);
const chrome = new MockElement("div", { "data-terminal-chrome": "" }, ["old-chrome", tabsBar]);
const drawer = new MockElement("aside", { "data-terminal-drawer": "" }, ["old-drawer"]);
const fallback = new MockElement("pre", { "data-terminal-screen-fallback": "" });

const consoleEl = new MockElement(
  "div",
  {
    "data-terminal-console": "",
    "data-terminal-agent": "casey",
    "data-terminal-hue": "204",
    "data-terminal-active-tab": "main",
    "data-terminal-active-item-path": "/api/agents/casey/terminal/tabs/main",
  },
  [chrome, viewport, drawer, fallback],
);

const dialog = new MockElement("dialog", {
  "data-terminal-dialog": "",
  "data-terminal-ui-path": "/ui/terminal",
});
dialog.open = true;
dialog.append(consoleEl);

const nextTabNode = new MockElement("div", {
  "data-terminal-tab-group": "",
  "data-terminal-tab-agent": "casey",
  "data-terminal-tab-id": "tab-2",
  "data-terminal-tab-seq": "12",
  "data-terminal-tab-buffer": Buffer.from("\x1b[?2004h~ $ ", "utf8").toString("base64"),
});
const nextNewTabBtn = new MockElement("button", { "data-terminal-tab-new": "" }, ["+"]);
const nextFrag = new MockElement("div", {}, [
  new MockElement(
    "div",
    {
      "data-terminal-console": "",
      "data-terminal-agent": "casey",
      "data-terminal-hue": "204",
      "data-terminal-active-tab": "tab-2",
    },
    [
      new MockElement("div", { "data-terminal-chrome": "" }, [
        "new-chrome",
        new MockElement("div", { "data-terminal-tabs-bar": "" }, [nextTabNode, nextNewTabBtn]),
      ]),
      new MockElement("aside", { "data-terminal-drawer": "" }, ["new-drawer"]),
      new MockElement("pre", { "data-terminal-screen-fallback": "" }),
    ],
  ),
]);

const sandbox = {
  Map,
  Set,
  WeakSet,
  Array,
  Object,
  Math,
  Number,
  String,
  Boolean,
  URLSearchParams,
  Buffer,
  Uint8Array,
  TextDecoder,
  TextEncoder,
  atob: (s) => Buffer.from(s, "base64").toString("binary"),
  btoa: (s) => Buffer.from(s, "binary").toString("base64"),
  Element: MockElement,
  HTMLTextAreaElement: class {},
  window: { devicePixelRatio: 1, addEventListener() {} },
  document: { activeElement: null, addEventListener() {}, fonts: null },
  console,
  requestAnimationFrame: (fn) => {
    fn();
    return 1;
  },
  setTimeout: () => 1,
  clearTimeout: () => {},
  $: (sel, root) => (root ? root.query(sel) : dialog.query(sel)),
  $$: () => [],
  cssEscape: (v) => String(v),
  copyAttributes(src, dst) {
    for (const k of Array.from(dst.attrs.keys())) {
      if (!src.hasAttribute(k)) dst.removeAttribute(k);
    }
    for (const [k, v] of src.attrs.entries()) dst.setAttribute(k, v);
  },
  getHtml: async () => nextFrag,
  postJson: async () => ({ ok: true, json: {} }),
  sendJson: async () => ({ ok: true, json: {} }),
  onEvent() {},
  syncMeridianToolStations() {},
  switchCosmosToAgent: async () => true,
  syncOrbitPause() {},
  followOrbit() {},
  closeCreateMenu() {},
  closeOtherConsoles() {},
  focusComposerMessage() {},
  forwardMeridianBackdropClick() {},
};
vm.createContext(sandbox);
vm.runInContext(
  `(() => {\n${termSrc}\nglobalThis.__test = { getOrSeedScreen, drawTerminalCanvas, refreshTerminal, resolveTerminalCellColors, ANSI_PALETTE };\n})();`,
  sandbox,
);

// 1. SGR-7 inverse video (top / less / man header) must render Dark UI slate instead of glaring #dce2f2 white.
const screen = sandbox.__test.getOrSeedScreen("casey", "main");
screen.seeded = true;
screen.feedText("\x1b[7mPID\x1b[0m \x1b[47;30mUSR\x1b[0m \x1b[42;30mOK\x1b[0m \x1b[36;7mCY\x1b[0m");
fillRectCalls.length = 0;
fillTextCalls.length = 0;
sandbox.__test.drawTerminalCanvas();

const pidFills = fillRectCalls.filter((c) => c.x >= 12 && c.x < 12 + 3 * 7 && c.h === 19);
assert.equal(pidFills.length, 3, "SGR-7 inverse cells must paint background rects");
for (const f of pidFills) {
  assert.notEqual(f.fillStyle, "#dce2f2", "SGR-7 inverse must NOT paint glaring white #dce2f2");
  assert.notEqual(f.fillStyle, "#f5f7ff", "SGR-7 inverse must NOT paint pure white #f5f7ff");
  assert.equal(f.fillStyle, "#26262b", "SGR-7 inverse must paint --bg-active (#26262b) obsidian Dark UI highlight");
}
const pidChars = fillTextCalls.filter((c) => ["P", "I", "D"].includes(c.ch));
assert.equal(pidChars.length, 3);
for (const t of pidChars) {
  assert.equal(t.fillStyle, "#f5f7ff", "SGR-7 inverse ink must stay crisp bright white on Dark UI slate");
}

// 2. Explicit ANSI white bg + black fg (top/htop header variant) must also harmonize to neutral obsidian Dark UI.
const usrFills = fillRectCalls.filter((c) => c.x >= 12 + 4 * 7 && c.x < 12 + 7 * 7 && c.h === 19);
assert.equal(usrFills.length, 3);
for (const f of usrFills) {
  assert.equal(f.fillStyle, "#26262b", "ANSI 47;30 white header bar must harmonize to --bg-active (#26262b) obsidian Dark UI");
}

// 3. Explicit chromatic ANSI colors (green bg and cyan inverse) must stay faithful
//    to the muted KrewOS quiet-dark 16-color palette, and every foreground 1..=15 must meet WCAG AA (>= 4.5:1) on #111114.
const okFills = fillRectCalls.filter((c) => c.x >= 12 + 8 * 7 && c.x < 12 + 10 * 7 && c.h === 19);
assert.equal(okFills.length, 2);
for (const f of okFills) {
  assert.equal(f.fillStyle, "#62c99b", "explicit ANSI green background must use muted KrewOS emerald #62c99b");
}
const cyFills = fillRectCalls.filter((c) => c.x >= 12 + 11 * 7 && c.x < 12 + 13 * 7 && c.h === 19);
assert.equal(cyFills.length, 2);
for (const f of cyFills) {
  assert.equal(f.fillStyle, "#6ccad8", "explicit chromatic ANSI inverse must use muted KrewOS cyan #6ccad8");
}
const pal = sandbox.__test.ANSI_PALETTE;
assert.equal(pal[0], "#09090b", "ANSI black must match neutral --bg-recessed #09090b");
assert.equal(pal[3], "#dfba6f", "ANSI yellow must use warm KrewOS amber #dfba6f");
assert.equal(pal[5], "#bc8ee0", "ANSI magenta must use soft KrewOS amethyst #bc8ee0");
assert.equal(pal[8], "#7d8396", "ANSI bright black / dim metadata must use neutral readable slate #7d8396");
function hexRelLum(hex) {
  const n = parseInt(hex.slice(1), 16);
  const chan = (c) => {
    const s = c / 255;
    return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
  };
  return 0.2126 * chan((n >> 16) & 255) + 0.7152 * chan((n >> 8) & 255) + 0.0722 * chan(n & 255);
}
const canvasLum = hexRelLum("#111114");
for (let i = 1; i < 16; i += 1) {
  const lum = hexRelLum(pal[i]);
  const ratio = (Math.max(lum, canvasLum) + 0.05) / (Math.min(lum, canvasLum) + 0.05);
  assert.ok(ratio >= 4.5, `ANSI_PALETTE[${i}] (${pal[i]}) must meet WCAG AA >= 4.5:1 on #111114, got ${ratio.toFixed(2)}:1`);
}

// 4. refreshTerminal must patch [data-terminal-tabs-bar] in place while keeping the live viewport & canvas intact.
const viewportBefore = consoleEl.query("[data-terminal-viewport]");
const canvasBefore = consoleEl.query("[data-terminal-canvas]");
const ok = await sandbox.__test.refreshTerminal({ agent: "casey", tab: "tab-2" });
assert.equal(ok, true);
assert.equal(consoleEl.query("[data-terminal-viewport]"), viewportBefore, "viewport must never be replaced on refresh");
assert.equal(consoleEl.query("[data-terminal-canvas]"), canvasBefore, "canvas must never be replaced on refresh");
const updatedTabsBar = consoleEl.query("[data-terminal-tabs-bar]");
assert.ok(updatedTabsBar, "tabs bar must remain inside merged chrome after refresh");
assert.equal(updatedTabsBar.childNodes.length, 2, "refreshTerminal must preserve both tab groups and the '+' button inside [data-terminal-tabs-bar]");
assert.equal(updatedTabsBar.childNodes[0].getAttribute("data-terminal-tab-id"), "tab-2", "tabs bar must patch in place");
assert.ok(consoleEl.query("[data-terminal-tab-new]"), "'+' new-tab button must stay in live DOM after refresh");
assert.equal(
  sandbox.__test.getOrSeedScreen("casey", "tab-2").tailText(5),
  "~ $",
  "refreshTerminal must seed the initial prompt from the live [data-terminal-tab-group] buffer without pressing Enter",
);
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
        "terminal dark-UI inverse-video and tabs-bar refresh harness failed:\nstdout:\n{}\nstderr:\n{}",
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
            && !term_js.contains("event.key.toLowerCase() === \"j\""),
        "90_circles.js must own global Ctrl+J panel<->chat toggling while 96_terminal.js reserves Ctrl+` for Terminal"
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
fn events_source_reconnects_after_permanent_close_and_resyncs_terminal() {
    use std::path::PathBuf;
    use std::process::Command;

    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let script = r##"
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";

const eventsSrc = fs.readFileSync(path.join(process.cwd(), "src/js/30_events.js"), "utf8");
const termSrc = fs.readFileSync(path.join(process.cwd(), "src/js/96_terminal.js"), "utf8");

class MockEventSource {
  static CONNECTING = 0;
  static OPEN = 1;
  static CLOSED = 2;
  constructor(url) {
    this.url = url;
    this.readyState = MockEventSource.CONNECTING;
    this.closed = false;
    this.onopen = null;
    this.onerror = null;
    this.onmessage = null;
    createdSources.push(this);
  }
  close() {
    this.closed = true;
    this.readyState = MockEventSource.CLOSED;
  }
}

const createdSources = [];
const timers = [];
let nextTimerId = 1;
let refreshViewCalls = 0;
let terminalHtmlFetches = 0;

class MockElement {
  constructor(tag, attrs = {}, children = []) {
    this.tagName = tag.toUpperCase();
    this.attrs = new Map(Object.entries(attrs));
    this.childNodes = [];
    for (const c of children) this.append(c);
  }
  append(...nodes) {
    for (const n of nodes) {
      if (n && typeof n === "object") {
        if (n.parentNode && Array.isArray(n.parentNode.childNodes)) {
          const idx = n.parentNode.childNodes.indexOf(n);
          if (idx >= 0) n.parentNode.childNodes.splice(idx, 1);
        }
        n.parentNode = this;
      }
      this.childNodes.push(n);
    }
  }
  contains(target) {
    if (!target) return false;
    let cur = target;
    while (cur) {
      if (cur === this) return true;
      cur = cur.parentNode || null;
    }
    return false;
  }
  replaceChildren(...nodes) {
    for (const old of this.childNodes) {
      if (old && typeof old === "object" && old.parentNode === this) {
        old.parentNode = null;
      }
    }
    this.childNodes = [];
    this.append(...nodes);
  }
  getAttribute(name) {
    return this.attrs.has(name) ? String(this.attrs.get(name)) : null;
  }
  setAttribute(name, val) {
    this.attrs.set(name, String(val));
  }
  removeAttribute(name) {
    this.attrs.delete(name);
  }
  hasAttribute(name) {
    return this.attrs.has(name);
  }
  matches(sel) {
    const attrs = sel.match(/\[[^\]]+\]/g);
    if (!attrs || attrs.join("") !== sel) return false;
    for (const part of attrs) {
      const inner = part.slice(1, -1);
      const eq = inner.indexOf("=");
      if (eq < 0) {
        if (!this.hasAttribute(inner)) return false;
      } else {
        const key = inner.slice(0, eq);
        const val = inner.slice(eq + 1).replace(/^"|"$/g, "");
        if (this.getAttribute(key) !== val) return false;
      }
    }
    return true;
  }
  query(sel) {
    const parts = sel.split(",").map((s) => s.trim());
    const walk = (node) => {
      if (!node || typeof node !== "object") return null;
      for (const p of parts) {
        if (node.matches && node.matches(p)) return node;
      }
      for (const c of node.childNodes || []) {
        const hit = walk(c);
        if (hit) return hit;
      }
      return null;
    };
    return walk(this);
  }
}

const mockCtx = {
  font: "",
  fillStyle: "",
  strokeStyle: "",
  lineWidth: 1,
  globalAlpha: 1,
  textBaseline: "top",
  save() {},
  restore() {},
  scale() {},
  clearRect() {},
  measureText() { return { width: 7 }; },
  fillRect() {},
  fillText() {},
  strokeRect() {},
};

const canvas = new MockElement("canvas", { "data-terminal-canvas": "" });
canvas.width = 800;
canvas.height = 400;
canvas.getContext = () => mockCtx;

const viewport = new MockElement("div", { "data-terminal-viewport": "" }, [canvas]);
viewport.getBoundingClientRect = () => ({ width: 800, height: 400 });

const tabGroup = new MockElement("div", {
  "data-terminal-tab-group": "",
  "data-terminal-tab-agent": "morgan",
  "data-terminal-tab-id": "main",
  "data-terminal-tab-seq": "50",
  "data-terminal-tab-buffer": Buffer.from("\x1b[?2004h~ $ old\r\n~ $ ", "utf8").toString("base64"),
});
const chrome = new MockElement("div", { "data-terminal-chrome": "" }, [
  new MockElement("div", { "data-terminal-tabs-bar": "" }, [tabGroup]),
]);
const drawer = new MockElement("aside", { "data-terminal-drawer": "" });
const fallback = new MockElement("pre", { "data-terminal-screen-fallback": "" });

const consoleEl = new MockElement(
  "div",
  {
    "data-terminal-console": "",
    "data-terminal-agent": "morgan",
    "data-terminal-hue": "20",
    "data-terminal-active-tab": "main",
    "data-terminal-api-path": "/api/agents/morgan/terminal",
    "data-terminal-active-item-path": "/api/agents/morgan/terminal/tabs/main",
  },
  [chrome, viewport, drawer, fallback],
);

const dialog = new MockElement("dialog", {
  "data-terminal-dialog": "",
  "data-terminal-ui-path": "/ui/terminal",
});
dialog.open = true;
dialog.append(consoleEl);

const rootEl = new MockElement("main", {
  "data-cosmos": "",
  "data-runtime-events-sse": "/api/events",
  "data-event-cursor": "42",
});

const sandbox = {
  Map,
  Set,
  WeakSet,
  Array,
  Object,
  Math,
  Number,
  String,
  Boolean,
  URLSearchParams,
  Buffer,
  Uint8Array,
  TextDecoder,
  TextEncoder,
  atob: (s) => Buffer.from(s, "base64").toString("binary"),
  btoa: (s) => Buffer.from(s, "binary").toString("base64"),
  Element: MockElement,
  HTMLTextAreaElement: class {},
  EventSource: MockEventSource,
  window: {
    EventSource: MockEventSource,
    devicePixelRatio: 1,
    addEventListener() {},
  },
  document: {
    activeElement: null,
    hidden: false,
    addEventListener() {},
    fonts: null,
  },
  console,
  requestAnimationFrame: (fn) => { fn(); return 1; },
  setTimeout: (fn, delay) => {
    const id = nextTimerId++;
    timers.push({ id, fn, delay, cleared: false });
    return id;
  },
  clearTimeout: (id) => {
    const t = timers.find((x) => x.id === id);
    if (t) t.cleared = true;
  },
  cosmosRoot: () => rootEl,
  cosmosData: (attr) => rootEl.getAttribute(attr) || "",
  refreshView: () => { refreshViewCalls += 1; },
  $: (sel, root) => (root ? root.query(sel) : dialog.query(sel)),
  $$: () => [],
  cssEscape: (v) => String(v),
  copyAttributes(src, dst) {
    for (const key of Array.from(dst.attrs.keys())) {
      if (!src.hasAttribute(key)) dst.removeAttribute(key);
    }
    for (const [k, v] of src.attrs.entries()) dst.setAttribute(k, v);
  },
  getHtml: async () => {
    terminalHtmlFetches += 1;
    const nextGroup = new MockElement("div", {
      "data-terminal-tab-group": "",
      "data-terminal-tab-agent": "morgan",
      "data-terminal-tab-id": "main",
      "data-terminal-tab-seq": "2",
      "data-terminal-tab-buffer": Buffer.from("\x1b[?2004h~ $ ", "utf8").toString("base64"),
    });
    return new MockElement("div", {}, [
      new MockElement(
        "div",
        {
          "data-terminal-console": "",
          "data-terminal-agent": "morgan",
          "data-terminal-hue": "20",
          "data-terminal-active-tab": "main",
          "data-terminal-api-path": "/api/agents/morgan/terminal",
          "data-terminal-active-item-path": "/api/agents/morgan/terminal/tabs/main",
        },
        [
          new MockElement("div", { "data-terminal-chrome": "" }, [
            new MockElement("div", { "data-terminal-tabs-bar": "" }, [nextGroup]),
          ]),
          new MockElement("aside", { "data-terminal-drawer": "" }),
          new MockElement("pre", { "data-terminal-screen-fallback": "" }),
        ],
      ),
    ]);
  },
  getJson: async () => ({ ok: true, json: {} }),
  postJson: async () => ({ ok: true, json: {} }),
  sendJson: async () => ({ ok: true, json: {} }),
  syncMeridianToolStations() {},
  switchCosmosToAgent: async () => true,
  syncOrbitPause() {},
  closeCreateMenu() {},
  closeOtherConsoles() {},
  focusComposerMessage() {},
  forwardMeridianBackdropClick() {},
};
vm.createContext(sandbox);
vm.runInContext(
  `(() => {\n${eventsSrc}\n${termSrc}\nwireTerminal();\nconnectEvents();\nglobalThis.__test = { getOrSeedScreen, terminalScreens };\n})();`,
  sandbox,
);

assert.equal(createdSources.length, 1, "initial connectEvents must open one EventSource");
const first = createdSources[0];
first.readyState = MockEventSource.OPEN;
first.onopen();

// Pre-restart terminal screen cached with seq=50.
const preRestart = sandbox.__test.getOrSeedScreen("morgan", "main");
assert.equal(preRestart.seq, 50);
assert.equal(preRestart.tailText(5), "~ $ old\n~ $");

// Simulate container restart: nginx returns 502 Bad Gateway -> browser transitions EventSource
// permanently to CLOSED (readyState === 2) and invokes onerror.
first.readyState = MockEventSource.CLOSED;
first.onerror();

const pendingReconnect = timers.filter((t) => !t.cleared);
assert.ok(
  pendingReconnect.length >= 1,
  "30_events.js must schedule a reconnect timer when EventSource transitions permanently to CLOSED (e.g. HTTP 502 on container restart)",
);

// Fire reconnect timer -> must open a fresh EventSource.
for (const t of pendingReconnect) {
  t.cleared = true;
  t.fn();
}
assert.equal(createdSources.length, 2, "reconnect timer must construct a new EventSource");

const second = createdSources[1];
second.readyState = MockEventSource.OPEN;
second.onopen();
await new Promise((r) => setImmediate(r));

assert.equal(refreshViewCalls, 1, "reconnecting EventSource must refreshView()");
assert.equal(
  terminalHtmlFetches,
  1,
  "reconnecting EventSource while terminal dialog is open must refresh the terminal console",
);
const postRestart = sandbox.__test.getOrSeedScreen("morgan", "main");
assert.equal(
  postRestart.tailText(5),
  "~ $",
  "stale pre-restart seq=50 screen must be cleared on SSE reconnect so post-restart seq=2 prompt renders immediately",
);
assert.equal(postRestart.seq, 2);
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
        "EventSource reconnect + terminal resync harness failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn terminal_recovers_prompt_when_initial_fragment_buffer_is_empty() {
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
    for (const c of children) this.append(c);
  }
  append(...nodes) {
    for (const n of nodes) {
      if (n && typeof n === "object") {
        if (n.parentNode && Array.isArray(n.parentNode.childNodes)) {
          const idx = n.parentNode.childNodes.indexOf(n);
          if (idx >= 0) n.parentNode.childNodes.splice(idx, 1);
        }
        n.parentNode = this;
      }
      this.childNodes.push(n);
    }
  }
  contains(target) {
    if (!target) return false;
    let cur = target;
    while (cur) {
      if (cur === this) return true;
      cur = cur.parentNode || null;
    }
    return false;
  }
  replaceChildren(...nodes) {
    for (const old of this.childNodes) {
      if (old && typeof old === "object" && old.parentNode === this) {
        old.parentNode = null;
      }
    }
    this.childNodes = [];
    this.append(...nodes);
  }
  getAttribute(name) {
    return this.attrs.has(name) ? String(this.attrs.get(name)) : null;
  }
  setAttribute(name, val) {
    this.attrs.set(name, String(val));
  }
  removeAttribute(name) {
    this.attrs.delete(name);
  }
  hasAttribute(name) {
    return this.attrs.has(name);
  }
  matches(sel) {
    const attrs = sel.match(/\[[^\]]+\]/g);
    if (!attrs || attrs.join("") !== sel) return false;
    for (const part of attrs) {
      const inner = part.slice(1, -1);
      const eq = inner.indexOf("=");
      if (eq < 0) {
        if (!this.hasAttribute(inner)) return false;
      } else {
        const key = inner.slice(0, eq);
        const val = inner.slice(eq + 1).replace(/^"|"$/g, "");
        if (this.getAttribute(key) !== val) return false;
      }
    }
    return true;
  }
  query(sel) {
    const parts = sel.split(",").map((s) => s.trim());
    const walk = (node) => {
      if (!node || typeof node !== "object") return null;
      for (const p of parts) {
        if (node.matches && node.matches(p)) return node;
      }
      for (const c of node.childNodes || []) {
        const hit = walk(c);
        if (hit) return hit;
      }
      return null;
    };
    return walk(this);
  }
}

const mockCtx = {
  font: "",
  fillStyle: "",
  strokeStyle: "",
  lineWidth: 1,
  globalAlpha: 1,
  textBaseline: "top",
  save() {},
  restore() {},
  scale() {},
  clearRect() {},
  measureText() { return { width: 7 }; },
  fillRect() {},
  fillText() {},
  strokeRect() {},
};

const canvas = new MockElement("canvas", { "data-terminal-canvas": "" });
canvas.width = 800;
canvas.height = 400;
canvas.getContext = () => mockCtx;

// Viewport yields exactly 100x30 cells initially (padX=12, padY=10, cellW=7, cellH=19)
// so case 2 can test no-resize empty-buffer fallback separately from case 1's resize PATCH.
let viewportSize = { width: 1200, height: 600 };
const viewport = new MockElement("div", { "data-terminal-viewport": "" }, [canvas]);
viewport.getBoundingClientRect = () => viewportSize;

const chrome = new MockElement("div", { "data-terminal-chrome": "" }, [
  new MockElement("div", { "data-terminal-tabs-bar": "" }),
]);
const drawer = new MockElement("aside", { "data-terminal-drawer": "" });
const fallback = new MockElement("pre", { "data-terminal-screen-fallback": "" });

const consoleEl = new MockElement(
  "div",
  {
    "data-terminal-console": "",
    "data-terminal-agent": "morgan",
    "data-terminal-hue": "20",
    "data-terminal-active-tab": "main",
    "data-terminal-api-path": "/api/agents/morgan/terminal",
    "data-terminal-active-item-path": "/api/agents/morgan/terminal/tabs/main",
  },
  [chrome, viewport, drawer, fallback],
);

const dialog = new MockElement("dialog", {
  "data-terminal-dialog": "",
  "data-terminal-ui-path": "/ui/terminal",
});
dialog.open = true;
dialog.append(consoleEl);

const timers = [];
let nextTimerId = 1;
let sseHandler = null;
let getJsonCalls = 0;
let patchCalls = 0;
let nextEmptyFragmentAgent = "morgan";
let snapshotJsonResponse = {
  agent_id: "quinn",
  enabled: true,
  tabs: [
    {
      id: "main",
      running: true,
      seq: 200,
      buffer_b64: Buffer.from("\x1b[?2004h~ $ ", "utf8").toString("base64"),
    },
  ],
};

const sandbox = {
  Map,
  Set,
  WeakSet,
  Array,
  Object,
  Math,
  Number,
  String,
  Boolean,
  URLSearchParams,
  Buffer,
  Uint8Array,
  TextDecoder,
  TextEncoder,
  atob: (s) => Buffer.from(s, "base64").toString("binary"),
  btoa: (s) => Buffer.from(s, "binary").toString("base64"),
  Element: MockElement,
  HTMLTextAreaElement: class {},
  window: { devicePixelRatio: 1, addEventListener() {} },
  document: { activeElement: null, addEventListener() {}, fonts: null },
  console,
  requestAnimationFrame: (fn) => { fn(); return 1; },
  setTimeout: (fn, delay) => {
    const id = nextTimerId++;
    timers.push({ id, fn, delay, cleared: false });
    return id;
  },
  clearTimeout: (id) => {
    const t = timers.find((x) => x.id === id);
    if (t) t.cleared = true;
  },
  $: (sel, root) => (root ? root.query(sel) : dialog.query(sel)),
  $$: () => [],
  cssEscape: (v) => String(v),
  copyAttributes(src, dst) {
    for (const key of Array.from(dst.attrs.keys())) {
      if (!src.hasAttribute(key)) dst.removeAttribute(key);
    }
    for (const [k, v] of src.attrs.entries()) dst.setAttribute(k, v);
  },
  getHtml: async () => {
    const ag = nextEmptyFragmentAgent;
    const nextGroup = new MockElement("div", {
      "data-terminal-tab-group": "",
      "data-terminal-tab-agent": ag,
      "data-terminal-tab-id": "main",
      "data-terminal-tab-seq": "100",
      "data-terminal-tab-buffer": "",
    });
    return new MockElement("div", {}, [
      new MockElement(
        "div",
        {
          "data-terminal-console": "",
          "data-terminal-agent": ag,
          "data-terminal-hue": "20",
          "data-terminal-active-tab": "main",
          "data-terminal-api-path": `/api/agents/${ag}/terminal`,
          "data-terminal-active-item-path": `/api/agents/${ag}/terminal/tabs/main`,
        },
        [
          new MockElement("div", { "data-terminal-chrome": "" }, [
            new MockElement("div", { "data-terminal-tabs-bar": "" }, [nextGroup]),
          ]),
          new MockElement("aside", { "data-terminal-drawer": "" }),
          new MockElement("pre", { "data-terminal-screen-fallback": "" }),
        ],
      ),
    ]);
  },
  sendJson: async (method) => {
    if (method === "PATCH") {
      patchCalls += 1;
      return {
        ok: true,
        status: 200,
        json: {
          id: "main",
          running: true,
          seq: 101,
          buffer_b64: Buffer.from("\x1b[?2004h~ $ ", "utf8").toString("base64"),
        },
      };
    }
    return { ok: true, status: 200, json: {} };
  },
  getJson: async () => {
    getJsonCalls += 1;
    return { ok: true, status: 200, json: snapshotJsonResponse };
  },
  postJson: async () => ({ ok: true, status: 200, json: {} }),
  onEvent(name, fn) {
    if (name === "terminal.updated") sseHandler = fn;
  },
  syncMeridianToolStations() {},
  switchCosmosToAgent: async () => true,
  syncOrbitPause() {},
  closeCreateMenu() {},
  closeOtherConsoles() {},
  focusComposerMessage() {},
  forwardMeridianBackdropClick() {},
};
vm.createContext(sandbox);
vm.runInContext(
  `(() => {\n${termSrc}\nwireTerminal();\nglobalThis.__test = { getOrSeedScreen, refreshTerminal };\n})();`,
  sandbox,
);

// Case 1: Initial /ui/terminal returned empty buffer_b64, then resize PATCH returns the prompt.
nextEmptyFragmentAgent = "morgan";
await sandbox.__test.refreshTerminal({ agent: "morgan", tab: "main" });
// Fire the 80ms resize PATCH timer.
const patchTimers = timers.filter((t) => !t.cleared && t.delay === 80);
assert.equal(patchTimers.length, 1, "expected resize PATCH timer");
patchTimers[0].cleared = true;
await patchTimers[0].fn();
await new Promise((r) => setImmediate(r));
assert.equal(patchCalls, 1);
assert.equal(
  sandbox.__test.getOrSeedScreen("morgan", "main").tailText(5),
  "~ $",
  "resize PATCH response must seed the prompt into an initially empty terminal screen",
);

// Case 2: No resize needed (viewport matches default 100x30) and initial /ui/terminal has empty
// buffer_b64; bounded fallback getJson resync must recover the prompt without pressing Enter.
viewportSize = { width: 100 * 7 + 24, height: 30 * 19 + 20 };
nextEmptyFragmentAgent = "quinn";
await sandbox.__test.refreshTerminal({ agent: "quinn", tab: "main" });
const fallbackTimers = timers.filter((t) => !t.cleared);
assert.ok(
  fallbackTimers.length >= 1,
  "empty initial buffer_b64 must schedule a bounded fallback resync timer",
);
for (const t of fallbackTimers) {
  t.cleared = true;
  await t.fn();
}
await new Promise((r) => setImmediate(r));
assert.equal(getJsonCalls, 1, "fallback resync must fetch /api/agents/:id/terminal once");
assert.equal(
  sandbox.__test.getOrSeedScreen("quinn", "main").tailText(5),
  "~ $",
  "fallback resync must render the initial prompt without pressing Enter",
);

// Case 3: If live SSE pty_output arrives before the fallback timer fires, the fallback timer is
// cancelled and makes zero extra getJson requests.
getJsonCalls = 0;
nextEmptyFragmentAgent = "casey";
await sandbox.__test.refreshTerminal({ agent: "casey", tab: "main" });
sseHandler({
  agent_id: "casey",
  status: "pty_output",
  tab_id: "main",
  seq: 301,
  chunk_b64: Buffer.from("\x1b[?2004h~ $ ", "utf8").toString("base64"),
});
for (const t of timers.filter((x) => !x.cleared)) {
  t.cleared = true;
  await t.fn();
}
await new Promise((r) => setImmediate(r));
assert.equal(getJsonCalls, 0, "live SSE pty_output must cancel any pending empty-screen fallback poll");
assert.equal(sandbox.__test.getOrSeedScreen("casey", "main").tailText(5), "~ $");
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
        "empty initial buffer recovery harness failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn terminal_drag_selection_autoscrolls_across_pages_and_copies_full_buffer_range() {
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
    for (const c of children) this.append(c);
  }
  append(...nodes) {
    for (const n of nodes) {
      if (n && typeof n === "object") {
        n.parentNode = this;
      }
      this.childNodes.push(n);
    }
  }
  contains(target) {
    let cur = target;
    while (cur) {
      if (cur === this) return true;
      cur = cur.parentNode || null;
    }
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
  getAttribute(name) {
    return this.attrs.has(name) ? String(this.attrs.get(name)) : null;
  }
  setAttribute(name, val) {
    this.attrs.set(name, String(val));
  }
  removeAttribute(name) {
    this.attrs.delete(name);
  }
  hasAttribute(name) {
    return this.attrs.has(name);
  }
  matches(sel) {
    const attrs = sel.match(/\[[^\]]+\]/g);
    if (!attrs || attrs.join("") !== sel) return false;
    for (const part of attrs) {
      const inner = part.slice(1, -1);
      const eq = inner.indexOf("=");
      if (eq < 0) {
        if (!this.hasAttribute(inner)) return false;
      } else {
        const key = inner.slice(0, eq);
        const val = inner.slice(eq + 1).replace(/^"|"$/g, "");
        if (this.getAttribute(key) !== val) return false;
      }
    }
    return true;
  }
  query(sel) {
    const parts = sel.split(",").map((s) => s.trim());
    const walk = (node) => {
      if (!node || typeof node !== "object") return null;
      for (const p of parts) {
        if (node.matches && node.matches(p)) return node;
      }
      for (const c of node.childNodes || []) {
        const hit = walk(c);
        if (hit) return hit;
      }
      return null;
    };
    return walk(this);
  }
}

class MockTextArea extends MockElement {
  constructor(attrs) {
    super("textarea", attrs);
    this.value = "";
  }
  focus() {
    sandbox.document.activeElement = this;
  }
}

const fillRectCalls = [];
const mockCtx = {
  font: "",
  fillStyle: "",
  strokeStyle: "",
  lineWidth: 1,
  globalAlpha: 1,
  textBaseline: "top",
  save() {},
  restore() {},
  scale() {},
  clearRect() {},
  measureText() {
    return { width: 7 };
  },
  fillRect(x, y, w, h) {
    fillRectCalls.push({ fillStyle: this.fillStyle, x, y, w, h });
  },
  fillText() {},
  strokeRect() {},
};

// Canvas rect: top=50, left=20, width=724 (100 cols * 7 + 24), height=210 (10 rows * 19 + 20)
// padX=12, padY=10 -> contentTop=60, contentBottom=250, rect.bottom=260.
const canvasRect = { left: 20, top: 50, width: 724, height: 210, right: 744, bottom: 260 };
const canvas = new MockElement("canvas", { "data-terminal-canvas": "" });
canvas.width = 724;
canvas.height = 210;
canvas.getContext = () => mockCtx;
canvas.getBoundingClientRect = () => canvasRect;

const keySink = new MockTextArea({ "data-terminal-key-sink": "" });
const viewport = new MockElement("div", { "data-terminal-viewport": "" }, [canvas, keySink]);
viewport.getBoundingClientRect = () => canvasRect;

const consoleEl = new MockElement(
  "div",
  {
    "data-terminal-console": "",
    "data-terminal-agent": "helios",
    "data-terminal-hue": "200",
    "data-terminal-active-tab": "main",
    "data-terminal-active-input-path": "/api/agents/helios/terminal/tabs/main/input",
  },
  [viewport],
);
const dialog = new MockElement("dialog", { "data-terminal-dialog": "" }, [consoleEl]);
dialog.open = true;
dialog.close = () => {
  dialog.open = false;
};

const docListeners = new Map();
const winListeners = new Map();
const intervals = new Map();
let nextIntervalId = 1;
let fakeNowMs = 1000;
const copiedTexts = [];
let sseHandler = null;

function addMapListener(map, type, fn) {
  if (!map.has(type)) map.set(type, []);
  map.get(type).push(fn);
}

function emitDoc(type, event) {
  for (const fn of docListeners.get(type) || []) {
    fn(event);
  }
}

async function emitDocAsync(type, event) {
  for (const fn of docListeners.get(type) || []) {
    await fn(event);
  }
}

function emitWin(type, event) {
  for (const fn of winListeners.get(type) || []) {
    fn(event);
  }
}

function activeIntervals() {
  return Array.from(intervals.values());
}

function tickIntervals(stepMs, count = 1) {
  for (let i = 0; i < count; i += 1) {
    fakeNowMs += stepMs;
    for (const entry of Array.from(intervals.values())) {
      if (intervals.has(entry.id)) {
        entry.fn();
      }
    }
  }
}

const sandbox = {
  Map,
  Set,
  WeakSet,
  Array,
  Object,
  Math,
  Number,
  String,
  Boolean,
  Date,
  URLSearchParams,
  Buffer,
  Uint8Array,
  TextDecoder,
  TextEncoder,
  atob: (s) => Buffer.from(s, "base64").toString("binary"),
  btoa: (s) => Buffer.from(s, "binary").toString("base64"),
  Element: MockElement,
  HTMLTextAreaElement: MockTextArea,
  performance: { now: () => fakeNowMs },
  console,
  requestAnimationFrame: (fn) => {
    fn();
    return 1;
  },
  setTimeout: () => 1,
  clearTimeout: () => {},
  setInterval: (fn, delay) => {
    const id = nextIntervalId++;
    intervals.set(id, { id, fn, delay });
    return id;
  },
  clearInterval: (id) => {
    intervals.delete(id);
  },
  navigator: {
    clipboard: {
      writeText: async (text) => {
        copiedTexts.push(text);
      },
    },
  },
  window: {
    devicePixelRatio: 1,
    addEventListener(type, fn) {
      addMapListener(winListeners, type, fn);
    },
    getSelection() {
      return { isCollapsed: true, toString: () => "" };
    },
  },
  document: {
    activeElement: keySink,
    addEventListener(type, fn) {
      addMapListener(docListeners, type, fn);
    },
    fonts: null,
  },
  $: (sel, root) => (root ? root.query(sel) : dialog.query(sel)),
  $$: () => [],
  cssEscape: (v) => String(v),
  postJson: async () => ({ ok: true, json: {} }),
  sendJson: async () => ({ ok: true, json: {} }),
  onEvent(name, fn) {
    if (name === "terminal.updated") sseHandler = fn;
  },
  syncOrbitPause() {},
  focusComposerMessage() {},
};

vm.createContext(sandbox);
vm.runInContext(
  `(() => {\n${termSrc}\nwireTerminal();\nglobalThis.__test = { getOrSeedScreen, selectedTerminalText, drawTerminalCanvas, closeTerminalModal, sendPtyInput };\n})();`,
  sandbox,
);

// Build a 10-row screen with 40 numbered lines (LINE-01 through LINE-40):
// scrollback has 30 lines, grid has 10 lines -> total 40 lines, maxOffset = 30.
const screen = sandbox.__test.getOrSeedScreen("helios", "main");
screen.seeded = true;
screen.resize(100, 10);
const allExpected = [];
for (let i = 1; i <= 40; i += 1) {
  const label = `LINE-${String(i).padStart(2, "0")} payload-word-${i}`;
  allExpected.push(label);
  screen.feedText(i < 40 ? `${label}\r\n` : label);
}
assert.equal(screen.allLines().length, 40);
assert.equal(screen.scrollOffset, 0);

// Scroll up to the middle of the file: scrollOffset = 20 -> visible rows are LINE-11..LINE-20.
screen.scrollOffset = 20;
assert.equal(
  screen.visibleRows()[0].slice(0, 7).map((c) => c.ch).join(""),
  "LINE-11",
);

// 1. Drag DOWN past the bottom edge of the terminal from middle of page (visible row 4 = LINE-15, col 0)
//    all the way to the end of the file (LINE-40), without moving the mouse further once below bottom edge.
const row4Y = canvasRect.top + 10 + 4 * 19 + 5; // inside visible row 4 (LINE-15)
const col0X = canvasRect.left + 12 + 2;          // col 0
emitDoc("mousedown", {
  button: 0,
  target: canvas,
  clientX: col0X,
  clientY: row4Y,
  preventDefault() {},
});

// Move mouse below contentBottom (250) into bottom padding / outside viewport (clientY = 272 -> overshoot ~23px).
emitWin("mousemove", {
  buttons: 1,
  clientX: col0X + 14, // col 2 horizontally, yet below bottom edge must still cover full end of last line
  clientY: 272,
});
assert.ok(
  activeIntervals().length === 1,
  "dragging below the bottom edge while scrolled up must start an auto-scroll interval",
);

// Hold mouse still below the bottom edge and let auto-scroll advance all the way to the bottom.
const offsetBefore = screen.scrollOffset;
tickIntervals(16, 10);
assert.ok(
  screen.scrollOffset < offsetBefore,
  `auto-scroll must decrease scrollOffset while mouse stays below bottom edge (before=${offsetBefore}, after=${screen.scrollOffset})`,
);

// Keep holding until bottom (scrollOffset === 0); interval must auto-stop at boundary.
tickIntervals(16, 100);
assert.equal(screen.scrollOffset, 0, "auto-scroll down must reach scrollOffset === 0 (end of file)");
assert.equal(
  activeIntervals().length,
  0,
  "auto-scroll interval must stop automatically once bottom of scrollback is reached",
);

// Release mouse button.
emitWin("mouseup", { button: 0 });
assert.equal(activeIntervals().length, 0);

// Selection must span the FULL multi-page buffer range from LINE-15 through LINE-40 (26 lines!),
// not just the 10 currently visible rows, and must include the full final line regardless of mouse X.
const copiedDown = sandbox.__test.selectedTerminalText(screen);
const expectedDown = allExpected.slice(14, 40).join("\n");
assert.equal(
  copiedDown,
  expectedDown,
  "selectedTerminalText must copy all 26 lines across pages from LINE-15 through full LINE-40",
);

// Pressing Ctrl+C copies the full multi-page selection to clipboard.
let copyPrevented = false;
await emitDocAsync("keydown", {
  key: "c",
  ctrlKey: true,
  altKey: false,
  shiftKey: false,
  metaKey: false,
  defaultPrevented: false,
  isComposing: false,
  keyCode: 67,
  preventDefault() {
    copyPrevented = true;
  },
  getModifierState: () => false,
});
assert.equal(copyPrevented, true);
assert.equal(copiedTexts.length, 1);
assert.equal(copiedTexts[0], expectedDown);

// 2. Drag UP past the top edge from the bottom (scrollOffset = 0, visible row 5 = LINE-36, col 6)
//    all the way into older scrollback (top of buffer = LINE-01).
const row5Y = canvasRect.top + 10 + 5 * 19 + 5; // LINE-36
const col6X = canvasRect.left + 12 + 6 * 7 + 2; // col 6 ('6' of LINE-36)
emitDoc("mousedown", {
  button: 0,
  target: canvas,
  clientX: col6X,
  clientY: row5Y,
  preventDefault() {},
});
// Move slightly above contentTop (60) -> clientY = 55 (small overshoot)
emitWin("mousemove", { buttons: 1, clientX: col6X, clientY: 55 });
assert.equal(activeIntervals().length, 1, "dragging above top edge must start auto-scroll up");
tickIntervals(16, 20);
const gentleDelta = screen.scrollOffset;
assert.ok(gentleDelta > 0, "small overshoot above top edge must scroll up into scrollback");

// Pull further above top edge (clientY = 5 -> large overshoot) -> must scroll faster than gentle overshoot.
const offsetBeforeFast = screen.scrollOffset;
emitWin("mousemove", { buttons: 1, clientX: col6X, clientY: 5 });
tickIntervals(16, 10);
const fastDelta = screen.scrollOffset - offsetBeforeFast;
assert.ok(
  fastDelta > gentleDelta / 2,
  `larger overshoot should scroll faster (fastDelta=${fastDelta}, gentleDelta=${gentleDelta})`,
);

// Move mouse back INSIDE the viewport (visible row 2) -> auto-scroll must stop immediately!
const insideRow2Y = canvasRect.top + 10 + 2 * 19 + 5;
emitWin("mousemove", { buttons: 1, clientX: col0X, clientY: insideRow2Y });
assert.equal(
  activeIntervals().length,
  0,
  "moving pointer back inside the terminal viewport must immediately stop auto-scroll",
);
const pausedOffset = screen.scrollOffset;
tickIntervals(16, 15);
assert.equal(screen.scrollOffset, pausedOffset, "viewport must stay stationary once pointer returns inside");

// Drag back above top edge until we hit maxScrollOffset (30 -> LINE-01).
emitWin("mousemove", { buttons: 1, clientX: col6X, clientY: 10 });
tickIntervals(16, 100);
assert.equal(screen.scrollOffset, 30, "auto-scroll up must reach top of scrollback (maxScrollOffset)");
assert.equal(activeIntervals().length, 0, "auto-scroll up must stop automatically at top boundary");
emitWin("mouseup", { button: 0 });

const copiedUp = sandbox.__test.selectedTerminalText(screen);
const expectedUpLines = allExpected.slice(0, 35).concat(["LINE-36"]);
assert.equal(
  copiedUp,
  expectedUpLines.join("\n"),
  "dragging up past top edge must select from col 0 of LINE-01 through drag origin (LINE-36 col 6)",
);

// 3. Visual highlight stays anchored to buffer lines when scrolling via mouse wheel after selection!
// Currently scrolled to top (LINE-01..LINE-10, all selected). Scroll down to bottom (LINE-31..LINE-40):
// Only LINE-31..LINE-36 (visible rows 0..5) should be highlighted, NOT rows 6..9 (LINE-37..LINE-40).
screen.scrollOffset = 0;
fillRectCalls.length = 0;
sandbox.__test.drawTerminalCanvas();
const selRects = fillRectCalls.filter((r) => String(r.fillStyle).startsWith("hsla("));
assert.ok(selRects.length > 0, "selected cells on visible rows 0..5 must be highlighted");
const maxHighlightedY = Math.max(...selRects.map((r) => r.y));
const row5TopY = 10 + 5 * 19;
assert.equal(
  maxHighlightedY,
  row5TopY,
  "buffer-anchored selection must highlight only up to LINE-36 (visible row 5), never bleeding onto LINE-37..40",
);

// 4. Mouse wheel while holding drag extends selection live to the new buffer line.
screen.scrollOffset = 20; // visible: LINE-11..LINE-20
emitDoc("mousedown", {
  button: 0,
  target: canvas,
  clientX: col0X,
  clientY: canvasRect.top + 10 + 0 * 19 + 5, // LINE-11
  preventDefault() {},
});
emitWin("mousemove", {
  buttons: 1,
  clientX: col6X,
  clientY: canvasRect.top + 10 + 2 * 19 + 5, // LINE-13
});
emitDoc("wheel", { target: canvas, deltaY: 120 }); // scroll down 3 lines -> scrollOffset = 17, row 2 is now LINE-16
emitWin("mouseup", { button: 0 });
assert.equal(
  sandbox.__test.selectedTerminalText(screen),
  allExpected.slice(10, 15).concat(["LINE-16"]).join("\n"),
  "wheel scrolling during an active drag must extend selection across scrolled lines",
);

// 5. Window blur and missing primary button (buttons === 0) and modal close cleanly cancel auto-scroll.
screen.scrollOffset = 20;
emitDoc("mousedown", { button: 0, target: canvas, clientX: col0X, clientY: row4Y, preventDefault() {} });
emitWin("mousemove", { buttons: 1, clientX: col0X, clientY: 280 });
assert.equal(activeIntervals().length, 1);
emitWin("blur", {});
assert.equal(activeIntervals().length, 0, "window blur must stop drag auto-scroll");

emitDoc("mousedown", { button: 0, target: canvas, clientX: col0X, clientY: row4Y, preventDefault() {} });
emitWin("mousemove", { buttons: 1, clientX: col0X, clientY: 280 });
assert.equal(activeIntervals().length, 1);
emitWin("mousemove", { buttons: 0, clientX: col0X, clientY: 280 });
assert.equal(activeIntervals().length, 0, "mousemove with buttons === 0 must cancel stale drag");

emitDoc("mousedown", { button: 0, target: canvas, clientX: col0X, clientY: row4Y, preventDefault() {} });
emitWin("mousemove", { buttons: 1, clientX: col0X, clientY: 280 });
assert.equal(activeIntervals().length, 1);
sandbox.__test.closeTerminalModal(false);
assert.equal(activeIntervals().length, 0, "closing terminal modal must stop drag auto-scroll");
dialog.open = true;

// 6. Incoming PTY output while scrolled up preserves scrolled viewport, and typing snaps back to bottom.
screen.scrollOffset = 15; // visible starts at LINE-16
const topBeforeOutput = screen.visibleRows()[0].slice(0, 7).map((c) => c.ch).join("");
assert.equal(topBeforeOutput, "LINE-16");
sseHandler({
  agent_id: "helios",
  status: "pty_output",
  tab_id: "main",
  seq: 100,
  chunk_b64: Buffer.from("\r\nLINE-41 extra", "utf8").toString("base64"),
});
assert.equal(
  screen.visibleRows()[0].slice(0, 7).map((c) => c.ch).join(""),
  "LINE-16",
  "incoming pty_output while scrolled up must keep the same lines anchored in view",
);
await sandbox.__test.sendPtyInput("a");
assert.equal(screen.scrollOffset, 0, "typing keyboard input must snap scrollOffset back to 0");

// 7. Double-click word selection stays anchored to its buffer line across wheel scroll.
// Note: Case 6 appended LINE-41 (41 total lines), so scrollOffset = 21 shows LINE-11 at row 0.
screen.scrollOffset = 21; // visible row 0 = LINE-11
emitDoc("dblclick", {
  target: canvas,
  clientX: canvasRect.left + 12 + 10 * 7 + 2, // inside "payload-word-11" on LINE-11
  clientY: canvasRect.top + 10 + 0 * 19 + 5,
});
assert.equal(sandbox.__test.selectedTerminalText(screen), "payload-word-11");
screen.scrollOffset = 0; // scroll away to bottom
assert.equal(
  sandbox.__test.selectedTerminalText(screen),
  "payload-word-11",
  "double-click selection must remain anchored to LINE-11 even after scrolling away",
);

// 8. Selection remains anchored to exact text even when older scrollback lines are evicted (scrollbackTrimmed).
const prevMax = screen.maxScrollback;
screen.maxScrollback = 31; // currently scrollback has 31 lines (41 total - 10 grid)
screen.feedText("\r\nLINE-42\r\nLINE-43"); // evicts LINE-01 and LINE-02 from scrollback
assert.equal(screen.scrollbackTrimmed, 2);
assert.equal(
  sandbox.__test.selectedTerminalText(screen),
  "payload-word-11",
  "selection must remain anchored to LINE-11 after scrollback eviction shifts array indices",
);
screen.maxScrollback = prevMax;

// 9. Alt screen (e.g. vim/less) never starts auto-scroll.
screen.feedText("\x1b[?1049hALT-SCREEN-LINE-1\r\nALT-SCREEN-LINE-2");
assert.equal(screen.useAlt, true);
assert.equal(screen.scrollOffset, 0);
emitDoc("mousedown", { button: 0, target: canvas, clientX: col0X, clientY: canvasRect.top + 15, preventDefault() {} });
emitWin("mousemove", { buttons: 1, clientX: col0X, clientY: 280 });
assert.equal(activeIntervals().length, 0, "alt screen has no scrollback and must not spin auto-scroll timer");
emitWin("mouseup", { button: 0 });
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
        "terminal drag-selection auto-scroll harness failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn terminal_keyboard_protocol_negotiation_and_modified_enter_sequences() {
    use std::path::PathBuf;
    use std::process::Command;

    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let script = r#"
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";

const termSrc = fs.readFileSync(path.join(process.cwd(), "src/js/96_terminal.js"), "utf8");

class Element {
  matches() { return false; }
  closest() { return null; }
}
class HTMLTextAreaElement extends Element {}

const sinkEl = new HTMLTextAreaElement();
sinkEl.value = "";
sinkEl.focus = () => { sandbox.document.activeElement = sinkEl; };
sinkEl.matches = (sel) => sel === "[data-terminal-key-sink]";

const dialogEl = new Element();
dialogEl.open = true;
dialogEl.close = () => { dialogEl.open = false; };
dialogEl.removeAttribute = (k) => { if (k === "open") dialogEl.open = false; };

const tabGroupAttrs = new Map([
  ["data-terminal-tab-id", "main"],
  ["data-terminal-tab-seq", "1"],
  ["data-terminal-tab-buffer", Buffer.from("~ $ ", "utf8").toString("base64")],
]);
const tabGroupEl = {
  getAttribute(k) { return tabGroupAttrs.get(k) || ""; },
  setAttribute(k, v) { tabGroupAttrs.set(k, String(v)); },
};

const consoleEl = {
  attrs: new Map([
    ["data-terminal-agent", "helios"],
    ["data-terminal-active-tab", "main"],
    ["data-terminal-active-input-path", "/api/agents/helios/terminal/tabs/main/input"],
  ]),
  getAttribute(k) { return this.attrs.get(k) || ""; },
  hasAttribute(k) { return this.attrs.has(k); },
  setAttribute(k, v) { this.attrs.set(k, String(v)); },
  removeAttribute(k) { this.attrs.delete(k); },
};

const docListeners = new Map();
let sseHandler = null;
const posted = [];

const sandbox = {
  Map,
  Set,
  WeakSet,
  Array,
  Object,
  Math,
  Number,
  String,
  Boolean,
  Date,
  URLSearchParams,
  Buffer,
  Uint8Array,
  TextDecoder,
  TextEncoder,
  Element,
  HTMLTextAreaElement,
  console,
  atob: (b64) => Buffer.from(b64, "base64").toString("binary"),
  btoa: (bin) => Buffer.from(bin, "binary").toString("base64"),
  setTimeout,
  clearTimeout,
  requestAnimationFrame: () => 1,
  cssEscape: (v) => String(v),
  window: {
    addEventListener() {},
    devicePixelRatio: 1,
    getSelection() {
      return { isCollapsed: true, toString: () => "" };
    },
  },
  document: {
    activeElement: sinkEl,
    addEventListener(type, fn) {
      if (!docListeners.has(type)) docListeners.set(type, []);
      docListeners.get(type).push(fn);
    },
    fonts: null,
  },
  $: (sel) => {
    if (sel === "[data-terminal-dialog]") return dialogEl;
    if (sel === "[data-terminal-console]") return consoleEl;
    if (sel === "[data-terminal-key-sink]") return sinkEl;
    if (sel.includes("[data-terminal-tab-group]")) return tabGroupEl;
    return null;
  },
  $$: () => [],
  onEvent(name, fn) {
    if (name === "terminal.updated") sseHandler = fn;
  },
  postJson: async (apiPath, body) => {
    const decoded = Buffer.from(body.data_b64, "base64").toString("utf8");
    posted.push({ apiPath, decoded });
    return { ok: true, json: {} };
  },
};

vm.createContext(sandbox);
vm.runInContext(
  `(() => {\n${termSrc}\nwireTerminal();\nglobalThis.__test = { VtScreen, translateKeyEventToAnsi, seedScreenFromBuffer, sendPtyInput, getOrSeedScreen, terminalScreens };\n})();`,
  sandbox,
);

const {
  VtScreen,
  translateKeyEventToAnsi,
  seedScreenFromBuffer,
  sendPtyInput,
  getOrSeedScreen,
  terminalScreens,
} = sandbox.__test;

function makeKeyEvent(props) {
  let defaultPrevented = false;
  return {
    key: "",
    code: "",
    ctrlKey: false,
    altKey: false,
    shiftKey: false,
    metaKey: false,
    isComposing: false,
    keyCode: 0,
    get defaultPrevented() { return defaultPrevented; },
    preventDefault() { defaultPrevented = true; },
    getModifierState(mod) {
      if (mod === "AltGraph") return Boolean(this.ctrlKey && this.altKey);
      return false;
    },
    ...props,
  };
}

async function emitDoc(type, ev) {
  for (const fn of docListeners.get(type) || []) {
    await fn(ev);
  }
}

async function emitKeydown(ev) {
  await emitDoc("keydown", ev);
}

function liveChunk(seq, text, agentId = "helios", tabId = "main") {
  assert.equal(typeof sseHandler, "function");
  sseHandler({
    agent_id: agentId,
    status: "pty_output",
    tab_id: tabId,
    seq,
    chunk_b64: Buffer.from(text, "utf8").toString("base64"),
  });
}

// 1. Legacy mode (default, no protocol negotiated):
const legacy = new VtScreen(80, 24);
assert.equal(legacy.kittyKeyFlags(), 0);
assert.equal(legacy.modifyOtherKeys, 0);
assert.equal(translateKeyEventToAnsi(makeKeyEvent({ key: "Enter" }), legacy), "\r");
assert.equal(translateKeyEventToAnsi(makeKeyEvent({ key: "Enter", shiftKey: true }), legacy), "\n");
assert.equal(translateKeyEventToAnsi(makeKeyEvent({ key: "Enter", ctrlKey: true }), legacy), "\n");
assert.equal(translateKeyEventToAnsi(makeKeyEvent({ key: "Enter", altKey: true }), legacy), "\x1b\r");
assert.equal(translateKeyEventToAnsi(makeKeyEvent({ key: "Enter", metaKey: true }), legacy), null);

// Backwards compatibility with legacy boolean 2nd arg & non-Enter keys:
assert.equal(translateKeyEventToAnsi(makeKeyEvent({ key: "ArrowUp" }), true), "\x1bOA");
assert.equal(translateKeyEventToAnsi(makeKeyEvent({ key: "Enter", shiftKey: true }), true), "\n");
assert.equal(translateKeyEventToAnsi(makeKeyEvent({ key: "c", ctrlKey: true }), legacy), "\x03");
assert.equal(translateKeyEventToAnsi(makeKeyEvent({ key: "Tab" }), legacy), "\t");
assert.equal(translateKeyEventToAnsi(makeKeyEvent({ key: "Tab", shiftKey: true }), legacy), "\x1b[Z");
assert.equal(translateKeyEventToAnsi(makeKeyEvent({ key: "Backspace" }), legacy), "\x7f");
assert.equal(translateKeyEventToAnsi(makeKeyEvent({ key: "Escape" }), legacy), "\x1b");

// Keydown integration in legacy mode: Shift+Enter prevents default, clears sink, posts "\n"
const liveScreen = getOrSeedScreen("helios", "main");
liveScreen.seeded = true;
liveScreen.seq = 1;
posted.length = 0;
sinkEl.value = "stale";
const shiftEnterEv = makeKeyEvent({ key: "Enter", shiftKey: true });
await emitKeydown(shiftEnterEv);
assert.equal(shiftEnterEv.defaultPrevented, true);
assert.equal(sinkEl.value, "");
assert.deepEqual(posted, [
  { apiPath: "/api/agents/helios/terminal/tabs/main/input", decoded: "\n" },
]);

// 2. Kitty Keyboard Protocol + DA1 barrier + silent replay:
// Live SSE pty_output containing CSI ? u + CSI c batches a single reply WITHOUT resetting scrollOffset.
liveScreen.feedText("L1\r\nL2\r\nL3\r\nL4\r\nL5");
liveScreen.scrollback.push(...Array.from({ length: 10 }, () => liveScreen.grid[0]));
liveScreen.scrollOffset = 4;
posted.length = 0;
liveChunk(2, "\x1b[?u\x1b[c");
await new Promise((r) => setTimeout(r, 15));
assert.deepEqual(posted, [
  { apiPath: "/api/agents/helios/terminal/tabs/main/input", decoded: "\x1b[?0u\x1b[?62;22c" },
]);
assert.equal(liveScreen.scrollOffset, 4, "automatic query replies must preserve scrollOffset");

// Live reply targets the event's own (agentId, tabId) even if another tab is active:
posted.length = 0;
const bgScreen = getOrSeedScreen("nyx", "tab-2");
bgScreen.seeded = true;
bgScreen.seq = 5;
liveChunk(6, "\x1b[>1u\x1b[?u", "nyx", "tab-2");
await new Promise((r) => setTimeout(r, 15));
assert.deepEqual(posted, [
  { apiPath: "/api/agents/nyx/terminal/tabs/tab-2/input", decoded: "\x1b[?1u" },
]);

// Replay via seedScreenFromBuffer MUST NOT emit any reply, yet MUST restore kittyKeyFlags() === 1:
posted.length = 0;
const replayed = seedScreenFromBuffer(
  "helios",
  "replay-tab",
  10,
  Buffer.from("\x1b[?u\x1b[c\x1b[?4m\x1b[>1u", "utf8").toString("base64"),
);
await new Promise((r) => setTimeout(r, 15));
assert.deepEqual(posted, [], "seedScreenFromBuffer replay must never emit PTY query replies");
assert.equal(replayed.kittyKeyFlags(), 1);

// Kitty flags = 1 encoding:
const kitty = new VtScreen(80, 24);
kitty.feedText("\x1b[>1u");
assert.equal(kitty.kittyKeyFlags(), 1);
assert.equal(translateKeyEventToAnsi(makeKeyEvent({ key: "Enter" }), kitty), "\r");
assert.equal(translateKeyEventToAnsi(makeKeyEvent({ key: "Enter", shiftKey: true }), kitty), "\x1b[13;2u");
assert.equal(translateKeyEventToAnsi(makeKeyEvent({ key: "Enter", altKey: true }), kitty), "\x1b[13;3u");
assert.equal(translateKeyEventToAnsi(makeKeyEvent({ key: "Enter", shiftKey: true, altKey: true }), kitty), "\x1b[13;4u");
assert.equal(translateKeyEventToAnsi(makeKeyEvent({ key: "Enter", ctrlKey: true }), kitty), "\x1b[13;5u");
assert.equal(translateKeyEventToAnsi(makeKeyEvent({ key: "Enter", ctrlKey: true, shiftKey: true }), kitty), "\x1b[13;6u");

// Live CSI ? u while flag 1 is active replies "\x1b[?1u":
posted.length = 0;
liveChunk(3, "\x1b[>1u\x1b[?u");
await new Promise((r) => setTimeout(r, 15));
assert.deepEqual(posted, [
  { apiPath: "/api/agents/helios/terminal/tabs/main/input", decoded: "\x1b[?1u" },
]);

// Unsupported bits are masked to KITTY_SUPPORTED_FLAGS = 1 | 8:
kitty.feedText("\x1b[>3u");
assert.equal(kitty.kittyKeyFlags(), 1);
kitty.feedText("\x1b[>8u");
assert.equal(kitty.kittyKeyFlags(), 8);
assert.equal(translateKeyEventToAnsi(makeKeyEvent({ key: "Enter" }), kitty), "\x1b[13u");
assert.equal(translateKeyEventToAnsi(makeKeyEvent({ key: "Enter", shiftKey: true }), kitty), "\x1b[13;2u");

// Stack push/pop/set & bounded stack depth:
const stackScreen = new VtScreen(80, 24);
stackScreen.feedText("\x1b[>1u");
assert.equal(stackScreen.kittyKeyFlags(), 1);
stackScreen.feedText("\x1b[>9u");
assert.equal(stackScreen.kittyKeyFlags(), 9);
stackScreen.feedText("\x1b[<1u");
assert.equal(stackScreen.kittyKeyFlags(), 1);
stackScreen.feedText("\x1b[<1u");
assert.equal(stackScreen.kittyKeyFlags(), 0);

stackScreen.feedText("\x1b[=1;2u"); // OR on empty stack -> 1
assert.equal(stackScreen.kittyKeyFlags(), 1);
stackScreen.feedText("\x1b[=8;2u"); // OR 8 -> 9
assert.equal(stackScreen.kittyKeyFlags(), 9);
stackScreen.feedText("\x1b[=1;3u"); // clear bit 1 -> 8
assert.equal(stackScreen.kittyKeyFlags(), 8);
stackScreen.feedText("\x1b[=1;1u"); // replace -> 1
assert.equal(stackScreen.kittyKeyFlags(), 1);

for (let i = 0; i < 64; i += 1) {
  stackScreen.feedText("\x1b[>1u");
}
assert.ok(stackScreen.kittyKeyStack.length <= 32, "kitty stack depth must be bounded");

// Main vs alt screen separation:
const altScreen = new VtScreen(80, 24);
altScreen.feedText("\x1b[>1u");
assert.equal(altScreen.kittyKeyFlags(), 1);
altScreen.feedText("\x1b[?1049h");
assert.equal(altScreen.useAlt, true);
assert.equal(altScreen.kittyKeyFlags(), 0, "entering alt screen must start with fresh kitty stack");
altScreen.feedText("\x1b[>8u");
assert.equal(altScreen.kittyKeyFlags(), 8);
altScreen.feedText("\x1b[?1049l");
assert.equal(altScreen.useAlt, false);
assert.equal(altScreen.kittyKeyFlags(), 1, "leaving alt screen must restore main screen kitty stack");
assert.equal(altScreen.altKittyKeyStack.length, 0);

// ESC c (RIS) resets both Kitty stacks and modifyOtherKeys:
altScreen.feedText("\x1b[>4;2m\x1b[?1049h\x1b[>1u\x1bc");
assert.equal(altScreen.kittyKeyFlags(), 0);
assert.equal(altScreen.kittyKeyStack.length, 0);
assert.equal(altScreen.altKittyKeyStack.length, 0);
assert.equal(altScreen.modifyOtherKeys, 0);

// Standard CSI u (SCORC) restores saved cursor without altering Kitty flags:
const scorc = new VtScreen(80, 24);
scorc.feedText("\x1b[>1u\x1b[5;10H\x1b[s\x1b[1;1H\x1b[u");
assert.equal(scorc.cursorY, 4);
assert.equal(scorc.cursorX, 9);
assert.equal(scorc.kittyKeyFlags(), 1);

// 3. xterm modifyOtherKeys:
const mok = new VtScreen(80, 24);
mok.feedText("\x1b[>4;2m");
assert.equal(mok.modifyOtherKeys, 2);
assert.equal(translateKeyEventToAnsi(makeKeyEvent({ key: "Enter" }), mok), "\r");
assert.equal(translateKeyEventToAnsi(makeKeyEvent({ key: "Enter", shiftKey: true }), mok), "\x1b[27;2;13~");
assert.equal(translateKeyEventToAnsi(makeKeyEvent({ key: "Enter", altKey: true }), mok), "\x1b[27;3;13~");
assert.equal(translateKeyEventToAnsi(makeKeyEvent({ key: "Enter", ctrlKey: true }), mok), "\x1b[27;5;13~");

// Live CSI ? 4 m replies "\x1b[>4;2m":
posted.length = 0;
liveChunk(4, "\x1b[>4;2m\x1b[?4m");
await new Promise((r) => setTimeout(r, 15));
assert.deepEqual(posted, [
  { apiPath: "/api/agents/helios/terminal/tabs/main/input", decoded: "\x1b[>4;2m" },
]);

// Kitty takes precedence over modifyOtherKeys when both are enabled:
mok.feedText("\x1b[>1u");
assert.equal(translateKeyEventToAnsi(makeKeyEvent({ key: "Enter", shiftKey: true }), mok), "\x1b[13;2u");

// Disable modifyOtherKeys via CSI > 4 ; 0 m and CSI > 4 m:
mok.feedText("\x1b[>4;0m");
assert.equal(mok.modifyOtherKeys, 0);
mok.feedText("\x1b[>4;2m");
assert.equal(mok.modifyOtherKeys, 2);
mok.feedText("\x1b[>4m");
assert.equal(mok.modifyOtherKeys, 0);

// Standard SGR (CSI 31 m, CSI 0 m) continues to work unaffected:
mok.feedText("\x1b[31mR\x1b[0m");
assert.ok(mok.grid[0][0].fg !== null, "SGR 31 must set foreground color");
assert.equal(mok.style.fg, null, "SGR 0 must reset foreground color");
assert.equal(mok.modifyOtherKeys, 0);

// 4. Trailing beforeinput/input (insertLineBreak) after Enter/Shift+Enter must NOT emit a duplicate "\n":
liveScreen.feedText("\x1b[<1u"); // reset to legacy
posted.length = 0;
const enterKeyEv = makeKeyEvent({ key: "Enter" });
await emitKeydown(enterKeyEv);
assert.equal(enterKeyEv.defaultPrevented, true);
let beforeInputPrevented = false;
await emitDoc("beforeinput", {
  target: sinkEl,
  inputType: "insertLineBreak",
  preventDefault() { beforeInputPrevented = true; },
});
assert.equal(beforeInputPrevented, true, "beforeinput insertLineBreak on key sink must be prevented");
sinkEl.value = "\n";
await emitDoc("input", { target: sinkEl, isComposing: false, inputType: "insertLineBreak" });
assert.equal(sinkEl.value, "");
assert.deepEqual(posted, [
  { apiPath: "/api/agents/helios/terminal/tabs/main/input", decoded: "\r" },
], "Enter must emit only '\\r', never a trailing '\\n' from textarea input");

// Subsequent normal printable key + input event right after Enter still sends normally:
posted.length = 0;
await emitKeydown(makeKeyEvent({ key: "a", code: "KeyA" }));
sinkEl.value = "a";
await emitDoc("input", { target: sinkEl, isComposing: false, inputType: "insertText", data: "a" });
assert.deepEqual(posted, [
  { apiPath: "/api/agents/helios/terminal/tabs/main/input", decoded: "a" },
]);

// Shift+Enter in Kitty mode followed by spurious textarea input (even without inputType) sends only CSI 13;2u:
liveScreen.feedText("\x1b[>1u");
posted.length = 0;
await emitKeydown(makeKeyEvent({ key: "Enter", shiftKey: true }));
sinkEl.value = "\n";
await emitDoc("input", { target: sinkEl, isComposing: false });
assert.equal(sinkEl.value, "");
assert.deepEqual(posted, [
  { apiPath: "/api/agents/helios/terminal/tabs/main/input", decoded: "\x1b[13;2u" },
], "Kitty Shift+Enter must emit only CSI 13;2u without trailing '\\n'");

// Subsequent compositionend still sends normally:
posted.length = 0;
sinkEl.value = "é";
await emitDoc("compositionend", { target: sinkEl });
assert.deepEqual(posted, [
  { apiPath: "/api/agents/helios/terminal/tabs/main/input", decoded: "é" },
]);

// Clean up any test state
terminalScreens.clear();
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
        "terminal keyboard protocol negotiation harness failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
