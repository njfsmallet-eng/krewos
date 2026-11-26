  /* ---- stream: server lines patched in place; deltas into server drafts ----
   *
   * Each agent at work has one live line, rendered by /ui/stream from the server registry
   * (thinking, a tool, speaking); refreshes patch it in place until it becomes the stored reply.
   * The script never builds an agent's utterance.
   */

  function streamRegion() {
    return $("[data-stream]");
  }

  /* The stream stays pinned to its latest lines until the user scrolls up to read, and pins
   * again when they come back to the end, open a view, or send. While pinned, any change of
   * size (new lines, streamed words, late fonts, the stage above) takes it back to its end. */

  /** Distance from the end, in px, still read as "at the latest lines" (sub-pixel layouts). */
  const STREAM_PIN_SLACK_PX = 24;

  /** Distance from the end, in px, beyond which the jump-to-latest control appears. */
  const STREAM_LATEST_SLACK_PX = 96;

  /** Window after an upward user scroll gesture during which scrolling unpins even mid-reflow. */
  const STREAM_USER_SCROLL_WINDOW_MS = 250;

  /** Expandable `<details>` blocks inside `.stream` (workspace diffs and whisper murmurs). */
  const STREAM_EXPANDABLE_DETAILS_SELECTOR =
    "details[data-workspace-edit-details], details[data-murmur]";

  /** Window during which a `<summary>` click/key suppresses auto-follow until `toggle` fires. */
  const STREAM_DETAILS_TOGGLE_WINDOW_MS = 250;

  /** Window during which a smooth scroll to an expanded card resists instant snap-to-end. */
  const STREAM_SMOOTH_SCROLL_WINDOW_MS = 650;

  let streamPinned = true;
  let streamPinFrame = 0;
  let streamPinToken = 0;
  let streamWatch = null;

  function scrollClockNow() {
    return typeof performance !== "undefined" && typeof performance.now === "function"
      ? performance.now()
      : Date.now();
  }

  function cancelFollowStreamEnd() {
    streamPinToken += 1;
    if (streamPinFrame && typeof cancelAnimationFrame === "function") {
      cancelAnimationFrame(streamPinFrame);
    }
    streamPinFrame = 0;
  }

  function clearProgrammaticScroll(watch = streamWatch) {
    if (!watch) return;
    watch.smoothScrollTarget = null;
    watch.smoothScrollUntil = -Infinity;
  }

  function hasPendingDetailsToggle(watch) {
    return Boolean(watch && scrollClockNow() <= watch.pendingDetailsToggleUntil);
  }

  function hasActiveSmoothScroll(watch) {
    return Boolean(
      watch &&
        watch.smoothScrollTarget !== null &&
        scrollClockNow() <= watch.smoothScrollUntil,
    );
  }

  function syncStreamWatch(stream, top = stream.scrollTop) {
    if (!streamWatch || streamWatch.stream !== stream) return;
    streamWatch.top = top;
    streamWatch.scrollHeight = stream.scrollHeight;
    streamWatch.clientHeight = stream.clientHeight;
    streamWatch.layoutShifted = false;
    streamWatch.tentativeUnpinFrames = 0;
  }

  function markUserScrollIntent() {
    if (!streamWatch) return;
    clearProgrammaticScroll(streamWatch);
    streamWatch.userScrollAt = scrollClockNow();
    streamWatch.tentativeUnpinFrames = 0;
  }

  function hasUserScrollIntent(watch) {
    if (!watch) return false;
    if (watch.pointerDown) return true;
    return scrollClockNow() - watch.userScrollAt <= STREAM_USER_SCROLL_WINDOW_MS;
  }

  function scheduleTentativeUnpinClear(watch) {
    watch.tentativeUnpinFrames = 2;
    if (watch.tentativeUnpinFrame || typeof requestAnimationFrame !== "function") return;
    const step = () => {
      watch.tentativeUnpinFrame = 0;
      if (streamWatch !== watch || watch.tentativeUnpinFrames <= 0) return;
      watch.tentativeUnpinFrames -= 1;
      if (watch.tentativeUnpinFrames > 0) {
        watch.tentativeUnpinFrame = requestAnimationFrame(step);
      }
    };
    watch.tentativeUnpinFrame = requestAnimationFrame(step);
  }

  function onStreamWheel(event) {
    if (!streamWatch || event.currentTarget !== streamWatch.stream) return;
    if (typeof event.deltaY === "number" && event.deltaY !== 0) {
      clearProgrammaticScroll(streamWatch);
    }
    if (typeof event.deltaY === "number" && event.deltaY < 0) markUserScrollIntent();
  }

  function onStreamTouchIntent(event) {
    if (!streamWatch || event.currentTarget !== streamWatch.stream) return;
    markUserScrollIntent();
  }

  function onStreamPointerDown(event) {
    if (!streamWatch || event.currentTarget !== streamWatch.stream) return;
    clearProgrammaticScroll(streamWatch);
    streamWatch.pointerDown = true;
    streamWatch.tentativeUnpinFrames = 0;
  }

  function onStreamPointerEnd() {
    if (streamWatch) streamWatch.pointerDown = false;
  }

  function isDetailsOpen(details) {
    return typeof details.open === "boolean" ? details.open : details.hasAttribute("open");
  }

  function findExpandableStreamDetails(target) {
    if (!target || typeof target.closest !== "function") return null;
    const summary = target.closest("summary");
    const details = summary && (summary.parentElement || summary.parentNode);
    if (!details || typeof details.matches !== "function") return null;
    if (!details.matches(STREAM_EXPANDABLE_DETAILS_SELECTOR)) return null;
    const stream = streamRegion();
    if (!stream || !stream.contains(details)) return null;
    return { stream, details };
  }

  function armPendingDetailsToggle(stream) {
    watchStream(stream);
    cancelFollowStreamEnd();
    clearProgrammaticScroll(streamWatch);
    if (streamWatch) {
      streamWatch.pendingDetailsToggleUntil = scrollClockNow() + STREAM_DETAILS_TOGGLE_WINDOW_MS;
    }
  }

  function onStreamKeyDown(event) {
    if (!streamWatch || !streamWatch.stream || !streamWatch.stream.isConnected) return;
    const target = event && event.target;
    const tag = target && typeof target.tagName === "string" ? target.tagName.toUpperCase() : "";
    if (tag === "INPUT" || tag === "TEXTAREA" || (target && target.isContentEditable)) return;
    const key = event && event.key;
    if (
      (key === "Enter" || key === " ") &&
      !event.defaultPrevented &&
      !event.shiftKey &&
      !event.ctrlKey &&
      !event.metaKey &&
      !event.altKey
    ) {
      const hit = findExpandableStreamDetails(target);
      if (hit) {
        armPendingDetailsToggle(hit.stream);
        return;
      }
    }
    if (key === "PageUp" || key === "ArrowUp" || key === "Home" || (key === " " && event.shiftKey)) {
      markUserScrollIntent();
    }
  }

  function streamDistanceFromEndAt(stream, scrollTop) {
    return Math.max(0, stream.scrollHeight - scrollTop - stream.clientHeight);
  }

  function streamDistanceFromEnd(stream) {
    return streamDistanceFromEndAt(stream, stream.scrollTop);
  }

  function atStreamEndAt(stream, scrollTop) {
    return streamDistanceFromEndAt(stream, scrollTop) <= STREAM_PIN_SLACK_PX;
  }

  function atStreamEnd(stream) {
    return atStreamEndAt(stream, stream.scrollTop);
  }

  /** Clearance below `.stream[data-stream-scrolled]`'s `2.5rem` top fade mask plus breathing room. */
  function streamTopFadeClearance(stream) {
    if (!stream || stream.clientHeight <= 0) return 0;
    let rootFontSize = 16;
    if (
      typeof getComputedStyle === "function" &&
      document &&
      document.documentElement
    ) {
      const parsed = Number.parseFloat(getComputedStyle(document.documentElement).fontSize);
      if (Number.isFinite(parsed) && parsed > 0) rootFontSize = parsed;
    }
    return Math.min(Math.round(rootFontSize * 3), Math.floor(stream.clientHeight * 0.25));
  }

  function streamBottomClearance(stream) {
    if (!stream || stream.clientHeight <= 0) return 0;
    return Math.min(12, Math.floor(stream.clientHeight * 0.08));
  }

  /**
   * Minimal scroll offset that keeps an expanded card's header below the top fade mask and reveals
   * as much of its body as fits, staying in place when the whole card already fits in view.
   */
  function computeExpandedCardScrollTop(stream, card) {
    const currentTop = stream.scrollTop;
    const viewHeight = stream.clientHeight;
    const maxScroll = Math.max(0, stream.scrollHeight - viewHeight);
    if (
      viewHeight <= 0 ||
      typeof stream.getBoundingClientRect !== "function" ||
      typeof card.getBoundingClientRect !== "function"
    ) {
      return currentTop;
    }
    const streamRect = stream.getBoundingClientRect();
    const cardRect = card.getBoundingClientRect();
    const cardTop = cardRect.top - streamRect.top + currentTop;
    const cardBottom = cardTop + cardRect.height;
    const topSafeInset = streamTopFadeClearance(stream);
    const bottomMargin = streamBottomClearance(stream);
    const maxTopForHeaderVisible = Math.max(0, cardTop - topSafeInset);
    const visibleTopEdge = currentTop + (currentTop > 0 ? topSafeInset : 0);
    const visibleBottomEdge = currentTop + viewHeight - bottomMargin;
    let targetTop = currentTop;
    if (cardTop < visibleTopEdge) {
      targetTop = maxTopForHeaderVisible;
    } else if (cardBottom > visibleBottomEdge) {
      targetTop = Math.min(cardBottom - viewHeight + bottomMargin, maxTopForHeaderVisible);
    }
    return Math.round(Math.min(maxScroll, Math.max(0, targetTop)));
  }

  function revealExpandedStreamDetails(stream, details) {
    watchStream(stream);
    if (
      typeof syncInlineDiffOverflow === "function" &&
      details.matches("[data-workspace-edit-details]")
    ) {
      syncInlineDiffOverflow(details);
    }
    const card = details.closest("[data-workspace-edit-pill]") || details;
    const targetTop = computeExpandedCardScrollTop(stream, card);
    const nextPinned = atStreamEndAt(stream, targetTop);
    cancelFollowStreamEnd();
    streamPinned = nextPinned;
    if (streamWatch) streamWatch.pendingDetailsToggleUntil = -Infinity;
    if (Math.abs(targetTop - stream.scrollTop) > 1) {
      if (typeof stream.scrollTo === "function") {
        if (streamWatch) {
          streamWatch.smoothScrollTarget = targetTop;
          streamWatch.smoothScrollUntil = scrollClockNow() + STREAM_SMOOTH_SCROLL_WINDOW_MS;
        }
        syncStreamWatch(stream, stream.scrollTop);
        markStreamScrolled(stream);
        stream.scrollTo({ top: targetTop, behavior: "smooth" });
      } else {
        clearProgrammaticScroll(streamWatch);
        stream.scrollTop = targetTop;
        syncStreamWatch(stream, stream.scrollTop);
        markStreamScrolled(stream);
      }
    } else {
      clearProgrammaticScroll(streamWatch);
      syncStreamWatch(stream, stream.scrollTop);
      markStreamScrolled(stream);
    }
  }

  function onStreamDetailsToggled(event) {
    const target = event && event.target;
    if (
      !target ||
      typeof target.matches !== "function" ||
      !target.matches(STREAM_EXPANDABLE_DETAILS_SELECTOR)
    ) {
      return;
    }
    const stream = streamRegion();
    if (!stream || !stream.contains(target)) return;
    watchStream(stream);
    cancelFollowStreamEnd();
    if (streamWatch) streamWatch.pendingDetailsToggleUntil = -Infinity;
    if (isDetailsOpen(target)) {
      revealExpandedStreamDetails(stream, target);
    } else {
      clearProgrammaticScroll(streamWatch);
      streamPinned = atStreamEnd(stream);
      syncStreamWatch(stream, stream.scrollTop);
      markStreamScrolled(stream);
    }
  }

  document.addEventListener("pointerup", onStreamPointerEnd, { passive: true });
  document.addEventListener("pointercancel", onStreamPointerEnd, { passive: true });
  document.addEventListener("keydown", onStreamKeyDown, { passive: true });
  document.addEventListener("toggle", onStreamDetailsToggled, true);
  if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
    window.addEventListener("blur", onStreamPointerEnd, { passive: true });
  }

  /** Earlier lines hide above the top edge: the CSS fades them, and the jump button appears once well above the end. */
  function markStreamScrolled(stream) {
    stream.toggleAttribute("data-stream-scrolled", stream.scrollTop > 0);
    stream.toggleAttribute("data-stream-pinned", streamPinned);
    const latest = $("[data-stream-latest]");
    if (latest) {
      latest.toggleAttribute(
        "hidden",
        streamPinned || streamDistanceFromEnd(stream) <= STREAM_LATEST_SLACK_PX,
      );
    }
  }

  function jumpToStreamEnd(stream) {
    cancelFollowStreamEnd();
    clearProgrammaticScroll(streamWatch);
    if (streamWatch) streamWatch.pendingDetailsToggleUntil = -Infinity;
    stream.scrollTop = stream.scrollHeight;
    syncStreamWatch(stream, stream.scrollTop);
    markStreamScrolled(stream);
  }

  function scrollToStreamEnd() {
    const stream = streamRegion();
    if (!stream) return;
    cancelFollowStreamEnd();
    clearProgrammaticScroll(streamWatch);
    if (streamWatch) streamWatch.pendingDetailsToggleUntil = -Infinity;
    streamPinned = true;
    if (typeof stream.scrollTo === "function") {
      syncStreamWatch(stream, stream.scrollTop);
      markStreamScrolled(stream);
      stream.scrollTo({ top: stream.scrollHeight, behavior: "smooth" });
    } else {
      jumpToStreamEnd(stream);
    }
  }

  /** Next frame, take a pinned stream back to its end: many changes, one jump. */
  function followStreamEnd() {
    if (streamPinFrame) return;
    const token = streamPinToken;
    streamPinFrame = requestAnimationFrame(() => {
      streamPinFrame = 0;
      if (token !== streamPinToken) return;
      const stream = streamWatch && streamWatch.stream;
      if (stream && stream.isConnected && streamPinned) jumpToStreamEnd(stream);
    });
  }

  /**
   * Only a genuine upward move unpins: the scroll event of our own jump can land after the lines
   * grew, and browser layout / scroll-anchoring adjustments (such as `content-visibility: auto`
   * resolving historical turns) can lower `scrollTop` without the user having scrolled.
   */
  function onStreamScrolled(event) {
    const stream = event.currentTarget;
    if (!streamWatch || stream !== streamWatch.stream) return;
    const top = stream.scrollTop;
    if (hasActiveSmoothScroll(streamWatch) && !hasUserScrollIntent(streamWatch)) {
      const target = streamWatch.smoothScrollTarget;
      syncStreamWatch(stream, top);
      if (Math.abs(top - target) <= 2) {
        clearProgrammaticScroll(streamWatch);
        streamPinned = atStreamEnd(stream);
      } else {
        streamPinned = atStreamEndAt(stream, target);
      }
      markStreamScrolled(stream);
      return;
    }
    const geometryChanged =
      streamWatch.layoutShifted ||
      stream.scrollHeight !== streamWatch.scrollHeight ||
      stream.clientHeight !== streamWatch.clientHeight;
    if (atStreamEnd(stream)) {
      streamPinned = true;
      syncStreamWatch(stream, top);
    } else if (top < streamWatch.top) {
      const userInitiated = hasUserScrollIntent(streamWatch);
      if (streamPinned && geometryChanged && !userInitiated) {
        streamWatch.top = top;
        streamWatch.scrollHeight = stream.scrollHeight;
        streamWatch.clientHeight = stream.clientHeight;
        followStreamEnd();
      } else {
        const wasPinned = streamPinned;
        streamPinned = false;
        syncStreamWatch(stream, top);
        if (wasPinned && !userInitiated) scheduleTentativeUnpinClear(streamWatch);
      }
    } else {
      streamWatch.top = top;
      streamWatch.scrollHeight = stream.scrollHeight;
      streamWatch.clientHeight = stream.clientHeight;
      if (streamPinned && geometryChanged) followStreamEnd();
    }
    markStreamScrolled(stream);
  }

  function onStreamResized() {
    if (!streamWatch) return;
    if (hasPendingDetailsToggle(streamWatch)) return;
    if (
      hasActiveSmoothScroll(streamWatch) &&
      streamWatch.stream.scrollHeight === streamWatch.scrollHeight &&
      streamWatch.stream.clientHeight === streamWatch.clientHeight
    ) {
      return;
    }
    streamWatch.layoutShifted = true;
    if (
      !streamPinned &&
      streamWatch.tentativeUnpinFrames > 0 &&
      !hasUserScrollIntent(streamWatch)
    ) {
      streamPinned = true;
      streamWatch.tentativeUnpinFrames = 0;
    }
    followStreamEnd();
  }

  /** Lines come and go: watch the size of each new one, then follow the end. */
  function onStreamMutated(records) {
    const resizes = streamWatch && streamWatch.resizes;
    for (const record of records) {
      if (!resizes || record.target !== streamWatch.stream) continue;
      for (const node of record.addedNodes) if (node.nodeType === 1) resizes.observe(node);
      for (const node of record.removedNodes) if (node.nodeType === 1) resizes.unobserve(node);
    }
    if (streamWatch) streamWatch.layoutShifted = true;
    followStreamEnd();
  }

  /** Follow the stream shown now: its size, its lines, and the user's scrolling. */
  function watchStream(stream) {
    if (streamWatch && streamWatch.stream === stream) return;
    if (streamWatch) {
      if (streamWatch.resizes) streamWatch.resizes.disconnect();
      if (streamWatch.mutations) streamWatch.mutations.disconnect();
      streamWatch.tentativeUnpinFrames = 0;
    }
    const resizes = typeof ResizeObserver === "function" ? new ResizeObserver(onStreamResized) : null;
    const mutations = typeof MutationObserver === "function" ? new MutationObserver(onStreamMutated) : null;
    streamWatch = {
      stream,
      resizes,
      mutations,
      top: stream.scrollTop,
      scrollHeight: stream.scrollHeight,
      clientHeight: stream.clientHeight,
      layoutShifted: false,
      userScrollAt: -Infinity,
      pointerDown: false,
      tentativeUnpinFrames: 0,
      tentativeUnpinFrame: 0,
      pendingDetailsToggleUntil: -Infinity,
      smoothScrollTarget: null,
      smoothScrollUntil: -Infinity,
    };
    stream.addEventListener("scroll", onStreamScrolled, { passive: true });
    stream.addEventListener("wheel", onStreamWheel, { passive: true });
    stream.addEventListener("touchstart", onStreamTouchIntent, { passive: true });
    stream.addEventListener("touchmove", onStreamTouchIntent, { passive: true });
    stream.addEventListener("pointerdown", onStreamPointerDown, { passive: true });
    if (resizes) {
      resizes.observe(stream);
      for (const line of Array.from(stream.children)) resizes.observe(line);
    }
    if (mutations) mutations.observe(stream, { childList: true, subtree: true, characterData: true });
  }

  /** After the stream changed: a pinned stream shows its end at once, before any paint. */
  function settleScroll() {
    const stream = streamRegion();
    if (!stream) return;
    watchStream(stream);
    if (streamPinned) jumpToStreamEnd(stream);
    else markStreamScrolled(stream);
  }

  /** Show the latest lines from now on: a view opened, or the user's own words sent. */
  function pinStream() {
    streamPinned = true;
    settleScroll();
  }

  /** The navigation a stream fetch started under; a later one makes its answer stale. */
  function navigationNow() {
    return typeof navigationTicket === "number" ? navigationTicket : 0;
  }

  /** A user row's words and image ids: matches a preview to the row the server persisted. */
  function utteranceSignature(article) {
    const text = $(".utterance__text", article)?.textContent ?? "";
    const ids = $$(".utterance__attachment-img", article)
      .map((img) => img.getAttribute("data-attachment-id") || "")
      .join("\0");
    return `${text}\0${ids}`;
  }

  async function freshStream() {
    const fragment = await getHtml(cosmosData("data-ui-stream-path") + viewSearch());
    return fragment.querySelector("[data-stream]");
  }

  /** Murmurs and workspace edit diffs the user opened stay open when the server re-renders them folded. */
  function keepMurmursOpen(stream, fresh) {
    for (const open of $$("[data-murmur][open]", stream)) {
      const id = open.getAttribute("data-murmur-id") || "";
      $(`[data-murmur][data-murmur-id="${cssEscape(id)}"]`, fresh)?.setAttribute("open", "");
    }
    for (const open of $$("[data-workspace-edit-details][open]", stream)) {
      const id = open.getAttribute("data-workspace-edit-details-id") || "";
      $(
        `[data-workspace-edit-details][data-workspace-edit-details-id="${cssEscape(id)}"]`,
        fresh,
      )?.setAttribute("open", "");
    }
  }

  /**
   * The user's previews meet the rows the server stored: by id once `message.user` named them,
   * else by words, but only against a stored row the page does not show yet (the same words sent
   * twice are two lines). A matched preview takes the row's id so the patch keeps it in place;
   * the previews still unstored are returned, to stay at the end of the stream.
   */
  function carryPreviews(stream, fresh) {
    const openThread = typeof openThreadId === "function" ? openThreadId() : "";
    const removed = (id) =>
      Boolean(
        id &&
          openThread &&
          typeof isUserMessageTombstoned === "function" &&
          isUserMessageTombstoned(openThread, id),
      );
    for (const row of $$("[data-user-message]", fresh)) {
      if (removed(row.getAttribute("data-message-id"))) row.remove();
    }
    const shownIds = new Set(
      $$("[data-user-message]", stream).map((row) => row.getAttribute("data-message-id")),
    );
    const unshown = $$("[data-user-message]", fresh).filter(
      (row) => !shownIds.has(row.getAttribute("data-message-id")),
    );
    const carried = [];
    for (const pending of $$(".utterance--user[data-pending]", stream)) {
      const id = pending.getAttribute("data-message-id");
      if (removed(id)) continue;
      if (id && $(`[data-user-message][data-message-id="${cssEscape(id)}"]`, fresh)) continue;
      const signature = utteranceSignature(pending);
      const stored = id ? null : unshown.find((row) => utteranceSignature(row) === signature);
      if (stored) {
        unshown.splice(unshown.indexOf(stored), 1);
        pending.setAttribute("data-message-id", stored.getAttribute("data-message-id") || "");
      } else {
        carried.push(pending);
      }
    }
    return carried;
  }

  /** What names a line across refreshes: its message, its murmur, or its agent at work. */
  function lineKeys(line) {
    const keys = [];
    if (line.hasAttribute("data-stream-history")) keys.push("history");
    const message = line.getAttribute("data-message-id");
    if (message) keys.push(`message:${message}`);
    const murmur = line.getAttribute("data-murmur-id");
    if (murmur) keys.push(`murmur:${murmur}`);
    const vaultReq = line.getAttribute("data-vault-request-id");
    if (vaultReq) keys.push(`vault:${vaultReq}`);
    const permReq = line.getAttribute("data-permission-approval-id");
    if (permReq) keys.push(`perm:${permReq}`);
    const editPill = line.getAttribute("data-workspace-edit-id");
    if (editPill) keys.push(`wsedit:${editPill}`);
    const agent = line.getAttribute("data-live-agent");
    if (agent) keys.push(`live:${agent}`);
    return keys;
  }

  /**
   * Patch the stream into the server's line by line, then `carried` previews at the end. A line
   * the page shows already keeps its node, changed in place when the server changed it: no
   * entrance replays, the scroll container stays, and a live line becomes the stored reply.
   * Any older lines before the first persisted line of `fresh` stay at the top of the stream.
   */
  function patchStream(stream, fresh, carried) {
    copyAttributes(fresh, stream);
    stream.toggleAttribute("data-stream-pinned", streamPinned);
    const currentChildren = Array.from(stream.children);
    const freshChildren = Array.from(fresh.children);
    const shown = new Map();
    for (const line of currentChildren) {
      for (const key of lineKeys(line)) if (!shown.has(key)) shown.set(key, line);
    }
    let anchor = null;
    for (const line of freshChildren) {
      if (line.hasAttribute("data-stream-history") || line.hasAttribute("data-live-agent")) continue;
      const key = lineKeys(line).find((k) => shown.has(k));
      if (key) {
        anchor = shown.get(key);
        break;
      }
    }
    const anchorIndex = anchor ? currentChildren.indexOf(anchor) : -1;
    const hasOlderRows =
      anchorIndex > 0 &&
      currentChildren.slice(0, anchorIndex).some((node) => !node.hasAttribute("data-stream-history"));
    const preservedPrefix = hasOlderRows ? currentChildren.slice(0, anchorIndex) : [];
    for (const line of preservedPrefix) {
      for (const key of lineKeys(line)) if (shown.get(key) === line) shown.delete(key);
    }
    const claim = (line) => {
      const key = lineKeys(line).find((k) => shown.has(k));
      if (!key) return null;
      const kept = shown.get(key);
      for (const other of lineKeys(kept)) if (shown.get(other) === kept) shown.delete(other);
      return kept;
    };
    const next = [...preservedPrefix];
    for (const line of freshChildren) {
      if (hasOlderRows && line.hasAttribute("data-stream-history")) continue;
      const kept = claim(line);
      if (!kept) {
        next.push(line);
        continue;
      }
      if (
        kept.hasAttribute("data-vault-request-id") &&
        line.hasAttribute("data-vault-request-id") &&
        kept.getAttribute("data-vault-request-id") === line.getAttribute("data-vault-request-id")
      ) {
        next.push(kept);
        continue;
      }
      if (
        kept.hasAttribute("data-permission-approval-id") &&
        line.hasAttribute("data-permission-approval-id") &&
        kept.getAttribute("data-permission-approval-id") ===
          line.getAttribute("data-permission-approval-id")
      ) {
        next.push(kept);
        continue;
      }
      const pendingKeptDraft = $("[data-draft-text]", kept);
      if (pendingKeptDraft) {
        const batch = draftBatchState.get(pendingKeptDraft);
        if (batch && batch.timerId) {
          flushDraftRender(pendingKeptDraft);
        }
      }
      if (!kept.isEqualNode(line)) {
        const wasLive = kept.hasAttribute("data-live-agent");
        if (
          kept.hasAttribute("data-draft") &&
          line.hasAttribute("data-draft") &&
          kept.getAttribute("data-message-id") === line.getAttribute("data-message-id")
        ) {
          const keptDraft = $("[data-draft-text]", kept);
          const freshDraft = $("[data-draft-text]", line);
          const keptRaw = keptDraft?.getAttribute("data-draft-markdown") || "";
          const freshRaw = freshDraft?.getAttribute("data-draft-markdown") || "";
          if (keptDraft && freshDraft && keptRaw.length > freshRaw.length && keptRaw.startsWith(freshRaw)) {
            freshDraft.replaceWith(keptDraft);
          }
        }
        copyAttributes(line, kept);
        kept.replaceChildren(...Array.from(line.childNodes));
        if (wasLive && !line.hasAttribute("data-live-agent")) {
          pulse(kept, "data-settled");
        }
      }
      next.push(kept);
    }
    next.push(...carried);
    const nextSet = new Set(next);
    for (const current of Array.from(stream.children)) {
      if (!nextSet.has(current)) current.remove();
    }
    let cursor = stream.firstElementChild;
    for (const line of next) {
      if (line === cursor) {
        cursor = cursor.nextElementSibling;
        continue;
      }
      const active = document.activeElement;
      const focusedInside =
        active &&
        active !== document.body &&
        typeof line.contains === "function" &&
        line.contains(active)
          ? active
          : null;
      if (line.parentNode === stream && typeof stream.moveBefore === "function") {
        stream.moveBefore(line, cursor);
      } else {
        stream.insertBefore(line, cursor);
      }
      if (
        focusedInside &&
        document.activeElement !== focusedInside &&
        typeof focusedInside.focus === "function"
      ) {
        focusedInside.focus({ preventScroll: true, focusVisible: true });
      }
    }
  }

  /** Prepend one older page of the transcript while keeping the reader's scroll position. */
  async function loadOlderStream(link) {
    const stream = streamRegion();
    if (!stream || stream.hasAttribute("data-loading-older")) return;
    const beforeCursor = link.getAttribute("data-before-cursor") || "";
    if (!beforeCursor) return;
    const navigation = navigationNow();
    stream.setAttribute("data-loading-older", "");
    streamPinned = false;
    syncStreamWatch(stream, stream.scrollTop);
    markStreamScrolled(stream);
    const params = new URLSearchParams(viewSearch());
    params.set("before", beforeCursor);
    try {
      const fragment = await getHtml(`${cosmosData("data-ui-stream-path")}?${params.toString()}`);
      if (navigation !== navigationNow() || !stream.isConnected) return;
      const olderStream = fragment.querySelector("[data-stream]");
      if (!olderStream) return;
      keepMurmursOpen(stream, olderStream);
      const existingKeys = new Set();
      for (const line of Array.from(stream.children)) {
        for (const key of lineKeys(line)) existingKeys.add(key);
      }
      const olderHistory = $("[data-stream-history]", olderStream);
      const currentHistory = $("[data-stream-history]", stream);
      const olderLines = Array.from(olderStream.children).filter((line) => {
        if (line.hasAttribute("data-stream-history") || line.hasAttribute("data-live-agent")) {
          return false;
        }
        return !lineKeys(line).some((key) => existingKeys.has(key));
      });
      const prevHeight = stream.scrollHeight;
      const prevTop = stream.scrollTop;
      const insertTarget = currentHistory
        ? currentHistory.nextElementSibling
        : stream.firstElementChild;
      if (currentHistory) {
        if (olderHistory) currentHistory.replaceWith(olderHistory);
        else currentHistory.remove();
      } else if (olderHistory) {
        stream.insertBefore(olderHistory, insertTarget);
      }
      for (const line of olderLines) {
        stream.insertBefore(line, insertTarget);
      }
      const deltaHeight = stream.scrollHeight - prevHeight;
      if (deltaHeight > 0) {
        stream.scrollTop = prevTop + deltaHeight;
      }
      syncStreamWatch(stream, stream.scrollTop);
      markStreamScrolled(stream);
    } finally {
      stream.removeAttribute("data-loading-older");
    }
  }

  const copiedEndHandlers = new WeakMap();

  function markCopyButtonCopied(button) {
    for (const prev of $$("[data-utterance-copy][data-copied], [data-code-copy][data-copied]")) {
      if (prev !== button) prev.removeAttribute("data-copied");
    }
    const prevEnd = copiedEndHandlers.get(button);
    if (prevEnd && typeof button.removeEventListener === "function") {
      button.removeEventListener("animationend", prevEnd);
    }
    button.removeAttribute("data-copied");
    if (typeof button.getBoundingClientRect === "function") void button.getBoundingClientRect();
    button.setAttribute("data-copied", "");
    const onEnd = () => {
      copiedEndHandlers.delete(button);
      button.removeAttribute("data-copied");
    };
    copiedEndHandlers.set(button, onEnd);
    button.addEventListener("animationend", onEnd, { once: true });
  }

  async function copyTextWithFeedback(button, text) {
    const clipboard = window.navigator && window.navigator.clipboard;
    if (!clipboard || typeof clipboard.writeText !== "function") return;
    markCopyButtonCopied(button);
    try {
      await clipboard.writeText(text);
    } catch (_) {
      button.removeAttribute("data-copied");
    }
  }

  async function copyUtteranceMarkdown(button) {
    const markdown = button.getAttribute("data-utterance-markdown") ?? "";
    return copyTextWithFeedback(button, markdown);
  }

  async function copyCodeBlock(button) {
    const container = typeof button.closest === "function" ? button.closest(".markdown-code") : null;
    if (!container) return;
    const codeEl = $("pre code", container) || $("pre", container);
    if (!codeEl) return;
    const text = (codeEl.textContent ?? "").replace(/\r?\n$/, "");
    return copyTextWithFeedback(button, text);
  }

  document.addEventListener("click", (event) => {
    if (
      event.defaultPrevented ||
      event.button !== 0 ||
      event.metaKey ||
      event.ctrlKey ||
      event.shiftKey ||
      event.altKey
    ) {
      return;
    }
    const codeCopyButton =
      event.target && typeof event.target.closest === "function"
        ? event.target.closest("[data-code-copy]")
        : null;
    if (codeCopyButton) {
      event.preventDefault();
      copyCodeBlock(codeCopyButton);
      return;
    }
    const copyButton =
      event.target && typeof event.target.closest === "function"
        ? event.target.closest("[data-utterance-copy]")
        : null;
    if (copyButton) {
      event.preventDefault();
      copyUtteranceMarkdown(copyButton);
      return;
    }
    const latestButton =
      event.target && typeof event.target.closest === "function"
        ? event.target.closest("[data-stream-latest]")
        : null;
    if (latestButton) {
      event.preventDefault();
      scrollToStreamEnd();
      return;
    }
    const olderLink =
      event.target && typeof event.target.closest === "function"
        ? event.target.closest("[data-stream-older]")
        : null;
    if (olderLink) {
      event.preventDefault();
      loadOlderStream(olderLink);
      return;
    }
    const detailsHit = findExpandableStreamDetails(event.target);
    if (detailsHit) {
      armPendingDetailsToggle(detailsHit.stream);
    }
  });

  function syncComposerTurnFromStream(stream) {
    const form = document.querySelector("form[data-souffle]");
    if (!form || !stream) return;
    if ($("[data-live-agent]", stream)) {
      form.setAttribute("data-composer-turn-active", "");
    } else {
      form.removeAttribute("data-composer-turn-active");
    }
    if (typeof syncComposerSendingLock === "function") syncComposerSendingLock(form);
  }

  function workingPlanDock() {
    return $("[data-working-plan-dock]");
  }

  async function freshWorkingPlanDock() {
    const path = cosmosData("data-ui-plan-path");
    if (!path) return null;
    const fragment = await getHtml(path + viewSearch());
    return fragment.querySelector("[data-working-plan-dock]");
  }

  /** Patch the discreet composer working-plan checklist in place while keeping open cards open. */
  const refreshWorkingPlan = coalesced(async () => {
    const dock = workingPlanDock();
    if (!dock) return;
    const navigation = navigationNow();
    const fresh = await freshWorkingPlanDock();
    if (!fresh || navigation !== navigationNow() || !dock.isConnected) return;
    for (const open of $$("[data-working-plan-card][open]", dock)) {
      const agentId = open.getAttribute("data-plan-agent") || "";
      $(`[data-working-plan-card][data-plan-agent="${cssEscape(agentId)}"]`, fresh)?.setAttribute(
        "open",
        "",
      );
    }
    if (!dock.isEqualNode(fresh)) {
      copyAttributes(fresh, dock);
      dock.replaceChildren(...Array.from(fresh.childNodes));
      settleScroll();
    }
  });

  /**
   * Bring the stream to the server's; keep the user's own previews until they are stored.
   * An answer that arrives after the user moved to another view is dropped.
   */
  const refreshStream = coalesced(async () => {
    const stream = streamRegion();
    if (!stream) return;
    const navigation = navigationNow();
    const fresh = await freshStream();
    if (!fresh || navigation !== navigationNow() || !stream.isConnected) return;
    keepMurmursOpen(stream, fresh);
    patchStream(stream, fresh, carryPreviews(stream, fresh));
    if (typeof syncAllOpenInlineDiffs === "function") syncAllOpenInlineDiffs();
    syncComposerTurnFromStream(stream);
    settleScroll();
  });

  /** Whether `agentId` working in `threadId` speaks into the open circle or DM. */
  function belongsHere(agentId, threadId) {
    const params = new URLSearchParams(viewSearch());
    const circle = params.get("circle");
    if (circle) return threadId === circle;
    const agent = params.get("agent");
    if (!agent) return false;
    const circles = new Set($$("[data-circle-id]").map((link) => link.getAttribute("data-circle-id")));
    return agentId === agent && !circles.has(threadId);
  }

  function deltaBelongsHere(event) {
    return belongsHere(event.conversation_id, event.thread_id);
  }

  /* ---- live Markdown rendering for streamed drafts (matches server pulldown-cmark rules) ---- */

  const SAFE_MARKDOWN_SCHEMES = ["http", "https", "mailto"];
  const MAX_LIVE_DRAFT_CHARS = 262144;

  function hasControlChars(str) {
    for (let i = 0; i < str.length; i += 1) {
      const code = str.charCodeAt(i);
      if (code <= 0x1f || (code >= 0x7f && code <= 0x9f)) return true;
    }
    return false;
  }

  function isSafeMarkdownUrl(url) {
    const trimmed = String(url ?? "").trim();
    if (!trimmed || hasControlChars(trimmed)) return false;
    const lowerPrefix = trimmed.slice(0, 3).toLowerCase();
    if (trimmed.startsWith("//") || trimmed.startsWith("\\") || lowerPrefix === "%5c") {
      return false;
    }
    const match = trimmed.match(/[:/?#]/);
    if (!match || match[0] !== ":") return true;
    const scheme = trimmed.slice(0, match.index).toLowerCase();
    return SAFE_MARKDOWN_SCHEMES.includes(scheme);
  }

  function isAsciiPunct(code) {
    return (
      (code >= 0x21 && code <= 0x2f) ||
      (code >= 0x3a && code <= 0x40) ||
      (code >= 0x5b && code <= 0x60) ||
      (code >= 0x7b && code <= 0x7e)
    );
  }

  function unescapeMarkdown(text) {
    let out = "";
    for (let i = 0; i < text.length; i += 1) {
      if (text.charCodeAt(i) === 0x5c && i + 1 < text.length && isAsciiPunct(text.charCodeAt(i + 1))) {
        i += 1;
      }
      out += text[i];
    }
    return out;
  }

  function findClosingBracket(text, openIndex) {
    let depth = 0;
    for (let i = openIndex; i < text.length; i += 1) {
      const code = text.charCodeAt(i);
      if (code === 0x5c) {
        i += 1;
        continue;
      }
      if (code === 0x60) {
        let ticks = 1;
        while (i + ticks < text.length && text.charCodeAt(i + ticks) === 0x60) ticks += 1;
        const fence = text.slice(i, i + ticks);
        const closeTicks = text.indexOf(fence, i + ticks);
        if (closeTicks < 0) return -1;
        i = closeTicks + ticks - 1;
        continue;
      }
      if (code === 0x5b) depth += 1;
      else if (code === 0x5d) {
        depth -= 1;
        if (depth === 0) return i;
      }
    }
    return -1;
  }

  function parseLinkDestination(text, startIndex) {
    let i = startIndex;
    while (i < text.length && /[ \t\n]/.test(text[i])) i += 1;
    if (i >= text.length) return null;
    let rawUrl = "";
    if (text.charCodeAt(i) === 0x3c) {
      i += 1;
      const urlStart = i;
      while (i < text.length && text.charCodeAt(i) !== 0x3e && text[i] !== "\n") {
        if (text.charCodeAt(i) === 0x5c) i += 1;
        i += 1;
      }
      if (i >= text.length || text.charCodeAt(i) !== 0x3e) return null;
      rawUrl = text.slice(urlStart, i);
      i += 1;
    } else {
      const urlStart = i;
      let parens = 0;
      while (i < text.length && !/[ \t\n]/.test(text[i])) {
        const code = text.charCodeAt(i);
        if (code === 0x5c && i + 1 < text.length) {
          i += 2;
          continue;
        }
        if (code === 0x28) parens += 1;
        else if (code === 0x29) {
          if (parens === 0) break;
          parens -= 1;
        }
        i += 1;
      }
      rawUrl = text.slice(urlStart, i);
    }
    while (i < text.length && /[ \t\n]/.test(text[i])) i += 1;
    let rawTitle = "";
    if (i < text.length && (text[i] === "\"" || text[i] === "'")) {
      const quote = text[i];
      i += 1;
      const titleStart = i;
      while (i < text.length && text[i] !== quote) {
        if (text.charCodeAt(i) === 0x5c) i += 1;
        i += 1;
      }
      if (i >= text.length || text[i] !== quote) return null;
      rawTitle = text.slice(titleStart, i);
      i += 1;
      while (i < text.length && /[ \t\n]/.test(text[i])) i += 1;
    }
    if (i >= text.length || text.charCodeAt(i) !== 0x29) return null;
    return {
      url: unescapeMarkdown(rawUrl),
      title: rawTitle ? unescapeMarkdown(rawTitle) : "",
      nextIndex: i + 1,
    };
  }

  function isWordChar(ch) {
    return Boolean(ch && /[a-zA-Z0-9]/.test(ch));
  }

  function findClosingDelim(text, fromIndex, delim) {
    const ch = delim[0];
    const len = delim.length;
    for (let i = fromIndex; i <= text.length - len; i += 1) {
      const code = text.charCodeAt(i);
      if (code === 0x5c) {
        i += 1;
        continue;
      }
      if (code === 0x60) {
        let ticks = 1;
        while (i + ticks < text.length && text.charCodeAt(i + ticks) === 0x60) ticks += 1;
        const fence = text.slice(i, i + ticks);
        const closeTicks = text.indexOf(fence, i + ticks);
        if (closeTicks < 0) break;
        i = closeTicks + ticks - 1;
        continue;
      }
      if (code === 0x5b) {
        const bracketEnd = findClosingBracket(text, i);
        if (bracketEnd > i && text.charCodeAt(bracketEnd + 1) === 0x28) {
          const dest = parseLinkDestination(text, bracketEnd + 2);
          if (dest) {
            i = dest.nextIndex - 1;
            continue;
          }
        }
      }
      if (!text.startsWith(delim, i)) continue;
      if (i > fromIndex && /\s/.test(text[i - 1])) continue;
      if ((ch === "*" || ch === "_") && len === 1) {
        if (text[i + 1] === ch || (i > 0 && text[i - 1] === ch)) continue;
      }
      if (ch === "_" && isWordChar(text[i + len])) continue;
      return i;
    }
    return -1;
  }

  const BARE_URL_RE = /(?:https?:\/\/[^\s<>"]+)|(?:(?:localhost|127\.0\.0\.1|\[::1\]):\d+(?:\/[^\s<>"]*)?)/gi;
  const LOCAL_DEV_HOSTPORT_RE = /^(?:localhost|127\.0\.0\.1|\[::1\]):(\d+)(?:[/?#]|$)/i;
  const HTTP_SCHEME_RE = /^https?:\/\//i;
  const HTTP_SCHEME_PREFIX = "http:" + "//";

  function parseLocalDevHostPortUrl(candidate) {
    const m = LOCAL_DEV_HOSTPORT_RE.exec(candidate);
    if (!m) return null;
    const port = Number.parseInt(m[1], 10);
    if (!Number.isInteger(port) || port <= 0 || port > 65535) return null;
    const full = `${HTTP_SCHEME_PREFIX}${candidate}`;
    return isSafeMarkdownUrl(full) ? full : null;
  }

  function extractInlineCodeLinkUrl(raw) {
    const trimmed = String(raw ?? "").trim();
    if (!trimmed || /\s/.test(trimmed) || hasControlChars(trimmed)) return null;
    if (HTTP_SCHEME_RE.test(trimmed)) {
      const after = trimmed.slice(trimmed.indexOf("://") + 3);
      const host = after.split(/[/?#]/)[0];
      return host && isSafeMarkdownUrl(trimmed) ? trimmed : null;
    }
    return parseLocalDevHostPortUrl(trimmed);
  }

  function trimTrailingUrlPunct(token) {
    let s = token;
    while (s.length > 0) {
      const last = s[s.length - 1];
      const strip =
        ".,;:!?»\"'…".includes(last) ||
        (last === ")" && (s.match(/\)/g) || []).length > (s.match(/\(/g) || []).length) ||
        (last === "]" && (s.match(/\]/g) || []).length > (s.match(/\[/g) || []).length) ||
        (last === "}" && (s.match(/\}/g) || []).length > (s.match(/\{/g) || []).length);
      if (strip) s = s.slice(0, -1);
      else break;
    }
    return s;
  }

  function appendPlainTextWithAutolinks(parent, text, inLink) {
    if (!text) return;
    if (inLink) {
      parent.append(text);
      return;
    }
    BARE_URL_RE.lastIndex = 0;
    let cursor = 0;
    let match = null;
    while ((match = BARE_URL_RE.exec(text)) !== null) {
      const start = match.index;
      if (start > 0 && !/[\s(\[{"'«—–]/.test(text[start - 1])) continue;
      const clean = trimTrailingUrlPunct(match[0]);
      if (!clean) continue;
      const href = HTTP_SCHEME_RE.test(clean)
        ? isSafeMarkdownUrl(clean)
          ? clean
          : null
        : parseLocalDevHostPortUrl(clean);
      if (!href) continue;
      if (start > cursor) parent.append(text.slice(cursor, start));
      const linkEl = document.createElement("a");
      linkEl.setAttribute("href", href);
      linkEl.textContent = clean;
      parent.append(linkEl);
      cursor = start + clean.length;
    }
    if (cursor < text.length) parent.append(text.slice(cursor));
  }

  function appendMarkdownInlines(parent, text, inLink) {
    let buf = "";
    const flushText = () => {
      if (buf.length > 0) {
        appendPlainTextWithAutolinks(parent, buf, inLink);
        buf = "";
      }
    };
    let i = 0;
    while (i < text.length) {
      const ch = text[i];
      const code = text.charCodeAt(i);
      if (ch === "\n") {
        buf = buf.replace(/ +$/, "");
        flushText();
        parent.append(document.createElement("br"));
        i += 1;
        continue;
      }
      if (code === 0x5c && i + 1 < text.length) {
        if (text[i + 1] === "\n") {
          flushText();
          parent.append(document.createElement("br"));
          i += 2;
          continue;
        }
        if (isAsciiPunct(text.charCodeAt(i + 1))) {
          buf += text[i + 1];
          i += 2;
          continue;
        }
      }
      if (code === 0x60) {
        let tickLen = 1;
        while (i + tickLen < text.length && text.charCodeAt(i + tickLen) === 0x60) tickLen += 1;
        let searchFrom = i + tickLen;
        let closeAt = -1;
        while (searchFrom < text.length) {
          const idx = text.indexOf("`".repeat(tickLen), searchFrom);
          if (idx < 0) break;
          const beforeOk = idx === 0 || text.charCodeAt(idx - 1) !== 0x60;
          const afterOk =
            idx + tickLen >= text.length || text.charCodeAt(idx + tickLen) !== 0x60;
          if (beforeOk && afterOk) {
            closeAt = idx;
            break;
          }
          searchFrom = idx + 1;
        }
        if (closeAt >= 0) {
          flushText();
          let rawCode = text.slice(i + tickLen, closeAt).replace(/\n/g, " ");
          if (
            rawCode.length >= 2 &&
            rawCode.startsWith(" ") &&
            rawCode.endsWith(" ") &&
            rawCode.trim().length > 0
          ) {
            rawCode = rawCode.slice(1, -1);
          }
          const codeEl = document.createElement("code");
          codeEl.textContent = rawCode;
          const codeHref = !inLink ? extractInlineCodeLinkUrl(rawCode) : null;
          if (codeHref) {
            const linkEl = document.createElement("a");
            linkEl.setAttribute("href", codeHref);
            linkEl.className = "utterance__code-link";
            linkEl.append(codeEl);
            parent.append(linkEl);
          } else {
            parent.append(codeEl);
          }
          i = closeAt + tickLen;
          continue;
        }
        buf += text.slice(i, i + tickLen);
        i += tickLen;
        continue;
      }
      if (code === 0x3c) {
        const autolink = text.slice(i).match(/^<([a-zA-Z][a-zA-Z0-9+.-]{1,31}:[^\s<>]+)>/);
        if (autolink) {
          const targetUrl = autolink[1];
          flushText();
          if (!inLink && isSafeMarkdownUrl(targetUrl)) {
            const linkEl = document.createElement("a");
            linkEl.setAttribute("href", targetUrl);
            linkEl.textContent = targetUrl;
            parent.append(linkEl);
          } else {
            parent.append(autolink[0]);
          }
          i += autolink[0].length;
          continue;
        }
      }
      if (code === 0x5b || (ch === "!" && text.charCodeAt(i + 1) === 0x5b)) {
        const isImage = ch === "!";
        const bracketStart = isImage ? i + 1 : i;
        const bracketEnd = findClosingBracket(text, bracketStart);
        if (bracketEnd > bracketStart && text.charCodeAt(bracketEnd + 1) === 0x28) {
          const dest = parseLinkDestination(text, bracketEnd + 2);
          if (dest) {
            flushText();
            const label = text.slice(bracketStart + 1, bracketEnd);
            if (!inLink && isSafeMarkdownUrl(dest.url)) {
              const linkEl = document.createElement("a");
              linkEl.setAttribute("href", dest.url);
              if (dest.title) linkEl.setAttribute("title", dest.title);
              appendMarkdownInlines(linkEl, label, true);
              parent.append(linkEl);
            } else {
              appendMarkdownInlines(parent, label, true);
            }
            i = dest.nextIndex;
            continue;
          }
        }
      }
      if (text.startsWith("~~", i) && i + 2 < text.length && !/\s/.test(text[i + 2])) {
        const closeStrike = findClosingDelim(text, i + 2, "~~");
        if (closeStrike > i + 2) {
          flushText();
          const delEl = document.createElement("del");
          appendMarkdownInlines(delEl, text.slice(i + 2, closeStrike), inLink);
          parent.append(delEl);
          i = closeStrike + 2;
          continue;
        }
      }
      if (ch === "*" || ch === "_") {
        const canOpen = ch === "*" || i === 0 || !isWordChar(text[i - 1]);
        if (canOpen) {
          let run = 1;
          while (i + run < text.length && text[i + run] === ch) run += 1;
          const tryLen = Math.min(run, 3);
          if (i + tryLen < text.length && !/\s/.test(text[i + tryLen])) {
            let matchedLen = 0;
            let closeAt = -1;
            for (let len = tryLen; len >= 1; len -= 1) {
              const idx = findClosingDelim(text, i + len, ch.repeat(len));
              if (idx > i + len) {
                matchedLen = len;
                closeAt = idx;
                break;
              }
            }
            if (matchedLen > 0 && closeAt >= 0) {
              flushText();
              const innerText = text.slice(i + matchedLen, closeAt);
              if (matchedLen === 3) {
                const emEl = document.createElement("em");
                const strongEl = document.createElement("strong");
                appendMarkdownInlines(strongEl, innerText, inLink);
                emEl.append(strongEl);
                parent.append(emEl);
              } else {
                const tagEl = document.createElement(matchedLen === 2 ? "strong" : "em");
                appendMarkdownInlines(tagEl, innerText, inLink);
                parent.append(tagEl);
              }
              i = closeAt + matchedLen;
              continue;
            }
          }
        }
      }
      buf += ch;
      i += 1;
    }
    flushText();
  }

  function isThematicBreakLine(line) {
    return /^ {0,3}(?:\*[ \t]*\*[ \t]*(?:\*[ \t]*)+|-[ \t]*-[ \t]*(?:-[ \t]*)+|_[ \t]*_[ \t]*(?:_[ \t]*)+)$/.test(
      line,
    );
  }

  function matchFenceOpen(line) {
    const m = line.match(/^( {0,3})(`{3,}|~{3,})(.*)$/);
    if (!m) return null;
    const fence = m[2];
    const info = m[3] || "";
    if (fence[0] === "`" && info.includes("`")) return null;
    const langToken = unescapeMarkdown(info.trim().split(/\s+/)[0] || "");
    return { char: fence[0], length: fence.length, lang: langToken };
  }

  function isFenceClose(line, fence) {
    const m = line.match(/^ {0,3}(`{3,}|~{3,})[ \t]*$/);
    return Boolean(m && m[1][0] === fence.char && m[1].length >= fence.length);
  }

  function matchAtxHeading(line) {
    const m = line.match(/^ {0,3}(#{1,6})(?:[ \t]+(.*?))?[ \t]*#*$/);
    if (!m) return null;
    const rawAfter = line.slice(line.indexOf(m[1]) + m[1].length);
    if (rawAfter.length > 0 && !/^[ \t#]/.test(rawAfter)) return null;
    return { level: m[1].length, text: m[2] ?? "" };
  }

  function matchListItem(line) {
    if (isThematicBreakLine(line)) return null;
    const ul = line.match(/^( {0,3})([-*+])(?:[ \t]+(.*)|[ \t]*)$/);
    if (ul) {
      return {
        kind: "ul",
        marker: ul[2],
        indent: ul[1].length + 2,
        start: 1,
        text: ul[3] ?? "",
      };
    }
    const ol = line.match(/^( {0,3})(\d{1,9})([\x2e\x29])(?:[ \t]+(.*)|[ \t]*)$/);
    if (ol) {
      return {
        kind: "ol",
        marker: ol[3],
        indent: ol[1].length + ol[2].length + 2,
        start: Number(ol[2]),
        text: ol[4] ?? "",
      };
    }
    return null;
  }

  function splitTableCells(line) {
    let trimmed = line.trim();
    if (trimmed.startsWith("|")) trimmed = trimmed.slice(1);
    if (trimmed.endsWith("|") && !trimmed.endsWith("\\|")) trimmed = trimmed.slice(0, -1);
    const cells = [];
    let current = "";
    for (let i = 0; i < trimmed.length; i += 1) {
      if (trimmed.charCodeAt(i) === 0x5c && i + 1 < trimmed.length && trimmed[i + 1] === "|") {
        current += "|";
        i += 1;
      } else if (trimmed[i] === "|") {
        cells.push(current.trim());
        current = "";
      } else {
        current += trimmed[i];
      }
    }
    cells.push(current.trim());
    return cells;
  }

  function parseTableAlignments(headerLine, delimiterLine) {
    if (!headerLine || !delimiterLine) return null;
    if (!headerLine.includes("|") || !delimiterLine.includes("|")) return null;
    const headers = splitTableCells(headerLine);
    const delims = splitTableCells(delimiterLine);
    if (!headers.length || headers.length !== delims.length) return null;
    const alignments = [];
    for (const cell of delims) {
      if (!/^:?-+:?$/.test(cell)) return null;
      const left = cell.startsWith(":");
      const right = cell.endsWith(":");
      alignments.push(left && right ? "center" : right ? "right" : left ? "left" : "");
    }
    return { headers, alignments };
  }

  function leadingSpaces(line) {
    let count = 0;
    while (count < line.length && line[count] === " ") count += 1;
    return count;
  }

  function startsNewBlock(lines, index) {
    const line = lines[index];
    if (/^\s*$/.test(line)) return true;
    if (matchFenceOpen(line)) return true;
    if (matchAtxHeading(line)) return true;
    if (isThematicBreakLine(line)) return true;
    if (/^ {0,3}>/.test(line)) return true;
    if (matchListItem(line)) return true;
    if (index + 1 < lines.length && parseTableAlignments(line, lines[index + 1])) return true;
    return false;
  }

  function createCodeCopyButton() {
    const button = document.createElement("button");
    button.setAttribute("type", "button");
    button.className = "markdown-code__copy";
    button.setAttribute("data-code-copy", "");
    button.setAttribute("aria-label", "Copy code");
    button.setAttribute("title", "Copy code");
    const slot = document.createElement("span");
    slot.className = "meridian__glyph-slot";
    const glyphTemplate = $(".meridian__glyph--copy");
    if (glyphTemplate && typeof glyphTemplate.cloneNode === "function") {
      slot.append(glyphTemplate.cloneNode(true));
    }
    button.append(slot);
    return button;
  }

  function renderMarkdownBlocks(container, source, blocksMeta) {
    const normalized = String(source ?? "").replace(/\r\n?/g, "\n");
    if (!normalized) return;
    const lines = normalized.split("\n");
    const lineStarts = blocksMeta ? new Array(lines.length) : null;
    if (lineStarts) {
      let pos = 0;
      for (let k = 0; k < lines.length; k += 1) {
        lineStarts[k] = pos;
        pos += lines[k].length + 1;
      }
    }
    if (lines.length > 1 && lines[lines.length - 1] === "") lines.pop();
    let i = 0;
    while (i < lines.length) {
      const line = lines[i];
      if (/^\s*$/.test(line)) {
        i += 1;
        continue;
      }
      const blockStart = lineStarts ? lineStarts[i] : 0;
      const fence = matchFenceOpen(line);
      if (fence) {
        i += 1;
        const codeLines = [];
        let closed = false;
        while (i < lines.length) {
          if (isFenceClose(lines[i], fence)) {
            closed = true;
            i += 1;
            break;
          }
          codeLines.push(lines[i]);
          i += 1;
        }
        const wrapEl = document.createElement("div");
        wrapEl.className = "markdown-code";
        const preEl = document.createElement("pre");
        const codeEl = document.createElement("code");
        if (fence.lang) codeEl.className = `language-${fence.lang}`;
        const joined = codeLines.join("\n");
        codeEl.textContent = closed && codeLines.length > 0 ? `${joined}\n` : joined;
        preEl.append(codeEl);
        wrapEl.append(preEl, createCodeCopyButton());
        container.append(wrapEl);
        if (blocksMeta) blocksMeta.push(blockStart);
        continue;
      }
      const heading = matchAtxHeading(line);
      if (heading) {
        const hEl = document.createElement(`h${heading.level}`);
        appendMarkdownInlines(hEl, heading.text, false);
        container.append(hEl);
        if (blocksMeta) blocksMeta.push(blockStart);
        i += 1;
        continue;
      }
      if (isThematicBreakLine(line)) {
        container.append(document.createElement("hr"));
        if (blocksMeta) blocksMeta.push(blockStart);
        i += 1;
        continue;
      }
      if (/^ {0,3}>/.test(line)) {
        const quoteLines = [];
        while (i < lines.length && /^ {0,3}>/.test(lines[i])) {
          quoteLines.push(lines[i].replace(/^ {0,3}> ?/, ""));
          i += 1;
        }
        const quoteEl = document.createElement("blockquote");
        renderMarkdownBlocks(quoteEl, quoteLines.join("\n"));
        container.append(quoteEl);
        if (blocksMeta) blocksMeta.push(blockStart);
        continue;
      }
      const tableSpec =
        i + 1 < lines.length ? parseTableAlignments(line, lines[i + 1]) : null;
      if (tableSpec) {
        const wrapEl = document.createElement("div");
        wrapEl.className = "markdown-table";
        const tableEl = document.createElement("table");
        const theadEl = document.createElement("thead");
        const headRow = document.createElement("tr");
        tableSpec.headers.forEach((cellText, col) => {
          const thEl = document.createElement("th");
          if (tableSpec.alignments[col]) {
            thEl.setAttribute("style", `text-align: ${tableSpec.alignments[col]}`);
          }
          appendMarkdownInlines(thEl, cellText, false);
          headRow.append(thEl);
        });
        theadEl.append(headRow);
        tableEl.append(theadEl);
        i += 2;
        const bodyRows = [];
        while (i < lines.length && !startsNewBlock(lines, i) && lines[i].includes("|")) {
          bodyRows.push(splitTableCells(lines[i]));
          i += 1;
        }
        if (bodyRows.length > 0) {
          const tbodyEl = document.createElement("tbody");
          for (const rowCells of bodyRows) {
            const trEl = document.createElement("tr");
            for (let col = 0; col < tableSpec.alignments.length; col += 1) {
              const tdEl = document.createElement("td");
              if (tableSpec.alignments[col]) {
                tdEl.setAttribute("style", `text-align: ${tableSpec.alignments[col]}`);
              }
              appendMarkdownInlines(tdEl, rowCells[col] ?? "", false);
              trEl.append(tdEl);
            }
            tbodyEl.append(trEl);
          }
          tableEl.append(tbodyEl);
        }
        wrapEl.append(tableEl);
        container.append(wrapEl);
        if (blocksMeta) blocksMeta.push(blockStart);
        continue;
      }
      const firstItem = matchListItem(line);
      if (firstItem) {
        const listEl = document.createElement(firstItem.kind);
        if (firstItem.kind === "ol" && firstItem.start !== 1) {
          listEl.setAttribute("start", String(firstItem.start));
        }
        while (i < lines.length) {
          const item = matchListItem(lines[i]);
          if (!item || item.kind !== firstItem.kind || item.marker !== firstItem.marker) break;
          i += 1;
          const itemLines = [item.text];
          while (i < lines.length) {
            if (/^\s*$/.test(lines[i])) {
              let look = i + 1;
              while (look < lines.length && /^\s*$/.test(lines[look])) look += 1;
              if (look < lines.length && leadingSpaces(lines[look]) >= item.indent) {
                itemLines.push("");
                i += 1;
                continue;
              }
              break;
            }
            if (leadingSpaces(lines[i]) >= item.indent) {
              itemLines.push(lines[i].slice(item.indent));
              i += 1;
              continue;
            }
            break;
          }
          const liEl = document.createElement("li");
          const task = itemLines[0].match(/^\x5b([ xX])\x5d(?:[ \t]+(.*)|[ \t]*)$/);
          if (task) {
            itemLines[0] = task[2] ?? "";
            const checkbox = document.createElement("input");
            checkbox.setAttribute("disabled", "");
            checkbox.setAttribute("type", "checkbox");
            if (task[1].toLowerCase() === "x") checkbox.setAttribute("checked", "");
            liEl.append(checkbox);
            if (itemLines[0].length > 0) liEl.append(" ");
          }
          const hasSubBlocks = itemLines.some(
            (sub, idx) => idx > 0 && (sub === "" || startsNewBlock(itemLines, idx)),
          );
          if (!hasSubBlocks) {
            appendMarkdownInlines(liEl, itemLines.join("\n"), false);
          } else {
            const temp = document.createElement("div");
            renderMarkdownBlocks(temp, itemLines.join("\n"));
            const blocks = Array.from(temp.childNodes);
            if (blocks[0]?.tagName === "P") {
              liEl.append(...Array.from(blocks[0].childNodes), ...blocks.slice(1));
            } else {
              liEl.append(...blocks);
            }
          }
          listEl.append(liEl);
        }
        container.append(listEl);
        if (blocksMeta) blocksMeta.push(blockStart);
        continue;
      }
      const paraLines = [line];
      i += 1;
      let setextLevel = 0;
      while (i < lines.length && !startsNewBlock(lines, i)) {
        if (/^ {0,3}=+[ \t]*$/.test(lines[i])) {
          setextLevel = 1;
          i += 1;
          break;
        }
        if (/^ {0,3}-+[ \t]*$/.test(lines[i])) {
          setextLevel = 2;
          i += 1;
          break;
        }
        paraLines.push(lines[i]);
        i += 1;
      }
      const blockEl = document.createElement(setextLevel ? `h${setextLevel}` : "p");
      appendMarkdownInlines(blockEl, paraLines.join("\n"), false);
      container.append(blockEl);
      if (blocksMeta) blocksMeta.push(blockStart);
    }
  }

  const DRAFT_BATCH_MS = 33;
  const draftMarkdownCache = new WeakMap();
  const draftBatchState = new WeakMap();

  function renderDraftMarkdown(target, source) {
    target.classList?.add?.("utterance__text--markdown");
    const normalized = String(source ?? "").replace(/\r\n?/g, "\n");
    if (!normalized) {
      draftMarkdownCache.delete(target);
      target.replaceChildren();
      return;
    }
    const cached = draftMarkdownCache.get(target);
    const hasOnlyElementChildren = Array.from(target.childNodes).every((n) => n.nodeType === 1);
    const canReusePrefix =
      hasOnlyElementChildren &&
      Boolean(cached) &&
      cached.frozenCount > 0 &&
      normalized.startsWith(cached.frozenPrefix) &&
      target.childNodes.length >= cached.frozenCount;

    const frozenPrefix = canReusePrefix ? cached.frozenPrefix : "";
    const frozenCount = canReusePrefix ? cached.frozenCount : 0;
    const tailSource = frozenCount > 0 ? normalized.slice(frozenPrefix.length) : normalized;

    const temp = document.createElement("div");
    const tailStarts = [];
    renderMarkdownBlocks(temp, tailSource, tailStarts);
    const freshTail = Array.from(temp.childNodes);

    if (!hasOnlyElementChildren) {
      target.replaceChildren(...freshTail);
    } else {
      for (let k = 0; k < freshTail.length; k += 1) {
        const idx = frozenCount + k;
        const existing = target.childNodes[idx];
        const nextNode = freshTail[k];
        if (!existing) {
          target.append(nextNode);
        } else if (
          existing.nodeType === 1 &&
          nextNode.nodeType === 1 &&
          existing.className === "markdown-code" &&
          nextNode.className === "markdown-code"
        ) {
          const existingPre = $("pre", existing);
          const nextPre = $("pre", nextNode);
          if (existingPre && nextPre && !existingPre.isEqualNode(nextPre)) {
            existingPre.replaceWith(nextPre);
          } else if (!existingPre || !nextPre) {
            existing.replaceWith(nextNode);
          }
        } else if (!existing.isEqualNode(nextNode)) {
          existing.replaceWith(nextNode);
        }
      }
      while (target.childNodes.length > frozenCount + freshTail.length) {
        target.childNodes[target.childNodes.length - 1].remove();
      }
    }

    let nextFrozenPrefix = frozenPrefix;
    let nextFrozenCount = frozenCount;
    if (tailStarts.length >= 4) {
      const advance = tailStarts.length - 3;
      nextFrozenPrefix += tailSource.slice(0, tailStarts[advance]);
      nextFrozenCount += advance;
    }
    draftMarkdownCache.set(target, {
      frozenPrefix: nextFrozenPrefix,
      frozenCount: nextFrozenCount,
    });
  }

  function flushDraftRender(text) {
    const state = draftBatchState.get(text);
    if (state && state.timerId) {
      if (typeof clearTimeout === "function") clearTimeout(state.timerId);
      state.timerId = 0;
    }
    const raw = text.getAttribute("data-draft-markdown") ?? text.textContent ?? "";
    if (raw.length >= 65536) {
      draftMarkdownCache.delete(text);
      text.textContent = raw;
    } else {
      renderDraftMarkdown(text, raw);
    }
    if (state) {
      state.lastStamp = typeof performance !== "undefined" ? performance.now() : 0;
    }
  }

  /** A delta for a draft this page does not show yet re-reads the stream, which renders it. */
  function appendDelta(event) {
    const stream = streamRegion();
    if (!stream || !deltaBelongsHere(event)) return;
    const draft = $(`[data-draft][data-message-id="${cssEscape(event.message_id)}"]`, stream);
    const text = draft ? $("[data-draft-text]", draft) : null;
    if (!text) {
      refreshStream();
      return;
    }
    const prev = text.getAttribute("data-draft-markdown") ?? text.textContent ?? "";
    if (prev.length >= MAX_LIVE_DRAFT_CHARS) {
      return;
    }
    const remaining = MAX_LIVE_DRAFT_CHARS - prev.length;
    const chunk = String(event.delta ?? "").slice(0, remaining);
    const raw = prev + chunk;
    text.setAttribute("data-draft-markdown", raw);

    const canBatch =
      typeof setTimeout === "function" &&
      typeof performance !== "undefined" &&
      raw.length < 65536;
    if (!canBatch) {
      flushDraftRender(text);
      settleScroll();
      return;
    }

    let state = draftBatchState.get(text);
    if (!state) {
      state = { lastStamp: 0, timerId: 0 };
      draftBatchState.set(text, state);
    }
    const now = performance.now();
    const elapsed = state.lastStamp > 0 ? now - state.lastStamp : DRAFT_BATCH_MS;
    if (!state.timerId && elapsed >= DRAFT_BATCH_MS) {
      flushDraftRender(text);
      settleScroll();
      return;
    }
    if (!state.timerId) {
      const delay = Math.max(1, DRAFT_BATCH_MS - Math.max(0, elapsed));
      state.timerId = setTimeout(() => {
        state.timerId = 0;
        if (!text.isConnected) return;
        flushDraftRender(text);
        settleScroll();
      }, delay);
    }
  }

  function clearComposerLaunchAfterRefresh(refreshPromise, form, launchTicket) {
    if (!launchTicket || typeof composerClearLaunchBusy !== "function") return;
    Promise.resolve(refreshPromise).then(() => {
      const liveForm = document.querySelector("form[data-souffle]") || form;
      if (liveForm) composerClearLaunchBusy(liveForm, launchTicket);
    });
  }

  onEvent("message.delta", appendDelta);
  onEvent("turn.completed", (event) => {
    const stream = streamRegion();
    const form = document.querySelector("form[data-souffle]");
    const openThread = typeof openThreadId === "function" ? openThreadId(form) : "";
    if (
      new URLSearchParams(viewSearch()).get("circle") === event.thread_id ||
      (openThread && openThread === event.thread_id) ||
      (stream && Boolean($("[data-live-agent]", stream)))
    ) {
      const launchTicket =
        form && typeof composerActiveLaunchTicket === "function"
          ? composerActiveLaunchTicket(form)
          : 0;
      clearComposerLaunchAfterRefresh(refreshStream(), form, launchTicket);
      refreshWorkingPlan();
    }
  });
  // A whisper sent in this circle, a workspace edit, or a working-plan update takes its place immediately.
  onEvent("tool.end", (event) => {
    if (!event.ok || !event.result) return;
    if (
      event.result.working_plan_updated &&
      belongsHere(event.agent_id || event.conversation_id, event.thread_id)
    ) {
      refreshWorkingPlan();
      return;
    }
    if (
      Array.isArray(event.result.journal_entries) &&
      event.result.journal_entries.length > 0 &&
      belongsHere(event.agent_id || event.conversation_id, event.thread_id)
    ) {
      refreshStream();
      return;
    }
    if (!event.result.to_agent_id) return;
    if (new URLSearchParams(viewSearch()).get("circle") === event.thread_id) {
      if (typeof orreryView === "function") {
        orreryView()?.pulseWhisper(event.agent_id || event.conversation_id, event.result.to_agent_id);
      }
      refreshStream();
    }
  });
  // An agent here starts, changes or ends its work, or one shown here moves on: re-read the
  // stream, whose live lines the server renders (it names the tool and the phase, never the
  // script). A refresh patches in place, so a change that shows nothing new costs nothing.
  onEvent("presence.changed", (event) => {
    const stream = streamRegion();
    if (!stream) return;
    const shown = $(`[data-live-agent="${cssEscape(event.agent_id)}"]`, stream);
    if (shown || belongsHere(event.agent_id, event.thread_id)) {
      const form = document.querySelector("form[data-souffle]");
      const launchTicket =
        form && typeof composerActiveLaunchTicket === "function"
          ? composerActiveLaunchTicket(form)
          : 0;
      clearComposerLaunchAfterRefresh(refreshStream(), form, launchTicket);
    }
  });

