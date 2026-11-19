
  /* ---- diff: workspace diff cards 2-step revert, overflow detection, full-screen modal & workspace jump ---- */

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

  function syncInlineDiffOverflow(detailsEl) {
    if (!detailsEl || !detailsEl.open) return;
    const body = $(".workspace-edit-pill__body", detailsEl);
    const scroll = $(".workspace-edit-pill__scroll", detailsEl);
    if (!body || !scroll) return;
    body.classList.toggle("is-overflowing", scroll.scrollHeight > scroll.clientHeight + 2);
  }

  function syncAllOpenInlineDiffs() {
    for (const openDetails of $$("[data-workspace-edit-details][open]")) {
      syncInlineDiffOverflow(openDetails);
    }
  }

  function disarmInlineReverts(exceptPill = null) {
    for (const bar of $$("[data-workspace-revert-confirm]:not([hidden])")) {
      const pill = bar.closest("[data-workspace-edit-pill]");
      if (exceptPill && pill === exceptPill) continue;
      bar.hidden = true;
      $("[data-workspace-revert-ask]", pill || bar.parentElement)?.setAttribute(
        "aria-expanded",
        "false",
      );
    }
  }

  function armInlineRevert(pill, armed, restoreAskFocus = false) {
    if (!pill) return;
    const ask = $("[data-workspace-revert-ask]", pill);
    const bar = $("[data-workspace-revert-confirm]", pill);
    if (!bar) return;
    if (armed) {
      disarmInlineReverts(pill);
      armModalRevert(diffConsole(), false);
      bar.hidden = false;
      ask?.setAttribute("aria-expanded", "true");
      $("[data-workspace-revert-cancel]", bar)?.focus({ preventScroll: true });
    } else {
      bar.hidden = true;
      ask?.setAttribute("aria-expanded", "false");
      if (restoreAskFocus) ask?.focus({ preventScroll: true });
    }
  }

  function armModalRevert(consoleEl, armed, restoreAskFocus = false) {
    if (!consoleEl) return;
    const ask = $("[data-diff-revert-ask]", consoleEl);
    const bar = $("[data-diff-revert-confirm]", consoleEl);
    if (!bar) return;
    if (armed) {
      disarmInlineReverts();
      bar.hidden = false;
      ask?.setAttribute("aria-expanded", "true");
      $("[data-diff-revert-cancel]", bar)?.focus({ preventScroll: true });
    } else {
      bar.hidden = true;
      ask?.setAttribute("aria-expanded", "false");
      if (restoreAskFocus) ask?.focus({ preventScroll: true });
    }
  }

  function applyDiffConsoleState(consoleEl, viewMode) {
    if (!consoleEl) return;
    const view = viewMode === "unified" ? "unified" : "split";
    consoleEl.setAttribute("data-diff-view", view);
    for (const btn of $$("button[data-diff-view-btn]", consoleEl)) {
      const target = btn.getAttribute("data-diff-view-btn") || "";
      btn.setAttribute("aria-pressed", target === view ? "true" : "false");
    }
  }

  function setDiffFullscreen(dialog, enabled) {
    if (!dialog) return;
    const next = Boolean(enabled);
    dialog.setAttribute("data-diff-fullscreen", next ? "true" : "false");
    $("[data-diff-fullscreen-toggle]", dialog)?.setAttribute("aria-pressed", next ? "true" : "false");
    if (typeof syncOrbitPause === "function") syncOrbitPause();
    else if (!next) followOrbit();
  }

  async function refreshDiffModal(agentId, entryId, preserveState = false) {
    const dialog = diffDialog();
    const consoleEl = diffConsole();
    if (!dialog || !consoleEl || !agentId || !entryId) return false;
    const uiPath = dialog.getAttribute("data-diff-ui-path") || "/ui/diff";
    const prevView = preserveState
      ? consoleEl.getAttribute("data-diff-view") || preferredDiffView()
      : preferredDiffView();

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
      applyDiffConsoleState(consoleEl, prevView);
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
    disarmInlineReverts();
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
    armModalRevert(diffConsole(), false);
    setDiffFullscreen(dialog, false);
    if (typeof dialog.close === "function") dialog.close();
    else dialog.removeAttribute("open");
    if (moveFocus) focusComposerMessage();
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
    armInlineRevert(pill, false);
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
    armModalRevert(consoleEl, false);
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
      "toggle",
      (event) => {
        if (
          event.target instanceof Element &&
          event.target.matches("[data-workspace-edit-details]")
        ) {
          syncInlineDiffOverflow(event.target);
        }
      },
      true,
    );

    window.addEventListener("resize", () => {
      syncAllOpenInlineDiffs();
    });

    document.addEventListener("keydown", (event) => {
      if (event.key !== "Escape") return;
      const dialog = diffDialog();
      if (dialog && dialog.open) {
        const consoleEl = diffConsole();
        const modalBar = consoleEl ? $("[data-diff-revert-confirm]:not([hidden])", consoleEl) : null;
        if (modalBar) {
          event.preventDefault();
          event.stopPropagation();
          armModalRevert(consoleEl, false, true);
        }
        return;
      }
      const openInline = $("[data-workspace-revert-confirm]:not([hidden])");
      if (openInline) {
        event.preventDefault();
        armInlineRevert(openInline.closest("[data-workspace-edit-pill]"), false, true);
      }
    });

    document.addEventListener(
      "cancel",
      (event) => {
        if (!(event.target instanceof Element) || !event.target.matches("[data-diff-dialog]")) {
          return;
        }
        const consoleEl = diffConsole();
        const modalBar = consoleEl ? $("[data-diff-revert-confirm]:not([hidden])", consoleEl) : null;
        if (modalBar) {
          event.preventDefault();
          armModalRevert(consoleEl, false, true);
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
          armModalRevert(diffConsole(), false);
          setDiffFullscreen(event.target, false);
          focusComposerMessage();
        }
      },
      true,
    );

    document.addEventListener("click", async (event) => {
      const target = event.target instanceof Element ? event.target : null;
      if (!target) return;

      const revertAskBtn = target.closest("button[data-workspace-revert-ask]");
      if (revertAskBtn) {
        event.preventDefault();
        const pill = revertAskBtn.closest("[data-workspace-edit-pill]");
        const isArmed = revertAskBtn.getAttribute("aria-expanded") === "true";
        armInlineRevert(pill, !isArmed, isArmed);
        return;
      }

      const revertCancelBtn = target.closest("button[data-workspace-revert-cancel]");
      if (revertCancelBtn) {
        event.preventDefault();
        armInlineRevert(revertCancelBtn.closest("[data-workspace-edit-pill]"), false, true);
        return;
      }

      const revertConfirmBtn = target.closest("button[data-workspace-revert]");
      if (revertConfirmBtn) {
        event.preventDefault();
        await revertWorkspacePill(revertConfirmBtn);
        return;
      }

      // Clicking outside an armed inline card disarms its confirmation bar; clicking inside
      // the same card (e.g. unfolding <summary> to inspect the diff) keeps it armed.
      disarmInlineReverts(target.closest("[data-workspace-edit-pill]"));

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
        disarmInlineReverts();
        closeDiffModal(false);
        if (typeof openWorkspaceModal === "function") {
          await openWorkspaceModal({ agent, dir, file });
        }
        return;
      }

      const dialog = diffDialog();
      if (!dialog || !dialog.open) return;
      const consoleEl = diffConsole();

      const modalRevertAskBtn = target.closest("button[data-diff-revert-ask]");
      if (modalRevertAskBtn && consoleEl) {
        event.preventDefault();
        const isArmed = modalRevertAskBtn.getAttribute("aria-expanded") === "true";
        armModalRevert(consoleEl, !isArmed, isArmed);
        return;
      }

      const modalRevertCancelBtn = target.closest("button[data-diff-revert-cancel]");
      if (modalRevertCancelBtn && consoleEl) {
        event.preventDefault();
        armModalRevert(consoleEl, false, true);
        return;
      }

      const modalRevertBtn = target.closest("button[data-diff-modal-revert]");
      if (modalRevertBtn) {
        event.preventDefault();
        await revertFromDiffModal(modalRevertBtn);
        return;
      }

      if (consoleEl && !target.closest("[data-diff-revert-confirm]")) {
        armModalRevert(consoleEl, false);
      }

      if (target === dialog || target.closest("[data-diff-close]")) {
        event.preventDefault();
        const wasBackdrop = target === dialog;
        closeDiffModal(!wasBackdrop);
        if (wasBackdrop) {
          if (typeof forwardMeridianBackdropClick === "function") {
            forwardMeridianBackdropClick(event, "");
          }
          focusComposerMessage();
        }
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
        applyDiffConsoleState(consoleEl, nextView);
      }
    });
  }
