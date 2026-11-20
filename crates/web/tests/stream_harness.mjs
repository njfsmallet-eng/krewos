/**
 * Executes the real `10_core.js` + `70_stream.js` + `80_souffle.js` against a small DOM with
 * scroll geometry and drives the stream: its pin to the latest lines, the user's previews meeting
 * the rows the server stored, in-place refreshes, and one live line per agent at work.
 */
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";
import { fileURLToPath } from "node:url";

const root = path.join(path.dirname(fileURLToPath(import.meta.url)), "..");
const source = (name) => fs.readFileSync(path.join(root, "src/js", name), "utf8");
const JS10 = source("10_core.js");
const JS70 = source("70_stream.js");
const JS80 = source("80_souffle.js");

const THREAD = "dm-nova";

/** Matches single compound selector (`tag`, `[a]`, `[a="v"]`, `.class`, `:modal`). */
function matchesCompound(node, compound) {
  if (!node || node.nodeType !== 1) return false;
  const tag = compound.match(/^[a-z][a-z0-9]*/i)?.[0];
  if (tag && node.tagName !== tag.toUpperCase()) return false;
  const parts = compound.match(/\[[^\]]+\]|\.[^.[\s:]+|:[a-z-]+/gi) || [];
  return (
    (Boolean(tag) || parts.length > 0) &&
    parts.every((part) => {
      if (part === ":modal") return node.tagName === "DIALOG" && node.hasAttribute("open");
      if (part.startsWith(":")) return false;
      if (part.startsWith(".")) return node.className.split(/\s+/).includes(part.slice(1));
      const inner = part.slice(1, -1);
      const eq = inner.indexOf("=");
      if (eq < 0) return node.hasAttribute(inner);
      return node.getAttribute(inner.slice(0, eq)) === inner.slice(eq + 1).replace(/^"|"$/g, "");
    })
  );
}

/** Matches comma-separated selectors with optional descendant combinators. */
function matches(node, selector) {
  return selector.split(",").some((one) => {
    const chain = one.trim().split(/\s+/).filter(Boolean);
    if (!chain.length || !matchesCompound(node, chain[chain.length - 1])) return false;
    let cursor = node.parentNode;
    for (let i = chain.length - 2; i >= 0; i -= 1) {
      while (cursor && !matchesCompound(cursor, chain[i])) cursor = cursor.parentNode;
      if (!cursor) return false;
      cursor = cursor.parentNode;
    }
    return true;
  });
}

