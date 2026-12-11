/**
 * Node VM contract harness verifying the shared dialog backdrop-click guard across every
 * `<dialog>` panel and modal in KrewOS (`10_core.js`, `72_lightbox.js`, `85_genesis.js`,
 * `90_circles.js`, `92_workspace.js`, `93_browser.js`, `94_routines.js`, `95_vault.js`,
 * `96_terminal.js`, `97_permissions.js`, `98_diff.js`).
 */
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";

const ROOT = process.cwd();
const readJs = (file) => fs.readFileSync(path.join(ROOT, "src/js", file), "utf8");

class MockElement {
  constructor(tag, attrs = {}, rect = null) {
    this.tagName = tag.toUpperCase();
    this.attrs = new Map(Object.entries(attrs));
    this.children = [];
    this.parentNode = null;
    this.hidden = false;
    this.open = false;
    this.disabled = false;
    this.value = "";
    this.textContent = "";
    this.style = {};
    this._rect = rect || { left: 220, top: 8, right: 1400, bottom: 900, width: 1180, height: 892 };
    this._listeners = new Map();
    this.clickCount = 0;
    this.focusCount = 0;
  }

  appendChild(child) {
    child.parentNode = this;
    child._doc = this._doc;
    this.children.push(child);
    return child;
  }

  get childNodes() {
    return this.children;
  }

  replaceChildren(...nodes) {
    for (const c of this.children) c.parentNode = null;
    this.children = [];
    for (const n of nodes) {
      if (n) this.appendChild(n);
    }
  }

  getAttribute(name) {
    return this.attrs.has(name) ? this.attrs.get(name) : null;
  }

  setAttribute(name, value) {
    this.attrs.set(name, String(value));
    if (name === "open") this.open = true;
    if (name === "hidden") this.hidden = true;
  }

  removeAttribute(name) {
    this.attrs.delete(name);
    if (name === "open") this.open = false;
    if (name === "hidden") this.hidden = false;
  }

  hasAttribute(name) {
    return this.attrs.has(name);
  }

  toggleAttribute(name, force) {
    if (force) this.setAttribute(name, "");
    else this.removeAttribute(name);
  }

  showModal() {
    this.open = true;
    this.attrs.set("open", "");
  }

  close() {
    this.open = false;
    this.attrs.delete("open");
  }

  focus() {
    this.focusCount += 1;
    if (this._doc) this._doc.activeElement = this;
  }

  click() {
    this.clickCount += 1;
  }

  reset() {}

  getBoundingClientRect() {
    return this._rect;
  }

  addEventListener(type, fn) {
    if (!this._listeners.has(type)) this._listeners.set(type, []);
    this._listeners.get(type).push(fn);
  }

  contains(node) {
    let cur = node;
    while (cur) {
      if (cur === this) return true;
      cur = cur.parentNode;
    }
    return false;
  }

  matches(selector) {
    for (const raw of selector.split(",")) {
      if (matchesSimpleSelector(this, raw.trim())) return true;
    }
    return false;
  }

  closest(selector) {
    let cur = this;
    while (cur) {
      if (cur.matches(selector)) return cur;
      cur = cur.parentNode;
    }
    return null;
  }

  querySelector(selector) {
    return this.querySelectorAll(selector)[0] || null;
  }

  querySelectorAll(selector) {
    const out = [];
    const visit = (node) => {
      for (const child of node.children) {
        if (child.matches(selector)) out.push(child);
        visit(child);
      }
    };
    visit(this);
    return out;
  }
}

