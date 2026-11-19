
  /* ---- diff: full-screen workspace diff viewer modal & workspace jump ---- */

  function diffDialog() {
    return $("[data-diff-dialog]");
  }

  function diffConsole() {
    return $("[data-diff-console]");
  }

  function preferredDiffView() {
    if (typeof window.matchMedia === "function" && window.matchMedia("(min-width: 960px)").matches) {
      return "split";
    }
    return "unified";
  }

  function applyDiffConsoleState(consoleEl, viewMode, contextMode, wrapOn) {
    if (!consoleEl) return;
    const view = viewMode === "unified" ? "unified" : "split";
    const context = contextMode === "full" ? "full" : "hunks";
    const wrap = wrapOn !== false;
    consoleEl.setAttribute("data-diff-view", view);
    consoleEl.setAttribute("data-diff-context", context);
    consoleEl.setAttribute("data-diff-wrap", wrap ? "true" : "false");
    for (const btn of $$("button[data-diff-view-btn]", consoleEl)) {
      const target = btn.getAttribute("data-diff-view-btn") || "";
      btn.setAttribute("aria-pressed", target === view ? "true" : "false");
    }
    $("[data-diff-context-toggle]", consoleEl)?.setAttribute(
      "aria-pressed",
      context === "full" ? "true" : "false",
    );
    $("[data-diff-wrap-toggle]", consoleEl)?.setAttribute("aria-pressed", wrap ? "true" : "false");
  }

  function setDiffFullscreen(dialog, enabled) {
    if (!dialog) return;
    const next = Boolean(enabled);
    dialog.setAttribute("data-diff-fullscreen", next ? "true" : "false");
    $("[data-diff-fullscreen-toggle]", dialog)?.setAttribute("aria-pressed", next ? "true" : "false");
  }

  async function refreshDiffModal(agentId, entryId, preserveState = false) {
    const dialog = diffDialog();
    const consoleEl = diffConsole();
    if (!dialog || !consoleEl || !agentId || !entryId) return false;
    const uiPath = dialog.getAttribute("data-diff-ui-path") || "/ui/diff";
    const prevView = preserveState
      ? consoleEl.getAttribute("data-diff-view") || preferredDiffView()
      : preferredDiffView();
    const prevContext = preserveState
      ? consoleEl.getAttribute("data-diff-context") || "hunks"
      : "hunks";
    const prevWrap = preserveState ? consoleEl.getAttribute("data-diff-wrap") !== "false" : true;

    const params = new URLSearchParams();
    params.set("agent", agentId);
    params.set("entry", entryId);

    consoleEl.setAttribute("data-pending", "");
    try {
      const frag = await getHtml(`${uiPath}?${params}`);
      const next = $("[data-diff-console]", frag);
      if (!next) {
        consoleEl.removeAttribute("data-pending");
        return false;
      }
      copyAttributes(next, consoleEl);
      consoleEl.replaceChildren(...Array.from(next.childNodes));
      consoleEl.removeAttribute("data-pending");
      applyDiffConsoleState(consoleEl, prevView, prevContext, prevWrap);
      const isFull = dialog.getAttribute("data-diff-fullscreen") === "true";
      $("[data-diff-fullscreen-toggle]", consoleEl)?.setAttribute(
        "aria-pressed",
        isFull ? "true" : "false",
      );
      return true;
    } catch (failure) {
      consoleEl.removeAttribute("data-pending");
      console.warn("krewos:", failure);
      return false;
    }
  }

  async function openDiffModal(agentId, entryId) {
    const dialog = diffDialog();
    const consoleEl = diffConsole();
    if (!dialog || !consoleEl || !agentId || !entryId) return;
    closeCreateMenu();
    closeOtherConsoles("[data-diff-dialog]");
    setDiffFullscreen(dialog, false);
    if (!dialog.open) {
      if (typeof dialog.showModal === "function") dialog.showModal();
      else dialog.setAttribute("open", "");
    }
    await refreshDiffModal(agentId, entryId, false);
  }

  function closeDiffModal(moveFocus = true) {
    const dialog = diffDialog();
    if (!dialog || !dialog.open) return;
    setDiffFullscreen(dialog, false);
    if (typeof dialog.close === "function") dialog.close();
    else dialog.removeAttribute("open");
    if (moveFocus) focusComposerMessage();
  }

  async function revertFromDiffModal(button) {
    const consoleEl = diffConsole();
    const revertPath = button.getAttribute("data-workspace-revert-path") || "";
    const expectedRev = button.getAttribute("data-workspace-expected-rev") || "";
    const agentId = consoleEl?.getAttribute("data-diff-agent-id") || "";
    const entryId = consoleEl?.getAttribute("data-diff-entry-id") || "";
    if (!consoleEl || !revertPath || consoleEl.hasAttribute("data-pending")) return;
    const conflictEl = $("[data-diff-revert-conflict]", consoleEl);
    const errorEl = $("[data-diff-revert-error]", consoleEl);
    if (conflictEl) conflictEl.hidden = true;
    if (errorEl) errorEl.hidden = true;
    consoleEl.setAttribute("data-pending", "");
    try {
      const reply = await postJson(revertPath, {
        expected_rev: expectedRev || null,
      });
      if (
        reply.ok ||
        (reply.status === 409 && reply.json && reply.json.error === "edit_already_reverted")
      ) {
        await Promise.all([
          refreshStream(),
          agentId && entryId ? refreshDiffModal(agentId, entryId, true) : Promise.resolve(),
        ]);
      } else {
        consoleEl.removeAttribute("data-pending");
        if (reply.status === 409 || reply.status === 422 || reply.status === 400) {
          if (conflictEl) conflictEl.hidden = false;
        } else if (errorEl) {
          errorEl.hidden = false;
        }
      }
    } catch (_) {
      consoleEl.removeAttribute("data-pending");
      if (errorEl) errorEl.hidden = false;
    }
  }

  function wireDiff() {
    document.addEventListener(
      "cancel",
      (event) => {
        if (!(event.target instanceof Element) || !event.target.matches("[data-diff-dialog]")) {
          return;
        }
        if (event.target.getAttribute("data-diff-fullscreen") === "true") {
          event.preventDefault();
          setDiffFullscreen(event.target, false);
        }
      },
      true,
    );

    document.addEventListener(
      "close",
      (event) => {
        if (event.target instanceof Element && event.target.matches("[data-diff-dialog]")) {
          setDiffFullscreen(event.target, false);
          focusComposerMessage();
        }
      },
      true,
    );

    document.addEventListener("click", async (event) => {
      const target = event.target instanceof Element ? event.target : null;
      if (!target) return;

      const openModalBtn = target.closest("button[data-diff-open-modal]");
      if (openModalBtn) {
        event.preventDefault();
        const agentId = openModalBtn.getAttribute("data-diff-modal-agent") || "";
        const entryId = openModalBtn.getAttribute("data-diff-modal-entry") || "";
        await openDiffModal(agentId, entryId);
        return;
      }

      const openWorkspaceBtn = target.closest("button[data-diff-open-workspace]");
      if (openWorkspaceBtn) {
        event.preventDefault();
        const agent = openWorkspaceBtn.getAttribute("data-diff-workspace-agent") || "";
        const dir = openWorkspaceBtn.getAttribute("data-diff-workspace-dir") || "";
        const file = openWorkspaceBtn.getAttribute("data-diff-workspace-file") || "";
        closeDiffModal(false);
        if (typeof openWorkspaceModal === "function") {
          await openWorkspaceModal({ agent, dir, file });
        }
        return;
      }

      const dialog = diffDialog();
      if (!dialog || !dialog.open) return;
      const consoleEl = diffConsole();

      if (target === dialog || target.closest("[data-diff-close]")) {
        event.preventDefault();
        closeDiffModal(true);
        return;
      }

      if (target.closest("[data-diff-fullscreen-toggle]")) {
        event.preventDefault();
        setDiffFullscreen(dialog, dialog.getAttribute("data-diff-fullscreen") !== "true");
        return;
      }

      const viewBtn = target.closest("button[data-diff-view-btn]");
      if (viewBtn && consoleEl) {
        event.preventDefault();
        const nextView = viewBtn.getAttribute("data-diff-view-btn") || "split";
        applyDiffConsoleState(
          consoleEl,
          nextView,
          consoleEl.getAttribute("data-diff-context") || "hunks",
          consoleEl.getAttribute("data-diff-wrap") !== "false",
        );
        return;
      }

      if (target.closest("button[data-diff-context-toggle]") && consoleEl) {
        event.preventDefault();
        const nextContext =
          consoleEl.getAttribute("data-diff-context") === "full" ? "hunks" : "full";
        applyDiffConsoleState(
          consoleEl,
          consoleEl.getAttribute("data-diff-view") || "split",
          nextContext,
          consoleEl.getAttribute("data-diff-wrap") !== "false",
        );
        return;
      }

      if (target.closest("button[data-diff-wrap-toggle]") && consoleEl) {
        event.preventDefault();
        const nextWrap = consoleEl.getAttribute("data-diff-wrap") === "false";
        applyDiffConsoleState(
          consoleEl,
          consoleEl.getAttribute("data-diff-view") || "split",
          consoleEl.getAttribute("data-diff-context") || "hunks",
          nextWrap,
        );
        return;
      }

      const gapBtn = target.closest("button.diff-gap__trigger");
      if (gapBtn && consoleEl) {
        event.preventDefault();
        const gapVal = gapBtn.getAttribute("value") || "";
        for (const trigger of $$("button.diff-gap__trigger", consoleEl)) {
          if ((trigger.getAttribute("value") || "") === gapVal) {
            trigger.closest("tbody.diff-gap")?.classList.add("is-expanded");
          }
        }
        return;
      }

      const modalRevertBtn = target.closest("button[data-diff-modal-revert]");
      if (modalRevertBtn) {
        event.preventDefault();
        await revertFromDiffModal(modalRevertBtn);
      }
    });
  }
