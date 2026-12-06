/**
 * Node VM contract harness over the real `crates/web/src/js/97_permissions.js`:
 * 1. Optimistic in-place rule toggle (`Deny | Ask | Allow`) and deletion (`×`) in the middle of a
 *    100-rule list preserve exact `scrollTop`, focus, and active `+` filter without calling `getHtml`
 *    (even when SSE `permissions.updated` fires immediately).
 * 2. Single-line typing in `+` live-filters custom rules (`[data-permissions-filtered-out]`) while
 *    keeping `[data-permissions-root]` visible; background SSE refreshes preserve `scrollTop` & filter.
 * 3. Multi-line Quick-Add (`+`) clears filtering, updates the submit label to `Add <N>`, calls batch
 *    `upsert`, preserves draft text on validation error, and scrolls to `first_matcher` on success.
 * 4. `List <-> Text` toggle serializes live DOM rules, blocks accidental discard when dirty via the
 *    inline `[data-permissions-discard-guard]` (zero `window.confirm`), and `Save` (`Ctrl+Enter`)
 *    calls batch `replace` and returns to `List` view at `scrollTop = 0`.
 */
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";
import { fileURLToPath } from "node:url";

const root = path.join(path.dirname(fileURLToPath(import.meta.url)), "..");
const JS10 = fs.readFileSync(path.join(root, "src/js/10_core.js"), "utf8");
const JS97 = fs.readFileSync(path.join(root, "src/js/97_permissions.js"), "utf8");

