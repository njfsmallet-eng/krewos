
  /* ---- sigil: 3D WebGL activity pulses on streaming deltas and whispers ---- */

  const BEAT_GAP_MS = 180;
  const lastBeat = new Map();

  function beat(event) {
    const now = Date.now();
    if (now - (lastBeat.get(event.conversation_id) || 0) < BEAT_GAP_MS) return;
    lastBeat.set(event.conversation_id, now);
    orreryView()?.pulseBody(event.conversation_id, 1);
  }

  onEvent("message.delta", beat);
  onEvent("dm.sent", (event) => {
    if (event.to_agent_id) {
      orreryView()?.pulseWhisper(event.agent_id, event.to_agent_id);
    } else {
      orreryView()?.pulseBody(event.agent_id, 1.2);
    }
  });
