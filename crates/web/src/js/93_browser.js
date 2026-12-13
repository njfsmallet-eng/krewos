
  /* ---- browser: embedded noVNC observatory console with per-agent tabs & clipboard bridge ---- */

  function browserDialog() {
    return $("[data-browser-dialog]");
  }

  function browserConsole() {
    return $("[data-browser-console]");
  }

  function browserFrame() {
    return $("[data-browser-frame]");
  }

  function pushHostClipboardToBrowser(text) {
    if (typeof text !== "string" || !text) return;
    const frame = browserFrame();
    if (!frame || !frame.contentWindow) return;
    try {
      frame.contentWindow.postMessage(
        { type: "krewos:host-clipboard", text },
        window.location.origin,
      );
    } catch (_) {
      // Frame may still be on about:blank or unloading.
    }
  }

  function syncBrowserFrame(connected, forceReload) {
    const viewport = $("[data-browser-viewport]");
    if (viewport) viewport.hidden = !connected;
    const frame = browserFrame();
    if (!frame) return;
    const targetSrc = frame.getAttribute("data-browser-src") || "/browser/";
    const currentSrc = frame.getAttribute("src") || "about:blank";
    if (!connected) {
      if (currentSrc !== "about:blank") {
        frame.setAttribute("src", "about:blank");
      }
      return;
    }
    if (forceReload || !currentSrc || currentSrc === "about:blank") {
      frame.setAttribute("src", targetSrc);
    }
  }

  function unloadBrowserFrame() {
    const frame = browserFrame();
    if (!frame) return;
    if (frame.getAttribute("src") !== "about:blank") {
      frame.setAttribute("src", "about:blank");
    }
  }

  async function refreshBrowser(opts = {}) {
    const dialog = browserDialog();
    const consoleEl = browserConsole();
    if (!dialog || !consoleEl) return false;
    const uiPath = dialog.getAttribute("data-browser-ui-path") || "/ui/browser";
    const agent =
      opts.agent !== undefined
        ? opts.agent
        : consoleEl.getAttribute("data-browser-agent") || "";
    const notice = opts.notice || "";

    const params = new URLSearchParams();
    if (agent) params.set("agent", agent);
    if (notice) params.set("notice", notice);

    consoleEl.setAttribute("data-pending", "");
    try {
      const frag = await getHtml(`${uiPath}?${params}`);
      const next = $("[data-browser-console]", frag);
      const nextChrome = next ? $("[data-browser-chrome]", next) : null;
      const chrome = $("[data-browser-chrome]", consoleEl);
      if (!next || !nextChrome || !chrome) {
        consoleEl.removeAttribute("data-pending");
        return false;
      }
      copyAttributes(next, consoleEl);
      chrome.replaceChildren(...Array.from(nextChrome.childNodes));
      const connected = consoleEl.getAttribute("data-browser-connected") !== "false";
      syncBrowserFrame(connected, Boolean(opts.reloadFrame));
      syncMeridianToolStations();
      return true;
    } catch (failure) {
      consoleEl.removeAttribute("data-pending");
      console.warn("krewos:", failure);
      return false;
    }
  }

  async function openBrowserModal(opts = {}) {
    const dialog = browserDialog();
    const consoleEl = browserConsole();
    if (!dialog || !consoleEl) return;
    closeCreateMenu();
    closeOtherConsoles("[data-browser-dialog]");
    if (typeof rememberMeridianToolPanel === "function") rememberMeridianToolPanel("browser");
    const viewKind = cosmosData("data-view");
    const viewId = cosmosData("data-view-id");
    const litAgent =
      $(".browser__agent-pill[data-lit]", consoleEl)?.getAttribute("data-browser-agent") || "";
    const firstAgent =
      $(".browser__agent-pill[data-browser-agent]", consoleEl)?.getAttribute(
        "data-browser-agent",
      ) || "";
    const currentAgent = consoleEl.getAttribute("data-browser-agent") || "";
    const preferredAgent =
      opts.agent ||
      (viewKind === "intimate" && viewId ? viewId : litAgent || firstAgent || currentAgent);

    if (!dialog.open) {
      if (typeof dialog.showModal === "function") dialog.showModal();
      else dialog.setAttribute("open", "");
    }
    if (typeof syncOrbitPause === "function") syncOrbitPause();
    $("[data-circles-browser]")?.setAttribute("data-tool-open", "");
    syncBrowserFrame(true, false);
    if (opts.url && preferredAgent) {
      const navPath = `/api/agents/${encodeURIComponent(preferredAgent)}/browser/navigate`;
      const [navRes] = await Promise.all([
        postJson(navPath, { url: opts.url }),
        switchCosmosToAgent(preferredAgent),
      ]);
      const notice = !navRes.ok
        ? (navRes.json && (navRes.json.detail || navRes.json.message || navRes.json.error)) ||
          "Could not open URL in browser."
        : "";
      await refreshBrowser({ agent: preferredAgent, notice });
    } else {
      await Promise.all([
        refreshBrowser({ agent: preferredAgent }),
        switchCosmosToAgent(preferredAgent),
      ]);
    }
  }

  function closeBrowserModal(moveFocus = true) {
    const dialog = browserDialog();
    if (!dialog || !dialog.open) return;
    if (typeof dialog.close === "function") dialog.close();
    else dialog.removeAttribute("open");
    if (typeof syncOrbitPause === "function") syncOrbitPause();
    $("[data-circles-browser]")?.removeAttribute("data-tool-open");
    unloadBrowserFrame();
    if (moveFocus) focusComposerMessage();
  }

  function wireBrowser() {
    document.addEventListener(
      "close",
      (event) => {
        if (event.target instanceof Element && event.target.matches("[data-browser-dialog]")) {
          $("[data-circles-browser]")?.removeAttribute("data-tool-open");
          unloadBrowserFrame();
          focusComposerMessage();
        }
      },
      true,
    );

    document.addEventListener("click", async (event) => {
      const target = event.target instanceof Element ? event.target : null;
      if (!target) return;

      if (target.closest("[data-circles-browser]")) {
        event.preventDefault();
        const dialog = browserDialog();
        if (dialog && dialog.open) closeBrowserModal();
        else await openBrowserModal();
        return;
      }

      const liveToolPill = target.closest(".utterance--live .utterance__tool-name");
      if (liveToolPill) {
        const toolText = (liveToolPill.textContent || "").trim();
        if (
          liveToolPill.getAttribute("data-tool-console") === "browser" ||
          toolText.startsWith("browser_")
        ) {
          const article = liveToolPill.closest("article[data-assistant-agent-id]");
          const agent = article ? article.getAttribute("data-assistant-agent-id") || "" : "";
          event.preventDefault();
          await openBrowserModal({ agent });
          return;
        }
      }

      const chatLink = target.closest(".utterance__text--markdown a[href]");
      if (
        chatLink &&
        !event.metaKey &&
        !event.ctrlKey &&
        !event.shiftKey &&
        !event.altKey &&
        event.button === 0
      ) {
        const rawHref = (chatLink.getAttribute("href") || "").trim();
        if (rawHref) {
          let parsed = null;
          try {
            parsed = new URL(rawHref, window.location.href);
          } catch (_) {
            parsed = null;
          }
          if (
            parsed &&
            (parsed.protocol === "http:" || parsed.protocol === "https:") &&
            parsed.origin !== window.location.origin
          ) {
            const article = chatLink.closest("article[data-assistant-agent-id]");
            const agent = article ? article.getAttribute("data-assistant-agent-id") || "" : "";
            event.preventDefault();
            await openBrowserModal({ agent, url: parsed.href });
            return;
          }
        }
      }

      const dialog = browserDialog();
      if (!dialog || !dialog.open) return;

      const wasBackdrop =
        typeof isDialogBackdropClick === "function"
          ? isDialogBackdropClick(event, dialog)
          : target === dialog;
      if (wasBackdrop || target.closest("[data-browser-close]")) {
        event.preventDefault();
        closeBrowserModal(!wasBackdrop);
        if (wasBackdrop) {
          forwardMeridianBackdropClick(event, "[data-circles-browser]");
          focusComposerMessage();
        }
        return;
      }

      const resetAskBtn = target.closest("[data-browser-reset-ask]");
      if (resetAskBtn) {
        event.preventDefault();
        const box = resetAskBtn.closest("[data-browser-reset]");
        const confirmEl = box ? $("[data-browser-reset-confirm]", box) : null;
        if (confirmEl) {
          resetAskBtn.hidden = true;
          confirmEl.hidden = false;
        }
        return;
      }

      const resetKeepBtn = target.closest("[data-browser-reset-keep]");
      if (resetKeepBtn) {
        event.preventDefault();
        const box = resetKeepBtn.closest("[data-browser-reset]");
        const askEl = box ? $("[data-browser-reset-ask]", box) : null;
        const confirmEl = box ? $("[data-browser-reset-confirm]", box) : null;
        if (askEl && confirmEl) {
          confirmEl.hidden = true;
          askEl.hidden = false;
        }
        return;
      }

      const resetYesBtn = target.closest("[data-browser-reset-yes]");
      if (resetYesBtn) {
        event.preventDefault();
        const resetPath = resetYesBtn.getAttribute("data-browser-reset-path") || "";
        const consoleEl = browserConsole();
        const currentAgent = consoleEl
          ? consoleEl.getAttribute("data-browser-agent") || ""
          : "";
        if (!resetPath) return;
        resetYesBtn.setAttribute("aria-busy", "true");
        const res = await postJson(resetPath, {});
        const notice = !res.ok
          ? (res.json && res.json.detail) || "Could not reset browser profile."
          : "";
        await refreshBrowser({ agent: currentAgent, notice });
        return;
      }

      const agentBtn = target.closest(".browser__agent-pill[data-browser-agent]");
      if (agentBtn) {
        event.preventDefault();
        const nextAgent = agentBtn.getAttribute("data-browser-agent") || "";
        await Promise.all([
          refreshBrowser({ agent: nextAgent }),
          switchCosmosToAgent(nextAgent),
        ]);
      }
    });

    document.addEventListener("paste", (event) => {
      const dialog = browserDialog();
      if (!dialog || !dialog.open) return;
      const target = event.target;
      if (
        target instanceof Element &&
        (target.matches("input, textarea, select") || target.isContentEditable)
      ) {
        return;
      }
      const text = event.clipboardData ? event.clipboardData.getData("text/plain") : "";
      if (text) {
        pushHostClipboardToBrowser(text);
      }
    });

    window.addEventListener("message", async (event) => {
      if (!event.origin || event.origin !== window.location.origin) return;
      const frame = $("[data-browser-frame]", browserConsole() || document);
      if (frame && frame.contentWindow && event.source !== frame.contentWindow) return;
      const payload = event.data;
      if (!payload || typeof payload !== "object") return;
      if (payload.type === "krewos:browser-clipboard" && typeof payload.text === "string") {
        if (navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
          try {
            await navigator.clipboard.writeText(payload.text);
          } catch (_) {
            // Host clipboard write may be restricted without user activation.
          }
        }
        return;
      }
      if (payload.type === "krewos:toggle-panel") {
        if (payload.shortcut === "`" && typeof openTerminalModal === "function") {
          const termDlg = typeof terminalDialog === "function" ? terminalDialog() : null;
          if (termDlg && termDlg.open && typeof closeTerminalModal === "function") {
            closeTerminalModal();
          } else {
            await openTerminalModal({});
          }
        } else if (typeof toggleMeridianToolPanel === "function") {
          await toggleMeridianToolPanel();
        }
      }
    });
  }