function matchesSimpleSelector(node, simple) {
  if (!node || node.nodeType !== 1) return false;
  let rest = simple.trim();
  if (!rest) return false;

  // Handle `:not(...)` clauses first.
  const notRegex = /:not\(([^)]+)\)/g;
  let match;
  while ((match = notRegex.exec(rest)) !== null) {
    if (matchesSimpleSelector(node, match[1])) return false;
  }
  rest = rest.replace(notRegex, "");
  if (!rest) return true;

  const tagMatch = rest.match(/^[a-z][a-z0-9-]*/i);
  if (tagMatch) {
    if (node.tagName !== tagMatch[0].toUpperCase()) return false;
    rest = rest.slice(tagMatch[0].length);
  }

  const tokens = rest.match(/\[[^\]]+\]|\.[a-z0-9_-]+|:[a-z-]+/gi) || [];
  return tokens.every((tok) => {
    if (tok === ":modal") return node.tagName === "DIALOG" && node.open;
    if (tok === ":disabled") return Boolean(node.disabled);
    if (tok.startsWith(".")) {
      return node.className.split(/\s+/).filter(Boolean).includes(tok.slice(1));
    }
    if (tok.startsWith("[")) {
      const inner = tok.slice(1, -1);
      const eq = inner.indexOf("=");
      if (eq < 0) return node.hasAttribute(inner);
      const attr = inner.slice(0, eq).trim();
      const expected = inner
        .slice(eq + 1)
        .trim()
        .replace(/^["']|["']$/g, "");
      return node.getAttribute(attr) === expected;
    }
    return false;
  });
}

function splitSelectorChain(branch) {
  const parts = [];
  let cur = "";
  let bracketDepth = 0;
  let quote = null;
  for (let i = 0; i < branch.length; i += 1) {
    const ch = branch[i];
    if (quote) {
      cur += ch;
      if (ch === quote) quote = null;
      continue;
    }
    if (ch === '"' || ch === "'") {
      quote = ch;
      cur += ch;
      continue;
    }
    if (ch === "[") bracketDepth += 1;
    else if (ch === "]" && bracketDepth > 0) bracketDepth -= 1;
    if (bracketDepth === 0 && /\s/.test(ch)) {
      if (cur) {
        parts.push(cur);
        cur = "";
      }
      continue;
    }
    cur += ch;
  }
  if (cur) parts.push(cur);
  return parts;
}

function matchesSelector(node, selector) {
  return selector.split(",").some((branch) => {
    const parts = splitSelectorChain(branch.trim());
    if (!parts.length || !matchesSimpleSelector(node, parts[parts.length - 1])) return false;
    let cur = node.parentNode;
    for (let i = parts.length - 2; i >= 0; i -= 1) {
      while (cur && !matchesSimpleSelector(cur, parts[i])) cur = cur.parentNode;
      if (!cur) return false;
      cur = cur.parentNode;
    }
    return true;
  });
}

class DomElement {
  constructor(tagName) {
    this.nodeType = 1;
    this.tagName = tagName.toUpperCase();
    this.attrs = new Map();
    this.childNodes = [];
    this.parentNode = null;
    this._text = "";
    this.value = "";
    this.disabled = false;
    this.style = {};
    this.scrollTop = 0;
    this.clientHeight = 240;
    this.rowHeight = 36;
  }

  get isConnected() {
    let cur = this;
    while (cur.parentNode) cur = cur.parentNode;
    return cur.tagName === "DOCUMENT";
  }

  get open() {
    return this.hasAttribute("open");
  }
  set open(val) {
    if (val) this.setAttribute("open", "");
    else this.removeAttribute("open");
  }

  showModal() {
    this.open = true;
  }
  close() {
    this.open = false;
  }

  get hidden() {
    return this.hasAttribute("hidden");
  }
  set hidden(val) {
    if (val) {
      if (this._doc?.activeElement && this.contains(this._doc.activeElement)) {
        this._doc.activeElement = this._doc.body || null;
      }
      this.setAttribute("hidden", "");
    } else {
      this.removeAttribute("hidden");
    }
  }

  get className() {
    return this.attrs.get("class") ?? "";
  }
  set className(val) {
    this.attrs.set("class", String(val));
  }

  get attributes() {
    return [...this.attrs.entries()].map(([name, value]) => ({ name, value }));
  }

  get textContent() {
    return this.childNodes.map((c) => c.textContent).join("");
  }
  set textContent(val) {
    this.childNodes = [];
    const s = String(val);
    if (s.length > 0) {
      this.childNodes.push({
        nodeType: 3,
        textContent: s,
        parentNode: this,
        remove() {
          if (!this.parentNode) return;
          const idx = this.parentNode.childNodes.indexOf(this);
          if (idx >= 0) this.parentNode.childNodes.splice(idx, 1);
          this.parentNode = null;
        },
        cloneNode() {
          return { ...this, parentNode: null };
        },
      });
    }
  }

  get offsetHeight() {
    return this.rowHeight;
  }

  get offsetTop() {
    if (!this.parentNode) return 0;
    let y = 0;
    for (const sib of this.parentNode.childNodes) {
      if (sib === this) break;
      if (
        sib.nodeType === 1 &&
        !sib.hidden &&
        sib.getAttribute("data-permissions-filtered") !== "true"
      ) {
        y += sib.offsetHeight;
      }
    }
    return y;
  }

  get scrollHeight() {
    let total = 0;
    const sumVisible = (el) => {
      for (const ch of el.childNodes) {
        if (
          ch.nodeType !== 1 ||
          ch.hidden ||
          ch.getAttribute("data-permissions-filtered") === "true"
        ) {
          continue;
        }
        if (ch.tagName === "LI") total += ch.offsetHeight;
        else sumVisible(ch);
      }
    };
    sumVisible(this);
    return Math.max(this.clientHeight, total);
  }

  setAttribute(name, val) {
    this.attrs.set(name, String(val));
  }
  getAttribute(name) {
    return this.attrs.has(name) ? this.attrs.get(name) : null;
  }
  hasAttribute(name) {
    return this.attrs.has(name);
  }
  removeAttribute(name) {
    this.attrs.delete(name);
  }
  toggleAttribute(name, force) {
    const next = force === undefined ? !this.hasAttribute(name) : Boolean(force);
    if (next) this.setAttribute(name, "");
    else this.removeAttribute(name);
    return next;
  }

  appendChild(child) {
    if (child.parentNode) child.remove();
    child.parentNode = this;
    this.childNodes.push(child);
    return child;
  }

  insertBefore(child, ref) {
    if (!ref) return this.appendChild(child);
    if (child.parentNode) child.remove();
    const idx = this.childNodes.indexOf(ref);
    child.parentNode = this;
    if (idx < 0) this.childNodes.push(child);
    else this.childNodes.splice(idx, 0, child);
    return child;
  }

  remove() {
    if (!this.parentNode) return;
    if (this._doc?.activeElement && this.contains(this._doc.activeElement)) {
      this._doc.activeElement = this._doc.body || null;
    }
    const idx = this.parentNode.childNodes.indexOf(this);
    if (idx >= 0) this.parentNode.childNodes.splice(idx, 1);
    this.parentNode = null;
  }

  replaceChildren(...nodes) {
    for (const old of this.childNodes) old.parentNode = null;
    this.childNodes = [];
    this._text = "";
    for (const n of nodes) this.appendChild(n);
  }

  cloneNode(deep = false) {
    const copy = new DomElement(this.tagName);
    for (const [k, v] of this.attrs.entries()) copy.attrs.set(k, v);
    copy._text = this._text;
    copy.value = this.value;
    copy.disabled = this.disabled;
    copy.rowHeight = this.rowHeight;
    copy.clientHeight = this.clientHeight;
    if (deep) {
      for (const ch of this.childNodes) copy.appendChild(ch.cloneNode(true));
    }
    return copy;
  }

  contains(other) {
    for (let cur = other; cur; cur = cur.parentNode) {
      if (cur === this) return true;
    }
    return false;
  }

  matches(sel) {
    return matchesSelector(this, sel);
  }

  closest(sel) {
    for (let cur = this; cur; cur = cur.parentNode) {
      if (cur.nodeType === 1 && matchesSelector(cur, sel)) return cur;
    }
    return null;
  }

  querySelector(sel) {
    for (const ch of this.childNodes) {
      if (ch.nodeType !== 1) continue;
      if (matchesSelector(ch, sel)) return ch;
      const found = ch.querySelector(sel);
      if (found) return found;
    }
    return null;
  }

  querySelectorAll(sel) {
    const out = [];
    const walk = (node) => {
      for (const ch of node.childNodes) {
        if (ch.nodeType !== 1) continue;
        if (matchesSelector(ch, sel)) out.push(ch);
        walk(ch);
      }
    };
    walk(this);
    return out;
  }

  focus() {
    if (this._doc) this._doc.activeElement = this;
  }
}

class HTMLFormElement extends DomElement {
  constructor() {
    super("form");
  }
}

function el(doc, tag, attrs = {}, children = []) {
  const node = tag.toLowerCase() === "form" ? new HTMLFormElement() : new DomElement(tag);
  node._doc = doc;
  for (const [k, v] of Object.entries(attrs)) {
    if (v === null || v === undefined || v === false) continue;
    if (k === "textContent") node.textContent = v;
    else if (k === "value") node.value = String(v);
    else if (v === true) node.setAttribute(k, "");
    else node.setAttribute(k, String(v));
  }
  for (const ch of children) {
    ch._doc = doc;
    node.appendChild(ch);
  }
  return node;
}

function buildRuleRow(
  doc,
  {
    id,
    matcher,
    decision,
    isRoot = false,
    isBuiltin = false,
    isTemplate = false,
    badge = null,
  },
) {
  const ruleId = id || "";
  const isReadOnly = !isRoot && matcher === "@read-only";
  const choices = isReadOnly ? ["ask", "allow"] : ["deny", "ask", "allow"];
  const segBtns = choices.map((val) => {
    const label = val[0].toUpperCase() + val.slice(1);
    const chosen = decision === val;
    return el(doc, "button", {
      type: "button",
      class: "permissions__seg-btn",
      "data-permissions-rule-set": val,
      "data-permissions-matcher": matcher,
      "data-permissions-rule-id": ruleId,
      "data-chosen": chosen ? "" : false,
      "aria-pressed": chosen ? "true" : "false",
      textContent: label,
    });
  });

  const trailChildren = [];
  if (id) {
    trailChildren.push(
      el(doc, "button", {
        type: "button",
        class: "routines__icon-btn permissions__delete-btn",
        "data-permissions-rule-delete": id,
        "aria-label": "Delete rule",
        textContent: "×",
      }),
    );
  }

  const headChildren = [
    isRoot
      ? el(doc, "span", { class: "permissions__row-label", textContent: "All other shell commands" })
      : isReadOnly
        ? el(doc, "span", {
            class: "permissions__row-label",
            textContent: "Read-only shell commands",
          })
        : el(doc, "code", { class: "permissions__cmd-pattern", textContent: matcher }),
  ];
  if (badge) {
    headChildren.push(el(doc, "span", { class: "permissions__grant-note", textContent: badge }));
  }

  return el(
    doc,
    "li",
    {
      class: "permissions__rule-row",
      "data-permissions-rule-row": true,
      "data-permissions-filtered": "false",
      "data-permissions-matcher": matcher,
      "data-permissions-rule-id": id ? id : false,
      "data-permissions-builtin": isRoot || isBuiltin || isReadOnly ? "" : false,
      "data-permissions-root": isRoot ? "" : false,
      hidden: isTemplate,
    },
    [
      el(doc, "span", { class: "permissions__lead-slot" }, [
        el(doc, "span", { class: "permissions__verdict-dot", "data-decision": decision }),
      ]),
      el(doc, "div", { class: "permissions__row-main" }, [
        el(doc, "div", { class: "permissions__row-head" }, headChildren),
      ]),
      el(doc, "div", { class: "permissions__row-controls" }, [
        el(doc, "div", { class: "permissions__seg", role: "group" }, segBtns),
        el(doc, "span", { class: "permissions__trail-slot" }, trailChildren),
      ]),
    ],
  );
}

function serializePermanentText(rules) {
  const lines = [];
  for (const r of rules) {
    if (r.badge) continue;
    lines.push(`${r.decision} ${r.matcher}`);
  }
  return lines.join("\n");
}

function buildConsoleTree(doc, { scope = "agent:ash", rules = [], notice = "" }) {
  const effectiveRules =
    rules.length > 0
      ? rules
      : [{ id: null, matcher: "*", decision: "ask", isRoot: true, badge: null }];

  const agentPills = [
    ["ash", "Ash"],
    ["morgan", "Morgan"],
  ].map(([aid, name]) => {
    const s = `agent:${aid}`;
    return el(doc, "button", {
      type: "button",
      class: "routines__filter-pill",
      "data-permissions-scope": s,
      "data-permissions-agent": aid,
      "data-chosen": scope === s ? "" : false,
      textContent: name,
    });
  });

  const addSegBtns = ["deny", "ask", "allow"].map((val) =>
    el(doc, "button", {
      type: "button",
      class: "permissions__seg-btn",
      "data-permissions-add-decision": val,
      "data-chosen": val === "allow" ? "" : false,
      "aria-pressed": val === "allow" ? "true" : "false",
      textContent: val[0].toUpperCase() + val.slice(1),
    }),
  );

  const rowNodes = effectiveRules.map((r) => buildRuleRow(doc, r));
  rowNodes.push(
    buildRuleRow(doc, {
      id: "prule_template",
      matcher: "git status *",
      decision: "allow",
      isTemplate: true,
    }),
  );

  const textInitial = serializePermanentText(effectiveRules);

  return el(
    doc,
    "div",
    {
      class: "genesis__console routines__console permissions__console",
      "data-permissions-console": true,
      "data-permissions-view": "list",
      "data-permissions-active-scope": scope,
      "data-permissions-api-path": "/api/permissions",
      "data-permissions-rules-path": "/api/permissions/rules",
      "data-permissions-batch-path": "/api/permissions/rules/batch",
    },
    [
      el(doc, "header", { class: "permissions__header" }, [
        el(doc, "div", { class: "permissions__title-group" }, agentPills),
        el(doc, "div", { class: "permissions__header-right" }, [
          el(doc, "button", {
            type: "button",
            class: "routines__action permissions__mode-btn",
            "data-permissions-mode-toggle": true,
            "aria-pressed": "false",
            textContent: "Text",
          }),
          el(doc, "button", {
            type: "button",
            class: "genesis__close",
            "data-permissions-close": true,
            textContent: "×",
          }),
        ]),
      ]),
      el(doc, "p", {
        class: "routines__notice permissions__notice",
        "data-permissions-notice": true,
        hidden: !notice,
        textContent: notice,
      }),
      el(doc, "section", { class: "permissions__panel", "data-permissions-panel": "rules" }, [
        el(
          doc,
          "form",
          {
            class: "permissions__quick-add",
            "data-permissions-rule-form": true,
            "data-permissions-multiline": "false",
          },
          [
            el(doc, "textarea", {
              rows: "1",
              class: "permissions__bare-input permissions__quick-add-input",
              "data-permissions-input-matcher": true,
              value: "",
            }),
            el(doc, "div", { class: "permissions__row-controls" }, [
              el(doc, "input", {
                type: "hidden",
                "data-permissions-input-decision": true,
                value: "allow",
              }),
              el(doc, "div", { class: "permissions__seg" }, addSegBtns),
              el(doc, "button", {
                type: "submit",
                class: "routines__action permissions__add-btn",
                "data-permissions-add-submit": true,
                "data-permissions-batch-count": "",
                textContent: "Add",
              }),
            ]),
          ],
        ),
        el(
          doc,
          "div",
          { class: "permissions__rules-scroll", "data-permissions-rules-scroll": true },
          [el(doc, "ul", { class: "permissions__rules-list", "data-permissions-rules-list": true }, rowNodes)],
        ),
        el(doc, "form", { class: "permissions__simulator", "data-permissions-sim-form": true }, [
          el(doc, "div", {
            class: "permissions__sim-result",
            "data-permissions-sim-result": true,
            hidden: true,
          }),
          el(doc, "input", {
            type: "text",
            class: "permissions__bare-input permissions__sim-input",
            "data-permissions-sim-input": true,
            value: "",
          }),
        ]),
      ]),
      el(
        doc,
        "section",
        {
          class: "permissions__text-panel",
          "data-permissions-text-panel": true,
          hidden: true,
        },
        [
          el(doc, "textarea", {
            class: "permissions__bare-input permissions__text-editor",
            "data-permissions-text-editor": true,
            value: textInitial,
          }),
          el(doc, "footer", { class: "permissions__text-footer" }, [
            el(doc, "span", {
              class: "permissions__text-hint",
              "data-permissions-text-meta": true,
              textContent: "1 rule per line · allow | ask | deny <pattern>",
            }),
            el(
              doc,
              "div",
              {
                class: "permissions__discard-guard",
                "data-permissions-discard-guard": true,
                hidden: true,
              },
              [
                el(doc, "span", { textContent: "Unsaved changes in text editor." }),
                el(doc, "button", {
                  type: "button",
                  class: "routines__confirm-yes",
                  "data-permissions-discard-confirm": true,
                  textContent: "Discard",
                }),
                el(doc, "button", {
                  type: "button",
                  class: "routines__confirm-keep",
                  "data-permissions-discard-cancel": true,
                  textContent: "Keep editing",
                }),
              ],
            ),
            el(doc, "div", { class: "permissions__text-actions" }, [
              el(doc, "button", {
                type: "button",
                class: "routines__action",
                "data-permissions-text-cancel": true,
                textContent: "Cancel",
              }),
              el(doc, "button", {
                type: "button",
                class: "routines__action routines__action--primary",
                "data-permissions-text-save": true,
                textContent: "Save",
              }),
            ]),
          ]),
        ],
      ),
    ],
  );
}

function createHarness(initialRules) {
  let nowMs = 10_000;
  let windowFocused = true;
  let docHidden = false;
  let selectionText = "";
  let queueRaf = false;
  const pendingRafs = [];
  const docRoot = new DomElement("document");
  docRoot.activeElement = null;
  docRoot.hasFocus = () => windowFocused;
  Object.defineProperty(docRoot, "hidden", {
    get: () => docHidden,
    configurable: true,
  });
  const body = el(docRoot, "body");
  docRoot.appendChild(body);
  docRoot.body = body;
  docRoot.activeElement = body;

  let serverScope = "agent:ash";
  let serverRules = initialRules.map((r) => ({ ...r }));

  const streamEl = el(docRoot, "section", { class: "stream", "data-stream": true });
  const souffleForm = el(docRoot, "form", { "data-souffle": true }, [
    el(docRoot, "textarea", { "data-composer-message": true, value: "" }),
    el(docRoot, "button", { type: "submit", "data-composer-submit": true, textContent: "Send" }),
  ]);
  body.appendChild(streamEl);
  body.appendChild(souffleForm);

  const dialog = el(docRoot, "dialog", {
    class: "permissions__dialog",
    "data-permissions-dialog": true,
    "data-permissions-ui-path": "/ui/permissions",
    open: true,
  });
  dialog.appendChild(buildConsoleTree(docRoot, { scope: serverScope, rules: serverRules }));
  body.appendChild(dialog);

  const mutationCallbacks = [];
  class FakeMutationObserver {
    constructor(cb) {
      this.cb = cb;
      mutationCallbacks.push(cb);
    }
    observe() {}
  }

  const windowListeners = new Map();

  const listeners = new Map();
  docRoot.addEventListener = (type, fn) => {
    const arr = listeners.get(type) || [];
    arr.push(fn);
    listeners.set(type, arr);
  };
  docRoot.querySelector = (s) => body.querySelector(s);
  docRoot.querySelectorAll = (s) => body.querySelectorAll(s);

  const sseHandlers = new Map();
  const calls = {
    getHtml: [],
    postJson: [],
    sendJson: [],
    switchedAgent: [],
  };

  let nextPostHandler = null;
  let nextDeleteHandler = null;

  const emitSse = async (name, payload = {}) => {
    for (const fn of sseHandlers.get(name) || []) {
      await fn(payload);
    }
  };

  const sandbox = {
    Element: DomElement,
    HTMLFormElement,
    CSS: { supports: () => true },
    Date: { now: () => nowMs },
    console,
    setTimeout: (fn) => {
      fn();
      return 1;
    },
    clearTimeout: () => {},
    requestAnimationFrame: (fn) => {
      if (queueRaf) {
        pendingRafs.push(fn);
        return pendingRafs.length;
      }
      fn();
      return 1;
    },
    encodeURIComponent,
    URLSearchParams,
    document: docRoot,
    MutationObserver: FakeMutationObserver,
    window: {
      CSS: { escape: (s) => String(s) },
      matchMedia: () => ({ matches: false }),
      getSelection: () => ({
        isCollapsed: selectionText.length === 0,
        toString: () => selectionText,
      }),
      addEventListener: (type, fn) => {
        const arr = windowListeners.get(type) || [];
        arr.push(fn);
        windowListeners.set(type, arr);
      },
    },
    cosmosRoot: () => body,
    cosmosData: () => "",
    closeCreateMenu: () => {},
    closeOtherConsoles: () => {},
    switchCosmosToAgent: async (aid) => {
      calls.switchedAgent.push(aid);
    },
    followOrbit: () => {},
    forwardMeridianBackdropClick: () => {},
    refreshStream: async () => {},
    streamRegion: () => streamEl,
    onEvent: (name, fn) => {
      const arr = sseHandlers.get(name) || [];
      arr.push(fn);
      sseHandlers.set(name, arr);
    },
    getHtml: async (url) => {
      calls.getHtml.push(url);
      const qIdx = url.indexOf("?");
      const params = new URLSearchParams(qIdx >= 0 ? url.slice(qIdx + 1) : "");
      const scope = params.get("scope") || serverScope;
      const notice = params.get("notice") || "";
      const wrapper = new DomElement("div");
      wrapper._doc = docRoot;
      wrapper.appendChild(
        buildConsoleTree(docRoot, {
          scope,
          rules: scope === "agent:ash" ? serverRules : [],
          notice,
        }),
      );
      return wrapper;
    },
    postJson: async (url, payload) => {
      calls.postJson.push({ url, payload });
      if (nextPostHandler) {
        const fn = nextPostHandler;
        nextPostHandler = null;
        return await fn(url, payload);
      }
      return { ok: true, status: 200, json: { ok: true } };
    },
    sendJson: async (method, url) => {
      calls.sendJson.push({ method, url });
      if (method === "DELETE" && nextDeleteHandler) {
        const fn = nextDeleteHandler;
        nextDeleteHandler = null;
        return await fn(url);
      }
      return { ok: true, status: 200, json: { ok: true } };
    },
  };

  vm.createContext(sandbox);
  vm.runInContext(
    `${JS10}\n${JS97}\nwirePermissions();\nglobalThis.__focusComposerMessage = focusComposerMessage;`,
    sandbox,
  );

  const notifyAddedNode = (node) => {
    for (const cb of mutationCallbacks) {
      cb([{ addedNodes: [node] }]);
    }
  };

  const dispatchDoc = async (type, eventInit) => {
    let prevented = false;
    const ev = {
      type,
      shiftKey: false,
      ctrlKey: false,
      metaKey: false,
      altKey: false,
      isComposing: false,
      ...eventInit,
      get defaultPrevented() {
        return prevented;
      },
      preventDefault() {
        prevented = true;
      },
    };
    for (const fn of listeners.get(type) || []) {
      await fn(ev);
    }
    return ev;
  };

  return {
    docRoot,
    dialog,
    streamEl,
    souffleForm,
    notifyAddedNode,
    focusComposerMessage: () => sandbox.__focusComposerMessage(),
    calls,
    emitSse,
    dispatchDoc,
    dispatchWindow: async (type, eventInit = {}) => {
      for (const fn of windowListeners.get(type) || []) {
        await fn({ type, ...eventInit });
      }
    },
    setWindowFocused: (focused) => {
      windowFocused = Boolean(focused);
    },
    setDocumentHidden: (hidden) => {
      docHidden = Boolean(hidden);
    },
    setSelectionText: (text) => {
      selectionText = String(text ?? "");
    },
    setQueueRaf: (queued) => {
      queueRaf = Boolean(queued);
    },
    flushRafs: () => {
      while (pendingRafs.length > 0) {
        const batch = pendingRafs.splice(0);
        for (const fn of batch) fn();
      }
    },
    advanceTime: (ms) => {
      nowMs += ms;
    },
    setServerRules: (next) => {
      serverRules = next.map((r) => ({ ...r }));
    },
    onNextPost: (fn) => {
      nextPostHandler = fn;
    },
    onNextDelete: (fn) => {
      nextDeleteHandler = fn;
    },
  };
}

async function main() {
  // Build 100 alphabetical rules (`rule-000 *` .. `rule-099 *`) + root wildcard `*`
  const hundredRules = [];
  for (let i = 0; i < 100; i += 1) {
    const pad = String(i).padStart(3, "0");
    hundredRules.push({
      id: `prule-${pad}`,
      matcher: `rule-${pad} *`,
      decision: "allow",
      isRoot: false,
      badge: null,
    });
  }
  hundredRules.push({ id: null, matcher: "*", decision: "ask", isRoot: true, badge: null });

  const h = createHarness(hundredRules);
  const consoleEl = () => h.dialog.querySelector("[data-permissions-console]");
  const scrollEl = () => h.dialog.querySelector("[data-permissions-rules-scroll]");

  // --- 1. Optimistic middle-of-list toggle (`rule-050 *`: allow -> ask) keeps exact scrollTop & focus! ---
  scrollEl().scrollTop = 1420;
  const row50 = h.dialog.querySelector('li[data-permissions-matcher="rule-050 *"]');
  assert.ok(row50, "rule-050 * row exists");
  const askBtn50 = row50.querySelector('button[data-permissions-rule-set="ask"]');
  askBtn50.focus();

  h.onNextPost(async (_url, payload) => {
    // Server broadcasts `permissions.updated` over SSE while or right as POST finishes!
    hundredRules[50].decision = payload.effect;
    h.setServerRules(hundredRules);
    await h.emitSse("permissions.updated", {});
    return {
      ok: true,
      status: 200,
      json: { ok: true, rule: { id: "prule-050", matcher: "rule-050 *", effect: "ask" } },
    };
  });

  await h.dispatchDoc("click", { target: askBtn50 });

  assert.equal(h.calls.postJson.length, 1);
  assert.equal(h.calls.postJson[0].payload.matcher, "rule-050 *");
  assert.equal(h.calls.postJson[0].payload.effect, "ask");
  assert.equal(
    h.calls.getHtml.length,
    0,
    "in-place rule toggle must NOT reload /ui/permissions or replace list DOM",
  );
  assert.equal(
    scrollEl().scrollTop,
    1420,
    "scrollTop must remain at 1420 when toggling a rule in the middle of the list",
  );
  assert.equal(
    h.docRoot.activeElement,
    askBtn50,
    "keyboard focus must stay on the clicked segment button",
  );
  assert.equal(
    row50.querySelector(".permissions__verdict-dot").getAttribute("data-decision"),
    "ask",
  );
  assert.equal(askBtn50.hasAttribute("data-chosen"), true);

  // Optimistic rollback when server returns 500 error:
  const denyBtn50 = row50.querySelector('button[data-permissions-rule-set="deny"]');
  h.onNextPost(async () => ({
    ok: false,
    status: 500,
    json: { detail: "Simulated write error." },
  }));
  await h.dispatchDoc("click", { target: denyBtn50 });
  assert.equal(scrollEl().scrollTop, 1420);
  assert.equal(
    row50.querySelector(".permissions__verdict-dot").getAttribute("data-decision"),
    "ask",
    "failed toggle must roll back to previous decision (`ask`)",
  );
  assert.equal(
    h.dialog.querySelector("[data-permissions-notice]").textContent,
    "Simulated write error.",
  );

  assert.equal(
    h.calls.getHtml.length,
    1,
    "failed toggle fetches only the SSR notice fragment without replacing the rules list",
  );
  h.calls.getHtml.length = 0;

  // Optimistic middle-of-list delete (`rule-051 *`) keeps exact scrollTop:
  const row51 = h.dialog.querySelector('li[data-permissions-matcher="rule-051 *"]');
  const delBtn51 = row51.querySelector("button[data-permissions-rule-delete]");
  h.onNextDelete(async () => {
    const idx = hundredRules.findIndex((r) => r.id === "prule-051");
    if (idx >= 0) hundredRules.splice(idx, 1);
    h.setServerRules(hundredRules);
    await h.emitSse("permissions.updated", {});
    return { ok: true, status: 200, json: { ok: true } };
  });
  await h.dispatchDoc("click", { target: delBtn51 });
  assert.equal(h.calls.getHtml.length, 0, "in-place delete must not reload /ui/permissions");
  assert.equal(scrollEl().scrollTop, 1420, "scrollTop must remain at 1420 after deleting row 51");
  assert.equal(h.dialog.querySelector('li[data-permissions-matcher="rule-051 *"]'), null);

  // Root wildcard (`All other shell commands`) stamps newly created rule id, and `×` resets to default `ask`:
  const rootRow = h.dialog.querySelector("li[data-permissions-root]");
  const rootDenyBtn = rootRow.querySelector('button[data-permissions-rule-set="deny"]');
  h.onNextPost(async () => ({
    ok: true,
    status: 201,
    json: { ok: true, rule: { id: "prule-root-99", matcher: "*", effect: "deny" } },
  }));
  await h.dispatchDoc("click", { target: rootDenyBtn });
  assert.equal(rootRow.getAttribute("data-permissions-rule-id"), "prule-root-99");
  const rootDelBtn = rootRow.querySelector("button[data-permissions-rule-delete]");
  assert.ok(rootDelBtn, "custom root rule should get a delete/reset button");
  await h.dispatchDoc("click", { target: rootDelBtn });
  assert.equal(
    rootRow.querySelector(".permissions__verdict-dot").getAttribute("data-decision"),
    "ask",
    "deleting root override row must reset All other shell commands to default Ask in place",
  );
  assert.equal(rootRow.hasAttribute("data-permissions-rule-id"), false);

  // --- 2. Live discrete filter in `+` (single line) & SSE scroll/filter preservation ---
  const quickInput = () => h.dialog.querySelector("[data-permissions-input-matcher]");
  quickInput().value = "rule-07";
  await h.dispatchDoc("input", { target: quickInput() });

  const row70 = h.dialog.querySelector('li[data-permissions-matcher="rule-070 *"]');
  const row10 = h.dialog.querySelector('li[data-permissions-matcher="rule-010 *"]');
  assert.equal(row70.getAttribute("data-permissions-filtered"), "false");
  assert.equal(row10.getAttribute("data-permissions-filtered"), "true");
  assert.equal(
    h.dialog.querySelector("li[data-permissions-root]").getAttribute("data-permissions-filtered"),
    "false",
    "root wildcard row must remain visible while filtering",
  );

  // Advance past local SSE suppression window and fire an external SSE `permissions.updated`:
  scrollEl().scrollTop = 216;
  h.advanceTime(5_000);
  await h.emitSse("permissions.updated", {});
  assert.equal(h.calls.getHtml.length, 1, "external SSE event refreshes console");
  assert.equal(scrollEl().scrollTop, 216, "external SSE refresh must preserve scrollTop");
  assert.equal(quickInput().value, "rule-07", "external SSE refresh must preserve active filter");
  assert.equal(
    h.dialog
      .querySelector('li[data-permissions-matcher="rule-010 *"]')
      .getAttribute("data-permissions-filtered"),
    "true",
    "re-rendered rows must stay filtered after SSE refresh",
  );

  // --- 3. Multi-line Quick-Add (`+`) batch upsert, error preservation, and reveal-scroll on success ---
  quickInput().value = "# CI checks\ncargo check\nallow cargo clippy *\ndeny cargo publish";
  await h.dispatchDoc("input", { target: quickInput() });
  assert.equal(
    h.dialog
      .querySelector('li[data-permissions-matcher="rule-010 *"]')
      .getAttribute("data-permissions-filtered"),
    "false",
    "switching `+` to multi-line staging clears single-line filtering",
  );
  const addSubmitBtn = () => h.dialog.querySelector("[data-permissions-add-submit]");
  assert.equal(
    addSubmitBtn().getAttribute("data-permissions-batch-count"),
    "3",
    "submit button must expose staged rule count via CSS attr()",
  );

  // Validation failure preserves user's multi-line input!
  h.onNextPost(async () => ({
    ok: false,
    status: 400,
    json: { detail: 'Line 4: conflicting verdict for "cargo publish *"' },
  }));
  const quickForm = () => h.dialog.querySelector("[data-permissions-rule-form]");
  await h.dispatchDoc("submit", { target: quickForm() });
  assert.equal(
    quickInput().value,
    "# CI checks\ncargo check\nallow cargo clippy *\ndeny cargo publish",
    "validation error must NEVER wipe user input in `+`",
  );
  assert.ok(
    h.dialog.querySelector("[data-permissions-notice]").textContent.includes("Line 4"),
  );

  // Successful batch upsert clears `+`, refreshes, scrolls to `first_matcher`, and pulses `data-just-saved`:
  h.onNextPost(async (url, payload) => {
    assert.equal(url, "/api/permissions/rules/batch");
    assert.equal(payload.mode, "upsert");
    assert.equal(payload.default_effect, "allow");
    hundredRules.splice(55, 0, {
      id: "prule-new-mid",
      matcher: "rule-055b *",
      decision: "allow",
      isRoot: false,
      badge: null,
    });
    h.setServerRules(hundredRules);
    return {
      ok: true,
      status: 200,
      json: {
        ok: true,
        mode: "upsert",
        applied_count: 3,
        first_matcher: "rule-055b *",
      },
    };
  });
  scrollEl().scrollTop = 0;
  await h.dispatchDoc("submit", { target: quickForm() });
  assert.equal(quickInput().value, "", "successful batch add clears `+`");
  const insertedRow = h.dialog.querySelector('li[data-permissions-matcher="rule-055b *"]');
  assert.ok(insertedRow, "inserted rule rendered");
  assert.equal(insertedRow.hasAttribute("data-glow"), true);
  assert.ok(
    scrollEl().scrollTop > 1000,
    `scroll container must scroll down to reveal inserted rule (got scrollTop=${scrollEl().scrollTop})`,
  );

  // --- 4. `List <-> Text` mode, inline dirty guard (zero confirm()), and Ctrl+Enter `Save` (`replace`) ---
  const modeBtn = () => h.dialog.querySelector("[data-permissions-mode-toggle]");
  await h.dispatchDoc("click", { target: modeBtn() });
  assert.equal(consoleEl().getAttribute("data-permissions-view"), "text");
  assert.equal(h.dialog.querySelector("[data-permissions-text-panel]").hidden, false);
  assert.equal(h.dialog.querySelector('[data-permissions-panel="rules"]').hidden, true);

  const textEditor = () => h.dialog.querySelector("[data-permissions-text-editor]");
  assert.ok(
    textEditor().value.includes("ask rule-050 *"),
    "entering Text mode must serialize live DOM state including prior optimistic edits",
  );

  // Dirty draft -> clicking another agent pill (`agent:morgan`) triggers inline guard instead of discarding!
  textEditor().value = "allow git status *\ndeny rm -rf *\nask *";
  await h.dispatchDoc("input", { target: textEditor() });

  const morganPill = h.dialog.querySelector('button[data-permissions-scope="agent:morgan"]');
  await h.dispatchDoc("click", { target: morganPill });
  assert.equal(
    h.calls.switchedAgent.length,
    0,
    "switching agent while Text editor is dirty must be blocked until confirmed",
  );
  const guardEl = () => h.dialog.querySelector("[data-permissions-discard-guard]");
  assert.equal(guardEl().hidden, false, "inline discard guard must appear");

  // `Keep editing` hides guard and keeps user's draft intact:
  await h.dispatchDoc("click", {
    target: h.dialog.querySelector("[data-permissions-discard-cancel]"),
  });
  assert.equal(guardEl().hidden, true);
  assert.equal(textEditor().value, "allow git status *\ndeny rm -rf *\nask *");

  // Validation error on `Save` keeps user in Text mode with draft intact:
  h.onNextPost(async () => ({
    ok: false,
    status: 400,
    json: { detail: "Line 2: invalid rule" },
  }));
  await h.dispatchDoc("keydown", {
    target: textEditor(),
    key: "Enter",
    ctrlKey: true,
  });
  assert.equal(consoleEl().getAttribute("data-permissions-view"), "text");
  assert.equal(textEditor().value, "allow git status *\ndeny rm -rf *\nask *");
  assert.equal(h.dialog.querySelector("[data-permissions-notice]").textContent, "Line 2: invalid rule");

  // Successful `Save` (`Ctrl+Enter`) sends `mode: "replace"` and returns to `List` view at `scrollTop = 0`!
  h.onNextPost(async (url, payload) => {
    assert.equal(url, "/api/permissions/rules/batch");
    assert.equal(payload.mode, "replace");
    assert.equal(payload.default_effect, "allow");
    assert.equal(payload.text, "allow git status *\ndeny rm -rf *\nask *");
    h.setServerRules([
      { id: "p1", matcher: "git status *", decision: "allow", isRoot: false, badge: null },
      { id: "p2", matcher: "rm -rf *", decision: "deny", isRoot: false, badge: null },
      { id: null, matcher: "*", decision: "ask", isRoot: true, badge: null },
    ]);
    return {
      ok: true,
      status: 200,
      json: { ok: true, mode: "replace", applied_count: 2 },
    };
  });
  await h.dispatchDoc("keydown", {
    target: textEditor(),
    key: "Enter",
    ctrlKey: true,
  });
  assert.equal(consoleEl().getAttribute("data-permissions-view"), "list");
  assert.equal(scrollEl().scrollTop, 0);
  assert.ok(h.dialog.querySelector('li[data-permissions-matcher="git status *"]'));
  assert.ok(h.dialog.querySelector('li[data-permissions-matcher="rm -rf *"]'));

  // --- 5. Approval card auto-focus (`Approve once`) across Send-click, Modal-open, Typing guard, and Navigation ---
  const buildApprovalCard = (id) =>
    el(
      h.docRoot,
      "article",
      {
        class: "utterance utterance--agent vault-card permissions-card",
        "data-permission-approval-card": true,
        "data-permission-approval-id": id,
      },
      [
        el(
          h.docRoot,
          "div",
          { class: "permissions-card__summary" },
          [
            el(h.docRoot, "span", {
              class: "permissions-card__description",
              "data-permission-description": true,
              textContent: "Delete corrupted NetworkInsights files",
            }),
          ],
        ),
        el(
          h.docRoot,
          "div",
          {
            "data-permission-approve-path": `/api/permissions/approvals/${id}/approve`,
            "data-permission-reject-path": `/api/permissions/approvals/${id}/reject`,
          },
          [
            el(h.docRoot, "textarea", {
              "data-permission-approval-args": true,
              "data-permission-initial-args": "git status",
              value: "git status",
            }),
            el(h.docRoot, "button", {
              type: "button",
              "data-permission-approve-once": true,
              textContent: "Approve once",
            }),
            el(h.docRoot, "button", {
              type: "button",
              "data-permission-reject": true,
              textContent: "Reject",
            }),
          ],
        ),
      ],
    );

  // 5a. Card arrives WHILE Permissions modal is open: must NOT steal focus from modal AND must NOT burn `preq-modal`!
  const modalTarget = h.dialog.querySelector("[data-permissions-close]");
  modalTarget.focus();
  const cardWhileModal = buildApprovalCard("preq-modal");
  h.streamEl.appendChild(cardWhileModal);
  h.notifyAddedNode(cardWhileModal);
  assert.equal(
    h.docRoot.activeElement,
    modalTarget,
    "arriving card must not steal focus while a modal dialog is open",
  );

  // Closing the Permissions modal hands focus straight to `preq-modal`'s `Approve once` button (not empty composer)!
  await h.dispatchDoc("click", { target: modalTarget });
  assert.equal(h.dialog.open, false);
  const approveModalBtn = cardWhileModal.querySelector("button[data-permission-approve-once]");
  assert.equal(
    h.docRoot.activeElement,
    approveModalBtn,
    "closing modal with a pending approval card and empty composer must focus Approve once",
  );
  cardWhileModal.remove();

  // 5b. Operator sent a message by clicking `Send` (`activeElement` is `<button data-composer-submit>`, NOT body/composer):
  const sendBtn = h.souffleForm.querySelector("[data-composer-submit]");
  sendBtn.focus();
  const cardAfterSendClick = buildApprovalCard("preq-send-click");
  h.streamEl.appendChild(cardAfterSendClick);
  h.notifyAddedNode(cardAfterSendClick);
  const approveSendBtn = cardAfterSendClick.querySelector("button[data-permission-approve-once]");
  assert.equal(
    h.docRoot.activeElement,
    approveSendBtn,
    "Approve once must take focus even when activeElement was the clicked Send button",
  );

  // 5c. Re-entering conversation (`focusComposerMessage()` called by `navigate` / `focusAfterNavigation`):
  sendBtn.focus();
  assert.equal(h.focusComposerMessage(), true);
  assert.equal(
    h.docRoot.activeElement,
    approveSendBtn,
    "focusComposerMessage() on navigation must prefer Approve once while composer is empty",
  );

  // 5d. Operator typing draft in composer OR editing another input: arriving card must NOT steal focus!
  const composerEl = h.souffleForm.querySelector("[data-composer-message]");
  composerEl.value = "Actually do something else";
  composerEl.focus();
  const cardWhileTyping = buildApprovalCard("preq-typing");
  h.streamEl.appendChild(cardWhileTyping);
  h.notifyAddedNode(cardWhileTyping);
  assert.equal(
    h.docRoot.activeElement,
    composerEl,
    "arriving card must not steal focus when composer has non-empty draft",
  );

  composerEl.value = "";
  const argsTextarea = cardAfterSendClick.querySelector("[data-permission-approval-args]");
  argsTextarea.focus();
  const cardWhileEditingCmd = buildApprovalCard("preq-editing-cmd");
  h.streamEl.appendChild(cardWhileEditingCmd);
  h.notifyAddedNode(cardWhileEditingCmd);
  assert.equal(
    h.docRoot.activeElement,
    argsTextarea,
    "arriving card must not steal focus while operator is editing another command textarea",
  );
  cardAfterSendClick.remove();
  cardWhileTyping.remove();
  cardWhileEditingCmd.remove();

  // 5e. Immediate Frame-0 focus (no 2-rAF blind gap when window is active):
  h.setQueueRaf(true);
  composerEl.value = "";
  composerEl.focus();
  const cardImmediate = buildApprovalCard("preq-immediate-frame0");
  h.streamEl.appendChild(cardImmediate);
  h.notifyAddedNode(cardImmediate);
  const approveImmediateBtn = cardImmediate.querySelector("button[data-permission-approve-once]");
  assert.equal(
    h.docRoot.activeElement,
    approveImmediateBtn,
    "arriving card must arm Approve once synchronously before any animation frame fires",
  );
  h.flushRafs();
  cardImmediate.remove();
  h.setQueueRaf(false);

  // 5f. Window visible (`document.hidden === false`) but OS-unfocused (`!document.hasFocus()`):
  //     must NOT burn `autoFocusedApprovals`; returning via Alt+Tab OR neutral click arms `Approve once`!
  await h.dispatchWindow("blur");
  h.setWindowFocused(false);
  h.setDocumentHidden(false);
  h.docRoot.activeElement = h.docRoot.body;
  const cardUnfocusedAltTab = buildApprovalCard("preq-unfocused-alt-tab");
  h.streamEl.appendChild(cardUnfocusedAltTab);
  h.notifyAddedNode(cardUnfocusedAltTab);
  assert.equal(
    h.docRoot.activeElement,
    h.docRoot.body,
    "arriving card must not focus or burn token while OS window is unfocused",
  );
  h.setWindowFocused(true);
  await h.dispatchWindow("focus");
  assert.equal(
    h.docRoot.activeElement,
    cardUnfocusedAltTab.querySelector("button[data-permission-approve-once]"),
    "returning to KrewOS via Alt+Tab must arm Approve once",
  );
  cardUnfocusedAltTab.remove();

  // Windows Chromium click-to-activate sequence: `window` focus fires, then `mousedown` blurs to `body`, then `click` lands on neutral stream!
  await h.dispatchWindow("blur");
  h.setWindowFocused(false);
  h.docRoot.activeElement = h.docRoot.body;
  const cardUnfocusedClick = buildApprovalCard("preq-unfocused-click");
  h.streamEl.appendChild(cardUnfocusedClick);
  h.notifyAddedNode(cardUnfocusedClick);
  h.setWindowFocused(true);
  await h.dispatchWindow("focus");
  await h.dispatchDoc("pointerdown", { target: h.streamEl, button: 0 });
  h.docRoot.activeElement = h.docRoot.body; // Browser mousedown default action clears focus to body
  h.setSelectionText("");
  await h.dispatchDoc("click", { target: h.streamEl, button: 0 });
  assert.equal(
    h.docRoot.activeElement,
    cardUnfocusedClick.querySelector("button[data-permission-approve-once]"),
    "clicking neutral window area to reactivate KrewOS must still leave Approve once focused",
  );
  cardUnfocusedClick.remove();

  // Window-activating drag that selects text must NOT steal focus away from selection!
  await h.dispatchWindow("blur");
  h.setWindowFocused(false);
  h.docRoot.activeElement = h.docRoot.body;
  const cardUnfocusedSelect = buildApprovalCard("preq-unfocused-select");
  h.streamEl.appendChild(cardUnfocusedSelect);
  h.notifyAddedNode(cardUnfocusedSelect);
  h.setWindowFocused(true);
  await h.dispatchWindow("focus");
  await h.dispatchDoc("pointerdown", { target: h.streamEl, button: 0 });
  h.docRoot.activeElement = h.docRoot.body;
  h.setSelectionText("selected log line");
  await h.dispatchDoc("click", { target: h.streamEl, button: 0 });
  assert.equal(
    h.docRoot.activeElement,
    h.docRoot.body,
    "drag-selecting text when activating the window must not collapse selection onto Approve once",
  );
  h.setSelectionText("");
  cardUnfocusedSelect.remove();

  // 5g. Active window passive clicks: clicking transcript leaves focus alone; clicking card body arms `Approve once`!
  h.advanceTime(1000);
  const cardPassive = buildApprovalCard("preq-passive-card-click");
  h.streamEl.appendChild(cardPassive);
  h.notifyAddedNode(cardPassive);
  const approvePassiveBtn = cardPassive.querySelector("button[data-permission-approve-once]");
  assert.equal(h.docRoot.activeElement, approvePassiveBtn);

  // User clicks/scrolls in transcript outside card -> focus drops to body and is NOT stolen back:
  h.docRoot.activeElement = h.docRoot.body;
  await h.dispatchDoc("pointerdown", { target: h.streamEl, button: 0 });
  await h.dispatchDoc("click", { target: h.streamEl, button: 0 });
  assert.equal(
    h.docRoot.activeElement,
    h.docRoot.body,
    "clicking outside the card in an already-focused window must not steal focus",
  );

  // Drag-selecting text inside the card must NOT steal focus:
  const descSpan = cardPassive.querySelector("[data-permission-description]");
  h.setSelectionText("NetworkInsights");
  await h.dispatchDoc("click", { target: descSpan, button: 0 });
  assert.equal(
    h.docRoot.activeElement,
    h.docRoot.body,
    "selecting text inside the approval card must not steal focus",
  );

  // Passive click (empty selection) on card body/description arms `Approve once`:
  h.setSelectionText("");
  await h.dispatchDoc("click", { target: descSpan, button: 0 });
  assert.equal(
    h.docRoot.activeElement,
    approvePassiveBtn,
    "clicking non-interactive area of approval card without selection must arm Approve once",
  );

  // Alt-Tabbing out while `Approve once` is armed, then clicking neutral window area to return, preserves `Approve once`:
  await h.dispatchWindow("blur");
  h.setWindowFocused(false);
  h.setWindowFocused(true);
  await h.dispatchWindow("focus");
  await h.dispatchDoc("pointerdown", { target: h.streamEl, button: 0 });
  h.docRoot.activeElement = h.docRoot.body;
  await h.dispatchDoc("click", { target: h.streamEl, button: 0 });
  assert.equal(
    h.docRoot.activeElement,
    approvePassiveBtn,
    "clicking back into KrewOS when Approve once already held focus before window blur must preserve Approve once",
  );
  cardPassive.remove();

  // 5h. FIFO multi-card queue & mouse-click resolution (including Safari/Firefox where button click leaves activeElement on body):
  const fifo1 = buildApprovalCard("preq-fifo-1");
  const fifo2 = buildApprovalCard("preq-fifo-2");
  h.streamEl.appendChild(fifo1);
  h.notifyAddedNode(fifo1);
  const fifoBtn1 = fifo1.querySelector("button[data-permission-approve-once]");
  const fifoBtn2 = fifo2.querySelector("button[data-permission-approve-once]");
  assert.equal(h.docRoot.activeElement, fifoBtn1);

  h.streamEl.appendChild(fifo2);
  h.notifyAddedNode(fifo2);
  assert.equal(
    h.docRoot.activeElement,
    fifoBtn1,
    "second arriving card must respect FIFO and keep focus on the first waiting card",
  );

  // Simulate Safari/Firefox pointer click on fifo1's `Approve once` where activeElement was `body`:
  h.docRoot.activeElement = h.docRoot.body;
  await h.dispatchDoc("click", { target: fifoBtn1, button: 0 });
  assert.equal(
    h.docRoot.activeElement,
    fifoBtn2,
    "resolving first card via mouse click must hand focus to the next waiting card in FIFO order",
  );

  // Resolving the last waiting card via mouse click (`Reject`) hands focus back to `Breathe a message…`:
  h.docRoot.activeElement = h.docRoot.body;
  const fifoReject2 = fifo2.querySelector("button[data-permission-reject]");
  await h.dispatchDoc("click", { target: fifoReject2, button: 0 });
  assert.equal(
    h.docRoot.activeElement,
    composerEl,
    "resolving last waiting card via mouse click must return focus to Breathe a message…",
  );

  // --- 6. Multi-grant approval card (`Always allow N rules` + preview hiding on command edit) ---
  const multiCmd = "pwd -P; test -d /workspace; command -v jq";
  const multiCard = el(
    h.docRoot,
    "article",
    {
      class: "utterance utterance--agent vault-card permissions-card",
      "data-permission-approval-card": true,
      "data-permission-approval-id": "preq-multi-grant",
    },
    [
      el(
        h.docRoot,
        "div",
        {
          "data-permission-approve-path": "/api/permissions/approvals/preq-multi-grant/approve",
          "data-permission-reject-path": "/api/permissions/approvals/preq-multi-grant/reject",
          "data-permission-suggested-matcher": "",
          "data-permission-suggested-matchers": "pwd *\ntest *\ncommand -v *",
        },
        [
          el(h.docRoot, "textarea", {
            "data-permission-approval-args": true,
            "data-permission-initial-args": multiCmd,
            value: multiCmd,
          }),
          el(h.docRoot, "div", { "data-permission-grant-preview": true }, [
            el(h.docRoot, "code", { textContent: "pwd *" }),
            el(h.docRoot, "code", { textContent: "test *" }),
            el(h.docRoot, "code", { textContent: "command -v *" }),
          ]),
          el(h.docRoot, "button", {
            type: "button",
            "data-permission-approve-once": true,
            textContent: "Approve once",
          }),
          el(h.docRoot, "button", {
            type: "button",
            "data-permission-approve-grant": true,
            textContent: "Always allow 3 rules",
          }),
          el(h.docRoot, "button", {
            type: "button",
            "data-permission-reject": true,
            textContent: "Reject",
          }),
        ],
      ),
    ],
  );
  h.streamEl.appendChild(multiCard);
  h.notifyAddedNode(multiCard);

  const multiArgs = multiCard.querySelector("[data-permission-approval-args]");
  const multiGrantBtn = multiCard.querySelector("button[data-permission-approve-grant]");
  const multiPreview = multiCard.querySelector("[data-permission-grant-preview]");
  assert.equal(multiGrantBtn.hidden, false);
  assert.equal(multiPreview.hidden, false);

  // Editing the command invalidates all pre-computed grants and hides both button + preview pills:
  multiArgs.value = `${multiCmd}; whoami`;
  await h.dispatchDoc("input", { target: multiArgs });
  assert.equal(multiGrantBtn.hidden, true, "editing command must hide Always allow N rules");
  assert.equal(multiPreview.hidden, true, "editing command must hide rule preview pills");

  // Reverting the edit restores both button + preview pills:
  multiArgs.value = multiCmd;
  await h.dispatchDoc("input", { target: multiArgs });
  assert.equal(multiGrantBtn.hidden, false, "reverting edit must restore Always allow N rules");
  assert.equal(multiPreview.hidden, false, "reverting edit must restore rule preview pills");

  // Clicking `Always allow 3 rules` submits atomic `grants` array (and `grant: null`):
  let capturedGrantBody = null;
  let capturedGrantUrl = null;
  h.onNextPost(async (url, payload) => {
    capturedGrantUrl = url;
    capturedGrantBody = payload;
    return { ok: true, status: 200, json: { ok: true } };
  });
  await h.dispatchDoc("click", { target: multiGrantBtn, button: 0 });
  assert.equal(capturedGrantUrl, "/api/permissions/approvals/preq-multi-grant/approve");
  assert.deepEqual(JSON.parse(JSON.stringify(capturedGrantBody)), {
    edited_command: null,
    grant: null,
    grants: [
      { matcher: "pwd *", ttl: "agent_permanent" },
      { matcher: "test *", ttl: "agent_permanent" },
      { matcher: "command -v *", ttl: "agent_permanent" },
    ],
  });

  // --- 7. Built-in `@read-only` row: optimistic Allow, stays unfiltered, serializes in Text mode, resets on delete ---
  const roHarness = createHarness([
    { id: "prule_cargo", matcher: "cargo *", decision: "allow", isRoot: false, badge: null },
    { id: null, matcher: "@read-only", decision: "ask", isRoot: false, isBuiltin: true, badge: null },
    { id: null, matcher: "*", decision: "ask", isRoot: true, isBuiltin: true, badge: null },
  ]);
  const roRow = roHarness.docRoot.querySelector('li[data-permissions-matcher="@read-only"]');
  assert.ok(roRow, "expected built-in @read-only row");
  assert.equal(roRow.hasAttribute("data-permissions-builtin"), true);
  assert.equal(roRow.hasAttribute("data-permissions-root"), false);
  assert.equal(
    roRow.querySelector('button[data-permissions-rule-set="deny"]'),
    null,
    "@read-only row must not render a Deny button",
  );

  // Clicking Ask when already on virtual default Ask is a no-op:
  const roAskBtn = roRow.querySelector('button[data-permissions-rule-set="ask"]');
  await roHarness.dispatchDoc("click", { target: roAskBtn, button: 0 });
  assert.equal(roHarness.calls.postJson.length, 0);

  // Quick-Add filtering keeps @read-only visible:
  const roQuickInput = roHarness.docRoot.querySelector("[data-permissions-input-matcher]");
  roQuickInput.value = "cargo";
  await roHarness.dispatchDoc("input", { target: roQuickInput });
  assert.equal(roRow.getAttribute("data-permissions-filtered"), "false");
  roQuickInput.value = "";
  await roHarness.dispatchDoc("input", { target: roQuickInput });

  // Clicking Allow posts { matcher: "@read-only", effect: "allow" } and stamps rule.id:
  roHarness.onNextPost(async (url, payload) => {
    assert.equal(url, "/api/permissions/rules");
    return {
      ok: true,
      status: 201,
      json: { ok: true, rule: { id: "prule_ro", matcher: payload.matcher, effect: payload.effect } },
    };
  });
  const roAllowBtn = roRow.querySelector('button[data-permissions-rule-set="allow"]');
  await roHarness.dispatchDoc("click", { target: roAllowBtn, button: 0 });
  assert.equal(roHarness.calls.postJson.length, 1);
  assert.equal(roHarness.calls.postJson[0].payload.matcher, "@read-only");
  assert.equal(roHarness.calls.postJson[0].payload.effect, "allow");
  const stampedRoId = roRow.getAttribute("data-permissions-rule-id");
  assert.equal(stampedRoId, "prule_ro", "expected stamped rule id after Allow");

  // Entering Text mode serializes `allow @read-only`:
  const roModeToggle = roHarness.docRoot.querySelector("[data-permissions-mode-toggle]");
  await roHarness.dispatchDoc("click", { target: roModeToggle, button: 0 });
  const roTextEditor = roHarness.docRoot.querySelector("[data-permissions-text-editor]");
  assert.equal(roTextEditor.value, "allow cargo *\nallow @read-only\nask *");
  await roHarness.dispatchDoc("click", { target: roModeToggle, button: 0 });

  // Deleting the saved `@read-only` rule resets the row in-place to `ask` without removing it from DOM:
  const roDelBtn = roRow.querySelector("button[data-permissions-rule-delete]");
  assert.ok(roDelBtn, "expected delete button on saved @read-only row");
  await roHarness.dispatchDoc("click", { target: roDelBtn, button: 0 });
  assert.equal(roHarness.calls.sendJson.length, 1);
  assert.equal(roHarness.calls.sendJson[0].method, "DELETE");
  assert.equal(roRow.isConnected, true, "@read-only builtin row must stay in DOM after reset");
  assert.equal(roRow.getAttribute("data-permissions-rule-id"), null);
  assert.equal(roRow.querySelector(".permissions__verdict-dot").getAttribute("data-decision"), "ask");
}

await main();
