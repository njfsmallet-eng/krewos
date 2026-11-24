/**
 * Executes real `75_composer_souffle.js` + `80_souffle.js` (served bundle sources) in a VM
 * and drives the real `breathe()` with mocked browser APIs.
 */
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";
import { fileURLToPath } from "node:url";

const root = path.join(path.dirname(fileURLToPath(import.meta.url)), "..");
const PATH_75 = path.join(root, "src/js/75_composer_souffle.js");
const PATH_80 = path.join(root, "src/js/80_souffle.js");

const production75 = fs.readFileSync(PATH_75, "utf8");
const production80 = fs.readFileSync(PATH_80, "utf8");

// The real attachment module: its draft take / release / restore drive the send flow.
const production78 = fs.readFileSync(path.join(root, "src/js/78_composer_attachments.js"), "utf8");

const TURN_IN_PROGRESS_MSG =
  "A reply is already in progress. Try again when it finishes.";
const GENERIC_TURN_REJECTED_MSG =
  "Your message did not reach the agent. Try again.";
const MISSING_BYOK_MSG =
  "No LLM API key is configured on the server: set KREWOS_LLM_API_KEY, then restart KrewOS.";
const PRODUCTION_SUCCESS_NOTICE =
  "if (reply.ok && composerShouldClearNoticeAfterSuccessfulSend(ticket)) clearComposerNotice();";
const TURN_IN_PROGRESS_CHECK = 'apiError === "turn_in_progress"';
const MISSING_BYOK_CHECK = 'apiError === "missing_byok"';
const UPSTREAM_502_MARK = `if (reply.status === 502 && isUpstreamTurnFailure(apiError) && pending) {
      markUserUtteranceFailed(pending, apiError);
    } else if (pending && !persisted) {
      pending.remove();
    }`;
const NAVIGATE_ON_SUCCESS_INSERT = `
      const href = cosmosData("data-view-href");
      if (href) await navigate(href, "keep");`;

function patchSource(source, label, needle, replacement) {
  if (!source.includes(needle)) {
    throw new Error(
      `mutation ${label}: needle not found in source:\n${needle}`,
    );
  }
  const patched = source.replace(needle, replacement);
  if (patched === source) {
    throw new Error(`mutation ${label}: replace made no change`);
  }
  return patched;
}

function noticeTextForHref(href) {
  const error = new URL(href, "http://localhost/").searchParams.get("error");
  if (error === "turn-in-progress") return TURN_IN_PROGRESS_MSG;
  if (error === "missing-byok") return MISSING_BYOK_MSG;
  return GENERIC_TURN_REJECTED_MSG;
}

