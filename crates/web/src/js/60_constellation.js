
  /* ---- constellation: navigation between server-rendered views without a reload ---- */

  let navigationTicket = 0;

  /** Keep star elements alive across views so CSS can glide them to their new places. */
  function morphConstellation(current, fresh) {
    invalidateOrbitPlacement();
    if (!current || !fresh) return;
    const kept = new Map(
      $$("[data-agent-id]", current).map((star) => [star.getAttribute("data-agent-id"), star]),
    );
    const next = $$("[data-agent-id]", fresh).map((star) => {
      const existing = kept.get(star.getAttribute("data-agent-id"));
      if (!existing) return star;
      kept.delete(star.getAttribute("data-agent-id"));
      labelWidths.delete(existing);
      copyAttributes(star, existing);
      existing.replaceChildren(...Array.from(star.childNodes));
      return existing;
    });
    current.replaceChildren(...next);
  }

  function morphCosmos(root, fresh) {
    copyAttributes(fresh, root);
    const field = $("[data-field]", root);
    const freshField = $("[data-field]", fresh);
    if (field && freshField) {
      copyAttributes(freshField, field);
      morphConstellation($("[data-constellation]", field), $("[data-constellation]", freshField));
      // Circle threads belong to the field view only: take the fresh layer (or none) as is.
      $("[data-threads]", field)?.remove();
      // Right under the stars, so a sky canvas the script painted stays beneath both.
      const threads = $("[data-threads]", freshField);
      if (threads) field.insertBefore(threads, $("[data-constellation]", field));
    }
    const openWorkspace = $("[data-workspace-dialog][open]", root);
    const openTerminal = $("[data-terminal-dialog][open]", root);
    const openBrowser = $("[data-browser-dialog][open]", root);
    const openRoutines = $("[data-routines-dialog][open]", root);
    const openVault = $("[data-vault-dialog][open]", root);
    const openPermissions = $("[data-permissions-dialog][open]", root);
    const desiredChildren = Array.from(fresh.children).map((child) => {
      if (child.matches("[data-field]") && field) return field;
      if (child.matches("[data-workspace-dialog]") && openWorkspace) return openWorkspace;
      if (child.matches("[data-terminal-dialog]") && openTerminal) return openTerminal;
      if (child.matches("[data-browser-dialog]") && openBrowser) return openBrowser;
      if (child.matches("[data-routines-dialog]") && openRoutines) return openRoutines;
      if (child.matches("[data-vault-dialog]") && openVault) return openVault;
      if (child.matches("[data-permissions-dialog]") && openPermissions) return openPermissions;
      return child;
    });
    const kept = new Set(
      [
        field,
        openWorkspace,
        openTerminal,
        openBrowser,
        openRoutines,
        openVault,
        openPermissions,
      ].filter(Boolean),
    );
    for (const current of Array.from(root.children)) {
      if (!kept.has(current)) current.remove();
    }
    let cursor = root.firstElementChild;
    for (const desired of desiredChildren) {
      if (desired === cursor) {
        cursor = cursor.nextElementSibling;
      } else {
        root.insertBefore(desired, cursor);
      }
    }
  }

  /** Where `star`'s sigil shows now, in constellation percent (the threads layer's space). */
  function sigilPoint(star, frame) {
    const box = ($(".sigil__art", star) || star).getBoundingClientRect();
    return {
      x: ((box.left + box.width / 2 - frame.left) / frame.width) * 100,
      y: ((box.top + box.height / 2 - frame.top) / frame.height) * 100,
    };
  }

  /* ---- orrery: the script turns the rings; circle threads follow their members ---- */

  let orbitFrame = 0;
  let orbitStamp = 0;
  let orbitSeconds = 0;
  let lastLabelCullStamp = -1e9;
  let lastPlaceSig = "";
  let lastStarFirst = null;
  /** Name-and-title width per star, measured once: culling reads it every few frames. */
  const labelWidths = new WeakMap();
  const hoveredStars = new Set();
  const focusedStars = new Set();
  let starHoverWired = false;

  function invalidateOrbitPlacement() {
    lastPlaceSig = "";
    lastStarFirst = null;
    lastLabelCullStamp = -1e9;
  }

  function pruneDisconnected(set) {
    for (const el of set) {
      if (el.isConnected === false) set.delete(el);
    }
  }

  function isStarHeld(star) {
    if (!starHoverWired) return star.matches(":hover, :focus-within");
    return hoveredStars.has(star) || focusedStars.has(star);
  }

  function readOrbit(element, name) {
    const value = parseFloat(element.style.getPropertyValue(name));
    return Number.isFinite(value) ? value : null;
  }

  function setStarVar(star, name, value) {
    if (star.style.getPropertyValue(name) !== value) {
      star.style.setProperty(name, value);
    }
  }

  function clearStarVar(star, name) {
    if (star.style.getPropertyValue(name) !== "") {
      star.style.removeProperty(name);
    }
  }

  /** Where a ring seat is `seconds` after the epoch, turned exactly as the server turns it. */
  function ringWorld(radius, phase, period, seconds) {
    const angle = (phase * Math.PI) / 180 - (Math.PI * 2 * seconds) / period;
    return { x: radius * Math.cos(angle), z: radius * Math.sin(angle) };
  }

  /** World point of a field star now: the sun holds the centre, an orbiter rides its ring. */
  function starWorld(star, seconds) {
    if (!star.hasAttribute("data-orbit")) {
      return star.hasAttribute("data-sun") ? { x: 0, z: 0 } : null;
    }
    const radius = readOrbit(star, "--ring-r");
    const phase = readOrbit(star, "--ring-phase");
    const period = readOrbit(star, "--ring-period");
    if (radius === null || phase === null || period === null || period <= 0) return null;
    return ringWorld(radius, phase, period, seconds);
  }

  /**
   * The server's flat view, animated: percent per world unit from `--ring-sx` / `--ring-sy`,
   * depth from how near the point sits. Used whenever no WebGL sky is live.
   */
  function flatSighting(field, world) {
    const scaleX = readOrbit(field, "--ring-sx");
    const scaleY = readOrbit(field, "--ring-sy");
    const extent = parseFloat(field.getAttribute("data-orrery-extent") || "");
    if (scaleX === null || scaleY === null || !Number.isFinite(extent) || extent <= 0) return null;
    return {
      x: 50 + world.x * scaleX,
      y: 50 + world.z * scaleY,
      depth: Math.min(1, Math.max(0, (world.z / extent + 1) / 2)),
      px: null,
    };
  }

  /** Place every star for `seconds`. Returns false off the field when no 3D sky is live. */
  function placeOrbits(seconds, sky, skyPainting = true) {
    const mode = cosmosData("data-view") || "field";
    if (mode !== "field" && !sky) return false;
    const field = $("[data-field]");
    const stars = $$("[data-constellation] .star");
    if (!field || stars.length === 0) return false;
    const projSig =
      sky && typeof sky.projectionSig === "function"
        ? `${mode}|${stars.length}|${mode === "field" ? seconds.toFixed(4) : "conv"}|${sky.projectionSig()}`
        : "";
    const cullNow = typeof performance !== "undefined" ? performance.now() : 0;
    if (projSig !== "" && projSig === lastPlaceSig && stars[0] === lastStarFirst) {
      if (cullNow - lastLabelCullStamp >= 120 && mode === "field" && !$("[data-dragging]", field)) {
        lastLabelCullStamp = cullNow;
        cullLabels(stars);
      }
      return mode === "field"
        ? sky !== null || stars.some((star) => star.hasAttribute("data-orbit"))
        : Boolean(sky && skyPainting);
    }
    let placed = 0;
    for (const star of stars) {
      let world = null;
      let diameter = readOrbit(star, "--body-d") || 0;
      if (mode === "field") {
        const id =
          sky && typeof sky.agentWorld === "function" ? star.getAttribute("data-agent-id") : null;
        const w = id ? sky.agentWorld(id) : null;
        if (w && Math.abs(w.y) > 1e-4) {
          world = w;
          diameter = w.diameter || diameter || 0.72;
        } else {
          world = starWorld(star, seconds);
          if (sky && diameter > 0) {
            diameter *= star.hasAttribute("data-sun") ? 1.40 : 1.24;
          }
        }
      } else if (sky && typeof sky.agentWorld === "function") {
        const id = star.getAttribute("data-agent-id");
        const w = id ? sky.agentWorld(id) : null;
        if (w) {
          world = w;
          diameter = w.diameter || diameter || 0.72;
        }
      }
      if (!world) continue;
      const seen = sky ? sky.project(world, diameter) : flatSighting(field, world);
      if (!seen) continue;
      if (seen.behind) {
        star.toggleAttribute("data-behind-camera", true);
        continue;
      }
      if (star.hasAttribute("data-behind-camera")) {
        star.removeAttribute("data-behind-camera");
      }
      setStarVar(star, "--x", seen.x.toFixed(3));
      setStarVar(star, "--y", seen.y.toFixed(3));
      setStarVar(star, "--orbit-depth", seen.depth.toFixed(4));
      if (seen.px === null) clearStarVar(star, "--star-px");
      else setStarVar(star, "--star-px", `${Math.max(6, Math.round(seen.px / 2) * 2)}px`);
      if (mode === "field" && star.hasAttribute("data-orbit")) {
        const dx = seen.x - 50;
        const dy = seen.y - 50;
        const coronaProx =
          dy < 0
            ? Math.max(0, 1 - Math.abs(dx) / 16) * Math.max(0, 1 - Math.abs(dy + 15) / 18)
            : 0;
        const shiftX = (dx >= 0 ? 1 : -1) * 4.5 * coronaProx;
        const shiftY = 2;
        const labelAlpha = Math.max(
          0.78,
          Math.min(1, (0.78 + 0.22 * seen.depth) * (1 - 0.08 * coronaProx)),
        );
        setStarVar(star, "--label-shift-x", `${Math.round(shiftX)}px`);
        setStarVar(star, "--label-shift-y", `${shiftY}px`);
        setStarVar(star, "--label-alpha", labelAlpha.toFixed(3));
      } else {
        clearStarVar(star, "--label-shift-x");
        clearStarVar(star, "--label-shift-y");
        clearStarVar(star, "--label-alpha");
      }
      placed += 1;
    }
    if (placed > 0) {
      lastPlaceSig = projSig;
      lastStarFirst = stars[0];
    }
    if (cullNow - lastLabelCullStamp >= 120 && mode === "field" && !$("[data-dragging]", field)) {
      lastLabelCullStamp = cullNow;
      cullLabels(stars);
    }
    return (
      placed > 0 &&
      (mode === "field"
        ? sky !== null || stars.some((star) => star.hasAttribute("data-orbit"))
        : Boolean(sky && skyPainting))
    );
  }

  /**
   * A crowded field shows a name only where it fits: nearest stars first, then any whose label
   * box overlaps no label already shown. The star pointed at or focused always keeps its own.
   */
  function cullLabels(stars) {
    const constellation = $("[data-constellation]");
    if (!constellation) return;
    const frame = constellation.getBoundingClientRect();
    if (frame.width === 0 || frame.height === 0) return;
    const boxes = stars
      .map((star) => {
        if (!labelWidths.has(star)) {
          const name = $(".sigil__name", star);
          const title = $(".sigil__title", star);
          const nameW = name ? name.getBoundingClientRect().width : 0;
          const titleW = title ? title.getBoundingClientRect().width : 0;
          const measured = Math.max(nameW, titleW);
          if (measured > 0) labelWidths.set(star, measured);
        }
        const width = Math.max(labelWidths.get(star) || 0, 24) + 8;
        const body = parseFloat(star.style.getPropertyValue("--star-px")) ||
          parseFloat(star.style.getPropertyValue("--body-px")) || 48;
        const x = (readOrbit(star, "--x") || 50) / 100 * frame.width;
        const y = (readOrbit(star, "--y") || 50) / 100 * frame.height;
        const held = isStarHeld(star) || star.hasAttribute("data-sun");
        return {
          star,
          held,
          depth: readOrbit(star, "--orbit-depth") || 0.5,
          left: x - width / 2,
          right: x + width / 2,
          top: y + body / 2,
          bottom: y + body / 2 + 38,
        };
      })
      .sort((a, b) => Number(b.held) - Number(a.held) || b.depth - a.depth);
    const shown = [];
    for (const box of boxes) {
      const clear = shown.every(
        (other) =>
          box.right < other.left || box.left > other.right ||
          box.bottom < other.top || box.top > other.bottom,
      );
      const visible = box.held || clear;
      if (visible) shown.push(box);
      if (box.star.hasAttribute("data-label-hidden") === visible) {
        box.star.toggleAttribute("data-label-hidden", !visible);
      }
    }
  }

  function fieldHeld() {
    if (starHoverWired) {
      pruneDisconnected(hoveredStars);
      pruneDisconnected(focusedStars);
      return hoveredStars.size > 0 || focusedStars.size > 0;
    }
    const constellation = $("[data-constellation]");
    return Boolean(
      constellation && constellation.matches(":has(.star:hover, .star:focus-within)"),
    );
  }

  function retraceThreads() {
    if (orreryView()) return false;
    const constellation = $("[data-constellation]");
    const threads = $$("[data-threads] [data-members]");
    if (!constellation || threads.length === 0 || cosmosData("data-view") !== "field") return false;
    const frame = constellation.getBoundingClientRect();
    if (frame.width === 0 || frame.height === 0) return true;
    for (const thread of threads) {
      const points = thread
        .getAttribute("data-members")
        .split(" ")
        .map(starOf)
        .filter(Boolean)
        .map((star) => sigilPoint(star, frame));
      if (points.length < 2) continue;
      const d = points.map((p, i) => `${i ? "L" : "M"}${p.x.toFixed(2)},${p.y.toFixed(2)}`);
      thread.setAttribute("d", d.join(" "));
    }
    return true;
  }

  /**
   * Turn the rings, keep threads on their stars and let the sky paint; stops by itself once
   * nothing moves. Elapsed real seconds drive the ring clock. The clock is not anchored to the
   * time of day: it starts at the server rest pose (0) on each page load and does not advance
   * while held. A hovered or focused star holds the clock so the sigil can be clicked.
   */
  let orbitTimer = 0;
  let orbitRenderStamp = 0;
  let lastSkyInteraction = -1e9;
  let windowFocused = true;

  function markSkyActive() {
    lastSkyInteraction = typeof performance !== "undefined" ? performance.now() : 0;
  }

  function fullscreenConsoleOpen() {
    return Boolean(
      $(
        '[data-workspace-dialog][open][data-workspace-fullscreen="true"], ' +
          '[data-terminal-dialog][open][data-terminal-fullscreen="true"], ' +
          '[data-browser-dialog][open][data-browser-fullscreen="true"], ' +
          '[data-routines-dialog][open][data-routines-fullscreen="true"], ' +
          '[data-vault-dialog][open][data-vault-fullscreen="true"], ' +
          '[data-permissions-dialog][open][data-permissions-fullscreen="true"], ' +
          '[data-diff-dialog][open][data-diff-fullscreen="true"]',
      ),
    );
  }

  function isWindowFocused() {
    if (!windowFocused) return false;
    return typeof document.hasFocus === "function" ? document.hasFocus() : true;
  }

  function shouldPauseOrbit() {
    return Boolean(document.hidden || !isWindowFocused() || fullscreenConsoleOpen());
  }

  function clearScheduledOrbit() {
    if (orbitFrame && typeof cancelAnimationFrame === "function") {
      cancelAnimationFrame(orbitFrame);
    }
    if (orbitTimer && typeof clearTimeout === "function") {
      clearTimeout(orbitTimer);
    }
    orbitFrame = 0;
    orbitTimer = 0;
  }

  function stepOrbit(now) {
    if (shouldPauseOrbit()) {
      clearScheduledOrbit();
      orbitStamp = 0;
      orbitRenderStamp = 0;
      return;
    }
    orbitFrame = 0;
    /* Cap rendering cleanly to ~60 FPS on 120–240 Hz displays using a 13.5 ms VSync gate:
     * on 240 Hz (4.167 ms/VSync), 3 VSyncs = 12.50 ms (< 13.5 -> skip) and 4 VSyncs = 16.67 ms
     * (>= 13.5 -> render), delivering exact rock-solid 60 FPS with zero 3:4 judder and 4x lower
     * GPU load than uncapped 240 FPS; on 60 Hz (16.67 ms) every VSync renders directly. */
    if (orbitRenderStamp && now - orbitRenderStamp < 13.5) {
      orbitFrame = requestAnimationFrame(stepOrbit);
      return;
    }
    orbitRenderStamp = now;
    const onField = (cosmosData("data-view") || "field") === "field";
    const sky = orreryView();
    if (orbitStamp && onField && !fieldHeld()) {
      orbitSeconds += (now - orbitStamp) / 1000;
    }
    orbitStamp = now;
    // The sky moves its camera first, so stars are projected through the lens it draws with.
    const painting = sky ? sky.paint(now, orbitSeconds) : false;
    const moving = placeOrbits(orbitSeconds, sky, painting);
    const tracing = retraceThreads();
    if (moving || tracing || painting) {
      orbitFrame = requestAnimationFrame(stepOrbit);
    } else {
      orbitStamp = 0;
      orbitRenderStamp = 0;
    }
  }

  function followOrbit() {
    if (shouldPauseOrbit()) {
      clearScheduledOrbit();
      orbitStamp = 0;
      orbitRenderStamp = 0;
      return;
    }
    if (orbitFrame) return;
    if (orbitTimer) {
      if (typeof clearTimeout === "function") clearTimeout(orbitTimer);
      orbitTimer = 0;
    } else {
      orbitStamp = 0;
      orbitRenderStamp = 0;
    }
    orbitFrame = requestAnimationFrame(stepOrbit);
  }

  /** Lean the camera toward the star the user picked while the server answers. */
  function leanToward(star) {
    const constellation = $("[data-constellation]");
    if (!star || !constellation) return;
    const sky = orreryView();
    if (sky) {
      const id = star.getAttribute("data-agent-id");
      const world =
        (id && typeof sky.agentWorld === "function" && sky.agentWorld(id)) ||
        starWorld(star, orbitSeconds);
      sky.lean(world, id);
      markSkyActive();
      followOrbit();
      return;
    }
    const frame = constellation.getBoundingClientRect();
    const { x, y } = frame.width && frame.height ? sigilPoint(star, frame) : { x: 50, y: 50 };
    constellation.style.setProperty("--cam-x", `${(50 - x) * 0.4}%`);
    constellation.style.setProperty("--cam-y", `${(50 - y) * 0.4}%`);
    constellation.style.setProperty("--cam-scale", "1.12");
  }

  function settleCamera() {
    const constellation = $("[data-constellation]");
    if (!constellation) return;
    for (const name of ["--cam-x", "--cam-y", "--cam-scale"]) {
      constellation.style.removeProperty(name);
    }
    orreryView()?.settle();
  }

  /**
   * Show `href` from `/ui/cosmos`. `history`: "push" (link), "replace" (popstate/refresh),
   * or "keep" (same view re-read, e.g. with an error notice). Falls back to a real load.
   */
  async function navigate(href, history) {
    const url = new URL(href, window.location.href);
    if (url.origin !== window.location.origin || url.pathname !== "/") {
      window.location.assign(url.href);
      return false;
    }
    const ticket = ++navigationTicket;
    let fragment = null;
    try {
      fragment = await getHtml(cosmosData("data-ui-cosmos-path") + url.search);
    } catch (_) {
      window.location.assign(url.href);
      return false;
    }
    if (ticket !== navigationTicket) return false;
    const root = cosmosRoot();
    const fresh = fragment.querySelector("[data-cosmos]");
    if (!root || !fresh) {
      window.location.assign(url.href);
      return false;
    }
    morphCosmos(root, fresh);
    if ($("[data-workspace-dialog][open]", root)) {
      $("[data-circles-workspace]", root)?.setAttribute("data-tool-open", "");
    }
    if ($("[data-terminal-dialog][open]", root)) {
      $("[data-circles-terminal]", root)?.setAttribute("data-tool-open", "");
    }
    if ($("[data-browser-dialog][open]", root)) {
      $("[data-circles-browser]", root)?.setAttribute("data-tool-open", "");
    }
    if ($("[data-routines-dialog][open]", root)) {
      $("[data-circles-routines]", root)?.setAttribute("data-tool-open", "");
    }
    if ($("[data-vault-dialog][open]", root)) {
      $("[data-circles-vault]", root)?.setAttribute("data-tool-open", "");
    }
    if ($("[data-permissions-dialog][open]", root)) {
      $("[data-circles-permissions]", root)?.setAttribute("data-tool-open", "");
    }
    const genDialog = $("[data-genesis-dialog]", root);
    if (
      cosmosData("data-crew-empty") !== "true" &&
      genDialog &&
      typeof genDialog.matches === "function" &&
      genDialog.matches(":modal")
    ) {
      $("[data-circles-create] > summary", root)?.setAttribute("data-tool-open", "");
    }
    if (typeof syncMeridianToolStations === "function") syncMeridianToolStations();
    activeLitCircleId = null;
    clearLitRings();
    orreryView()?.previewCircle(null);
    orreryView()?.previewCouncil(null);
    orreryView()?.lightCircle(null, false);
    if (typeof syncActiveGenesisPreview === "function") syncActiveGenesisPreview();
    restoreCircleOrder();
    settleCamera();
    markSkyActive();
    wakeOrrery();
    const sky = orreryView();
    if (sky && typeof sky.paint === "function") {
      const now = typeof performance !== "undefined" ? performance.now() : 0;
      const painting = sky.paint(now, orbitSeconds);
      placeOrbits(orbitSeconds, sky, painting);
    } else {
      placeOrbits(orbitSeconds, null);
    }
    followOrbit();
    const view = root.getAttribute("data-view");
    if (view === "intimate" || view === "circle") {
      pinStream();
      focusComposerMessage();
    }
    if (history === "push") window.history.pushState({ cosmos: true }, "", url.pathname + url.search);
    if (history === "replace") window.history.replaceState({ cosmos: true }, "", url.pathname + url.search);
    return true;
  }

  function refreshView() {
    return navigate(window.location.href, "replace");
  }

  /** Show the server-built rejection view (notice included) without touching the URL. */
  function showRejection(href) {
    return navigate(href || window.location.href, "keep");
  }

  /** Switch the background Cosmos view to `agentId`'s 1:1 conversation while keeping any open modal. */
  async function switchCosmosToAgent(agentId) {
    if (!agentId) return false;
    if (cosmosData("data-view") === "intimate" && cosmosData("data-view-id") === agentId) {
      return true;
    }
    clearLitRings();
    leanToward(starOf(agentId));
    return navigate(`/?agent=${encodeURIComponent(agentId)}`, "push");
  }

  function focusAfterNavigation(link) {
    if (focusComposerMessage()) return;
    const again = $(`a[href="${cssEscape(link.getAttribute("href") || "")}"]`);
    if (again) again.focus({ preventScroll: true });
  }

  function moveAmongSigils(current, step) {
    const sigils = $$("[data-constellation] [data-in-view=\"true\"] a.sigil");
    const index = sigils.indexOf(current);
    if (index < 0 || sigils.length === 0) return;
    sigils[(index + step + sigils.length) % sigils.length].focus();
  }

  /** Light ring `ring`'s track, in the flat layer and in the sky. */
  function setRingLit(ring, lit) {
    if (!ring) return;
    const track = $(`[data-threads] .orbit-track[data-ring="${cssEscape(ring)}"]`);
    if (track) track.toggleAttribute("data-lit", lit);
    orreryView()?.lightRing(Number(ring), lit);
  }

  function clearLitRings() {
    for (const track of $$("[data-threads] .orbit-track[data-lit]")) {
      track.removeAttribute("data-lit");
    }
    orreryView()?.lightRing(null, false);
  }

  let activeLitCircleId = null;

  function circleRowFromTarget(target) {
    if (!(target instanceof Element)) return null;
    const link = target.closest("[data-circle-link]");
    if (link && !link.hidden) return link.closest("[data-circle-row]");
    const row = target.closest("[data-circle-row]");
    if (!row || $("[data-circle-rename-form]:not([hidden])", row)) return null;
    return $("[data-circle-link]:not([hidden])", row) ? row : null;
  }

  function applyCircleMarks(nextId) {
    const id = nextId || null;
    if (activeLitCircleId && activeLitCircleId !== id) {
      const prevThread = $(`[data-threads] [data-circle-id="${cssEscape(activeLitCircleId)}"]`);
      if (prevThread) {
        prevThread.toggleAttribute("data-lit", false);
        for (const member of (prevThread.getAttribute("data-members") || "").split(" ").filter(Boolean)) {
          setRingLit(starOf(member)?.getAttribute("data-ring"), false);
        }
      }
    }
    activeLitCircleId = id;
    if (id) {
      orreryView()?.lightCircle(id, true);
      const thread = $(`[data-threads] [data-circle-id="${cssEscape(id)}"]`);
      if (thread) {
        thread.toggleAttribute("data-lit", true);
        for (const member of (thread.getAttribute("data-members") || "").split(" ").filter(Boolean)) {
          setRingLit(starOf(member)?.getAttribute("data-ring"), true);
        }
      }
    } else {
      clearLitRings();
      orreryView()?.lightCircle(null, false);
    }
  }

  /** Light the field thread and member ring tracks for the circle under the pointer or focus. */
  function lightCircleMarks(event, lit) {
    const row = circleRowFromTarget(event.target);
    if (!row) {
      if (
        !lit &&
        activeLitCircleId &&
        event.target instanceof Element &&
        event.target.closest("[data-circles-list]")
      ) {
        const relatedInList =
          event.relatedTarget instanceof Element
            ? event.relatedTarget.closest("[data-circles-list]")
            : null;
        if (!relatedInList) applyCircleMarks(null);
      }
      return;
    }
    if (!lit) {
      const relatedRow = circleRowFromTarget(event.relatedTarget);
      if (relatedRow === row) return;
      if (relatedRow) {
        const nextId = relatedRow.getAttribute("data-circle-id");
        if (nextId) applyCircleMarks(nextId);
        return;
      }
      const relatedList =
        event.relatedTarget instanceof Element
          ? event.relatedTarget.closest("[data-circles-list]")
          : null;
      if (relatedList && event.type === "pointerout") return;
      applyCircleMarks(null);
      return;
    }
    const id = row.getAttribute("data-circle-id");
    if (!id) return;
    applyCircleMarks(id);
  }

  /** Light an orbiter's ring when its star is hovered or focused in the field. */
  function lightMemberRing(event, lit) {
    if (lit && cosmosData("data-view") !== "field") return;
    const star = event.target instanceof Element ? event.target.closest(".star[data-orbit]") : null;
    if (!star) return;
    if (!lit) {
      const related =
        event.relatedTarget instanceof Element ? event.relatedTarget.closest(".star[data-orbit]") : null;
      if (related === star) return;
    }
    setRingLit(star.getAttribute("data-ring"), lit);
  }

  let windowLifecycleWired = false;

  function syncWindowBlurState() {
    const paused = shouldPauseOrbit();
    if (document.documentElement) {
      document.documentElement.toggleAttribute("data-window-blurred", paused);
    }
    if (paused) {
      clearScheduledOrbit();
      orbitStamp = 0;
      orbitRenderStamp = 0;
    }
  }

  function syncOrbitPause() {
    syncWindowBlurState();
    if (!shouldPauseOrbit()) {
      followOrbit();
    }
  }

  function wireWindowLifecycle() {
    if (windowLifecycleWired) return;
    windowLifecycleWired = true;
    windowFocused = typeof document.hasFocus === "function" ? document.hasFocus() : true;
    syncWindowBlurState();
    window.addEventListener("blur", () => {
      windowFocused = false;
      syncWindowBlurState();
      // If focus moved into a same-page iframe (e.g. non-fullscreen Browser console),
      // `document.hasFocus()` remains true after the blur event settles.
      if (typeof setTimeout === "function") {
        setTimeout(() => {
          if (typeof document.hasFocus === "function" && document.hasFocus() && !document.hidden) {
            windowFocused = true;
            syncOrbitPause();
          }
        }, 0);
      }
    });
    window.addEventListener("focus", () => {
      windowFocused = true;
      syncWindowBlurState();
      wakeOrrery();
      followOrbit();
    });
    window.addEventListener("pagehide", () => {
      windowFocused = false;
      syncWindowBlurState();
    });
    document.addEventListener("visibilitychange", () => {
      if (!document.hidden && typeof document.hasFocus === "function") {
        windowFocused = document.hasFocus();
      }
      syncWindowBlurState();
      if (!document.hidden && !shouldPauseOrbit()) {
        wakeOrrery();
        followOrbit();
      }
    });
  }

  function trackStarHold(event, set, entering) {
    const star = event.target instanceof Element ? event.target.closest("[data-constellation] .star") : null;
    if (!star) return;
    if (!entering) {
      const related =
        event.relatedTarget instanceof Element
          ? event.relatedTarget.closest("[data-constellation] .star")
          : null;
      if (related === star) return;
      set.delete(star);
    } else {
      set.add(star);
      markSkyActive();
    }
    followOrbit();
  }

  function wireConstellation() {
    starHoverWired = true;
    wireWindowLifecycle();
    followOrbit();
    wakeOrrery();
    document.addEventListener("pointerover", (event) => {
      trackStarHold(event, hoveredStars, true);
      lightCircleMarks(event, true);
      lightMemberRing(event, true);
    });
    document.addEventListener("pointerout", (event) => {
      trackStarHold(event, hoveredStars, false);
      lightCircleMarks(event, false);
      lightMemberRing(event, false);
    });
    document.addEventListener("focusin", (event) => {
      trackStarHold(event, focusedStars, true);
      lightCircleMarks(event, true);
      lightMemberRing(event, true);
    });
    document.addEventListener("focusout", (event) => {
      trackStarHold(event, focusedStars, false);
      lightCircleMarks(event, false);
      lightMemberRing(event, false);
    });
    document.addEventListener(
      "close",
      () => {
        syncOrbitPause();
      },
      true,
    );
    document.addEventListener("click", async (event) => {
      if (event.defaultPrevented || event.button !== 0) return;
      if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
      let link = event.target instanceof Element ? event.target.closest("a[href]") : null;
      if (
        !link &&
        event.target instanceof Element &&
        !event.target.closest("button, input, form, label, summary")
      ) {
        const row = circleRowFromTarget(event.target);
        if (row) link = $("[data-circle-link]", row);
      }
      const root = cosmosRoot();
      if (!link || !root || !root.contains(link)) return;
      // In-page anchors (e.g. the circles bar's create links) jump to a `<details>` natively;
      // they are not cosmos view navigation.
      if (link.getAttribute("href").startsWith("#")) return;
      const star = link.closest("[data-agent-id]");
      if (star) {
        const ritual = document.getElementById("circle-form");
        const circleForm =
          (ritual instanceof HTMLDetailsElement && ritual.open
            ? $("[data-group-create-form]", ritual)
            : null) || $("[data-circle-rename-form]:not([hidden])");
        if (circleForm) {
          const agentId = star.getAttribute("data-agent-id") || "";
          const box = $(`input[name="members"][value="${cssEscape(agentId)}"]`, circleForm);
          if (box) {
            event.preventDefault();
            box.checked = !box.checked;
            riseMoon(box);
            orreryView()?.pulseBody(agentId, 1.1);
            return;
          }
        }
      }
      const url = new URL(link.href, window.location.href);
      if (url.origin !== window.location.origin || url.pathname !== "/") return;
      event.preventDefault();
      clearLitRings();
      leanToward(star);
      if (await navigate(url.href, "push")) focusAfterNavigation(link);
    });
    window.addEventListener("popstate", () => refreshView());
    document.addEventListener("keydown", (event) => {
      if (event.defaultPrevented) return;
      const target = event.target;
      const typing = target instanceof HTMLInputElement || target instanceof HTMLTextAreaElement;
      if (event.key === "Escape" && !typing && !modalOpen() && cosmosData("data-view-href") !== "/") {
        event.preventDefault();
        navigate("/", "push");
        return;
      }
      if (!(target instanceof HTMLAnchorElement) || !target.matches("a.sigil")) return;
      if (event.key === "ArrowRight" || event.key === "ArrowDown") {
        event.preventDefault();
        moveAmongSigils(target, 1);
      } else if (event.key === "ArrowLeft" || event.key === "ArrowUp") {
        event.preventDefault();
        moveAmongSigils(target, -1);
      }
    });
  }
