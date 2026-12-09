
  /* ---- souffle: the composer form, posted as JSON to /api/turns when the script runs ---- */

  function isUpstreamTurnFailure(error) {
    return typeof error === "string" && error.startsWith("upstream_");
  }

  /** Server-written words carried by the stream section in `attribute`. */
  function streamWords(attribute) {
    return streamRegion()?.getAttribute(attribute) || "";
  }

  /** Mark a live user line when the turn failed upstream (502 only). */
  function markUserUtteranceFailed(article, turnStatus) {
    if (!article) return;
    article.classList.add("utterance--failed");
    article.setAttribute("data-turn-status", turnStatus);
    article.removeAttribute("data-pending");
    if (article.querySelector(".utterance__failed")) return;
    const label = document.createElement("span");
    label.className = "utterance__failed";
    label.textContent = streamWords("data-stream-failed-label");
    // Same place as the server's line: after the hidden speaker, before images and words.
    const anchor = $(".utterance__attachments", article) || $(".utterance__text", article);
    if (anchor) article.insertBefore(label, anchor);
    else article.append(label);
  }

  function appendUserAttachmentStrip(article, attachmentIds) {
    if (!attachmentIds || !attachmentIds.length) return;
    const strip = document.createElement("div");
    strip.className = "utterance__attachments";
    strip.setAttribute("data-attachment-count", String(attachmentIds.length));
    const label = streamWords("data-stream-image-label");
    attachmentIds.forEach((id, index) => {
      const rawId = String(id ?? "");
      if (!rawId) return;
      const path = `/api/attachments/${encodeURIComponent(rawId)}`;
      const link = document.createElement("a");
      link.className = "utterance__attachment-link";
      link.href = path;
      link.target = "_blank";
      link.rel = "noopener";
      const img = document.createElement("img");
      img.className = "utterance__attachment-img";
      img.src = path;
      img.setAttribute("data-attachment-id", rawId);
      img.alt = `${label} ${index + 1}`.trim();
      link.append(img);
      strip.append(link);
    });
    article.append(strip);
  }

  /** Build a user utterance row (optimistic `data-pending` or persisted `data-user-message`). */
  function buildUserUtteranceArticle({ stream, messageId, body, attachmentIds, pending }) {
    const article = document.createElement("article");
    article.className = "utterance utterance--user";
    if (messageId) article.setAttribute("data-message-id", messageId);
    if (pending) article.setAttribute("data-pending", "");
    else {
      article.setAttribute("data-user-message", "");
      article.setAttribute("data-chat-turn", "");
    }
    const speaker = document.createElement("h3");
    speaker.className = "utterance__speaker sr-only";
    speaker.textContent = streamWords("data-stream-user-label");
    article.append(speaker);
    appendUserAttachmentStrip(article, attachmentIds);
    if (String(body ?? "").trim()) {
      const text = document.createElement("p");
      text.className = "utterance__text";
      text.textContent = body;
      article.append(text);
    }
    stream.append(article);
    stream.setAttribute("data-stream-empty", "false");
    settleScroll();
    return article;
  }

  function finalizeUserUtterance(article) {
    if (!article) return;
    article.removeAttribute("data-pending");
    article.setAttribute("data-user-message", "");
    article.setAttribute("data-chat-turn", "");
  }

  /** Per-thread `message_id`s removed via `message.user_removed` (cleared on thread change). */
  const removedUserMessageIds = new Map();
  let removedUserMessageOpenThread = "";

  function tombstonesForThread(threadId) {
    let set = removedUserMessageIds.get(threadId);
    if (!set) {
      set = new Set();
      removedUserMessageIds.set(threadId, set);
    }
    return set;
  }

  function isUserMessageTombstoned(threadId, messageId) {
    if (!threadId || !messageId) return false;
    return tombstonesForThread(threadId).has(messageId);
  }

  function addUserMessageTombstone(threadId, messageId) {
    if (!threadId || !messageId) return;
    tombstonesForThread(threadId).add(messageId);
  }

  function clearUserMessageTombstonesForThread(threadId) {
    if (threadId) removedUserMessageIds.delete(threadId);
  }

  function syncUserMessageTombstonesForOpenThread(threadId) {
    if (threadId === removedUserMessageOpenThread) return;
    if (removedUserMessageOpenThread) {
      clearUserMessageTombstonesForThread(removedUserMessageOpenThread);
    }
    removedUserMessageOpenThread = threadId;
  }

  function souffleComposerForm() {
    return document.querySelector("form[data-souffle]");
  }

  function openThreadId(form) {
    const fromForm =
      form instanceof HTMLFormElement && form.matches("[data-souffle]")
        ? form
        : form
          ? $(form.matches?.("[data-souffle]") ? form : "[data-souffle]", form)
          : null;
    const souffle = fromForm || document.querySelector("form[data-souffle]");
    const threadId = souffle?.getAttribute("data-composer-thread-id") || "";
    syncUserMessageTombstonesForOpenThread(threadId);
    return threadId;
  }

  function userMessageBelongsHere(event, form) {
    const open = openThreadId(form);
    if (open) return event.thread_id === open;
    const circle = new URLSearchParams(viewSearch()).get("circle");
    return circle ? event.thread_id === circle : false;
  }

  function removeUserMessageRows(stream, messageId) {
    if (!stream || !messageId) return;
    for (const row of $$("[data-user-message]", stream)) {
      if (row.getAttribute("data-message-id") === messageId) row.remove();
    }
    for (const row of $$("[data-pending]", stream)) {
      if (row.getAttribute("data-message-id") === messageId) row.remove();
    }
  }

  /** Same shape as `utteranceSignature` over a rendered row. */
  function userMessageSignatureFromEvent(event) {
    const ids = (event.attachments || []).map((att) => att.id).join("\0");
    return `${event.body}\0${ids}`;
  }

  function linkPendingToUserMessage(pending, messageId, form) {
    if (!messageId) return;
    const threadId = openThreadId(form);
    if (isUserMessageTombstoned(threadId, messageId)) {
      if (pending) pending.remove();
      return;
    }
    const stream = streamRegion();
    if (!stream) return;
    const existing = $(`[data-user-message][data-message-id="${cssEscape(messageId)}"]`, stream);
    if (existing) {
      if (pending && existing !== pending) pending.remove();
      return;
    }
    if (!pending) return;
    pending.setAttribute("data-message-id", messageId);
    finalizeUserUtterance(pending);
  }

  /** Live user line from `message.user` (other clients or after commit). */
  function applyUserMessage(event) {
    const form = souffleComposerForm();
    if (!userMessageBelongsHere(event, form)) return;
    if (isUserMessageTombstoned(event.thread_id, event.message_id)) return;
    const stream = streamRegion();
    if (!stream || !event.message_id) return;
    const messageId = event.message_id;

    const persisted = $(`[data-user-message][data-message-id="${cssEscape(messageId)}"]`, stream);
    if (persisted) return;

    const pendingById = $(`[data-pending][data-message-id="${cssEscape(messageId)}"]`, stream);
    if (pendingById) {
      finalizeUserUtterance(pendingById);
      return;
    }

    const signature = userMessageSignatureFromEvent(event);
    for (const pending of $$("[data-pending]", stream)) {
      if (pending.getAttribute("data-message-id")) continue;
      if (utteranceSignature(pending) === signature) {
        pending.setAttribute("data-message-id", messageId);
        finalizeUserUtterance(pending);
        return;
      }
    }

    const attachmentIds = (event.attachments || []).map((att) => att.id);
    buildUserUtteranceArticle({
      stream,
      messageId,
      body: event.body,
      attachmentIds,
      pending: false,
    });
  }

  function applyUserMessageRemoved(event) {
    const form = souffleComposerForm();
    if (!userMessageBelongsHere(event, form)) return;
    if (!event.message_id) return;
    addUserMessageTombstone(event.thread_id, event.message_id);
    const stream = streamRegion();
    if (!stream) return;
    removeUserMessageRows(stream, event.message_id);
    if (!stream.children.length) stream.setAttribute("data-stream-empty", "true");
  }

  function rootUserMessageIdFromTurnWire(wire) {
    if (!wire || typeof wire.user_message_id !== "string") return "";
    return wire.user_message_id;
  }

  /**
   * Tell the user a send failed: an upstream 502 marks the preview, a refusal drops it, and the
   * error picks the composer notice or the server-built banner. A persisted row keeps its line.
   */
  async function reportTurnError(form, reply, pending, persisted) {
    const apiError = reply.json && reply.json.error;
    if (reply.status === 502 && isUpstreamTurnFailure(apiError) && pending) {
      markUserUtteranceFailed(pending, apiError);
    } else if (pending && !persisted) {
      pending.remove();
    }
    if (persisted && !apiError) return;
    if (apiError === "too_many_attachments") {
      showComposerAttachmentNotice(form, composerNoticeText(form, "too-many"));
    } else if (apiError === "attachments_too_large") {
      showComposerAttachmentNotice(form, composerNoticeText(form, "too-heavy"));
    } else if (apiError === "unknown_attachment") {
      showComposerAttachmentNotice(form, composerNoticeText(form, "unknown"));
    } else if (apiError === "upstream_rejected_images") {
      await showRejection(form.getAttribute("data-ui-upstream-rejected-images-href") || "");
    } else {
      const rejectedHref =
        apiError === "turn_in_progress"
          ? form.getAttribute("data-ui-turn-in-progress-href") || ""
          : apiError === "missing_byok"
            ? form.getAttribute("data-ui-missing-byok-href") || ""
            : form.getAttribute("data-ui-rejected-href") || "";
      await showRejection(rejectedHref);
    }
  }

  /**
   * The user's own words, shown until the server's stream includes them; sending pins the end.
   * Trimmed as the server stores them, so the preview and the stored row read the same.
   */
  function previewOwnWords(stream, message, attachmentIds) {
    if (!stream) return null;
    const article = buildUserUtteranceArticle({
      stream,
      messageId: "",
      body: message.trim(),
      attachmentIds,
      pending: true,
    });
    pinStream();
    return article;
  }

  const dismissedSkillQueries = new WeakMap();
  const openSlashForms = new WeakSet();

  function isValidSkillSlug(slug) {
    return Boolean(slug) && slug.length <= 64 && /^[a-zA-Z0-9_-]+$/.test(slug);
  }

  function parseComposerSkillDraft(draft) {
    const raw = String(draft ?? "");
    const trimmed = raw.trim();
    if (!trimmed.startsWith("/")) return { skillId: null, message: raw };
    const afterSlash = trimmed.slice(1);
    if (!afterSlash) return { skillId: null, message: "" };
    const firstToken = afterSlash.split(/\s+/)[0] || "";
    if (!isValidSkillSlug(firstToken)) return { skillId: null, message: raw };
    return { skillId: firstToken, message: trimmed };
  }

  function extractActiveSlashQuery(draft) {
    const leadingTrimmed = String(draft ?? "").replace(/^\s+/, "");
    if (!leadingTrimmed.startsWith("/")) return null;
    const afterSlash = leadingTrimmed.slice(1);
    if (/\s/.test(afterSlash)) return null;
    if (afterSlash.length > 64) return null;
    if (afterSlash.length > 0 && !/^[a-zA-Z0-9_-]+$/.test(afterSlash)) return null;
    return afterSlash;
  }

  function composerSkillsMenu(form) {
    return form ? $("[data-composer-skills]", form) : null;
  }

  function composerSkillOptions(menu) {
    return menu ? $$("[data-composer-skill]", menu) : [];
  }

  function visibleComposerSkillOptions(menu) {
    return composerSkillOptions(menu).filter((opt) => !opt.hasAttribute("hidden"));
  }

  function isComposerSkillsMenuOpen(form) {
    const menu = composerSkillsMenu(form);
    if (!menu || menu.hasAttribute("hidden")) return false;
    return visibleComposerSkillOptions(menu).length > 0;
  }

  function setActiveComposerSkillOption(menu, target) {
    for (const opt of composerSkillOptions(menu)) {
      if (opt === target && !opt.hasAttribute("hidden")) {
        opt.setAttribute("data-chosen", "");
        opt.setAttribute("aria-selected", "true");
      } else {
        opt.removeAttribute("data-chosen");
        opt.setAttribute("aria-selected", "false");
      }
    }
  }

  function buildComposerSkillOption(skill) {
    const id = String(skill.id || "");
    const desc = String(skill.description || "");
    const members = Array.isArray(skill.member_names) ? skill.member_names.join(" · ") : "";
    const button = document.createElement("button");
    button.type = "button";
    button.className = "souffle__skill";
    button.setAttribute("role", "option");
    button.setAttribute("aria-selected", "false");
    button.setAttribute("data-composer-skill", id);
    button.setAttribute("data-skill-description", desc);
    button.setAttribute("data-skill-members", members);
    const head = document.createElement("span");
    head.className = "souffle__skill-head";
    const name = document.createElement("span");
    name.className = "souffle__skill-name";
    name.textContent = `/${id}`;
    head.append(name);
    if (members) {
      const membersEl = document.createElement("span");
      membersEl.className = "souffle__skill-members";
      membersEl.textContent = members;
      head.append(membersEl);
    }
    const descEl = document.createElement("span");
    descEl.className = "souffle__skill-desc";
    descEl.textContent = desc;
    button.append(head);
    button.append(descEl);
    return button;
  }

  function closeComposerSkillsMenu(form) {
    const menu = composerSkillsMenu(form);
    if (!menu) return;
    menu.setAttribute("hidden", "");
    setActiveComposerSkillOption(menu, null);
  }

  function dismissComposerSkillsMenu(form) {
    const field = $("[data-composer-message]", form);
    const query = field ? extractActiveSlashQuery(field.value) : null;
    if (query !== null) dismissedSkillQueries.set(form, query);
    closeComposerSkillsMenu(form);
  }

  function skillMatchTier(opt, lowerQuery) {
    if (!lowerQuery) return 0;
    const id = (opt.getAttribute("data-composer-skill") || "").toLowerCase();
    const desc = (opt.getAttribute("data-skill-description") || "").toLowerCase();
    if (id.startsWith(lowerQuery)) return 0;
    if (id.includes(lowerQuery)) return 1;
    if (desc.includes(lowerQuery)) return 2;
    return -1;
  }

  async function refreshComposerSkills(form) {
    if (typeof getJson !== "function") return;
    const basePath = form.getAttribute("data-composer-skills-path") || "/api/skills";
    const threadId = form.getAttribute("data-composer-thread-id") || "";
    const agentId = form.getAttribute("data-composer-agent-id") || "";
    const queryParam = agentId
      ? `agent=${encodeURIComponent(agentId)}`
      : threadId
        ? `circle=${encodeURIComponent(threadId)}`
        : "";
    if (!queryParam) return;
    const reply = await getJson(`${basePath}?${queryParam}`);
    if (!reply || !reply.ok || !reply.json || !Array.isArray(reply.json.skills)) return;
    const menu = composerSkillsMenu(form);
    if (!menu) return;
    const activeId =
      composerSkillOptions(menu)
        .find((opt) => opt.hasAttribute("data-chosen"))
        ?.getAttribute("data-composer-skill") || "";
    const nextNodes = reply.json.skills
      .filter((skill) => skill && isValidSkillSlug(String(skill.id || "")))
      .map((skill) => {
        const node = buildComposerSkillOption(skill);
        if (String(skill.id) === activeId) {
          node.setAttribute("data-chosen", "");
          node.setAttribute("aria-selected", "true");
        }
        return node;
      });
    menu.replaceChildren(...nextNodes);
    filterComposerSkillsMenu(form);
  }

  function filterComposerSkillsMenu(form) {
    const field = $("[data-composer-message]", form);
    const menu = composerSkillsMenu(form);
    if (!field || !menu) return;
    const query = extractActiveSlashQuery(field.value);
    if (query === null) {
      openSlashForms.delete(form);
      dismissedSkillQueries.delete(form);
      closeComposerSkillsMenu(form);
      return;
    }
    if (dismissedSkillQueries.get(form) === query) {
      closeComposerSkillsMenu(form);
      return;
    }
    dismissedSkillQueries.delete(form);
    const lower = query.toLowerCase();
    const options = composerSkillOptions(menu);
    const scored = options.map((opt) => ({
      opt,
      id: opt.getAttribute("data-composer-skill") || "",
      tier: skillMatchTier(opt, lower),
    }));
    scored.sort((a, b) => {
      const ta = a.tier < 0 ? 99 : a.tier;
      const tb = b.tier < 0 ? 99 : b.tier;
      if (ta !== tb) return ta - tb;
      return a.id.localeCompare(b.id);
    });
    const prevChosen = options.find((opt) => opt.hasAttribute("data-chosen")) || null;
    menu.replaceChildren(...scored.map((entry) => entry.opt));
    for (const entry of scored) {
      if (entry.tier < 0) entry.opt.setAttribute("hidden", "");
      else entry.opt.removeAttribute("hidden");
    }
    const visible = visibleComposerSkillOptions(menu);
    if (!visible.length) {
      closeComposerSkillsMenu(form);
      return;
    }
    menu.removeAttribute("hidden");
    const nextChosen = prevChosen && visible.includes(prevChosen) ? prevChosen : visible[0];
    setActiveComposerSkillOption(menu, nextChosen);
  }

  function updateComposerSkillsMenu(form) {
    const field = $("[data-composer-message]", form);
    if (!field) return;
    const query = extractActiveSlashQuery(field.value);
    if (query !== null && !openSlashForms.has(form)) {
      openSlashForms.add(form);
      refreshComposerSkills(form);
    }
    filterComposerSkillsMenu(form);
  }

  function moveComposerSkillSelection(form, delta) {
    const menu = composerSkillsMenu(form);
    if (!menu) return false;
    const visible = visibleComposerSkillOptions(menu);
    if (!visible.length) return false;
    const currentIdx = visible.findIndex((opt) => opt.hasAttribute("data-chosen"));
    const nextIdx =
      currentIdx < 0
        ? 0
        : (currentIdx + delta + visible.length) % visible.length;
    setActiveComposerSkillOption(menu, visible[nextIdx]);
    return true;
  }

  function completeComposerSkill(form, skillId) {
    const field = $("[data-composer-message]", form);
    if (!field || !isValidSkillSlug(skillId)) return false;
    field.value = `/${skillId} `;
    if (typeof composerSaveDraftText === "function") composerSaveDraftText(form, field.value);
    openSlashForms.delete(form);
    dismissedSkillQueries.delete(form);
    closeComposerSkillsMenu(form);
    syncComposerSubmitState(form);
    field.focus();
    if (typeof field.setSelectionRange === "function" && typeof field.value === "string") {
      const end = field.value.length;
      try {
        field.setSelectionRange(end, end);
      } catch (_) {}
    }
    return true;
  }

  function completeActiveComposerSkill(form) {
    const menu = composerSkillsMenu(form);
    if (!menu || menu.hasAttribute("hidden")) return false;
    const visible = visibleComposerSkillOptions(menu);
    if (!visible.length) return false;
    const chosen = visible.find((opt) => opt.hasAttribute("data-chosen")) || visible[0];
    const skillId = chosen.getAttribute("data-composer-skill") || "";
    return completeComposerSkill(form, skillId);
  }

  function isDirectComposer(form) {
    const kind = form.getAttribute("data-composer-thread-kind") || "";
    if (kind === "group") return false;
    if (kind === "agent") return true;
    const threadId = form.getAttribute("data-composer-thread-id") || "";
    const agentId = form.getAttribute("data-composer-agent-id") || "";
    return Boolean(agentId) && !threadId;
  }

  function composerStopBody(form) {
    const threadId = form.getAttribute("data-composer-thread-id") || "";
    const agentId = form.getAttribute("data-composer-agent-id") || "";
    if (isDirectComposer(form) && agentId) return { agent_id: agentId };
    if (threadId && !agentId) return { thread_id: threadId };
    if (agentId && !threadId) return { agent_id: agentId };
    if (threadId && agentId) return { thread_id: threadId, agent_id: agentId };
    return null;
  }

  async function stopTurn(form) {
    if (!form) return;
    if (typeof composerIsStopInFlight === "function" && composerIsStopInFlight(form)) return;
    const stopBody = composerStopBody(form);
    if (!stopBody) return;
    const stopPath = form.getAttribute("data-composer-stop-path") || "/api/turns/stop";
    if (typeof composerSetStopInFlight === "function") composerSetStopInFlight(form, true);
    try {
      const reply = await postJson(stopPath, stopBody);
      if (reply && reply.ok) {
        form.removeAttribute("data-composer-turn-active");
        if (typeof syncComposerSendingLock === "function") syncComposerSendingLock(form);
      }
    } finally {
      if (typeof composerSetStopInFlight === "function") composerSetStopInFlight(form, false);
    }
    await refreshStream();
  }

  /**
   * Send the draft. It leaves the composer at once (a DM reply can take a while); a refusal puts
   * it back into the composer on the page then, since a rejection banner re-renders the view.
   */
  async function breathe(form) {
    const field = $("[data-composer-message]", form);
    const rawMessage = field ? field.value : "";
    const attachmentIds = composerAttachmentIds(form);
    const liveTurn =
      typeof composerHasLiveTurn === "function" && composerHasLiveTurn(form);
    const stopping =
      typeof composerIsStopInFlight === "function" && composerIsStopInFlight(form);
    if (
      composerAttachmentsUploading(form) ||
      stopping ||
      (composerIsSendInFlight(form) && !liveTurn)
    ) {
      return;
    }
    const parsed = parseComposerSkillDraft(rawMessage);
    const message = parsed.message;
    const ticket = composerIssueSendTicketForDraft(message, attachmentIds.length);
    if (ticket == null) return;
    openSlashForms.delete(form);
    dismissedSkillQueries.delete(form);
    closeComposerSkillsMenu(form);
    const threadId = form.getAttribute("data-composer-thread-id") || "";
    const agentId = form.getAttribute("data-composer-agent-id") || "";
    const body = threadId
      ? { thread_id: threadId, message }
      : { agent_id: agentId, message };
    if (parsed.skillId) body.skill_id = parsed.skillId;
    if (attachmentIds.length) body.attachment_ids = attachmentIds;
    const pending = previewOwnWords(streamRegion(), message, attachmentIds);
    const draft = composerTakeDraft(form);
    if (typeof composerTriggerLaunchGlide === "function") composerTriggerLaunchGlide(form);
    composerSetSendInFlight(form, true);
    let reply;
    try {
      if (liveTurn && isDirectComposer(form)) {
        const stopPath = form.getAttribute("data-composer-stop-path") || "/api/turns/stop";
        const stopBody = composerStopBody(form);
        if (stopBody) {
          await postJson(stopPath, stopBody);
        }
        form.removeAttribute("data-composer-turn-active");
      }
      composerSetLaunchBusy(form, true);
      reply = await postJson(form.getAttribute("data-composer-post-path") || "", body);
    } finally {
      composerSetSendInFlight(form, false);
    }
    const userMessageId = rootUserMessageIdFromTurnWire(reply.json);
    if (userMessageId || reply.ok) {
      composerReleaseDraft(draft);
      if (reply.ok && composerShouldClearNoticeAfterSuccessfulSend(ticket)) clearComposerNotice();
      if (pending) linkPendingToUserMessage(pending, userMessageId, form);
      if (!reply.ok) await reportTurnError(form, reply, pending, true);
      await refreshStream();
      return;
    }
    await reportTurnError(form, reply, pending, false);
    const live = souffleComposerForm();
    if (live && composerHoldsDraftConversation(live, draft)) composerRestoreDraft(live, draft);
    else if (typeof composerRestoreDraftToConversation === "function") {
      composerRestoreDraftToConversation(draft);
    } else composerReleaseDraft(draft);
  }

  async function retryFailedTurn(form) {
    const path = form.getAttribute("data-retry-api-path") || "";
    if (!path || form.getAttribute("aria-busy") === "true") return;
    form.setAttribute("aria-busy", "true");
    try {
      await postJson(path, {});
    } finally {
      form.removeAttribute("aria-busy");
    }
    await refreshStream();
  }

  onEvent("message.user", applyUserMessage);
  onEvent("message.user_removed", applyUserMessageRemoved);

  function wireSouffle() {
    document.addEventListener("submit", (event) => {
      const form = event.target;
      if (!(form instanceof HTMLFormElement)) return;
      if (form.matches("[data-turn-retry]")) {
        event.preventDefault();
        retryFailedTurn(form);
        return;
      }
      if (!form.matches("[data-souffle]")) return;
      event.preventDefault();
      if (
        event.submitter &&
        typeof event.submitter.matches === "function" &&
        event.submitter.matches("[data-composer-stop]")
      ) {
        stopTurn(form);
        return;
      }
      breathe(form);
    });
    document.addEventListener("input", (event) => {
      const field = event.target;
      if (!(field instanceof HTMLTextAreaElement) || !field.matches("[data-composer-message]")) return;
      const form = field.form || field.closest("form[data-souffle]");
      if (form) updateComposerSkillsMenu(form);
    });
    document.addEventListener("click", (event) => {
      const target = event.target;
      const stopBtn =
        target && typeof target.closest === "function"
          ? target.closest("[data-composer-stop]")
          : null;
      if (stopBtn) {
        const form = stopBtn.closest("form[data-souffle]");
        if (!form) return;
        event.preventDefault();
        stopTurn(form);
        return;
      }
      const option =
        target && typeof target.closest === "function"
          ? target.closest("[data-composer-skill]")
          : null;
      if (!option) return;
      const form = option.closest("form[data-souffle]");
      if (!form) return;
      event.preventDefault();
      completeComposerSkill(form, option.getAttribute("data-composer-skill") || "");
    });
    document.addEventListener("keydown", (event) => {
      const field = event.target;
      if (!(field instanceof HTMLTextAreaElement) || !field.matches("[data-composer-message]")) return;
      const form = field.form || field.closest("form[data-souffle]");
      if (form && isComposerSkillsMenuOpen(form)) {
        if (event.key === "ArrowDown") {
          event.preventDefault();
          moveComposerSkillSelection(form, 1);
          return;
        }
        if (event.key === "ArrowUp") {
          event.preventDefault();
          moveComposerSkillSelection(form, -1);
          return;
        }
        if (
          (event.key === "Tab" && !event.shiftKey) ||
          (event.key === "Enter" && !event.shiftKey && !event.isComposing)
        ) {
          event.preventDefault();
          completeActiveComposerSkill(form);
          return;
        }
        if (event.key === "Escape") {
          event.preventDefault();
          dismissComposerSkillsMenu(form);
          return;
        }
      }
      if (event.key !== "Enter" || event.shiftKey || event.isComposing) return;
      event.preventDefault();
      if (form) form.requestSubmit();
    });
  }


