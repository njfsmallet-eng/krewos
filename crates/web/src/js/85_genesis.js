
  /* ---- genesis: preview the user's own dials and morphology in the live 3D WebGL2 viewport ---- */

  /** Same scale as the server's sigil style vars: hue as is, other dials as a 0..1 share. */
  function dialValue(input) {
    if (input.name === "hue") return input.value;
    const max = Number(input.max) || 1;
    return (Number(input.value) / max).toFixed(2);
  }

  function dialReadout(name, raw) {
    if (name === "hue") return `${raw}°`;
    if (name === "energy") {
      const desc = raw <= 33 ? "Measured" : raw <= 66 ? "Steady" : "Kinetic";
      return `${desc} · ${raw}%`;
    }
    if (name === "warmth") {
      const desc = raw <= 33 ? "Clinical" : raw <= 66 ? "Grounded" : "Empathetic";
      return `${desc} · ${raw}%`;
    }
    if (name === "rigor") {
      const desc = raw <= 33 ? "Exploratory" : raw <= 66 ? "Structured" : "Exact";
      return `${desc} · ${raw}%`;
    }
    return String(raw);
  }

  function morphologyOf(form) {
    const rank = form.getAttribute("data-genesis-rank") || "orbiter";
    const bodyInput = $("[data-genesis-body]:checked", form);
    const moonsInput = $("[data-genesis-moons]:checked", form);
    const variantInput = $("[data-genesis-variant]", form);
    const body = rank === "sun" ? null : bodyInput ? bodyInput.value : null;
    const moons =
      rank === "sun" ? null : moonsInput && moonsInput.value !== "" ? Number(moonsInput.value) : null;
    const variant = variantInput ? Math.max(0, Math.min(999, Number(variantInput.value) || 0)) : 0;
    return { rank, body, moons, variant };
  }

  function genesisSummaryText(morph, hueRaw, energyRaw) {
    const energyDesc = energyRaw <= 33 ? "Measured" : energyRaw <= 66 ? "Steady" : "Kinetic";
    const energyPart = `${energyDesc} ${energyRaw}%`;
    if (morph.rank === "sun") {
      return `Helios · Primary Star · ${hueRaw}° · ${energyPart}`;
    }
    const bodyLabel =
      morph.body === "ringed"
        ? "Ringed"
        : morph.body === "cratered"
          ? "Telluric"
          : "Gas Giant";
    const moons = morph.moons ?? 0;
    const moonsPart = moons === 0 ? "" : moons === 1 ? " · 1 moon" : ` · ${moons} moons`;
    return `${bodyLabel}${moonsPart} · ${hueRaw}° · ${energyPart}`;
  }

  function temperamentSentence(energyRaw, warmthRaw, rigorRaw) {
    const energyClause =
      energyRaw <= 33
        ? "measured, calm, and deliberate"
        : energyRaw <= 66
          ? "steady, balanced, and composed"
          : "kinetic, brisk, and proactive";
    const warmthClause =
      warmthRaw <= 33
        ? "clinical, direct, and unsentimental"
        : warmthRaw <= 66
          ? "grounded, candid, and approachable"
          : "empathetic, warm, and encouraging";
    const rigorClause =
      rigorRaw <= 33
        ? "exploratory, lateral, and adaptable"
        : rigorRaw <= 66
          ? "structured, pragmatic, and clear"
          : "rigorous, methodical, and exact";
    return `Temperament: ${energyClause} (energy ${energyRaw}/100); ${warmthClause} (warmth ${warmthRaw}/100); ${rigorClause} (rigor ${rigorRaw}/100).`;
  }

  function previewDials(form) {
    const isEdit = form.matches("[data-agent-edit-form]");
    const baseSeed = form.getAttribute("data-genesis-seed") || "";
    const nameInput = $("[data-agent-create-name]", form);
    const rawName = isEdit
      ? ($("[data-agent-edit-name]", form)?.textContent || "").trim()
      : (nameInput?.value || "").trim();
    const morph = morphologyOf(form);
    const spec = {
      mode: isEdit ? "edit" : "create",
      rank: morph.rank,
      seed: baseSeed,
    };
    let hueRaw = 180;
    let energyRaw = 50;
    let warmthRaw = 50;
    let rigorRaw = 50;
    for (const input of $$("[data-genesis-trait]", form)) {
      const value = dialValue(input);
      const rawNum = Number(input.value);
      if (input.name === "hue") hueRaw = rawNum;
      if (input.name === "energy") energyRaw = rawNum;
      if (input.name === "warmth") warmthRaw = rawNum;
      if (input.name === "rigor") rigorRaw = rawNum;
      form.style.setProperty(`--sigil-${input.name}`, value);
      spec[input.name] = Number(value);
      const label = input.closest("label");
      if (label) {
        label.setAttribute("data-dial-readout", dialReadout(input.name, rawNum));
      }
    }
    const summaryEl = $("[data-genesis-summary]", form);
    if (summaryEl) {
      summaryEl.setAttribute("data-genesis-summary", genesisSummaryText(morph, hueRaw, energyRaw));
    }
    const tempEl = $("[data-genesis-temperament]", form);
    if (tempEl) {
      tempEl.setAttribute(
        "data-genesis-temperament",
        temperamentSentence(energyRaw, warmthRaw, rigorRaw),
      );
    }
    const seedOrigin = baseSeed || rawName || "genesis";
    const morphSeed =
      typeof craftPersonaSeed === "function"
        ? craftPersonaSeed(
            seedOrigin,
            morph.rank,
            spec.rigor ?? 0.5,
            morph.body,
            morph.moons,
            morph.variant,
          )
        : seedOrigin;
    spec.morphSeed = morphSeed;
    if (!isEdit) spec.seed = morphSeed;
    orreryView()?.previewGenesis(spec);
  }

  function syncActiveGenesisPreview() {
    const editDialog = $("[data-agent-edit-dialog]");
    if (editDialog && editDialog.open) {
      const editForm = $("[data-agent-edit-form]", editDialog);
      if (editForm) {
        previewDials(editForm);
        return;
      }
    }
    const createDialog = $("[data-genesis-dialog]");
    const modalOpenNow =
      createDialog &&
      typeof createDialog.matches === "function" &&
      createDialog.matches(":modal");
    if (cosmosData("data-crew-empty") === "true" || modalOpenNow) {
      const createForm = $("[data-agent-create-form]");
      if (createForm) {
        previewDials(createForm);
        return;
      }
    }
    orreryView()?.previewGenesis(null);
  }

  /** Persona dials and morphology overrides of `form`, as the API reads them. */
  function personaOf(form) {
    const persona = {};
    for (const input of $$("[data-genesis-trait]", form)) persona[input.name] = Number(input.value);
    const morph = morphologyOf(form);
    if (morph.body) persona.body = morph.body;
    if (morph.moons !== null) persona.moons = morph.moons;
    if (morph.variant > 0) persona.variant = morph.variant;
    return persona;
  }

  async function optimizeProfile(form, button) {
    const path = form.getAttribute("data-genesis-optimize-path") || "/api/agents/optimize-profile";
    const isEdit = form.matches("[data-agent-edit-form]");
    const nameInput = $("[data-agent-create-name]", form);
    const titleInput = $("input[name=\"title\"]", form);
    const descInput = $("textarea[name=\"description\"]", form);
    const rawName = isEdit
      ? ($("[data-agent-edit-name]", form)?.textContent || "").trim()
      : (nameInput?.value || "").trim();
    const persona = personaOf(form);
    const body = {
      name: rawName,
      title: (titleInput?.value || "").trim(),
      description: (descInput?.value || "").trim(),
      rank: form.getAttribute("data-genesis-rank") || "orbiter",
      energy: persona.energy ?? 50,
      warmth: persona.warmth ?? 50,
      rigor: persona.rigor ?? 50,
    };
    button.disabled = true;
    button.setAttribute("aria-busy", "true");
    try {
      const reply = await postJson(path, body);
      if (reply.ok && reply.json) {
        if (titleInput && typeof reply.json.title === "string") {
          titleInput.value = reply.json.title;
          pulse(titleInput, "data-optimized");
        }
        if (descInput && typeof reply.json.description === "string") {
          descInput.value = reply.json.description;
          pulse(descInput, "data-optimized");
        }
        previewDials(form);
      }
    } finally {
      button.disabled = false;
      button.removeAttribute("aria-busy");
    }
  }

  function clearGenesisCreateError(form) {
    if (!form) return;
    for (const alert of $$("[data-agent-create-error]", form)) {
      alert.hidden = true;
    }
    $("[data-agent-create-name]", form)?.removeAttribute("aria-invalid");
  }

  function showGenesisCreateError(form, reply) {
    clearGenesisCreateError(form);
    const apiError = reply && reply.json ? reply.json.error : "";
    let kind = "rejected";
    if (reply && (reply.status === 409 || apiError === "agent_name_taken")) {
      kind = "name-taken";
    } else if (reply && reply.status === 503) {
      kind = "unavailable";
    }
    const alert =
      $(`[data-agent-create-error="${kind}"]`, form) ||
      $("[data-agent-create-error=\"rejected\"]", form);
    if (!alert) return false;
    alert.hidden = false;
    if (kind === "name-taken" || apiError === "invalid_name") {
      const nameInput = $("[data-agent-create-name]", form);
      if (nameInput) {
        nameInput.setAttribute("aria-invalid", "true");
        nameInput.focus();
        if (typeof nameInput.select === "function") nameInput.select();
      }
    }
    if (typeof alert.scrollIntoView === "function") {
      alert.scrollIntoView({ block: "nearest" });
    }
    return true;
  }

  async function giveBirth(form) {
    const data = new FormData(form);
    const body = { name: String(data.get("name") || "") };
    for (const key of ["title", "description"]) {
      const value = String(data.get(key) || "");
      if (value) body[key] = value;
    }
    body.persona = personaOf(form);
    clearGenesisCreateError(form);
    form.setAttribute("aria-busy", "true");
    const reply = await postJson(form.getAttribute("data-agent-create-post-path") || "", body);
    form.removeAttribute("aria-busy");
    if (!reply.ok) {
      if (!showGenesisCreateError(form, reply)) form.submit();
      return;
    }
    const id = reply.json ? reply.json.id : null;
    if (typeof id !== "string" || !(await navigate(`/?agent=${encodeURIComponent(id)}`, "push"))) {
      form.submit();
      return;
    }
    orreryView()?.pulseBody(id, 1.2);
  }

  /** Reshape an existing agent (never its name: fixed at genesis); a refusal keeps the dialog open
   * with the server-written alert. */
  async function reshape(form) {
    const data = new FormData(form);
    const body = {
      title: String(data.get("title") || ""),
      description: String(data.get("description") || ""),
      persona: personaOf(form),
    };
    const refused = $("[data-agent-edit-error]", form);
    if (refused) refused.hidden = true;
    form.setAttribute("aria-busy", "true");
    const reply = await sendJson("PATCH", form.getAttribute("data-agent-edit-path") || "", body);
    form.removeAttribute("aria-busy");
    if (!reply.ok) {
      if (refused) refused.hidden = false;
      refused?.scrollIntoView({ block: "nearest" });
      return;
    }
    const agentId = form.getAttribute("data-genesis-seed") || "";
    form.closest("dialog")?.close();
    await refreshView();
    orreryView()?.pulseBody(agentId, 1.2);
  }

  function openReshape() {
    const dialog = $("[data-agent-edit-dialog]");
    if (!dialog || typeof dialog.showModal !== "function") return;
    if (typeof closeOtherConsoles === "function") closeOtherConsoles("[data-agent-edit-dialog]");
    dialog.showModal();
    const form = $("[data-agent-edit-form]", dialog);
    if (form) previewDials(form);
    const title = $("input[name=\"title\"]", dialog);
    if (title) title.focus();
  }

  /** Fading is asked twice: the first press only reveals the question, "Keep" is focused. */
  function askFade(fade, asking) {
    const ask = $("[data-agent-fade-ask]", fade);
    const confirm = $("[data-agent-fade-confirm]", fade);
    if (ask) ask.hidden = asking;
    if (confirm) confirm.hidden = !asking;
    const focus = asking ? $("[data-agent-fade-keep]", fade) : ask;
    if (focus) focus.focus();
  }

  async function fade(fadeZone) {
    const refused = $("[data-agent-fade-refused]", fadeZone);
    if (refused) refused.hidden = true;
    const deletePath = fadeZone.getAttribute("data-agent-delete-path") || "";
    const reply = await sendJson("DELETE", deletePath);
    if (!reply.ok) {
      askFade(fadeZone, false);
      if (refused) refused.hidden = false;
      refused?.scrollIntoView({ block: "nearest" });
      return;
    }
    const pathMatch = /\/api\/agents\/([^/?#]+)$/.exec(deletePath);
    let agentId = "";
    if (pathMatch) {
      try {
        agentId = decodeURIComponent(pathMatch[1]);
      } catch (_) {}
    }
    if (!agentId && cosmosData("data-view") === "intimate") {
      agentId = cosmosData("data-view-id");
    }
    if (agentId && typeof clearComposerDraftForAgent === "function") {
      clearComposerDraftForAgent(agentId);
    }
    fadeZone.closest("dialog")?.close();
    await navigate("/", "push");
  }

  /* With a crew present, the ritual opens its server-rendered dialog as a modal: the browser
   * traps focus and Esc closes it. Closing restores the inline, folded ritual. */
  let genesisReopening = false;

  function openGenesis(ritual) {
    const dialog = $("[data-genesis-dialog]", ritual);
    if (!dialog) return false;
    const form = $("[data-agent-create-form]", dialog);
    clearGenesisCreateError(form);
    if (cosmosData("data-crew-empty") === "true") {
      ritual.open = true;
      if (form) previewDials(form);
      const name = $("[data-agent-create-name]", dialog);
      if (name) name.focus();
      return true;
    }
    if (typeof dialog.showModal !== "function") return false;
    if (typeof closeOtherConsoles === "function") closeOtherConsoles("[data-genesis-dialog]");
    ritual.open = true;
    $("[data-circles-create] > summary")?.setAttribute("data-tool-open", "");
    if (dialog.open) {
      genesisReopening = true;
      dialog.close();
    }
    dialog.showModal();
    const close = $("[data-genesis-close]", dialog);
    if (close) close.hidden = false;
    if (form) previewDials(form);
    const name = $("[data-agent-create-name]", dialog);
    if (name) name.focus();
    return true;
  }

  function foldGenesis(dialog) {
    if (genesisReopening) {
      genesisReopening = false;
      return;
    }
    clearGenesisCreateError($("[data-agent-create-form]", dialog));
    const close = $("[data-genesis-close]", dialog);
    if (close) close.hidden = true;
    dialog.show();
    const ritual = dialog.closest("details");
    if (!ritual) return;
    if (cosmosData("data-crew-empty") === "true") {
      ritual.open = true;
      syncActiveGenesisPreview();
      return;
    }
    ritual.open = false;
    $("[data-circles-create] > summary")?.removeAttribute("data-tool-open");
    syncActiveGenesisPreview();
    if (!focusComposerMessage()) {
      const summary = $("[data-circles-create] > summary") || $("summary", ritual);
      if (summary) summary.focus();
    }
  }

  function wireGenesis() {
    syncActiveGenesisPreview();
    document.addEventListener("click", (event) => {
      const target = event.target instanceof Element ? event.target : null;
      if (!target) return;
      const reroll = target.closest("[data-genesis-reroll]");
      if (reroll) {
        const form = reroll.closest("[data-genesis-form]");
        const variantInput = form ? $("[data-genesis-variant]", form) : null;
        if (form && variantInput) {
          variantInput.value = String(((Number(variantInput.value) || 0) + 1) % 1000);
          previewDials(form);
        }
        return;
      }
      const optimizeBtn = target.closest("[data-genesis-optimize]");
      if (optimizeBtn) {
        const form = optimizeBtn.closest("[data-genesis-form]");
        if (form && !optimizeBtn.disabled) optimizeProfile(form, optimizeBtn);
        return;
      }
      if (target.closest("[data-agent-edit]")) {
        openReshape();
        return;
      }
      const reshaping = target.closest("[data-agent-edit-dialog]");
      if (reshaping) {
        // A click on the backdrop lands on the dialog itself.
        const wasBackdrop =
          typeof isDialogBackdropClick === "function"
            ? isDialogBackdropClick(event, reshaping)
            : target === reshaping;
        if (wasBackdrop || target.closest("[data-agent-edit-close]")) {
          reshaping.close();
          if (wasBackdrop && typeof forwardMeridianBackdropClick === "function") {
            forwardMeridianBackdropClick(event, "");
          }
          focusComposerMessage();
          return;
        }
        const fadeZone = target.closest("[data-agent-fade]");
        if (fadeZone && target.closest("[data-agent-fade-ask]")) askFade(fadeZone, true);
        else if (fadeZone && target.closest("[data-agent-fade-keep]")) askFade(fadeZone, false);
        else if (fadeZone && target.closest("[data-agent-fade-yes]")) fade(fadeZone);
        return;
      }
      const summary = target.closest("[data-genesis] summary");
      const ritual = summary ? summary.closest("details") : null;
      if (ritual) {
        if (cosmosData("data-crew-empty") === "true") {
          event.preventDefault();
          ritual.open = true;
          return;
        }
        if (!ritual.open && $("[data-constellation] [data-agent-id]")) {
          if (openGenesis(ritual)) event.preventDefault();
          return;
        }
      }
      const dialog = target.closest("[data-genesis-dialog]");
      // A click on the backdrop lands on the dialog itself; an empty crew keeps genesis open inline.
      const wasBackdrop =
        Boolean(dialog) &&
        (typeof isDialogBackdropClick === "function"
          ? isDialogBackdropClick(event, dialog)
          : target === dialog);
      if (
        dialog &&
        cosmosData("data-crew-empty") !== "true" &&
        (wasBackdrop || target.closest("[data-genesis-close]"))
      ) {
        dialog.close();
        if (wasBackdrop && typeof forwardMeridianBackdropClick === "function") {
          forwardMeridianBackdropClick(event, "[data-circles-create]");
        }
        focusComposerMessage();
      }
    });
    document.addEventListener(
      "toggle",
      (event) => {
        const ritual = event.target;
        if (
          ritual instanceof HTMLDetailsElement &&
          ritual.id === "genesis-ritual" &&
          !ritual.open &&
          cosmosData("data-crew-empty") === "true"
        ) {
          ritual.open = true;
        }
      },
      true,
    );
    document.addEventListener(
      "close",
      (event) => {
        const dialog = event.target;
        if (!(dialog instanceof HTMLDialogElement)) return;
        if (dialog.matches("[data-genesis-dialog]")) foldGenesis(dialog);
        else if (dialog.matches("[data-agent-edit-dialog]")) {
          syncActiveGenesisPreview();
          focusComposerMessage();
        }
      },
      true,
    );
    document.addEventListener("input", (event) => {
      const input = event.target;
      if (!(input instanceof HTMLInputElement) && !(input instanceof HTMLTextAreaElement)) return;
      const form = input.closest("[data-genesis-form]");
      if (!form) return;
      if (form.matches("[data-agent-create-form]")) {
        clearGenesisCreateError(form);
      }
      if (
        input instanceof HTMLInputElement &&
        (input.matches("[data-genesis-trait], [data-genesis-body], [data-genesis-moons], [data-agent-create-name]") ||
          input.name === "title")
      ) {
        previewDials(form);
      }
    });
    document.addEventListener("change", (event) => {
      const input = event.target;
      if (!(input instanceof HTMLInputElement)) return;
      const form = input.closest("[data-genesis-form]");
      if (!form) return;
      if (input.matches("[data-genesis-body], [data-genesis-moons]")) {
        previewDials(form);
      }
    });
    document.addEventListener("submit", (event) => {
      const form = event.target;
      if (!(form instanceof HTMLFormElement) || !form.matches("[data-genesis-form]")) return;
      event.preventDefault();
      if (form.matches("[data-agent-edit-form]")) reshape(form);
      else giveBirth(form);
    });
  }
