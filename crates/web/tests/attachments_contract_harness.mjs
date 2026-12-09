/**
 * Real `70_stream.js` + `78_composer_attachments.js` + `80_souffle.js` with mocked fetch/DOM.
 */
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";
import { fileURLToPath } from "node:url";

const root = path.join(path.dirname(fileURLToPath(import.meta.url)), "..");
const JS70 = fs.readFileSync(path.join(root, "src/js/70_stream.js"), "utf8");
const JS75 = fs.readFileSync(path.join(root, "src/js/75_composer_souffle.js"), "utf8");
const JS78 = fs.readFileSync(path.join(root, "src/js/78_composer_attachments.js"), "utf8");
const JS80 = fs.readFileSync(path.join(root, "src/js/80_souffle.js"), "utf8");
const JS72 = fs.readFileSync(path.join(root, "src/js/72_lightbox.js"), "utf8");

/** The source of `file` between the `from` and `to` markers. */
function sliceSource(file, from, to) {
  const src = fs.readFileSync(path.join(root, "src/js", file), "utf8");
  const start = src.indexOf(from);
  const end = src.indexOf(to, start);
  if (start < 0 || end < 0) {
    throw new Error(`could not extract ${from} from ${file}`);
  }
  return src.slice(start, end);
}

function morphCosmosHelpersFrom60() {
  return (
    sliceSource("10_core.js", "/** Make `to` carry exactly", "function starOf") +
    sliceSource("60_constellation.js", "/** Keep star elements alive", "/* ---- orrery: the script turns")
  );
}

const JS60_MORPH = morphCosmosHelpersFrom60();

const OPEN_THREAD = "thread-nova";
const OTHER_THREAD = "thread-other";

function upstreamRejectedImagesNoticeFromRust() {
  const src = fs.readFileSync(path.join(root, "src/bootstrap.rs"), "utf8");
  const m = src.match(
    /pub const UPSTREAM_REJECTED_IMAGES_NOTICE: &str =\s*\n\s*"([^"]+)"/,
  );
  if (!m) {
    throw new Error("UPSTREAM_REJECTED_IMAGES_NOTICE not found in bootstrap.rs");
  }
  return m[1];
}

const UPLOAD_FAILED_MSG = "The image could not be uploaded. Try again.";
const TOO_MANY_MSG = "You can attach up to 6 images per message.";
const BUSY_MSG = "Images can be added once the reply arrives.";
const COMMAND_MSG = "A skill command cannot carry images.";
const TOO_HEAVY_MSG = "Images in one message must total 20 MiB or less.";
const UNREADABLE_MSG = "The image could not be read. Try another file.";
// Deliberately unlike the shipped words: proves the script reads them from the server.
const IMAGE_LABEL = "Staged picture";
const REMOVE_LABEL = "Drop picture";
const SENDING_STATUS = "Sending now";
const UPLOADING_STATUS = "Uploading now";
const FAILED_LABEL = "Never arrived";
const REJECTED_IMAGES_MSG = upstreamRejectedImagesNoticeFromRust();


function noticeTextForHref(href) {
  const error = new URL(href, "http://localhost/").searchParams.get("error");
  if (error === "upstream-rejected-images") return REJECTED_IMAGES_MSG;
  return "Your message did not reach the agent. Try again.";
}

function makeClipboardData(file) {
  return {
    files: [file],
    items: [
      {
        kind: "file",
        type: file.type,
        getAsFile: () => file,
      },
    ],
  };
}

