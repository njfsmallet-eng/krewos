
  /* ---- sigil: motion only (speech beats, @-mention gaze, private-message glow) ---- */

  const BEAT_GAP_MS = 180;
  const lastBeat = new Map();

  function beat(event) {
    if (reducedMotion()) return;
    const now = Date.now();
    if (now - (lastBeat.get(event.conversation_id) || 0) < BEAT_GAP_MS) return;
    lastBeat.set(event.conversation_id, now);
    pulse(starOf(event.conversation_id), "data-beat");
    orreryView()?.pulseBody(event.conversation_id, 1);
  }

  /** Stars named by `@name` in the user's draft turn toward the souffle. */
  function gaze(text) {
    const mentions = new Set(
      (text.match(/@[^\s@,.;:!?]+/g) || []).map((mention) => mention.slice(1).toLowerCase()),
    );
    for (const star of $$("[data-constellation] [data-agent-id]")) {
      const name = $("[data-agent-name]", star);
      const words = name ? name.textContent.trim().toLowerCase().split(/\s+/) : [];
      star.toggleAttribute("data-gazed", words.some((word) => mentions.has(word)));
    }
    followOrbit();
  }

  function wireSigils() {
    document.addEventListener("input", (event) => {
      const field = event.target;
      if (field instanceof HTMLTextAreaElement && field.matches("[data-composer-message]")) {
        gaze(field.value);
      }
    });
  }

  onEvent("message.delta", beat);
  onEvent("dm.sent", (event) => {
    pulse(starOf(event.agent_id), "data-glow");
    if (event.to_agent_id) {
      pulse(starOf(event.to_agent_id), "data-glow");
      orreryView()?.pulseWhisper(event.agent_id, event.to_agent_id);
    } else {
      orreryView()?.pulseBody(event.agent_id, 1.2);
    }
  });
