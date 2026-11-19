
  /* ---- events: the only EventSource; dispatches server events by `type` ---- */

  const eventHandlers = new Map();

  function onEvent(type, handler) {
    const list = eventHandlers.get(type) || [];
    list.push(handler);
    eventHandlers.set(type, list);
  }

  function connectEvents() {
    const path = cosmosData("data-runtime-events-sse");
    if (!path || !window.EventSource) return;
    const cursor = cosmosData("data-event-cursor");
    const url = cursor ? `${path}?after=${encodeURIComponent(cursor)}` : path;
    const source = new EventSource(url);
    let lost = false;
    source.onerror = () => {
      lost = true;
    };
    source.onopen = () => {
      // Events may have been missed while disconnected: re-read the facts from the server.
      if (lost) refreshView();
      lost = false;
    };
    source.onmessage = (message) => {
      if (message.lastEventId) {
        const root = cosmosRoot();
        if (root) root.setAttribute("data-event-cursor", message.lastEventId);
      }
      let event = null;
      try {
        event = JSON.parse(message.data);
      } catch (_) {
        return;
      }
      if (!event || typeof event.type !== "string") return;
      for (const handler of eventHandlers.get(event.type) || []) {
        try {
          handler(event);
        } catch (failure) {
          console.warn("krewos:", failure);
        }
      }
    };
  }

  onEvent("events.resync_required", () => {
    refreshView();
  });
