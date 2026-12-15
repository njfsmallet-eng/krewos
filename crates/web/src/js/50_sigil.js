
  /* ---- sigil: gentle one-shot WebGL acknowledgement on agent DM send ---- */

  onEvent("dm.sent", (event) => {
    if (!event.to_agent_id) {
      orreryView()?.pulseBody(event.agent_id, 1.2);
    }
  });
