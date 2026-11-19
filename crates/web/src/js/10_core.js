
  /* ---- core: DOM helpers, motion preference, coalescing ---- */

  const $ = (selector, root) => (root || document).querySelector(selector);
  const $$ = (selector, root) => Array.from((root || document).querySelectorAll(selector));

  const motionQuery = window.matchMedia("(prefers-reduced-motion: reduce)");
  const reducedMotion = () => motionQuery.matches;

  function cosmosData(name) {
    const root = cosmosRoot();
    return root ? root.getAttribute(name) || "" : "";
  }

  /** Whether a modal dialog currently owns the keyboard. */
  function modalOpen() {
    try {
      if (document.querySelector("dialog:modal")) return true;
    } catch (_) {}
    if (
      $(
        "[data-workspace-dialog][open], [data-terminal-dialog][open], [data-browser-dialog][open], [data-routines-dialog][open], [data-vault-dialog][open], [data-permissions-dialog][open], [data-agent-edit-dialog][open], [data-lightbox][open], .circle-form[open]",
      )
    ) {
      return true;
    }
    if (
      $$("[data-circle-rename-form]").some((form) => !form.hidden && !form.hasAttribute("hidden"))
    ) {
      return true;
    }
    if (cosmosData("data-crew-empty") !== "true" && $("[data-genesis][open]")) {
      return true;
    }
    return false;
  }

  function placeComposerCaretAtEnd(message) {
    if (typeof message.setSelectionRange === "function" && typeof message.value === "string") {
      const end = message.value.length;
      try {
        message.setSelectionRange(end, end);
      } catch (_) {}
    }
  }

  function pendingApprovalApproveButton() {
    for (const card of $$("[data-stream] [data-permission-approval-card]")) {
      if (card.hidden || card.hasAttribute?.("hidden") || card.hasAttribute?.("data-pending")) {
        continue;
      }
      const btn = $("button[data-permission-approve-once]", card);
      if (btn && !btn.hidden && !btn.hasAttribute?.("hidden") && !btn.disabled) {
        return btn;
      }
    }
    return null;
  }

  /** Focus the conversation's "Breathe a message…" field (or a waiting `Approve once` card when empty). */
  function focusComposerMessage() {
    if (modalOpen()) return false;
    const message = $("[data-composer-message]");
    if (!message || message.disabled || message.hidden || message.hasAttribute?.("hidden")) {
      return false;
    }
    if (typeof message.closest === "function" && message.closest("[hidden]")) return false;
    if ((message.value || "").trim() === "") {
      const approveBtn = pendingApprovalApproveButton();
      if (approveBtn && typeof approveBtn.focus === "function") {
        if (typeof markApprovalAutoFocused === "function") markApprovalAutoFocused(approveBtn);
        approveBtn.focus({ preventScroll: true, focusVisible: true });
        if (typeof requestAnimationFrame === "function") {
          requestAnimationFrame(() => {
            if (modalOpen()) return;
            const liveApprove = pendingApprovalApproveButton();
            const current = $("[data-composer-message]");
            if (!liveApprove || (current && (current.value || "").trim() !== "")) return;
            const active = document.activeElement;
            if (active === liveApprove) return;
            const inCardOrComposer =
              active &&
              typeof active.closest === "function" &&
              Boolean(
                active === current ||
                  active.closest("[data-permission-approval-card], [data-vault-request-card]"),
              );
            if (!inCardOrComposer && typeof liveApprove.focus === "function") {
              if (typeof markApprovalAutoFocused === "function") {
                markApprovalAutoFocused(liveApprove);
              }
              liveApprove.focus({ preventScroll: true, focusVisible: true });
            }
          });
        }
        return true;
      }
    }
    if (typeof message.focus === "function") {
      message.focus({ preventScroll: true });
    }
    placeComposerCaretAtEnd(message);
    if (typeof requestAnimationFrame === "function") {
      requestAnimationFrame(() => {
        if (modalOpen()) return;
        const current = $("[data-composer-message]");
        if (!current || current.disabled || current.hidden || current.hasAttribute?.("hidden")) {
          return;
        }
        if (typeof current.closest === "function" && current.closest("[hidden]")) return;
        const active = document.activeElement;
        if (active === current) return;
        const inConversation =
          active &&
          typeof active.closest === "function" &&
          Boolean(active.closest("[data-souffle], [data-stream]"));
        if (!inConversation && typeof current.focus === "function") {
          current.focus({ preventScroll: true });
          placeComposerCaretAtEnd(current);
        }
      });
    }
    return true;
  }

  function cssEscape(value) {
    return window.CSS && CSS.escape ? CSS.escape(value) : String(value).replace(/["\\]/g, "\\$&");
  }

  /** Make `to` carry exactly the attributes of `from`, touching only those that differ. */
  function copyAttributes(from, to) {
    for (const attribute of Array.from(to.attributes)) {
      if (!from.hasAttribute(attribute.name)) to.removeAttribute(attribute.name);
    }
    for (const attribute of Array.from(from.attributes)) {
      if (to.getAttribute(attribute.name) !== attribute.value) {
        to.setAttribute(attribute.name, attribute.value);
      }
    }
  }

  function starOf(agentId) {
    return $(`[data-constellation] [data-agent-id="${cssEscape(agentId)}"]`);
  }

  /** Query string of the view currently shown (server-built `data-view-href`). */
  function viewSearch() {
    return new URL(cosmosData("data-view-href") || "/", window.location.href).search;
  }

  /** Restart a one-shot CSS animation keyed on a script-owned attribute. */
  function pulse(element, attribute) {
    if (!element || reducedMotion()) return;
    element.removeAttribute(attribute);
    if (typeof element.getBoundingClientRect === "function") void element.getBoundingClientRect();
    element.setAttribute(attribute, "");
    element.addEventListener("animationend", () => element.removeAttribute(attribute), {
      once: true,
    });
  }

  /** Run `task` at most once at a time; calls made meanwhile collapse into one rerun. */
  function coalesced(task) {
    let running = false;
    let again = false;
    return async function run() {
      if (running) {
        again = true;
        return;
      }
      running = true;
      try {
        do {
          again = false;
          await task();
        } while (again);
      } catch (failure) {
        console.warn("krewos:", failure);
      } finally {
        running = false;
      }
    };
  }