function matchesPart(el, part) {
  let rest = part;
  // Support `:modal`, `:not(...)`, tag, `.class`, `[attr]`, `[attr="val"]`, `#id`.
  if (rest.includes(":modal")) {
    if (!el.open || el.tagName !== "DIALOG") return false;
    rest = rest.replaceAll(":modal", "");
  }
  const notMatches = [...rest.matchAll(/:not\(([^)]+)\)/g)];
  for (const m of notMatches) {
    if (matchesPart(el, m[1].trim())) return false;
    rest = rest.replace(m[0], "");
  }
  const idMatch = rest.match(/#([A-Za-z0-9_-]+)/);
  if (idMatch) {
    if (el.getAttribute("id") !== idMatch[1]) return false;
    rest = rest.replace(idMatch[0], "");
  }
  const attrMatches = [...rest.matchAll(/\[([^\]=]+)(?:="([^"]*)")?\]/g)];
  for (const m of attrMatches) {
    const attrName = m[1].trim();
    if (m[2] !== undefined) {
      if (el.getAttribute(attrName) !== m[2]) return false;
    } else if (!el.hasAttribute(attrName)) {
      return false;
    }
    rest = rest.replace(m[0], "");
  }
  const classMatches = [...rest.matchAll(/\.([A-Za-z0-9_-]+)/g)];
  for (const m of classMatches) {
    const classes = (el.getAttribute("class") || "").split(/\s+/).filter(Boolean);
    if (!classes.includes(m[1])) return false;
    rest = rest.replace(m[0], "");
  }
  const tag = rest.trim();
  if (tag && tag !== "*" && el.tagName !== tag.toUpperCase()) return false;
  return true;
}

function matchesSimpleSelector(el, selector) {
  if (!selector) return false;
  // Handle simple `>` or descendant combinators right-to-left.
  const tokens = selector.replace(/\s*>\s*/g, " > ").split(/\s+/).filter(Boolean);
  let cur = el;
  let idx = tokens.length - 1;
  if (!matchesPart(cur, tokens[idx])) return false;
  idx -= 1;
  while (idx >= 0) {
    if (tokens[idx] === ">") {
      idx -= 1;
      cur = cur.parentNode;
      if (!cur || !matchesPart(cur, tokens[idx])) return false;
      idx -= 1;
    } else {
      let ancestor = cur.parentNode;
      let found = null;
      while (ancestor) {
        if (matchesPart(ancestor, tokens[idx])) {
          found = ancestor;
          break;
        }
        ancestor = ancestor.parentNode;
      }
      if (!found) return false;
      cur = found;
      idx -= 1;
    }
  }
  return true;
}

class MockTextArea extends MockElement {
  constructor(attrs = {}, rect = null) {
    super("textarea", attrs, rect);
  }
}

class MockDetails extends MockElement {
  constructor(attrs = {}, rect = null) {
    super("details", attrs, rect);
  }
}

class MockXtermTerminal {
  constructor(opts = {}) {
    this.opts = opts;
    this.cols = 80;
    this.rows = 24;
    this.unicode = { activeVersion: "6" };
    this.parser = {
      registerCsiHandler: () => ({ dispose() {} }),
    };
    this.focusCount = 0;
    this.disposed = false;
    this._selection = "";
    this._customKeyHandler = null;
    this._onData = null;
    this._onResize = null;
    this._host = null;
    this._textarea = null;
  }
  loadAddon() {}
  registerCsiHandler() {
    return { dispose() {} };
  }
  attachCustomKeyEventHandler(fn) {
    this._customKeyHandler = fn;
  }
  onData(fn) {
    this._onData = fn;
    return { dispose() {} };
  }
  onResize(fn) {
    this._onResize = fn;
    return { dispose() {} };
  }
  open(host) {
    this._host = host;
    this._textarea = new MockTextArea({ class: "xterm-helper-textarea" }, host._rect);
    host.appendChild(this._textarea);
  }
  focus() {
    this.focusCount += 1;
    if (this._textarea) this._textarea.focus();
  }
  hasSelection() {
    return this._selection.length > 0;
  }
  getSelection() {
    return this._selection;
  }
  clearSelection() {
    this._selection = "";
  }
  write(_data, cb) {
    if (typeof cb === "function") cb();
  }
  reset() {}
  dispose() {
    this.disposed = true;
  }
  simulateKey(event) {
    if (this._customKeyHandler && this._customKeyHandler(event) === false) {
      return;
    }
    if (
      event.type === "keydown" &&
      (event.ctrlKey || event.metaKey) &&
      !event.altKey &&
      String(event.key || "").toLowerCase() === "c" &&
      this._onData
    ) {
      this._onData("\x03");
    }
  }
}

class MockFitAddon {
  fit() {}
}

class MockUnicode11Addon {}

function createHarnessEnv() {
  const docListeners = [];
  const winListeners = [];
  const ptyInputs = [];
  const copiedTexts = [];

  const body = new MockElement("body", {}, { left: 0, top: 0, right: 1440, bottom: 920, width: 1440, height: 920 });
  const cosmos = new MockElement("main", { "data-cosmos": "", "data-crew-empty": "false", "data-view": "intimate", "data-view-id": "ash" });
  body.appendChild(cosmos);

  // Left Meridian rail (`0..208 x 0..920`)
  const meridian = new MockElement(
    "nav",
    { "data-circles": "", class: "circles" },
    { left: 0, top: 0, right: 208, bottom: 920, width: 208, height: 920 },
  );
  const explorerBtn = new MockElement(
    "button",
    { class: "meridian__station", "data-circles-workspace": "" },
    { left: 16, top: 380, right: 196, bottom: 420, width: 180, height: 40 },
  );
  const terminalBtn = new MockElement(
    "button",
    { class: "meridian__station", "data-circles-terminal": "" },
    { left: 16, top: 430, right: 196, bottom: 470, width: 180, height: 40 },
  );
  const signOutBtn = new MockElement(
    "button",
    { class: "meridian__station", "data-circles-signout": "" },
    { left: 16, top: 830, right: 196, bottom: 870, width: 180, height: 40 },
  );
  meridian.appendChild(explorerBtn);
  meridian.appendChild(terminalBtn);
  meridian.appendChild(signOutBtn);
  cosmos.appendChild(meridian);

  const splitRect = { left: 220, top: 8, right: 1400, bottom: 900, width: 1180, height: 892 };
  const centerRect = { left: 260, top: 180, right: 1180, bottom: 860, width: 920, height: 680 };
  const fullRect = { left: 0, top: 0, right: 1440, bottom: 920, width: 1440, height: 920 };

  // Terminal dialog
  const terminalDialog = new MockElement(
    "dialog",
    { class: "genesis__dialog terminal__dialog", "data-terminal-dialog": "" },
    splitRect,
  );
  const terminalConsole = new MockElement(
    "div",
    {
      class: "genesis__console terminal__console",
      "data-terminal-console": "",
      "data-terminal-agent": "ash",
      "data-terminal-active-tab": "main",
      "data-terminal-active-input-path": "/api/agents/ash/terminal/tabs/main/input",
      "data-terminal-active-ws-path": "/api/agents/ash/terminal/tabs/main/ws",
      "data-xterm-module": "/vendor/xterm-6.0.0/xterm.mjs",
      "data-xterm-fit-module": "/vendor/xterm-6.0.0/addon-fit.mjs",
      "data-xterm-unicode-module": "/vendor/xterm-6.0.0/addon-unicode11.mjs",
      "data-terminal-hue": "195",
    },
    splitRect,
  );
  const terminalViewport = new MockElement(
    "div",
    { class: "terminal__viewport", "data-terminal-viewport": "" },
    { left: 220, top: 52, right: 1020, bottom: 900, width: 800, height: 848 },
  );
  const terminalXtermHost = new MockElement(
    "div",
    { class: "terminal__xterm-host", "data-terminal-xterm-host": "" },
    { left: 220, top: 52, right: 1020, bottom: 900, width: 800, height: 848 },
  );
  terminalViewport.appendChild(terminalXtermHost);
  const terminalDrawer = new MockElement(
    "aside",
    { class: "terminal__drawer", "data-terminal-drawer": "" },
    { left: 1020, top: 52, right: 1400, bottom: 900, width: 380, height: 848 },
  );
  const terminalExecCode = new MockElement(
    "code",
    { class: "terminal__exec-cmd" },
    { left: 1040, top: 90, right: 1380, bottom: 200, width: 340, height: 110 },
  );
  terminalDrawer.appendChild(terminalExecCode);
  terminalConsole.appendChild(terminalViewport);
  terminalConsole.appendChild(terminalDrawer);
  terminalDialog.appendChild(terminalConsole);
  cosmos.appendChild(terminalDialog);

  // Other dialogs
  const makeDialogWithChild = (dialogAttrs, childTag, childAttrs, rect) => {
    const dlg = new MockElement("dialog", dialogAttrs, rect);
    const child = new MockElement(childTag, childAttrs, rect);
    dlg.appendChild(child);
    return { dlg, child };
  };

  const workspace = makeDialogWithChild(
    { class: "genesis__dialog workspace__dialog", "data-workspace-dialog": "" },
    "pre",
    { "data-workspace-console": "", class: "workspace__code" },
    splitRect,
  );
  cosmos.appendChild(workspace.dlg);

  const browser = makeDialogWithChild(
    { class: "genesis__dialog browser__dialog", "data-browser-dialog": "" },
    "div",
    { "data-browser-console": "" },
    splitRect,
  );
  cosmos.appendChild(browser.dlg);

  const routines = makeDialogWithChild(
    { class: "genesis__dialog routines__dialog", "data-routines-dialog": "" },
    "div",
    { "data-routines-console": "" },
    splitRect,
  );
  cosmos.appendChild(routines.dlg);

  const vault = makeDialogWithChild(
    { class: "genesis__dialog vault__dialog", "data-vault-dialog": "" },
    "div",
    { "data-vault-console": "" },
    splitRect,
  );
  cosmos.appendChild(vault.dlg);

  const permissions = makeDialogWithChild(
    { class: "genesis__dialog permissions__dialog", "data-permissions-dialog": "" },
    "div",
    { "data-permissions-console": "" },
    splitRect,
  );
  cosmos.appendChild(permissions.dlg);

  const diff = makeDialogWithChild(
    { class: "genesis__dialog diff__dialog", "data-diff-dialog": "" },
    "div",
    { "data-diff-console": "" },
    splitRect,
  );
  cosmos.appendChild(diff.dlg);

  const genesis = makeDialogWithChild(
    { class: "genesis__dialog", "data-genesis-dialog": "" },
    "textarea",
    { name: "description" },
    centerRect,
  );
  cosmos.appendChild(genesis.dlg);

  const agentEdit = makeDialogWithChild(
    { class: "genesis__dialog genesis__dialog--edit", "data-agent-edit-dialog": "" },
    "textarea",
    { name: "description" },
    centerRect,
  );
  cosmos.appendChild(agentEdit.dlg);

  const circleRitual = new MockDetails({ id: "circle-form", class: "circle-form" });
  const circleCreate = makeDialogWithChild(
    { class: "genesis__dialog circle-form__dialog", "data-circle-dialog": "" },
    "input",
    { "data-circle-create-input": "" },
    centerRect,
  );
  circleRitual.appendChild(circleCreate.dlg);
  cosmos.appendChild(circleRitual);

  const circleRow = new MockElement("div", { "data-circle-row": "", class: "circles__row" });
  const circleRename = makeDialogWithChild(
    { class: "genesis__dialog circle-form__dialog", "data-circle-rename-dialog": "" },
    "input",
    { "data-circle-rename-input": "" },
    centerRect,
  );
  const circleRenameForm = new MockElement("form", { "data-circle-rename-form": "" });
  circleRename.dlg.appendChild(circleRenameForm);
  circleRow.appendChild(circleRename.dlg);
  cosmos.appendChild(circleRow);

  const lightbox = makeDialogWithChild(
    { class: "lightbox", "data-lightbox": "" },
    "img",
    { class: "lightbox__image", "data-lightbox-image": "" },
    fullRect,
  );
  lightbox.child._rect = { left: 320, top: 120, right: 1120, bottom: 780, width: 800, height: 660 };
  cosmos.appendChild(lightbox.dlg);

  const selectionState = {
    isCollapsed: true,
    text: "",
    anchorNode: null,
    focusNode: null,
    removeAllRangesCount: 0,
    toString() {
      return this.text;
    },
    removeAllRanges() {
      this.removeAllRangesCount += 1;
      this.isCollapsed = true;
      this.text = "";
      this.anchorNode = null;
      this.focusNode = null;
    },
  };

  const document = {
    body,
    documentElement: new MockElement("html"),
    activeElement: null,
    hidden: false,
    fonts: null,
    hasFocus: () => true,
    querySelector: (sel) => body.querySelector(sel),
    querySelectorAll: (sel) => body.querySelectorAll(sel),
    getElementById: (id) => body.querySelector(`#${id}`),
    elementFromPoint(x, y) {
      for (const el of [explorerBtn, terminalBtn, signOutBtn]) {
        const r = el.getBoundingClientRect();
        if (x >= r.left && x <= r.right && y >= r.top && y <= r.bottom) return el;
      }
      return cosmos;
    },
    addEventListener(type, fn, capture = false) {
      docListeners.push({ type, fn, capture: Boolean(capture) });
    },
  };

  // Attach document ref so `.focus()` updates `document.activeElement`.
  const attachDoc = (node) => {
    node._doc = document;
    for (const c of node.children) attachDoc(c);
  };
  attachDoc(body);

  const window = {
    devicePixelRatio: 1,
    location: { href: "https://krewos.localhost/?agent=ash", origin: "https://krewos.localhost" },
    CSS: { escape: (v) => String(v), supports: () => false },
    getSelection: () => selectionState,
    addEventListener(type, fn, capture = false) {
      winListeners.push({ type, fn, capture: Boolean(capture) });
    },
  };

  const dispatchDoc = async (type, init = {}) => {
    const evt = {
      type,
      button: 0,
      buttons: 0,
      defaultPrevented: false,
      preventDefault() {
        this.defaultPrevented = true;
      },
      ...init,
    };
    for (const l of docListeners.filter((x) => x.type === type && x.capture)) {
      await l.fn(evt);
    }
    for (const l of docListeners.filter((x) => x.type === type && !x.capture)) {
      await l.fn(evt);
    }
    return evt;
  };

  const dispatchWin = async (type, init = {}) => {
    const evt = {
      type,
      button: 0,
      buttons: 0,
      defaultPrevented: false,
      preventDefault() {
        this.defaultPrevented = true;
      },
      ...init,
    };
    for (const l of winListeners.filter((x) => x.type === type)) {
      await l.fn(evt);
    }
    return evt;
  };

  const sandbox = {
    Math,
    Number,
    String,
    Boolean,
    Array,
    Map,
    Set,
    WeakSet,
    Promise,
    URL,
    URLSearchParams,
    Uint8Array,
    Buffer,
    TextDecoder,
    TextEncoder,
    atob: (s) => Buffer.from(s, "base64").toString("binary"),
    btoa: (s) => Buffer.from(s, "binary").toString("base64"),
    console,
    Element: MockElement,
    HTMLTextAreaElement: MockTextArea,
    HTMLDetailsElement: MockDetails,
    HTMLInputElement: class {},
    HTMLFormElement: class {},
    WebSocket: class MockWebSocket {
      constructor(url) {
        this.url = url;
        this.readyState = 1;
        this.binaryType = "arraybuffer";
        this.onopen = null;
        this.onmessage = null;
        this.onerror = null;
        this.onclose = null;
      }
      send(data) {
        if (data instanceof Uint8Array && data.length > 0 && data[0] === 0) {
          ptyInputs.push(Buffer.from(data.subarray(1)).toString("utf8"));
        }
      }
      close() {
        this.readyState = 3;
      }
    },
    CSS: window.CSS,
    document,
    window,
    __krewosXtermLoader: async () => ({
      Terminal: MockXtermTerminal,
      FitAddon: MockFitAddon,
      Unicode11Addon: MockUnicode11Addon,
    }),
    navigator: {
      clipboard: {
        async writeText(text) {
          copiedTexts.push(text);
        },
      },
    },
    requestAnimationFrame: (fn) => {
      fn();
      return 1;
    },
    setTimeout: () => 1,
    clearTimeout: () => {},
    cosmosRoot: () => cosmos,
    getHtml: async () => new MockElement("div"),
    getJson: async () => ({ ok: true, status: 200, json: {} }),
    postJson: async (url, bodyObj) => {
      if (url.endsWith("/input") && bodyObj && typeof bodyObj.data_b64 === "string") {
        ptyInputs.push(Buffer.from(bodyObj.data_b64, "base64").toString("utf8"));
      }
      return { ok: true, status: 200, json: {} };
    },
    sendJson: async () => ({ ok: true, status: 200, json: {} }),
    onEvent() {},
    onEventsReconnected() {},
    syncOrbitPause() {},
    followOrbit() {},
    orreryView: () => ({ previewCircle() {}, previewCouncil() {}, previewGenesis() {}, lightCircle() {} }),
    switchCosmosToAgent: async () => true,
    isAltGraphEvent: () => false,
    navigate: async () => {},
    markApprovalAutoFocused() {},
  };

  const modules = [
    "10_core.js",
    "72_lightbox.js",
    "85_genesis.js",
    "90_circles.js",
    "92_workspace.js",
    "93_browser.js",
    "94_routines.js",
    "95_vault.js",
    "96_terminal.js",
    "97_permissions.js",
    "98_diff.js",
  ];
  const combined = modules.map(readJs).join("\n");

  vm.createContext(sandbox);
  vm.runInContext(
    `(function () {\n"use strict";\n${combined}\nif (typeof wireDialogBackdropGuard === "function") wireDialogBackdropGuard();\nwireLightbox();\nwireGenesis();\nwireCircles();\nwireWorkspace();\nwireBrowser();\nwireRoutines();\nwireVault();\nwireTerminal();\nwirePermissions();\nwireDiff();\nglobalThis.__test = { mountActiveTerminalSession, getActiveSession: () => activeTerminalSession };\n})();`,
    sandbox,
  );

  return {
    sandbox,
    document,
    selectionState,
    ptyInputs,
    copiedTexts,
    explorerBtn,
    terminalBtn,
    signOutBtn,
    terminalDialog,
    terminalXtermHost,
    terminalExecCode,
    workspace,
    browser,
    routines,
    vault,
    permissions,
    diff,
    genesis,
    agentEdit,
    circleRitual,
    circleCreate,
    circleRename,
    circleRenameForm,
    lightbox,
    dispatchDoc,
    dispatchWin,
  };
}

// 1. Terminal right-to-left xterm selection released outside over left Meridian sidebar
{
  const env = createHarnessEnv();
  env.terminalDialog.showModal();
  await env.sandbox.__test.mountActiveTerminalSession();
  const session = env.sandbox.__test.getActiveSession();
  session.term._selection = "160 20007";

  // Start right-to-left drag on the PTY xterm host (`x=310, y=62`) and drag outside left (`x=90, y=62`)
  await env.dispatchDoc("pointerdown", { target: env.terminalXtermHost, clientX: 310, clientY: 62, buttons: 1 });
  await env.dispatchDoc("mousedown", { target: env.terminalXtermHost, clientX: 310, clientY: 62, buttons: 1 });

  // Moving across the left Meridian sidebar with button held must NOT light up sidebar hover/pointer
  await env.dispatchDoc("pointermove", { target: env.terminalDialog, clientX: 90, clientY: 400, buttons: 1 });
  await env.dispatchWin("mousemove", { target: env.terminalDialog, clientX: 90, clientY: 62, buttons: 1 });
  assert.equal(
    env.explorerBtn.getAttribute("data-meridian-hover"),
    null,
    "dragging out of Terminal over Meridian must not highlight sidebar buttons",
  );
  assert.equal(
    env.terminalDialog.getAttribute("data-meridian-pointer"),
    null,
    "dragging out of Terminal over Meridian must not turn cursor into sidebar pointer",
  );

  // Release outside the panel over the Explorer sidebar button -> browser dispatches `click` on `<dialog>`
  await env.dispatchDoc("pointerup", { target: env.terminalDialog, clientX: 90, clientY: 400, buttons: 0 });
  await env.dispatchWin("mouseup", { target: env.terminalDialog, clientX: 90, clientY: 400, buttons: 0 });
  await env.dispatchDoc("click", { target: env.terminalDialog, clientX: 90, clientY: 400 });

  assert.equal(env.terminalDialog.open, true, "releasing a right-to-left xterm drag outside Terminal must keep Terminal open");
  assert.equal(env.explorerBtn.clickCount, 0, "releasing a drag over Explorer sidebar button must not activate Explorer");
  assert.equal(
    session.term.getSelection(),
    "160 20007",
    "terminal xterm selection must remain intact after releasing outside the panel",
  );

  // Pressing Ctrl+C copies the xterm selection to clipboard instead of sending SIGINT
  const keyEvt = { key: "c", ctrlKey: true, type: "keydown", preventDefault() { this.defaultPrevented = true; }, defaultPrevented: false };
  session.term.simulateKey(keyEvt);
  await env.dispatchDoc("keydown", keyEvt);
  assert.deepEqual(env.copiedTexts, ["160 20007"], "Ctrl+C must copy the preserved terminal selection");
  assert.deepEqual(env.ptyInputs, [], "Ctrl+C with a terminal selection must not send SIGINT");
}

// 2. Reverse drag (press on backdrop -> release inside Terminal) must NOT close Terminal
{
  const env = createHarnessEnv();
  env.terminalDialog.showModal();
  await env.dispatchDoc("pointerdown", { target: env.terminalDialog, clientX: 90, clientY: 400, buttons: 1 });
  await env.dispatchDoc("mousedown", { target: env.terminalDialog, clientX: 90, clientY: 400, buttons: 1 });
  await env.dispatchDoc("pointerup", { target: env.terminalXtermHost, clientX: 350, clientY: 400, buttons: 0 });
  await env.dispatchDoc("mouseup", { target: env.terminalXtermHost, clientX: 350, clientY: 400, buttons: 0 });
  await env.dispatchDoc("click", { target: env.terminalDialog, clientX: 350, clientY: 400 });

  assert.equal(env.terminalDialog.open, true, "pressing on backdrop and releasing inside panel must keep panel open");
}

// 3. Intentional simple backdrop click over Meridian still highlights on hover, closes panel, and forwards 1-click
{
  const env = createHarnessEnv();
  env.terminalDialog.showModal();

  // Idle pointer hover over Explorer station still sets hover & pointer attributes
  await env.dispatchDoc("pointermove", { target: env.terminalDialog, clientX: 90, clientY: 400, buttons: 0 });
  assert.equal(env.explorerBtn.getAttribute("data-meridian-hover"), "", "idle hover over Meridian must still highlight station");
  assert.equal(env.terminalDialog.getAttribute("data-meridian-pointer"), "", "idle hover over Meridian must still set pointer cursor");

  await env.dispatchDoc("pointerdown", { target: env.terminalDialog, clientX: 90, clientY: 400, buttons: 1 });
  await env.dispatchDoc("mousedown", { target: env.terminalDialog, clientX: 90, clientY: 400, buttons: 1 });
  await env.dispatchDoc("pointerup", { target: env.terminalDialog, clientX: 91, clientY: 401, buttons: 0 });
  await env.dispatchDoc("mouseup", { target: env.terminalDialog, clientX: 91, clientY: 401, buttons: 0 });
  await env.dispatchDoc("click", { target: env.terminalDialog, clientX: 91, clientY: 401 });

  assert.equal(env.terminalDialog.open, false, "intentional click outside Terminal must close Terminal");
  assert.equal(env.explorerBtn.clickCount, 1, "intentional click on Explorer in Meridian must activate Explorer in 1 click");
}

// 4. Dragging across backdrop (e.g. from right backdrop across modal to left backdrop, or empty void onto Sign out) must NOT close or activate sidebar
{
  const env = createHarnessEnv();
  env.terminalDialog.showModal();

  await env.dispatchDoc("pointerdown", { target: env.terminalDialog, clientX: 90, clientY: 620, buttons: 1 });
  await env.dispatchDoc("pointermove", { target: env.terminalDialog, clientX: 90, clientY: 850, buttons: 1 });
  await env.dispatchDoc("pointerup", { target: env.terminalDialog, clientX: 90, clientY: 850, buttons: 0 });
  await env.dispatchDoc("click", { target: env.terminalDialog, clientX: 90, clientY: 850, isTrusted: true });

  assert.equal(env.terminalDialog.open, true, "long drag across backdrop must not close the panel");
  assert.equal(env.signOutBtn.clickCount, 0, "dragging from empty backdrop onto Sign out must not click Sign out");

  // Dragging from right backdrop across Genesis modal to left backdrop (live repro 3f) must stay open
  env.genesis.dlg.showModal();
  await env.dispatchDoc("pointerdown", { target: env.genesis.dlg, clientX: 1260, clientY: 360, buttons: 1 });
  await env.dispatchDoc("pointermove", { target: env.genesis.dlg, clientX: 50, clientY: 360, buttons: 1 });
  await env.dispatchDoc("pointerup", { target: env.genesis.dlg, clientX: 50, clientY: 360, buttons: 0 });
  await env.dispatchDoc("click", { target: env.genesis.dlg, clientX: 50, clientY: 360, isTrusted: true });
  assert.equal(env.genesis.dlg.open, true, "dragging from right backdrop across modal to left backdrop must keep modal open");

  // Round-trip drag (press outside -> move >8px -> return to exact press point -> release) must stay open
  await env.dispatchDoc("pointerdown", { target: env.genesis.dlg, clientX: 50, clientY: 360, buttons: 1 });
  await env.dispatchDoc("pointermove", { target: env.genesis.dlg, clientX: 140, clientY: 360, buttons: 1 });
  await env.dispatchDoc("pointerup", { target: env.genesis.dlg, clientX: 50, clientY: 360, buttons: 0 });
  await env.dispatchDoc("click", { target: env.genesis.dlg, clientX: 50, clientY: 360, isTrusted: true });
  assert.equal(env.genesis.dlg.open, true, "round-trip drag returning to start pixel must keep modal open");

  // pointercancel or window blur during drag must fail closed (never close on subsequent trusted click)
  await env.dispatchDoc("pointerdown", { target: env.terminalXtermHost, clientX: 310, clientY: 62, buttons: 1 });
  await env.dispatchDoc("pointercancel", { target: env.terminalXtermHost });
  await env.dispatchDoc("click", { target: env.terminalDialog, clientX: 90, clientY: 400, isTrusted: true });
  assert.equal(env.terminalDialog.open, true, "pointercancel during drag must fail closed and keep panel open");

  await env.dispatchDoc("pointerdown", { target: env.terminalXtermHost, clientX: 310, clientY: 62, buttons: 1 });
  await env.dispatchWin("blur", {});
  await env.dispatchDoc("click", { target: env.terminalDialog, clientX: 90, clientY: 400, isTrusted: true });
  assert.equal(env.terminalDialog.open, true, "window blur during drag must fail closed and keep panel open");

  // Real trusted browser click without a verified prior backdrop press must fail closed
  await env.dispatchDoc("click", { target: env.terminalDialog, clientX: 90, clientY: 400, isTrusted: true });
  assert.equal(env.terminalDialog.open, true, "trusted click without a verified backdrop press must fail closed");
}

// 5. Terminal Agent Activity DOM text selection: stays open, keeps selection, Ctrl+C does native copy instead of SIGINT
{
  const env = createHarnessEnv();
  env.terminalDialog.showModal();
  await env.sandbox.__test.mountActiveTerminalSession();
  const session = env.sandbox.__test.getActiveSession();
  session.term.focusCount = 0;
  env.document.activeElement = env.terminalExecCode;

  env.selectionState.isCollapsed = false;
  env.selectionState.text = "nginx";
  env.selectionState.anchorNode = env.terminalExecCode;
  env.selectionState.focusNode = env.terminalExecCode;

  await env.dispatchDoc("pointerdown", { target: env.terminalExecCode, clientX: 1200, clientY: 120, buttons: 1 });
  await env.dispatchDoc("pointerup", { target: env.terminalDialog, clientX: 1420, clientY: 120, buttons: 0 });
  await env.dispatchDoc("click", { target: env.terminalDialog, clientX: 1420, clientY: 120 });

  assert.equal(env.terminalDialog.open, true, "releasing Agent Activity selection outside Terminal must keep Terminal open");
  assert.equal(
    session.term.focusCount,
    0,
    "click after DOM text selection in Agent Activity must not steal focus to xterm",
  );

  await env.dispatchDoc("keydown", { key: "Control", ctrlKey: true });
  assert.equal(session.term.focusCount, 0, "pressing Control while Agent Activity text is selected must not focus xterm");

  const copyEvt = { key: "c", ctrlKey: true, type: "keydown", preventDefault() { this.defaultPrevented = true; }, defaultPrevented: false };
  session.term.simulateKey(copyEvt);
  await env.dispatchDoc("keydown", copyEvt);
  assert.equal(copyEvt.defaultPrevented, false, "Ctrl+C with DOM selection in Agent Activity must allow native copy");
  assert.deepEqual(env.ptyInputs, [], "Ctrl+C with DOM selection in Agent Activity must not send SIGINT to PTY");

  // Clicking back into PTY xterm host clears stale DOM selection and restores normal Ctrl+C -> SIGINT
  await env.dispatchDoc("mousedown", { target: env.terminalXtermHost, clientX: 300, clientY: 200, button: 0, buttons: 1 });
  assert.equal(env.selectionState.removeAllRangesCount, 1, "clicking PTY host must clear stale DOM selection");
  const sigintEvt = { key: "c", ctrlKey: true, type: "keydown", preventDefault() { this.defaultPrevented = true; }, defaultPrevented: false };
  session.term.simulateKey(sigintEvt);
  await env.dispatchDoc("keydown", sigintEvt);
  assert.deepEqual(env.ptyInputs, ["\x03"], "Ctrl+C after clearing selection must send SIGINT to PTY");
}

// 6. All other panels & modals in KrewOS share the exact same backdrop-drag protection
{
  const env = createHarnessEnv();
  const panels = [
    { name: "workspace", dlg: env.workspace.dlg, inner: env.workspace.child, open: () => env.workspace.dlg.showModal(), isOpen: () => env.workspace.dlg.open, outX: 90, outY: 400, inX: 400, inY: 400 },
    { name: "browser", dlg: env.browser.dlg, inner: env.browser.child, open: () => env.browser.dlg.showModal(), isOpen: () => env.browser.dlg.open, outX: 90, outY: 400, inX: 400, inY: 400 },
    { name: "routines", dlg: env.routines.dlg, inner: env.routines.child, open: () => env.routines.dlg.showModal(), isOpen: () => env.routines.dlg.open, outX: 90, outY: 400, inX: 400, inY: 400 },
    { name: "vault", dlg: env.vault.dlg, inner: env.vault.child, open: () => env.vault.dlg.showModal(), isOpen: () => env.vault.dlg.open, outX: 90, outY: 400, inX: 400, inY: 400 },
    { name: "permissions", dlg: env.permissions.dlg, inner: env.permissions.child, open: () => env.permissions.dlg.showModal(), isOpen: () => env.permissions.dlg.open, outX: 90, outY: 400, inX: 400, inY: 400 },
    { name: "diff", dlg: env.diff.dlg, inner: env.diff.child, open: () => env.diff.dlg.showModal(), isOpen: () => env.diff.dlg.open, outX: 90, outY: 400, inX: 400, inY: 400 },
    { name: "genesis", dlg: env.genesis.dlg, inner: env.genesis.child, open: () => env.genesis.dlg.showModal(), isOpen: () => env.genesis.dlg.open, outX: 90, outY: 400, inX: 500, inY: 400 },
    { name: "agent-edit", dlg: env.agentEdit.dlg, inner: env.agentEdit.child, open: () => env.agentEdit.dlg.showModal(), isOpen: () => env.agentEdit.dlg.open, outX: 90, outY: 400, inX: 500, inY: 400 },
    {
      name: "circle-create",
      dlg: env.circleCreate.dlg,
      inner: env.circleCreate.child,
      open: () => {
        env.circleRitual.open = true;
        env.circleCreate.dlg.showModal();
      },
      isOpen: () => env.circleRitual.open && env.circleCreate.dlg.open,
      outX: 90,
      outY: 400,
      inX: 500,
      inY: 400,
    },
    {
      name: "circle-rename",
      dlg: env.circleRename.dlg,
      inner: env.circleRename.child,
      open: () => {
        env.circleRenameForm.hidden = false;
        env.circleRename.dlg.showModal();
      },
      isOpen: () => !env.circleRenameForm.hidden && env.circleRename.dlg.open,
      outX: 90,
      outY: 400,
      inX: 500,
      inY: 400,
    },
    {
      name: "lightbox",
      dlg: env.lightbox.dlg,
      inner: env.lightbox.child,
      open: () => env.lightbox.dlg.showModal(),
      isOpen: () => env.lightbox.dlg.open,
      outX: 60,
      outY: 60,
      inX: 600,
      inY: 400,
    },
  ];

  for (const p of panels) {
    // 6a. Drag from inside panel and release outside -> stays open
    p.open();
    await env.dispatchDoc("pointerdown", { target: p.inner, clientX: p.inX, clientY: p.inY, buttons: 1 });
    await env.dispatchDoc("pointerup", { target: p.dlg, clientX: p.outX, clientY: p.outY, buttons: 0 });
    await env.dispatchDoc("click", { target: p.dlg, clientX: p.outX, clientY: p.outY });
    assert.equal(p.isOpen(), true, `${p.name}: drag inside -> outside must stay open`);

    // 6b. Mouse-only drag (no pointerdown) inside -> outside -> stays open
    await env.dispatchDoc("mousedown", { target: p.inner, clientX: p.inX, clientY: p.inY, buttons: 1 });
    await env.dispatchDoc("mouseup", { target: p.dlg, clientX: p.outX, clientY: p.outY, buttons: 0 });
    await env.dispatchDoc("click", { target: p.dlg, clientX: p.outX, clientY: p.outY });
    assert.equal(p.isOpen(), true, `${p.name}: mousedown-only drag inside -> outside must stay open`);

    // 6c. Drag from outside backdrop and release inside -> stays open
    await env.dispatchDoc("pointerdown", { target: p.dlg, clientX: p.outX, clientY: p.outY, buttons: 1 });
    await env.dispatchDoc("pointerup", { target: p.inner, clientX: p.inX, clientY: p.inY, buttons: 0 });
    await env.dispatchDoc("click", { target: p.dlg, clientX: p.inX, clientY: p.inY });
    assert.equal(p.isOpen(), true, `${p.name}: drag outside -> inside must stay open`);

    // 6d. Genuine backdrop click (press + release outside) -> closes
    await env.dispatchDoc("pointerdown", { target: p.dlg, clientX: p.outX, clientY: p.outY, buttons: 1 });
    await env.dispatchDoc("pointerup", { target: p.dlg, clientX: p.outX, clientY: p.outY, buttons: 0 });
    await env.dispatchDoc("click", { target: p.dlg, clientX: p.outX, clientY: p.outY });
    assert.equal(p.isOpen(), false, `${p.name}: intentional click on backdrop must close`);

    // 6e. Bare synthetic click on dialog (legacy test compatibility) -> closes
    p.open();
    await env.dispatchDoc("click", { target: p.dlg, clientX: p.outX, clientY: p.outY });
    assert.equal(p.isOpen(), false, `${p.name}: bare synthetic click on backdrop must still close`);
  }
}

console.log("dialog_backdrop_guard_harness: ok");
