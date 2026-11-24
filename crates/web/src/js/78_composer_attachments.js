
  /* ---- composer attachments: upload, thumbnails, and send ordering ---- */

  const COMPOSER_ATTACHMENT_MIMES = new Set([
    "image/png",
    "image/jpeg",
    "image/gif",
    "image/webp",
  ]);

  /**
   * Staged images and the send lock belong to a conversation, not to one `<form>`: navigation
   * re-renders the composer, and the new element must show (and lock) what the old one held.
   * @type {Map<string, { items: Array<{ id?: string, objectUrl?: string, uploading: boolean }>, sending: boolean }>}
   */
  const composerConversations = new Map();

  function composerConversationKey(form) {
    const threadId = form.getAttribute("data-composer-thread-id") || "";
    const agentId = form.getAttribute("data-composer-agent-id") || "";
    return `${threadId}\n${agentId}`;
  }

  const COMPOSER_LAUNCH_GLIDE_MS = 380;
  const COMPOSER_LAUNCH_RESET_MS = 180;
  const COMPOSER_TYPING_PULSE_MS = 200;

  function composerToggleClass(el, name, active) {
    if (!el) return;
    if (el.classList && typeof el.classList.toggle === "function") {
      el.classList.toggle(name, Boolean(active));
      return;
    }
    const tokens = new Set(String(el.className || "").split(/\s+/).filter(Boolean));
    if (active) tokens.add(name);
    else tokens.delete(name);
    el.className = [...tokens].join(" ");
  }

  function composerHasClass(el, name) {
    if (!el) return false;
    if (el.classList && typeof el.classList.contains === "function") {
      return el.classList.contains(name);
    }
    return String(el.className || "").split(/\s+/).includes(name);
  }

  function composerAttachmentBucket(form) {
    if (!(form instanceof HTMLFormElement)) return null;
    const key = composerConversationKey(form);
    let bucket = composerConversations.get(key);
    if (!bucket) {
      bucket = {
        items: [],
        sending: false,
        sendingCount: 0,
        stopping: false,
        launching: false,
        launchTicket: 0,
        gliding: false,
        glideToken: 0,
        glideTimer: 0,
        resetting: false,
        resetTimer: 0,
        typingPulsing: false,
        typingPulseTimer: 0,
      };
      composerConversations.set(key, bucket);
    }
    return bucket;
  }

  function composerApplyGlideClasses(form, bucket) {
    if (!form || !bucket) return;
    const submit = $("[data-composer-submit]", form);
    composerToggleClass(form, "is-launching", bucket.gliding === true);
    composerToggleClass(submit, "is-launching", bucket.gliding === true);
    composerToggleClass(submit, "is-resetting", bucket.resetting === true);
    composerToggleClass(form, "is-typing-pulse", bucket.typingPulsing === true);
    composerToggleClass(submit, "is-typing-pulse", bucket.typingPulsing === true);
  }

  function composerClearTypingPulse(form) {
    const bucket = composerAttachmentBucket(form);
    if (!bucket) return;
    if (bucket.typingPulseTimer && typeof clearTimeout === "function") {
      clearTimeout(bucket.typingPulseTimer);
    }
    bucket.typingPulseTimer = 0;
    if (!bucket.typingPulsing) return;
    bucket.typingPulsing = false;
    composerApplyGlideClasses(form, bucket);
    const live = composerFormFor(composerConversationKey(form));
    if (live && live !== form) composerApplyGlideClasses(live, bucket);
  }

  function composerTriggerTypingPulse(form) {
    const bucket = composerAttachmentBucket(form);
    if (!bucket || bucket.gliding) return;
    if (!composerHasClass(form, "has-text")) {
      composerClearTypingPulse(form);
      return;
    }
    if (bucket.typingPulseTimer && typeof clearTimeout === "function") {
      clearTimeout(bucket.typingPulseTimer);
      bucket.typingPulseTimer = 0;
    }
    bucket.typingPulsing = true;
    composerApplyGlideClasses(form, bucket);
    const live = composerFormFor(composerConversationKey(form));
    if (live && live !== form) composerApplyGlideClasses(live, bucket);
    if (typeof setTimeout === "function") {
      bucket.typingPulseTimer = setTimeout(() => {
        composerClearTypingPulse(form);
      }, COMPOSER_TYPING_PULSE_MS);
    }
  }

  function composerClearLaunchReset(form) {
    const bucket = composerAttachmentBucket(form);
    if (!bucket) return;
    if (bucket.resetTimer && typeof clearTimeout === "function") {
      clearTimeout(bucket.resetTimer);
    }
    bucket.resetTimer = 0;
    if (!bucket.resetting) return;
    bucket.resetting = false;
    composerApplyGlideClasses(form, bucket);
    const live = composerFormFor(composerConversationKey(form));
    if (live && live !== form) composerApplyGlideClasses(live, bucket);
  }

  function composerClearLaunchGlide(form, expectedToken, silentReset = false) {
    const bucket = composerAttachmentBucket(form);
    if (!bucket) return;
    if (expectedToken != null && bucket.glideToken !== expectedToken) return;
    if (bucket.glideTimer && typeof clearTimeout === "function") {
      clearTimeout(bucket.glideTimer);
    }
    bucket.glideTimer = 0;
    bucket.gliding = false;
    if (bucket.resetTimer && typeof clearTimeout === "function") {
      clearTimeout(bucket.resetTimer);
      bucket.resetTimer = 0;
    }
    const live = composerFormFor(composerConversationKey(form)) || form;
    const isArmedNow = composerHasClass(live, "has-text");
    const liveTurnNow = composerHasLiveTurn(live);
    bucket.resetting = Boolean(silentReset && !isArmedNow && !liveTurnNow);
    composerApplyGlideClasses(form, bucket);
    if (live && live !== form) composerApplyGlideClasses(live, bucket);
    syncComposerSubmitState(form);
    if (live && live !== form) syncComposerSubmitState(live);
    if (bucket.resetting && typeof setTimeout === "function") {
      bucket.resetTimer = setTimeout(() => {
        composerClearLaunchReset(form);
      }, COMPOSER_LAUNCH_RESET_MS);
    }
  }

  function composerTriggerLaunchGlide(form) {
    const bucket = composerAttachmentBucket(form);
    if (!bucket) return;
    if (bucket.glideTimer && typeof clearTimeout === "function") {
      clearTimeout(bucket.glideTimer);
      bucket.glideTimer = 0;
    }
    if (bucket.resetTimer && typeof clearTimeout === "function") {
      clearTimeout(bucket.resetTimer);
      bucket.resetTimer = 0;
    }
    if (bucket.typingPulseTimer && typeof clearTimeout === "function") {
      clearTimeout(bucket.typingPulseTimer);
      bucket.typingPulseTimer = 0;
    }
    bucket.glideToken = (bucket.glideToken || 0) + 1;
    const token = bucket.glideToken;
    bucket.gliding = true;
    bucket.resetting = false;
    bucket.typingPulsing = false;
    composerApplyGlideClasses(form, bucket);
    syncComposerSubmitState(form);
    const live = composerFormFor(composerConversationKey(form));
    if (live && live !== form) {
      composerApplyGlideClasses(live, bucket);
      syncComposerSubmitState(live);
    }
    if (typeof setTimeout === "function") {
      bucket.glideTimer = setTimeout(() => {
        composerClearLaunchGlide(form, token, true);
      }, COMPOSER_LAUNCH_GLIDE_MS);
    }
  }

  function composerHasLiveTurn(form) {
    return Boolean(form && form.getAttribute("data-composer-turn-active") !== null);
  }

  function composerIsStopInFlight(form) {
    return composerAttachmentBucket(form)?.stopping === true;
  }

  function composerSetStopInFlight(form, inFlight) {
    const bucket = composerAttachmentBucket(form);
    if (!bucket) return;
    bucket.stopping = inFlight;
    syncComposerSendingLock(form);
    const live = composerFormFor(composerConversationKey(form));
    if (live && live !== form) syncComposerSendingLock(live);
  }

  /** The composer on the page for `key`'s conversation, if it is shown. */
  function composerFormFor(key) {
    return (
      $$("form[data-chat-composer]").find((form) => composerConversationKey(form) === key) || null
    );
  }

  /** Re-render whichever composer shows `key`'s conversation now. */
  function syncComposerConversation(key) {
    const form = composerFormFor(key);
    if (!form) return;
    syncComposerSendingLock(form);
    renderComposerAttachmentStrip(form);
  }

  function composerIsSendInFlight(form) {
    return composerAttachmentBucket(form)?.sending === true;
  }

  function composerActiveLaunchTicket(form) {
    const bucket = composerAttachmentBucket(form);
    return bucket && bucket.launching ? bucket.launchTicket || 0 : 0;
  }

  function composerIsLaunchBusy(form) {
    const bucket = composerAttachmentBucket(form);
    return Boolean(
      bucket && bucket.launching === true && bucket.sending === true && !composerHasLiveTurn(form),
    );
  }

  function composerSetLaunchBusy(form, launching) {
    const bucket = composerAttachmentBucket(form);
    if (!bucket) return 0;
    if (launching) {
      bucket.launchTicket = (bucket.launchTicket || 0) + 1;
      bucket.launching = true;
    } else {
      bucket.launching = false;
    }
    syncComposerSendingLock(form);
    const live = composerFormFor(composerConversationKey(form));
    if (live && live !== form) syncComposerSendingLock(live);
    return bucket.launchTicket;
  }

  function composerClearLaunchBusy(form, expectedTicket) {
    const bucket = composerAttachmentBucket(form);
    if (!bucket || !bucket.launching) return;
    if (expectedTicket != null && bucket.launchTicket !== expectedTicket) return;
    bucket.launching = false;
    syncComposerSendingLock(form);
    const live = composerFormFor(composerConversationKey(form));
    if (live && live !== form) syncComposerSendingLock(live);
  }

  function composerSetSendInFlight(form, inFlight) {
    const bucket = composerAttachmentBucket(form);
    if (!bucket) return;
    if (inFlight) {
      bucket.sendingCount = (bucket.sendingCount || 0) + 1;
    } else {
      bucket.sendingCount = Math.max(0, (bucket.sendingCount || 1) - 1);
    }
    bucket.sending = bucket.sendingCount > 0;
    if (!bucket.sending) bucket.launching = false;
    syncComposerSendingLock(form);
    const live = composerFormFor(composerConversationKey(form));
    if (live && live !== form) syncComposerSendingLock(live);
  }

  /** While a send is in flight the next message can be typed, but not sent or given images. */
  function syncComposerSendingLock(form) {
    const bucket = composerAttachmentBucket(form);
    const liveTurn = composerHasLiveTurn(form);
    if (bucket && bucket.launching && liveTurn) {
      bucket.launching = false;
    }
    const attach = $("[data-composer-attach]", form);
    const sendLocked = composerIsSendInFlight(form) && !liveTurn;
    if (composerIsSendInFlight(form)) {
      form.setAttribute("data-composer-sending", "");
    } else {
      form.removeAttribute("data-composer-sending");
    }
    if (composerIsLaunchBusy(form)) {
      form.setAttribute("aria-busy", "true");
    } else {
      form.removeAttribute("aria-busy");
    }
    if (sendLocked) {
      if (attach) attach.setAttribute("disabled", "");
    } else {
      if (attach) attach.removeAttribute("disabled");
    }
    if (bucket) composerApplyGlideClasses(form, bucket);
    syncComposerSubmitState(form);
  }

  function composerMaxAttachments(form) {
    const raw = form.getAttribute("data-composer-max-attachments") || "6";
    const n = Number.parseInt(raw, 10);
    return Number.isFinite(n) && n > 0 ? n : 6;
  }

  function composerMaxBytes(form) {
    const raw = form.getAttribute("data-composer-max-bytes") || "5242880";
    const n = Number.parseInt(raw, 10);
    return Number.isFinite(n) && n > 0 ? n : 5242880;
  }

  /** Together, the images of one message may weigh this much (the server checks it again). */
  function composerMaxTotalBytes(form) {
    const raw = form.getAttribute("data-composer-max-total-bytes") || "20971520";
    const n = Number.parseInt(raw, 10);
    return Number.isFinite(n) && n > 0 ? n : 20971520;
  }

  /** Take an upload back from the server; a sent image is never passed here. */
  function deleteComposerUpload(form, id) {
    const path = form.getAttribute("data-composer-attachments-path") || "/api/attachments";
    sendJson("DELETE", `${path}/${encodeURIComponent(id)}`);
  }

  function composerAttachmentNoticeEl(form) {
    return $("[data-composer-attachment-notice]", form);
  }

  function composerAttachmentStripEl(form) {
    return $("[data-composer-attachments]", form);
  }

  /** Server-written words for `key` (`data-composer-notice-<key>` on the notice itself). */
  function composerNoticeText(form, key) {
    return composerAttachmentNoticeEl(form)?.getAttribute(`data-composer-notice-${key}`) || "";
  }

  /** Server-written accessible name for image `n`, read from the strip's `attribute`. */
  function composerImageLabel(form, attribute, n) {
    const words = composerAttachmentStripEl(form)?.getAttribute(attribute);
    return `${words || ""} ${n}`.trim();
  }

  function showComposerAttachmentNotice(form, text) {
    const notice = composerAttachmentNoticeEl(form);
    if (!notice) return;
    if (!text) {
      notice.textContent = "";
      notice.setAttribute("hidden", "");
      return;
    }
    notice.textContent = text;
    notice.removeAttribute("hidden");
  }

  /** Say what the composer is busy with (`role="status"`), or nothing once it is idle. */
  function announceComposerWork(form) {
    const status = $("[data-composer-status]", form);
    if (!status) return;
    const attribute = composerIsSendInFlight(form)
      ? "data-composer-status-sending"
      : composerAttachmentsUploading(form)
        ? "data-composer-status-uploading"
        : "";
    const text = attribute ? status.getAttribute(attribute) || "" : "";
    if (status.textContent !== text) status.textContent = text;
  }

  function composerAttachmentsUploading(form) {
    const bucket = composerAttachmentBucket(form);
    if (!bucket) return false;
    return bucket.items.some((item) => item.uploading);
  }

  function composerAttachmentIds(form) {
    const bucket = composerAttachmentBucket(form);
    if (!bucket) return [];
    return bucket.items.filter((item) => item.id).map((item) => item.id);
  }

  function composerUploadedAttachmentCount(form) {
    return composerAttachmentIds(form).length;
  }

  function revokeObjectUrls(items) {
    for (const item of items) {
      if (item.objectUrl) URL.revokeObjectURL(item.objectUrl);
    }
  }

  /**
   * Take the draft out of the composer for one send: text and images leave at once, and the
   * previews stay alive until the reply says whether they come back.
   */
  function composerTakeDraft(form) {
    const field = $("[data-composer-message]", form);
    const bucket = composerAttachmentBucket(form);
    const draft = {
      text: field ? field.value : "",
      items: bucket ? bucket.items : [],
      threadId: form.getAttribute("data-composer-thread-id") || "",
      agentId: form.getAttribute("data-composer-agent-id") || "",
    };
    if (field) field.value = "";
    if (bucket) bucket.items = [];
    renderComposerAttachmentStrip(form);
    showComposerAttachmentNotice(form, "");
    syncComposerSubmitState(form);
    return draft;
  }

  /** The send went through: its previews are no longer needed. */
  function composerReleaseDraft(draft) {
    revokeObjectUrls(draft.items);
    draft.items = [];
  }

  /** Whether `form` composes in the conversation `draft` was sent from. */
  function composerHoldsDraftConversation(form, draft) {
    return (
      (form.getAttribute("data-composer-thread-id") || "") === draft.threadId &&
      (form.getAttribute("data-composer-agent-id") || "") === draft.agentId
    );
  }

  /** The send was refused: put the draft back ahead of anything typed since. */
  function composerRestoreDraft(form, draft) {
    const field = $("[data-composer-message]", form);
    if (field) {
      const typed = field.value;
      field.value = draft.text && typed ? `${draft.text}\n${typed}` : draft.text || typed;
      field.focus();
      if (typeof field.setSelectionRange === "function" && typeof field.value === "string") {
        const end = field.value.length;
        try {
          field.setSelectionRange(end, end);
        } catch (_) {}
      }
    }
    const bucket = composerAttachmentBucket(form);
    if (bucket) {
      const merged = [...draft.items, ...bucket.items];
      const max = composerMaxAttachments(form);
      revokeObjectUrls(merged.slice(max));
      bucket.items = merged.slice(0, max);
    }
    draft.items = [];
    composerClearLaunchGlide(form, null, false);
    renderComposerAttachmentStrip(form);
    syncComposerSubmitState(form);
  }

  /** After a removal, focus the next remove button, else the attach control. */
  function focusAfterRemoval(form, index) {
    const removes = $$(".composer-attachment-remove", form);
    const next = removes[Math.min(index, removes.length - 1)];
    (next || $("[data-composer-attach]", form))?.focus();
  }

  function renderComposerAttachmentStrip(form) {
    const strip = composerAttachmentStripEl(form);
    const bucket = composerAttachmentBucket(form);
    if (!strip || !bucket) return;
    strip.replaceChildren();
    if (!bucket.items.length) {
      strip.setAttribute("hidden", "");
      return;
    }
    strip.removeAttribute("hidden");
    bucket.items.forEach((item, index) => {
      const n = index + 1;
      const thumb = document.createElement("div");
      thumb.className = "composer-attachment-thumb";
      if (item.uploading) {
        thumb.setAttribute("data-uploading", "");
        thumb.setAttribute("aria-busy", "true");
      }
      const img = document.createElement("img");
      img.alt = composerImageLabel(form, "data-composer-image-label", n);
      if (item.objectUrl) img.src = item.objectUrl;
      thumb.append(img);
      const remove = document.createElement("button");
      remove.type = "button";
      remove.className = "composer-attachment-remove";
      remove.setAttribute("aria-label", composerImageLabel(form, "data-composer-remove-label", n));
      remove.textContent = "×";
      remove.addEventListener("click", () => {
        if (item.objectUrl) URL.revokeObjectURL(item.objectUrl);
        // Still uploading: the upload deletes itself once its id is known.
        if (item.id) deleteComposerUpload(form, item.id);
        bucket.items.splice(index, 1);
        renderComposerAttachmentStrip(form);
        syncComposerSubmitState(form);
        focusAfterRemoval(form, index);
      });
      thumb.append(remove);
      strip.append(thumb);
    });
  }

  function syncComposerSubmitState(form) {
    announceComposerWork(form);
    const stop = $("[data-composer-stop]", form);
    const submit = $("[data-composer-submit]", form);
    const field = $("[data-composer-message]", form);
    const message = field ? field.value || "" : "";
    const trimmed = String(message).trim();
    const attachmentCount = composerUploadedAttachmentCount(form);
    const hasSendableDraft =
      (trimmed.length > 0 && trimmed !== "/") || attachmentCount > 0;
    const hasAnyDraft =
      hasSendableDraft || Boolean(composerAttachmentBucket(form)?.items.length);
    const liveTurn = composerHasLiveTurn(form);
    const stopping = composerIsStopInFlight(form);
    const bucket = composerAttachmentBucket(form);
    const gliding = bucket?.gliding === true;
    const sendBusy =
      composerAttachmentsUploading(form) ||
      stopping ||
      (composerIsSendInFlight(form) && !liveTurn);
    if (stop) {
      if (liveTurn && !gliding) {
        stop.removeAttribute("hidden");
        if (stopping) stop.setAttribute("disabled", "");
        else stop.removeAttribute("disabled");
      } else {
        stop.setAttribute("hidden", "");
        stop.setAttribute("disabled", "");
      }
    }
    if (!submit || !field) {
      composerToggleClass(form, "has-text", false);
      return;
    }
    if (liveTurn && !hasAnyDraft && !gliding) {
      submit.setAttribute("hidden", "");
      submit.setAttribute("disabled", "");
      composerToggleClass(form, "has-text", false);
      composerToggleClass(submit, "is-armed", false);
      if (bucket && bucket.typingPulsing) composerClearTypingPulse(form);
      return;
    }
    submit.removeAttribute("hidden");
    const isArmed = !sendBusy && hasSendableDraft;
    if (!isArmed) {
      submit.setAttribute("disabled", "");
    } else {
      submit.removeAttribute("disabled");
    }
    composerToggleClass(form, "has-text", isArmed);
    composerToggleClass(submit, "is-armed", isArmed);
    if (isArmed) {
      if (bucket && bucket.gliding) composerClearLaunchGlide(form, null, false);
      else if (bucket && bucket.resetting) composerClearLaunchReset(form);
    } else if (bucket && bucket.typingPulsing) {
      composerClearTypingPulse(form);
    }
  }

  /** Upload one file into its conversation; the result shows in whichever composer is live. */
  async function uploadComposerFile(form, file) {
    const path = form.getAttribute("data-composer-attachments-path") || "/api/attachments";
    const bucket = composerAttachmentBucket(form);
    if (!bucket) return;
    const key = composerConversationKey(form);
    const objectUrl = URL.createObjectURL(file);
    const slot = { objectUrl, uploading: true, bytes: file.size };
    bucket.items.push(slot);
    syncComposerConversation(key);
    const reply = await postAttachmentBytes(path, file, file.type);
    slot.uploading = false;
    if (reply.ok && reply.json && reply.json.id) {
      slot.id = reply.json.id;
      // The server may store a resized copy: weigh what it kept.
      if (Number.isFinite(reply.json.bytes)) slot.bytes = reply.json.bytes;
      if (!bucket.items.includes(slot)) {
        deleteComposerUpload(form, slot.id);
        return;
      }
      syncComposerConversation(key);
      return;
    }
    const idx = bucket.items.indexOf(slot);
    if (idx >= 0) bucket.items.splice(idx, 1);
    URL.revokeObjectURL(objectUrl);
    syncComposerConversation(key);
    // The user removed it meanwhile, or left: a failure notice would be about nothing on screen.
    const live = composerFormFor(key);
    if (idx < 0 || !live) return;
    const notice =
      reply.status === 415
        ? "unsupported"
        : reply.status === 413
          ? "too-large"
          : reply.status === 422
            ? "unreadable"
            : "upload-failed";
    showComposerAttachmentNotice(live, composerNoticeText(live, notice));
  }

  /** Stage `files`: each refusal is noticed, and a later good file does not erase that notice. */
  function composerTryAddFiles(form, files) {
    const bucket = composerAttachmentBucket(form);
    if (!bucket || !files || !files.length) return;
    if (composerIsSendInFlight(form) && !composerHasLiveTurn(form)) {
      showComposerAttachmentNotice(form, composerNoticeText(form, "busy"));
      return;
    }
    const max = composerMaxAttachments(form);
    const maxBytes = composerMaxBytes(form);
    const maxTotal = composerMaxTotalBytes(form);
    let total = bucket.items.reduce((sum, item) => sum + (item.bytes || 0), 0);
    let refusal = "";
    for (const file of files) {
      if (bucket.items.length >= max) {
        refusal = "too-many";
        break;
      }
      if (!COMPOSER_ATTACHMENT_MIMES.has(file.type || "")) {
        refusal = "unsupported";
        continue;
      }
      if (file.size > maxBytes) {
        refusal = "too-large";
        continue;
      }
      if (total + file.size > maxTotal) {
        refusal = "too-heavy";
        continue;
      }
      total += file.size;
      uploadComposerFile(form, file);
    }
    showComposerAttachmentNotice(form, refusal ? composerNoticeText(form, refusal) : "");
  }

  /** Whether a drag carries files (not text or links being moved around the page). */
  function dragCarriesFiles(event) {
    return Array.from(event.dataTransfer?.types || []).includes("Files");
  }

  /** Dropped files join the draft; `data-dropping` lights the composer while they hover. */
  function wireComposerDrop(form) {
    const settle = () => form.removeAttribute("data-dropping");
    form.addEventListener("dragover", (event) => {
      if (!dragCarriesFiles(event)) return;
      event.preventDefault();
      if (!composerIsSendInFlight(form) || composerHasLiveTurn(form)) {
        form.setAttribute("data-dropping", "");
      }
    });
    form.addEventListener("dragleave", (event) => {
      if (!event.relatedTarget || !form.contains(event.relatedTarget)) settle();
    });
    form.addEventListener("drop", (event) => {
      if (!dragCarriesFiles(event)) return;
      event.preventDefault();
      settle();
      composerTryAddFiles(form, Array.from(event.dataTransfer.files || []));
    });
  }

  /** @type {WeakSet<HTMLFormElement>} */
  const wiredComposerForms = new WeakSet();

  let composerAttachmentsObserverStarted = false;

  function initComposerAttachmentsForm(form) {
    if (!(form instanceof HTMLFormElement) || !form.matches("[data-chat-composer]")) return;
    if (wiredComposerForms.has(form)) return;
    wiredComposerForms.add(form);

    const attach = $("[data-composer-attach]", form);
    const input = $("[data-composer-file-input]", form);
    if (attach) attach.removeAttribute("hidden");
    if (input) {
      attach?.addEventListener("click", () => {
        if (composerIsSendInFlight(form) && !composerHasLiveTurn(form)) return;
        input.click();
      });
      input.addEventListener("change", () => {
        composerTryAddFiles(form, input.files ? [...input.files] : []);
        input.value = "";
      });
    }
    const stop = $("[data-composer-stop]", form);
    if (stop && document.documentElement.getAttribute("data-scripted") !== null) {
      stop.setAttribute("type", "button");
    }
    const field = $("[data-composer-message]", form);
    if (field && document.documentElement.hasAttribute("data-scripted")) {
      field.removeAttribute("required");
    }
    field?.addEventListener("paste", (event) => {
      const clipboard = event.clipboardData;
      if (!clipboard) return;
      const files = [];
      if (clipboard.files && clipboard.files.length) {
        for (const file of clipboard.files) files.push(file);
      }
      if (!files.length) return;
      event.preventDefault();
      composerTryAddFiles(form, files);
    });
    field?.addEventListener("input", () => {
      syncComposerSubmitState(form);
      composerTriggerTypingPulse(form);
    });
    field?.addEventListener("change", () => syncComposerSubmitState(form));
    wireComposerDrop(form);
    // A re-rendered composer picks up its conversation's staged images and send lock.
    syncComposerSendingLock(form);
    renderComposerAttachmentStrip(form);
  }

  function wireComposerAttachments() {
    for (const form of $$("[data-chat-composer]")) initComposerAttachmentsForm(form);
    if (composerAttachmentsObserverStarted) return;
    composerAttachmentsObserverStarted = true;
    const root = typeof cosmosRoot === "function" ? cosmosRoot() : null;
    const observeTarget = root || document.body;
    if (!observeTarget) return;
    if (typeof MutationObserver !== "function") return;
    const observer = new MutationObserver((mutations) => {
      for (const mutation of mutations) {
        for (const node of mutation.addedNodes) {
          if (!(node instanceof HTMLElement)) continue;
          if (node.matches("[data-chat-composer]")) initComposerAttachmentsForm(node);
          for (const form of $$("[data-chat-composer]", node)) initComposerAttachmentsForm(form);
        }
      }
    });
    observer.observe(observeTarget, { childList: true, subtree: true });
  }
