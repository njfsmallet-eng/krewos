
  /* ---- presence: applies server-computed presence.changed verbatim (no state logic) ---- */

  function presenceLabels() {
    try {
      return JSON.parse(cosmosData("data-presence-labels") || "{}");
    } catch (_) {
      return {};
    }
  }

  function starState(star) {
    return star ? star.getAttribute("data-agent-state") || "" : "";
  }

  function applyPresence(event) {
    const label = presenceLabels()[event.presence];
    // A state this page has no label for stays as the server last rendered it.
    if (typeof label !== "string") return;
    orreryView()?.setPresence(event.agent_id, event.presence);
    const star = starOf(event.agent_id);
    if (!star) return;
    star.setAttribute("data-agent-state", event.presence);
    const announcer = $("[data-presence-announcer]");
    const name = $("[data-agent-name]", star);
    if (announcer && name && star.getAttribute("data-in-view") === "true") {
      announcer.textContent = `${name.textContent} is ${label}`;
    }
  }

  onEvent("presence.changed", applyPresence);