function matchesCompound(node, selector) {
  if (!node?.attributes) return false;
  const parts = selector.match(/\[[^\]]+\]|\.[^.[\s#]+/g);
  if (!parts?.length) return matchesSimple(node, selector);
  return parts.every((part) => matchesSimple(node, part));
}

function matchesSimple(node, selector) {
  if (!node?.attributes) return false;
  if (selector.startsWith("[") && selector.endsWith("]")) {
    const inner = selector.slice(1, -1);
    const eq = inner.indexOf("=");
    if (eq < 0) return node.getAttribute(inner) !== null;
    const name = inner.slice(0, eq);
    const value = inner.slice(eq + 1).replace(/^["']|["']$/g, "");
    return node.getAttribute(name) === value;
  }
  if (selector.startsWith(".")) {
    return node.className.split(/\s+/).includes(selector.slice(1));
  }
  return false;
}

function absoluteUrl(raw) {
  return raw.startsWith("/") ? `http://localhost${raw}` : raw;
}

function userLineCount(rt) {
  return rt.document.querySelectorAll(".utterance--user").length;
}

function attachmentImgCount(rt) {
  return rt.document.querySelectorAll(".utterance__attachment-img").length;
}

function installMutationObserverPolyfill(sandbox) {
  const observed = new Map();
  sandbox.MutationObserver = class {
    constructor(callback) {
      this._callback = callback;
    }
    observe(target) {
      const list = observed.get(target) ?? [];
      list.push(this._callback);
      observed.set(target, list);
    }
    disconnect() {}
  };
  sandbox.__mutationAdded = (target, nodes) => {
    const record = [{ target, addedNodes: nodes, removedNodes: [] }];
    let el = target;
    while (el) {
      const list = observed.get(el) ?? [];
      for (const callback of list) callback(record);
      el = el.parent;
    }
  };
}

function createRuntime(js78 = JS78, js80 = JS80, js70 = JS70, options = {}) {
  const autoWire = options.autoWire !== false;
  const includeInitialComposer = options.includeInitialComposer !== false;
  const cosmosLayout = options.cosmosLayout === true;
  const disableMutationObserver = options.disableMutationObserver === true;
  // Real `showRejection` navigates: `morphCosmos` swaps in a fresh, empty composer form.
  const morphOnRejection = options.morphOnRejection === true;
  let apiRef = null;
  const calls = {
    postJson: [],
    getJson: [],
    postAttachment: [],
    showRejection: [],
    refreshStream: [],
    sendJson: [],
  };
  let postJsonQueue = [];
  let getJsonQueue = [];
  let attachmentQueue = [];
  let attachmentIdSeq = 0;
  const streamState = { serverMessageIds: [], liveAgentIds: [], viewSearch: "" };
  const objectUrls = new Map();
  const mutationHooks = { notify() {} };
  const focusState = { active: null };

  /** Attributes as a map that iterates `{ name, value }` like `Element.attributes`. */
  class AttributeMap extends Map {
    [Symbol.iterator]() {
      return [...this.entries()].map(([name, value]) => ({ name, value }))[Symbol.iterator]();
    }
  }

  class Element {
    constructor(tagName) {
      this.tagName = tagName.toUpperCase();
      this.children = [];
      this.parent = null;
      this.attributes = new AttributeMap();
      this.textContent = "";
      this.value = "";
      this.disabled = false;
      this.files = null;
    }
    getAttribute(name) {
      return this.attributes.get(name) ?? null;
    }
    hasAttribute(name) {
      return this.attributes.has(name);
    }
    setAttribute(name, value) {
      this.attributes.set(name, String(value));
    }
    removeAttribute(name) {
      this.attributes.delete(name);
    }
    toggleAttribute(name, force) {
      const on = force === undefined ? !this.hasAttribute(name) : force;
      if (on) this.setAttribute(name, "");
      else this.removeAttribute(name);
      return on;
    }
    get className() {
      return this.attributes.get("class") ?? "";
    }
    set className(value) {
      this.attributes.set("class", String(value));
    }
    // Like a browser: the `href` / `src` properties resolve against the page URL.
    get href() {
      return absoluteUrl(this.attributes.get("href") ?? "");
    }
    set href(value) {
      this.attributes.set("href", String(value));
    }
    get alt() {
      return this.attributes.get("alt") ?? "";
    }
    set alt(value) {
      this.attributes.set("alt", String(value));
    }
    get src() {
      return absoluteUrl(this.attributes.get("src") ?? "");
    }
    set src(value) {
      this.attributes.set("src", String(value));
    }
    get classList() {
      const el = this;
      const tokens = () =>
        new Set(el.className.split(/\s+/).filter((t) => t.length > 0));
      return {
        add(name) {
          const parts = tokens();
          parts.add(name);
          el.className = [...parts].join(" ");
        },
        remove(name) {
          const parts = tokens();
          parts.delete(name);
          el.className = [...parts].join(" ");
        },
        toggle(name, force) {
          const parts = tokens();
          const on = force === undefined ? !parts.has(name) : Boolean(force);
          if (on) parts.add(name);
          else parts.delete(name);
          el.className = [...parts].join(" ");
          return on;
        },
        contains(name) {
          return tokens().has(name);
        },
      };
    }
    append(...nodes) {
      const added = [];
      for (const node of nodes) {
        if (node.parent && node.parent !== this) {
          node.parent.children = node.parent.children.filter((c) => c !== node);
        }
        node.parent = this;
        this.children.push(node);
        added.push(node);
      }
      if (added.length) mutationHooks.notify(this, added);
    }
    replaceChildren(...nodes) {
      this.children = [];
      this.append(...nodes);
    }
    querySelector(selector) {
      return querySelector(this, selector);
    }
    querySelectorAll(selector) {
      return querySelectorAll(this, selector);
    }
    addEventListener(type, handler) {
      if (!this._listeners) this._listeners = new Map();
      const list = this._listeners.get(type) ?? [];
      list.push(handler);
      this._listeners.set(type, list);
    }
    dispatchEvent(event) {
      const list = this._listeners?.get(event.type) ?? [];
      for (const handler of list) handler(event);
    }
    click() {
      this.dispatchEvent({ type: "click" });
    }
    focus() {
      focusState.active = this;
    }
    closest(selector) {
      for (let node = this; node; node = node.parent) {
        if (matchesCompound(node, selector)) return node;
      }
      return null;
    }
    remove() {
      if (this.parent) {
        this.parent.children = this.parent.children.filter((c) => c !== this);
        this.parent = null;
      }
    }
    matches(sel) {
      return matchesCompound(this, sel);
    }
    insertBefore(child, ref) {
      if (!ref?.parent) return this.append(child);
      if (child.parent) child.parent.children = child.parent.children.filter((c) => c !== child);
      const idx = this.children.indexOf(ref);
      child.parent = this;
      this.children.splice(idx, 0, child);
      mutationHooks.notify(this, [child]);
    }
    get childNodes() {
      return this.children;
    }
    get firstElementChild() {
      return this.children[0] ?? null;
    }
    get nextElementSibling() {
      const siblings = this.parent?.children ?? [];
      return siblings[siblings.indexOf(this) + 1] ?? null;
    }
    isEqualNode(other) {
      return (
        !!other &&
        this.tagName === other.tagName &&
        this.textContent === other.textContent &&
        this.attributes.size === other.attributes.size &&
        [...this.attributes].every(({ name, value }) => other.getAttribute(name) === value) &&
        this.children.length === other.children.length &&
        this.children.every((child, i) => child.isEqualNode(other.children[i]))
      );
    }
    prepend(child) {
      if (child.parent && child.parent !== this) {
        child.parent.children = child.parent.children.filter((c) => c !== child);
      }
      child.parent = this;
      this.children.unshift(child);
    }
    contains(node) {
      if (node === this) return true;
      for (const child of this.children) {
        if (child.contains?.(node)) return true;
      }
      return false;
    }
    get lastElementChild() {
      return this.children[this.children.length - 1] ?? null;
    }
    get isConnected() {
      let node = this;
      while (node.parent) node = node.parent;
      return node === body;
    }
    scrollTo() {}
    scrollIntoView() {}
    replaceWith(node) {
      if (this.parent) {
        const idx = this.parent.children.indexOf(this);
        this.parent.children.splice(idx, 1, node);
        node.parent = this.parent;
        mutationHooks.notify(this.parent, [node]);
      }
    }
  }

  class HTMLElement extends Element {
    constructor(tagName = "div") {
      super(tagName);
    }
  }

  class HTMLFormElement extends HTMLElement {
    constructor() {
      super("form");
    }
    requestSubmit() {
      this.dispatchEvent({ type: "submit", target: this, preventDefault() {} });
    }
  }

  class HTMLTextAreaElement extends HTMLElement {
    constructor() {
      super("textarea");
    }
  }

  class HTMLDialogElement extends HTMLElement {
    constructor() {
      super("dialog");
      this.open = false;
    }
    showModal() {
      this.open = true;
    }
    close() {
      this.open = false;
      for (const handler of documentListeners.get("close") ?? []) {
        handler({ type: "close", target: this });
      }
    }
  }

  class HTMLInputElement extends HTMLElement {
    constructor() {
      super("input");
    }
  }

  function makeComposerForm() {
    const form = new HTMLFormElement();
    form.setAttribute("data-souffle", "");
    form.setAttribute("data-chat-composer", "");
    form.setAttribute("data-composer-post-path", "/api/turns");
    form.setAttribute("data-composer-stop-path", "/api/turns/stop");
    form.setAttribute("data-composer-attachments-path", "/api/attachments");
    form.setAttribute("data-composer-agent-id", "nova");
    form.setAttribute("data-composer-thread-id", OPEN_THREAD);
    form.setAttribute("data-composer-max-attachments", "6");
    form.setAttribute("data-composer-max-bytes", "5242880");
    form.setAttribute("data-composer-max-total-bytes", String(20 * 1024 * 1024));
    form.setAttribute("data-composer-command-prefix", "/");
    form.setAttribute("data-composer-skills-path", "/api/skills");
    form.setAttribute("data-ui-rejected-href", "/?error=turn-rejected");
    form.setAttribute(
      "data-ui-upstream-rejected-images-href",
      "/?agent=nova&error=upstream-rejected-images",
    );

    const notice = new Element("p");
    notice.setAttribute("data-composer-attachment-notice", "");
    notice.setAttribute("data-composer-notice-too-many", TOO_MANY_MSG);
    notice.setAttribute("data-composer-notice-upload-failed", UPLOAD_FAILED_MSG);
    notice.setAttribute("data-composer-notice-unsupported", "bad type");
    notice.setAttribute("data-composer-notice-too-large", "too big");
    notice.setAttribute("data-composer-notice-busy", BUSY_MSG);
    notice.setAttribute("data-composer-notice-command", COMMAND_MSG);
    notice.setAttribute("data-composer-notice-too-heavy", TOO_HEAVY_MSG);
    notice.setAttribute("data-composer-notice-unreadable", UNREADABLE_MSG);
    notice.setAttribute("hidden", "");
    const strip = new Element("div");
    strip.setAttribute("data-composer-attachments", "");
    strip.setAttribute("data-composer-image-label", IMAGE_LABEL);
    strip.setAttribute("data-composer-remove-label", REMOVE_LABEL);
    strip.setAttribute("hidden", "");
    const skills = new Element("div");
    skills.setAttribute("data-composer-skills", "");
    skills.setAttribute("role", "listbox");
    skills.setAttribute("hidden", "");
    const attach = new Element("button");
    attach.setAttribute("data-composer-attach", "");
    attach.setAttribute("type", "button");
    attach.setAttribute("hidden", "");
    const textarea = new HTMLTextAreaElement();
    textarea.setAttribute("data-composer-message", "");
    textarea.setAttribute("required", "");
    const stop = new Element("button");
    stop.setAttribute("data-composer-stop", "");
    stop.setAttribute("type", "submit");
    stop.setAttribute("hidden", "");
    const submit = new Element("button");
    submit.setAttribute("data-composer-submit", "");
    submit.setAttribute("type", "submit");
    const fileInput = new HTMLInputElement();
    fileInput.setAttribute("data-composer-file-input", "");
    fileInput.setAttribute("type", "file");
    fileInput.setAttribute("aria-hidden", "true");
    fileInput.setAttribute("tabindex", "-1");
    const status = new Element("p");
    status.setAttribute("data-composer-status", "");
    status.setAttribute("data-composer-status-sending", SENDING_STATUS);
    status.setAttribute("data-composer-status-uploading", UPLOADING_STATUS);

    form.append(notice, strip, skills, attach, fileInput, textarea, stop, submit, status);
    return { form, notice, strip, skills, attach, textarea, stop, submit, fileInput, status };
  }

  function querySelector(root, selector) {
    if (matchesCompound(root, selector)) return root;
    for (const child of root.children ?? []) {
      const hit = querySelector(child, selector);
      if (hit) return hit;
    }
    return null;
  }

  function querySelectorAll(root, selector) {
    const out = [];
    function walk(node) {
      if (matchesCompound(node, selector)) out.push(node);
      for (const child of node.children ?? []) walk(child);
    }
    walk(root);
    return out;
  }

  const body = new Element("body");
  const documentListeners = new Map();
  const chat = new Element("section");
  chat.setAttribute("data-chat-active-thread-id", OPEN_THREAD);
  body.append(chat);
  const stream = new Element("div");
  stream.setAttribute("data-stream", "");
  body.append(stream);
  stream.setAttribute("data-stream-failed-label", FAILED_LABEL);
  stream.setAttribute("data-stream-image-label", IMAGE_LABEL);
  stream.setAttribute("data-stream-user-label", "You");
  const lightbox = new HTMLDialogElement();
  lightbox.setAttribute("data-lightbox", "");
  const lightboxImage = new Element("img");
  lightboxImage.setAttribute("data-lightbox-image", "");
  const lightboxPrev = new Element("button");
  lightboxPrev.setAttribute("data-lightbox-prev", "");
  const lightboxNext = new Element("button");
  lightboxNext.setAttribute("data-lightbox-next", "");
  const lightboxClose = new Element("button");
  lightboxClose.setAttribute("data-lightbox-close", "");
  lightbox.append(lightboxImage, lightboxPrev, lightboxNext, lightboxClose);
  body.append(lightbox);

  let form = null;
  let notice = null;
  let strip = null;
  let skills = null;
  let attach = null;
  let textarea = null;
  let stop = null;
  let submit = null;
  let fileInput = null;
  const cosmosRootEl = new HTMLElement("div");
  cosmosRootEl.setAttribute("data-cosmos", "");
  const composerPane = new HTMLElement("div");
  if (cosmosLayout) {
    body.append(cosmosRootEl);
  }
  if (includeInitialComposer) {
    const built = makeComposerForm();
    form = built.form;
    notice = built.notice;
    strip = built.strip;
    skills = built.skills;
    attach = built.attach;
    textarea = built.textarea;
    stop = built.stop;
    submit = built.submit;
    fileInput = built.fileInput;
    if (cosmosLayout) {
      composerPane.append(form);
      cosmosRootEl.append(composerPane);
    } else {
      body.append(form);
    }
  }

  function newCosmosWithComposer(composerForm) {
    const c = new HTMLElement("div");
    c.setAttribute("data-cosmos", "");
    const pane = new HTMLElement("div");
    pane.append(composerForm);
    c.append(pane);
    return c;
  }

  const documentElement = new Element("html");
  documentElement.setAttribute("data-scripted", "");

  const document = {
    documentElement,
    body,
    querySelector(sel) {
      return querySelector(body, sel);
    },
    querySelectorAll(sel) {
      return querySelectorAll(body, sel);
    },
    get activeElement() {
      return focusState.active;
    },
    addEventListener(type, handler) {
      const list = documentListeners.get(type) ?? [];
      list.push(handler);
      documentListeners.set(type, list);
    },
    createElement(tag) {
      if (tag === "div") return new HTMLElement("div");
      if (tag === "img") return new Element("img");
      if (tag === "button") return new Element("button");
      if (tag === "article") return new Element("article");
      if (tag === "form") return new HTMLFormElement();
      if (tag === "p") return new Element("p");
      if (tag === "a") return new Element("a");
      if (tag === "textarea") return new HTMLTextAreaElement();
      return new Element(tag);
    },
  };

  async function postAttachmentBytesImpl(path, file, contentType) {
    calls.postAttachment.push({ body: file, type: contentType });
    if (attachmentQueue.length === 0) {
      return { ok: false, status: 500, json: { error: "server" } };
    }
    const next = attachmentQueue.shift();
    const raw = typeof next === "function" ? await next() : next;
    const json =
      raw.json && typeof raw.json === "function" ? await raw.json() : raw.json;
    return { ok: raw.ok, status: raw.status, json };
  }

  const useFakeTimers = options.fakeTimers === true;
  let fakeNow = 0;
  let fakeTimerId = 0;
  /** @type {Array<{ id: number, at: number, fn: Function }>} */
  const fakeTimers = [];
  const sandboxSetTimeout = useFakeTimers
    ? (fn, ms = 0) => {
        const id = ++fakeTimerId;
        fakeTimers.push({ id, at: fakeNow + Math.max(0, Number(ms) || 0), fn });
        return id;
      }
    : (fn, ms) => {
        const handle = setTimeout(fn, ms);
        handle.unref?.();
        return handle;
      };
  const sandboxClearTimeout = useFakeTimers
    ? (id) => {
        const idx = fakeTimers.findIndex((t) => t.id === id);
        if (idx >= 0) fakeTimers.splice(idx, 1);
      }
    : (handle) => clearTimeout(handle);

  const sandbox = {
    __streamState: streamState,
    requestAnimationFrame: () => 0,
    setTimeout: sandboxSetTimeout,
    clearTimeout: sandboxClearTimeout,
    document,
    HTMLElement,
    HTMLFormElement,
    HTMLTextAreaElement,
    HTMLInputElement,
    HTMLDialogElement,
    console,
    __sendJson: async (method, url) => {
      calls.sendJson.push({ method, url });
      return { ok: true, status: 204, json: null };
    },
    __getJson: async (url) => {
      calls.getJson.push({ url });
      if (getJsonQueue.length === 0) return { ok: true, status: 200, json: null };
      const next = getJsonQueue.shift();
      return typeof next === "function" ? await next() : next;
    },
    __postJson: async (url, body) => {
      calls.postJson.push({ url, body });
      if (postJsonQueue.length === 0) throw new Error("postJson queue empty");
      const next = postJsonQueue.shift();
      return typeof next === "function" ? await next() : next;
    },
    __postAttachmentBytes: postAttachmentBytesImpl,
    URLSearchParams,
    URL: {
      createObjectURL(file) {
        const url = `blob:mock-${objectUrls.size}`;
        objectUrls.set(url, file);
        return url;
      },
      revokeObjectURL(url) {
        objectUrls.delete(url);
      },
    },
    __showRejection: async (href) => {
      calls.showRejection.push(href);
      if (morphOnRejection) {
        const fresh = makeComposerForm();
        apiRef.morphCosmos(cosmosRootEl, newCosmosWithComposer(fresh.form));
      }
      for (const old of querySelectorAll(body, "[data-ui-notice]")) {
        old.remove();
      }
      const banner = document.createElement("p");
      banner.setAttribute("data-ui-notice", "true");
      banner.textContent = noticeTextForHref(href || "");
      body.append(banner);
    },
    __refreshStream: async () => {
      calls.refreshStream.push(true);
    },
    streamRegion: () => document.querySelector("[data-stream]"),
    settleScroll: () => {},
    cosmosData: () => "",
    getHtml: async () => null,
    $: (selector, root) => querySelector(root ?? body, selector),
    $$: (selector, root) => querySelectorAll(root ?? body, selector),
  };
  if (options.storage) {
    sandbox.localStorage = options.storage;
    sandbox.window = {
      localStorage: options.storage,
      addEventListener() {},
    };
  }
  if (!disableMutationObserver) {
    installMutationObserverPolyfill(sandbox);
    mutationHooks.notify = sandbox.__mutationAdded;
  } else {
    sandbox.MutationObserver = undefined;
  }

  const script = `(function () {
  "use strict";
  const $ = (selector, root) => {
    const base = root || document;
    if (base !== document && typeof base.querySelector === "function") {
      return base.querySelector(selector);
    }
    return document.querySelector(selector);
  };
  const $$ = (selector, root) => {
    const base = root || document;
    if (base !== document && typeof base.querySelectorAll === "function") {
      return base.querySelectorAll(selector);
    }
    return Array.from(document.querySelectorAll(selector));
  };
  function cssEscape(value) {
    return String(value).replace(/["\\\\]/g, "\\\\$&");
  }
  function viewSearch() { return __streamState.viewSearch || ""; }
  function cosmosData() { return ""; }
  function cosmosRoot() { return document.querySelector("[data-cosmos]"); }
  function reducedMotion() { return true; }
  function pulse() {}
  function coalesced(task) {
    let running = false;
    let again = false;
    return async function run() {
      if (running) { again = true; return; }
      running = true;
      try {
        do { again = false; await task(); } while (again);
      } finally { running = false; }
    };
  }
  async function getHtml() {
    const inner = document.createElement("div");
    inner.setAttribute("data-stream", "");
    inner.setAttribute("data-stream-failed-label", "${FAILED_LABEL}");
    inner.setAttribute("data-stream-image-label", "${IMAGE_LABEL}");
    inner.setAttribute("data-stream-user-label", "You");
    for (const id of __streamState.serverMessageIds) {
      const article = document.createElement("article");
      article.setAttribute("data-user-message", "");
      article.setAttribute("data-message-id", id);
      article.className = "utterance utterance--user";
      const p = document.createElement("p");
      p.className = "utterance__text";
      p.textContent = "server";
      article.append(p);
      inner.append(article);
    }
    for (const agentId of __streamState.liveAgentIds || []) {
      const article = document.createElement("article");
      article.setAttribute("data-live-agent", agentId);
      article.setAttribute("aria-busy", "true");
      article.className = "utterance utterance--agent";
      inner.append(article);
    }
    const outer = document.createElement("div");
    outer.append(inner);
    return outer;
  }
  const eventHandlers = new Map();
  function onEvent(type, handler) {
    const list = eventHandlers.get(type) || [];
    list.push(handler);
    eventHandlers.set(type, list);
  }
  function dispatchBusEvent(event) {
    for (const handler of eventHandlers.get(event.type) || []) handler(event);
  }
  async function postAttachmentBytes(path, file, contentType) {
    return __postAttachmentBytes(path, file, contentType);
  }
  async function postJson(path, body) {
    return __postJson(path, body);
  }
  async function getJson(path) {
    return __getJson(path);
  }
  async function sendJson(method, path, body) {
    return __sendJson(method, path, body);
  }
  async function showRejection(href) { return __showRejection(href); }
  ${js70}
  ${JS72}
  ${JS75}
  ${JS60_MORPH}
  ${js78}
  ${js80}
  return {
    breathe,
    stopTurn,
    wireSouffle,
    wireComposerAttachments,
    composerTryAddFiles,
    composerAttachmentIds,
    composerIsSendInFlight,
    composerAttachmentsUploading,
    syncComposerSendingLock,
    dispatchBusEvent,
    refreshStream,
    morphCosmos,
    wireLightbox,
    composerRestoreSavedDraft:
      typeof composerRestoreSavedDraft === "function" ? composerRestoreSavedDraft : undefined,
    composerFlushOpenDraft:
      typeof composerFlushOpenDraft === "function" ? composerFlushOpenDraft : undefined,
    clearComposerDraftForAgent:
      typeof clearComposerDraftForAgent === "function" ? clearComposerDraftForAgent : undefined,
    clearComposerDraftForCircle:
      typeof clearComposerDraftForCircle === "function" ? clearComposerDraftForCircle : undefined,
    clearAllComposerDrafts:
      typeof clearAllComposerDrafts === "function" ? clearAllComposerDrafts : undefined,
    pruneOrphanedComposerDrafts:
      typeof pruneOrphanedComposerDrafts === "function" ? pruneOrphanedComposerDrafts : undefined,
    completeComposerSkill:
      typeof completeComposerSkill === "function" ? completeComposerSkill : undefined,
  };
})()`;

  const api = vm.runInNewContext(script, sandbox, {
    filename: "attachments_bundle.js",
  });
  apiRef = api;
  if (autoWire) api.wireComposerAttachments();

  return {
    api,
    calls,
    objectUrls,
    lightbox,
    lightboxImage,
    lightboxPrev,
    lightboxNext,
    lightboxClose,
    activeElement() {
      return focusState.active;
    },
    /** Bubble `event` to the document listeners (delegated handlers). */
    dispatchDocument(event) {
      for (const handler of documentListeners.get(event.type) ?? []) handler(event);
    },
    /** The composer on the page now (a rejection morph replaces the one that sent). */
    liveComposer() {
      const live = querySelector(body, "form[data-souffle]");
      if (!live) return null;
      return {
        form: live,
        textarea: querySelector(live, "[data-composer-message]"),
        strip: querySelector(live, "[data-composer-attachments]"),
        notice: querySelector(live, "[data-composer-attachment-notice]"),
      };
    },
    form,
    attach,
    textarea,
    stop,
    submit,
    fileInput,
    notice,
    strip,
    skills,
    stream,
    advanceTimers(ms) {
      if (!useFakeTimers) throw new Error("advanceTimers requires fakeTimers: true");
      const target = fakeNow + Math.max(0, Number(ms) || 0);
      while (true) {
        fakeTimers.sort((a, b) => a.at - b.at || a.id - b.id);
        const next = fakeTimers[0];
        if (!next || next.at > target) break;
        fakeTimers.shift();
        fakeNow = next.at;
        next.fn();
      }
      fakeNow = target;
    },
    setServerMessageIds(ids) {
      streamState.serverMessageIds = [...ids];
    },
    setLiveAgentIds(ids) {
      streamState.liveAgentIds = [...ids];
    },
    setViewSearch(qs) {
      streamState.viewSearch = qs;
    },
    setPostJsonQueue(q) {
      postJsonQueue = [...q];
    },
    setGetJsonQueue(q) {
      getJsonQueue = [...q];
    },
    setAttachmentQueue(q) {
      attachmentQueue = [...q];
    },
    makePngFile(name = "x.png", size = 100) {
      return { type: "image/png", size, name };
    },
    attachmentNoticeText(forNotice = notice) {
      if (!forNotice) return "";
      return forNotice.getAttribute("hidden") ? "" : forNotice.textContent;
    },
    thumbCount(forStrip = strip) {
      return forStrip ? forStrip.children.length : 0;
    },
    submitDisabled(forSubmit = submit) {
      if (!forSubmit) return true;
      return forSubmit.getAttribute("disabled") !== null;
    },
    submitHidden(forSubmit = submit) {
      if (!forSubmit) return true;
      return forSubmit.getAttribute("hidden") !== null;
    },
    stopDisabled(forStop = stop) {
      if (!forStop) return true;
      return forStop.getAttribute("disabled") !== null;
    },
    stopHidden(forStop = stop) {
      if (!forStop) return true;
      return forStop.getAttribute("hidden") !== null;
    },
    turnNoticeText() {
      const banner = document.querySelector("[data-ui-notice]");
      return banner ? banner.textContent : "";
    },
    failedUserLine() {
      return document.querySelector(".utterance--failed");
    },
    body,
    document,
    cosmosRootEl,
    newCosmosWithComposer,
    makeComposerForm,
    dispatchBusEvent(event) {
      return api.dispatchBusEvent(event);
    },
    appendLocalUserLine({ messageId, pending }) {
      const article = new Element("article");
      article.className = "utterance utterance--user";
      if (messageId) article.setAttribute("data-message-id", messageId);
      if (pending) article.setAttribute("data-pending", "");
      else article.setAttribute("data-user-message", "");
      const text = new Element("p");
      text.className = "utterance__text";
      text.textContent = "local";
      article.append(text);
      stream.append(article);
      return article;
    },
  };
}

async function assertStreamRefreshAuthoritative(js78, js80, js70 = JS70) {
  {
    const r = createRuntime(js78, js80, js70);
    r.setServerMessageIds([]);
    r.appendLocalUserLine({ messageId: "ghost-id", pending: false });
    assert(userLineCount(r) === 1, "local id row before refresh");
    await r.api.refreshStream();
    assert(userLineCount(r) === 0, "server omits id -> local row removed");
  }

  {
    const r = createRuntime(js78, js80, js70);
    r.setServerMessageIds([]);
    r.appendLocalUserLine({ pending: true });
    assert(r.document.querySelector("[data-pending]"), "pending before refresh");
    await r.api.refreshStream();
    assert(r.document.querySelector("[data-pending]"), "pending without id survives refresh");
  }

  {
    const r = createRuntime(js78, js80, js70);
    r.setServerMessageIds([]);
    r.textarea.value = "refused dm";
    r.setPostJsonQueue([
      { ok: false, status: 409, json: { error: "turn_in_progress" } },
    ]);
    await r.api.breathe(r.form);
    assert(userLineCount(r) === 0, "refused send removes optimistic line");
    r.appendLocalUserLine({ messageId: "refused-ghost", pending: false });
    await r.api.refreshStream();
    assert(userLineCount(r) === 0, "refused ghost id not re-injected");
  }
}

async function assertMessageUserRemovedContracts(js78, js80) {
  const userEvt = (messageId, body = "hello") => ({
    type: "message.user",
    thread_id: OPEN_THREAD,
    message_id: messageId,
    body,
    created_at: "1",
  });
  const removedEvt = (messageId, threadId = OPEN_THREAD) => ({
    type: "message.user_removed",
    thread_id: threadId,
    message_id: messageId,
  });

  {
    const r = createRuntime(js78, js80);
    r.dispatchBusEvent(userEvt("msg-removed-live"));
    assert(userLineCount(r) === 1, "line before removed");
    r.dispatchBusEvent(removedEvt("msg-removed-live"));
    assert(userLineCount(r) === 0, "removed clears line live");
  }

  {
    const r = createRuntime(js78, js80);
    r.dispatchBusEvent(removedEvt("msg-tombstone-first"));
    r.dispatchBusEvent(userEvt("msg-tombstone-first"));
    assert(userLineCount(r) === 0, "tombstone before message.user blocks insert");
  }

  {
    const r = createRuntime(js78, js80);
    r.dispatchBusEvent(userEvt("msg-other-thread-removed"));
    r.dispatchBusEvent(removedEvt("msg-other-thread-removed", OTHER_THREAD));
    assert(userLineCount(r) === 1, "removed on other thread ignored");
  }

  {
    const r = createRuntime(js78, js80);
    r.dispatchBusEvent(userEvt("msg-refresh-tombstone"));
    r.dispatchBusEvent(removedEvt("msg-refresh-tombstone"));
    r.setServerMessageIds(["msg-refresh-tombstone"]);
    await r.api.refreshStream();
    assert(userLineCount(r) === 0, "tombstone strips id from server refresh");
  }

  {
    const r = createRuntime(js78, js80);
    assert(userLineCount(r) === 0, "empty stream before removed");
    r.stream.remove();
    r.dispatchBusEvent(removedEvt("msg-s3-no-prior-row"));
    const streamAgain = r.document.createElement("div");
    streamAgain.setAttribute("data-stream", "");
    r.body.append(streamAgain);
    r.dispatchBusEvent(userEvt("msg-s3-no-prior-row", "must not appear"));
    assert(userLineCount(r) === 0, "tombstone set without stream blocks later message.user");
  }

  {
    const r = createRuntime(js78, js80);
    r.dispatchBusEvent(removedEvt("msg-switch-clear"));
    assert(userLineCount(r) === 0, "removed on open thread");
    r.form.setAttribute("data-composer-thread-id", OTHER_THREAD);
    r.dispatchBusEvent(removedEvt("msg-other-warm", OTHER_THREAD));
    r.form.setAttribute("data-composer-thread-id", OPEN_THREAD);
    r.dispatchBusEvent(userEvt("msg-switch-clear", "back"));
    assert(userLineCount(r) === 1, "tombstone cleared after thread switch");
  }
}

async function assertMessageUserContracts(js78, js80) {
  // (a) remote client: two images -> one line, two imgs
  {
    const r = createRuntime(js78, js80);
    r.dispatchBusEvent({
      type: "message.user",
      thread_id: OPEN_THREAD,
      message_id: "msg-remote-2img",
      body: "from elsewhere",
      created_at: "1",
      attachments: [
        { id: "att_a", mime: "image/png" },
        { id: "att_b", mime: "image/png" },
      ],
    });
    assert(userLineCount(r) === 1, "remote user line");
    assert(attachmentImgCount(r) === 2, "remote attachments");
  }

  // (c) text-only event (no attachments key)
  {
    const r = createRuntime(js78, js80);
    r.dispatchBusEvent({
      type: "message.user",
      thread_id: OPEN_THREAD,
      message_id: "msg-text-only",
      body: "plain words",
      created_at: "1",
    });
    assert(userLineCount(r) === 1, "text-only line");
    assert(attachmentImgCount(r) === 0, "text-only has no imgs");
  }

  // duplicate message.user events dedupe by message_id
  {
    const r = createRuntime(js78, js80);
    const event = {
      type: "message.user",
      thread_id: OPEN_THREAD,
      message_id: "msg-dedup-twice",
      body: "once",
      created_at: "1",
    };
    r.dispatchBusEvent(event);
    r.dispatchBusEvent(event);
    assert(userLineCount(r) === 1, "duplicate bus events collapse to one line");
  }

  // (d) other thread ignored
  {
    const r = createRuntime(js78, js80);
    r.dispatchBusEvent({
      type: "message.user",
      thread_id: OTHER_THREAD,
      message_id: "msg-other-thread",
      body: "wrong canal",
      created_at: "1",
    });
    assert(userLineCount(r) === 0, "foreign thread ignored");
  }

  // openThreadId reads the souffle form, not a decoy outside it
  {
    const r = createRuntime(js78, js80);
    const decoy = r.document.createElement("div");
    decoy.setAttribute("data-composer-thread-id", OTHER_THREAD);
    r.body.prepend(decoy);
    r.dispatchBusEvent({
      type: "message.user",
      thread_id: OPEN_THREAD,
      message_id: "msg-form-thread-scope",
      body: "on open thread",
      created_at: "1",
    });
    assert(userLineCount(r) === 1, "composer form thread id scopes SSE");
  }

  const okUpload = () => ({
    ok: true,
    status: 201,
    json: { id: "att_send", mime: "image/png" },
  });

  async function sendWithEventOrder(eventFirst) {
    const r = createRuntime(js78, js80);
    const messageId = eventFirst ? "msg-order-a" : "msg-order-b";
    const bodyText = "send dedup";
    r.setAttachmentQueue([okUpload()]);
    r.api.composerTryAddFiles(r.form, [r.makePngFile()]);
    await new Promise((res) => setTimeout(res, 30));
    r.textarea.value = bodyText;
    let releasePost;
    r.setPostJsonQueue([
      () =>
        new Promise((resolve) => {
          releasePost = () =>
            resolve({
              ok: true,
              status: 200,
              json: { user_message_id: messageId },
            });
        }),
    ]);
    const turn = r.api.breathe(r.form);
    for (let i = 0; i < 50; i++) {
      if (r.document.querySelector("[data-pending]")) break;
      await new Promise((res) => setTimeout(res, 1));
    }
    const busEvent = {
      type: "message.user",
      thread_id: OPEN_THREAD,
      message_id: messageId,
      body: eventFirst ? "different bus body only" : bodyText,
      created_at: "1",
      attachments: [{ id: "att_send", mime: "image/png" }],
    };
    if (eventFirst) r.dispatchBusEvent(busEvent);
    r.setServerMessageIds([messageId]);
    releasePost();
    await turn;
    if (!eventFirst) r.dispatchBusEvent(busEvent);
    const lines = userLineCount(r);
    assert(lines === 1, `one line when event ${eventFirst ? "before" : "after"} POST (got ${lines})`);
  }

  await sendWithEventOrder(true);
  await sendWithEventOrder(false);

  // root user_message_id (not signature): bus body differs; only id dedup can yield one line
  {
    const r = createRuntime(js78, js80);
    const messageId = "msg-root-id-dedup";
    r.textarea.value = "optimistic only";
    let releasePost;
    r.setPostJsonQueue([
      () =>
        new Promise((resolve) => {
          releasePost = () =>
            resolve({
              ok: true,
              status: 200,
              json: { user_message_id: messageId, completed: { assistant_message_id: "a1" } },
            });
        }),
    ]);
    const turn = r.api.breathe(r.form);
    for (let i = 0; i < 50; i++) {
      if (r.document.querySelector("[data-pending]")) break;
      await new Promise((res) => setTimeout(res, 1));
    }
    r.dispatchBusEvent({
      type: "message.user",
      thread_id: OPEN_THREAD,
      message_id: messageId,
      body: "different bus body",
      created_at: "1",
    });
    r.setServerMessageIds([messageId]);
    releasePost();
    await turn;
    assert(userLineCount(r) === 1, "root user_message_id dedup by id");
  }
}

async function assertScopedDraftRestore(js78, js80) {
  const r = createRuntime(js78, js80);
  const decoy = r.document.createElement("textarea");
  decoy.setAttribute("data-composer-message", "");
  decoy.value = "";
  r.body.prepend(decoy);
  const draft = "scoped restore";
  r.textarea.value = draft;
  r.setPostJsonQueue([
    { ok: false, status: 409, json: { error: "turn_in_progress" } },
  ]);
  await r.api.breathe(r.form);
  assert(r.textarea.value === draft, "form textarea must restore draft");
  assert(decoy.value === "", "earlier global match must not receive draft");
}

function assert(cond, msg) {
  if (!cond) throw new Error(msg);
}

const TICK_MS = 40;

async function waitTicks(n = 1) {
  for (let i = 0; i < n; i += 1) {
    await new Promise((res) => setTimeout(res, TICK_MS));
  }
}

async function uploadViaFileInput(r, bundle, file) {
  bundle.fileInput.files = [file];
  bundle.fileInput.dispatchEvent({ type: "change" });
  await waitTicks();
}

/** `navigate` → `morphCosmos` only (no extra `wireComposerAttachments` in the harness). */
function morphSwapViaCosmos(r, { retainForm = false } = {}) {
  if (retainForm) {
    const bundle = {
      form: r.form,
      notice: r.notice,
      strip: r.strip,
      attach: r.attach,
      textarea: r.textarea,
      submit: r.submit,
      fileInput: r.fileInput,
    };
    r.api.morphCosmos(r.cosmosRootEl, r.newCosmosWithComposer(r.form));
    return bundle;
  }
  const fresh = r.makeComposerForm();
  r.api.morphCosmos(r.cosmosRootEl, r.newCosmosWithComposer(fresh.form));
  return fresh;
}

/** A composer inserted after boot is wired once by the observer; re-wiring is idempotent. */
async function assertLateInsertedComposerIsWired(js78, js80 = JS80) {
  const r = createRuntime(js78, js80, JS70, {
    includeInitialComposer: false,
    autoWire: true,
  });
  const late = r.makeComposerForm();
  r.body.append(late.form);

  assert(
    late.attach.getAttribute("hidden") === null,
    "+ must be unhidden after late insert (observer or morph wire)",
  );
  let inputClicks = 0;
  late.fileInput.addEventListener("click", () => {
    inputClicks += 1;
  });
  late.attach.click();
  assert(inputClicks === 1, "attach click must open file input");

  const clickHandlers = late.attach._listeners?.get("click") ?? [];
  r.api.wireComposerAttachments();
  r.api.wireComposerAttachments();
  const clickHandlersAgain = late.attach._listeners?.get("click") ?? [];
  assert(
    clickHandlersAgain.length === clickHandlers.length,
    "wireComposerAttachments must not double-bind attach",
  );

  r.setAttachmentQueue([
    { ok: true, status: 201, json: { id: "att_one_pick", mime: "image/png" } },
  ]);
  await uploadViaFileInput(r, late, r.makePngFile());
  assert(
    r.calls.postAttachment.length === 1,
    `one file pick must produce one upload (got ${r.calls.postAttachment.length})`,
  );
  assert(late.strip.children.length === 1, "late form must show thumbnail");
}

/** Images alone can be sent; an empty or blank draft cannot. */
async function assertImageOnlySendAndBlockedEmptyDrafts(js78, js80 = JS80) {
  const r = createRuntime(js78, js80);
  assert(
    r.textarea.getAttribute("required") === null,
    "scripted init must drop required on textarea",
  );

  r.textarea.value = "";
  assert(r.submitDisabled(), "empty text and no image must disable send");
  await r.api.breathe(r.form);
  assert(r.calls.postJson.length === 0, "empty draft must not POST /api/turns");

  r.setAttachmentQueue([
    { ok: true, status: 201, json: { id: "att_img_only", mime: "image/png" } },
  ]);
  await uploadViaFileInput(r, {
    fileInput: r.fileInput,
    strip: r.strip,
  }, r.makePngFile());
  r.textarea.value = "";
  assert(!r.submitDisabled(r.submit), "send enabled with image and empty text");
  r.setPostJsonQueue([
    { ok: true, status: 200, json: { user_message_id: "msg-img-only" } },
  ]);
  await r.api.breathe(r.form);
  assert(r.calls.postJson.length === 1, "image-only must POST once");
  const turn = r.calls.postJson[0];
  assert(turn.url === "/api/turns" || turn.body, "turn POST recorded");
  assert(turn.body?.message === "", `image-only message: ${JSON.stringify(turn.body)}`);
  assert(
    JSON.stringify(turn.body?.attachment_ids) === '["att_img_only"]',
    `attachment_ids: ${JSON.stringify(turn.body?.attachment_ids)}`,
  );

  const r2 = createRuntime(js78, js80);
  r2.textarea.value = "   ";
  assert(r2.submitDisabled(), "whitespace-only without images blocks send");
  await r2.api.breathe(r2.form);
  assert(r2.calls.postJson.length === 0, "whitespace-only must not POST");
}

/** Composers swapped by the real `morphCosmos` keep working, and a kept one is not wired twice. */
async function assertSendsAcrossMorphedComposers(js78, js80 = JS80) {
  const r = createRuntime(js78, js80, JS70, { cosmosLayout: true });
  let uploadSerial = 0;
  const nextUpload = () => ({
    ok: true,
    status: 201,
    json: { id: `att_morph_${++uploadSerial}`, mime: "image/png" },
  });

  r.setAttachmentQueue([nextUpload()]);
  await uploadViaFileInput(r, {
    fileInput: r.fileInput,
    strip: r.strip,
  }, r.makePngFile("first.png"));
  r.textarea.value = "";
  r.setPostJsonQueue([
    { ok: true, status: 200, json: { user_message_id: "msg-morph-1" } },
  ]);
  await r.api.breathe(r.form);
  assert(!r.api.composerIsSendInFlight(r.form), "in-flight cleared after success");
  assert(r.thumbCount() === 0, "strip cleared after success");
  assert(r.calls.postAttachment.length === 1, "first attachment upload");
  assert(r.calls.postJson.length === 1, "first turn");
  const id1 = r.calls.postJson[0].body.attachment_ids[0];
  assert(id1 === "att_morph_1", `first id ${id1}`);

  let composer = morphSwapViaCosmos(r);
  r.form = composer.form;
  assert(
    composer.attach.getAttribute("hidden") === null,
    "morph-swapped composer must be wired via observer",
  );
  r.setAttachmentQueue([nextUpload()]);
  await uploadViaFileInput(r, composer, r.makePngFile("second.png"));
  composer.textarea.value = "";
  r.setPostJsonQueue([
    { ok: true, status: 200, json: { user_message_id: "msg-morph-2" } },
  ]);
  await r.api.breathe(composer.form);
  assert(!r.api.composerIsSendInFlight(composer.form), "in-flight cleared after 2nd success");
  assert(r.thumbCount(composer.strip) === 0, "strip cleared after 2nd success");
  assert(r.calls.postAttachment.length === 2, "two attachment POSTs");
  assert(r.calls.postJson.length === 2, "two turn POSTs");
  const id2 = r.calls.postJson[1].body.attachment_ids[0];
  assert(id2 === "att_morph_2", `second id ${id2}`);
  assert(id1 !== id2, "second send must not reuse first attachment id");
  assert(r.calls.postJson[1].body.message === "", "second send image-only body");

  composer = morphSwapViaCosmos(r);
  r.form = composer.form;
  r.setAttachmentQueue([nextUpload()]);
  await uploadViaFileInput(r, composer, r.makePngFile("fail.png"));
  composer.textarea.value = "will fail";
  r.setPostJsonQueue([
    { ok: false, status: 409, json: { error: "turn_in_progress" } },
  ]);
  await r.api.breathe(composer.form);
  assert(!r.api.composerIsSendInFlight(composer.form), "in-flight cleared after failure");
  assert(r.thumbCount(composer.strip) > 0, "strip kept after failed send");
  assert(r.calls.postAttachment.length === 3, "third upload before failed turn");

  const afterFail = morphSwapViaCosmos(r);
  r.form = afterFail.form;
  r.setAttachmentQueue([nextUpload()]);
  await uploadViaFileInput(r, afterFail, r.makePngFile("oversize.png", 9_000_000));
  const noticeText = r.attachmentNoticeText(afterFail.notice);
  assert(noticeText === "too big", `oversize notice after morph: "${noticeText}"`);

  const survive = morphSwapViaCosmos(r, { retainForm: true });
  r.api.wireComposerAttachments();
  const uploadsBeforeSurvivePick = r.calls.postAttachment.length;
  r.setAttachmentQueue([nextUpload()]);
  await uploadViaFileInput(r, survive, r.makePngFile("survive.png"));
  assert(
    r.calls.postAttachment.length === uploadsBeforeSurvivePick + 1,
    `survive morph must upload once per pick (got ${r.calls.postAttachment.length - uploadsBeforeSurvivePick})`,
  );

  // Open browser dialog inside cosmosRootEl must survive morphCosmos without being detached.
  const openBrowserDialog = r.document.createElement("dialog");
  openBrowserDialog.setAttribute("data-browser-dialog", "");
  openBrowserDialog.setAttribute("open", "");
  let browserDialogRemoved = false;
  const origRemove = openBrowserDialog.remove.bind(openBrowserDialog);
  openBrowserDialog.remove = () => {
    browserDialogRemoved = true;
    origRemove();
  };
  r.cosmosRootEl.append(openBrowserDialog);

  const freshWithClosedBrowser = r.newCosmosWithComposer(r.makeComposerForm().form);
  const freshBrowserDialog = r.document.createElement("dialog");
  freshBrowserDialog.setAttribute("data-browser-dialog", "");
  freshWithClosedBrowser.append(freshBrowserDialog);
  r.api.morphCosmos(r.cosmosRootEl, freshWithClosedBrowser);
  assert(
    !browserDialogRemoved &&
      r.cosmosRootEl.querySelector("[data-browser-dialog]") === openBrowserDialog &&
      openBrowserDialog.hasAttribute("open"),
    "open [data-browser-dialog] must remain mounted in place across morphCosmos without detaching its live iframe",
  );
}

/** Only the observer wires a composer that navigation swapped in. */
async function assertMorphedComposerNeedsTheObserver(js78 = JS78) {
  const r = createRuntime(js78, JS80, JS70, {
    cosmosLayout: true,
    disableMutationObserver: true,
    autoWire: true,
  });
  const fresh = r.makeComposerForm();
  r.api.morphCosmos(r.cosmosRootEl, r.newCosmosWithComposer(fresh.form));
  r.setAttachmentQueue([
    { ok: true, status: 201, json: { id: "att_no_obs", mime: "image/png" } },
  ]);
  await uploadViaFileInput(r, fresh, r.makePngFile());
  assert(
    r.calls.postAttachment.length === 0,
    "morph swap without observer must not upload",
  );
}

async function stageOneUploadedImage(r, id = "att_persist") {
  r.setAttachmentQueue([
    { ok: true, status: 201, json: { id, mime: "image/png" } },
  ]);
  r.api.composerTryAddFiles(r.form, [r.makePngFile()]);
  await waitTicks();
}

async function waitForComposerSending(r, targetForm = r.form) {
  for (let i = 0; i < 50; i++) {
    if (targetForm.getAttribute("data-composer-sending") !== null) return;
    await new Promise((res) => setTimeout(res, 2));
  }
  throw new Error("timed out waiting for data-composer-sending");
}

function attachmentIdsEqual(a, b) {
  if (!Array.isArray(a) || !Array.isArray(b) || a.length !== b.length) return false;
  return a.every((id, i) => id === b[i]);
}

/** Paste + file pick that would upload if not blocked (queue must be primed). */
async function attemptAddDuringFlight(r) {
  const uploadsAt = r.calls.postAttachment.length;
  const thumbsAt = r.thumbCount();
  r.setAttachmentQueue([
    { ok: true, status: 201, json: { id: "att_would_add", mime: "image/png" } },
  ]);
  const pasteFile = r.makePngFile("pasted-in-flight.png");
  r.textarea.dispatchEvent({
    type: "paste",
    clipboardData: makeClipboardData(pasteFile),
    preventDefault() {
      this.defaultPrevented = true;
    },
  });
  r.fileInput.files = [r.makePngFile("picked-in-flight.png")];
  r.fileInput.dispatchEvent({ type: "change" });
  await waitTicks();
  assert(
    r.calls.postAttachment.length === uploadsAt,
    `in-flight must not POST /api/attachments (got ${r.calls.postAttachment.length - uploadsAt} extra)`,
  );
  assert(r.thumbCount() === thumbsAt, "in-flight strip must stay unchanged");
}

async function assertComposerPersistClearContracts(js78, js80 = JS80) {
  // (2) 502 upstream failure with root user_message_id clears strip and text
  {
    const r = createRuntime(js78, js80);
    const draft = "upstream blew up";
    r.textarea.value = draft;
    await stageOneUploadedImage(r);
    r.setPostJsonQueue([
      {
        ok: false,
        status: 502,
        json: {
          error: "upstream_failed",
          user_message_id: "msg-upstream-persisted",
        },
      },
    ]);
    await r.api.breathe(r.form);
    assert(r.thumbCount() === 0, "502+persisted id must clear strip");
    assert(r.textarea.value === "", "502+persisted id must clear text");
  }

  // 503 missing_byok without root user_message_id keeps strip and text
  {
    const r = createRuntime(js78, js80);
    const draft = "no byok";
    r.textarea.value = draft;
    await stageOneUploadedImage(r, "att_503");
    r.setPostJsonQueue([
      { ok: false, status: 503, json: { error: "missing_byok", detail: "configure llm" } },
    ]);
    await r.api.breathe(r.form);
    assert(r.thumbCount() > 0, "503 without id must keep strip");
    assert(r.textarea.value === draft, "503 without id must keep text");
  }

  // (3) 409 and 415 keep strip and restore text
  {
    const r = createRuntime(js78, js80);
    const draft = "busy";
    r.textarea.value = draft;
    await stageOneUploadedImage(r, "att_409");
    r.setPostJsonQueue([
      { ok: false, status: 409, json: { error: "turn_in_progress" } },
    ]);
    await r.api.breathe(r.form);
    assert(r.thumbCount() > 0, "409 must keep strip");
    assert(r.textarea.value === draft, "409 must restore text");
  }
  {
    const r = createRuntime(js78, js80);
    const draft = "bad attach";
    r.textarea.value = draft;
    await stageOneUploadedImage(r, "att_415");
    r.setPostJsonQueue([
      { ok: false, status: 415, json: { error: "unsupported_attachment" } },
    ]);
    await r.api.breathe(r.form);
    assert(r.thumbCount() > 0, "415 must keep strip");
    assert(r.textarea.value === draft, "415 must restore text");
  }

  // (4) group 202 with root user_message_id clears
  {
    const r = createRuntime(js78, js80);
    r.textarea.value = "group async";
    await stageOneUploadedImage(r, "att_202");
    r.setPostJsonQueue([
      {
        ok: true,
        status: 202,
        json: { user_message_id: "msg-group-202" },
      },
    ]);
    await r.api.breathe(r.form);
    assert(r.thumbCount() === 0, "202+persisted id must clear strip");
    assert(r.textarea.value === "", "202+persisted id must clear text");
  }

  // (1) DM refusal ordering: user, removed, then 4xx — strip and text stay
  {
    const r = createRuntime(js78, js80);
    const draft = "dm refused";
    const messageId = "msg-dm-refused-order";
    r.textarea.value = draft;
    await stageOneUploadedImage(r, "att_dm_ref");
    let releasePost;
    r.setPostJsonQueue([
      () =>
        new Promise((resolve) => {
          releasePost = () =>
            resolve({
              ok: false,
              status: 409,
              json: { error: "turn_rejected" },
            });
        }),
    ]);
    const turn = r.api.breathe(r.form);
    for (let i = 0; i < 50; i++) {
      if (r.document.querySelector("[data-pending]")) break;
      await new Promise((res) => setTimeout(res, 2));
    }
    r.dispatchBusEvent({
      type: "message.user",
      thread_id: OPEN_THREAD,
      message_id: messageId,
      body: draft,
      created_at: "1",
      attachments: [{ id: "att_dm_ref", mime: "image/png" }],
    });
    r.dispatchBusEvent({
      type: "message.user_removed",
      thread_id: OPEN_THREAD,
      message_id: messageId,
    });
    releasePost();
    await turn;
    assert(r.thumbCount() > 0, "DM refusal ordering must keep strip");
    assert(r.textarea.value === draft, "DM refusal ordering must restore text");
  }

  // (5) message.user before POST: the reply still settles the draft
  {
    const r = createRuntime(js78, js80);
    const draft = "late post";
    r.textarea.value = draft;
    await stageOneUploadedImage(r, "att_bus_first");
    let releasePost;
    r.setPostJsonQueue([
      () =>
        new Promise((resolve) => {
          releasePost = () =>
            resolve({
              ok: true,
              status: 200,
              json: { user_message_id: "msg-bus-before-post" },
            });
        }),
    ]);
    const turn = r.api.breathe(r.form);
    for (let i = 0; i < 50; i++) {
      if (r.document.querySelector("[data-pending]")) break;
      await new Promise((res) => setTimeout(res, 2));
    }
    r.dispatchBusEvent({
      type: "message.user",
      thread_id: OPEN_THREAD,
      message_id: "msg-bus-before-post",
      body: draft,
      created_at: "1",
      attachments: [{ id: "att_bus_first", mime: "image/png" }],
    });
    releasePost();
    await turn;
    assert(r.thumbCount() === 0, "POST with user_message_id must clear strip");
    assert(r.objectUrls.size === 0, "POST with user_message_id revokes previews");
  }
}

async function assertComposerInFlightSendingContracts(js78, js80 = JS80) {
  {
    const r = createRuntime(js78, js80);
    const draft = "in flight lock";
    r.textarea.value = draft;
    await stageOneUploadedImage(r, "att_flight");
    let fileInputClicks = 0;
    r.fileInput.addEventListener("click", () => {
      fileInputClicks += 1;
    });
    let releasePost;
    r.setPostJsonQueue([
      () =>
        new Promise((resolve) => {
          releasePost = () =>
            resolve({ ok: false, status: 409, json: { error: "turn_in_progress" } });
        }),
    ]);
    const turn = r.api.breathe(r.form);
    await waitForComposerSending(r);
    assert(r.textarea.value === "", "sent text must leave the composer at once");
    assert(r.thumbCount() === 0, "sent images must leave the composer at once");
    assert(
      r.objectUrls.size === 1,
      "previews of a send in flight stay alive until the reply",
    );
    assert(
      r.textarea.getAttribute("readonly") === null,
      "the next message can be typed during flight",
    );
    assert(
      r.attach.getAttribute("disabled") !== null,
      "attach control disabled during flight",
    );
    r.attach.click();
    assert(fileInputClicks === 0, "+ click during flight must not open file picker");
    await attemptAddDuringFlight(r);
    releasePost();
    await turn;
    assert(r.thumbCount() > 0, "refusal must restore editable strip");
    assert(r.textarea.value === draft, "refusal must keep draft text");
    assert(
      r.api.composerAttachmentIds(r.form).join(",") === "att_flight",
      "refusal must preserve attachment ids",
    );
    assert(
      r.form.getAttribute("data-composer-sending") === null,
      "sending state must clear after refusal",
    );
    assert(
      r.document.querySelectorAll(".composer-attachment-remove").length > 0,
      "remove buttons return after refusal",
    );
  }
  {
    const r = createRuntime(js78, js80);
    const draft = "network drop";
    const attId = "att_network_keep";
    r.textarea.value = draft;
    await stageOneUploadedImage(r, attId);
    r.setPostJsonQueue([{ ok: false, status: 0, json: null }]);
    await r.api.breathe(r.form);
    assert(r.thumbCount() > 0, "network error must keep strip");
    assert(r.textarea.value === draft, "network error must keep draft text");
    assert(
      r.api.composerAttachmentIds(r.form).join(",") === attId,
      "network error must preserve attachment ids",
    );
    assert(
      r.form.getAttribute("data-composer-sending") === null,
      "sending state must clear after network error",
    );
    assert(
      r.textarea.getAttribute("readonly") === null,
      "textarea editable after network error",
    );
  }
  {
    const r = createRuntime(js78, js80);
    const draft = "retry same ids";
    const attA = "att_retry_a";
    const attB = "att_retry_b";
    const expectedIds = [attA, attB];
    r.textarea.value = draft;
    await stageOneUploadedImage(r, attA);
    r.setAttachmentQueue([
      { ok: true, status: 201, json: { id: attB, mime: "image/png" } },
    ]);
    r.api.composerTryAddFiles(r.form, [r.makePngFile("second.png")]);
    await waitTicks();
    let releaseFirst;
    r.setPostJsonQueue([
      () =>
        new Promise((resolve) => {
          releaseFirst = () =>
            resolve({ ok: false, status: 409, json: { error: "turn_in_progress" } });
        }),
    ]);
    const firstTurn = r.api.breathe(r.form);
    await waitForComposerSending(r);
    releaseFirst();
    await firstTurn;
    const firstIds = r.calls.postJson[0]?.body?.attachment_ids;
    assert(
      attachmentIdsEqual(firstIds, expectedIds),
      `first POST attachment_ids expected ${JSON.stringify(expectedIds)}, got ${JSON.stringify(firstIds)}`,
    );
    r.setPostJsonQueue([
      {
        ok: true,
        status: 200,
        json: { user_message_id: "msg-retry-same-ids" },
      },
    ]);
    await r.api.breathe(r.form);
    const secondIds = r.calls.postJson[1]?.body?.attachment_ids;
    assert(
      attachmentIdsEqual(secondIds, firstIds),
      `second POST must repeat attachment_ids (got ${JSON.stringify(secondIds)})`,
    );
  }
  {
    const r = createRuntime(js78, js80);
    r.textarea.value = "cleared on id";
    await stageOneUploadedImage(r, "att_flight_ok");
    r.setPostJsonQueue([
      {
        ok: true,
        status: 200,
        json: { user_message_id: "msg-flight-clear" },
      },
    ]);
    await r.api.breathe(r.form);
    assert(r.thumbCount() === 0, "root user_message_id must clear strip");
    assert(r.textarea.value === "", "root user_message_id must clear text");
    assert(r.objectUrls.size === 0, "persisted send revokes its previews");
  }
  {
    // A 200 without `user_message_id` was still accepted: the draft must not come back.
    const r = createRuntime(js78, js80);
    r.textarea.value = "accepted without id";
    await stageOneUploadedImage(r, "att_no_id");
    r.setPostJsonQueue([{ ok: true, status: 200, json: {} }]);
    await r.api.breathe(r.form);
    assert(r.thumbCount() === 0, "200 without id must not restore strip");
    assert(r.textarea.value === "", "200 without id must not restore text");
    assert(r.objectUrls.size === 0, "200 without id revokes previews");
  }
  {
    // Typed ahead during flight, then refused: nothing the user wrote is lost.
    const r = createRuntime(js78, js80);
    r.textarea.value = "first thought";
    let releasePost;
    r.setPostJsonQueue([
      () =>
        new Promise((resolve) => {
          releasePost = () =>
            resolve({ ok: false, status: 409, json: { error: "turn_in_progress" } });
        }),
    ]);
    const turn = r.api.breathe(r.form);
    await waitForComposerSending(r);
    r.textarea.value = "second thought";
    releasePost();
    await turn;
    assert(
      r.textarea.value === "first thought\nsecond thought",
      `refused text goes back before the typed-ahead text, got ${JSON.stringify(r.textarea.value)}`,
    );
  }
}

/** Real rejections navigate: the draft must land in the composer that replaced the sender. */
async function assertRefusalRestoresIntoMorphedComposer(js78, js80 = JS80) {
  const refusals = [
    { status: 409, json: { error: "turn_in_progress" } },
    { status: 503, json: { error: "missing_byok", detail: "configure llm" } },
    { status: 502, json: { error: "upstream_rejected_images" } },
    { status: 0, json: null },
  ];
  for (const refusal of refusals) {
    const label = refusal.json?.error ?? "network";
    const r = createRuntime(js78, js80, JS70, { cosmosLayout: true, morphOnRejection: true });
    r.textarea.value = `draft ${label}`;
    await stageOneUploadedImage(r, `att_${label}`);
    r.setPostJsonQueue([{ ok: false, ...refusal }]);
    await r.api.breathe(r.form);
    const live = r.liveComposer();
    assert(live && live.form !== r.form, `${label}: rejection swapped the composer`);
    assert(
      live.textarea.value === `draft ${label}`,
      `${label}: text restored into the live composer, got ${JSON.stringify(live.textarea.value)}`,
    );
    assert(r.thumbCount(live.strip) === 1, `${label}: image restored into the live composer`);
    assert(
      r.api.composerAttachmentIds(live.form).join(",") === `att_${label}`,
      `${label}: attachment id restored`,
    );
    assert(r.objectUrls.size === 1, `${label}: restored preview stays alive`);
  }
  {
    // The user left for another conversation and the refusal does not navigate back:
    // the draft is dropped, not pushed into the other conversation's composer.
    const r = createRuntime(js78, js80, JS70, { cosmosLayout: true });
    r.textarea.value = "meant for nova";
    await stageOneUploadedImage(r, "att_elsewhere");
    let releasePost;
    r.setPostJsonQueue([
      () =>
        new Promise((resolve) => {
          releasePost = () =>
            resolve({ ok: false, status: 400, json: { error: "unknown_attachment" } });
        }),
    ]);
    const turn = r.api.breathe(r.form);
    await waitForComposerSending(r);
    const elsewhere = r.makeComposerForm();
    elsewhere.form.setAttribute("data-composer-thread-id", OTHER_THREAD);
    r.api.morphCosmos(r.cosmosRootEl, r.newCosmosWithComposer(elsewhere.form));
    releasePost();
    await turn;
    assert(elsewhere.textarea.value === "", "draft must not move to another conversation");
    assert(r.thumbCount(elsewhere.strip) === 0, "images must not move to another conversation");
    assert(r.objectUrls.size === 0, "dropped draft revokes its previews");
  }
}

/** A `message.user` echo of the user's own image send must not add a second line. */
async function assertOwnImageEchoDedupDuringFlight(js78, js80 = JS80) {
  const r = createRuntime(js78, js80);
  const draft = "look at this";
  r.textarea.value = draft;
  await stageOneUploadedImage(r, "att_echo");
  let releasePost;
  r.setPostJsonQueue([
    () =>
      new Promise((resolve) => {
        releasePost = () =>
          resolve({ ok: true, status: 200, json: { user_message_id: "msg-echo" } });
      }),
  ]);
  const turn = r.api.breathe(r.form);
  await waitForComposerSending(r);
  r.dispatchBusEvent({
    type: "message.user",
    thread_id: OPEN_THREAD,
    message_id: "msg-echo",
    body: draft,
    created_at: "1",
    attachments: [{ id: "att_echo", mime: "image/png" }],
  });
  assert(
    userLineCount(r) === 1,
    `echo during flight must merge into the preview (got ${userLineCount(r)} lines)`,
  );
  r.setServerMessageIds(["msg-echo"]);
  releasePost();
  await turn;
  assert(userLineCount(r) === 1, "one line after the reply");
}

function statusText(form) {
  return form.querySelector("[data-composer-status]")?.textContent ?? "";
}

/** Staged images belong to a conversation, not to one composer element. */
async function assertDraftImagesFollowTheConversation(js78, js80 = JS80) {
  {
    const r = createRuntime(js78, js80, JS70, { cosmosLayout: true });
    await stageOneUploadedImage(r, "att_stay");
    const same = morphSwapViaCosmos(r);
    await waitTicks();
    assert(r.thumbCount(same.strip) === 1, "same conversation re-renders its staged image");
    assert(
      r.api.composerAttachmentIds(same.form).join(",") === "att_stay",
      "same conversation keeps the staged id",
    );
    const other = r.makeComposerForm();
    other.form.setAttribute("data-composer-thread-id", OTHER_THREAD);
    r.api.morphCosmos(r.cosmosRootEl, r.newCosmosWithComposer(other.form));
    await waitTicks();
    assert(r.thumbCount(other.strip) === 0, "another conversation starts empty");
    const back = morphSwapViaCosmos(r);
    await waitTicks();
    assert(r.thumbCount(back.strip) === 1, "coming back finds the staged image");
  }
  {
    // An upload that finishes after a view swap lands in the composer on the page.
    const r = createRuntime(js78, js80, JS70, { cosmosLayout: true });
    let finish;
    r.setAttachmentQueue([
      () =>
        new Promise((resolve) => {
          finish = () => resolve({ ok: true, status: 201, json: { id: "att_late", mime: "image/png" } });
        }),
    ]);
    r.api.composerTryAddFiles(r.form, [r.makePngFile()]);
    await waitTicks();
    const swapped = morphSwapViaCosmos(r);
    await waitTicks();
    assert(r.thumbCount(swapped.strip) === 1, "pending upload shows in the new composer");
    finish();
    await waitTicks();
    assert(
      r.api.composerAttachmentIds(swapped.form).join(",") === "att_late",
      "finished upload lands in the live composer",
    );
  }
  {
    // A send in flight still locks the conversation's composer after a view swap.
    const r = createRuntime(js78, js80, JS70, { cosmosLayout: true });
    r.textarea.value = "slow reply";
    let releasePost;
    r.setPostJsonQueue([
      () =>
        new Promise((resolve) => {
          releasePost = () => resolve({ ok: true, status: 200, json: { user_message_id: "msg-lock" } });
        }),
    ]);
    const turn = r.api.breathe(r.form);
    await waitForComposerSending(r);
    const swapped = morphSwapViaCosmos(r);
    await waitTicks();
    assert(swapped.attach.getAttribute("disabled") !== null, "swapped composer keeps attach locked");
    swapped.textarea.value = "again";
    await r.api.breathe(swapped.form);
    assert(r.calls.postJson.length === 1, "swapped composer cannot send during flight");
    releasePost();
    await turn;
    assert(swapped.attach.getAttribute("disabled") === null, "lock lifts on the live composer");
    assert(
      swapped.form.getAttribute("data-composer-sending") === null,
      "sending state clears on the live composer",
    );
  }
}

async function assertComposerFeedback(js78, js80 = JS80) {
  {
    // One bad file in a batch keeps its notice even when the next file is fine.
    const r = createRuntime(js78, js80);
    r.setAttachmentQueue([{ ok: true, status: 201, json: { id: "att_ok", mime: "image/png" } }]);
    r.api.composerTryAddFiles(r.form, [
      { type: "image/bmp", size: 10, name: "bad.bmp" },
      r.makePngFile("ok.png"),
    ]);
    await waitTicks();
    assert(r.attachmentNoticeText() === "bad type", `batch notice kept: "${r.attachmentNoticeText()}"`);
    assert(r.thumbCount() === 1, "the good file still uploads");
  }
  {
    // Images pasted during flight are refused out loud.
    const r = createRuntime(js78, js80);
    r.textarea.value = "busy";
    let releasePost;
    r.setPostJsonQueue([
      () =>
        new Promise((resolve) => {
          releasePost = () => resolve({ ok: true, status: 200, json: { user_message_id: "msg-busy" } });
        }),
    ]);
    const turn = r.api.breathe(r.form);
    await waitForComposerSending(r);
    r.textarea.dispatchEvent({
      type: "paste",
      clipboardData: makeClipboardData(r.makePngFile()),
      preventDefault() {},
    });
    assert(r.attachmentNoticeText() === BUSY_MSG, `busy notice: "${r.attachmentNoticeText()}"`);
    releasePost();
    await turn;
  }
  {
    // A /<skill> command sends over postJson with skill_id and any staged attachment_ids.
    const r = createRuntime(js78, js80);
    await stageOneUploadedImage(r, "att_cmd");
    let submitted = false;
    r.form.submit = () => {
      submitted = true;
    };
    r.textarea.value = "/review this";
    r.setPostJsonQueue([{ ok: true, status: 200, json: { user_message_id: "msg-skill" } }]);
    await r.api.breathe(r.form);
    assert(!submitted, "skill command posts via postJson, not native submit");
    assert(r.calls.postJson.length === 1, "postJson called once");
    assert(r.calls.postJson[0].body.skill_id === "review", "skill_id extracted");
    assert(r.calls.postJson[0].body.message === "/review this", "message keeps /review prefix");
    assert(
      JSON.stringify(r.calls.postJson[0].body.attachment_ids) === '["att_cmd"]',
      "attachments sent alongside skill turn",
    );
    assert(r.thumbCount() === 0, "images cleared on persisted skill turn");
  }
  {
    // Standalone /<skill> sends; bare "/" blocks; "/" opens and filters the skills menu with Tab completion.
    const r = createRuntime(js78, js80);
    r.api.wireSouffle();
    r.setGetJsonQueue([
      {
        ok: true,
        status: 200,
        json: {
          skills: [
            { id: "deploy", description: "Deploy service", member_names: [] },
            { id: "env-setup", description: "Configure pod", member_names: ["Nova"] },
          ],
        },
      },
    ]);
    r.textarea.value = "/";
    r.dispatchDocument({ type: "input", target: r.textarea });
    await waitTicks();
    assert(r.calls.getJson[0]?.url === "/api/skills?agent=nova", "live refresh on /");
    assert(!r.skills.hasAttribute("hidden"), "skills menu visible on /");
    assert(r.skills.children.length === 2, "two skills rendered");
    await r.api.breathe(r.form);
    assert(r.calls.postJson.length === 0, "bare / does not send");

    r.textarea.value = "/env";
    r.dispatchDocument({ type: "input", target: r.textarea });
    const visible = r.skills.children.filter((el) => !el.hasAttribute("hidden"));
    assert(visible.length === 1, "filtered to 1 matching skill");
    assert(visible[0].getAttribute("data-composer-skill") === "env-setup", "env-setup matched");

    let tabPrevented = false;
    r.dispatchDocument({
      type: "keydown",
      key: "Tab",
      target: r.textarea,
      preventDefault() {
        tabPrevented = true;
      },
    });
    assert(tabPrevented, "Tab prevented default to complete skill");
    assert(r.textarea.value === "/env-setup ", `completed value: "${r.textarea.value}"`);
    assert(r.skills.hasAttribute("hidden"), "skills menu closes after Tab completion");

    r.textarea.value = "/deploy";
    r.setPostJsonQueue([{ ok: true, status: 200, json: { user_message_id: "msg-standalone" } }]);
    await r.api.breathe(r.form);
    assert(r.calls.postJson.length === 1, "standalone /deploy sends");
    assert(r.calls.postJson[0].body.skill_id === "deploy", "standalone skill_id");
    assert(r.calls.postJson[0].body.message === "/deploy", "standalone message keeps /deploy");
  }
  {
    // Words come from the server; the uploading thumb is busy; focus survives a removal.
    const r = createRuntime(js78, js80);
    let finish;
    r.setAttachmentQueue([
      { ok: true, status: 201, json: { id: "att_one", mime: "image/png" } },
      () =>
        new Promise((resolve) => {
          finish = () => resolve({ ok: true, status: 201, json: { id: "att_two", mime: "image/png" } });
        }),
    ]);
    r.api.composerTryAddFiles(r.form, [r.makePngFile("1"), r.makePngFile("2")]);
    await waitTicks();
    const [first, second] = r.strip.children;
    assert(first.children[0].getAttribute("alt") === `${IMAGE_LABEL} 1`, "alt from server words");
    assert(
      first.querySelector(".composer-attachment-remove").getAttribute("aria-label") === `${REMOVE_LABEL} 1`,
      "remove label from server words",
    );
    assert(second.getAttribute("aria-busy") === "true", "uploading thumb is busy");
    assert(statusText(r.form) === UPLOADING_STATUS, `upload announced: "${statusText(r.form)}"`);
    finish();
    await waitTicks();
    assert(statusText(r.form) === "", "status clears once uploads finish");
    r.strip.children[0].querySelector(".composer-attachment-remove").click();
    const focused = r.activeElement();
    assert(
      focused && focused.getAttribute("aria-label") === `${REMOVE_LABEL} 1`,
      "focus moves to the next remove button",
    );
    r.strip.children[0].querySelector(".composer-attachment-remove").click();
    assert(r.activeElement() === r.attach, "last removal hands focus to the attach control");
  }
  {
    // Sending is announced, then the announcement clears.
    const r = createRuntime(js78, js80);
    r.textarea.value = "announce";
    let releasePost;
    r.setPostJsonQueue([
      () =>
        new Promise((resolve) => {
          releasePost = () => resolve({ ok: true, status: 200, json: { user_message_id: "msg-ann" } });
        }),
    ]);
    const turn = r.api.breathe(r.form);
    await waitForComposerSending(r);
    assert(statusText(r.form) === SENDING_STATUS, `sending announced: "${statusText(r.form)}"`);
    releasePost();
    await turn;
    assert(statusText(r.form) === "", "status clears after the reply");
  }
  {
    // Files dropped on the composer upload like picked ones.
    const r = createRuntime(js78, js80);
    r.setAttachmentQueue([{ ok: true, status: 201, json: { id: "att_drop", mime: "image/png" } }]);
    const files = [r.makePngFile("dropped.png")];
    const dataTransfer = { types: ["Files"], files };
    r.form.dispatchEvent({ type: "dragover", dataTransfer, preventDefault() {} });
    assert(r.form.getAttribute("data-dropping") !== null, "drop target lights up");
    r.form.dispatchEvent({ type: "drop", dataTransfer, preventDefault() {} });
    await waitTicks();
    assert(r.form.getAttribute("data-dropping") === null, "drop target settles");
    assert(r.api.composerAttachmentIds(r.form).join(",") === "att_drop", "dropped file uploads");
    r.form.dispatchEvent({ type: "dragover", dataTransfer: { types: ["text/plain"] }, preventDefault() {} });
    assert(r.form.getAttribute("data-dropping") === null, "dragged text is not a drop target");
  }
}

/** The script's preview of a user line is shaped like the server's. */
async function assertPreviewMatchesServerLine(js78, js80 = JS80) {
  const r = createRuntime(js78, js80);
  r.textarea.value = "lost upstream";
  await stageOneUploadedImage(r, "att_lost");
  r.setPostJsonQueue([{ ok: false, status: 502, json: { error: "upstream_failed" } }]);
  await r.api.breathe(r.form);
  const line = r.failedUserLine();
  assert(line, "failed preview stays");
  const kinds = line.children.map((child) => child.className);
  assert(
    JSON.stringify(kinds) ===
      JSON.stringify([
        "utterance__speaker sr-only",
        "utterance__failed",
        "utterance__attachments",
        "utterance__text",
      ]),
    `preview order matches the server's: ${JSON.stringify(kinds)}`,
  );
  assert(line.children[1].textContent === FAILED_LABEL, "failed label from the stream");
  assert(
    line.children[2].getAttribute("data-attachment-count") === "1",
    "preview mosaic carries its count",
  );
}

async function assertLightbox(js78, js80 = JS80) {
  const r = createRuntime(js78, js80);
  r.api.wireLightbox();
  r.dispatchBusEvent({
    type: "message.user",
    thread_id: OPEN_THREAD,
    message_id: "msg-gallery",
    body: "two shots",
    created_at: "1",
    attachments: [
      { id: "att_g1", mime: "image/png" },
      { id: "att_g2", mime: "image/png" },
    ],
  });
  const links = r.document.querySelectorAll(".utterance__attachment-link");
  assert(links.length === 2, "two image links");
  let prevented = false;
  r.dispatchDocument({
    type: "click",
    target: links[1].children[0],
    button: 0,
    preventDefault() {
      prevented = true;
    },
  });
  assert(prevented, "the link does not open a tab when the lightbox can show it");
  assert(r.lightbox.open, "lightbox opens");
  assert(r.lightboxImage.getAttribute("src") === "/api/attachments/att_g2", "clicked image shown");
  assert(r.lightboxImage.getAttribute("alt") === `${IMAGE_LABEL} 2`, "alt carried over");
  r.dispatchDocument({ type: "click", target: r.lightboxNext, button: 0 });
  assert(r.lightboxImage.getAttribute("src") === "/api/attachments/att_g1", "next wraps around");
  r.dispatchDocument({ type: "keydown", key: "ArrowLeft", preventDefault() {} });
  assert(r.lightboxImage.getAttribute("src") === "/api/attachments/att_g2", "arrow keys step");
  r.dispatchDocument({ type: "click", target: r.lightboxClose, button: 0 });
  assert(!r.lightbox.open, "close button closes");
  assert(r.activeElement() === links[1], "focus returns to the image it opened from");

  r.dispatchBusEvent({
    type: "message.user",
    thread_id: OPEN_THREAD,
    message_id: "msg-single",
    body: "one shot",
    created_at: "2",
    attachments: [{ id: "att_solo", mime: "image/png" }],
  });
  const solo = r.document
    .querySelectorAll(".utterance__attachment-link")
    .find((link) => link.getAttribute("href") === "/api/attachments/att_solo");
  r.dispatchDocument({ type: "click", target: solo, button: 0, preventDefault() {} });
  assert(r.lightboxPrev.getAttribute("hidden") !== null, "no stepping through a single image");
  assert(r.lightboxNext.getAttribute("hidden") !== null, "no stepping through a single image");
  r.dispatchDocument({ type: "click", target: r.lightbox, button: 0 });
  assert(!r.lightbox.open, "a click on the backdrop closes");

  let modifiedPrevented = false;
  r.dispatchDocument({
    type: "click",
    target: solo,
    button: 0,
    metaKey: true,
    preventDefault() {
      modifiedPrevented = true;
    },
  });
  assert(!modifiedPrevented && !r.lightbox.open, "modified clicks keep the native new tab");
}

/** Taking an image back deletes the upload on the server; heavy batches are refused up front. */
async function assertUploadsAreTakenBackAndWeighed(js78, js80 = JS80) {
  {
    const r = createRuntime(js78, js80);
    await stageOneUploadedImage(r, "att_taken_back");
    r.strip.children[0].querySelector(".composer-attachment-remove").click();
    assert(
      JSON.stringify(r.calls.sendJson) ===
        JSON.stringify([{ method: "DELETE", url: "/api/attachments/att_taken_back" }]),
      `removal deletes the upload: ${JSON.stringify(r.calls.sendJson)}`,
    );
  }
  {
    // Removed while still uploading: the upload is deleted once its id is known.
    const r = createRuntime(js78, js80);
    let finish;
    r.setAttachmentQueue([
      () =>
        new Promise((resolve) => {
          finish = () => resolve({ ok: true, status: 201, json: { id: "att_too_late", mime: "image/png" } });
        }),
    ]);
    r.api.composerTryAddFiles(r.form, [r.makePngFile()]);
    await waitTicks();
    r.strip.children[0].querySelector(".composer-attachment-remove").click();
    assert(r.calls.sendJson.length === 0, "nothing to delete before the id exists");
    finish();
    await waitTicks();
    assert(
      r.calls.sendJson.some((c) => c.method === "DELETE" && c.url === "/api/attachments/att_too_late"),
      `late upload deleted: ${JSON.stringify(r.calls.sendJson)}`,
    );
    assert(r.thumbCount() === 0, "and it never comes back");
  }
  {
    // A sent image is never deleted: the draft leaves the composer without a DELETE.
    const r = createRuntime(js78, js80);
    r.textarea.value = "kept";
    await stageOneUploadedImage(r, "att_sent");
    r.setPostJsonQueue([{ ok: true, status: 200, json: { user_message_id: "msg-kept" } }]);
    await r.api.breathe(r.form);
    assert(r.calls.sendJson.length === 0, "a sent image is not deleted");
  }
  {
    const r = createRuntime(js78, js80);
    const heavy = (name) => ({ type: "image/png", size: 5 * 1024 * 1024, name });
    r.setAttachmentQueue(
      Array.from({ length: 6 }, (_, i) => ({ ok: true, status: 201, json: { id: `att_h${i}`, mime: "image/png" } })),
    );
    r.api.composerTryAddFiles(r.form, ["a", "b", "c", "d", "e"].map(heavy));
    await waitTicks();
    assert(r.calls.postAttachment.length === 4, `20 MiB fit, the fifth does not (${r.calls.postAttachment.length})`);
    assert(r.attachmentNoticeText() === TOO_HEAVY_MSG, `too heavy notice: "${r.attachmentNoticeText()}"`);
  }
  {
    // The server stores resized copies: the total follows the bytes it reports, not the files.
    const r = createRuntime(js78, js80);
    const heavy = (name) => ({ type: "image/jpeg", size: 5 * 1024 * 1024, name });
    r.setAttachmentQueue(
      Array.from({ length: 5 }, (_, i) => ({
        ok: true,
        status: 201,
        json: { id: `att_r${i}`, mime: "image/jpeg", bytes: 300 * 1024 },
      })),
    );
    r.api.composerTryAddFiles(r.form, ["a", "b", "c", "d"].map(heavy));
    await waitTicks();
    r.api.composerTryAddFiles(r.form, [heavy("e")]);
    await waitTicks();
    assert(r.calls.postAttachment.length === 5, `resized uploads leave room (${r.calls.postAttachment.length})`);
    assert(r.attachmentNoticeText() === "", `no too heavy notice: "${r.attachmentNoticeText()}"`);
  }
  {
    const r = createRuntime(js78, js80);
    r.textarea.value = "server weighs";
    await stageOneUploadedImage(r, "att_weighed");
    r.setPostJsonQueue([{ ok: false, status: 400, json: { error: "attachments_too_large", detail: "x" } }]);
    await r.api.breathe(r.form);
    assert(r.attachmentNoticeText() === TOO_HEAVY_MSG, `server refusal noticed: "${r.attachmentNoticeText()}"`);
    assert(r.thumbCount() === 1, "the draft comes back to be trimmed");
  }
}

async function runSuite(js78, js80 = JS80) {
  let uploadSerial = 0;
  const okUpload = () => ({
    ok: true,
    status: 201,
    json: { id: `att_${++uploadSerial}`, mime: "image/png" },
  });

  await assertLateInsertedComposerIsWired(js78, js80);
  await assertImageOnlySendAndBlockedEmptyDrafts(js78, js80);
  await assertSendsAcrossMorphedComposers(js78, js80);
  await assertComposerPersistClearContracts(js78, js80);
  await assertComposerInFlightSendingContracts(js78, js80);
  await assertRefusalRestoresIntoMorphedComposer(js78, js80);
  await assertOwnImageEchoDedupDuringFlight(js78, js80);
  await assertDraftImagesFollowTheConversation(js78, js80);
  await assertComposerFeedback(js78, js80);
  await assertPreviewMatchesServerLine(js78, js80);
  await assertLightbox(js78, js80);
  await assertUploadsAreTakenBackAndWeighed(js78, js80);
  await assertMorphedComposerNeedsTheObserver(js78);
  await assertComposerStopAndLivePreemptContracts(js78, js80);
  await assertCometLaunchAnimationLifecycleContracts(js78, js80);
  await assertStaircaseArmedAndLaunchGlideContracts(js78, js80);
  await assertDraftTextFollowsConversationAndPersists(js78, js80);

  // 6 allowed, 7th refused (pending uploads count toward cap)
  {
    const r = createRuntime(js78);
    r.setAttachmentQueue(Array.from({ length: 10 }, () => okUpload()));
    const files = Array.from({ length: 7 }, () => r.makePngFile());
    r.api.composerTryAddFiles(r.form, files);
    assert(
      r.attachmentNoticeText() === TOO_MANY_MSG,
      `7th refused notice: "${r.attachmentNoticeText()}"`,
    );
    await new Promise((res) => setTimeout(res, 50));
    assert(
      r.calls.postAttachment.length === 6,
      `expected 6 uploads, got ${r.calls.postAttachment.length}`,
    );
  }

  // remove × drops id from attachment_ids
  {
    const r = createRuntime(js78);
    r.setAttachmentQueue([okUpload(), okUpload()]);
    r.api.composerTryAddFiles(r.form, [r.makePngFile("a"), r.makePngFile("b")]);
    await new Promise((res) => setTimeout(res, 30));
    assert(r.api.composerAttachmentIds(r.form).length === 2);
    const removeBtn = r.strip.children[0].querySelector(".composer-attachment-remove");
    removeBtn.click();
    assert(r.api.composerAttachmentIds(r.form).length === 1);
  }

  // paste one image = one upload (realistic clipboard with files + items)
  {
    const r = createRuntime(js78);
    r.setAttachmentQueue([okUpload()]);
    const file = r.makePngFile();
    const event = {
      type: "paste",
      clipboardData: makeClipboardData(file),
      preventDefault() {
        this.defaultPrevented = true;
      },
    };
    r.textarea.dispatchEvent(event);
    assert(event.defaultPrevented, "paste with image must preventDefault");
    await new Promise((res) => setTimeout(res, 30));
    assert(r.calls.postAttachment.length === 1, "single paste upload");
  }

  // failure restores draft only on the submitting form's textarea
  await assertScopedDraftRestore(js78, js80);

  await assertMessageUserContracts(js78, js80);

  await assertMessageUserRemovedContracts(js78, js80);

  await assertStreamRefreshAuthoritative(js78, js80);

  // upstream_rejected_images uses turn refusal banner, not attachment notice
  {
    const r = createRuntime(js78);
    const draft = "picture of a cat";
    r.textarea.value = draft;
    r.setPostJsonQueue([
      {
        ok: false,
        status: 502,
        json: { error: "upstream_rejected_images" },
      },
    ]);
    await r.api.breathe(r.form);
    const failed = r.failedUserLine();
    assert(failed, "failed user line must remain");
    assert(
      failed.getAttribute("data-turn-status") === "upstream_rejected_images",
      "turn status",
    );
    assert(
      r.turnNoticeText() === REJECTED_IMAGES_MSG,
      `banner: "${r.turnNoticeText()}"`,
    );
    assert(r.attachmentNoticeText() === "", "attachment notice must stay empty");
    assert(
      r.calls.showRejection[0]?.includes("upstream-rejected-images"),
      "showRejection href",
    );
  }

  // in-flight blocks second send
  {
    const r = createRuntime(js78);
    r.setAttachmentQueue([okUpload()]);
    r.api.composerTryAddFiles(r.form, [r.makePngFile()]);
    await new Promise((res) => setTimeout(res, 30));
    r.textarea.value = "only images";
    let releasePost;
    r.setPostJsonQueue([
      () =>
        new Promise((resolve) => {
          releasePost = () => resolve({ ok: true, status: 200, json: {} });
        }),
    ]);
    const first = r.api.breathe(r.form);
    await new Promise((res) => setTimeout(res, 0));
    assert(r.api.composerIsSendInFlight(r.form), "in flight during POST");
    assert(r.submitDisabled(), "submit disabled in flight");
    await r.api.breathe(r.form);
    assert(r.calls.postJson.length === 1, "second send during in-flight ignored");
    releasePost();
    await first;
  }

  // attachment_ids order on wire
  {
    const r = createRuntime(js78);
    let n = 0;
    r.setAttachmentQueue([
      () => ({ ok: true, status: 201, json: { id: `att_ord_${++n}`, mime: "image/png" } }),
      () => ({ ok: true, status: 201, json: { id: `att_ord_${++n}`, mime: "image/png" } }),
    ]);
    r.api.composerTryAddFiles(r.form, [r.makePngFile("1"), r.makePngFile("2")]);
    await new Promise((res) => setTimeout(res, 40));
    r.textarea.value = "hi";
    r.setPostJsonQueue([{ ok: true, status: 200, json: { completed: true } }]);
    await r.api.breathe(r.form);
    const body = r.calls.postJson[0].body;
    assert(
      JSON.stringify(body.attachment_ids) === '["att_ord_1","att_ord_2"]',
      `order: ${JSON.stringify(body.attachment_ids)}`,
    );
  }

  // success clears strip; failure keeps strip
  {
    const r = createRuntime(js78);
    r.setAttachmentQueue([okUpload()]);
    r.api.composerTryAddFiles(r.form, [r.makePngFile()]);
    await new Promise((res) => setTimeout(res, 20));
    r.textarea.value = "x";
    r.setPostJsonQueue([
      { ok: true, status: 200, json: { user_message_id: "msg-success-clear" } },
    ]);
    await r.api.breathe(r.form);
    assert(r.thumbCount() === 0, "strip cleared on persisted success");

    const r2 = createRuntime(js78);
    r2.setAttachmentQueue([okUpload()]);
    r2.api.composerTryAddFiles(r2.form, [r2.makePngFile()]);
    await new Promise((res) => setTimeout(res, 20));
    r2.textarea.value = "x";
    r2.setPostJsonQueue([{ ok: false, status: 409, json: { error: "turn_in_progress" } }]);
    await r2.api.breathe(r2.form);
    assert(r2.thumbCount() > 0, "strip kept on failure");
  }

  // 422: the bytes looked like an image but could not be decoded
  {
    const r = createRuntime(js78);
    r.setAttachmentQueue([{ ok: false, status: 422, json: { error: "unreadable_image" } }]);
    r.api.composerTryAddFiles(r.form, [r.makePngFile()]);
    await new Promise((res) => setTimeout(res, 20));
    assert(r.attachmentNoticeText() === UNREADABLE_MSG, r.attachmentNoticeText());
    assert(r.thumbCount() === 0, "unreadable upload removes thumb");
  }

  // non-413/415 upload failure shows notice
  {
    const r = createRuntime(js78);
    r.setAttachmentQueue([{ ok: false, status: 500, json: { error: "x" } }]);
    r.api.composerTryAddFiles(r.form, [r.makePngFile()]);
    await new Promise((res) => setTimeout(res, 20));
    assert(r.attachmentNoticeText() === UPLOAD_FAILED_MSG, r.attachmentNoticeText());
    assert(r.thumbCount() === 0, "failed upload removes thumb");
  }
}

async function assertComposerStopAndLivePreemptContracts(js78, js80 = JS80) {
  // 1. Idle vs active turn without draft vs active turn with draft
  {
    const r = createRuntime(js78, js80);
    r.api.wireSouffle();
    assert(r.stopHidden() && r.stopDisabled(), "idle: stop button hidden and disabled");
    assert(!r.submitHidden() && r.submitDisabled(), "idle empty: send visible and disabled");

    // Turn becomes active with empty draft -> Stop replaces Send
    r.form.setAttribute("data-composer-turn-active", "");
    r.api.syncComposerSendingLock(r.form);
    assert(!r.stopHidden() && !r.stopDisabled(), "active empty: stop visible and enabled");
    assert(r.submitHidden() && r.submitDisabled(), "active empty: send hidden and disabled");

    // User types text while turn is active -> Stop and Send appear side-by-side
    r.textarea.value = "new thought while active";
    r.textarea.dispatchEvent({ type: "input" });
    assert(!r.stopHidden() && !r.stopDisabled(), "active with draft: stop stays visible and enabled");
    assert(!r.submitHidden() && !r.submitDisabled(), "active with draft: send becomes visible and enabled");

    // Escape key does NOT trigger stopTurn
    r.textarea.dispatchEvent({
      type: "keydown",
      key: "Escape",
      target: r.textarea,
      preventDefault() {},
    });
    assert(r.calls.postJson.length === 0, "Escape must not stop the conversation");

    // Clicking Stop stops the turn WITHOUT clearing the user's draft text
    r.setPostJsonQueue([{ ok: true, status: 200, json: { stopped: true } }]);
    await r.api.stopTurn(r.form);
    assert(r.calls.postJson.length === 1, "stopTurn posts once");
    assert(r.calls.postJson[0].url === "/api/turns/stop", "stopTurn posts to /api/turns/stop");
    assert(r.textarea.value === "new thought while active", "stopTurn preserves composer draft text");
    assert(r.stopHidden(), "stop button hides once turn is stopped");
    assert(!r.submitHidden() && !r.submitDisabled(), "send button stays visible and enabled for the kept draft");
  }

  // 2. 1:1 preemption: sending a new message while a 1:1 turn is active stops first then sends
  {
    const r = createRuntime(js78, js80, JS70, { fakeTimers: true });
    r.form.setAttribute("data-composer-thread-kind", "agent");
    r.form.removeAttribute("data-composer-thread-id");
    r.form.setAttribute("data-composer-agent-id", "nova");

    let resolveFirstTurn;
    r.textarea.value = "first 1:1 question";
    r.setPostJsonQueue([
      () =>
        new Promise((resolve) => {
          resolveFirstTurn = () =>
            resolve({ ok: true, status: 200, json: { user_message_id: "msg-1" } });
        }),
    ]);
    const firstTurn = r.api.breathe(r.form);
    await waitForComposerSending(r);

    // Server stream reports agent is now live in 1:1; after the 380ms axial glide finishes, Stop replaces Send.
    r.form.setAttribute("data-composer-turn-active", "");
    r.api.syncComposerSendingLock(r.form);
    assert(
      r.stopHidden() && !r.submitHidden() && r.submit.classList.contains("is-launching"),
      "1:1 live during 380ms axial glide: Send finishes gliding before Stop swaps in",
    );
    r.advanceTimers(380);
    assert(!r.stopHidden() && r.submitHidden(), "1:1 live empty after glide: stop shown, send hidden");

    // User types a follow-up to preempt the 1:1 turn
    r.textarea.value = "actually do this instead";
    r.textarea.dispatchEvent({ type: "input" });
    assert(!r.stopHidden() && !r.submitHidden() && !r.submitDisabled(), "1:1 live with draft: both stop and send active");

    r.setPostJsonQueue([
      () => {
        resolveFirstTurn();
        return { ok: true, status: 200, json: { stopped: true } };
      },
      { ok: true, status: 200, json: { user_message_id: "msg-2" } },
    ]);
    await r.api.breathe(r.form);
    await firstTurn;

    assert(r.calls.postJson.length === 3, `expected 3 postJson calls, got ${r.calls.postJson.length}`);
    assert(r.calls.postJson[0].url === "/api/turns", "call 0: first turn");
    assert(r.calls.postJson[1].url === "/api/turns/stop", "call 1: stop preempts running 1:1 turn");
    assert(
      JSON.stringify(r.calls.postJson[1].body) === JSON.stringify({ agent_id: "nova" }),
      `call 1 body: ${JSON.stringify(r.calls.postJson[1].body)}`,
    );
    assert(r.calls.postJson[2].url === "/api/turns", "call 2: new 1:1 turn chained immediately");
    assert(
      JSON.stringify(r.calls.postJson[2].body) ===
        JSON.stringify({ agent_id: "nova", message: "actually do this instead" }),
      `call 2 body: ${JSON.stringify(r.calls.postJson[2].body)}`,
    );
  }
}

async function assertCometLaunchAnimationLifecycleContracts(js78, js80 = JS80) {
  // 1. Normal 1:1 DM: launch sets aria-busy only until agent takes over, stays still while
  // user drafts a follow-up, and never re-animates after agent finishes.
  {
    const r = createRuntime(js78, js80, JS70, { fakeTimers: true });
    r.form.setAttribute("data-composer-thread-kind", "agent");
    r.form.removeAttribute("data-composer-thread-id");
    r.form.setAttribute("data-composer-agent-id", "nova");
    r.setViewSearch("?agent=nova");

    let resolveTurn;
    r.textarea.value = "create page-bidon.html";
    r.setPostJsonQueue([
      () =>
        new Promise((resolve) => {
          resolveTurn = () =>
            resolve({ ok: true, status: 200, json: { user_message_id: "u-1" } });
        }),
    ]);

    const sendPromise = r.api.breathe(r.form);
    await waitForComposerSending(r);
    assert(
      r.form.getAttribute("aria-busy") === "true",
      "during initial launch before agent takes over, form must have aria-busy=true",
    );

    // Agent starts working: /ui/stream reports [data-live-agent="nova"].
    // aria-busy clears immediately; Send stays visible until the 380ms axial glide finishes,
    // then hands off cleanly to Stop.
    r.setLiveAgentIds(["nova"]);
    await r.api.refreshStream();
    assert(
      r.form.getAttribute("aria-busy") === null,
      "once agent takes over, aria-busy launch state must clear immediately",
    );
    r.advanceTimers(380);
    assert(!r.stopHidden() && r.submitHidden(), "after axial glide finishes, live agent shows Stop and hides Send");

    // User drafts a follow-up while agent is still working -> Comet appears next to Stop, NOT animating.
    r.textarea.value = "also add CSS";
    r.textarea.dispatchEvent({ type: "input" });
    assert(!r.stopHidden() && !r.submitHidden(), "draft while live shows Stop and Comet");
    assert(
      r.form.getAttribute("aria-busy") === null,
      "Comet must not animate while user types a follow-up during an active 1:1 turn",
    );

    // Clear draft, then agent finishes replying BEFORE POST /api/turns returns HTTP 200.
    r.textarea.value = "";
    r.textarea.dispatchEvent({ type: "input" });
    r.setLiveAgentIds([]);
    r.api.dispatchBusEvent({
      type: "presence.changed",
      agent_id: "nova",
      thread_id: "dm-nova",
      presence: "idle",
    });
    await r.api.refreshStream();
    assert(r.stopHidden() && !r.submitHidden(), "after agent finishes, Stop hides and Comet returns");
    assert(
      r.form.getAttribute("aria-busy") === null,
      "Comet must NOT re-animate after agent finishes even while POST /api/turns is still pending",
    );

    resolveTurn();
    await sendPromise;
    assert(r.form.getAttribute("aria-busy") === null, "aria-busy remains cleared after HTTP 200");
  }

  // 2. Ultra-fast 1:1 completion: presence.changed arrives and stream has no [data-live-agent]
  // (reply already persisted) while POST /api/turns is still pending -> comet stops immediately.
  {
    const r = createRuntime(js78, js80);
    r.form.setAttribute("data-composer-thread-kind", "agent");
    r.form.removeAttribute("data-composer-thread-id");
    r.form.setAttribute("data-composer-agent-id", "nova");
    r.setViewSearch("?agent=nova");

    let resolveTurn;
    r.textarea.value = "quick question";
    r.setPostJsonQueue([
      () =>
        new Promise((resolve) => {
          resolveTurn = () =>
            resolve({ ok: true, status: 200, json: { user_message_id: "u-fast" } });
        }),
    ]);

    const sendPromise = r.api.breathe(r.form);
    await waitForComposerSending(r);
    assert(r.form.getAttribute("aria-busy") === "true", "launch starts with aria-busy=true");

    // Server already finished and emitted presence.changed with empty live list.
    r.setLiveAgentIds([]);
    r.api.dispatchBusEvent({
      type: "presence.changed",
      agent_id: "nova",
      thread_id: "dm-nova",
      presence: "idle",
    });
    for (let i = 0; i < 8; i += 1) await Promise.resolve();
    assert(
      r.form.getAttribute("aria-busy") === null,
      "presence.changed settling stream with no live agent must clear aria-busy even before POST /api/turns resolves",
    );

    resolveTurn();
    await sendPromise;
  }

  // 3. 1:1 preemption: Turn #1 stop emits presence.changed before Turn #2 launches; Turn #2 still
  // animates cleanly during its own launch and stops when Turn #2 takes over.
  {
    const r = createRuntime(js78, js80);
    r.form.setAttribute("data-composer-thread-kind", "agent");
    r.form.removeAttribute("data-composer-thread-id");
    r.form.setAttribute("data-composer-agent-id", "nova");
    r.setViewSearch("?agent=nova");

    let resolveFirstTurn;
    r.textarea.value = "first";
    r.setPostJsonQueue([
      () =>
        new Promise((resolve) => {
          resolveFirstTurn = () =>
            resolve({ ok: true, status: 200, json: { user_message_id: "u-p1" } });
        }),
    ]);
    const firstTurn = r.api.breathe(r.form);
    await waitForComposerSending(r);
    r.setLiveAgentIds(["nova"]);
    await r.api.refreshStream();
    assert(r.form.getAttribute("aria-busy") === null, "Turn #1 active clears launch aria-busy");

    let resolveSecondTurn;
    r.textarea.value = "second preempting";
    r.textarea.dispatchEvent({ type: "input" });
    r.setPostJsonQueue([
      () => {
        r.setLiveAgentIds([]);
        r.api.dispatchBusEvent({
          type: "presence.changed",
          agent_id: "nova",
          thread_id: "dm-nova",
          presence: "idle",
        });
        resolveFirstTurn();
        return { ok: true, status: 200, json: { stopped: true } };
      },
      () =>
        new Promise((resolve) => {
          resolveSecondTurn = () =>
            resolve({ ok: true, status: 200, json: { user_message_id: "u-p2" } });
        }),
    ]);
    const secondTurn = r.api.breathe(r.form);
    for (let i = 0; i < 8; i += 1) await Promise.resolve();
    assert(
      r.form.getAttribute("aria-busy") === "true",
      "Turn #2 must animate comet during its own launch after /api/turns/stop finishes",
    );

    r.setLiveAgentIds(["nova"]);
    await r.api.refreshStream();
    assert(
      r.form.getAttribute("aria-busy") === null,
      "Turn #2 taking over clears launch aria-busy",
    );

    resolveSecondTurn();
    await Promise.all([firstTurn, secondTurn]);
  }
}

async function assertStaircaseArmedAndLaunchGlideContracts(js78, js80 = JS80) {
  // 1. Dormant vs Armed (.has-text on form, .is-armed on submit) across text, bare '/',
  //    image uploads, and live-turn follow-up drafts.
  {
    const r = createRuntime(js78, js80, JS70, { fakeTimers: true });
    assert(!r.form.classList.contains("has-text"), "idle empty form must not carry .has-text");
    assert(!r.submit.classList.contains("is-armed"), "idle empty submit must not carry .is-armed");

    // Whitespace and bare '/' remain dormant
    r.textarea.value = "   ";
    r.textarea.dispatchEvent({ type: "input" });
    assert(!r.form.classList.contains("has-text"), "whitespace-only must stay dormant");
    assert(!r.submit.classList.contains("is-armed"), "whitespace-only submit must stay dormant");

    r.textarea.value = "/";
    r.textarea.dispatchEvent({ type: "input" });
    assert(!r.form.classList.contains("has-text"), "bare '/' must stay dormant");
    assert(!r.submit.classList.contains("is-armed"), "bare '/' submit must stay dormant");

    // Non-blank text arms both composer and Staircase send button
    r.textarea.value = "Audit cluster permissions";
    r.textarea.dispatchEvent({ type: "input" });
    assert(r.form.classList.contains("has-text"), "draft text must add .has-text on form");
    assert(r.submit.classList.contains("is-armed"), "draft text must add .is-armed on submit");
    assert(!r.submitDisabled(), "armed submit must be enabled");

    // Clearing text returns to dormant
    r.textarea.value = "";
    r.textarea.dispatchEvent({ type: "input" });
    assert(!r.form.classList.contains("has-text"), "clearing text removes .has-text");
    assert(!r.submit.classList.contains("is-armed"), "clearing text removes .is-armed");

    // Image-only upload: dormant while uploading, armed once uploaded
    let resolveUpload;
    r.setAttachmentQueue([
      () =>
        new Promise((resolve) => {
          resolveUpload = () =>
            resolve({ ok: true, status: 201, json: { id: "att-armed", bytes: 2048 } });
        }),
    ]);
    r.api.composerTryAddFiles(r.form, [r.makePngFile()]);
    assert(
      !r.form.classList.contains("has-text") && !r.submit.classList.contains("is-armed"),
      "uploading image must not arm until upload finishes",
    );
    resolveUpload();
    for (let i = 0; i < 6; i += 1) await Promise.resolve();
    assert(
      r.form.classList.contains("has-text") && r.submit.classList.contains("is-armed"),
      "uploaded image with empty text arms composer and send button",
    );

    // Live turn empty vs follow-up draft side-by-side with Stop
    const r2 = createRuntime(js78, js80, JS70, { fakeTimers: true });
    r2.form.setAttribute("data-composer-turn-active", "");
    r2.api.syncComposerSendingLock(r2.form);
    assert(
      !r2.form.classList.contains("has-text") && !r2.submit.classList.contains("is-armed"),
      "live turn with empty draft stays dormant",
    );
    r2.textarea.value = "Follow-up while streaming";
    r2.textarea.dispatchEvent({ type: "input" });
    assert(
      r2.form.classList.contains("has-text") && r2.submit.classList.contains("is-armed"),
      "live turn with typed follow-up arms composer and send button",
    );
  }

  // 2. Launch glide (.is-launching for 200ms) is non-blocking, clears .has-text/.is-armed,
  //    resets silently after 200ms, and clears immediately on refusal restoring the draft.
  {
    const r = createRuntime(js78, js80, JS70, { fakeTimers: true });
    r.api.wireSouffle();
    let resolvePost;
    r.textarea.value = "Audit cluster permissions";
    r.textarea.dispatchEvent({ type: "input" });
    r.setPostJsonQueue([
      () =>
        new Promise((resolve) => {
          resolvePost = () =>
            resolve({ ok: true, status: 200, json: { user_message_id: "u-glide" } });
        }),
    ]);

    const sendPromise = r.api.breathe(r.form);
    // Network POST starts immediately (not blocked by the 200ms glide)
    for (let i = 0; i < 4; i += 1) await Promise.resolve();
    assert(r.calls.postJson.length === 1, "launch glide must not block POST /api/turns");
    assert(r.form.classList.contains("is-launching"), "submit must add .is-launching on form");
    assert(
      r.submit.classList.contains("is-launching"),
      "submit must add .is-launching on send button",
    );
    assert(
      !r.form.classList.contains("has-text") && !r.submit.classList.contains("is-armed"),
      "emptied draft during launch clears .has-text and .is-armed",
    );

    // Still gliding at 300ms, cleared at 380ms
    r.advanceTimers(300);
    assert(
      r.form.classList.contains("is-launching") && r.submit.classList.contains("is-launching"),
      ".is-launching remains active throughout the 380ms axial glide",
    );
    r.advanceTimers(80);
    assert(
      !r.form.classList.contains("is-launching") && !r.submit.classList.contains("is-launching"),
      ".is-launching clears at 380ms",
    );
    // Silent reset class clears shortly after
    r.advanceTimers(200);
    assert(
      !r.submit.classList.contains("is-resetting"),
      ".is-resetting clears cleanly after dormant fade-in",
    );

    resolvePost();
    await sendPromise;

    // Continued typing keeps the composer calmly armed without any keystroke pulse class
    r.textarea.value = "Audit";
    r.textarea.dispatchEvent({ type: "input" });
    r.textarea.value = "Audit cluster";
    r.textarea.dispatchEvent({ type: "input" });
    assert(
      r.form.classList.contains("has-text") &&
        r.submit.classList.contains("is-armed") &&
        !r.form.classList.contains("is-typing-pulse") &&
        !r.submit.classList.contains("is-typing-pulse"),
      "typing stays calmly armed with zero keystroke pulse classes",
    );

    // Live turn arriving mid-glide (t=30ms) lets Send complete its 380ms glide before Stop swaps in
    let resolveLiveTurn;
    r.setPostJsonQueue([
      () =>
        new Promise((resolve) => {
          resolveLiveTurn = () =>
            resolve({ ok: true, status: 200, json: { user_message_id: "u-handoff" } });
        }),
    ]);
    const liveSend = r.api.breathe(r.form);
    for (let i = 0; i < 4; i += 1) await Promise.resolve();
    r.advanceTimers(30);
    r.form.setAttribute("data-composer-turn-active", "");
    r.api.syncComposerSendingLock(r.form);
    assert(
      !r.submitHidden() && r.submit.classList.contains("is-launching") && r.stopHidden(),
      "live turn arriving at 30ms must not hide Send before the 380ms axial glide completes",
    );
    r.advanceTimers(350);
    assert(
      r.submitHidden() && !r.submit.classList.contains("is-launching") && !r.stopHidden(),
      "once the 380ms axial glide finishes, Send hides and Stop takes over",
    );
    r.form.removeAttribute("data-composer-turn-active");
    r.api.syncComposerSendingLock(r.form);
    resolveLiveTurn();
    await liveSend;

    // Immediate refusal during launch clears .is-launching and re-arms restored draft
    r.textarea.value = "Will be refused";
    r.textarea.dispatchEvent({ type: "input" });
    r.setPostJsonQueue([{ ok: false, status: 409, json: { error: "turn_in_progress" } }]);
    await r.api.breathe(r.form);
    assert(
      !r.form.classList.contains("is-launching") && !r.submit.classList.contains("is-launching"),
      "refusal restoring draft must cancel .is-launching",
    );
    assert(
      r.form.classList.contains("has-text") && r.submit.classList.contains("is-armed"),
      "restored draft after refusal must immediately re-arm .has-text and .is-armed",
    );
  }
}

function makeMockStorage() {
  const map = new Map();
  return {
    get length() {
      return map.size;
    },
    key(index) {
      return [...map.keys()][index] ?? null;
    },
    getItem(key) {
      return map.has(key) ? map.get(key) : null;
    },
    setItem(key, value) {
      map.set(String(key), String(value));
    },
    removeItem(key) {
      map.delete(String(key));
    },
    dump() {
      return Object.fromEntries(map.entries());
    },
  };
}

function makeThrowingStorage() {
  return {
    get length() {
      return 0;
    },
    key() {
      throw new Error("storage disabled");
    },
    getItem() {
      throw new Error("storage disabled");
    },
    setItem() {
      throw new Error("QuotaExceededError");
    },
    removeItem() {
      throw new Error("storage disabled");
    },
  };
}

function makeDmComposer(r, agentId) {
  const built = r.makeComposerForm();
  built.form.removeAttribute("data-composer-thread-id");
  built.form.setAttribute("data-composer-agent-id", agentId);
  built.form.setAttribute("data-composer-thread-kind", "agent");
  return built;
}

function makeCircleComposer(r, threadId) {
  const built = r.makeComposerForm();
  built.form.setAttribute("data-composer-thread-id", threadId);
  built.form.setAttribute("data-composer-agent-id", "");
  built.form.setAttribute("data-composer-thread-kind", "group");
  return built;
}

async function assertDraftTextFollowsConversationAndPersists(js78, js80 = JS80) {
  // 1. 1:1 DM drafts survive switching between Agent A and Agent B and back, and arm submit.
  {
    const storage = makeMockStorage();
    const r = createRuntime(js78, js80, JS70, {
      cosmosLayout: true,
      includeInitialComposer: false,
      storage,
    });
    const nova = makeDmComposer(r, "nova");
    r.api.morphCosmos(r.cosmosRootEl, r.newCosmosWithComposer(nova.form));
    nova.textarea.value = "Draft for Nova ";
    nova.textarea.dispatchEvent({ type: "input" });
    assert(nova.form.classList.contains("has-text"), "Nova composer arms with draft");

    const rook = makeDmComposer(r, "rook");
    r.api.morphCosmos(r.cosmosRootEl, r.newCosmosWithComposer(rook.form));
    assert(rook.textarea.value === "", "Rook starts empty without leaking Nova draft");
    assert(!rook.form.classList.contains("has-text"), "Rook starts unarmed");
    rook.textarea.value = "Draft for Rook";
    rook.textarea.dispatchEvent({ type: "input" });

    const novaBack = makeDmComposer(r, "nova");
    r.api.morphCosmos(r.cosmosRootEl, r.newCosmosWithComposer(novaBack.form));
    assert(
      novaBack.textarea.value === "Draft for Nova ",
      `switching back to Nova restores exact draft, got ${JSON.stringify(novaBack.textarea.value)}`,
    );
    assert(
      novaBack.form.classList.contains("has-text") && !novaBack.submit.hasAttribute("disabled"),
      "restored draft arms submit",
    );

    const rookBack = makeDmComposer(r, "rook");
    r.api.morphCosmos(r.cosmosRootEl, r.newCosmosWithComposer(rookBack.form));
    assert(
      rookBack.textarea.value === "Draft for Rook",
      `switching back to Rook restores its draft, got ${JSON.stringify(rookBack.textarea.value)}`,
    );

    // 2. Circle drafts persist independently of 1:1 agent drafts and other circles.
    const circle1 = makeCircleComposer(r, "circle-1");
    r.api.morphCosmos(r.cosmosRootEl, r.newCosmosWithComposer(circle1.form));
    assert(circle1.textarea.value === "", "Circle 1 starts empty");
    circle1.textarea.value = "Hello circle";
    circle1.textarea.dispatchEvent({ type: "input" });

    const circle2 = makeCircleComposer(r, "circle-2");
    r.api.morphCosmos(r.cosmosRootEl, r.newCosmosWithComposer(circle2.form));
    assert(circle2.textarea.value === "", "Circle 2 starts empty");

    const circle1Back = makeCircleComposer(r, "circle-1");
    r.api.morphCosmos(r.cosmosRootEl, r.newCosmosWithComposer(circle1Back.form));
    assert(
      circle1Back.textarea.value === "Hello circle",
      `Circle 1 draft restored, got ${JSON.stringify(circle1Back.textarea.value)}`,
    );

    // 3. Reload persistence: new runtime sharing localStorage restores saved draft on wireComposerAttachments().
    const rReload = createRuntime(js78, js80, JS70, {
      cosmosLayout: true,
      includeInitialComposer: false,
      autoWire: false,
      storage,
    });
    const novaReload = makeDmComposer(rReload, "nova");
    rReload.cosmosRootEl.replaceChildren(rReload.newCosmosWithComposer(novaReload.form).children[0]);
    rReload.api.wireComposerAttachments();
    assert(
      novaReload.textarea.value === "Draft for Nova ",
      `reload restores Nova draft from localStorage, got ${JSON.stringify(novaReload.textarea.value)}`,
    );
    assert(
      novaReload.form.classList.contains("has-text") &&
        !novaReload.submit.hasAttribute("disabled"),
      "reload arms submit for restored draft",
    );

    // 4. Clearing text or leaving whitespace-only removes localStorage key.
    novaReload.textarea.value = "   \n  ";
    novaReload.textarea.dispatchEvent({ type: "input" });
    const rReloadAfterClear = createRuntime(js78, js80, JS70, {
      cosmosLayout: true,
      includeInitialComposer: false,
      autoWire: false,
      storage,
    });
    const novaCleared = makeDmComposer(rReloadAfterClear, "nova");
    rReloadAfterClear.cosmosRootEl.replaceChildren(
      rReloadAfterClear.newCosmosWithComposer(novaCleared.form).children[0],
    );
    rReloadAfterClear.api.wireComposerAttachments();
    assert(
      novaCleared.textarea.value === "",
      `whitespace-only draft must not restore after reload, got ${JSON.stringify(novaCleared.textarea.value)}`,
    );
  }

  // 5. Sending clears saved draft; typing while send is in flight saves the new draft.
  {
    const storage = makeMockStorage();
    const r = createRuntime(js78, js80, JS70, {
      cosmosLayout: true,
      includeInitialComposer: false,
      storage,
    });
    const nova = makeDmComposer(r, "nova");
    r.api.morphCosmos(r.cosmosRootEl, r.newCosmosWithComposer(nova.form));
    nova.textarea.value = "First message";
    nova.textarea.dispatchEvent({ type: "input" });
    let releasePost;
    r.setPostJsonQueue([
      () =>
        new Promise((resolve) => {
          releasePost = () =>
            resolve({ ok: true, status: 200, json: { user_message_id: "u-draft-1" } });
        }),
    ]);
    const sendPromise = r.api.breathe(nova.form);
    await waitForComposerSending(r, nova.form);
    assert(
      !storage.getItem("krewos.composer.draft.v1:agent:nova"),
      "sending must clear the stored draft immediately",
    );
    nova.textarea.value = "Follow-up while in flight";
    nova.textarea.dispatchEvent({ type: "input" });
    releasePost();
    await sendPromise;
    assert(
      storage.getItem("krewos.composer.draft.v1:agent:nova") === "Follow-up while in flight",
      "draft typed while send is in flight must stay saved",
    );
  }

  // 6. Slash-skill completion persists the completed command.
  {
    const storage = makeMockStorage();
    const r = createRuntime(js78, js80, JS70, {
      cosmosLayout: true,
      includeInitialComposer: false,
      storage,
    });
    const nova = makeDmComposer(r, "nova");
    r.api.morphCosmos(r.cosmosRootEl, r.newCosmosWithComposer(nova.form));
    assert(
      typeof r.api.completeComposerSkill === "function",
      "completeComposerSkill must be available",
    );
    r.api.completeComposerSkill(nova.form, "env-setup");
    assert(
      nova.textarea.value === "/env-setup ",
      `skill completion sets textarea value, got ${JSON.stringify(nova.textarea.value)}`,
    );
    assert(
      storage.getItem("krewos.composer.draft.v1:agent:nova") === "/env-setup ",
      `skill completion must persist to localStorage, got ${JSON.stringify(storage.getItem("krewos.composer.draft.v1:agent:nova"))}`,
    );
  }

  // 7. Refused send after switching to another conversation restores draft text to originating conversation.
  {
    const storage = makeMockStorage();
    const r = createRuntime(js78, js80, JS70, {
      cosmosLayout: true,
      includeInitialComposer: false,
      storage,
    });
    const nova = makeDmComposer(r, "nova");
    r.api.morphCosmos(r.cosmosRootEl, r.newCosmosWithComposer(nova.form));
    nova.textarea.value = "Important prompt for Nova";
    nova.textarea.dispatchEvent({ type: "input" });
    r.setAttachmentQueue([{ ok: true, status: 201, json: { id: "att_away", mime: "image/png" } }]);
    r.api.composerTryAddFiles(nova.form, [r.makePngFile()]);
    await waitTicks();

    let releasePost;
    r.setPostJsonQueue([
      () =>
        new Promise((resolve) => {
          releasePost = () =>
            resolve({ ok: false, status: 409, json: { error: "turn_in_progress" } });
        }),
    ]);
    const turn = r.api.breathe(nova.form);
    await waitTicks();

    const rook = makeDmComposer(r, "rook");
    r.api.morphCosmos(r.cosmosRootEl, r.newCosmosWithComposer(rook.form));
    assert(rook.textarea.value === "", "Rook composer stays empty");

    releasePost();
    await turn;

    assert(rook.textarea.value === "", "refusal must not leak Nova text into Rook");
    assert(r.objectUrls.size === 0, "refusal away from origin revokes preview object URLs");
    assert(
      storage.getItem("krewos.composer.draft.v1:agent:nova") === "Important prompt for Nova",
      "refusal away from origin restores text into originating Nova draft",
    );
    const novaBack = makeDmComposer(r, "nova");
    r.api.morphCosmos(r.cosmosRootEl, r.newCosmosWithComposer(novaBack.form));
    assert(
      novaBack.textarea.value === "Important prompt for Nova",
      "switching back to Nova shows the restored refused prompt",
    );
  }

  // 8. Cleanup: agent delete, circle delete, logout submit, and orphaned pruning.
  {
    const storage = makeMockStorage();
    storage.setItem("krewos.composer.draft.v1:agent:nova", "keep nova");
    storage.setItem("krewos.composer.draft.v1:agent:ghost", "orphan agent");
    storage.setItem("krewos.composer.draft.v1:circle:c1", "keep circle");
    storage.setItem("krewos.composer.draft.v1:circle:c-gone", "orphan circle");
    storage.setItem("unrelated.key", "stay");

    const r = createRuntime(js78, js80, JS70, {
      cosmosLayout: true,
      includeInitialComposer: false,
      autoWire: false,
      storage,
    });
    const fieldEl = r.document.createElement("section");
    fieldEl.setAttribute("data-field", "");
    fieldEl.setAttribute(
      "data-orrery-scene",
      JSON.stringify({ agents: [{ id: "nova" }], circles: [{ id: "c1" }] }),
    );
    r.cosmosRootEl.append(fieldEl);
    r.api.wireComposerAttachments();

    assert(
      storage.getItem("krewos.composer.draft.v1:agent:ghost") === null,
      "orphan agent draft pruned on boot",
    );
    assert(
      storage.getItem("krewos.composer.draft.v1:circle:c-gone") === null,
      "orphan circle draft pruned on boot",
    );
    assert(
      storage.getItem("krewos.composer.draft.v1:agent:nova") === "keep nova" &&
        storage.getItem("krewos.composer.draft.v1:circle:c1") === "keep circle" &&
        storage.getItem("unrelated.key") === "stay",
      "live drafts and unrelated keys survive orphan pruning",
    );

    r.api.clearComposerDraftForAgent("nova");
    assert(
      storage.getItem("krewos.composer.draft.v1:agent:nova") === null,
      "clearComposerDraftForAgent deletes agent draft",
    );
    r.api.clearComposerDraftForCircle("c1");
    assert(
      storage.getItem("krewos.composer.draft.v1:circle:c1") === null,
      "clearComposerDraftForCircle deletes circle draft",
    );

    storage.setItem("krewos.composer.draft.v1:agent:nova", "before logout");
    const logoutForm = r.document.createElement("form");
    logoutForm.setAttribute("action", "/logout");
    r.dispatchDocument({ type: "submit", target: logoutForm });
    assert(
      storage.getItem("krewos.composer.draft.v1:agent:nova") === null &&
        storage.getItem("unrelated.key") === "stay",
      "logout submit clears all composer drafts without touching unrelated storage keys",
    );
  }

  // 9. Graceful fallback when localStorage throws.
  {
    const storage = makeThrowingStorage();
    const r = createRuntime(js78, js80, JS70, {
      cosmosLayout: true,
      includeInitialComposer: false,
      storage,
    });
    const nova = makeDmComposer(r, "nova");
    r.api.morphCosmos(r.cosmosRootEl, r.newCosmosWithComposer(nova.form));
    nova.textarea.value = "In-memory fallback";
    nova.textarea.dispatchEvent({ type: "input" });

    const rook = makeDmComposer(r, "rook");
    r.api.morphCosmos(r.cosmosRootEl, r.newCosmosWithComposer(rook.form));
    assert(rook.textarea.value === "", "Rook empty under throwing storage");

    const novaBack = makeDmComposer(r, "nova");
    r.api.morphCosmos(r.cosmosRootEl, r.newCosmosWithComposer(novaBack.form));
    assert(
      novaBack.textarea.value === "In-memory fallback",
      "in-memory fallback preserves Nova draft when localStorage throws",
    );
  }
}

async function main() {
  await runSuite(JS78);
  console.log("attachments_contract_harness: ok");
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
