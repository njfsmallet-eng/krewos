
  /* ---- permissions: per-agent cmd * console, bulk text mode, in-place edits, simulator, approval card, and revert ---- */

  let inFlightLocalRuleMutations = 0;
  let suppressPermissionsSseUntilMs = 0;
  let textModeBaseline = "";
  let pendingDiscardContinuation = null;

  function nowPermissionsMs() {
    return typeof Date !== "undefined" && typeof Date.now === "function" ? Date.now() : 0;
  }

  function permissionsDialog() {
    return $("[data-permissions-dialog]");
  }

  function permissionsConsole() {
    return $("[data-permissions-console]");
  }

  function clearPermissionsNotice(consoleEl) {
    if (!consoleEl) return;
    const noticeEl = $("[data-permissions-notice]", consoleEl);
    if (!noticeEl) return;
    noticeEl.hidden = true;
    noticeEl.replaceChildren();
  }

  async function renderPermissionsNoticeFromServer(consoleEl, text) {
    const dialog = permissionsDialog();
    if (!dialog || !consoleEl) return;
    const clean = String(text || "").trim();
    if (!clean) {
      clearPermissionsNotice(consoleEl);
      return;
    }
    const noticeEl = $("[data-permissions-notice]", consoleEl);
    if (!noticeEl) return;
    const uiPath = dialog.getAttribute("data-permissions-ui-path") || "/ui/permissions";
    const scope = consoleEl.getAttribute("data-permissions-active-scope") || "";
    const params = new URLSearchParams();
    if (scope) params.set("scope", scope);
    params.set("notice", clean);
    try {
      const frag = await getHtml(`${uiPath}?${params}`);
      const nextNotice = $("[data-permissions-notice]", frag);
      if (nextNotice) {
        noticeEl.hidden = false;
        noticeEl.replaceChildren(...Array.from(nextNotice.childNodes));
      }
    } catch (_) {
      // Leave existing notice untouched on transient fetch error.
    }
  }

  function syncPermissionsFullscreenButton(dialog) {
    if (!dialog) return;
    const expanded = dialog.getAttribute("data-permissions-fullscreen") === "true";
    const btn = $("[data-permissions-fullscreen-toggle]", dialog);
    if (!btn) return;
    btn.setAttribute("aria-pressed", expanded ? "true" : "false");
  }

  function setPermissionsFullscreen(dialog, expanded) {
    if (!dialog) return;
    dialog.setAttribute("data-permissions-fullscreen", expanded ? "true" : "false");
    syncPermissionsFullscreenButton(dialog);
    if (!expanded) followOrbit();
  }

  /** Native `field-sizing: content` grows textareas by itself; older engines need explicit height. */
  const approvalArgsSizeNatively =
    typeof CSS !== "undefined" &&
    typeof CSS.supports === "function" &&
    CSS.supports("field-sizing", "content");

  function fitQuickAddTextarea(inputEl) {
    if (!inputEl || approvalArgsSizeNatively || !inputEl.isConnected) return;
    inputEl.style.height = "auto";
    const clamped = Math.min(125, inputEl.scrollHeight || 0);
    if (clamped > 0) inputEl.style.height = `${clamped}px`;
  }

  function countActiveRuleLines(raw) {
    let count = 0;
    for (const rawLine of String(raw || "").split("\n")) {
      const trimmed = rawLine.replace(/\r$/, "").trim();
      if (trimmed && !trimmed.startsWith("#")) count += 1;
    }
    return count;
  }

  function extractSingleLineFilterNeedle(raw) {
    const trimmed = String(raw || "").trim();
    if (!trimmed || trimmed.startsWith("#")) return "";
    const withoutPrefix = trimmed.replace(/^(?:allow|ask|deny)(?:\s*:\s*|\s+)/i, "");
    const withoutTrailingGlob = withoutPrefix.replace(/\s*\*$/, "").trim();
    return withoutTrailingGlob.toLowerCase();
  }

  function syncQuickAddInputState(consoleEl) {
    if (!consoleEl) return;
    const input = $("[data-permissions-input-matcher]", consoleEl);
    const form = $("[data-permissions-rule-form]", consoleEl);
    const submitBtn = $("[data-permissions-add-submit]", consoleEl);
    const val = input ? input.value || "" : "";
    const isMultiline = val.includes("\n");

    if (input) fitQuickAddTextarea(input);
    if (form) form.setAttribute("data-permissions-multiline", isMultiline ? "true" : "false");
    if (submitBtn) {
      const ruleCount = countActiveRuleLines(val);
      submitBtn.setAttribute(
        "data-permissions-batch-count",
        ruleCount >= 2 ? String(ruleCount) : "",
      );
    }

    const needle = isMultiline ? "" : extractSingleLineFilterNeedle(val);
    for (const row of $$("li[data-permissions-rule-row]", consoleEl)) {
      if (row.hidden || row.hasAttribute("data-permissions-root")) {
        row.setAttribute("data-permissions-filtered", "false");
        continue;
      }
      const matcher = (row.getAttribute("data-permissions-matcher") || "").toLowerCase();
      row.setAttribute(
        "data-permissions-filtered",
        needle && !matcher.includes(needle) ? "true" : "false",
      );
    }
  }

  function serializeLiveConsoleRulesToText(consoleEl) {
    if (!consoleEl) return "ask *";
    const lines = [];
    for (const row of $$("li[data-permissions-rule-row]", consoleEl)) {
      if (row.hidden) continue;
      if ($(".permissions__grant-note", row)) continue;
      const matcher = (row.getAttribute("data-permissions-matcher") || "*").trim() || "*";
      const decision =
        ($(".permissions__verdict-dot", row)?.getAttribute("data-decision") || "ask").trim() ||
        "ask";
      lines.push(`${decision} ${matcher}`);
    }
    return lines.length > 0 ? lines.join("\n") : "ask *";
  }

  function isTextEditorDirty(consoleEl) {
    if (!consoleEl || consoleEl.getAttribute("data-permissions-view") !== "text") return false;
    const editor = $("[data-permissions-text-editor]", consoleEl);
    return Boolean(editor && editor.value !== textModeBaseline);
  }

  function setDiscardGuardVisible(consoleEl, visible) {
    if (!consoleEl) return;
    const guard = $("[data-permissions-discard-guard]", consoleEl);
    const meta = $("[data-permissions-text-meta]", consoleEl);
    if (guard) guard.hidden = !visible;
    if (meta) meta.hidden = visible;
    if (visible) {
      $("[data-permissions-discard-cancel]", consoleEl)?.focus();
    }
  }

  function enterPermissionsTextMode(consoleEl) {
    if (!consoleEl) return;
    const rulesPanel = $('[data-permissions-panel="rules"]', consoleEl);
    const textPanel = $("[data-permissions-text-panel]", consoleEl);
    const editor = $("[data-permissions-text-editor]", consoleEl);
    const modeBtn = $("[data-permissions-mode-toggle]", consoleEl);
    if (!textPanel || !editor) return;

    const serialized = serializeLiveConsoleRulesToText(consoleEl);
    editor.value = serialized;
    textModeBaseline = serialized;
    pendingDiscardContinuation = null;
    setDiscardGuardVisible(consoleEl, false);
    clearPermissionsNotice(consoleEl);

    consoleEl.setAttribute("data-permissions-view", "text");
    if (rulesPanel) rulesPanel.hidden = true;
    textPanel.hidden = false;
    if (modeBtn) modeBtn.setAttribute("aria-pressed", "true");
    editor.focus();
  }

  function exitPermissionsTextMode(consoleEl) {
    if (!consoleEl) return;
    const rulesPanel = $('[data-permissions-panel="rules"]', consoleEl);
    const textPanel = $("[data-permissions-text-panel]", consoleEl);
    const modeBtn = $("[data-permissions-mode-toggle]", consoleEl);

    pendingDiscardContinuation = null;
    setDiscardGuardVisible(consoleEl, false);
    clearPermissionsNotice(consoleEl);

    consoleEl.setAttribute("data-permissions-view", "list");
    if (textPanel) textPanel.hidden = true;
    if (rulesPanel) rulesPanel.hidden = false;
    if (modeBtn) modeBtn.setAttribute("aria-pressed", "false");
  }

  async function runWithDirtyTextGuard(consoleEl, actionFn) {
    if (!isTextEditorDirty(consoleEl)) {
      await actionFn();
      return true;
    }
    pendingDiscardContinuation = actionFn;
    setDiscardGuardVisible(consoleEl, true);
    return false;
  }

  function applyRowDecisionInPlace(row, decision) {
    if (!row) return;
    const dot = $(".permissions__verdict-dot", row);
    if (dot) dot.setAttribute("data-decision", decision);
    for (const btn of $$("button[data-permissions-rule-set]", row)) {
      const chosen = btn.getAttribute("data-permissions-rule-set") === decision;
      btn.toggleAttribute("data-chosen", chosen);
      btn.setAttribute("aria-pressed", chosen ? "true" : "false");
    }
  }

  function stampRowRuleId(consoleEl, row, ruleId) {
    if (!row) return;
    const cleanId = (ruleId || "").trim();
    if (!cleanId) {
      row.removeAttribute("data-permissions-rule-id");
      for (const btn of $$("button[data-permissions-rule-set]", row)) {
        btn.setAttribute("data-permissions-rule-id", "");
      }
      $("button[data-permissions-rule-delete]", row)?.remove();
      return;
    }

    row.setAttribute("data-permissions-rule-id", cleanId);
    for (const btn of $$("button[data-permissions-rule-set]", row)) {
      btn.setAttribute("data-permissions-rule-id", cleanId);
    }
    let delBtn = $("button[data-permissions-rule-delete]", row);
    if (!delBtn) {
      const trail = $(".permissions__trail-slot", row);
      const tmplBtn = $(
        'li[data-permissions-rule-id="prule_template"] button[data-permissions-rule-delete]',
        consoleEl,
      );
      if (trail && tmplBtn && typeof tmplBtn.cloneNode === "function") {
        delBtn = tmplBtn.cloneNode(true);
        trail.appendChild(delBtn);
      }
    }
    if (delBtn) delBtn.setAttribute("data-permissions-rule-delete", cleanId);
  }

  async function refreshSimulatorResultOnlyIfOpen(consoleEl) {
    const dialog = permissionsDialog();
    if (!dialog || !consoleEl) return;
    const simRes = $("[data-permissions-sim-result]", consoleEl);
    const simInput = ($("[data-permissions-sim-input]", consoleEl)?.value || "").trim();
    if (!simRes || simRes.hidden || !simInput) return;

    const uiPath = dialog.getAttribute("data-permissions-ui-path") || "/ui/permissions";
    const scope = consoleEl.getAttribute("data-permissions-active-scope") || "";
    const params = new URLSearchParams();
    if (scope) params.set("scope", scope);
    params.set("sim_input", simInput);
    try {
      const frag = await getHtml(`${uiPath}?${params}`);
      const nextSim = $("[data-permissions-sim-result]", frag);
      if (nextSim) {
        simRes.hidden = nextSim.hidden;
        simRes.replaceChildren(...Array.from(nextSim.childNodes));
      }
    } catch (_) {
      // Simulator refresh is non-critical; leave existing result untouched.
    }
  }

  async function refreshPermissions(opts = {}) {
    const dialog = permissionsDialog();
    const consoleEl = permissionsConsole();
    if (!dialog || !consoleEl) return false;
    const uiPath = dialog.getAttribute("data-permissions-ui-path") || "/ui/permissions";
    const prevScope = consoleEl.getAttribute("data-permissions-active-scope") || "";
    const scope = opts.scope !== undefined ? opts.scope : prevScope;
    const sameScope = Boolean(prevScope && scope === prevScope && !opts.resetScroll);
    const simInput =
      opts.simInput !== undefined
        ? opts.simInput
        : sameScope
          ? ($("[data-permissions-sim-input]", consoleEl)?.value || "").trim()
          : "";
    const notice = opts.notice || "";

    const params = new URLSearchParams();
    if (scope) params.set("scope", scope);
    if (simInput) params.set("sim_input", simInput);
    if (notice) params.set("notice", notice);

    if (!opts.background) consoleEl.setAttribute("data-pending", "");
    try {
      const frag = await getHtml(`${uiPath}?${params}`);
      const next = $("[data-permissions-console]", frag);
      if (!next) {
        consoleEl.removeAttribute("data-pending");
        return false;
      }

      if (opts.background) {
        const liveInText = consoleEl.getAttribute("data-permissions-view") === "text";
        const liveSim = $("[data-permissions-sim-input]", dialog);
        const liveRule = $("[data-permissions-input-matcher]", dialog);
        const liveMultiline = Boolean(liveRule && (liveRule.value || "").includes("\n"));
        const liveTyping =
          Boolean(liveSim && document.activeElement === liveSim) ||
          Boolean(liveRule && document.activeElement === liveRule);
        if (inFlightLocalRuleMutations > 0 || liveInText || liveMultiline || liveTyping) {
          consoleEl.removeAttribute("data-pending");
          return false;
        }
      }

      const prevScrollTop = sameScope
        ? $("[data-permissions-rules-scroll]", consoleEl)?.scrollTop ?? 0
        : 0;
      const prevQuickVal =
        sameScope && !opts.clearQuickAdd
          ? $("[data-permissions-input-matcher]", consoleEl)?.value ?? ""
          : "";

      pendingDiscardContinuation = null;
      textModeBaseline = "";
      copyAttributes(next, consoleEl);
      consoleEl.replaceChildren(...Array.from(next.childNodes));
      syncPermissionsFullscreenButton(dialog);

      if (prevQuickVal) {
        const nextQuick = $("[data-permissions-input-matcher]", consoleEl);
        if (nextQuick) {
          nextQuick.value = prevQuickVal;
          syncQuickAddInputState(consoleEl);
        }
      }

      const nextScrollEl = $("[data-permissions-rules-scroll]", consoleEl);
      if (nextScrollEl) {
        if (opts.revealMatcher) {
          const revealed = $$("li[data-permissions-rule-row]", consoleEl).find(
            (r) =>
              !r.hidden && r.getAttribute("data-permissions-matcher") === opts.revealMatcher,
          );
          if (revealed) {
            revealed.setAttribute("data-glow", "");
            const rowTop = revealed.offsetTop || 0;
            const rowHeight = revealed.offsetHeight || 36;
            const viewHeight = nextScrollEl.clientHeight || 240;
            const curTop = nextScrollEl.scrollTop || 0;
            if (rowTop < curTop) {
              nextScrollEl.scrollTop = rowTop;
            } else if (rowTop + rowHeight > curTop + viewHeight) {
              nextScrollEl.scrollTop = Math.max(
                0,
                rowTop - Math.floor((viewHeight - rowHeight) / 2),
              );
            }
          } else {
            nextScrollEl.scrollTop = sameScope ? prevScrollTop : 0;
          }
        } else {
          nextScrollEl.scrollTop = sameScope ? prevScrollTop : 0;
        }
      }
      return true;
    } catch (failure) {
      consoleEl.removeAttribute("data-pending");
      console.warn("krewos:", failure);
      return false;
    }
  }

  async function savePermissionsTextMode(consoleEl) {
    if (!consoleEl || consoleEl.hasAttribute("data-pending")) return;
    const editor = $("[data-permissions-text-editor]", consoleEl);
    if (!editor) return;
    const activeScope = consoleEl.getAttribute("data-permissions-active-scope") || "";
    const batchPath =
      consoleEl.getAttribute("data-permissions-batch-path") || "/api/permissions/rules/batch";
    if (!activeScope) return;

    clearPermissionsNotice(consoleEl);
    setDiscardGuardVisible(consoleEl, false);
    inFlightLocalRuleMutations += 1;
    let reply;
    try {
      reply = await postJson(batchPath, {
        scope: activeScope,
        mode: "replace",
        default_effect: "allow",
        text: editor.value,
      });
    } finally {
      inFlightLocalRuleMutations = Math.max(0, inFlightLocalRuleMutations - 1);
    }

    if (!reply || !reply.ok) {
      const detail =
        reply && reply.json && typeof reply.json.detail === "string"
          ? reply.json.detail
          : "Could not save permission rules.";
      await renderPermissionsNoticeFromServer(consoleEl, detail);
      return;
    }

    suppressPermissionsSseUntilMs = nowPermissionsMs() + 800;
    await refreshPermissions({
      scope: activeScope,
      resetScroll: true,
      clearQuickAdd: true,
    });
  }

  async function submitQuickAddRules(form) {
    const consoleEl = permissionsConsole();
    if (!consoleEl || !form || consoleEl.hasAttribute("data-pending")) return;
    const input = $("[data-permissions-input-matcher]", form);
    const rawText = input ? input.value || "" : "";
    if (!rawText.trim()) return;

    const batchPath =
      consoleEl.getAttribute("data-permissions-batch-path") || "/api/permissions/rules/batch";
    const activeScope = consoleEl.getAttribute("data-permissions-active-scope") || "";
    const effect = $("[data-permissions-input-decision]", form)?.value || "allow";
    const simInput = ($("[data-permissions-sim-input]", consoleEl)?.value || "").trim();
    if (!activeScope) return;

    clearPermissionsNotice(consoleEl);
    inFlightLocalRuleMutations += 1;
    let reply;
    try {
      reply = await postJson(batchPath, {
        scope: activeScope,
        mode: "upsert",
        default_effect: effect,
        text: rawText,
      });
    } finally {
      inFlightLocalRuleMutations = Math.max(0, inFlightLocalRuleMutations - 1);
    }

    if (!reply || !reply.ok) {
      const detail =
        reply && reply.json && typeof reply.json.detail === "string"
          ? reply.json.detail
          : "Could not add permission rules.";
      await renderPermissionsNoticeFromServer(consoleEl, detail);
      input?.focus();
      return;
    }

    suppressPermissionsSseUntilMs = nowPermissionsMs() + 800;
    const firstMatcher =
      reply.json && typeof reply.json.first_matcher === "string" ? reply.json.first_matcher : "";
    if (input) input.value = "";
    syncQuickAddInputState(consoleEl);
    await refreshPermissions({
      scope: activeScope,
      simInput,
      clearQuickAdd: true,
      revealMatcher: firstMatcher,
    });
  }

  async function openPermissionsModal(opts = {}) {
    const dialog = permissionsDialog();
    const consoleEl = permissionsConsole();
    if (!dialog || !consoleEl) return;
    closeCreateMenu();
    closeOtherConsoles("[data-permissions-dialog]");

    const viewKind = cosmosData("data-view");
    const viewId = cosmosData("data-view-id");
    const firstAgent =
      $(".routines__filter-pill[data-permissions-agent]:not([hidden])", consoleEl)?.getAttribute(
        "data-permissions-agent",
      ) || "";
    const currentScope = consoleEl.getAttribute("data-permissions-active-scope") || "";
    let preferredScope = opts.scope || currentScope;
    let preferredAgent = opts.agent || "";
    if (!opts.scope) {
      if (preferredAgent) {
        preferredScope = `agent:${preferredAgent}`;
      } else if (viewKind === "intimate" && viewId) {
        preferredAgent = viewId;
        preferredScope = `agent:${viewId}`;
      } else if (currentScope.startsWith("agent:")) {
        preferredAgent = currentScope.slice("agent:".length);
      } else if (firstAgent) {
        preferredAgent = firstAgent;
        preferredScope = `agent:${firstAgent}`;
      }
    } else if (!preferredAgent && preferredScope.startsWith("agent:")) {
      preferredAgent = preferredScope.slice("agent:".length);
    }

    if (!dialog.open) {
      if (typeof dialog.showModal === "function") dialog.showModal();
      else dialog.setAttribute("open", "");
    }
    $("[data-circles-permissions]")?.setAttribute("data-tool-open", "");
    syncPermissionsFullscreenButton(dialog);
    await Promise.all([
      refreshPermissions({ scope: preferredScope, resetScroll: true, clearQuickAdd: true }),
      preferredAgent ? switchCosmosToAgent(preferredAgent) : Promise.resolve(),
    ]);
  }

  function closePermissionsModal(moveFocus = true) {
    const dialog = permissionsDialog();
    if (!dialog || !dialog.open) return;
    pendingDiscardContinuation = null;
    textModeBaseline = "";
    if (typeof dialog.close === "function") dialog.close();
    else dialog.removeAttribute("open");
    $("[data-circles-permissions]")?.removeAttribute("data-tool-open");
    if (moveFocus) focusComposerMessage();
  }

  /** Grow an approval command textarea to its full content height: never an inner scrollbar. */
  function fitApprovalArgs(argsEl) {
    if (!argsEl || approvalArgsSizeNatively || !argsEl.isConnected) return;
    argsEl.style.height = "auto";
    const borders = argsEl.offsetHeight - argsEl.clientHeight;
    argsEl.style.height = `${argsEl.scrollHeight + Math.max(0, borders)}px`;
  }

  function fitAllApprovalArgs(root = document) {
    if (approvalArgsSizeNatively || !root || typeof root.querySelectorAll !== "function") return;
    for (const argsEl of root.querySelectorAll("[data-permission-approval-args]")) {
      fitApprovalArgs(argsEl);
    }
  }

  /** Once the operator edits the command, the server-side impact badge no longer applies. */
  function syncApprovalImpactBadge(card) {
    if (!card) return;
    const argsEl = $("[data-permission-approval-args]", card);
    const editedBadge = $("[data-permission-impact-edited]", card);
    const originalBadge = $("[data-permission-impact]:not([data-permission-impact-edited])", card);
    if (!argsEl || !editedBadge || !originalBadge) return;
    const initialCmd = (argsEl.getAttribute("data-permission-initial-args") || "").trim();
    const edited = argsEl.value.trim() !== initialCmd;
    editedBadge.hidden = !edited;
    originalBadge.hidden = edited;
  }

  function onApprovalArgsChanged(argsEl) {
    const card = argsEl.closest("[data-permission-approval-card]");
    fitApprovalArgs(argsEl);
    syncApprovalGrantButtonVisibility(card);
    syncApprovalImpactBadge(card);
  }

  /** Approvals already handed the keyboard once while the window was active. */
  const autoFocusedApprovals = new Set();
  let windowFocusedForApprovals = true;
  let lastWindowFocusStampMs = -1e9;
  let windowFocusArmedId = "";
  let windowActivationClickArmedId = "";
  let pendingWindowActivationPointer = false;

  function documentHasFocus() {
    return typeof document.hasFocus === "function" ? Boolean(document.hasFocus()) : true;
  }

  function isWindowReadyForApprovalFocus() {
    if (typeof document.hidden === "boolean" && document.hidden) return false;
    return documentHasFocus();
  }

  function hasNonEmptySelection() {
    if (typeof window.getSelection !== "function") return false;
    const sel = window.getSelection();
    if (!sel) return false;
    if (typeof sel.isCollapsed === "boolean" && sel.isCollapsed) return false;
    return String(typeof sel.toString === "function" ? sel.toString() : "").length > 0;
  }

  function isInteractiveApprovalClickTarget(target) {
    return Boolean(
      target &&
        typeof target.closest === "function" &&
        target.closest(
          'button, a, input, textarea, select, summary, label, [contenteditable="true"]',
        ),
    );
  }

  function markApprovalAutoFocused(target) {
    if (!isWindowReadyForApprovalFocus()) return;
    const card =
      target && typeof target.closest === "function"
        ? target.closest("[data-permission-approval-card]")
        : null;
    const id = card ? card.getAttribute("data-permission-approval-id") || "" : "";
    if (id) autoFocusedApprovals.add(id);
  }

  function isOperatorTypingElsewhere(active, composer) {
    if (!active || active === document.body || active === composer) return false;
    const tag = (active.tagName || "").toUpperCase();
    if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return true;
    if (active.isContentEditable || active.getAttribute?.("contenteditable") === "true") {
      return true;
    }
    if (
      typeof active.closest === "function" &&
      active.closest("[data-permission-approval-card], [data-vault-request-card]")
    ) {
      return true;
    }
    return false;
  }

  /**
   * A new approval card takes the keyboard (so `Enter` approves it) whenever the window is
   * active and the operator is not editing another input or typing a draft in the composer.
   */
  function focusArrivingApprovalCard(card) {
    if (!card || card.hidden) return "";
    const id = card.getAttribute("data-permission-approval-id") || "";
    if (!id || autoFocusedApprovals.has(id)) return "";
    const attempt = () => {
      if (!card.isConnected || card.hidden || autoFocusedApprovals.has(id) || modalOpen()) {
        return "";
      }
      if (!isWindowReadyForApprovalFocus()) return "";
      const approveOnceBtn = $("button[data-permission-approve-once]", card);
      if (!approveOnceBtn || approveOnceBtn.hidden || approveOnceBtn.disabled) return "";
      const composer = $("[data-composer-message]");
      if (composer && composer.value.trim() !== "") return "";
      const active = document.activeElement;
      if (isOperatorTypingElsewhere(active, composer)) return "";
      autoFocusedApprovals.add(id);
      // A focused button approves on `Enter` (and `Space`) natively.
      approveOnceBtn.focus({ preventScroll: true, focusVisible: true });
      return id;
    };
    const armedNow = attempt();
    const later =
      typeof requestAnimationFrame === "function"
        ? requestAnimationFrame
        : (fn) => setTimeout(fn, 0);
    // Re-yield if a concurrent navigation frame moved focus onto the empty composer.
    later(() => {
      if (armedNow) {
        if (!card.isConnected || card.hidden || modalOpen() || !isWindowReadyForApprovalFocus()) {
          return;
        }
        const approveOnceBtn = $("button[data-permission-approve-once]", card);
        if (!approveOnceBtn || approveOnceBtn.hidden || approveOnceBtn.disabled) return;
        const composer = $("[data-composer-message]");
        if (composer && composer.value.trim() !== "") return;
        const active = document.activeElement;
        if (active === approveOnceBtn || isOperatorTypingElsewhere(active, composer)) return;
        if (active === composer) {
          approveOnceBtn.focus({ preventScroll: true, focusVisible: true });
        }
        return;
      }
      attempt();
    });
    return armedNow;
  }

  function focusArrivingApprovalCards(root) {
    if (!root || root.nodeType !== 1) return "";
    if (root.matches("[data-permission-approval-card]")) {
      return focusArrivingApprovalCard(root);
    }
    let firstArmed = "";
    for (const card of root.querySelectorAll("[data-permission-approval-card]")) {
      const armed = focusArrivingApprovalCard(card);
      if (!firstArmed && armed) firstArmed = armed;
    }
    return firstArmed;
  }

  /** `Enter` in the command approves once; `Shift+Enter` keeps inserting a new line. */
  function onApprovalArgsKeydown(event) {
    if (event.key !== "Enter" || event.shiftKey || event.altKey || event.isComposing) return;
    const target = event.target instanceof Element ? event.target : null;
    if (!target || !target.matches("[data-permission-approval-args]")) return;
    const card = target.closest("[data-permission-approval-card]");
    const approveOnceBtn = card ? $("button[data-permission-approve-once]", card) : null;
    if (!approveOnceBtn) return;
    event.preventDefault();
    resolveApprovalCard(approveOnceBtn, "once");
  }

  function onPermissionsConsoleKeydown(event) {
    if (event.isComposing || event.altKey) return;
    const target = event.target instanceof Element ? event.target : null;
    if (!target) return;

    // `Enter` in Quick-Add submits; `Shift+Enter` inserts a newline for multi-rule staging.
    if (target.matches("[data-permissions-input-matcher]")) {
      if (event.key === "Enter" && !event.shiftKey) {
        const form = target.closest("[data-permissions-rule-form]");
        if (form) {
          event.preventDefault();
          return submitQuickAddRules(form);
        }
      }
      return;
    }

    // `Ctrl+Enter` / `Cmd+Enter` in Text editor saves the ruleset.
    if (target.matches("[data-permissions-text-editor]")) {
      if (event.key === "Enter" && (event.ctrlKey || event.metaKey)) {
        const consoleEl = permissionsConsole();
        if (consoleEl) {
          event.preventDefault();
          return savePermissionsTextMode(consoleEl);
        }
      }
    }
  }

  function syncApprovalGrantButtonVisibility(card) {
    if (!card) return;
    const formBox = $("[data-permission-approve-path]", card);
    if (!formBox) return;
    const grantBtn = $("[data-permission-approve-grant]", formBox);
    if (!grantBtn) return;
    const suggestedMatcher = (
      formBox.getAttribute("data-permission-suggested-matcher") || ""
    ).trim();
    if (!suggestedMatcher || suggestedMatcher === "*") {
      grantBtn.hidden = true;
      return;
    }
    const argsEl = $("[data-permission-approval-args]", formBox);
    if (!argsEl) {
      grantBtn.hidden = false;
      return;
    }
    const initialCmd = (argsEl.getAttribute("data-permission-initial-args") || "").trim();
    const currentCmd = argsEl.value.trim();
    grantBtn.hidden = currentCmd !== initialCmd;
  }

  async function resolveApprovalCard(button, actionKind) {
    const card = button.closest("[data-permission-approval-card]");
    const formBox = card ? $("[data-permission-approve-path]", card) : null;
    if (!card || !formBox || card.hasAttribute("data-pending")) return;
    // Hiding the card drops its focus: hand the keyboard back to the composer once resolved.
    const hadFocus = card.contains(document.activeElement);

    const approvePath = formBox.getAttribute("data-permission-approve-path") || "";
    const rejectPath = formBox.getAttribute("data-permission-reject-path") || "";
    const suggestedMatcher = (
      formBox.getAttribute("data-permission-suggested-matcher") || ""
    ).trim();
    const argsEl = $("[data-permission-approval-args]", formBox);
    const alertEl = $("[data-permission-approval-error]", formBox);
    const transientEl = $("[data-permission-approval-transient-error]", formBox);
    if (alertEl) alertEl.hidden = true;
    if (transientEl) transientEl.hidden = true;

    if (actionKind === "reject") {
      if (!rejectPath) return;
      card.setAttribute("data-pending", "");
      card.hidden = true;
      try {
        const reply = await postJson(rejectPath, {
          steer_note: null,
        });
        if (reply.ok || reply.status === 409) {
          card.remove();
          if (
            hadFocus ||
            !isOperatorTypingElsewhere(document.activeElement, $("[data-composer-message]"))
          ) {
            focusComposerMessage();
          }
          await refreshStream();
          if (permissionsDialog()?.open) await refreshPermissions({});
        } else {
          card.hidden = false;
          card.removeAttribute("data-pending");
          if (transientEl) transientEl.hidden = false;
        }
      } catch (_) {
        card.hidden = false;
        card.removeAttribute("data-pending");
        if (transientEl) transientEl.hidden = false;
      }
      return;
    }

    if (!approvePath) return;
    const rawCmd = argsEl ? argsEl.value.trim() : "";
    const initialCmd = argsEl
      ? (argsEl.getAttribute("data-permission-initial-args") || "").trim()
      : "";
    if (!rawCmd) {
      if (alertEl) alertEl.hidden = false;
      argsEl?.focus();
      return;
    }
    const editedCommand = rawCmd !== initialCmd ? rawCmd : null;

    let grant = null;
    if (actionKind === "grant") {
      if (!suggestedMatcher || suggestedMatcher === "*" || editedCommand !== null) {
        syncApprovalGrantButtonVisibility(card);
        return;
      }
      grant = {
        matcher: suggestedMatcher,
        ttl: "agent_permanent",
      };
    }

    card.setAttribute("data-pending", "");
    card.hidden = true;
    try {
      const reply = await postJson(approvePath, {
        edited_command: editedCommand,
        grant,
      });
      if (reply.ok || reply.status === 409) {
        card.remove();
        if (
          hadFocus ||
          !isOperatorTypingElsewhere(document.activeElement, $("[data-composer-message]"))
        ) {
          focusComposerMessage();
        }
        await refreshStream();
        if (permissionsDialog()?.open) await refreshPermissions({});
      } else {
        card.hidden = false;
        card.removeAttribute("data-pending");
        if (reply.status >= 400 && reply.status < 500) {
          if (alertEl) alertEl.hidden = false;
        } else if (transientEl) {
          transientEl.hidden = false;
        } else if (alertEl) {
          alertEl.hidden = false;
        }
      }
    } catch (_) {
      card.hidden = false;
      card.removeAttribute("data-pending");
      if (transientEl) transientEl.hidden = false;
      else if (alertEl) alertEl.hidden = false;
    }
  }

  async function revertWorkspacePill(button) {
    const pill = button.closest("[data-workspace-edit-pill]");
    const revertPath = button.getAttribute("data-workspace-revert-path") || "";
    const expectedRev = button.getAttribute("data-workspace-expected-rev") || "";
    if (!pill || !revertPath || pill.hasAttribute("data-pending")) return;
    const conflictEl = $("[data-workspace-revert-conflict]", pill);
    const errorEl = $("[data-workspace-revert-error]", pill);
    if (conflictEl) conflictEl.hidden = true;
    if (errorEl) errorEl.hidden = true;
    pill.setAttribute("data-pending", "");
    try {
      const reply = await postJson(revertPath, {
        expected_rev: expectedRev || null,
      });
      if (
        reply.ok ||
        (reply.status === 409 && reply.json && reply.json.error === "edit_already_reverted")
      ) {
        await refreshStream();
      } else {
        pill.removeAttribute("data-pending");
        if (reply.status === 409 || reply.status === 422 || reply.status === 400) {
          if (conflictEl) conflictEl.hidden = false;
        } else if (errorEl) {
          errorEl.hidden = false;
        }
      }
    } catch (_) {
      pill.removeAttribute("data-pending");
      if (errorEl) errorEl.hidden = false;
    }
  }

  function wirePermissions() {
    document.addEventListener(
      "cancel",
      (event) => {
        if (!(event.target instanceof Element) || !event.target.matches("[data-permissions-dialog]")) {
          return;
        }
        if (event.target.getAttribute("data-permissions-fullscreen") === "true") {
          event.preventDefault();
          setPermissionsFullscreen(event.target, false);
          return;
        }
        const consoleEl = permissionsConsole();
        if (consoleEl && consoleEl.getAttribute("data-permissions-view") === "text") {
          event.preventDefault();
          runWithDirtyTextGuard(consoleEl, async () => {
            exitPermissionsTextMode(consoleEl);
          });
        }
      },
      true,
    );

    document.addEventListener(
      "close",
      (event) => {
        if (
          event.target instanceof Element &&
          event.target.matches("[data-permissions-dialog]")
        ) {
          pendingDiscardContinuation = null;
          textModeBaseline = "";
          $("[data-circles-permissions]")?.removeAttribute("data-tool-open");
          focusComposerMessage();
        }
      },
      true,
    );

    document.addEventListener("click", async (event) => {
      const target = event.target instanceof Element ? event.target : null;
      if (!target) return;

      const revertBtn = target.closest("button[data-workspace-revert]");
      if (revertBtn) {
        event.preventDefault();
        await revertWorkspacePill(revertBtn);
        return;
      }

      const approveOnceBtn = target.closest("button[data-permission-approve-once]");
      if (approveOnceBtn) {
        event.preventDefault();
        await resolveApprovalCard(approveOnceBtn, "once");
        return;
      }

      const approveGrantBtn = target.closest("button[data-permission-approve-grant]");
      if (approveGrantBtn) {
        event.preventDefault();
        await resolveApprovalCard(approveGrantBtn, "grant");
        return;
      }

      const rejectBtn = target.closest("button[data-permission-reject]");
      if (rejectBtn) {
        event.preventDefault();
        await resolveApprovalCard(rejectBtn, "reject");
        return;
      }

      if (target.closest("[data-circles-permissions]")) {
        event.preventDefault();
        const dialog = permissionsDialog();
        const consoleEl = permissionsConsole();
        if (dialog && dialog.open) {
          await runWithDirtyTextGuard(consoleEl, async () => {
            closePermissionsModal();
          });
        } else {
          await openPermissionsModal();
        }
        return;
      }

      if (!modalOpen()) {
        const clickedCard = target.closest("[data-permission-approval-card]");
        if (
          clickedCard &&
          !clickedCard.hidden &&
          !clickedCard.hasAttribute("data-pending") &&
          !isInteractiveApprovalClickTarget(target) &&
          !hasNonEmptySelection()
        ) {
          const approveBtn = $("button[data-permission-approve-once]", clickedCard);
          if (approveBtn && !approveBtn.hidden && !approveBtn.disabled) {
            markApprovalAutoFocused(approveBtn);
            approveBtn.focus({ preventScroll: true, focusVisible: true });
          }
          windowActivationClickArmedId = "";
          windowFocusArmedId = "";
          pendingWindowActivationPointer = false;
          return;
        }

        if (windowActivationClickArmedId || pendingWindowActivationPointer) {
          const restoreId = windowActivationClickArmedId;
          windowActivationClickArmedId = "";
          windowFocusArmedId = "";
          pendingWindowActivationPointer = false;
          if (
            isWindowReadyForApprovalFocus() &&
            !isInteractiveApprovalClickTarget(target) &&
            !hasNonEmptySelection()
          ) {
            const composer = $("[data-composer-message]");
            const active = document.activeElement;
            if (
              (!composer || composer.value.trim() === "") &&
              !isOperatorTypingElsewhere(active, composer)
            ) {
              if (restoreId) {
                const card = $(
                  `[data-stream] [data-permission-approval-card][data-permission-approval-id="${cssEscape(restoreId)}"]`,
                );
                const btn =
                  card && !card.hidden && !card.hasAttribute("data-pending")
                    ? $("button[data-permission-approve-once]", card)
                    : null;
                if (btn && !btn.hidden && !btn.disabled) {
                  btn.focus({ preventScroll: true, focusVisible: true });
                }
              } else {
                focusArrivingApprovalCards(document.body);
              }
            }
          }
        }
      }

      const dialog = permissionsDialog();
      if (!dialog || !dialog.open) return;
      const consoleEl = permissionsConsole();

      if (target === dialog || target.closest("[data-permissions-close]")) {
        event.preventDefault();
        const wasBackdrop = target === dialog;
        await runWithDirtyTextGuard(consoleEl, async () => {
          closePermissionsModal(!wasBackdrop);
          if (wasBackdrop) {
            forwardMeridianBackdropClick(event, "[data-circles-permissions]");
            focusComposerMessage();
          }
        });
        return;
      }

      const fullBtn = target.closest("[data-permissions-fullscreen-toggle]");
      if (fullBtn) {
        event.preventDefault();
        const isFull = dialog.getAttribute("data-permissions-fullscreen") === "true";
        setPermissionsFullscreen(dialog, !isFull);
        return;
      }

      const discardProceedBtn = target.closest("[data-permissions-discard-confirm]");
      if (discardProceedBtn && consoleEl) {
        event.preventDefault();
        const editor = $("[data-permissions-text-editor]", consoleEl);
        if (editor) textModeBaseline = editor.value;
        const cont = pendingDiscardContinuation;
        pendingDiscardContinuation = null;
        setDiscardGuardVisible(consoleEl, false);
        if (cont) await cont();
        else exitPermissionsTextMode(consoleEl);
        return;
      }

      const discardKeepBtn = target.closest("[data-permissions-discard-cancel]");
      if (discardKeepBtn && consoleEl) {
        event.preventDefault();
        pendingDiscardContinuation = null;
        setDiscardGuardVisible(consoleEl, false);
        $("[data-permissions-text-editor]", consoleEl)?.focus();
        return;
      }

      const modeToggleBtn = target.closest("[data-permissions-mode-toggle]");
      if (modeToggleBtn && consoleEl) {
        event.preventDefault();
        const isText = consoleEl.getAttribute("data-permissions-view") === "text";
        if (!isText) {
          enterPermissionsTextMode(consoleEl);
        } else {
          await runWithDirtyTextGuard(consoleEl, async () => {
            exitPermissionsTextMode(consoleEl);
          });
        }
        return;
      }

      const textCancelBtn = target.closest("[data-permissions-text-cancel]");
      if (textCancelBtn && consoleEl) {
        event.preventDefault();
        await runWithDirtyTextGuard(consoleEl, async () => {
          exitPermissionsTextMode(consoleEl);
        });
        return;
      }

      const textSaveBtn = target.closest("[data-permissions-text-save]");
      if (textSaveBtn && consoleEl) {
        event.preventDefault();
        await savePermissionsTextMode(consoleEl);
        return;
      }

      const scopeBtn = target.closest("button[data-permissions-scope]");
      if (scopeBtn && consoleEl) {
        event.preventDefault();
        const nextScope = scopeBtn.getAttribute("data-permissions-scope") || "";
        const currentScope = consoleEl.getAttribute("data-permissions-active-scope") || "";
        const nextAgent =
          scopeBtn.getAttribute("data-permissions-agent") ||
          (nextScope.startsWith("agent:") ? nextScope.slice("agent:".length) : "");
        if (!nextScope || nextScope === currentScope) return;
        await runWithDirtyTextGuard(consoleEl, async () => {
          await Promise.all([
            refreshPermissions({ scope: nextScope, resetScroll: true, clearQuickAdd: true }),
            nextAgent ? switchCosmosToAgent(nextAgent) : Promise.resolve(),
          ]);
        });
        return;
      }

      const addDecisionBtn = target.closest("button[data-permissions-add-decision]");
      if (addDecisionBtn) {
        event.preventDefault();
        const form = addDecisionBtn.closest("[data-permissions-rule-form]");
        const val = addDecisionBtn.getAttribute("data-permissions-add-decision") || "allow";
        if (form) {
          const hiddenInput = $("[data-permissions-input-decision]", form);
          if (hiddenInput) hiddenInput.value = val;
          for (const btn of form.querySelectorAll("button[data-permissions-add-decision]")) {
            const chosen = btn === addDecisionBtn;
            if (chosen) btn.setAttribute("data-chosen", "");
            else btn.removeAttribute("data-chosen");
            btn.setAttribute("aria-pressed", chosen ? "true" : "false");
          }
        }
        return;
      }

      const ruleSetBtn = target.closest("button[data-permissions-rule-set]");
      if (ruleSetBtn && !ruleSetBtn.disabled && consoleEl) {
        event.preventDefault();
        const row = ruleSetBtn.closest("[data-permissions-rule-row]");
        const rulesPath =
          consoleEl.getAttribute("data-permissions-rules-path") || "/api/permissions/rules";
        const activeScope = consoleEl.getAttribute("data-permissions-active-scope") || "";
        const effect = ruleSetBtn.getAttribute("data-permissions-rule-set") || "";
        const matcher = ruleSetBtn.getAttribute("data-permissions-matcher") || "*";
        const ruleId = ruleSetBtn.getAttribute("data-permissions-rule-id") || "";
        if (!row || !activeScope || !effect || !matcher) return;

        const prevDecision =
          $(".permissions__verdict-dot", row)?.getAttribute("data-decision") || "ask";
        if (effect === prevDecision && (ruleId || row.hasAttribute("data-permissions-root"))) {
          return;
        }

        clearPermissionsNotice(consoleEl);
        applyRowDecisionInPlace(row, effect);
        inFlightLocalRuleMutations += 1;
        let reply;
        try {
          reply = await postJson(rulesPath, {
            id: ruleId || null,
            scope: activeScope,
            vector: "shell",
            matcher,
            effect,
          });
        } finally {
          inFlightLocalRuleMutations = Math.max(0, inFlightLocalRuleMutations - 1);
        }

        if (reply && reply.ok) {
          suppressPermissionsSseUntilMs = nowPermissionsMs() + 800;
          if (reply.json && reply.json.rule && typeof reply.json.rule.id === "string") {
            stampRowRuleId(consoleEl, row, reply.json.rule.id);
          }
          await refreshSimulatorResultOnlyIfOpen(consoleEl);
        } else {
          applyRowDecisionInPlace(row, prevDecision);
          const detail =
            reply && reply.json && typeof reply.json.detail === "string"
              ? reply.json.detail
              : "Could not update permission rule.";
          await renderPermissionsNoticeFromServer(consoleEl, detail);
        }
        return;
      }

      const deleteBtn = target.closest("button[data-permissions-rule-delete]");
      if (deleteBtn && consoleEl) {
        event.preventDefault();
        const row = deleteBtn.closest("[data-permissions-rule-row]");
        const rulesPath =
          consoleEl.getAttribute("data-permissions-rules-path") || "/api/permissions/rules";
        const ruleId = deleteBtn.getAttribute("data-permissions-rule-delete") || "";
        if (!row || !ruleId) return;

        clearPermissionsNotice(consoleEl);
        const isRootRow = row.hasAttribute("data-permissions-root");
        const prevDecision =
          $(".permissions__verdict-dot", row)?.getAttribute("data-decision") || "ask";
        const parent = row.parentNode;
        let nextSib = row.nextSibling !== undefined ? row.nextSibling : null;
        if (nextSib === null && parent && Array.isArray(parent.childNodes)) {
          const idx = parent.childNodes.indexOf(row);
          nextSib = idx >= 0 ? parent.childNodes[idx + 1] || null : null;
        }

        if (isRootRow) {
          applyRowDecisionInPlace(row, "ask");
          stampRowRuleId(consoleEl, row, "");
        } else {
          row.remove();
        }

        inFlightLocalRuleMutations += 1;
        let reply;
        try {
          reply = await sendJson("DELETE", `${rulesPath}/${encodeURIComponent(ruleId)}`);
        } finally {
          inFlightLocalRuleMutations = Math.max(0, inFlightLocalRuleMutations - 1);
        }

        if (reply && (reply.ok || reply.status === 404)) {
          suppressPermissionsSseUntilMs = nowPermissionsMs() + 800;
          await refreshSimulatorResultOnlyIfOpen(consoleEl);
        } else {
          if (isRootRow) {
            applyRowDecisionInPlace(row, prevDecision);
            stampRowRuleId(consoleEl, row, ruleId);
          } else if (parent && typeof parent.insertBefore === "function") {
            parent.insertBefore(row, nextSib);
          }
          const detail =
            reply && reply.json && typeof reply.json.detail === "string"
              ? reply.json.detail
              : "Could not delete permission rule.";
          await renderPermissionsNoticeFromServer(consoleEl, detail);
        }
      }
    });

    document.addEventListener("submit", async (event) => {
      if (!(event.target instanceof HTMLFormElement)) return;

      if (event.target.matches("[data-permissions-sim-form]")) {
        event.preventDefault();
        const form = event.target;
        const simInput = ($("[data-permissions-sim-input]", form)?.value || "").trim();
        await refreshPermissions({ simInput });
        return;
      }

      if (event.target.matches("[data-permissions-rule-form]")) {
        event.preventDefault();
        await submitQuickAddRules(event.target);
      }
    });

    document.addEventListener("input", (event) => {
      if (event.isComposing) return;
      const target = event.target instanceof Element ? event.target : null;
      if (!target) return;
      if (target.matches("[data-permission-approval-args]")) {
        onApprovalArgsChanged(target);
        return;
      }
      if (target.matches("[data-permissions-input-matcher]")) {
        syncQuickAddInputState(permissionsConsole());
        return;
      }
      if (target.matches("[data-permissions-text-editor]")) {
        const consoleEl = permissionsConsole();
        if (consoleEl && !isTextEditorDirty(consoleEl)) {
          pendingDiscardContinuation = null;
          setDiscardGuardVisible(consoleEl, false);
        }
      }
    });

    document.addEventListener("compositionend", (event) => {
      const target = event.target instanceof Element ? event.target : null;
      if (!target) return;
      if (target.matches("[data-permission-approval-args]")) {
        onApprovalArgsChanged(target);
        return;
      }
      if (target.matches("[data-permissions-input-matcher]")) {
        syncQuickAddInputState(permissionsConsole());
      }
    });

    document.addEventListener("keydown", onApprovalArgsKeydown);
    document.addEventListener("keydown", onPermissionsConsoleKeydown);

    // Cards arrive with every stream refresh: take the keyboard and size each one as it lands.
    if (typeof MutationObserver === "function" && document.body) {
      new MutationObserver((records) => {
        for (const record of records) {
          for (const node of record.addedNodes) {
            if (node.nodeType !== 1) continue;
            focusArrivingApprovalCards(node);
            if (node.matches("[data-permission-approval-args]")) fitApprovalArgs(node);
            else fitAllApprovalArgs(node);
          }
        }
      }).observe(document.body, { childList: true, subtree: true });
    }
    windowFocusedForApprovals = isWindowReadyForApprovalFocus();
    focusArrivingApprovalCards(document.body);
    document.addEventListener("pointerdown", (event) => {
      if (event.button !== undefined && event.button !== 0) return;
      if (!windowFocusedForApprovals) {
        pendingWindowActivationPointer = true;
        return;
      }
      if (windowFocusArmedId && nowPermissionsMs() - lastWindowFocusStampMs <= 200) {
        windowActivationClickArmedId = windowFocusArmedId;
        windowFocusArmedId = "";
      } else {
        windowFocusArmedId = "";
      }
    });
    document.addEventListener("visibilitychange", () => {
      windowFocusedForApprovals = isWindowReadyForApprovalFocus();
      if (!document.hidden) focusArrivingApprovalCards(document.body);
    });
    window.addEventListener("blur", () => {
      windowFocusedForApprovals = false;
      windowFocusArmedId = "";
      windowActivationClickArmedId = "";
      pendingWindowActivationPointer = false;
    });
    window.addEventListener("focus", () => {
      windowFocusedForApprovals = true;
      lastWindowFocusStampMs = nowPermissionsMs();
      const active = document.activeElement;
      const alreadyArmedCard =
        active instanceof Element && active.matches("button[data-permission-approve-once]")
          ? active.closest("[data-permission-approval-card]")
          : null;
      const alreadyArmedId = alreadyArmedCard
        ? alreadyArmedCard.getAttribute("data-permission-approval-id") || ""
        : "";
      if (alreadyArmedId) autoFocusedApprovals.add(alreadyArmedId);
      const armed = alreadyArmedId || focusArrivingApprovalCards(document.body);
      if (armed) {
        if (pendingWindowActivationPointer) {
          windowActivationClickArmedId = armed;
          pendingWindowActivationPointer = false;
        } else {
          windowFocusArmedId = armed;
        }
      }
    });

    if (!approvalArgsSizeNatively) {
      let refitFrame = 0;
      window.addEventListener("resize", () => {
        if (refitFrame) return;
        refitFrame = requestAnimationFrame(() => {
          refitFrame = 0;
          fitAllApprovalArgs();
        });
      });
      fitAllApprovalArgs();
    }

    onEvent("permissions.updated", async () => {
      const dialog = permissionsDialog();
      const consoleEl = permissionsConsole();
      if (
        dialog &&
        dialog.open &&
        consoleEl &&
        inFlightLocalRuleMutations === 0 &&
        nowPermissionsMs() >= suppressPermissionsSseUntilMs
      ) {
        const inTextMode = consoleEl.getAttribute("data-permissions-view") === "text";
        const simInput = $("[data-permissions-sim-input]", dialog);
        const ruleInput = $("[data-permissions-input-matcher]", dialog);
        const stagingMultiline = Boolean(ruleInput && (ruleInput.value || "").includes("\n"));
        const typing =
          Boolean(simInput && document.activeElement === simInput) ||
          Boolean(ruleInput && document.activeElement === ruleInput);
        if (!inTextMode && !stagingMultiline && !typing) {
          await refreshPermissions({ background: true });
        }
      }
      if (streamRegion()) {
        await refreshStream();
      }
    });
  }