function createRuntime({
  view = "/?agent=nova",
  reducedMotion = false,
  fakeClock = false,
  clipboardFail = false,
} = {}) {
  let nextFrameId = 1;
  const frames = [];
  const timers = [];
  let nextTimerId = 1;
  let nowMs = 1000;
  let elementCreations = 0;
  const scrolled = new Set();
  const mutationObservers = new Set();
  const resizeObservers = new Set();
  const resized = new Set();
  const handlers = new Map();
  const fetches = [];
  const clipboardWrites = [];
  let lastScrollBehavior = null;
  let activeElement = null;

  class TextNode {
    constructor(value) {
      this.nodeType = 3;
      this.parentNode = null;
      this.value = String(value);
    }
    get textContent() {
      return this.value;
    }
    set textContent(value) {
      this.value = String(value);
    }
    detach() {
      const parent = this.parentNode;
      if (!parent) return;
      parent.nodes = parent.nodes.filter((node) => node !== this);
      this.parentNode = null;
      changed(parent, [], [this]);
    }
    isEqualNode(other) {
      return !!other && other.nodeType === 3 && this.value === other.value;
    }
    cloneNode() {
      return new TextNode(this.value);
    }
  }

  class Element {
    constructor(tagName, height = 0) {
      this.tagName = tagName.toUpperCase();
      this.nodeType = 1;
      this.nodes = [];
      this.parentNode = null;
      this.attrs = new Map();
      this.listeners = new Map();
      this.height = height;
      this.clientHeight = 0;
      this.top = 0;
    }
    get children() {
      return this.nodes.filter((node) => node.nodeType === 1);
    }
    get textContent() {
      return this.nodes.map((node) => node.textContent).join("");
    }
    set textContent(value) {
      for (const child of [...this.nodes]) child.detach();
      const str = String(value);
      if (str.length > 0) this.insertBefore(new TextNode(str), null);
    }
    get className() {
      return this.attrs.get("class") ?? "";
    }
    set className(value) {
      this.attrs.set("class", String(value));
    }
    get open() {
      return this.hasAttribute("open");
    }
    set open(value) {
      this.toggleAttribute("open", Boolean(value));
    }
    getBoundingClientRect() {
      if (this.hasAttribute("data-stream")) {
        return { top: 0, bottom: this.clientHeight, height: this.clientHeight };
      }
      let topLevel = this;
      while (topLevel.parentNode && !topLevel.parentNode.hasAttribute("data-stream")) {
        topLevel = topLevel.parentNode;
      }
      const stream = topLevel.parentNode;
      if (stream && stream.hasAttribute("data-stream")) {
        let offset = 0;
        for (const sibling of stream.children) {
          if (sibling === topLevel) break;
          offset += sibling.height;
        }
        const h = this.height || topLevel.height;
        const top = offset - stream.scrollTop;
        return { top, bottom: top + h, height: h };
      }
      return { top: 0, bottom: this.height, height: this.height };
    }
    getAttribute(name) {
      return this.attrs.get(name) ?? null;
    }
    hasAttribute(name) {
      return this.attrs.has(name);
    }
    setAttribute(name, value) {
      this.attrs.set(name, String(value));
    }
    removeAttribute(name) {
      this.attrs.delete(name);
    }
    toggleAttribute(name, force) {
      const on = force === undefined ? !this.hasAttribute(name) : force;
      if (on) this.setAttribute(name, "");
      else this.removeAttribute(name);
      return on;
    }
    get attributes() {
      return [...this.attrs].map(([name, value]) => ({ name, value }));
    }
    matches(selector) {
      return matches(this, selector);
    }
    closest(selector) {
      for (let node = this; node; node = node.parentNode) {
        if (node.nodeType === 1 && matches(node, selector)) return node;
      }
      return null;
    }
    addEventListener(type, handler, opts) {
      const list = this.listeners.get(type) ?? [];
      list.push({ handler, once: Boolean(opts && opts.once) });
      this.listeners.set(type, list);
    }
    removeEventListener(type, handler) {
      const list = this.listeners.get(type);
      if (!list) return;
      this.listeners.set(
        type,
        list.filter((entry) => entry.handler !== handler),
      );
    }
    dispatch(type, extra = {}) {
      const list = [...(this.listeners.get(type) ?? [])];
      for (const entry of list) {
        if (entry.once) this.removeEventListener(type, entry.handler);
        entry.handler({ type, currentTarget: this, ...extra });
      }
    }
    cloneNode(deep = false) {
      const copy = new Element(this.tagName.toLowerCase(), this.height);
      for (const [name, value] of this.attrs) copy.attrs.set(name, value);
      if (deep) {
        for (const child of this.nodes) copy.append(child.cloneNode(true));
      }
      return copy;
    }
    focus(opts = {}) {
      this.lastFocusOpts = opts;
      activeElement = this;
    }
    setSelectionRange(start, end) {
      this.selectionStart = start;
      this.selectionEnd = end;
    }
    get scrollHeight() {
      return Math.max(
        this.clientHeight,
        this.children.reduce((sum, child) => sum + child.height, 0),
      );
    }
    get scrollTop() {
      return this.top;
    }
    set scrollTop(value) {
      const next = Math.min(Math.max(0, value), Math.max(0, this.scrollHeight - this.clientHeight));
      if (next === this.top) return;
      this.top = next;
      scrolled.add(this);
    }
    scrollTo({ top, behavior }) {
      lastScrollBehavior = behavior ?? "auto";
      this.scrollTop = top;
    }
    get isConnected() {
      let node = this;
      while (node.parentNode) node = node.parentNode;
      return node === body;
    }
    get childNodes() {
      return this.nodes;
    }
    get firstElementChild() {
      return this.children[0] ?? null;
    }
    get lastElementChild() {
      return this.children[this.children.length - 1] ?? null;
    }
    get nextElementSibling() {
      const siblings = this.parentNode?.children ?? [];
      return siblings[siblings.indexOf(this) + 1] ?? null;
    }
    contains(node) {
      for (let n = node; n; n = n.parentNode) if (n === this) return true;
      return false;
    }
    isEqualNode(other) {
      return (
        !!other &&
        this.tagName === other.tagName &&
        this.attrs.size === other.attrs.size &&
        [...this.attrs].every(([name, value]) => other.getAttribute(name) === value) &&
        this.nodes.length === other.childNodes.length &&
        this.nodes.every((child, i) => child.isEqualNode(other.childNodes[i]))
      );
    }
    descendants() {
      return this.children.flatMap((child) => [child, ...child.descendants()]);
    }
    querySelector(selector) {
      return this.descendants().find((node) => matches(node, selector)) ?? null;
    }
    querySelectorAll(selector) {
      return this.descendants().filter((node) => matches(node, selector));
    }
    append(...nodes) {
      for (const node of nodes) this.insertBefore(node, null);
    }
    insertBefore(rawNode, ref) {
      const node = typeof rawNode === "string" ? new TextNode(rawNode) : rawNode;
      node.detach();
      const at = ref ? this.nodes.indexOf(ref) : -1;
      if (at < 0) this.nodes.push(node);
      else this.nodes.splice(at, 0, node);
      node.parentNode = this;
      changed(this, [node], []);
      return node;
    }
    replaceChildren(...nodes) {
      for (const child of [...this.nodes]) child.detach();
      this.append(...nodes);
    }
    detach() {
      const parent = this.parentNode;
      if (!parent) return;
      if (activeElement && this.contains(activeElement)) activeElement = body;
      parent.nodes = parent.nodes.filter((child) => child !== this);
      this.parentNode = null;
      changed(parent, [], [this]);
    }
    remove() {
      this.detach();
    }
    replaceWith(node) {
      const parent = this.parentNode;
      if (!parent) return;
      parent.insertBefore(node, this);
      this.detach();
    }
    /** Layout: a line grows or shrinks (fonts, images, streamed words). */
    resize(height) {
      this.height = height;
      resized.add(this);
      if (this.parentNode) {
        resized.add(this.parentNode);
        this.parentNode.clamp();
      }
    }
    /** A shorter content clamps the scroll offset, as browsers do. */
    clamp() {
      this.scrollTop = this.top;
    }
  }

  class HTMLFormElement extends Element {}

  /** Records the change for observers and clamps the scroll of the changed container. */
  function changed(target, addedNodes, removedNodes) {
    target.clamp();
    for (const observer of mutationObservers) {
      if (observer.targets.some((t) => t.contains(target))) {
        observer.records.push({ type: "childList", target, addedNodes, removedNodes });
      }
    }
  }

  class MutationObserver {
    constructor(callback) {
      this.callback = callback;
      this.targets = [];
      this.records = [];
      mutationObservers.add(this);
    }
    observe(target) {
      this.targets.push(target);
    }
    disconnect() {
      this.targets = [];
      this.records = [];
    }
  }

  class ResizeObserver {
    constructor(callback) {
      this.callback = callback;
      this.targets = new Set();
      resizeObservers.add(this);
    }
    observe(target) {
      this.targets.add(target);
    }
    unobserve(target) {
      this.targets.delete(target);
    }
    disconnect() {
      this.targets.clear();
    }
  }

  const body = new Element("body");
  const cosmos = new Element("main");
  cosmos.setAttribute("data-cosmos", "");
  cosmos.setAttribute("data-view-href", view);
  cosmos.setAttribute("data-ui-stream-path", "/ui/stream");
  body.append(cosmos);
  const form = new HTMLFormElement("form");
  form.setAttribute("data-souffle", "");
  form.setAttribute("data-composer-thread-id", THREAD);
  const latestButton = new Element("button");
  latestButton.setAttribute("type", "button");
  latestButton.setAttribute("data-stream-latest", "");
  latestButton.setAttribute("hidden", "");
  form.append(latestButton);
  const composerMessage = new Element("textarea");
  composerMessage.setAttribute("data-composer-message", "");
  composerMessage.value = "";
  form.append(composerMessage);
  body.append(form);

  const document = {
    get activeElement() {
      return activeElement;
    },
    querySelector: (selector) => body.querySelector(selector),
    querySelectorAll: (selector) => body.querySelectorAll(selector),
    createElement: (tag) => {
      elementCreations += 1;
      return new Element(tag);
    },
    addEventListener: (type, handler) => body.addEventListener(type, handler),
  };

  const sandbox = {
    document,
    window: {
      location: { href: `http://localhost${view}` },
      matchMedia: () => ({ matches: reducedMotion }),
      navigator: {
        clipboard: {
          async writeText(value) {
            if (clipboardFail) throw new Error("clipboard denied");
            clipboardWrites.push(String(value));
          },
        },
      },
    },
    ...(fakeClock
      ? {
          performance: { now: () => nowMs },
          setTimeout(callback, delay) {
            const id = nextTimerId++;
            timers.push({ id, callback, due: nowMs + Math.max(0, Number(delay) || 0) });
            return id;
          },
          clearTimeout(id) {
            const idx = timers.findIndex((t) => t.id === id);
            if (idx >= 0) timers.splice(idx, 1);
          },
        }
      : {}),
    HTMLFormElement,
    URL,
    URLSearchParams,
    console,
    MutationObserver,
    ResizeObserver,
    requestAnimationFrame(callback) {
      const id = nextFrameId++;
      frames.push({ id, callback });
      return id;
    },
    cancelAnimationFrame(id) {
      const idx = frames.findIndex((entry) => entry.id === id);
      if (idx >= 0) frames.splice(idx, 1);
    },
    __fetchStream: (search) =>
      new Promise((resolve) => {
        fetches.push({ search, resolve });
      }),
    __onEvent(type, handler) {
      const list = handlers.get(type) ?? [];
      list.push(handler);
      handlers.set(type, list);
    },
  };
  vm.createContext(sandbox);
  const api = vm.runInContext(
    `(function () {
  "use strict";
  const cosmosRoot = () => document.querySelector("[data-cosmos]");
  ${JS10}
  let navigationTicket = 0;
  async function getHtml(path) {
    return __fetchStream(path);
  }
  const onEvent = __onEvent;
  ${JS70}
  ${JS80}
  return {
    pinStream,
    settleScroll,
    refreshStream,
    previewOwnWords,
    renderMarkdownBlocks,
    focusComposerMessage: typeof focusComposerMessage === "function" ? focusComposerMessage : null,
    modalOpen: typeof modalOpen === "function" ? modalOpen : null,
    navigateAway() {
      navigationTicket += 1;
    },
  };
})()`,
    sandbox,
  );

  /** One browser frame: scroll events, observers, then animation frames, until quiet. */
  function flush() {
    for (let round = 0; round < 20; round += 1) {
      let busy = false;
      for (const element of [...scrolled]) {
        scrolled.delete(element);
        element.dispatch("scroll");
        busy = true;
      }
      for (const observer of mutationObservers) {
        if (!observer.records.length) continue;
        const records = observer.records;
        observer.records = [];
        observer.callback(records);
        busy = true;
      }
      for (const observer of resizeObservers) {
        const entries = [...resized].filter((el) => observer.targets.has(el));
        if (!entries.length) continue;
        observer.callback(entries.map((target) => ({ target })));
        busy = true;
      }
      resized.clear();
      for (const entry of frames.splice(0)) {
        entry.callback(0);
        busy = true;
      }
      if (!busy) return;
    }
    throw new Error("frames never settle");
  }

  function emit(type, event) {
    for (const handler of handlers.get(type) ?? []) handler({ type, ...event });
  }

  function text(words) {
    const p = new Element("p");
    p.className = "utterance__text";
    p.textContent = words;
    return p;
  }

  /** A persisted agent line, as `/ui/stream` renders it. */
  function line(id, height, words = id) {
    const article = new Element("article", height);
    article.className = "utterance utterance--agent";
    article.setAttribute("data-chat-turn", "");
    article.setAttribute("data-assistant-message", "");
    article.setAttribute("data-message-id", id);
    article.setAttribute("data-assistant-agent-id", "nova");
    article.append(text(words));
    const actions = new Element("div");
    actions.className = "utterance__actions";
    const copy = new Element("button");
    copy.setAttribute("type", "button");
    copy.className = "utterance__copy";
    copy.setAttribute("data-utterance-copy", "");
    copy.setAttribute("data-utterance-markdown", words);
    const slot = new Element("span");
    slot.className = "meridian__glyph-slot";
    const glyph = new Element("svg");
    glyph.className = "meridian__glyph meridian__glyph--copy";
    glyph.setAttribute("aria-hidden", "true");
    slot.append(glyph);
    copy.append(slot);
    actions.append(copy);
    article.append(actions);
    return article;
  }

  /** A wrapped markdown code block with copy control, as SSR `render_markdown` emits it. */
  function codeBlock(codeText, lang = "") {
    const wrap = new Element("div");
    wrap.className = "markdown-code";
    const pre = new Element("pre");
    const code = new Element("code");
    if (lang) code.className = `language-${lang}`;
    code.textContent = codeText;
    pre.append(code);
    wrap.append(pre);
    const btn = new Element("button");
    btn.setAttribute("type", "button");
    btn.className = "markdown-code__copy";
    btn.setAttribute("data-code-copy", "");
    btn.setAttribute("aria-label", "Copy code");
    btn.setAttribute("title", "Copy code");
    const slot = new Element("span");
    slot.className = "meridian__glyph-slot";
    const glyph = new Element("svg");
    glyph.className = "meridian__glyph meridian__glyph--copy";
    glyph.setAttribute("aria-hidden", "true");
    slot.append(glyph);
    btn.append(slot);
    wrap.append(btn);
    return wrap;
  }

  /** A persisted user line, as `/ui/stream` renders it. */
  function userLine(id, words, height = 40) {
    const article = new Element("article", height);
    article.className = "utterance utterance--user";
    article.setAttribute("data-chat-turn", "");
    article.setAttribute("data-user-message", "");
    article.setAttribute("data-message-id", id);
    article.append(text(words));
    return article;
  }

  /** The live line of `agent` at work, as `/ui/stream` renders it. */
  function liveLine(agent, { phase, draftId, words, tool }, height = 60) {
    const article = new Element("article", height);
    article.className = "utterance utterance--agent utterance--live";
    article.setAttribute("data-live-agent", agent);
    article.setAttribute("data-assistant-agent-id", agent);
    article.setAttribute("data-live-phase", phase);
    article.setAttribute("aria-busy", "true");
    if (draftId) {
      article.setAttribute("data-draft", "");
      article.setAttribute("data-message-id", draftId);
      const draft = new Element("div");
      draft.className = "utterance__text utterance__text--markdown";
      draft.setAttribute("data-draft-text", "");
      draft.setAttribute("data-draft-markdown", words ?? "");
      draft.textContent = words ?? "";
      article.append(draft);
    }
    if (tool) {
      const run = new Element("p");
      run.className = "utterance__tool";
      run.textContent = tool;
      article.append(run);
    }
    return article;
  }

  function murmur(id, open, height = 30) {
    const details = new Element("details", height);
    details.setAttribute("data-murmur", "");
    details.setAttribute("data-murmur-id", id);
    const summary = new Element("summary");
    summary.className = "murmur__summary";
    details.append(summary);
    if (open) details.setAttribute("open", "");
    return details;
  }

  function diffPill(id, { height = 40, open = false } = {}) {
    const pill = new Element("div", height);
    pill.className = "workspace-edit-pill";
    pill.setAttribute("data-workspace-edit-pill", "");
    pill.setAttribute("data-workspace-edit-id", id);
    const details = new Element("details");
    details.className = "workspace-edit-pill__details";
    details.setAttribute("data-workspace-edit-details", "");
    details.setAttribute("data-workspace-edit-details-id", id);
    if (open) details.setAttribute("open", "");
    const summary = new Element("summary");
    summary.className = "workspace-edit-pill__summary";
    details.append(summary);
    pill.append(details);
    return pill;
  }

  function historyNav(cursor) {
    const nav = new Element("nav", 28);
    nav.className = "stream__history";
    nav.setAttribute("data-stream-history", "");
    const link = new Element("a");
    link.className = "stream__older";
    link.setAttribute("href", `/?agent=nova&before=${cursor}`);
    link.setAttribute("data-stream-older", "");
    link.setAttribute("data-before-cursor", cursor);
    link.textContent = "Earlier messages";
    nav.append(link);
    return nav;
  }

  function approvalCard(id, command = "git status") {
    const article = new Element("article", 96);
    article.className = "utterance utterance--agent vault-card permissions-card";
    article.setAttribute("data-permission-approval-card", "");
    article.setAttribute("data-permission-approval-id", id);
    const args = new Element("textarea");
    args.setAttribute("data-permission-approval-args", "");
    args.value = command;
    article.append(args);
    const btn = new Element("button");
    btn.setAttribute("type", "button");
    btn.setAttribute("data-permission-approve-once", "");
    btn.textContent = "Approve once";
    article.append(btn);
    return article;
  }

  /** A stream section `viewport` px tall holding `lines`. */
  function streamOf(lines, viewport = 300) {
    const stream = new Element("section");
    stream.setAttribute("data-stream", "");
    stream.setAttribute("data-stream-pinned", "");
    stream.setAttribute("data-stream-empty", lines.length ? "false" : "true");
    stream.setAttribute("data-stream-user-label", "You");
    stream.clientHeight = viewport;
    for (const l of lines) stream.append(Array.isArray(l) ? line(l[0], l[1]) : l);
    return stream;
  }

  function mount(stream) {
    body.append(stream);
    flush();
    return stream;
  }

  function shown() {
    return body.querySelector("[data-stream]");
  }

  /** The user scrolls the stream by hand. */
  function userScroll(stream, top) {
    stream.scrollTop = top;
    flush();
  }

  /** Answer the oldest stream fetch with `fresh`. */
  async function answerFetch(fresh) {
    const request = fetches.shift();
    assert.ok(request, "a stream fetch is pending");
    request.resolve({ querySelector: () => fresh });
    for (let i = 0; i < 20; i += 1) await Promise.resolve();
  }

  /** Run a refresh answered by `fresh`. */
  async function refreshWith(fresh) {
    const refresh = api.refreshStream();
    await answerFetch(fresh);
    await refresh;
    flush();
  }

  const end = (stream) => stream.scrollHeight - stream.clientHeight;
  const userLines = () => shown().querySelectorAll(".utterance--user");
  const latestControl = () => body.querySelector("[data-stream-latest]");
  const click = (target) => {
    body.dispatch("click", {
      target,
      button: 0,
      defaultPrevented: false,
      preventDefault() {},
    });
    flush();
  };

  const toggleDetails = (details, nextHeight, { resizeBeforeToggle = false } = {}) => {
    const summary = details.querySelector("summary") ?? details;
    const card = details.closest("[data-workspace-edit-pill]") ?? details;
    // 1. User clicks <summary> (default action has not flipped `open` yet).
    body.dispatch("click", {
      target: summary,
      button: 0,
      defaultPrevented: false,
      preventDefault() {},
    });
    // 2. Browser default action toggles `open` and updates layout height.
    details.open = !details.open;
    card.resize(nextHeight);
    if (resizeBeforeToggle) {
      // Simulate the browser race where ResizeObserver + rAF run before the queued `toggle` task.
      flush();
    }
    // 3. Browser dispatches non-bubbling `toggle` event on `<details>` (caught in capture phase).
    body.dispatch("toggle", { target: details });
    flush();
  };

  return {
    api,
    flush,
    emit,
    line,
    codeBlock,
    userLine,
    liveLine,
    murmur,
    diffPill,
    historyNav,
    approvalCard,
    streamOf,
    mount,
    shown,
    userScroll,
    answerFetch,
    refreshWith,
    end,
    fetches,
    userLines,
    latestControl,
    click,
    toggleDetails,
    clipboardWrites,
    composerMessage,
    cosmos,
    body,
    document,
    timers,
    get elementCreations() {
      return elementCreations;
    },
    resetElementCreations() {
      elementCreations = 0;
    },
    advanceClock(ms) {
      nowMs += ms;
      while (true) {
        const idx = timers.findIndex((t) => t.due <= nowMs);
        if (idx < 0) break;
        const [dueTimer] = timers.splice(idx, 1);
        dueTimer.callback();
      }
      flush();
    },
    get lastScrollBehavior() {
      return lastScrollBehavior;
    },
  };
}

