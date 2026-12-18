
  /* ---- circles: form a circle, create menu, inline rename/delete — all without a reload ---- */

  const LEGACY_CIRCLE_ORDER_KEY = "krewos.circle-order.v1";
  let pendingScrollCircleId = null;
  let circleSnapTimer = 0;

  function snapCircleRowIntoView(list, targetRow) {
    if (!list || !targetRow) return;
    const rows = $$("[data-circle-row]", list);
    const idx = rows.indexOf(targetRow);
    if (idx < 0 || rows.length === 0) return;
    const firstRect = rows[0].getBoundingClientRect();
    const rowHeight = firstRect && firstRect.height > 0 ? firstRect.height : 0;
    if (!(rowHeight > 0)) return;
    const listRect = list.getBoundingClientRect();
    const visibleRows = Math.max(1, Math.round((listRect.height || rowHeight) / rowHeight));
    const firstVisibleIdx = Math.round(list.scrollTop / rowHeight);
    const lastVisibleIdx = firstVisibleIdx + visibleRows - 1;
    if (idx < firstVisibleIdx) {
      list.scrollTop = idx * rowHeight;
    } else if (idx > lastVisibleIdx) {
      list.scrollTop = Math.max(0, (idx - visibleRows + 1) * rowHeight);
    }
  }

  /** Quantize the Meridian circle list height to a whole number of rows and snap its scroll offset. */
  function syncCirclesMagnet() {
    const list = $("[data-circles-list]");
    if (!list || !list.style || typeof list.style.removeProperty !== "function") return;
    const rows = $$("[data-circle-row]", list);
    if (rows.length === 0) {
      list.style.removeProperty("max-height");
      return;
    }
    const firstRect = rows[0].getBoundingClientRect();
    const rowHeight = firstRect && firstRect.height > 0 ? firstRect.height : 0;
    if (!(rowHeight > 0)) {
      list.style.removeProperty("max-height");
      return;
    }
    const prevScrollTop = list.scrollTop;
    list.style.removeProperty("max-height");
    const rawAvailable = list.getBoundingClientRect().height;
    const fitRows = Math.floor((rawAvailable + 1) / rowHeight);
    if (fitRows >= rows.length) {
      list.scrollTop = 0;
      return;
    }
    const visibleRows = Math.max(1, fitRows);
    const quantizedHeight = visibleRows * rowHeight;
    list.style.maxHeight = `${quantizedHeight.toFixed(2)}px`;
    const maxScrollTop = Math.max(0, (rows.length - visibleRows) * rowHeight);
    const clamped = Math.min(maxScrollTop, Math.max(0, prevScrollTop));
    list.scrollTop = Math.round(clamped / rowHeight) * rowHeight;
  }

  /** Quantize the circle list height and keep the freshly renamed or active circle in view. */
  function syncCirclesList() {
    const list = $("[data-circles-list]");
    if (!list) {
      pendingScrollCircleId = null;
      return;
    }
    syncCirclesMagnet();
    const renamedId = pendingScrollCircleId;
    pendingScrollCircleId = null;
    if (renamedId) {
      const renamedRow = circleRowOf(renamedId);
      if (
        renamedRow &&
        (renamedRow.parentElement === list ||
          (typeof list.contains === "function" && list.contains(renamedRow)))
      ) {
        snapCircleRowIntoView(list, renamedRow);
        return;
      }
    }
    const active = $("[data-circle-link][aria-current=\"page\"]", list);
    const activeRow = active ? active.closest("[data-circle-row]") : null;
    if (activeRow) {
      snapCircleRowIntoView(list, activeRow);
    }
  }

  function clearLegacyCircleOrder() {
    try {
      window.localStorage.removeItem(LEGACY_CIRCLE_ORDER_KEY);
    } catch (_) {
      // Storage can be unavailable in restricted contexts.
    }
  }

  function clearCircleFormError(form) {
    if (!form) return;
    for (const alert of $$("[data-circle-form-error]", form)) {
      alert.hidden = true;
    }
  }

  function showCircleFormError(form, reply, members) {
    clearCircleFormError(form);
    const detail =
      reply && reply.json && typeof reply.json.detail === "string"
        ? reply.json.detail.toLowerCase()
        : "";
    const memberCountInvalid =
      Array.isArray(members) && (members.length < 2 || members.length > 6);
    let kind = "rejected";
    if (memberCountInvalid || detail.includes("member")) {
      kind = "members";
    } else if (detail.includes("title")) {
      kind = "title";
    }
    const alert =
      $(`[data-circle-form-error="${kind}"]`, form) ||
      $("[data-circle-form-error=\"rejected\"]", form);
    if (alert) {
      alert.hidden = false;
      if (typeof alert.scrollIntoView === "function") {
        alert.scrollIntoView({ block: "nearest" });
      }
    }
    return kind;
  }

  async function formCircle(form) {
    if (form.dataset.circleSubmitting) return;
    for (const sunInput of $$("input[name=\"members\"][data-sun-member]", form)) {
      sunInput.checked = true;
    }
    const input = $("[data-circle-create-input]", form);
    const title = input ? input.value.trim() : "";
    const members = new FormData(form).getAll("members").map(String);
    clearCircleFormError(form);
    form.dataset.circleSubmitting = "true";
    form.setAttribute("aria-busy", "true");
    const reply = await postJson(form.getAttribute("data-group-create-post-path") || "", {
      kind: "group",
      title,
      members,
    });
    form.removeAttribute("aria-busy");
    delete form.dataset.circleSubmitting;
    const id = reply.ok && reply.json ? reply.json.id : null;
    if (typeof id === "string") {
      const dialog = form.closest("dialog");
      if (dialog && dialog.open && typeof dialog.close === "function") {
        try {
          dialog.close();
        } catch (_) {}
      }
      orreryView()?.previewCircle(null);
      orreryView()?.previewCouncil(null);
      orreryView()?.lightCircle(null, false);
      await navigate(`/?circle=${encodeURIComponent(id)}`, "push");
      return;
    }
    const kind = showCircleFormError(form, reply, members);
    if (input) {
      if (kind === "title" || kind === "rejected") {
        input.setAttribute("aria-invalid", "true");
        input.focus();
      } else {
        input.removeAttribute("aria-invalid");
      }
    }
    form.setAttribute("aria-invalid", "true");
  }

  function closeCreateMenu() {
    const details = $("[data-circles-create][open]");
    if (details) details.open = false;
  }

  const MERIDIAN_TOOL_STORAGE_KEY = "krewos.lastToolPanel";
  const MERIDIAN_TOOL_LABELS = {
    browser: "Browser",
    workspace: "Explorer",
    permissions: "Permissions",
    routines: "Routines",
    terminal: "Terminal",
    vault: "Vault",
  };

  function isMeridianToolPanel(panel) {
    return typeof panel === "string" && Object.prototype.hasOwnProperty.call(MERIDIAN_TOOL_LABELS, panel);
  }

  function isMacPlatform() {
    try {
      const platform =
        (typeof navigator !== "undefined" &&
          ((navigator.userAgentData && navigator.userAgentData.platform) ||
            navigator.platform ||
            navigator.userAgent)) ||
        "";
      return /mac/i.test(String(platform));
    } catch (_) {
      return false;
    }
  }

  function loadRememberedMeridianToolPanel() {
    try {
      if (typeof sessionStorage !== "undefined") {
        const saved = sessionStorage.getItem(MERIDIAN_TOOL_STORAGE_KEY);
        if (isMeridianToolPanel(saved)) return saved;
      }
    } catch (_) {
      // Private browsing / restricted storage: stay in memory.
    }
    return "terminal";
  }

  let lastMeridianToolPanel = "terminal";

  function syncMeridianShortcutCue() {
    const openPanel = activeToolPanelName();
    const targetPanel = isMeridianToolPanel(openPanel)
      ? openPanel
      : isMeridianToolPanel(lastMeridianToolPanel)
        ? lastMeridianToolPanel
        : "terminal";
    const isMac = isMacPlatform();
    const keyLabel = isMac ? "⌘J" : "Ctrl+J";
    const toolsGroup = $("[data-circles-tools]");
    if (toolsGroup) {
      toolsGroup.setAttribute("data-meridian-shortcut-os", isMac ? "mac" : "default");
    }
    for (const station of $$("[data-meridian-tool]")) {
      const tool = station.getAttribute("data-meridian-tool") || "";
      if (tool === targetPanel) {
        station.setAttribute("data-tool-shortcut-target", "");
        station.setAttribute("aria-keyshortcuts", "Control+J Meta+J");
        const toolName = MERIDIAN_TOOL_LABELS[tool] || "Panel";
        station.setAttribute("title", `Toggle ${toolName} / Chat (${keyLabel})`);
      } else {
        station.removeAttribute("data-tool-shortcut-target");
        station.removeAttribute("aria-keyshortcuts");
        station.removeAttribute("title");
      }
    }
  }

  function rememberMeridianToolPanel(panel) {
    if (!isMeridianToolPanel(panel)) return;
    lastMeridianToolPanel = panel;
    try {
      if (typeof sessionStorage !== "undefined") {
        sessionStorage.setItem(MERIDIAN_TOOL_STORAGE_KEY, panel);
      }
    } catch (_) {
      // Ignore restricted sessionStorage errors.
    }
    syncMeridianShortcutCue();
  }

  function activeToolPanelName() {
    const panels = [
      ["browser", "[data-browser-dialog]"],
      ["workspace", "[data-workspace-dialog]"],
      ["permissions", "[data-permissions-dialog]"],
      ["routines", "[data-routines-dialog]"],
      ["terminal", "[data-terminal-dialog]"],
      ["vault", "[data-vault-dialog]"],
      ["diff", "[data-diff-dialog]"],
    ];
    for (const [name, selector] of panels) {
      const dlg = $(selector);
      if (dlg && dlg.open) return name;
    }
    return null;
  }

  async function toggleMeridianToolPanel() {
    if (cosmosData("data-crew-empty") === "true") return;
    const genesisDialog = $("[data-genesis-dialog]");
    const genesisModalOpen = Boolean(
      genesisDialog &&
      genesisDialog.open &&
      typeof genesisDialog.matches === "function" &&
      genesisDialog.matches(":modal"),
    );
    if (genesisModalOpen || $("[data-agent-edit-dialog]")?.open) return;

    const openPanel = activeToolPanelName();
    if (openPanel) {
      if (openPanel !== "diff") rememberMeridianToolPanel(openPanel);
      if (openPanel === "browser" && typeof closeBrowserModal === "function") {
        closeBrowserModal(true);
      } else if (openPanel === "workspace" && typeof closeWorkspaceModal === "function") {
        closeWorkspaceModal(true);
      } else if (openPanel === "permissions") {
        if (typeof requestClosePermissionsModal === "function") {
          await requestClosePermissionsModal(true);
        } else if (typeof closePermissionsModal === "function") {
          closePermissionsModal(true);
        }
      } else if (openPanel === "routines" && typeof closeRoutinesModal === "function") {
        closeRoutinesModal(true);
      } else if (openPanel === "vault" && typeof closeVaultModal === "function") {
        closeVaultModal(true);
      } else if (openPanel === "terminal" && typeof closeTerminalModal === "function") {
        closeTerminalModal(true);
      } else if (openPanel === "diff" && typeof closeDiffModal === "function") {
        closeDiffModal(true);
      }
      return;
    }

    const target = lastMeridianToolPanel || "terminal";
    if (target === "browser" && typeof openBrowserModal === "function") {
      await openBrowserModal();
    } else if (target === "workspace" && typeof openWorkspaceModal === "function") {
      await openWorkspaceModal();
    } else if (target === "permissions" && typeof openPermissionsModal === "function") {
      await openPermissionsModal();
    } else if (target === "routines" && typeof openRoutinesModal === "function") {
      await openRoutinesModal();
    } else if (target === "vault" && typeof openVaultModal === "function") {
      await openVaultModal();
    } else if (typeof openTerminalModal === "function") {
      await openTerminalModal({});
    }
  }

  function closeOtherConsoles(exceptSelector) {
    clearMeridianBackdropHover();
    if (exceptSelector !== "[data-workspace-dialog]" && typeof closeWorkspaceModal === "function") {
      closeWorkspaceModal(false);
    }
    if (exceptSelector !== "[data-browser-dialog]" && typeof closeBrowserModal === "function") {
      closeBrowserModal(false);
    }
    if (exceptSelector !== "[data-routines-dialog]" && typeof closeRoutinesModal === "function") {
      closeRoutinesModal(false);
    }
    if (exceptSelector !== "[data-vault-dialog]" && typeof closeVaultModal === "function") {
      closeVaultModal(false);
    }
    if (exceptSelector !== "[data-terminal-dialog]" && typeof closeTerminalModal === "function") {
      closeTerminalModal(false);
    }
    if (
      exceptSelector !== "[data-permissions-dialog]" &&
      typeof closePermissionsModal === "function"
    ) {
      closePermissionsModal(false);
    }
    if (exceptSelector !== "[data-diff-dialog]" && typeof closeDiffModal === "function") {
      closeDiffModal(false);
    }
    if (exceptSelector !== "[data-genesis-dialog]" && cosmosData("data-crew-empty") !== "true") {
      const gen = $("[data-genesis-dialog]");
      if (gen && gen.open && typeof gen.matches === "function" && gen.matches(":modal")) {
        gen.close();
      }
    }
    if (exceptSelector !== "[data-agent-edit-dialog]") {
      const reshape = $("[data-agent-edit-dialog]");
      if (reshape && reshape.open && typeof reshape.close === "function") {
        reshape.close();
      }
    }
    if (exceptSelector !== "[data-circle-dialog]") {
      const ritual =
        typeof document.getElementById === "function" ? document.getElementById("circle-form") : null;
      if (ritual && ritual.open) {
        cancelCircleRitual(ritual, false);
      }
    }
    if (exceptSelector !== "[data-circle-rename-dialog]") {
      for (const openForm of $$("[data-circle-rename-form]:not([hidden])")) {
        const openRow = openForm.closest("[data-circle-row]");
        if (openRow) cancelCircleRename(openRow, false);
      }
    }
  }

  function pointInRect(x, y, rect) {
    return (
      Boolean(rect) &&
      rect.width > 0 &&
      rect.height > 0 &&
      x >= rect.left &&
      x <= rect.right &&
      y >= rect.top &&
      y <= rect.bottom
    );
  }

  let meridianBackdropDirty = false;

  function clearMeridianBackdropHover() {
    if (!meridianBackdropDirty) return;
    meridianBackdropDirty = false;
    for (const el of $$("[data-meridian-hover]")) {
      el.removeAttribute("data-meridian-hover");
    }
    for (const dlg of $$("dialog[data-meridian-pointer]")) {
      dlg.removeAttribute("data-meridian-pointer");
    }
  }

  function meridianTargetAtPoint(clientX, clientY) {
    const nav = $("[data-circles]");
    if (!nav) return null;
    const navRect = nav.getBoundingClientRect();
    if (!pointInRect(clientX, clientY, navRect)) return null;

    const list = $("[data-circles-list]", nav);
    if (list && pointInRect(clientX, clientY, list.getBoundingClientRect())) {
      for (const row of $$("[data-circle-row]", list)) {
        if (!pointInRect(clientX, clientY, row.getBoundingClientRect())) continue;
        const station = $("a.meridian__station:not([hidden])", row);
        if (!station) return null;
        const icon = $(".circles__icon:not([hidden])", row);
        const overIcon = Boolean(icon && pointInRect(clientX, clientY, icon.getBoundingClientRect()));
        return { station, row, icon: overIcon ? icon : null };
      }
    }

    for (const station of $$(".meridian__station:not(.circles__rename-form)", nav)) {
      if (list && list.contains(station)) continue;
      if (
        station.hidden ||
        station.closest("[hidden]") ||
        station.closest("details:not([open]) > :not(summary)")
      ) {
        continue;
      }
      if (pointInRect(clientX, clientY, station.getBoundingClientRect())) {
        return { station, row: null, icon: null };
      }
    }
    return null;
  }

  function syncMeridianBackdropHover(event) {
    if (
      !event ||
      event.target?.tagName !== "DIALOG" ||
      typeof event.clientX !== "number" ||
      typeof event.clientY !== "number" ||
      (typeof event.buttons === "number" && event.buttons !== 0) ||
      (typeof isDialogPointerDragging === "function" && isDialogPointerDragging())
    ) {
      clearMeridianBackdropHover();
      return;
    }
    let modal = null;
    try {
      modal = document.querySelector("dialog.genesis__dialog:modal");
    } catch (_) {
      modal = null;
    }
    if (
      !modal ||
      event.target !== modal ||
      pointInRect(event.clientX, event.clientY, modal.getBoundingClientRect())
    ) {
      clearMeridianBackdropHover();
      return;
    }
    const hit = meridianTargetAtPoint(event.clientX, event.clientY);
    if (!hit) {
      clearMeridianBackdropHover();
      return;
    }
    meridianBackdropDirty = true;
    for (const el of $$("[data-meridian-hover]")) {
      if (el !== hit.station && el !== hit.row && el !== hit.icon) {
        el.removeAttribute("data-meridian-hover");
      }
    }
    if (hit.station) hit.station.setAttribute("data-meridian-hover", "");
    if (hit.row) hit.row.setAttribute("data-meridian-hover", "");
    if (hit.icon) hit.icon.setAttribute("data-meridian-hover", "");
    modal.setAttribute("data-meridian-pointer", "");
  }

  /**
   * When a `<dialog>` opened via `showModal()` is closed by clicking its top-layer backdrop over
   * the Meridian, immediately activate the Meridian station underneath the pointer in one click.
   */
  function forwardMeridianBackdropClick(event, closedStationAttr) {
    if (
      !event ||
      typeof event.clientX !== "number" ||
      typeof event.clientY !== "number" ||
      typeof document.elementFromPoint !== "function"
    ) {
      clearMeridianBackdropHover();
      return false;
    }
    const hit = document.elementFromPoint(event.clientX, event.clientY);
    clearMeridianBackdropHover();
    if (!(hit instanceof Element)) return false;
    const stationSelector =
      "[data-circles] a, [data-circles] button, [data-circles] summary, [data-circles] input, [data-circles] label";
    const station = hit.closest(stationSelector);
    if (!station) return false;
    if (typeof dialogBackdropPressPoint === "function") {
      const press = dialogBackdropPressPoint(event);
      if (press) {
        const downHit = document.elementFromPoint(press.x, press.y);
        const downStation = downHit instanceof Element ? downHit.closest(stationSelector) : null;
        if (downStation !== station) return false;
      }
    }
    if (closedStationAttr && station.closest(closedStationAttr)) {
      return true;
    }
    if (typeof station.click === "function") {
      station.click();
      return true;
    }
    return false;
  }

  /** Sync seed orbit moons, active council slots, the name field's automatic placeholder, and the 3D Council Conjunction with checked members in `scope`. */
  function syncSeedMoons(scope) {
    const names = [];
    const chosenIds = [];
    for (const input of $$("input[name=\"members\"]", scope)) {
      if (input.hasAttribute("data-sun-member")) {
        input.checked = true;
      }
      for (const moon of $$(`[data-moon-of="${cssEscape(input.value)}"]`, scope)) {
        moon.toggleAttribute("data-chosen", input.checked);
      }
      for (const slot of $$(`[data-circle-slot="${cssEscape(input.value)}"]`, scope)) {
        slot.toggleAttribute("data-chosen", input.checked);
        slot.hidden = !input.checked;
      }
      if (input.checked) {
        chosenIds.push(input.value);
        const label = input.closest("label");
        const insc = label ? $("[data-inscription]", label) : null;
        const name = insc ? insc.getAttribute("data-inscription") : null;
        if (name) names.push(name);
      }
    }
    const countEl = $("[data-circle-count]", scope);
    if (countEl) {
      countEl.setAttribute("data-circle-count", `${chosenIds.length} / 6`);
    }
    const summaryEl = $("[data-circle-summary]", scope);
    if (summaryEl) {
      const summaryText =
        names.length > 0
          ? `${names.join(" · ")} · ${chosenIds.length} / 6`
          : `${chosenIds.length} / 6`;
      summaryEl.setAttribute("data-circle-summary", summaryText);
    }
    const nameInput = $("[data-circle-rename-input], [data-circle-create-input]", scope);
    if (nameInput) {
      nameInput.placeholder = names.length >= 2 ? names.join(" · ") : "Circle name";
    }
    const ritual = typeof scope.closest === "function" ? scope.closest("#circle-form") : null;
    const renameForm =
      typeof scope.closest === "function" ? scope.closest("[data-circle-rename-form]") : null;
    const isOpen = Boolean((ritual && ritual.open) || (renameForm && !renameForm.hidden));
    if (isOpen) {
      orreryView()?.previewCircle(chosenIds);
      orreryView()?.previewCouncil(chosenIds);
    } else {
      orreryView()?.previewCircle(null);
      orreryView()?.previewCouncil(null);
    }
    followOrbit();
  }

  /** Two-step circle dissolution: first press reveals the question and focuses "Keep". */
  function askCircleDelete(row, asking, moveFocus = true) {
    const ask = $("[data-circle-delete]", row);
    const confirm = $("[data-circle-delete-confirm]", row);
    if (ask) ask.hidden = asking;
    if (confirm) confirm.hidden = !asking;
    if (moveFocus) {
      const focus = asking ? $("[data-circle-delete-keep]", row) : ask;
      if (focus) focus.focus();
    }
  }

  function openCircleRename(row) {
    for (const openForm of $$("[data-circle-rename-form]:not([hidden])")) {
      const openRow = openForm.closest("[data-circle-row]");
      if (openRow && openRow !== row) cancelCircleRename(openRow, false);
    }
    closeOtherConsoles("[data-circle-rename-dialog]");
    const link = $("[data-circle-link]", row);
    const form = $("[data-circle-rename-form]", row);
    const input = $("[data-circle-rename-input]", row);
    const dialog = $("[data-circle-rename-dialog]", row);
    if (!link || !form || !input) return;
    form.reset();
    askCircleDelete(row, false, false);
    clearCircleFormError(form);
    input.removeAttribute("aria-invalid");
    form.removeAttribute("aria-invalid");
    link.setAttribute("data-tool-open", "");
    form.hidden = false;
    if (dialog) {
      if (typeof dialog.showModal === "function") {
        try {
          if (dialog.open && typeof dialog.close === "function") dialog.close();
          dialog.showModal();
        } catch (_) {
          dialog.setAttribute("open", "");
        }
      } else {
        dialog.setAttribute("open", "");
      }
    }
    syncSeedMoons(form);
    syncCirclesMagnet();
    if (typeof row.scrollIntoView === "function") {
      row.scrollIntoView({ block: "nearest" });
    }
    input.focus();
    input.select();
  }

  function closeCircleRename(row) {
    const link = $("[data-circle-link]", row);
    const form = $("[data-circle-rename-form]", row);
    const dialog = $("[data-circle-rename-dialog]", row);
    askCircleDelete(row, false, false);
    if (dialog) {
      try {
        if (dialog.open && typeof dialog.close === "function") dialog.close();
      } catch (_) {}
      dialog.removeAttribute("open");
    }
    if (link) {
      link.hidden = false;
      link.removeAttribute("data-tool-open");
    }
    for (const icon of $$(".circles__icon", row)) icon.hidden = false;
    if (form) form.hidden = true;
    syncCirclesMagnet();
    if (row) snapCircleRowIntoView($("[data-circles-list]"), row);
    orreryView()?.previewCircle(null);
    orreryView()?.previewCouncil(null);
    orreryView()?.lightCircle(null, false);
  }

  /** Escape or cross: restore the name and member picks, and fold the drawer. */
  function cancelCircleRename(row, moveFocus = true) {
    const link = $("[data-circle-link]", row);
    const form = $("[data-circle-rename-form]", row);
    const input = $("[data-circle-rename-input]", row);
    closeCircleRename(row);
    if (form) {
      form.reset();
      syncSeedMoons(form);
      clearCircleFormError(form);
      form.removeAttribute("aria-invalid");
    }
    if (input) input.removeAttribute("aria-invalid");
    if (moveFocus && !focusComposerMessage() && link) link.focus();
    orreryView()?.lightCircle(null, false);
  }

  function circleRowOf(id) {
    return $(`[data-circle-row][data-circle-id="${cssEscape(id)}"]`);
  }

  async function submitCircleRename(row) {
    if (row.dataset.circleSubmitting) return;
    const link = $("[data-circle-link]", row);
    const form = $("[data-circle-rename-form]", row);
    const input = $("[data-circle-rename-input]", row);
    if (!link || !form || !input) return;
    const title = input.value.trim();
    const boxes = $$("input[name=\"members\"]", form);
    for (const box of boxes) {
      if (box.hasAttribute("data-sun-member")) box.checked = true;
    }
    const members = boxes.filter((box) => box.checked).map((box) => box.value);
    const defaultMembers = boxes.filter((box) => box.defaultChecked).map((box) => box.value);
    const membersUnchanged =
      members.length === defaultMembers.length &&
      members.every((id, index) => id === defaultMembers[index]);
    if (title === input.defaultValue.trim() && membersUnchanged) {
      closeCircleRename(row);
      focusComposerMessage();
      return;
    }
    clearCircleFormError(form);
    row.dataset.circleSubmitting = "true";
    row.setAttribute("aria-busy", "true");
    const reply = await sendJson("PATCH", row.getAttribute("data-circle-thread-path") || "", {
      title,
      members,
    });
    row.removeAttribute("aria-busy");
    delete row.dataset.circleSubmitting;
    if (reply.ok) {
      const renamedId = row.getAttribute("data-circle-id") || null;
      closeCircleRename(row);
      pendingScrollCircleId = renamedId;
      await refreshView();
      if (pendingScrollCircleId === renamedId) pendingScrollCircleId = null;
      return;
    }
    // Refused (too few/many members, too long, forbidden words…): keep what was chosen so it can be fixed.
    const kind = showCircleFormError(form, reply, members);
    if (kind === "title" || kind === "rejected") {
      input.setAttribute("aria-invalid", "true");
      input.focus();
    } else {
      input.removeAttribute("aria-invalid");
    }
    form.setAttribute("aria-invalid", "true");
  }

  async function deleteCircle(row) {
    const link = $("[data-circle-link]", row);
    const current = Boolean(link) && link.getAttribute("aria-current") === "page";
    const path = row.getAttribute("data-circle-thread-path") || "";
    row.dataset.circleSubmitting = "true";
    const reply = await sendJson("DELETE", path);
    delete row.dataset.circleSubmitting;
    if (!reply.ok) return;
    const circleId = row.getAttribute("data-circle-id") || "";
    if (circleId && typeof clearComposerDraftForCircle === "function") {
      clearComposerDraftForCircle(circleId);
    }
    closeCircleRename(row);
    if (current) await navigate("/", "push");
    else await refreshView();
  }

  // Another tab renamed or deleted a circle: re-read the view, or leave a circle that is gone.
  // The tab that sent the PATCH / DELETE re-reads on its own reply, so it skips its echo.
  onEvent("thread.updated", (event) => {
    if (typeof event.id !== "string") return;
    const row = circleRowOf(event.id);
    if (!row || row.dataset.circleSubmitting) return;
    // Never fold a name being typed here.
    if ($("[data-circle-rename-form]:not([hidden])")) return;
    refreshView();
  });
  onEvent("thread.deleted", (event) => {
    if (typeof event.id !== "string") return;
    if (typeof clearComposerDraftForCircle === "function") {
      clearComposerDraftForCircle(event.id);
    }
    const row = circleRowOf(event.id);
    if (row && row.dataset.circleSubmitting) return;
    if (new URLSearchParams(viewSearch()).get("circle") === event.id) navigate("/", "push");
    else if (row) refreshView();
  });

  const activeAgentTools = new Map();
  const seenAgentPresence = new Set();

  function agentSigilHue(agentId) {
    const star = starOf(agentId);
    if (!star) return "";
    const match = /--sigil-hue:\s*(\d+)/.exec(star.getAttribute("style") || "");
    return match ? match[1] : "";
  }

  function setMeridianToolStation(station, state, hue) {
    if (!station) return;
    if (state) station.setAttribute("data-tool-state", state);
    else station.removeAttribute("data-tool-state");
    if (state && hue) station.setAttribute("style", `--sigil-hue: ${hue};`);
    else station.removeAttribute("style");
  }

  function isWorkspaceToolName(name) {
    return (
      name === "list_files" ||
      name === "search_files" ||
      name === "read_file" ||
      name === "write_file" ||
      name === "edit_file" ||
      name === "lsp"
    );
  }

  function isTerminalToolName(name) {
    return name === "terminal" || name === "shell_exec";
  }

  function isBrowserToolName(name) {
    return name.startsWith("browser_") && name !== "browser_tabs";
  }

  function activeIntimateAgentId() {
    return typeof cosmosData === "function" && cosmosData("data-view") === "intimate"
      ? cosmosData("data-view-id") || ""
      : "";
  }

  function domAgentListHas(el, attr, agentId) {
    if (!el || !agentId) return false;
    const raw = el.getAttribute(attr) || "";
    return raw ? raw.split(/\s+/).includes(agentId) : false;
  }

  function hydrateVisibleAgentTools() {
    activeAgentTools.clear();
    for (const star of $$("[data-constellation] [data-agent-id]")) {
      const agentId = star.getAttribute("data-agent-id") || "";
      if (agentId) seenAgentPresence.add(agentId);
    }
    const toolsGroup = $("[data-circles-tools]");
    const raw = toolsGroup ? toolsGroup.getAttribute("data-active-agent-tools") || "" : "";
    if (!raw) return;
    try {
      const parsed = JSON.parse(raw);
      if (!parsed || typeof parsed !== "object") return;
      for (const [agentId, toolName] of Object.entries(parsed)) {
        if (typeof toolName === "string" && toolName.trim()) {
          seenAgentPresence.add(agentId);
          activeAgentTools.set(agentId, {
            name: toolName.trim(),
            hue: agentSigilHue(agentId),
          });
        }
      }
    } catch (_) {}
  }

  function syncConsoleAgentPills(agentId, toolName) {
    const escaped = cssEscape(agentId);
    const wsLit = Boolean(toolName && isWorkspaceToolName(toolName));
    for (const pill of $$(`.workspace__agent-pill[data-workspace-agent="${escaped}"]`)) {
      pill.toggleAttribute("data-lit", wsLit);
    }
    const brLit = Boolean(toolName && isBrowserToolName(toolName));
    for (const pill of $$(`.browser__agent-pill[data-browser-agent="${escaped}"]`)) {
      pill.toggleAttribute("data-lit", brLit);
    }
  }

  function syncMeridianToolStations() {
    for (const agentId of seenAgentPresence) {
      const active = activeAgentTools.get(agentId);
      syncConsoleAgentPills(agentId, active ? active.name : "");
    }

    const focusedAgentId = activeIntimateAgentId();
    if (!focusedAgentId) {
      setMeridianToolStation($("[data-circles-workspace]"), "", "");
      setMeridianToolStation($("[data-circles-terminal]"), "", "");
      setMeridianToolStation($("[data-circles-browser]"), "", "");
      setMeridianToolStation($("[data-circles-routines]"), "", "");
      setMeridianToolStation($("[data-circles-vault]"), "", "");
      setMeridianToolStation($("[data-circles-permissions]"), "", "");
      syncMeridianShortcutCue();
      return;
    }

    const active = activeAgentTools.get(focusedAgentId);
    const toolName = active ? active.name : "";
    const hue = agentSigilHue(focusedAgentId);

    setMeridianToolStation(
      $("[data-circles-workspace]"),
      isWorkspaceToolName(toolName) ? "busy" : "",
      hue,
    );
    setMeridianToolStation(
      $("[data-circles-terminal]"),
      isTerminalToolName(toolName) ? "busy" : "",
      hue,
    );
    setMeridianToolStation(
      $("[data-circles-browser]"),
      isBrowserToolName(toolName) ? "busy" : "",
      hue,
    );

    const routinesBusy =
      toolName.startsWith("routine_") ||
      domAgentListHas($("[data-routines-console]"), "data-routines-running-agents", focusedAgentId);
    setMeridianToolStation($("[data-circles-routines]"), routinesBusy ? "busy" : "", hue);

    const vaultBusy =
      toolName === "request_secret" ||
      domAgentListHas($("[data-vault-console]"), "data-vault-pending-agents", focusedAgentId);
    setMeridianToolStation($("[data-circles-vault]"), vaultBusy ? "busy" : "", hue);

    setMeridianToolStation($("[data-circles-permissions]"), "", "");
    syncMeridianShortcutCue();
  }

  onEvent("presence.changed", (event) => {
    if (!event || typeof event.agent_id !== "string") return;
    seenAgentPresence.add(event.agent_id);
    const name = typeof event.tool_name === "string" ? event.tool_name.trim() : "";
    if (name) {
      activeAgentTools.set(event.agent_id, {
        name,
        hue: agentSigilHue(event.agent_id),
      });
    } else {
      activeAgentTools.delete(event.agent_id);
    }
    syncMeridianToolStations();
  });

  /** A picked member's moon rises on the seed orbit (server-rendered, only toggled). */
  function riseMoon(input) {
    const form = input.closest("[data-group-create-form], [data-circle-rename-form]");
    if (!form) return;
    clearCircleFormError(form);
    form.removeAttribute("aria-invalid");
    const nameInput = $("[data-circle-rename-input], [data-circle-create-input]", form);
    if (nameInput) nameInput.removeAttribute("aria-invalid");
    syncSeedMoons(form);
  }

  /** Open the circle creation console modal and sync the 3D Council Conjunction. */
  function openCircleRitual(ritual) {
    if (!ritual) return;
    closeOtherConsoles("[data-circle-dialog]");
    ritual.open = true;
    $("[data-circles-create] > summary")?.setAttribute("data-tool-open", "");
    const dialog = $("[data-circle-dialog]", ritual);
    if (dialog) {
      if (typeof dialog.showModal === "function") {
        try {
          if (dialog.open && typeof dialog.close === "function") dialog.close();
          dialog.showModal();
        } catch (_) {
          dialog.setAttribute("open", "");
        }
      } else {
        dialog.setAttribute("open", "");
      }
    }
    const close = $("[data-circle-form-close]", ritual);
    if (close) close.hidden = false;
    const form = $("[data-group-create-form]", ritual);
    if (form) {
      form.reset();
      syncSeedMoons(form);
      clearCircleFormError(form);
      form.removeAttribute("aria-invalid");
    }
    syncCirclesMagnet();
    if (typeof ritual.scrollIntoView === "function") {
      ritual.scrollIntoView({ block: "nearest" });
    }
    const nameInput = $("[data-circle-create-input]", ritual);
    if (nameInput) {
      nameInput.removeAttribute("aria-invalid");
      nameInput.focus();
      nameInput.select();
    }
  }

  /** Fold the circle ritual and forget its picks; focus returns to the nova. */
  function cancelCircleRitual(ritual, moveFocus = true) {
    const form = $("[data-group-create-form]", ritual);
    const input = $("[data-circle-create-input]", ritual);
    const dialog = $("[data-circle-dialog]", ritual);
    if (dialog) {
      try {
        if (dialog.open && typeof dialog.close === "function") dialog.close();
      } catch (_) {}
      dialog.setAttribute("open", "");
    }
    ritual.open = false;
    $("[data-circles-create] > summary")?.removeAttribute("data-tool-open");
    if (form) {
      form.reset();
      syncSeedMoons(form);
      clearCircleFormError(form);
      form.removeAttribute("aria-invalid");
      form.removeAttribute("aria-busy");
      delete form.dataset.circleSubmitting;
    }
    if (input) input.removeAttribute("aria-invalid");
    orreryView()?.previewCircle(null);
    orreryView()?.previewCouncil(null);
    if (moveFocus && !focusComposerMessage()) {
      const nova = $("[data-circles-create] summary");
      if (nova) nova.focus();
    }
  }

  function wireCircles() {
    lastMeridianToolPanel = loadRememberedMeridianToolPanel();
    hydrateVisibleAgentTools();
    syncMeridianToolStations();
    clearLegacyCircleOrder();
    syncCirclesList();
    document.addEventListener("pointermove", syncMeridianBackdropHover);
    document.addEventListener("pointerleave", clearMeridianBackdropHover);
    window.addEventListener("blur", clearMeridianBackdropHover);
    window.addEventListener("resize", () => {
      syncCirclesMagnet();
    });
    document.addEventListener(
      "scroll",
      (event) => {
        const list = $("[data-circles-list]");
        if (!list || event.target !== list) return;
        if ($("[data-circle-rename-form]:not([hidden])", list)) return;
        if (circleSnapTimer) clearTimeout(circleSnapTimer);
        circleSnapTimer = setTimeout(() => {
          circleSnapTimer = 0;
          const rows = $$("[data-circle-row]", list);
          if (rows.length === 0) return;
          const firstRect = rows[0].getBoundingClientRect();
          const rowHeight = firstRect && firstRect.height > 0 ? firstRect.height : 0;
          if (!(rowHeight > 0)) return;
          const snapped = Math.round(list.scrollTop / rowHeight) * rowHeight;
          if (Math.abs(list.scrollTop - snapped) > 0.5) {
            list.scrollTop = snapped;
          }
        }, 90);
      },
      true,
    );
    // However the ritual opens (nova, anchor), the script can now fold it: reveal its cross.
    document.addEventListener(
      "toggle",
      (event) => {
        const ritual = event.target;
        if (!(ritual instanceof HTMLDetailsElement)) return;
        if (ritual.hasAttribute("data-circles-create")) {
          syncCirclesMagnet();
          return;
        }
        if (ritual.id !== "circle-form") return;
        const close = $("[data-circle-form-close]", ritual);
        if (close) close.hidden = !ritual.open;
        const dialog = $("[data-circle-dialog]", ritual);
        if (ritual.open) {
          closeOtherConsoles("[data-circle-dialog]");
          $("[data-circles-create] > summary")?.setAttribute("data-tool-open", "");
          if (dialog && typeof dialog.showModal === "function") {
            try {
              const isModal =
                typeof dialog.matches === "function" && dialog.matches(":modal");
              if (!isModal) {
                if (dialog.open && typeof dialog.close === "function") dialog.close();
                dialog.showModal();
              }
            } catch (_) {
              dialog.setAttribute("open", "");
            }
          }
          const form = $("[data-group-create-form]", ritual);
          if (form) syncSeedMoons(form);
        } else {
          $("[data-circles-create] > summary")?.removeAttribute("data-tool-open");
          if (dialog) {
            try {
              if (dialog.open && typeof dialog.close === "function") dialog.close();
            } catch (_) {}
            dialog.setAttribute("open", "");
          }
          orreryView()?.previewCircle(null);
          orreryView()?.previewCouncil(null);
        }
        syncCirclesMagnet();
      },
      true,
    );

    // Capture phase: Escape cancels a rename or an open ritual before the cosmos reads it as
    // "go home".
    document.addEventListener(
      "keydown",
      (event) => {
        if (event.key !== "Escape" || event.defaultPrevented) return;
        const target = event.target instanceof Element ? event.target : null;
        const renaming = target ? target.closest("[data-circle-rename-form]") : null;
        const row = renaming ? renaming.closest("[data-circle-row]") : null;
        if (row) {
          event.preventDefault();
          cancelCircleRename(row);
          return;
        }
        const openRenameRow = $("[data-circle-rename-form]:not([hidden])");
        if (openRenameRow) {
          const r = openRenameRow.closest("[data-circle-row]");
          if (r) {
            event.preventDefault();
            cancelCircleRename(r);
            return;
          }
        }
        const ritual = document.getElementById("circle-form");
        if (!(ritual instanceof HTMLDetailsElement) || !ritual.open) return;
        event.preventDefault();
        cancelCircleRitual(ritual);
      },
      true,
    );

    // Typing again clears a refused name's alarm and updates the stage header caption live.
    document.addEventListener("input", (event) => {
      const input = event.target;
      if (
        input instanceof HTMLInputElement &&
        input.matches("[data-circle-rename-input], [data-circle-create-input]")
      ) {
        input.removeAttribute("aria-invalid");
        const form = input.closest("[data-circle-rename-form], [data-group-create-form]");
        if (form) {
          clearCircleFormError(form);
          form.removeAttribute("aria-invalid");
          syncSeedMoons(form);
        }
      }
    });

    document.addEventListener("change", (event) => {
      const input = event.target;
      if (input instanceof HTMLInputElement && input.name === "members") riseMoon(input);
    });

    document.addEventListener("submit", (event) => {
      const form = event.target;
      if (!(form instanceof HTMLFormElement)) return;
      if (form.matches("[data-circle-rename-form]")) {
        event.preventDefault();
        const row = form.closest("[data-circle-row]");
        if (row) submitCircleRename(row);
        return;
      }
      if (!form.matches("[data-group-create-form]")) return;
      event.preventDefault();
      formCircle(form);
    });

    document.addEventListener("click", (event) => {
      const target = event.target instanceof Element ? event.target : null;
      if (!target) return;

      const createSummary = target.closest("[data-circles-create] > summary");
      if (createSummary) {
        const circleRitual =
          typeof document.getElementById === "function"
            ? document.getElementById("circle-form")
            : null;
        const genRitual =
          typeof document.getElementById === "function"
            ? document.getElementById("genesis-ritual")
            : null;
        const genDialog = $("[data-genesis-dialog]");
        const genOpen =
          cosmosData("data-crew-empty") !== "true" &&
          Boolean(
            (genRitual && genRitual.open) ||
              (genDialog &&
                genDialog.open &&
                typeof genDialog.matches === "function" &&
                genDialog.matches(":modal")),
          );
        const circleOpen = Boolean(circleRitual && circleRitual.open);
        if (genOpen || circleOpen) {
          event.preventDefault();
          closeCreateMenu();
          if (circleOpen) cancelCircleRitual(circleRitual, false);
          if (genOpen) {
            if (genDialog && genDialog.open && typeof genDialog.close === "function") {
              genDialog.close();
            } else if (genRitual) {
              genRitual.open = false;
            }
            createSummary.removeAttribute("data-tool-open");
          }
          focusComposerMessage();
          return;
        }
      }

      const createAgent = target.closest("[data-circles-create-agent]");
      if (createAgent) {
        closeCreateMenu();
        const ritual = document.getElementById("genesis-ritual");
        if (ritual && openGenesis(ritual)) event.preventDefault();
        return;
      }

      const createCircle = target.closest("[data-circles-create-circle]");
      if (createCircle) {
        closeCreateMenu();
        const ritual = document.getElementById("circle-form");
        if (ritual) {
          event.preventDefault();
          openCircleRitual(ritual);
        }
        return;
      }

      if (target.matches && target.matches("[data-circle-dialog]")) {
        const wasBackdrop =
          typeof isDialogBackdropClick === "function"
            ? isDialogBackdropClick(event, target)
            : true;
        if (wasBackdrop) {
          const ritual = target.closest("#circle-form");
          if (ritual) {
            cancelCircleRitual(ritual, false);
            forwardMeridianBackdropClick(event, "[data-circles-create]");
            focusComposerMessage();
          }
        }
        return;
      }

      if (target.matches && target.matches("[data-circle-rename-dialog]")) {
        const wasBackdrop =
          typeof isDialogBackdropClick === "function"
            ? isDialogBackdropClick(event, target)
            : true;
        if (wasBackdrop) {
          const row = target.closest("[data-circle-row]");
          if (row) {
            cancelCircleRename(row, false);
            forwardMeridianBackdropClick(event, null);
            focusComposerMessage();
          }
        }
        return;
      }

      const slotRemove = target.closest("[data-circle-slot-remove]");
      if (slotRemove) {
        const memberId = slotRemove.getAttribute("data-circle-slot-remove") || "";
        const form = slotRemove.closest("[data-group-create-form], [data-circle-rename-form]");
        if (form && memberId) {
          const box = $(`input[name="members"][value="${cssEscape(memberId)}"]`, form);
          if (box && !box.hasAttribute("data-sun-member")) {
            box.checked = false;
            riseMoon(box);
          }
        }
        return;
      }

      const selectAll = target.closest("[data-circle-select-all]");
      if (selectAll) {
        const form = selectAll.closest("[data-group-create-form], [data-circle-rename-form]");
        if (form) {
          let count = 0;
          for (const box of $$("input[name=\"members\"]", form)) {
            if (box.hasAttribute("data-sun-member") || count < 6) {
              box.checked = true;
              count += 1;
            } else {
              box.checked = false;
            }
          }
          clearCircleFormError(form);
          form.removeAttribute("aria-invalid");
          syncSeedMoons(form);
        }
        return;
      }

      const selectReset = target.closest("[data-circle-select-reset]");
      if (selectReset) {
        const form = selectReset.closest("[data-group-create-form], [data-circle-rename-form]");
        if (form) {
          const isRename = form.matches("[data-circle-rename-form]");
          for (const box of $$("input[name=\"members\"]", form)) {
            if (box.hasAttribute("data-sun-member")) {
              box.checked = true;
            } else if (isRename) {
              box.checked = box.defaultChecked;
            } else {
              box.checked = false;
            }
          }
          clearCircleFormError(form);
          form.removeAttribute("aria-invalid");
          syncSeedMoons(form);
        }
        return;
      }

      const closeRitual = target.closest("[data-circle-form-close]");
      if (closeRitual) {
        const ritual = closeRitual.closest("details");
        if (ritual) cancelCircleRitual(ritual);
        return;
      }

      const closeRename = target.closest("[data-circle-rename-close]");
      if (closeRename) {
        const row = closeRename.closest("[data-circle-row]");
        if (row) cancelCircleRename(row);
        return;
      }

      const renameButton = target.closest("[data-circle-rename]");
      if (renameButton) {
        const row = renameButton.closest("[data-circle-row]");
        if (row) {
          const openForm = $("[data-circle-rename-form]:not([hidden])", row);
          if (openForm) cancelCircleRename(row);
          else openCircleRename(row);
        }
        return;
      }

      const circleLink = target.closest("[data-circle-link]");
      if (circleLink) {
        const row = circleLink.closest("[data-circle-row]");
        if (row && $("[data-circle-rename-form]:not([hidden])", row)) {
          event.preventDefault();
          cancelCircleRename(row, false);
          focusComposerMessage();
          return;
        }
      }

      const deleteAsk = target.closest("[data-circle-delete]");
      if (deleteAsk) {
        const row = deleteAsk.closest("[data-circle-row]");
        if (row) askCircleDelete(row, true);
        return;
      }

      const deleteKeep = target.closest("[data-circle-delete-keep]");
      if (deleteKeep) {
        const row = deleteKeep.closest("[data-circle-row]");
        if (row) askCircleDelete(row, false);
        return;
      }

      const deleteYes = target.closest("[data-circle-delete-yes]");
      if (deleteYes) {
        const row = deleteYes.closest("[data-circle-row]");
        if (row) deleteCircle(row);
        return;
      }

      const createMenu = target.closest("[data-circles-create]");
      if (!createMenu) closeCreateMenu();
    });

    document.addEventListener("keydown", async (event) => {
      if (event.defaultPrevented || event.isComposing || event.altKey || event.shiftKey) return;
      const isAltGr =
        (event.ctrlKey && event.altKey) ||
        (typeof event.getModifierState === "function" && event.getModifierState("AltGraph"));
      if (isAltGr || !(event.ctrlKey || event.metaKey)) return;
      if ((event.key || "").toLowerCase() === "j") {
        event.preventDefault();
        await toggleMeridianToolPanel();
      }
    });
  }
