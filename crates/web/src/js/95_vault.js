
  /* ---- vault: zero-knowledge secret console & inline stream secret request cards ---- */

  function vaultDialog() {
    return $("[data-vault-dialog]");
  }

  function vaultConsole() {
    return $("[data-vault-console]");
  }

  async function refreshVault(opts = {}) {
    const dialog = vaultDialog();
    const consoleEl = vaultConsole();
    if (!dialog || !consoleEl) return false;
    const uiPath = dialog.getAttribute("data-vault-ui-path") || "/ui/vault";
    const filter =
      opts.filter !== undefined
        ? opts.filter
        : consoleEl.getAttribute("data-vault-filter") || "";
    const notice = opts.notice || "";

    const params = new URLSearchParams();
    if (filter) params.set("filter", filter);
    if (notice) params.set("notice", notice);

    consoleEl.setAttribute("data-pending", "");
    try {
      const frag = await getHtml(`${uiPath}?${params}`);
      const next = $("[data-vault-console]", frag);
      if (!next) {
        consoleEl.removeAttribute("data-pending");
        return false;
      }
      copyAttributes(next, consoleEl);
      consoleEl.replaceChildren(...Array.from(next.childNodes));
      syncMeridianToolStations();
      return true;
    } catch (failure) {
      consoleEl.removeAttribute("data-pending");
      console.warn("krewos:", failure);
      return false;
    }
  }

  function wipeVaultFormSecrets(dialog) {
    if (!dialog) return;
    const form = $("[data-vault-form]", dialog);
    if (!form) return;
    const idInput = $("[data-vault-form-id]", form);
    const nameInput = $("[data-vault-input-name]", form);
    const valueInput = $("[data-vault-input-value]", form);
    const descInput = $("[data-vault-input-description]", form);
    if (idInput) idInput.value = "";
    if (nameInput) nameInput.value = "";
    if (valueInput) {
      valueInput.value = "";
      valueInput.setAttribute("data-vault-masked", "true");
    }
    if (descInput) descInput.value = "";
    const revealBtn = $("[data-vault-toggle-visibility]", form);
    if (revealBtn) revealBtn.removeAttribute("data-chosen");
  }

  function fillVaultForm(dialog, prefill) {
    const form = $("[data-vault-form]", dialog);
    if (!form) return;
    const idInput = $("[data-vault-form-id]", form);
    const nameInput = $("[data-vault-input-name]", form);
    const valueInput = $("[data-vault-input-value]", form);
    const descInput = $("[data-vault-input-description]", form);

    const selectedId = prefill.id || "";
    if (idInput) idInput.value = selectedId;
    if (nameInput) nameInput.value = prefill.name || "";
    if (valueInput) {
      valueInput.value = prefill.value || "";
      valueInput.setAttribute("data-vault-masked", "true");
    }
    const revealBtn = $("[data-vault-toggle-visibility]", form);
    if (revealBtn) revealBtn.removeAttribute("data-chosen");
    if (descInput) descInput.value = prefill.description || "";
    for (const row of $$("[data-vault-row]", dialog)) {
      const rowId = row.getAttribute("data-secret-id") || "";
      const entry = $("[data-vault-select]", row);
      if (entry) {
        entry.toggleAttribute("data-chosen", Boolean(selectedId && rowId === selectedId));
      }
    }
    if (prefill.focusValue && valueInput) valueInput.focus();
    else if (nameInput) nameInput.focus();
  }

  async function loadVaultSecretIntoForm(dialog, btn) {
    const secretId = btn.getAttribute("data-vault-select") || "";
    const name = btn.getAttribute("data-secret-name") || "";
    const description = btn.getAttribute("data-secret-description") || "";

    fillVaultForm(dialog, {
      id: secretId,
      name,
      value: "",
      description,
      focusValue: true,
    });

    if (!secretId) return;
    const consoleEl = vaultConsole();
    const apiPath = consoleEl?.getAttribute("data-vault-api-path") || "/api/vault";
    const reply = await getJson(`${apiPath}/${encodeURIComponent(secretId)}`);
    if (!reply.ok || !reply.json || !reply.json.secret) return;
    if (!dialog.open) return;
    const form = $("[data-vault-form]", dialog);
    if (!form) return;
    const currentId = $("[data-vault-form-id]", form)?.value || "";
    if (currentId !== secretId) return;
    const valueInput = $("[data-vault-input-value]", form);
    if (valueInput && typeof reply.json.secret.value === "string") {
      valueInput.value = reply.json.secret.value;
    }
  }

  async function openVaultModal(opts = {}) {
    const dialog = vaultDialog();
    const consoleEl = vaultConsole();
    if (!dialog || !consoleEl) return;
    closeCreateMenu();
    closeOtherConsoles("[data-vault-dialog]");
    if (typeof rememberMeridianToolPanel === "function") rememberMeridianToolPanel("vault");
    const viewKind = cosmosData("data-view");
    const viewId = cosmosData("data-view-id");
    const firstAgent =
      $(".routines__filter-pill[data-vault-agent]", consoleEl)?.getAttribute(
        "data-vault-agent",
      ) || "";
    const currentFilter = consoleEl.getAttribute("data-vault-filter") || "";
    const currentAgent = currentFilter.startsWith("agent:")
      ? currentFilter.slice("agent:".length)
      : "";
    const preferredAgent =
      opts.agent || (viewKind === "intimate" && viewId ? viewId : firstAgent || currentAgent);
    const preferredFilter = preferredAgent ? `agent:${preferredAgent}` : currentFilter;

    if (!dialog.open) {
      if (typeof dialog.showModal === "function") dialog.showModal();
      else dialog.setAttribute("open", "");
    }
    if (typeof syncOrbitPause === "function") syncOrbitPause();
    $("[data-circles-vault]")?.setAttribute("data-tool-open", "");
    await Promise.all([
      refreshVault({ filter: preferredFilter }),
      switchCosmosToAgent(preferredAgent),
    ]);
    if (!dialog.open) return;
    fillVaultForm(dialog, {
      name: "",
      description: "",
      focusValue: false,
    });
  }

  function closeVaultModal(moveFocus = true) {
    const dialog = vaultDialog();
    if (!dialog) return;
    wipeVaultFormSecrets(dialog);
    if (!dialog.open) return;
    if (typeof dialog.close === "function") dialog.close();
    else dialog.removeAttribute("open");
    if (typeof syncOrbitPause === "function") syncOrbitPause();
    $("[data-circles-vault]")?.removeAttribute("data-tool-open");
    if (moveFocus) focusComposerMessage();
  }

  function askVaultDelete(row, asking) {
    const ask = $("[data-vault-delete-ask]", row);
    const confirm = $("[data-vault-delete-confirm]", row);
    if (ask) ask.hidden = asking;
    if (confirm) confirm.hidden = !asking;
    const focusTarget = asking ? $("[data-vault-delete-keep]", row) : ask;
    if (focusTarget) focusTarget.focus();
  }

  function togglePasswordVisibility(button) {
    const container = button.parentElement;
    if (!container) return;
    const input = $("input", container);
    if (!input) return;
    const isMasked = input.getAttribute("data-vault-masked") !== "false";
    input.setAttribute("data-vault-masked", isMasked ? "false" : "true");
    button.toggleAttribute("data-chosen", isMasked);
    input.focus();
  }

  async function declineVaultRequestCard(button) {
    const card = button.closest("[data-vault-request-card]");
    const form = card ? $("[data-vault-request-form]", card) : null;
    if (!card || !form || card.hasAttribute("data-pending")) return;
    const declinePath = form.getAttribute("data-vault-decline-path") || "";
    if (!declinePath) return;
    const hadFocus = card.contains(document.activeElement);
    card.setAttribute("data-pending", "");
    try {
      const reply = await postJson(declinePath, {});
      if (reply.ok) {
        card.remove();
        if (
          typeof focusComposerMessage === "function" &&
          (hadFocus || document.activeElement === document.body)
        ) {
          focusComposerMessage();
        }
        await refreshStream();
      } else {
        card.removeAttribute("data-pending");
      }
    } catch (_) {
      card.removeAttribute("data-pending");
    }
  }

  async function submitVaultRequestCard(form) {
    const card = form.closest("[data-vault-request-card]");
    if (!card || card.hasAttribute("data-pending")) return;
    const submitPath = form.getAttribute("data-vault-submit-path") || "";
    if (!submitPath) return;
    const errorEl = $("[data-vault-request-error]", form);
    const inputs = $$("[data-vault-request-input]", form);
    const values = [];
    for (const input of inputs) {
      const name = input.getAttribute("data-vault-request-input") || "";
      const val = input.value;
      if (!name) continue;
      if (!val || !val.trim()) {
        if (input.required) {
          if (errorEl) errorEl.hidden = false;
          input.focus();
          return;
        }
        continue;
      }
      values.push({ name, value: val });
    }
    if (values.length === 0) {
      if (errorEl) errorEl.hidden = false;
      if (inputs[0]) inputs[0].focus();
      return;
    }
    if (errorEl) errorEl.hidden = true;
    const hadFocus = card.contains(document.activeElement);
    card.setAttribute("data-pending", "");
    try {
      const reply = await postJson(submitPath, {
        values,
      });
      if (reply.ok) {
        for (const input of inputs) input.value = "";
        card.remove();
        if (
          typeof focusComposerMessage === "function" &&
          (hadFocus || document.activeElement === document.body)
        ) {
          focusComposerMessage();
        }
        await refreshStream();
      } else {
        card.removeAttribute("data-pending");
        if (errorEl) errorEl.hidden = false;
      }
    } catch (_) {
      card.removeAttribute("data-pending");
      if (errorEl) errorEl.hidden = false;
    }
  }

  function wireVault() {
    if (wireVault.wired) return;
    wireVault.wired = true;

    const blockMaskedClipboard = (event) => {
      const target = event.target;
      if (
        target instanceof Element &&
        target.matches('input[data-vault-masked="true"]')
      ) {
        event.preventDefault();
      }
    };
    document.addEventListener("copy", blockMaskedClipboard);
    document.addEventListener("cut", blockMaskedClipboard);

    document.addEventListener(
      "close",
      (event) => {
        if (event.target instanceof Element && event.target.matches("[data-vault-dialog]")) {
          wipeVaultFormSecrets(event.target);
          $("[data-circles-vault]")?.removeAttribute("data-tool-open");
          if (typeof syncOrbitPause === "function") syncOrbitPause();
          focusComposerMessage();
        }
      },
      true,
    );

    document.addEventListener("click", async (event) => {
      const target = event.target instanceof Element ? event.target : null;
      if (!target) return;

      const toggleVisBtn = target.closest("button[data-vault-toggle-visibility]");
      if (toggleVisBtn) {
        event.preventDefault();
        togglePasswordVisibility(toggleVisBtn);
        return;
      }

      const declineCardBtn = target.closest("button[data-vault-request-decline]");
      if (declineCardBtn) {
        event.preventDefault();
        await declineVaultRequestCard(declineCardBtn);
        return;
      }

      if (target.closest("[data-circles-vault]")) {
        event.preventDefault();
        const dialog = vaultDialog();
        if (dialog && dialog.open) closeVaultModal();
        else await openVaultModal();
        return;
      }

      const liveToolPill = target.closest(".utterance--live .utterance__tool-name");
      if (liveToolPill) {
        const toolText = (liveToolPill.textContent || "").trim();
        if (
          liveToolPill.getAttribute("data-tool-console") === "vault" ||
          toolText === "request_secret" ||
          toolText.startsWith("vault_")
        ) {
          const article = liveToolPill.closest("article[data-assistant-agent-id]");
          const agent = article ? article.getAttribute("data-assistant-agent-id") || "" : "";
          event.preventDefault();
          await openVaultModal({ agent });
          return;
        }
      }

      const dialog = vaultDialog();
      if (!dialog || !dialog.open) return;

      const wasBackdrop =
        typeof isDialogBackdropClick === "function"
          ? isDialogBackdropClick(event, dialog)
          : target === dialog;
      if (wasBackdrop || target.closest("[data-vault-close]")) {
        event.preventDefault();
        closeVaultModal(!wasBackdrop);
        if (wasBackdrop) {
          forwardMeridianBackdropClick(event, "[data-circles-vault]");
          focusComposerMessage();
        }
        return;
      }

      const filterBtn = target.closest("button[data-vault-filter]");
      if (filterBtn) {
        event.preventDefault();
        const nextFilter = filterBtn.getAttribute("data-vault-filter") || "";
        const nextAgent =
          filterBtn.getAttribute("data-vault-agent") ||
          (nextFilter.startsWith("agent:") ? nextFilter.slice("agent:".length) : "");
        await Promise.all([
          refreshVault({ filter: nextFilter }),
          switchCosmosToAgent(nextAgent),
        ]);
        fillVaultForm(dialog, {
          name: "",
          description: "",
          focusValue: false,
        });
        return;
      }

      const newOpenBtn = target.closest("[data-vault-form-reset]");
      if (newOpenBtn) {
        event.preventDefault();
        fillVaultForm(dialog, {
          id: "",
          name: "",
          value: "",
          description: "",
          focusValue: false,
        });
        return;
      }

      const editBtn = target.closest("button[data-vault-select]");
      if (editBtn) {
        event.preventDefault();
        await loadVaultSecretIntoForm(dialog, editBtn);
        return;
      }

      const deleteAskBtn = target.closest("[data-vault-delete-ask]");
      if (deleteAskBtn) {
        event.preventDefault();
        const row = deleteAskBtn.closest("[data-vault-row]");
        if (row) askVaultDelete(row, true);
        return;
      }

      const deleteKeepBtn = target.closest("[data-vault-delete-keep]");
      if (deleteKeepBtn) {
        event.preventDefault();
        const row = deleteKeepBtn.closest("[data-vault-row]");
        if (row) askVaultDelete(row, false);
        return;
      }

      const deleteYesBtn = target.closest("button[data-vault-delete-yes]");
      if (deleteYesBtn) {
        event.preventDefault();
        const consoleEl = vaultConsole();
        const apiPath = consoleEl?.getAttribute("data-vault-api-path") || "/api/vault";
        const secretId = deleteYesBtn.getAttribute("data-vault-delete-yes") || "";
        if (!secretId) return;
        const reply = await sendJson("DELETE", `${apiPath}/${encodeURIComponent(secretId)}`);
        const notice =
          !reply.ok && reply.json && typeof reply.json.detail === "string"
            ? reply.json.detail
            : "";
        await refreshVault({ notice });
      }
    });

    document.addEventListener("submit", async (event) => {
      if (!(event.target instanceof HTMLFormElement)) return;
      if (event.target.matches("[data-vault-request-form]")) {
        event.preventDefault();
        await submitVaultRequestCard(event.target);
        return;
      }
      if (!event.target.matches("[data-vault-form]")) return;
      event.preventDefault();
      const form = event.target;
      const consoleEl = vaultConsole();
      if (!consoleEl) return;
      const apiPath = consoleEl.getAttribute("data-vault-api-path") || "/api/vault";

      const secretId = $("[data-vault-form-id]", form)?.value.trim() || "";
      const scope = consoleEl.getAttribute("data-vault-filter") || "";
      const name = $("[data-vault-input-name]", form)?.value.trim() || "";
      const value = $("[data-vault-input-value]", form)?.value || "";
      const description = $("[data-vault-input-description]", form)?.value.trim() || "";

      const payload = {
        id: secretId || null,
        scope,
        name,
        value,
        description: description || null,
      };

      const reply = await postJson(apiPath, payload);
      if (reply.ok) {
        const dialog = vaultDialog();
        if (dialog) {
          fillVaultForm(dialog, {
            id: "",
            name: "",
            value: "",
            description: "",
            focusValue: false,
          });
        }
        await refreshVault({ notice: "" });
      } else {
        const notice =
          reply.json && typeof reply.json.detail === "string"
            ? reply.json.detail
            : "Could not save secret.";
        await refreshVault({ notice });
      }
    });

    onEvent("vault.updated", (event) => {
      const dialog = vaultDialog();
      if (dialog) {
        const idInput = $("[data-vault-form-id]", dialog);
        const valInput = $("[data-vault-input-value]", dialog);
        const editing = Boolean(
          dialog.open &&
            ((idInput && idInput.value.length > 0) ||
              (valInput && valInput.value.length > 0)),
        );
        if (!editing) {
          refreshVault({});
        }
      }
      if (streamRegion()) {
        const currentCircle = new URLSearchParams(viewSearch()).get("circle");
        const currentAgent = new URLSearchParams(viewSearch()).get("agent");
        if (!event.thread_id || currentCircle === event.thread_id || Boolean(currentAgent)) {
          refreshStream();
        }
      }
    });
  }
