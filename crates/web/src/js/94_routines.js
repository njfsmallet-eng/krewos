
  /* ---- routines: orbital cadence console (two-pane Obsidian Glass Console) ---- */

  function routinesDialog() {
    return $("[data-routines-dialog]");
  }

  function routinesConsole() {
    return $("[data-routines-console]");
  }

  async function refreshRoutines(opts = {}) {
    const dialog = routinesDialog();
    const consoleEl = routinesConsole();
    if (!dialog || !consoleEl) return false;
    const uiPath = dialog.getAttribute("data-routines-ui-path") || "/ui/routines";
    const filter =
      opts.filter !== undefined
        ? opts.filter
        : consoleEl.getAttribute("data-routines-filter") || "";
    const selected =
      opts.selected !== undefined
        ? opts.selected
        : consoleEl.getAttribute("data-routines-selected") || "";
    const notice = opts.notice || "";

    const params = new URLSearchParams();
    if (filter) params.set("filter", filter);
    if (selected) params.set("routine", selected);
    if (notice) params.set("notice", notice);

    consoleEl.setAttribute("data-pending", "");
    try {
      const frag = await getHtml(`${uiPath}?${params}`);
      const next = $("[data-routines-console]", frag);
      if (!next) {
        consoleEl.removeAttribute("data-pending");
        return false;
      }
      copyAttributes(next, consoleEl);
      consoleEl.replaceChildren(...Array.from(next.childNodes));
      const isFull = dialog.getAttribute("data-routines-fullscreen") === "true";
      $("[data-routines-fullscreen-toggle]", consoleEl)?.setAttribute(
        "aria-pressed",
        isFull ? "true" : "false",
      );
      syncMeridianToolStations();
      return true;
    } catch (failure) {
      consoleEl.removeAttribute("data-pending");
      console.warn("krewos:", failure);
      return false;
    }
  }

  function setRoutinesFullscreen(dialog, expanded) {
    if (!dialog) return;
    dialog.setAttribute("data-routines-fullscreen", expanded ? "true" : "false");
    const btn = $("[data-routines-fullscreen-toggle]", dialog);
    if (btn) btn.setAttribute("aria-pressed", expanded ? "true" : "false");
    if (typeof syncOrbitPause === "function") syncOrbitPause();
    else if (!expanded) followOrbit();
  }

  async function openRoutinesModal(opts = {}) {
    const dialog = routinesDialog();
    const consoleEl = routinesConsole();
    if (!dialog || !consoleEl) return;
    closeCreateMenu();
    closeOtherConsoles("[data-routines-dialog]");
    const viewKind = cosmosData("data-view");
    const viewId = cosmosData("data-view-id");
    const firstAgent =
      $(".routines__filter-pill[data-routines-agent]", consoleEl)?.getAttribute(
        "data-routines-agent",
      ) || "";
    const currentFilter = consoleEl.getAttribute("data-routines-filter") || "";
    const currentAgent = currentFilter.startsWith("agent:")
      ? currentFilter.slice("agent:".length)
      : "";
    const preferredAgent =
      opts.agent || (viewKind === "intimate" && viewId ? viewId : firstAgent || currentAgent);
    const preferredFilter = preferredAgent ? `agent:${preferredAgent}` : currentFilter;
    const switchingAgent = preferredFilter !== currentFilter;

    if (!dialog.open) {
      if (typeof dialog.showModal === "function") dialog.showModal();
      else dialog.setAttribute("open", "");
    }
    $("[data-circles-routines]")?.setAttribute("data-tool-open", "");
    await Promise.all([
      refreshRoutines({
        filter: preferredFilter,
        selected: switchingAgent ? "" : undefined,
      }),
      switchCosmosToAgent(preferredAgent),
    ]);
  }

  function closeRoutinesModal(moveFocus = true) {
    const dialog = routinesDialog();
    if (!dialog || !dialog.open) return;
    if (typeof dialog.close === "function") dialog.close();
    else dialog.removeAttribute("open");
    $("[data-circles-routines]")?.removeAttribute("data-tool-open");
    if (moveFocus) focusComposerMessage();
  }

  function askRoutineDelete(row, asking) {
    const ask = $("[data-routines-delete-ask]", row);
    const confirm = $("[data-routines-delete-confirm]", row);
    if (ask) ask.hidden = asking;
    if (confirm) confirm.hidden = !asking;
    const focusTarget = asking ? $("[data-routines-delete-keep]", row) : ask;
    if (focusTarget) focusTarget.focus();
  }

  function openRoutineForm(dialog, prefill) {
    const inspector = $("[data-routines-inspector]", dialog);
    const form = $("[data-routines-form]", dialog);
    if (!form) return;
    if (inspector) inspector.hidden = true;
    form.hidden = false;

    const idInput = $("[data-routines-form-id]", form);
    const titleInput = $("[data-routines-input-title]", form);
    const skillInput = $("[data-routines-input-skill]", form);
    const kindSelect = $("[data-routines-input-schedule-kind]", form);
    const exprInput = $("[data-routines-input-schedule-expr]", form);
    const promptInput = $("[data-routines-input-prompt]", form);

    if (idInput) idInput.value = prefill.id || "";
    if (titleInput) titleInput.value = prefill.title || "";
    if (skillInput) skillInput.value = prefill.skill || "";
    if (kindSelect) kindSelect.value = prefill.scheduleKind || "daily";
    if (exprInput) exprInput.value = prefill.scheduleExpr || "09:00";
    if (promptInput) promptInput.value = prefill.prompt || "";
    if (titleInput) titleInput.focus();
  }

  function closeRoutineForm(dialog) {
    const inspector = $("[data-routines-inspector]", dialog);
    const form = $("[data-routines-form]", dialog);
    if (form) {
      form.reset();
      form.hidden = true;
    }
    if (inspector) inspector.hidden = false;
  }

  function wireRoutines() {
    document.addEventListener(
      "cancel",
      (event) => {
        if (
          event.target instanceof Element &&
          event.target.matches('[data-routines-dialog][data-routines-fullscreen="true"]')
        ) {
          event.preventDefault();
          setRoutinesFullscreen(event.target, false);
        }
      },
      true,
    );

    document.addEventListener(
      "close",
      (event) => {
        if (event.target instanceof Element && event.target.matches("[data-routines-dialog]")) {
          $("[data-circles-routines]")?.removeAttribute("data-tool-open");
          focusComposerMessage();
        }
      },
      true,
    );

    document.addEventListener("click", async (event) => {
      const target = event.target instanceof Element ? event.target : null;
      if (!target) return;

      if (target.closest("[data-circles-routines]")) {
        event.preventDefault();
        const dialog = routinesDialog();
        if (dialog && dialog.open) closeRoutinesModal();
        else await openRoutinesModal();
        return;
      }

      const liveToolPill = target.closest(".utterance--live .utterance__tool-name");
      if (liveToolPill) {
        const toolText = (liveToolPill.textContent || "").trim();
        if (
          liveToolPill.getAttribute("data-tool-console") === "routines" ||
          toolText.startsWith("routine_")
        ) {
          const article = liveToolPill.closest("article[data-assistant-agent-id]");
          const agent = article ? article.getAttribute("data-assistant-agent-id") || "" : "";
          event.preventDefault();
          await openRoutinesModal({ agent });
          return;
        }
      }

      const dialog = routinesDialog();
      if (!dialog || !dialog.open) return;

      if (target === dialog || target.closest("[data-routines-close]")) {
        event.preventDefault();
        const wasBackdrop = target === dialog;
        closeRoutinesModal(!wasBackdrop);
        if (wasBackdrop) {
          forwardMeridianBackdropClick(event, "[data-circles-routines]");
          focusComposerMessage();
        }
        return;
      }

      const fullBtn = target.closest("[data-routines-fullscreen-toggle]");
      if (fullBtn) {
        event.preventDefault();
        const isFull = dialog.getAttribute("data-routines-fullscreen") === "true";
        setRoutinesFullscreen(dialog, !isFull);
        return;
      }

      const filterBtn = target.closest("button[data-routines-filter]");
      if (filterBtn) {
        event.preventDefault();
        const nextFilter = filterBtn.getAttribute("data-routines-filter") || "";
        const nextAgent =
          filterBtn.getAttribute("data-routines-agent") ||
          (nextFilter.startsWith("agent:") ? nextFilter.slice("agent:".length) : "");
        await Promise.all([
          refreshRoutines({ filter: nextFilter, selected: "" }),
          switchCosmosToAgent(nextAgent),
        ]);
        return;
      }

      const selectBtn = target.closest("button[data-routines-select]");
      if (selectBtn) {
        event.preventDefault();
        const routineId = selectBtn.getAttribute("data-routines-select") || "";
        await refreshRoutines({ selected: routineId });
        return;
      }

      const editBtn = target.closest("[data-routines-edit]");
      if (editBtn) {
        event.preventDefault();
        openRoutineForm(dialog, {
          id: editBtn.getAttribute("data-routines-edit") || "",
          title: editBtn.getAttribute("data-routine-title") || "",
          skill: editBtn.getAttribute("data-routine-skill") || "",
          scheduleKind: editBtn.getAttribute("data-routine-schedule-kind") || "daily",
          scheduleExpr: editBtn.getAttribute("data-routine-schedule-expr") || "09:00",
          prompt: editBtn.getAttribute("data-routine-prompt") || "",
        });
        return;
      }

      const cancelBtn = target.closest("[data-routines-form-cancel]");
      if (cancelBtn) {
        event.preventDefault();
        closeRoutineForm(dialog);
        return;
      }

      const presetBtn = target.closest("[data-routines-preset-kind]");
      if (presetBtn) {
        event.preventDefault();
        const form = $("[data-routines-form]", dialog);
        if (!form) return;
        const kindSelect = $("[data-routines-input-schedule-kind]", form);
        const exprInput = $("[data-routines-input-schedule-expr]", form);
        const nextKind = presetBtn.getAttribute("data-routines-preset-kind") || "daily";
        const nextExpr = presetBtn.getAttribute("data-routines-preset-expr") || "09:00";
        if (kindSelect) kindSelect.value = nextKind;
        if (exprInput) {
          exprInput.value = nextExpr;
          exprInput.focus();
        }
        return;
      }

      const runBtn = target.closest("button[data-routines-run]");
      if (runBtn) {
        event.preventDefault();
        const consoleEl = routinesConsole();
        const apiPath = consoleEl?.getAttribute("data-routines-api-path") || "/api/routines";
        const routineId = runBtn.getAttribute("data-routines-run") || "";
        if (!routineId) return;
        const reply = await postJson(`${apiPath}/${encodeURIComponent(routineId)}/run`, {});
        const notice =
          !reply.ok && reply.json && typeof reply.json.detail === "string"
            ? reply.json.detail
            : "";
        await refreshRoutines({ selected: routineId, notice });
        return;
      }

      const toggleBtn = target.closest("button[data-routines-toggle]");
      if (toggleBtn) {
        event.preventDefault();
        const consoleEl = routinesConsole();
        const apiPath = consoleEl?.getAttribute("data-routines-api-path") || "/api/routines";
        const routineId = toggleBtn.getAttribute("data-routines-toggle") || "";
        if (!routineId) return;
        const reply = await postJson(`${apiPath}/${encodeURIComponent(routineId)}/toggle`, {});
        const notice =
          !reply.ok && reply.json && typeof reply.json.detail === "string"
            ? reply.json.detail
            : "";
        await refreshRoutines({ selected: routineId, notice });
        return;
      }

      const deleteAskBtn = target.closest("[data-routines-delete-ask]");
      if (deleteAskBtn) {
        event.preventDefault();
        const row = deleteAskBtn.closest("[data-routines-row]");
        if (row) askRoutineDelete(row, true);
        return;
      }

      const deleteKeepBtn = target.closest("[data-routines-delete-keep]");
      if (deleteKeepBtn) {
        event.preventDefault();
        const row = deleteKeepBtn.closest("[data-routines-row]");
        if (row) askRoutineDelete(row, false);
        return;
      }

      const deleteYesBtn = target.closest("button[data-routines-delete-yes]");
      if (deleteYesBtn) {
        event.preventDefault();
        const consoleEl = routinesConsole();
        const apiPath = consoleEl?.getAttribute("data-routines-api-path") || "/api/routines";
        const routineId = deleteYesBtn.getAttribute("data-routines-delete-yes") || "";
        if (!routineId) return;
        const reply = await sendJson("DELETE", `${apiPath}/${encodeURIComponent(routineId)}`);
        const currentSelected = consoleEl?.getAttribute("data-routines-selected") || "";
        const nextSelected = currentSelected === routineId ? "" : currentSelected;
        const notice =
          !reply.ok && reply.json && typeof reply.json.detail === "string"
            ? reply.json.detail
            : "";
        await refreshRoutines({ selected: nextSelected, notice });
      }
    });

    document.addEventListener("submit", async (event) => {
      const form =
        event.target instanceof HTMLFormElement && event.target.matches("[data-routines-form]")
          ? event.target
          : null;
      if (!form) return;
      event.preventDefault();
      const consoleEl = routinesConsole();
      if (!consoleEl) return;
      const apiPath = consoleEl.getAttribute("data-routines-api-path") || "/api/routines";

      const routineId = $("[data-routines-form-id]", form)?.value.trim() || "";
      if (!routineId) return;
      const title = $("[data-routines-input-title]", form)?.value.trim() || "";
      const skillRaw = $("[data-routines-input-skill]", form)?.value.trim() || "";
      const skillClean = skillRaw.replace(/^\/+/, "").trim();
      const scheduleKind = $("[data-routines-input-schedule-kind]", form)?.value.trim() || "daily";
      const scheduleExpr = $("[data-routines-input-schedule-expr]", form)?.value.trim() || "";
      const prompt = $("[data-routines-input-prompt]", form)?.value.trim() || "";

      const payload = {
        title,
        prompt,
        skill_id: skillClean || null,
        clear_skill_id: !skillClean,
        schedule_kind: scheduleKind,
        schedule_expr: scheduleExpr,
      };

      const reply = await sendJson(
        "PATCH",
        `${apiPath}/${encodeURIComponent(routineId)}`,
        payload,
      );

      if (reply.ok) {
        const savedId =
          reply.json && typeof reply.json.id === "string" ? reply.json.id : routineId;
        await refreshRoutines({ selected: savedId, notice: "" });
      } else {
        const notice =
          reply.json && typeof reply.json.detail === "string"
            ? reply.json.detail
            : "Could not save routine.";
        await refreshRoutines({ selected: routineId, notice });
      }
    });

    onEvent("routine.updated", (event) => {
      const dialog = routinesDialog();
      if (!dialog) return;
      if (dialog.open) {
        const form = $("[data-routines-form]", dialog);
        if (form && !form.hidden) return;
      }
      const selected =
        dialog.open && event && typeof event.routine_id === "string"
          ? event.routine_id
          : undefined;
      refreshRoutines({ selected });
    });
  }

