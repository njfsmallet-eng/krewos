
  /* ---- events: the only EventSource; dispatches server events by `type` ---- */

  const eventHandlers = new Map();
  const eventReconnectHandlers = [];
  let activeEventSource = null;
  let eventsReconnectTimer = 0;
  let eventsReconnectAttempt = 0;
  let eventsLost = false;
  let eventsLifecycleWired = false;

  function onEvent(type, handler) {
    const list = eventHandlers.get(type) || [];
    list.push(handler);
    eventHandlers.set(type, list);
  }

  function onEventsReconnected(handler) {
    eventReconnectHandlers.push(handler);
  }

  function clearEventsReconnectTimer() {
    if (eventsReconnectTimer && typeof clearTimeout === "function") {
      clearTimeout(eventsReconnectTimer);
    }
    eventsReconnectTimer = 0;
  }

  function scheduleEventsReconnect() {
    if (eventsReconnectTimer || typeof setTimeout !== "function") return;
    const delay = Math.min(5000, 1000 * Math.pow(2, Math.min(eventsReconnectAttempt, 3)));
    eventsReconnectAttempt += 1;
    eventsReconnectTimer = setTimeout(() => {
      eventsReconnectTimer = 0;
      openEventSource();
    }, delay);
  }

  function openEventSource() {
    const path = cosmosData("data-runtime-events-sse");
    if (!path || !window.EventSource) return;
    clearEventsReconnectTimer();
    if (activeEventSource) {
      try {
        activeEventSource.close();
      } catch (_) {}
      activeEventSource = null;
    }
    const cursor = cosmosData("data-event-cursor");
    const url = cursor ? `${path}?after=${encodeURIComponent(cursor)}` : path;
    const source = new EventSource(url);
    activeEventSource = source;
    const closedState = typeof window.EventSource.CLOSED === "number" ? window.EventSource.CLOSED : 2;
    source.onerror = () => {
      if (source !== activeEventSource) return;
      eventsLost = true;
      // Non-200 HTTP responses (such as 502 Bad Gateway during container restarts) transition
      // EventSource permanently to CLOSED without native auto-retry: rebuild it with backoff.
      if (source.readyState === closedState) {
        try {
          source.close();
        } catch (_) {}
        activeEventSource = null;
        scheduleEventsReconnect();
      }
    };
    source.onopen = () => {
      if (source !== activeEventSource) return;
      eventsReconnectAttempt = 0;
      const wasLost = eventsLost;
      eventsLost = false;
      // Events may have been missed while disconnected: re-read the facts from the server.
      if (wasLost) {
        refreshView();
        for (const handler of eventReconnectHandlers) {
          try {
            handler();
          } catch (failure) {
            console.warn("krewos:", failure);
          }
        }
      }
    };
    source.onmessage = (message) => {
      if (source !== activeEventSource) return;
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

  function ensureEventsConnected() {
    if (!window.EventSource) return;
    const closedState = typeof window.EventSource.CLOSED === "number" ? window.EventSource.CLOSED : 2;
    if (!activeEventSource || activeEventSource.readyState === closedState) {
      eventsReconnectAttempt = 0;
      openEventSource();
    }
  }

  function connectEvents() {
    if (!eventsLifecycleWired) {
      eventsLifecycleWired = true;
      if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
        window.addEventListener("online", () => ensureEventsConnected());
      }
      if (typeof document !== "undefined" && typeof document.addEventListener === "function") {
        document.addEventListener("visibilitychange", () => {
          if (!document.hidden) ensureEventsConnected();
        });
      }
    }
    openEventSource();
  }

  onEvent("events.resync_required", () => {
    refreshView();
  });
