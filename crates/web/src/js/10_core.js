
  /* ---- core: DOM helpers, coalescing ---- */

  const $ = (selector, root) => (root || document).querySelector(selector);
  const $$ = (selector, root) => Array.from((root || document).querySelectorAll(selector));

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
    if (!element) return;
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

  /* ---- dialog backdrop guard: distinguish intentional outside clicks from boundary drags ---- */

  const DIALOG_BACKDROP_DRAG_PX = 8;
  let dialogBackdropGuardWired = false;
  let activeDialogGesture = null;
  let lastDialogPressEvent = null;
  let lastDialogReleaseEvent = null;
  let boundDialogClickEvent = null;
  let boundDialogClickGesture = null;

  function pointInsideDialogBox(dialog, clientX, clientY) {
    if (
      !dialog ||
      typeof dialog.getBoundingClientRect !== "function" ||
      typeof clientX !== "number" ||
      typeof clientY !== "number"
    ) {
      return false;
    }
    // Lightbox spans the full viewport (`100vw x 100dvh`), so its backdrop sits inside its box
    // anywhere `event.target === dialog` rather than its image or controls.
    if (typeof dialog.matches === "function" && dialog.matches("[data-lightbox]")) {
      return false;
    }
    const rect = dialog.getBoundingClientRect();
    return (
      Boolean(rect) &&
      rect.width > 0 &&
      rect.height > 0 &&
      clientX >= rect.left &&
      clientX <= rect.right &&
      clientY >= rect.top &&
      clientY <= rect.bottom
    );
  }

  function recordDialogPress(event, fromPointer) {
    if (!event || event === lastDialogPressEvent) return;
    if (typeof event.button === "number" && event.button !== 0) return;
    if (
      !fromPointer &&
      activeDialogGesture &&
      activeDialogGesture.fromPointer &&
      activeDialogGesture.pressed
    ) {
      return;
    }
    lastDialogPressEvent = event;
    activeDialogGesture = {
      fromPointer: Boolean(fromPointer),
      pressed: true,
      dragged: false,
      cancelled: false,
      downTarget: event.target || null,
      downX: typeof event.clientX === "number" ? event.clientX : null,
      downY: typeof event.clientY === "number" ? event.clientY : null,
      upTarget: null,
      upX: null,
      upY: null,
    };
  }

  function recordDialogMove(event) {
    if (!event || !activeDialogGesture || !activeDialogGesture.pressed) return;
    if (
      typeof activeDialogGesture.downX === "number" &&
      typeof activeDialogGesture.downY === "number" &&
      typeof event.clientX === "number" &&
      typeof event.clientY === "number" &&
      Math.hypot(
        event.clientX - activeDialogGesture.downX,
        event.clientY - activeDialogGesture.downY,
      ) > DIALOG_BACKDROP_DRAG_PX
    ) {
      activeDialogGesture.dragged = true;
    }
  }

  function recordDialogRelease(event, fromPointer) {
    if (!event || event === lastDialogReleaseEvent || !activeDialogGesture) return;
    if (!fromPointer && activeDialogGesture.fromPointer) return;
    lastDialogReleaseEvent = event;
    activeDialogGesture.pressed = false;
    activeDialogGesture.upTarget = event.target || null;
    activeDialogGesture.upX = typeof event.clientX === "number" ? event.clientX : null;
    activeDialogGesture.upY = typeof event.clientY === "number" ? event.clientY : null;
    if (
      typeof activeDialogGesture.downX === "number" &&
      typeof activeDialogGesture.downY === "number" &&
      typeof activeDialogGesture.upX === "number" &&
      typeof activeDialogGesture.upY === "number" &&
      Math.hypot(
        activeDialogGesture.upX - activeDialogGesture.downX,
        activeDialogGesture.upY - activeDialogGesture.downY,
      ) > DIALOG_BACKDROP_DRAG_PX
    ) {
      activeDialogGesture.dragged = true;
    }
  }

  function cancelDialogGesture() {
    if (activeDialogGesture) {
      activeDialogGesture.pressed = false;
      activeDialogGesture.cancelled = true;
    }
  }

  function wireDialogBackdropGuard() {
    if (dialogBackdropGuardWired) return;
    dialogBackdropGuardWired = true;
    window.addEventListener("pointerdown", (event) => recordDialogPress(event, true), true);
    window.addEventListener("mousedown", (event) => recordDialogPress(event, false), true);
    window.addEventListener("pointermove", recordDialogMove, true);
    window.addEventListener("mousemove", recordDialogMove, true);
    window.addEventListener("pointerup", (event) => recordDialogRelease(event, true), true);
    window.addEventListener("mouseup", (event) => recordDialogRelease(event, false), true);
    window.addEventListener("pointercancel", cancelDialogGesture, true);
    window.addEventListener("blur", cancelDialogGesture);
    document.addEventListener("pointerdown", (event) => recordDialogPress(event, true), true);
    document.addEventListener("mousedown", (event) => recordDialogPress(event, false), true);
    document.addEventListener("pointermove", recordDialogMove, true);
    document.addEventListener("mousemove", recordDialogMove, true);
    document.addEventListener("pointerup", (event) => recordDialogRelease(event, true), true);
    document.addEventListener("mouseup", (event) => recordDialogRelease(event, false), true);
    document.addEventListener("pointercancel", cancelDialogGesture, true);
  }

  function dialogGestureForClick(event) {
    if (boundDialogClickEvent !== event) {
      boundDialogClickEvent = event;
      boundDialogClickGesture = activeDialogGesture;
      activeDialogGesture = null;
    }
    return boundDialogClickGesture;
  }

  /** Whether a primary pointer button is currently held down during an in-flight drag. */
  function isDialogPointerDragging() {
    return Boolean(activeDialogGesture && activeDialogGesture.pressed);
  }

  /** Return `{ x, y }` where the pointer press began for `click` `event`, or `null` if unavailable. */
  function dialogBackdropPressPoint(event) {
    const gesture = dialogGestureForClick(event);
    if (!gesture || typeof gesture.downX !== "number" || typeof gesture.downY !== "number") {
      return null;
    }
    return { x: gesture.downX, y: gesture.downY };
  }

  /**
   * True only when `event` is an intentional click on `dialog`'s backdrop:
   * - rejects drags that started inside `dialog` and released outside (e.g. text selection),
   * - rejects reverse drags that started on the backdrop and released inside `dialog`,
   * - rejects any pointer drag exceeding `DIALOG_BACKDROP_DRAG_PX` (even backdrop-to-backdrop),
   * - fails closed for real browser clicks (`isTrusted === true`) if the gesture was cancelled or
   *   unobserved, while keeping bare synthetic untrusted clicks compatible with unit harnesses.
   */
  function isDialogBackdropClick(event, dialog) {
    if (!event || !dialog || event.target !== dialog) return false;
    const gesture = dialogGestureForClick(event);
    if (pointInsideDialogBox(dialog, event.clientX, event.clientY)) return false;
    if (!gesture) return event.isTrusted !== true;
    if (gesture.cancelled || gesture.dragged) return false;
    if (gesture.downTarget !== dialog) return false;
    if (pointInsideDialogBox(dialog, gesture.downX, gesture.downY)) return false;
    if (gesture.upTarget && gesture.upTarget !== dialog) return false;
    if (pointInsideDialogBox(dialog, gesture.upX, gesture.upY)) return false;
    const endX = typeof gesture.upX === "number" ? gesture.upX : event.clientX;
    const endY = typeof gesture.upY === "number" ? gesture.upY : event.clientY;
    if (
      typeof gesture.downX === "number" &&
      typeof gesture.downY === "number" &&
      typeof endX === "number" &&
      typeof endY === "number" &&
      Math.hypot(endX - gesture.downX, endY - gesture.downY) > DIALOG_BACKDROP_DRAG_PX
    ) {
      return false;
    }
    return true;
  }