const LONG = [
  ["a", 200],
  ["b", 200],
  ["c", 200],
];

const tests = {
  /* ---- pin: the latest lines stay in view ---- */

  view_load_shows_the_latest_lines() {
    const rt = createRuntime();
    const stream = rt.mount(rt.streamOf(LONG));
    rt.api.pinStream();
    assert.equal(stream.scrollTop, rt.end(stream));
  },

  late_growth_keeps_a_pinned_stream_on_its_latest_lines() {
    const rt = createRuntime();
    const stream = rt.mount(rt.streamOf(LONG));
    rt.api.pinStream();
    // Fonts load after the view swap: the last line reflows taller.
    stream.children[2].resize(320);
    rt.flush();
    assert.equal(stream.scrollTop, rt.end(stream));
    // A new line lands at the end.
    stream.append(rt.line("d", 150));
    rt.flush();
    assert.equal(stream.scrollTop, rt.end(stream));
  },

  reading_earlier_lines_is_never_interrupted() {
    const rt = createRuntime();
    const stream = rt.mount(rt.streamOf(LONG));
    rt.api.pinStream();
    rt.userScroll(stream, 50);
    stream.append(rt.line("d", 150));
    stream.children[0].resize(260);
    rt.api.settleScroll();
    rt.flush();
    assert.equal(stream.scrollTop, 50, "the reader stays where they are");
  },

  scrolling_back_to_the_end_pins_again() {
    const rt = createRuntime();
    const stream = rt.mount(rt.streamOf(LONG));
    rt.api.pinStream();
    rt.userScroll(stream, 50);
    rt.userScroll(stream, rt.end(stream));
    stream.append(rt.line("d", 150));
    rt.flush();
    assert.equal(stream.scrollTop, rt.end(stream));
  },

  a_new_view_pins_even_after_the_reader_scrolled_up() {
    const rt = createRuntime();
    const first = rt.mount(rt.streamOf(LONG));
    rt.api.pinStream();
    rt.userScroll(first, 50);
    // Another agent's view replaces the stream.
    const next = rt.streamOf([...LONG, ["d", 200]]);
    first.replaceWith(next);
    rt.api.pinStream();
    assert.equal(next.scrollTop, rt.end(next));
    next.children[3].resize(240);
    rt.flush();
    assert.equal(next.scrollTop, rt.end(next));
  },

  scrolled_marks_hidden_lines_above_for_the_top_fade() {
    const rt = createRuntime();
    const short = rt.mount(rt.streamOf([["a", 100]]));
    rt.api.pinStream();
    rt.flush();
    assert.equal(short.hasAttribute("data-stream-scrolled"), false, "nothing hides above");
    const long = rt.streamOf(LONG);
    short.replaceWith(long);
    rt.api.pinStream();
    rt.flush();
    assert.equal(long.hasAttribute("data-stream-scrolled"), true);
    rt.userScroll(long, 0);
    assert.equal(long.hasAttribute("data-stream-scrolled"), false);
  },

  latest_button_stays_hidden_at_end_and_on_small_scrolls_then_appears_past_threshold() {
    const rt = createRuntime();
    const stream = rt.mount(rt.streamOf(LONG));
    const latest = rt.latestControl();
    rt.api.pinStream();
    assert.equal(latest.hasAttribute("hidden"), true, "hidden when pinned at end");
    // Small upward scroll (~50px from end, under the ~96px button threshold): unpins without flashing the button.
    rt.userScroll(stream, rt.end(stream) - 50);
    assert.equal(latest.hasAttribute("hidden"), true, "small scroll does not flash button");
    // Scrolling further up (~150px from end) reveals the button.
    rt.userScroll(stream, rt.end(stream) - 150);
    assert.equal(latest.hasAttribute("hidden"), false, "button appears when scrolled well up");
    // Scrolling back near the end hides the button again.
    rt.userScroll(stream, rt.end(stream) - 40);
    assert.equal(latest.hasAttribute("hidden"), true, "button hides when returning near bottom");
  },

  clicking_latest_button_smooth_scrolls_to_end_pins_stream_and_hides_button() {
    const rt = createRuntime();
    const stream = rt.mount(rt.streamOf(LONG));
    const latest = rt.latestControl();
    rt.api.pinStream();
    rt.userScroll(stream, 40);
    assert.equal(latest.hasAttribute("hidden"), false);
    rt.click(latest);
    assert.equal(rt.lastScrollBehavior, "smooth");
    assert.equal(stream.scrollTop, rt.end(stream));
    assert.equal(latest.hasAttribute("hidden"), true);
    // Stream is pinned again: a new line landing at the end keeps it at the bottom.
    stream.append(rt.line("d", 150));
    rt.flush();
    assert.equal(stream.scrollTop, rt.end(stream));
    assert.equal(latest.hasAttribute("hidden"), true);
  },

  clicking_latest_button_keeps_smooth_scroll_even_when_os_prefers_reduced_motion() {
    const rt = createRuntime({ reducedMotion: true });
    const stream = rt.mount(rt.streamOf(LONG));
    const latest = rt.latestControl();
    rt.api.pinStream();
    rt.userScroll(stream, 40);
    assert.equal(latest.hasAttribute("hidden"), false);
    rt.click(latest);
    assert.equal(
      rt.lastScrollBehavior,
      "smooth",
      "OS prefers-reduced-motion is bypassed so stream scrolling stays smooth",
    );
    assert.equal(stream.scrollTop, rt.end(stream));
    assert.equal(latest.hasAttribute("hidden"), true);
  },

  async clicking_utterance_copy_writes_raw_markdown_to_clipboard_and_marks_copied() {
    const rt = createRuntime();
    const md = "# Heading\n\n- **item**\n- `code`";
    const stream = rt.mount(rt.streamOf([rt.line("m1", 120, md)]));
    const copyBtn = stream.querySelector("[data-utterance-copy]");
    assert.ok(copyBtn, "copy button rendered on agent line");
    assert.equal(copyBtn.hasAttribute("data-copied"), false);
    rt.click(copyBtn);
    await Promise.resolve();
    assert.deepEqual(rt.clipboardWrites, [md]);
    assert.equal(copyBtn.hasAttribute("data-copied"), true);
    copyBtn.dispatch("animationend");
    assert.equal(copyBtn.hasAttribute("data-copied"), false);
  },

  async clicking_code_copy_writes_code_without_trailing_fence_newline_and_marks_copied() {
    const rt = createRuntime();
    const article = rt.line("m-code", 180, "commands");
    const textWrap = rt.document.createElement("div");
    textWrap.className = "utterance__text utterance__text--markdown";
    const first = rt.codeBlock('CTX="k-zero-prd"\nkubectl get pods --selector="a<b&c"\n', "bash");
    const second = rt.codeBlock("echo ok\n", "sh");
    textWrap.append(first, second);
    article.querySelector(".utterance__text").replaceWith(textWrap);
    const stream = rt.mount(rt.streamOf([article]));

    const buttons = stream.querySelectorAll("[data-code-copy]");
    assert.equal(buttons.length, 2, "two code blocks render two copy buttons");
    const firstSvg = buttons[0].querySelector(".meridian__glyph--copy");
    assert.ok(firstSvg, "copy button carries copy glyph");

    // Clicking an inner SVG child delegates to [data-code-copy] and strips only the trailing fence newline.
    rt.click(firstSvg);
    await Promise.resolve();
    assert.deepEqual(rt.clipboardWrites, ['CTX="k-zero-prd"\nkubectl get pods --selector="a<b&c"']);
    assert.equal(buttons[0].hasAttribute("data-copied"), true);
    assert.equal(buttons[1].hasAttribute("data-copied"), false);

    // Clicking the second block clears copied state on the first and marks the second.
    rt.click(buttons[1]);
    await Promise.resolve();
    assert.deepEqual(rt.clipboardWrites, [
      'CTX="k-zero-prd"\nkubectl get pods --selector="a<b&c"',
      "echo ok",
    ]);
    assert.equal(buttons[0].hasAttribute("data-copied"), false);
    assert.equal(buttons[1].hasAttribute("data-copied"), true);

    buttons[1].dispatch("animationend");
    assert.equal(buttons[1].hasAttribute("data-copied"), false);
  },

  async clicking_code_copy_clears_data_copied_when_clipboard_write_rejects() {
    const rt = createRuntime({ clipboardFail: true });
    const article = rt.line("m-fail", 120, "cmd");
    const textWrap = rt.document.createElement("div");
    textWrap.className = "utterance__text utterance__text--markdown";
    textWrap.append(rt.codeBlock("ls -la\n", "sh"));
    article.querySelector(".utterance__text").replaceWith(textWrap);
    const stream = rt.mount(rt.streamOf([article]));
    const btn = stream.querySelector("[data-code-copy]");
    rt.click(btn);
    assert.equal(btn.hasAttribute("data-copied"), true, "marks copied optimistically before clipboard settles");
    for (let i = 0; i < 6; i += 1) await Promise.resolve();
    assert.equal(btn.hasAttribute("data-copied"), false);
  },

  async live_streamed_code_block_renders_copy_button_and_keeps_copied_state_across_deltas() {
    const rt = createRuntime();
    const stream = rt.mount(
      rt.streamOf([
        ...LONG,
        rt.liveLine("nova", { phase: "speaking", draftId: "r-code-copy", words: "" }),
      ]),
    );
    const draft = stream.querySelector("[data-draft-text]");
    const pushDelta = (delta) =>
      rt.emit("message.delta", {
        conversation_id: "nova",
        thread_id: THREAD,
        message_id: "r-code-copy",
        delta,
      });

    pushDelta("Run:\n\n```bash\nkubectl get pods\n```\n\nChecking");
    const wrap = draft.querySelector(".markdown-code");
    assert.ok(wrap, "live streamed code block is wrapped in .markdown-code");
    const btn = wrap.querySelector("[data-code-copy]");
    assert.ok(btn, "live streamed code block includes a copy button");
    assert.ok(
      btn.querySelector(".meridian__glyph--copy"),
      "live streamed code block copy button clones the server copy glyph",
    );

    rt.click(btn);
    await Promise.resolve();
    assert.deepEqual(rt.clipboardWrites, ["kubectl get pods"]);
    assert.equal(btn.hasAttribute("data-copied"), true);

    // Subsequent deltas on following prose must keep the code block wrapper and its active copied state intact.
    pushDelta(" status now...");
    assert.equal(draft.querySelector(".markdown-code"), wrap, "code wrapper keeps DOM identity");
    assert.equal(btn.hasAttribute("data-copied"), true, "active copied state survives streaming deltas");
  },

  async refresh_of_a_pinned_stream_stays_on_its_latest_lines() {
    const rt = createRuntime();
    const stream = rt.mount(rt.streamOf(LONG));
    rt.api.pinStream();
    const refresh = rt.api.refreshStream();
    await rt.answerFetch(rt.streamOf([...LONG, rt.liveLine("nova", { phase: "thinking" })]));
    await refresh;
    // Checked before any frame runs: the stream is already at its end.
    assert.equal(rt.shown(), stream, "the scroll container itself is kept");
    assert.equal(stream.scrollTop, rt.end(stream));
    rt.flush();
    assert.equal(stream.scrollTop, rt.end(stream));
  },

  async refresh_keeps_the_readers_place() {
    const rt = createRuntime();
    const stream = rt.mount(rt.streamOf(LONG));
    rt.api.pinStream();
    rt.userScroll(stream, 80);
    await rt.refreshWith(rt.streamOf([...LONG, rt.liveLine("nova", { phase: "thinking" })]));
    assert.equal(stream.scrollTop, 80);
  },

  async refresh_answered_after_a_navigation_is_dropped() {
    const rt = createRuntime();
    const stream = rt.mount(rt.streamOf(LONG));
    rt.api.pinStream();
    const refresh = rt.api.refreshStream();
    rt.api.navigateAway();
    await rt.answerFetch(rt.streamOf([["other", 100]]));
    await refresh;
    assert.equal(rt.shown(), stream);
    assert.deepEqual(
      stream.children.map((l) => l.getAttribute("data-message-id")),
      ["a", "b", "c"],
      "the stale answer does not reach the view",
    );
  },

  /* ---- the user's own words: one line, whatever the server trims ---- */

  preview_shows_the_words_the_server_stores() {
    const rt = createRuntime();
    const stream = rt.mount(rt.streamOf(LONG));
    rt.api.previewOwnWords(stream, "  hello there \n", []);
    const preview = stream.querySelector("[data-pending]");
    assert.equal(preview.querySelector(".utterance__text").textContent, "hello there");
  },

  message_user_finalizes_a_preview_typed_with_trailing_whitespace() {
    const rt = createRuntime();
    const stream = rt.mount(rt.streamOf(LONG));
    rt.api.previewOwnWords(stream, "hello\n", []);
    rt.emit("message.user", { thread_id: THREAD, message_id: "u1", body: "hello" });
    assert.equal(rt.userLines().length, 1, "no second line for the same message");
    const row = rt.userLines()[0];
    assert.equal(row.getAttribute("data-message-id"), "u1");
    assert.equal(row.hasAttribute("data-pending"), false);
  },

  async refresh_before_message_user_shows_the_preview_once() {
    const rt = createRuntime();
    const stream = rt.mount(rt.streamOf(LONG));
    const preview = rt.api.previewOwnWords(stream, "hello \n", []);
    await rt.refreshWith(rt.streamOf([...LONG, rt.userLine("u1", "hello")]));
    assert.equal(rt.userLines().length, 1);
    assert.equal(rt.userLines()[0], preview, "the preview becomes the stored line in place");
    assert.equal(preview.getAttribute("data-message-id"), "u1");
    assert.equal(preview.hasAttribute("data-pending"), false);
  },

  async same_words_sent_again_keep_both_lines() {
    const rt = createRuntime();
    const stream = rt.mount(rt.streamOf([...LONG, rt.userLine("u1", "ok")]));
    rt.api.previewOwnWords(stream, "ok", []);
    // The server has not stored the second "ok" yet.
    await rt.refreshWith(rt.streamOf([...LONG, rt.userLine("u1", "ok")]));
    assert.equal(rt.userLines().length, 2, "the preview is not taken for the earlier line");
    await rt.refreshWith(rt.streamOf([...LONG, rt.userLine("u1", "ok"), rt.userLine("u2", "ok")]));
    assert.deepEqual(
      rt.userLines().map((l) => l.getAttribute("data-message-id")),
      ["u1", "u2"],
    );
  },

  /* ---- refreshes patch the stream in place ---- */

  async unchanged_lines_keep_their_nodes() {
    const rt = createRuntime();
    const stream = rt.mount(rt.streamOf(LONG));
    const before = [...stream.children];
    const words = before.map((l) => l.children[0]);
    await rt.refreshWith(rt.streamOf([...LONG, ["d", 100]]));
    assert.equal(rt.shown(), stream);
    assert.deepEqual(stream.children.slice(0, 3), before, "no line is rebuilt");
    assert.deepEqual(
      stream.children.slice(0, 3).map((l) => l.children[0]),
      words,
      "an unchanged line keeps its content",
    );
    assert.deepEqual(
      stream.children.map((l) => l.getAttribute("data-message-id")),
      ["a", "b", "c", "d"],
    );
  },

  async gone_lines_leave_and_new_ones_take_their_place_in_order() {
    const rt = createRuntime();
    const stream = rt.mount(rt.streamOf(LONG));
    await rt.refreshWith(rt.streamOf([["a", 200], ["x", 50], ["c", 200]]));
    assert.deepEqual(
      stream.children.map((l) => l.getAttribute("data-message-id")),
      ["a", "x", "c"],
    );
  },

  async the_stream_takes_the_servers_attributes() {
    const rt = createRuntime();
    const stream = rt.mount(rt.streamOf([]));
    await rt.refreshWith(rt.streamOf([["a", 100]]));
    assert.equal(stream.getAttribute("data-stream-empty"), "false");
  },

  async an_open_murmur_stays_open() {
    const rt = createRuntime();
    const open = rt.murmur("w1", true);
    const stream = rt.mount(rt.streamOf([...LONG, open]));
    await rt.refreshWith(rt.streamOf([...LONG, rt.murmur("w1", false)]));
    assert.equal(stream.querySelector("[data-murmur]"), open);
    assert.equal(open.hasAttribute("open"), true);
  },

  /* ---- one live line per agent at work, changed in place ---- */

  async a_live_line_changes_in_place_from_thought_to_stored_reply() {
    const rt = createRuntime();
    const stream = rt.mount(rt.streamOf(LONG));
    rt.api.pinStream();
    await rt.refreshWith(rt.streamOf([...LONG, rt.liveLine("nova", { phase: "thinking" })]));
    const live = stream.lastElementChild;
    assert.equal(live.getAttribute("data-live-agent"), "nova");
    await rt.refreshWith(
      rt.streamOf([...LONG, rt.liveLine("nova", { phase: "tool", tool: "memory_write" })]),
    );
    assert.equal(stream.lastElementChild, live, "tool: same line");
    assert.equal(live.getAttribute("data-live-phase"), "tool");
    assert.equal(live.querySelector(".utterance__tool").textContent, "memory_write");
    await rt.refreshWith(rt.streamOf([...LONG, rt.liveLine("nova", { phase: "thinking" })]));
    assert.equal(stream.lastElementChild, live, "tool done: same line");
    assert.equal(live.querySelector(".utterance__tool"), null);
    await rt.refreshWith(
      rt.streamOf([
        ...LONG,
        rt.liveLine("nova", { phase: "speaking", draftId: "r1", words: "Here" }),
      ]),
    );
    assert.equal(stream.lastElementChild, live, "speaking: same line");
    rt.emit("message.delta", {
      conversation_id: "nova",
      thread_id: THREAD,
      message_id: "r1",
      delta: " it is",
    });
    assert.equal(live.querySelector("[data-draft-text]").textContent, "Here it is");
    assert.equal(rt.fetches.length, 0, "a delta into a shown draft fetches nothing");
    await rt.refreshWith(rt.streamOf([...LONG, rt.line("r1", 60, "Here it is.")]));
    assert.equal(stream.lastElementChild, live, "the stored reply takes over the same line");
    assert.equal(live.hasAttribute("data-live-agent"), false);
    assert.equal(live.hasAttribute("aria-busy"), false);
    assert.equal(live.hasAttribute("data-settled"), true, "finalized live line pulses data-settled");
    assert.equal(live.getAttribute("data-assistant-message"), "");
    assert.equal(live.querySelector(".utterance__text").textContent, "Here it is.");
    assert.equal(stream.scrollTop, rt.end(stream));
  },

  async an_agent_starting_to_think_here_re_reads_the_stream() {
    const rt = createRuntime();
    rt.mount(rt.streamOf(LONG));
    rt.emit("presence.changed", { agent_id: "nova", thread_id: THREAD, presence: "thinking" });
    assert.equal(rt.fetches.length, 1);
  },

  async an_agent_at_work_elsewhere_fetches_nothing() {
    const rt = createRuntime();
    rt.mount(rt.streamOf(LONG));
    rt.emit("presence.changed", { agent_id: "rook", thread_id: "dm-rook", presence: "tool" });
    assert.equal(rt.fetches.length, 0);
  },

  async a_shown_live_line_follows_its_agent_back_to_rest() {
    const rt = createRuntime();
    rt.mount(rt.streamOf([...LONG, rt.liveLine("nova", { phase: "thinking" })]));
    rt.emit("presence.changed", { agent_id: "nova", thread_id: THREAD, presence: "idle" });
    assert.equal(rt.fetches.length, 1);
  },

  async deltas_render_full_markdown_live_while_streaming() {
    const rt = createRuntime();
    const stream = rt.mount(
      rt.streamOf([
        ...LONG,
        rt.liveLine("nova", { phase: "speaking", draftId: "r-md", words: "# Plan" }),
      ]),
    );
    const draft = stream.querySelector("[data-draft-text]");
    const pushDelta = (delta) =>
      rt.emit("message.delta", {
        conversation_id: "nova",
        thread_id: THREAD,
        message_id: "r-md",
        delta,
      });

    pushDelta("\n\n- **bold** and *italic* and ~~gone~~ with `code`\n- [x] task done");
    assert.equal(draft.querySelector("h1")?.textContent, "Plan");
    assert.equal(draft.querySelector("strong")?.textContent, "bold");
    assert.equal(draft.querySelector("em")?.textContent, "italic");
    assert.equal(draft.querySelector("del")?.textContent, "gone");
    assert.equal(draft.querySelector("code")?.textContent, "code");
    assert.equal(draft.querySelectorAll("ul li").length, 2);
    const checkbox = draft.querySelector("input");
    assert.ok(checkbox, "task list checkbox rendered live");
    assert.equal(checkbox.getAttribute("type"), "checkbox");
    assert.equal(checkbox.hasAttribute("checked"), true);

    // Unclosed code block renders immediately while streaming, then closes cleanly.
    pushDelta("\n\n```rust\nfn main() {");
    const openCode = draft.querySelector("pre code.language-rust");
    assert.ok(openCode, "unclosed fenced code block renders live as <pre><code>");
    assert.equal(openCode.textContent, "fn main() {");
    pushDelta("}\n```");
    assert.equal(draft.querySelector("pre code.language-rust")?.textContent, "fn main() {}\n");

    // Blockquote, ordered list, table, hr, links, images, nested image-in-link, single-newline <br>, and escaped HTML.
    pushDelta(
      "\n\n> quoted line\n\n1. first\n2. second\n\n| col1 | col2 |\n|---|---|\n| v1 | v2 |\n\n---\n\nline one\nline two\n\n[docs](https://example.com) [bad](javascript:alert(1)) ![chart](https://example.com/c.png) [![alt](https://e.com/i.png)](https://e.com) <script>alert(1)</script>",
    );
    assert.equal(draft.querySelector("blockquote")?.textContent, "quoted line");
    assert.equal(draft.querySelectorAll("ol li").length, 2);
    const tableWrap = draft.querySelector(".markdown-table");
    assert.ok(tableWrap, "live streamed markdown tables are wrapped in .markdown-table");
    assert.equal(tableWrap.children[0]?.tagName, "TABLE");
    assert.equal(tableWrap.querySelectorAll("table th").length, 2);
    assert.equal(tableWrap.querySelectorAll("table td").length, 2);
    assert.ok(draft.querySelector("hr"), "thematic break rendered");
    assert.ok(draft.querySelector("p br"), "single newline inside paragraph renders <br>");
    const links = draft.querySelectorAll("a");
    assert.equal(links.length, 3, "safe link + image-as-link + image-in-link; javascript: link stripped");
    assert.equal(links[0].getAttribute("href"), "https://example.com");
    assert.equal(links[0].textContent, "docs");
    assert.equal(links[1].getAttribute("href"), "https://example.com/c.png");
    assert.equal(links[1].textContent, "chart");
    assert.equal(links[2].getAttribute("href"), "https://e.com");
    assert.equal(links[2].textContent, "alt");
    assert.equal(links[2].querySelector("a"), null, "image inside link does not nest anchors");
    assert.equal(draft.querySelector("img"), null, "images never load in the stream");
    assert.equal(draft.querySelector("script"), null, "raw HTML is never injected");
    assert.ok(draft.textContent.includes("<script>alert(1)</script>"));
    assert.equal(rt.fetches.length, 0, "live markdown delta rendering fetches nothing");
  },

  async mid_stream_refresh_preserves_newer_client_deltas() {
    const rt = createRuntime();
    const stream = rt.mount(
      rt.streamOf([
        ...LONG,
        rt.liveLine("nova", { phase: "speaking", draftId: "r-race", words: "**Hello" }),
      ]),
    );
    const refresh = rt.api.refreshStream();
    rt.emit("message.delta", {
      conversation_id: "nova",
      thread_id: THREAD,
      message_id: "r-race",
      delta: " world**",
    });
    // Server snapshot started before the delta arrived, so it only carries "**Hello".
    await rt.answerFetch(
      rt.streamOf([
        ...LONG,
        rt.liveLine("nova", { phase: "speaking", draftId: "r-race", words: "**Hello" }),
      ]),
    );
    await refresh;
    const draft = stream.querySelector("[data-draft-text]");
    assert.equal(draft.getAttribute("data-draft-markdown"), "**Hello world**");
    assert.equal(draft.querySelector("strong")?.textContent, "Hello world");
  },

  async switching_from_panel_to_conversation_focuses_composer_and_places_caret_at_end() {
    const rt = createRuntime();
    assert.equal(typeof rt.api.focusComposerMessage, "function");

    const terminalDialog = rt.document.createElement("dialog");
    terminalDialog.setAttribute("data-terminal-dialog", "");
    terminalDialog.setAttribute("open", "");
    const terminalSink = rt.document.createElement("textarea");
    terminalSink.setAttribute("data-terminal-key-sink", "");
    terminalDialog.append(terminalSink);
    rt.cosmos.append(terminalDialog);
    terminalSink.focus({ preventScroll: true });

    rt.composerMessage.value = "draft in progress";
    rt.composerMessage.selectionStart = 0;
    rt.composerMessage.selectionEnd = 0;

    // While a panel dialog is open, focus stays inside the panel.
    assert.equal(rt.api.modalOpen(), true);
    assert.equal(rt.api.focusComposerMessage(), false);
    assert.equal(rt.document.activeElement, terminalSink);

    // Closing the panel and switching back to the conversation focuses 'Breathe a message…'
    // and places the caret at the end of the existing draft.
    terminalDialog.removeAttribute("open");
    assert.equal(rt.api.modalOpen(), false);
    assert.equal(rt.api.focusComposerMessage(), true);
    assert.equal(rt.document.activeElement, rt.composerMessage);
    assert.equal(rt.composerMessage.lastFocusOpts?.preventScroll, true);
    assert.equal(rt.composerMessage.selectionStart, "draft in progress".length);
    assert.equal(rt.composerMessage.selectionEnd, "draft in progress".length);
  },

  user_attachment_strip_url_encodes_traversal_and_query_characters() {
    const rt = createRuntime();
    const stream = rt.mount(rt.streamOf(LONG));
    rt.emit("message.user", {
      agent_id: "nova",
      thread_id: THREAD,
      message_id: "u-att-sec",
      body: "inspect image",
      attachments: [{ id: "../../api/vault/secrets?x=1#frag" }],
    });
    const link = stream.querySelector(".utterance__attachment-link");
    const img = stream.querySelector(".utterance__attachment-img");
    assert.ok(link && img, "attachment link and img must render");
    const expected = "/api/attachments/..%2F..%2Fapi%2Fvault%2Fsecrets%3Fx%3D1%23frag";
    assert.equal(link.href, expected);
    assert.equal(img.src, expected);
  },

  live_draft_markdown_rejects_protocol_relative_and_control_urls_and_caps_reparse() {
    const rt = createRuntime();
    const stream = rt.mount(
      rt.streamOf([
        ...LONG,
        rt.liveLine("nova", { phase: "speaking", draftId: "r-sec", words: "" }),
      ]),
    );
    rt.emit("message.delta", {
      conversation_id: "nova",
      thread_id: THREAD,
      message_id: "r-sec",
      delta: "[net](//evil.example/p) [win](\\\\evil.example\\p) [ctl](https://example.com/\x07bad) [ok](https://example.com/good)",
    });
    const draft = stream.querySelector("[data-draft-text]");
    const anchors = draft.querySelectorAll("a");
    assert.equal(anchors.length, 1, "only the explicit https URL may render an anchor");
    assert.equal(anchors[0].getAttribute("href"), "https://example.com/good");

    // Huge delta > 256 KiB must stay bounded without throwing or hanging AST re-parse.
    const bigChunk = "a".repeat(300 * 1024);
    const t0 = Date.now();
    rt.emit("message.delta", {
      conversation_id: "nova",
      thread_id: THREAD,
      message_id: "r-sec",
      delta: bigChunk,
    });
    const dt = Date.now() - t0;
    assert.ok(dt < 500, `oversized live delta took ${dt}ms`);
    assert.ok(
      (draft.getAttribute("data-draft-markdown") ?? "").length <= 262_144,
      "data-draft-markdown attribute must be bounded",
    );
  },

  incremental_draft_markdown_freezes_completed_upstream_blocks_and_matches_full_parse() {
    const rt = createRuntime();
    const stream = rt.mount(
      rt.streamOf([
        ...LONG,
        rt.liveLine("nova", { phase: "speaking", draftId: "r-inc", words: "" }),
      ]),
    );
    const draft = stream.querySelector("[data-draft-text]");
    const chunks = [
      "# Architecture\n\nFirst paragraph with **bold** and `inline`.\n\n",
      "- item one\n- [x] item two\n\n",
      "```rust\nfn step() {",
      " return 42; }\n```\n\n",
      "| A | B |\n|---|---|\n| 1 | 2 |\n\n",
      "Section Heading\n",
      "---\n\n",
      "> quoted thought\n\n",
      "Active tail word 1",
      " word 2",
      " word 3",
      "\n\nFinal paragraph.",
    ];

    let full = "";
    let frozenH1 = null;
    let frozenFirstPara = null;
    let frozenList = null;
    let frozenPre = null;

    for (let step = 0; step < chunks.length; step += 1) {
      full += chunks[step];
      rt.emit("message.delta", {
        conversation_id: "nova",
        thread_id: THREAD,
        message_id: "r-inc",
        delta: chunks[step],
      });

      const ref = rt.document.createElement("div");
      ref.setAttribute("class", "utterance__text utterance__text--markdown");
      ref.setAttribute("data-draft-text", "");
      ref.setAttribute("data-draft-markdown", full);
      rt.api.renderMarkdownBlocks(ref, full);
      assert.equal(
        draft.children.length,
        ref.children.length,
        `step ${step}: block count mismatch (${draft.children.length} vs ${ref.children.length})`,
      );
      for (let k = 0; k < ref.children.length; k += 1) {
        assert.equal(
          draft.children[k].isEqualNode(ref.children[k]),
          true,
          `step ${step} block ${k} (${ref.children[k].tagName}) diverged from full CommonMark render`,
        );
      }

      if (step === 6) {
        frozenH1 = draft.children[0];
        frozenFirstPara = draft.children[1];
        frozenList = draft.children[2];
        frozenPre = draft.children[3];
        assert.equal(frozenH1?.tagName, "H1");
        assert.equal(frozenPre?.tagName, "DIV");
        assert.equal(frozenPre?.className, "markdown-code");
        assert.ok(frozenPre?.querySelector("pre"));
      } else if (step > 6) {
        assert.equal(draft.children[0], frozenH1, `step ${step}: frozen H1 node must keep identity`);
        assert.equal(draft.children[1], frozenFirstPara, `step ${step}: frozen P node must keep identity`);
        assert.equal(draft.children[2], frozenList, `step ${step}: frozen UL node must keep identity`);
        assert.equal(draft.children[3], frozenPre, `step ${step}: frozen code wrapper node must keep identity`);
      }
    }
  },

  async burst_deltas_coalesce_within_33ms_window_after_immediate_first_delta() {
    const rt = createRuntime({ fakeClock: true });
    const stream = rt.mount(
      rt.streamOf([
        ...LONG,
        rt.liveLine("nova", { phase: "speaking", draftId: "r-burst", words: "" }),
      ]),
    );
    const draft = stream.querySelector("[data-draft-text]");

    // First delta renders immediately on leading edge (0 ms added latency).
    rt.emit("message.delta", {
      conversation_id: "nova",
      thread_id: THREAD,
      message_id: "r-burst",
      delta: "**Hello",
    });
    assert.equal(draft.textContent, "**Hello", "first delta must render immediately");

    // Subsequent deltas within 33 ms update data-draft-markdown synchronously,
    // while coalescing DOM re-parse until the 33 ms window elapses.
    rt.advanceClock(5);
    rt.resetElementCreations();
    for (const part of [" ", "brave", " ", "world**", "!"]) {
      rt.emit("message.delta", {
        conversation_id: "nova",
        thread_id: THREAD,
        message_id: "r-burst",
        delta: part,
      });
    }
    assert.equal(
      draft.getAttribute("data-draft-markdown"),
      "**Hello brave world**!",
      "raw markdown attribute stays up to date during burst",
    );
    assert.equal(
      rt.elementCreations,
      0,
      "burst deltas inside 33 ms window must not trigger intermediate DOM element allocations",
    );

    // Advancing past the 33 ms batch window flushes once with exact Markdown output.
    rt.advanceClock(35);
    assert.equal(draft.querySelector("strong")?.textContent, "Hello brave world");
    assert.equal(draft.textContent, "Hello brave world!");
  },

  async paginated_stream_refresh_preserves_history_node_and_approval_card_focus() {
    const rt = createRuntime();
    const initialHistory = rt.historyNav("m-oldest-1");
    const card = rt.approvalCard("preq-paginated");
    const approveBtn = card.querySelector("button[data-permission-approve-once]");
    const stream = rt.mount(
      rt.streamOf([
        initialHistory,
        ...LONG,
        card,
        rt.liveLine("nova", { phase: "tool", tool: "shell_exec" }),
      ]),
    );
    approveBtn.focus({ preventScroll: true, focusVisible: true });
    assert.equal(rt.document.activeElement, approveBtn);

    // Follow-up refresh (`turn.completed` / `POST /api/turns` finish) removes live line
    // and advances older_cursor while keeping the pending approval card.
    await rt.refreshWith(
      rt.streamOf([
        rt.historyNav("m-oldest-2"),
        ...LONG,
        rt.userLine("u-next", "je valide"),
        rt.approvalCard("preq-paginated"),
      ]),
    );

    assert.equal(
      stream.querySelector("[data-stream-history]"),
      initialHistory,
      "stream-history nav must patch in place instead of forcing downstream insertBefore",
    );
    assert.equal(
      initialHistory.querySelector("[data-stream-older]")?.getAttribute("data-before-cursor"),
      "m-oldest-2",
      "patched stream-history nav must reflect the updated before cursor",
    );
    assert.equal(
      stream.querySelector('[data-permission-approval-id="preq-paginated"]'),
      card,
      "pending approval card node must keep identity",
    );
    assert.equal(
      rt.document.activeElement,
      approveBtn,
      "Approve once focus must survive paginated stream refreshes",
    );
  },

  async stream_refresh_removing_stale_node_before_focused_card_preserves_focus() {
    const rt = createRuntime();
    const card1 = rt.approvalCard("preq-superseded");
    const card2 = rt.approvalCard("preq-focused");
    const approveBtn2 = card2.querySelector("button[data-permission-approve-once]");
    rt.mount(rt.streamOf([...LONG, card1, card2]));
    approveBtn2.focus({ preventScroll: true, focusVisible: true });
    assert.equal(rt.document.activeElement, approveBtn2);

    // Earlier card disappears (superseded or resolved elsewhere): surviving card2 must keep focus!
    await rt.refreshWith(rt.streamOf([...LONG, rt.approvalCard("preq-focused")]));
    assert.equal(
      rt.document.activeElement,
      approveBtn2,
      "removing a stale node before a focused approval card must not blur Approve once",
    );
  },

  async stream_refresh_genuine_reorder_of_focused_card_restores_focus() {
    const rt = createRuntime();
    const card = rt.approvalCard("preq-reorder");
    const approveBtn = card.querySelector("button[data-permission-approve-once]");
    const other = rt.approvalCard("preq-later");
    rt.mount(rt.streamOf([...LONG, other, card]));
    approveBtn.focus({ preventScroll: true, focusVisible: true });
    assert.equal(rt.document.activeElement, approveBtn);

    // Even if server order flips `[card, other]` so `card` itself must move, focus is preserved.
    await rt.refreshWith(
      rt.streamOf([...LONG, rt.approvalCard("preq-reorder"), rt.approvalCard("preq-later")]),
    );
    assert.equal(
      rt.document.activeElement,
      approveBtn,
      "moving a focused approval card across siblings must preserve activeElement",
    );
  },

  layout_shift_lowering_scroll_top_while_pinned_does_not_unpin() {
    const rt = createRuntime({ fakeClock: true });
    const stream = rt.mount(
      rt.streamOf([
        ["short-1", 100],
        ["short-2", 100],
        ["short-3", 100],
        ["short-4", 100],
        ["long-1", 100],
        ["long-2", 300],
      ]),
    );
    const latest = rt.latestControl();
    rt.api.pinStream();
    rt.flush();
    assert.equal(stream.scrollTop, rt.end(stream));
    assert.equal(stream.hasAttribute("data-stream-pinned"), true);
    assert.equal(latest.hasAttribute("hidden"), true);

    // Simulate Chromium content-visibility: auto + scroll anchoring:
    // short messages above shrink while a long message below expands, pulling scrollTop
    // downward while leaving the end > 96 px away, with NO user scroll gesture.
    stream.children[0].height = 30;
    stream.children[1].height = 30;
    stream.children[2].height = 30;
    stream.children[3].height = 30;
    stream.children[4].height = 240;
    // Scroll anchoring drops scrollTop below the previous watchTop (500 -> 260) while end is 360.
    stream.scrollTop = 260;
    rt.flush();

    assert.equal(
      stream.scrollTop,
      rt.end(stream),
      "layout-induced scrollTop drop must not unpin; stream must re-settle at the latest message",
    );
    assert.equal(stream.hasAttribute("data-stream-pinned"), true);
    assert.equal(latest.hasAttribute("hidden"), true, "jump-to-latest button must stay hidden");
  },

  shrink_clamp_then_growth_to_same_scroll_height_stays_pinned() {
    const rt = createRuntime({ fakeClock: true });
    const stream = rt.mount(
      rt.streamOf([
        ["a", 200],
        ["b", 200],
        ["c", 200],
      ]),
    );
    const latest = rt.latestControl();
    rt.api.pinStream();
    rt.flush();
    assert.equal(stream.scrollTop, 300);

    // Line `a` shrinks (clamping scrollTop 300 -> 150 and queuing scroll + ResizeObserver),
    // then line `c` grows back by +150 px before the scroll event settles (same final scrollHeight).
    stream.children[0].resize(50);
    stream.children[2].resize(350);
    rt.flush();

    assert.equal(
      stream.scrollTop,
      rt.end(stream),
      "shrink-clamp followed by equal growth must not falsely unpin",
    );
    assert.equal(stream.hasAttribute("data-stream-pinned"), true);
    assert.equal(latest.hasAttribute("hidden"), true);
  },

  user_wheel_up_during_layout_growth_unpins_immediately() {
    const rt = createRuntime({ fakeClock: true });
    const stream = rt.mount(rt.streamOf(LONG));
    const latest = rt.latestControl();
    rt.api.pinStream();
    rt.flush();

    // Active streaming growth + genuine upward user wheel gesture in the same frame.
    stream.children[2].resize(420);
    stream.dispatch("wheel", { deltaY: -40 });
    stream.scrollTop = 100;
    rt.flush();

    assert.equal(stream.scrollTop, 100, "explicit upward wheel gesture must unpin even mid-reflow");
    assert.equal(stream.hasAttribute("data-stream-pinned"), false);
    assert.equal(latest.hasAttribute("hidden"), false);
  },

  user_downward_wheel_does_not_arm_upward_unpin_during_layout_shift() {
    const rt = createRuntime({ fakeClock: true });
    const stream = rt.mount(rt.streamOf(LONG));
    const latest = rt.latestControl();
    rt.api.pinStream();
    rt.flush();

    // Downward wheel (`deltaY > 0`) must not authorize an upward layout shift to unpin.
    stream.dispatch("wheel", { deltaY: 60 });
    stream.children[0].resize(80);
    stream.children[2].resize(360);
    stream.scrollTop = 120;
    rt.flush();

    assert.equal(stream.scrollTop, rt.end(stream));
    assert.equal(stream.hasAttribute("data-stream-pinned"), true);
    assert.equal(latest.hasAttribute("hidden"), true);
  },

  async pinned_attribute_tracks_pin_state_across_scroll_older_load_and_refresh() {
    const rt = createRuntime({ fakeClock: true });
    const stream = rt.mount(rt.streamOf([rt.historyNav("m-0"), ...LONG]));
    const latest = rt.latestControl();
    rt.api.pinStream();
    rt.flush();
    assert.equal(stream.hasAttribute("data-stream-pinned"), true, "pinned on open");

    // User scrolls up -> unpinned attribute cleared so browser scroll anchoring assists reading.
    rt.userScroll(stream, 40);
    assert.equal(stream.hasAttribute("data-stream-pinned"), false, "unpinned when reading up");
    assert.equal(latest.hasAttribute("hidden"), false);

    // Server refresh while unpinned (even though fresh SSR carries data-stream-pinned) stays unpinned.
    await rt.refreshWith(rt.streamOf([rt.historyNav("m-0"), ...LONG, ["d", 150]]));
    assert.equal(stream.hasAttribute("data-stream-pinned"), false, "stays unpinned across refresh");
    assert.equal(stream.scrollTop, 40, "keeps reader position across refresh");

    // Loading older messages keeps stream unpinned and preserves reader offset.
    const olderLink = stream.querySelector("[data-stream-older]");
    rt.click(olderLink);
    await rt.answerFetch(rt.streamOf([["older-1", 120], ...LONG]));
    rt.flush();
    assert.equal(stream.hasAttribute("data-stream-pinned"), false, "unpinned after loading older");

    // Clicking jump-to-latest re-pins and restores data-stream-pinned immediately.
    rt.click(latest);
    assert.equal(stream.hasAttribute("data-stream-pinned"), true, "re-pinned via jump-to-latest");
    assert.equal(latest.hasAttribute("hidden"), true);
  },

  expanding_mid_stream_diff_while_pinned_keeps_header_in_view_and_unpins() {
    const rt = createRuntime({ fakeClock: true });
    const pill = rt.diffPill("e-1", { height: 40 });
    const details = pill.querySelector("[data-workspace-edit-details]");
    // Total 900px, viewport 500px -> pinned scrollTop = 400.
    // Pill is at offset 520 (120px below viewport top); expanding to 300px puts bottom at 820 <= 900.
    const stream = rt.mount(
      rt.streamOf([["m-1", 520], pill, ["m-2", 170], ["m-3", 170]], 500),
    );
    const latest = rt.latestControl();
    rt.api.pinStream();
    rt.flush();
    assert.equal(stream.scrollTop, 400);
    assert.equal(stream.hasAttribute("data-stream-pinned"), true);

    rt.toggleDetails(details, 300);

    assert.equal(
      stream.scrollTop,
      400,
      "expanding a mid-stream diff that fits in view must not jump to the bottom of the stream",
    );
    assert.equal(
      stream.hasAttribute("data-stream-pinned"),
      false,
      "expanding a mid-stream diff must unpin once the stream end moves below the viewport",
    );
    assert.equal(latest.hasAttribute("hidden"), false, "jump-to-latest button must appear");

    // Subsequent live growth at the bottom must not yank the reader away from the open diff.
    stream.children[3].resize(260);
    rt.flush();
    assert.equal(stream.scrollTop, 400, "live growth must not pull reader away from expanded diff");
  },

  expanding_lower_diff_smooth_scrolls_just_enough_to_reveal_it_without_clipping_header() {
    const rt = createRuntime({ fakeClock: true, reducedMotion: true });
    const pill = rt.diffPill("e-low", { height: 40 });
    const details = pill.querySelector("[data-workspace-edit-details]");
    // Total 900px, viewport 500px -> pinned scrollTop = 400.
    // Pill at offset 760, followed by 100px. Expanding to 300px -> cardBottom = 1060 > viewBottom (900).
    const stream = rt.mount(rt.streamOf([["m-1", 760], pill, ["m-2", 100]], 500));
    rt.api.pinStream();
    rt.flush();
    assert.equal(stream.scrollTop, 400);

    rt.toggleDetails(details, 300);

    // Minimal scroll to show cardBottom (1060) + 12px bottom margin inside 500px viewport = 572.
    // Header sits at 760 - 572 = 188px (well below 48px top fade clearance).
    assert.equal(stream.scrollTop, 572);
    assert.equal(
      rt.lastScrollBehavior,
      "smooth",
      "diff expansion adjustment must smooth-scroll regardless of OS prefers-reduced-motion",
    );
    assert.equal(stream.hasAttribute("data-stream-pinned"), false);
  },

  expanding_tall_diff_aligns_header_below_top_fade_showing_start_of_diff() {
    const rt = createRuntime({ fakeClock: true });
    const pill = rt.diffPill("e-tall", { height: 40 });
    const details = pill.querySelector("[data-workspace-edit-details]");
    // Viewport 300px, pill is the very last item at offset 460 (total 500 -> pinned scrollTop = 200).
    // Expanding pill to 420px (taller than 300px viewport) -> must align header below 48px fade (412),
    // NOT snap to bottom (580) which would hide the start of the diff!
    const stream = rt.mount(rt.streamOf([["m-1", 460], pill], 300));
    rt.api.pinStream();
    rt.flush();
    assert.equal(stream.scrollTop, 200);

    rt.toggleDetails(details, 420);

    assert.equal(
      stream.scrollTop,
      412,
      "tall expanded diff must focus its header below the top fade so the start of the diff is visible",
    );
    assert.equal(rt.lastScrollBehavior, "smooth");
    assert.equal(
      stream.hasAttribute("data-stream-pinned"),
      false,
      "tall last diff whose bottom extends past viewport must unpin",
    );
  },

  expanding_diff_with_header_under_top_fade_scrolls_up_to_reveal_header() {
    const rt = createRuntime({ fakeClock: true });
    const pill = rt.diffPill("e-top", { height: 40 });
    const details = pill.querySelector("[data-workspace-edit-details]");
    // Pill at offset 210, viewport 300px. User scrolled to 200 so header sits at 10px (under 48px fade).
    const stream = rt.mount(rt.streamOf([["m-1", 210], pill, ["m-2", 400]], 300));
    rt.api.pinStream();
    rt.flush();
    rt.userScroll(stream, 200);
    assert.equal(stream.scrollTop, 200);

    rt.toggleDetails(details, 180);

    assert.equal(
      stream.scrollTop,
      162,
      "expanding a diff whose header sits inside the top fade must scroll up to clear the fade",
    );
    assert.equal(rt.lastScrollBehavior, "smooth");
  },

  expanding_last_diff_that_fits_stays_pinned_and_smooth_scrolls() {
    const rt = createRuntime({ fakeClock: true });
    const pill = rt.diffPill("e-last", { height: 40 });
    const details = pill.querySelector("[data-workspace-edit-details]");
    // Total 700px, viewport 500px -> pinned scrollTop = 200.
    // Last pill at offset 660 expands to 240px (new total 900, end = 400). Header at 260px, fits cleanly!
    const stream = rt.mount(rt.streamOf([["m-1", 660], pill], 500));
    const latest = rt.latestControl();
    rt.api.pinStream();
    rt.flush();
    assert.equal(stream.scrollTop, 200);

    rt.toggleDetails(details, 240);

    assert.equal(stream.scrollTop, 400);
    assert.equal(rt.lastScrollBehavior, "smooth");
    assert.equal(
      stream.hasAttribute("data-stream-pinned"),
      true,
      "last diff that fits at the bottom must stay pinned",
    );
    assert.equal(latest.hasAttribute("hidden"), true);
  },

  collapsing_diff_stays_in_place_and_repins_only_if_now_at_end() {
    const rt = createRuntime({ fakeClock: true });
    const pill = rt.diffPill("e-collapse", { height: 40 });
    const details = pill.querySelector("[data-workspace-edit-details]");
    // Total 900px, viewport 500px -> pinned scrollTop = 400.
    const stream = rt.mount(
      rt.streamOf([["m-1", 520], pill, ["m-2", 170], ["m-3", 170]], 500),
    );
    rt.api.pinStream();
    rt.flush();
    assert.equal(stream.scrollTop, 400);

    // Expand mid-stream diff -> stays at 400, unpins.
    rt.toggleDetails(details, 300);
    assert.equal(stream.scrollTop, 400);
    assert.equal(stream.hasAttribute("data-stream-pinned"), false);

    // Scroll up a bit so collapsing will NOT bring us back to end.
    rt.userScroll(stream, 200);
    rt.toggleDetails(details, 40);
    assert.equal(stream.scrollTop, 200, "collapsing must not jump back to the bottom");
    assert.equal(stream.hasAttribute("data-stream-pinned"), false);

    // Expand again from scrollTop = 400 (bottom), then collapse -> collapsing restores atStreamEnd -> re-pins!
    rt.userScroll(stream, 400);
    assert.equal(stream.hasAttribute("data-stream-pinned"), true);
    rt.toggleDetails(details, 300);
    assert.equal(stream.hasAttribute("data-stream-pinned"), false);
    rt.toggleDetails(details, 40);
    assert.equal(stream.scrollTop, 400, "collapsing stays in place");
    assert.equal(
      stream.hasAttribute("data-stream-pinned"),
      true,
      "collapsing re-pins naturally when viewport is back at the stream end",
    );
  },

  expanding_murmur_while_pinned_follows_same_focus_and_pin_rules() {
    const rt = createRuntime({ fakeClock: true });
    const m = rt.murmur("w-1", false, 30);
    // Viewport 300px, murmur at offset 350, followed by 220px -> total 600px, pinned at 300.
    // Expanding murmur to 360px (taller than 300px viewport) -> aligns top below 48px fade (302) and unpins!
    const stream = rt.mount(rt.streamOf([["m-1", 350], m, ["m-2", 220]], 300));
    rt.api.pinStream();
    rt.flush();
    assert.equal(stream.scrollTop, 300);

    rt.toggleDetails(m, 360);

    assert.equal(
      stream.scrollTop,
      302,
      "expanding a tall murmur must align its header below the top fade instead of jumping to bottom",
    );
    assert.equal(rt.lastScrollBehavior, "smooth");
    assert.equal(stream.hasAttribute("data-stream-pinned"), false);
  },

  resize_observer_firing_before_toggle_does_not_yank_expanded_diff_to_bottom() {
    const rt = createRuntime({ fakeClock: true });
    const pill = rt.diffPill("e-race", { height: 40 });
    const details = pill.querySelector("[data-workspace-edit-details]");
    // Total 900px, viewport 500px -> pinned scrollTop = 400.
    // Mid-stream pill at 520 expands to 300px; ResizeObserver + rAF fire BEFORE `toggle` event!
    const stream = rt.mount(
      rt.streamOf([["m-1", 520], pill, ["m-2", 170], ["m-3", 170]], 500),
    );
    rt.api.pinStream();
    rt.flush();
    assert.equal(stream.scrollTop, 400);

    rt.toggleDetails(details, 300, { resizeBeforeToggle: true });

    assert.equal(
      stream.scrollTop,
      400,
      "ResizeObserver firing before the queued toggle event must not yank scrollTop to the bottom",
    );
    assert.equal(stream.hasAttribute("data-stream-pinned"), false);
  },

  keyboard_toggle_on_diff_summary_prevents_resize_yank() {
    const rt = createRuntime({ fakeClock: true });
    const pill = rt.diffPill("e-kbd", { height: 40 });
    const details = pill.querySelector("[data-workspace-edit-details]");
    const summary = details.querySelector("summary");
    const stream = rt.mount(
      rt.streamOf([["m-1", 520], pill, ["m-2", 170], ["m-3", 170]], 500),
    );
    rt.api.pinStream();
    rt.flush();
    assert.equal(stream.scrollTop, 400);

    rt.body.dispatch("keydown", {
      key: "Enter",
      target: summary,
      defaultPrevented: false,
      shiftKey: false,
      ctrlKey: false,
      metaKey: false,
      altKey: false,
    });
    details.open = true;
    pill.resize(300);
    rt.flush();
    rt.body.dispatch("toggle", { target: details });
    rt.flush();

    assert.equal(
      stream.scrollTop,
      400,
      "keyboard Enter on diff summary must suppress ResizeObserver yank before toggle fires",
    );
    assert.equal(stream.hasAttribute("data-stream-pinned"), false);
  },
};

let failed = 0;
for (const [name, test] of Object.entries(tests)) {
  try {
    await test();
    console.log(`ok ${name}`);
  } catch (error) {
    failed += 1;
    console.error(`FAIL ${name}\n${error?.stack ?? error}`);
  }
}
if (failed) process.exit(1);
