
  /* ---- workspace: per-agent file explorer modal (two-pane Obsidian Glass Console) ---- */

  function workspaceDialog() {
    return $("[data-workspace-dialog]");
  }

  function workspaceConsole() {
    return $("[data-workspace-console]");
  }

  function joinWorkspaceRel(dir, leaf) {
    const clean = String(leaf || "")
      .trim()
      .replace(/^\/+|\/+$/g, "");
    if (!clean) return "";
    return dir ? `${dir}/${clean}` : clean;
  }

  async function refreshWorkspace(opts = {}) {
    const dialog = workspaceDialog();
    const consoleEl = workspaceConsole();
    if (!dialog || !consoleEl) return false;
    const uiPath = dialog.getAttribute("data-workspace-ui-path") || "/ui/workspace";
    const agent =
      opts.agent !== undefined
        ? opts.agent
        : consoleEl.getAttribute("data-workspace-agent") || "";
    const dir =
      opts.dir !== undefined ? opts.dir : consoleEl.getAttribute("data-workspace-dir") || "";
    const file =
      opts.file !== undefined ? opts.file : consoleEl.getAttribute("data-workspace-file") || "";
    const sort =
      opts.sort !== undefined
        ? opts.sort
        : consoleEl.getAttribute("data-workspace-sort") || "alpha";
    const notice = opts.notice || "";

    const params = new URLSearchParams();
    if (agent) params.set("agent", agent);
    if (dir) params.set("dir", dir);
    if (file) params.set("file", file);
    if (sort) params.set("sort", sort);
    if (notice) params.set("notice", notice);

    consoleEl.setAttribute("data-pending", "");
    try {
      const frag = await getHtml(`${uiPath}?${params}`);
      const next = $("[data-workspace-console]", frag);
      if (!next) {
        consoleEl.removeAttribute("data-pending");
        return false;
      }
      copyAttributes(next, consoleEl);
      consoleEl.replaceChildren(...Array.from(next.childNodes));
      const isFull = dialog.getAttribute("data-workspace-fullscreen") === "true";
      $("[data-workspace-fullscreen-toggle]", consoleEl)?.setAttribute(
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

  async function openWorkspaceModal(opts = {}) {
    const dialog = workspaceDialog();
    const consoleEl = workspaceConsole();
    if (!dialog || !consoleEl) return;
    closeCreateMenu();
    closeOtherConsoles("[data-workspace-dialog]");
    const viewKind = cosmosData("data-view");
    const viewId = cosmosData("data-view-id");
    const litAgent =
      $(".workspace__agent-pill[data-lit]", consoleEl)?.getAttribute("data-workspace-agent") || "";
    const firstAgent =
      $(".workspace__agent-pill[data-workspace-agent]", consoleEl)?.getAttribute(
        "data-workspace-agent",
      ) || "";
    const currentAgent = consoleEl.getAttribute("data-workspace-agent") || "";
    const preferredAgent =
      opts.agent ||
      (viewKind === "intimate" && viewId ? viewId : litAgent || firstAgent || currentAgent);
    const switchingAgent = Boolean(preferredAgent && preferredAgent !== currentAgent);

    if (!dialog.open) {
      if (typeof dialog.showModal === "function") dialog.showModal();
      else dialog.setAttribute("open", "");
    }
    $("[data-circles-workspace]")?.setAttribute("data-tool-open", "");
    await Promise.all([
      refreshWorkspace({
        agent: preferredAgent,
        dir: opts.dir !== undefined ? opts.dir : switchingAgent ? "" : undefined,
        file: opts.file !== undefined ? opts.file : switchingAgent ? "" : undefined,
      }),
      switchCosmosToAgent(preferredAgent),
    ]);
  }

  function closeWorkspaceModal(moveFocus = true) {
    const dialog = workspaceDialog();
    if (!dialog || !dialog.open) return;
    if (typeof dialog.close === "function") dialog.close();
    else dialog.removeAttribute("open");
    $("[data-circles-workspace]")?.removeAttribute("data-tool-open");
    if (moveFocus) focusComposerMessage();
  }

  function askWorkspaceDelete(row, asking) {
    const ask = $("[data-workspace-delete-ask]", row);
    const confirm = $("[data-workspace-delete-confirm]", row);
    if (ask) ask.hidden = asking;
    if (confirm) confirm.hidden = !asking;
    const focusTarget = asking ? $("[data-workspace-delete-keep]", row) : ask;
    if (focusTarget) focusTarget.focus();
  }

  async function uploadWorkspaceFiles(files) {
    const consoleEl = workspaceConsole();
    if (!consoleEl || !files || !files.length) return;
    const uploadPath = consoleEl.getAttribute("data-workspace-upload-path") || "";
    const currentDir = consoleEl.getAttribute("data-workspace-dir") || "";
    if (!uploadPath) return;

    consoleEl.setAttribute("data-uploading", "");
    let lastUploaded = "";
    let failureNotice = "";
    for (const file of Array.from(files)) {
      if (!file || !file.name) continue;
      const rel = joinWorkspaceRel(currentDir, file.name);
      if (!rel) continue;
      const reply = await postAttachmentBytes(
        `${uploadPath}?entry=${encodeURIComponent(rel)}`,
        file,
        file.type || "application/octet-stream",
      );
      if (reply.ok) {
        lastUploaded = rel;
      } else if (!failureNotice) {
        failureNotice =
          reply.json && typeof reply.json.detail === "string"
            ? reply.json.detail
            : `Upload failed for ${file.name}.`;
      }
    }
    consoleEl.removeAttribute("data-uploading");
    await refreshWorkspace({
      file: lastUploaded || undefined,
      notice: failureNotice,
    });
  }

  function setWorkspaceFullscreen(dialog, expanded) {
    if (!dialog) return;
    dialog.setAttribute("data-workspace-fullscreen", expanded ? "true" : "false");
    const btn = $("[data-workspace-fullscreen-toggle]", dialog);
    if (btn) btn.setAttribute("aria-pressed", expanded ? "true" : "false");
    if (typeof syncOrbitPause === "function") syncOrbitPause();
    else if (!expanded) followOrbit();
  }

  function wireWorkspace() {
    document.addEventListener(
      "cancel",
      (event) => {
        if (
          event.target instanceof Element &&
          event.target.matches('[data-workspace-dialog][data-workspace-fullscreen="true"]')
        ) {
          event.preventDefault();
          setWorkspaceFullscreen(event.target, false);
        }
      },
      true,
    );

    document.addEventListener(
      "close",
      (event) => {
        if (event.target instanceof Element && event.target.matches("[data-workspace-dialog]")) {
          $("[data-circles-workspace]")?.removeAttribute("data-tool-open");
          focusComposerMessage();
        }
      },
      true,
    );

    document.addEventListener("click", async (event) => {
      const target = event.target instanceof Element ? event.target : null;
      if (!target) return;

      if (target.closest("[data-circles-workspace]")) {
        event.preventDefault();
        const dialog = workspaceDialog();
        if (dialog && dialog.open) closeWorkspaceModal();
        else await openWorkspaceModal();
        return;
      }

      const liveToolPill = target.closest(".utterance--live .utterance__tool-name");
      if (liveToolPill) {
        const toolText = (liveToolPill.textContent || "").trim();
        if (
          liveToolPill.getAttribute("data-tool-console") === "workspace" ||
          isWorkspaceToolName(toolText)
        ) {
          const article = liveToolPill.closest("article[data-assistant-agent-id]");
          const agent = article ? article.getAttribute("data-assistant-agent-id") || "" : "";
          event.preventDefault();
          await openWorkspaceModal({ agent });
          return;
        }
      }

      const dialog = workspaceDialog();
      if (!dialog || !dialog.open) return;

      if (target === dialog || target.closest("[data-workspace-close]")) {
        event.preventDefault();
        const wasBackdrop = target === dialog;
        closeWorkspaceModal(!wasBackdrop);
        if (wasBackdrop) {
          forwardMeridianBackdropClick(event, "[data-circles-workspace]");
          focusComposerMessage();
        }
        return;
      }

      const expandBtn = target.closest("[data-workspace-fullscreen-toggle]");
      if (expandBtn) {
        event.preventDefault();
        const isFull = dialog.getAttribute("data-workspace-fullscreen") === "true";
        setWorkspaceFullscreen(dialog, !isFull);
        return;
      }

      const agentBtn = target.closest(".workspace__agent-pill[data-workspace-agent]");
      if (agentBtn) {
        event.preventDefault();
        const nextAgent = agentBtn.getAttribute("data-workspace-agent") || "";
        await Promise.all([
          refreshWorkspace({ agent: nextAgent, dir: "", file: "" }),
          switchCosmosToAgent(nextAgent),
        ]);
        return;
      }

      const toggleSortBtn = target.closest("[data-workspace-toggle-sort]");
      if (toggleSortBtn) {
        event.preventDefault();
        const consoleEl = workspaceConsole();
        const nowRecent = consoleEl?.getAttribute("data-workspace-sort") === "recent";
        await refreshWorkspace({ sort: nowRecent ? "alpha" : "recent" });
        return;
      }

      const mkdirOpenBtn = target.closest("[data-workspace-mkdir-open]");
      if (mkdirOpenBtn) {
        event.preventDefault();
        const form = $("[data-workspace-mkdir-form]", dialog);
        const input = $("[data-workspace-mkdir-input]", dialog);
        if (form) form.hidden = !form.hidden;
        if (form && !form.hidden && input) {
          input.value = "";
          input.focus();
        }
        return;
      }

      const mkdirCancelBtn = target.closest("[data-workspace-mkdir-cancel]");
      if (mkdirCancelBtn) {
        event.preventDefault();
        const form = $("[data-workspace-mkdir-form]", dialog);
        if (form) {
          form.reset();
          form.hidden = true;
        }
        return;
      }

      const uploadBtn = target.closest("[data-workspace-upload-trigger]");
      if (uploadBtn) {
        event.preventDefault();
        const fileInput = $("[data-workspace-upload-input]", dialog);
        if (fileInput) fileInput.click();
        return;
      }

      const deleteAskBtn = target.closest("[data-workspace-delete-ask]");
      if (deleteAskBtn) {
        event.preventDefault();
        const row = deleteAskBtn.closest("[data-workspace-entry-row]");
        if (row) askWorkspaceDelete(row, true);
        return;
      }

      const deleteKeepBtn = target.closest("[data-workspace-delete-keep]");
      if (deleteKeepBtn) {
        event.preventDefault();
        const row = deleteKeepBtn.closest("[data-workspace-entry-row]");
        if (row) askWorkspaceDelete(row, false);
        return;
      }

      const deleteYesBtn = target.closest("[data-workspace-delete-yes]");
      if (deleteYesBtn) {
        event.preventDefault();
        const consoleEl = workspaceConsole();
        const deletePath = consoleEl?.getAttribute("data-workspace-delete-path") || "";
        const targetEntry = deleteYesBtn.getAttribute("data-workspace-target") || "";
        if (!deletePath || !targetEntry) return;
        const reply = await sendJson(
          "DELETE",
          `${deletePath}?entry=${encodeURIComponent(targetEntry)}`,
        );
        const currentFile = consoleEl?.getAttribute("data-workspace-file") || "";
        const clearedFile =
          currentFile === targetEntry || currentFile.startsWith(`${targetEntry}/`)
            ? ""
            : currentFile;
        const notice =
          !reply.ok && reply.json && typeof reply.json.detail === "string"
            ? reply.json.detail
            : "";
        await refreshWorkspace({ file: clearedFile, notice });
        return;
      }

      const copyBtn = target.closest("[data-workspace-copy]");
      if (copyBtn) {
        event.preventDefault();
        const raw = copyBtn.getAttribute("data-workspace-raw") || "";
        if (navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
          try {
            await navigator.clipboard.writeText(raw);
            copyBtn.setAttribute("data-copied", "");
            window.setTimeout(() => copyBtn.removeAttribute("data-copied"), 1400);
          } catch (_) {
            // Clipboard may be blocked by browser permissions.
          }
        }
        return;
      }

      const dirBtn = target.closest("button[data-workspace-dir]");
      if (dirBtn) {
        event.preventDefault();
        const nextDir = dirBtn.getAttribute("data-workspace-dir") || "";
        await refreshWorkspace({ dir: nextDir, file: "" });
        return;
      }

      const fileBtn = target.closest("button[data-workspace-file]");
      if (fileBtn) {
        event.preventDefault();
        const nextFile = fileBtn.getAttribute("data-workspace-file") || "";
        await refreshWorkspace({ file: nextFile });
      }
    });

    document.addEventListener("submit", async (event) => {
      const form =
        event.target instanceof HTMLFormElement &&
        event.target.matches("[data-workspace-mkdir-form]")
          ? event.target
          : null;
      if (!form) return;
      event.preventDefault();
      const consoleEl = workspaceConsole();
      if (!consoleEl) return;
      const input = $("[data-workspace-mkdir-input]", form);
      const rawName = input ? input.value.trim() : "";
      if (!rawName) return;
      const currentDir = consoleEl.getAttribute("data-workspace-dir") || "";
      const targetRel = joinWorkspaceRel(currentDir, rawName);
      const mkdirPath = form.getAttribute("data-workspace-mkdir-path") || "";
      if (!mkdirPath || !targetRel) return;
      const reply = await postJson(mkdirPath, { path: targetRel });
      if (reply.ok) {
        await refreshWorkspace({ dir: targetRel, file: "" });
      } else {
        const notice =
          reply.json && typeof reply.json.detail === "string"
            ? reply.json.detail
            : "Could not create folder.";
        await refreshWorkspace({ notice });
      }
    });

    document.addEventListener("change", async (event) => {
      const input =
        event.target instanceof HTMLInputElement &&
        event.target.matches("[data-workspace-upload-input]")
          ? event.target
          : null;
      if (!input || !input.files || !input.files.length) return;
      const files = Array.from(input.files);
      input.value = "";
      await uploadWorkspaceFiles(files);
    });

    document.addEventListener("dragover", (event) => {
      const target = event.target instanceof Element ? event.target : null;
      const browser = target ? target.closest("[data-workspace-browser]") : null;
      if (!browser) return;
      event.preventDefault();
      browser.setAttribute("data-dropping", "");
    });

    document.addEventListener("dragleave", (event) => {
      const target = event.target instanceof Element ? event.target : null;
      const browser = target ? target.closest("[data-workspace-browser]") : null;
      if (!browser) return;
      const related = event.relatedTarget instanceof Node ? event.relatedTarget : null;
      if (!related || !browser.contains(related)) {
        browser.removeAttribute("data-dropping");
      }
    });

    document.addEventListener("drop", async (event) => {
      const target = event.target instanceof Element ? event.target : null;
      const browser = target ? target.closest("[data-workspace-browser]") : null;
      if (!browser) return;
      event.preventDefault();
      browser.removeAttribute("data-dropping");
      const files = event.dataTransfer ? event.dataTransfer.files : null;
      if (files && files.length) {
        await uploadWorkspaceFiles(files);
      }
    });

    onEvent("tool.end", (event) => {
      if (!event || !event.ok || !event.result || event.result.mutated !== true) return;
      const dialog = workspaceDialog();
      const consoleEl = workspaceConsole();
      if (!dialog || !dialog.open || !consoleEl) return;
      const currentAgent = consoleEl.getAttribute("data-workspace-agent") || "";
      if (event.agent_id && currentAgent && event.agent_id !== currentAgent) return;
      const currentDir = consoleEl.getAttribute("data-workspace-dir") || "";
      const currentFile = consoleEl.getAttribute("data-workspace-file") || "";
      const mutatedPath = typeof event.result.path === "string" ? event.result.path : "";
      const slashAt = mutatedPath.lastIndexOf("/");
      const parentDir = slashAt >= 0 ? mutatedPath.slice(0, slashAt) : "";
      const autoPreview =
        !currentFile && mutatedPath && parentDir === currentDir ? mutatedPath : undefined;
      void refreshWorkspace({ file: autoPreview });
    });
  }