function createRuntime(js75, js80) {
  const calls = {
    postJson: [],
    showRejection: [],
    navigate: [],
    refreshStream: [],
  };
  let postJsonQueue = [];

  const nodes = [];
  let idCounter = 0;

  class Element {
    constructor(tagName) {
      this.tagName = tagName.toUpperCase();
      this.children = [];
      this.parent = null;
      this.attributes = new Map();
      this.textContent = "";
      this._id = `n${idCounter++}`;
    }
    getAttribute(name) {
      return this.attributes.get(name) ?? null;
    }
    setAttribute(name, value) {
      this.attributes.set(name, String(value));
    }
    removeAttribute(name) {
      this.attributes.delete(name);
    }
    get className() {
      return this.attributes.get("class") ?? "";
    }
    set className(value) {
      this.attributes.set("class", String(value));
    }
    get classList() {
      const el = this;
      const tokens = () =>
        new Set(el.className.split(/\s+/).filter((token) => token.length > 0));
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
    querySelector(selector) {
      return querySelector(this, selector);
    }
    insertBefore(child, ref) {
      if (!ref || ref.parent !== this) {
        this.append(child);
        return;
      }
      const idx = this.children.indexOf(ref);
      child.parent = this;
      this.children.splice(idx, 0, child);
    }
    prepend(child) {
      child.parent = this;
      this.children.unshift(child);
    }
    append(child) {
      child.parent = this;
      this.children.push(child);
    }
    remove() {
      if (!this.parent) return;
      this.parent.children = this.parent.children.filter((c) => c !== this);
      this.parent = null;
    }
    replaceChildren(...kids) {
      this.children = [];
      for (const kid of kids) {
        this.append(kid);
      }
    }
    matches(selector) {
      const tagged = selector.match(/^([a-z]+)(\[.+\])$/);
      if (tagged) {
        return this.tagName === tagged[1].toUpperCase() && this.matches(tagged[2]);
      }
      if (selector.startsWith(".") && selector.length > 1) {
        const cls = selector.slice(1);
        return this.className.split(/\s+/).includes(cls);
      }
      if (selector.startsWith("[") && selector.endsWith("]")) {
        const name = selector.slice(1, -1);
        return this.attributes.has(name);
      }
      return false;
    }
    querySelector(selector) {
      return querySelector(this, selector);
    }
    focus() {}
  }

  class HTMLFormElement extends Element {
    constructor() {
      super("form");
    }
    matches(selector) {
      return super.matches(selector);
    }
  }

  class HTMLTextAreaElement extends Element {
    constructor() {
      super("textarea");
    }
    get value() {
      return this.textContent;
    }
    set value(v) {
      this.textContent = String(v);
    }
  }

  function querySelector(root, selector) {
    if (root.matches && root.matches(selector)) return root;
    for (const child of root.children ?? []) {
      const hit = querySelector(child, selector);
      if (hit) return hit;
    }
    return null;
  }

  function querySelectorAll(root, selector) {
    const out = [];
    function walk(node) {
      if (node.matches && node.matches(selector)) out.push(node);
      for (const child of node.children ?? []) walk(child);
    }
    walk(root);
    return out;
  }

  const body = new Element("body");
  nodes.push(body);
  const stream = new Element("div");
  stream.setAttribute("data-stream", "");
  stream.setAttribute("data-stream-failed-label", "Not delivered");
  body.append(stream);

  const textarea = new HTMLTextAreaElement();
  textarea.setAttribute("data-composer-message", "");

  const form = new HTMLFormElement();
  form.setAttribute("data-souffle", "");
  form.setAttribute("data-composer-post-path", "/api/turns");
  form.setAttribute("data-composer-agent-id", "nova");
  form.setAttribute(
    "data-ui-turn-in-progress-href",
    "/?agent=nova&error=turn-in-progress",
  );
  form.setAttribute("data-ui-rejected-href", "/?agent=nova&error=turn-rejected");
  form.setAttribute("data-ui-missing-byok-href", "/?agent=nova&error=missing-byok");
  const attachmentNotice = new Element("p");
  attachmentNotice.setAttribute("data-composer-attachment-notice", "");
  attachmentNotice.setAttribute("hidden", "");
  form.append(attachmentNotice);
  form.append(textarea);
  body.append(form);

  const document = {
    body,
    querySelector(sel) {
      return querySelector(body, sel);
    },
    querySelectorAll(sel) {
      return querySelectorAll(body, sel);
    },
    createElement(tag) {
      if (tag === "article") return new Element("article");
      if (tag === "p") return new Element("p");
      return new Element(tag);
    },
  };

  const sandbox = {
    document,
    HTMLFormElement,
    HTMLTextAreaElement,
    console,
    setTimeout: (fn, ms) => {
      const handle = setTimeout(fn, ms);
      handle.unref?.();
      return handle;
    },
    clearTimeout: (handle) => clearTimeout(handle),
    postJson: async (url, body) => {
      calls.postJson.push({ url, body });
      if (postJsonQueue.length === 0) {
        throw new Error("postJson called with empty queue");
      }
      const next = postJsonQueue.shift();
      if (typeof next === "function") return await next();
      return next;
    },
    showRejection: async (href) => {
      calls.showRejection.push(href);
      for (const notice of querySelectorAll(body, "[data-ui-notice]")) {
        notice.remove();
      }
      const notice = document.createElement("p");
      notice.setAttribute("data-ui-notice", "true");
      notice.setAttribute("role", "alert");
      notice.textContent = noticeTextForHref(href);
      body.append(notice);
    },
    navigate: async (href, mode) => {
      calls.navigate.push({ href, mode });
      // Model cosmos morph replacing the composer and dropping SSR notice state.
      for (const notice of querySelectorAll(body, "[data-ui-notice]")) {
        notice.remove();
      }
      textarea.textContent = "";
    },
    refreshStream: async () => {
      calls.refreshStream.push(true);
    },
    streamRegion: () => document.querySelector("[data-stream]"),
    settleScroll: () => {},
    pinStream: () => {},
    onEvent() {},
    cosmosData: () => "/?agent=nova",
    $: (selector, root) => querySelector(root ?? body, selector),
    $$: (selector, root) => querySelectorAll(root ?? body, selector),
  };

  const script = `(function () {
  "use strict";
  function cssEscape(value) {
    return String(value).replace(/["\\\\]/g, "\\\\$&");
  }
  ${production78}
  ${js75}
  ${js80}
  return {
    breathe,
    resetSendTickets() {
      composerSendTicket = 0;
    },
  };
})()`;

  const api = vm.runInNewContext(script, sandbox, {
    filename: "souffle_bundle.js",
  });

  return {
    api,
    calls,
    form,
    textarea,
    document,
    setPostJsonQueue(queue) {
      postJsonQueue = [...queue];
    },
    noticeText() {
      const notice = document.querySelector("[data-ui-notice]");
      return notice ? notice.textContent : "";
    },
    hasNotice() {
      return Boolean(document.querySelector("[data-ui-notice]"));
    },
    attachmentNoticeText() {
      const notice = form.querySelector("[data-composer-attachment-notice]");
      return notice && !notice.getAttribute("hidden") ? notice.textContent : "";
    },
    userUtterances() {
      return querySelectorAll(document.body, "[data-user-message]").concat(
        querySelectorAll(document.body, "[data-pending]").filter(
          (node) => node.matches(".utterance--user"),
        ),
      );
    },
    failedUserLine() {
      return document.querySelector(".utterance--failed");
    },
  };
}

function assert(condition, message) {
  if (!condition) {
    throw new Error(message);
  }
}

async function runBehavioralSuite(js75, js80) {
  // (b) turn_in_progress refusal
  {
    const rt = createRuntime(js75, js80);
    rt.api.resetSendTickets();
    const draft = "queued while agent answers";
    rt.textarea.value = draft;
    rt.setPostJsonQueue([
      { ok: false, status: 409, json: { error: "turn_in_progress" } },
    ]);
    const rejectCallsBefore = 0;
    await rt.api.breathe(rt.form);
    assert(
      rt.textarea.value === draft,
      `(b) draft must be restored, got "${rt.textarea.value}"`,
    );
    assert(
      rt.noticeText() === TURN_IN_PROGRESS_MSG,
      `(b) notice text mismatch: "${rt.noticeText()}"`,
    );
    assert(
      rt.calls.showRejection.length === rejectCallsBefore + 1,
      "(b) showRejection must run on refusal",
    );
  }

  // (c) other 409 error code
  {
    const rt = createRuntime(js75, js80);
    rt.api.resetSendTickets();
    rt.textarea.value = "other error";
    rt.setPostJsonQueue([
      { ok: false, status: 409, json: { error: "agent_name_taken" } },
    ]);
    await rt.api.breathe(rt.form);
    assert(
      rt.noticeText() !== TURN_IN_PROGRESS_MSG,
      "(c) agent_name_taken must not show turn_in_progress copy",
    );
    assert(
      rt.noticeText() === GENERIC_TURN_REJECTED_MSG,
      `(c) expected generic banner, got "${rt.noticeText()}"`,
    );
  }

  // (a) success after earlier rejection clears notice without navigate/showRejection on success
  {
    const rt = createRuntime(js75, js80);
    rt.api.resetSendTickets();
    rt.textarea.value = "first";
    rt.setPostJsonQueue([
      { ok: false, status: 409, json: { error: "turn_in_progress" } },
    ]);
    await rt.api.breathe(rt.form);
    assert(rt.hasNotice(), "(a) notice after refusal");
    const navBefore = rt.calls.navigate.length;
    const rejectBefore = rt.calls.showRejection.length;
    rt.textarea.value = "second ok";
    rt.setPostJsonQueue([
      {
        ok: true,
        status: 200,
        json: { user_message_id: "msg-a-success", completed: true },
      },
    ]);
    await rt.api.breathe(rt.form);
    assert(!rt.hasNotice(), "(a) notice must clear on latest success");
    assert(
      rt.calls.navigate.length === navBefore,
      "(a) navigate must not run on success path",
    );
    assert(
      rt.calls.showRejection.length === rejectBefore,
      "(a) showRejection must not run on success path",
    );
  }

  // (e) 502 upstream_failed marks the user line and still restores draft + notice
  {
    const rt = createRuntime(js75, js80);
    rt.api.resetSendTickets();
    const draft = "upstream blew up";
    rt.textarea.value = draft;
    rt.setPostJsonQueue([
      {
        ok: false,
        status: 502,
        json: { error: "upstream_failed", detail: "provider down" },
      },
    ]);
    await rt.api.breathe(rt.form);
    const failed = rt.failedUserLine();
    assert(failed, "(e) user line must remain with failure marker");
    assert(
      failed.getAttribute("data-turn-status") === "upstream_failed",
      "(e) data-turn-status must be upstream_failed",
    );
    assert(
      failed.querySelector(".utterance__failed")?.textContent === "Not delivered",
      "(e) label must read Not delivered",
    );
    assert(
      rt.textarea.value === draft,
      `(e) draft must be restored, got "${rt.textarea.value}"`,
    );
    assert(
      rt.noticeText() === GENERIC_TURN_REJECTED_MSG,
      `(e) rejection notice must show: "${rt.noticeText()}"`,
    );
  }

  // (f) 503 missing_byok removes ghost line; 409 turn_in_progress same as (b)
  {
    const rt = createRuntime(js75, js80);
    rt.api.resetSendTickets();
    const draft = "no byok";
    rt.textarea.value = draft;
    rt.setPostJsonQueue([
      { ok: false, status: 503, json: { error: "missing_byok", detail: "configure llm" } },
    ]);
    await rt.api.breathe(rt.form);
    assert(!rt.failedUserLine(), "(f) 503 must not leave a failed marker");
    assert(
      rt.document.querySelectorAll(".utterance--user").length === 0,
      "(f) 503 must remove the preview line",
    );
    assert(rt.textarea.value === draft, "(f) 503 must restore draft");
    assert(rt.hasNotice(), "(f) 503 must show notice");
    assert(
      rt.noticeText() === MISSING_BYOK_MSG,
      `(f) 503 missing_byok must name the missing key, got "${rt.noticeText()}"`,
    );
  }

  // (d) in-flight send blocks a second breathe (stale-ticket overlap is impossible from UI)
  {
    const rt = createRuntime(js75, js80);
    rt.api.resetSendTickets();
    let releaseFirst;
    rt.textarea.value = "first message";
    rt.setPostJsonQueue([
      () =>
        new Promise((resolve) => {
          releaseFirst = () => resolve({ ok: true, status: 200, json: {} });
        }),
    ]);
    const first = rt.api.breathe(rt.form);
    rt.textarea.value = "second while first streams";
    rt.setPostJsonQueue([
      { ok: false, status: 409, json: { error: "turn_in_progress" } },
    ]);
    await rt.api.breathe(rt.form);
    assert(
      rt.calls.postJson.length === 1,
      "(d) second breathe during in-flight must not POST",
    );
    releaseFirst();
    await first;
    await rt.api.breathe(rt.form);
    assert(rt.hasNotice(), "(d) banner after sequential refusal");
    assert(
      rt.textarea.value === "second while first streams",
      "(d) draft restored after refusal",
    );
  }
}

function applyMutation(name, mutator) {
  let js75 = production75;
  let js80 = production80;
  ({ js75, js80 } = mutator({ js75, js80 }));
  return { js75, js80 };
}

const mutations = [
  {
    name: "navigate_added_on_success",
    mutator: ({ js75, js80 }) => ({
      js75,
      js80: patchSource(
        js80,
        "navigate_added_on_success",
        PRODUCTION_SUCCESS_NOTICE,
        `${PRODUCTION_SUCCESS_NOTICE}
      ${NAVIGATE_ON_SUCCESS_INSERT.trim()}`,
      ),
    }),
  },
  {
    name: "navigate_replaces_clear",
    mutator: ({ js75, js80 }) => ({
      js75,
      js80: patchSource(
        js80,
        "navigate_replaces_clear",
        PRODUCTION_SUCCESS_NOTICE,
        NAVIGATE_ON_SUCCESS_INSERT.trim(),
      ),
    }),
  },
  {
    name: "ticket_not_incremented",
    mutator: ({ js75, js80 }) => ({
      js75: patchSource(
        js75,
        "ticket_not_incremented",
        `composerSendTicket += 1;
    return composerSendTicket;`,
        `// MUTATION: ticket not incremented
    return null;`,
      ),
      js80,
    }),
  },
  {
    name: "show_rejection_on_success_a1",
    mutator: ({ js75, js80 }) => ({
      js75,
      js80: patchSource(
        js80,
        "show_rejection_on_success_a1",
        PRODUCTION_SUCCESS_NOTICE,
        `${PRODUCTION_SUCCESS_NOTICE}
      await showRejection(form.getAttribute("data-ui-rejected-href") || "");`,
      ),
    }),
  },
  {
    name: "status_409_instead_of_json_error_c",
    mutator: ({ js75, js80 }) => ({
      js75,
      js80: patchSource(
        js80,
        "status_409_instead_of_json_error_c",
        TURN_IN_PROGRESS_CHECK,
        "reply.status === 409",
      ),
    }),
  },
  {
    name: "agent_name_taken_shows_turn_in_progress_d",
    mutator: ({ js75, js80 }) => ({
      js75,
      js80: patchSource(
        js80,
        "agent_name_taken_shows_turn_in_progress_d",
        TURN_IN_PROGRESS_CHECK,
        'apiError === "turn_in_progress" || apiError === "agent_name_taken"',
      ),
    }),
  },
  {
    name: "missing_byok_shows_generic_banner_f",
    mutator: ({ js75, js80 }) => ({
      js75,
      js80: patchSource(
        js80,
        "missing_byok_shows_generic_banner_f",
        MISSING_BYOK_CHECK,
        'apiError === "missing_byok_never"',
      ),
    }),
  },
  {
    name: "upstream_502_never_marks_line",
    mutator: ({ js75, js80 }) => ({
      js75,
      js80: patchSource(
        js80,
        "upstream_502_never_marks_line",
        UPSTREAM_502_MARK,
        "if (pending) pending.remove();",
      ),
    }),
  },
];

async function main() {
  await runBehavioralSuite(production75, production80);

  for (const mutation of mutations) {
    const { js75, js80 } = applyMutation(mutation.name, mutation.mutator);
    let failed = false;
    try {
      await runBehavioralSuite(js75, js80);
    } catch (error) {
      failed = true;
    }
    if (!failed) {
      throw new Error(
        `mutation ${mutation.name} must break the behavioral suite but passed`,
      );
    }
  }

  console.log("souffle_send_contract_harness: ok");
}

main().catch((error) => {
  console.error(error);
  process.exit(1);
});
