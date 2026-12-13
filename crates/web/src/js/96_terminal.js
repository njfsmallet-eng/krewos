
  /* ---- terminal: multi-tab xterm.js PTY over dedicated WebSocket & live shell_exec drawer ---- */

  function terminalDialog() {
    return $("[data-terminal-dialog]");
  }

  function terminalConsole() {
    return $("[data-terminal-console]");
  }

  function terminalViewport() {
    return $("[data-terminal-viewport]");
  }

  function terminalXtermHost() {
    return $("[data-terminal-xterm-host]");
  }

  const CSI_INTRO = "\x1b\x5b";
  const KITTY_SUPPORTED_FLAGS = 1 | 8;
  const KITTY_KEY_STACK_MAX = 32;
  const PTY_WS_FRAME_TAG_OUTPUT = 0x00;
  const PTY_WS_FRAME_TAG_SNAPSHOT = 0x01;
  const PTY_INPUT_CHUNK_MAX_BYTES = 32 * 1024;
  const WS_RECONNECT_DELAYS_MS = [300, 1000, 2000, 5000];

  /* Quiet-dark KrewOS 16-color ANSI palette: neutral recessed black (#09090b),
   * muted chromatic accents matching the KrewOS obsidian UI, and WCAG AA (>= 4.5:1)
   * readability on --bg-canvas (#111114) for all foreground entries 1..=15. */
  const ANSI_PALETTE = [
    "#09090b", // 0 black (--bg-recessed)
    "#e27884", // 1 red (soft coral)
    "#62c99b", // 2 green (muted emerald)
    "#dfba6f", // 3 yellow (warm KrewOS amber)
    "#78a9e6", // 4 blue (calm celestial blue)
    "#bc8ee0", // 5 magenta (soft KrewOS amethyst)
    "#6ccad8", // 6 cyan (muted KrewOS cyan)
    "#dce2f2", // 7 white (default ink)
    "#7d8396", // 8 bright black / dim metadata (neutral slate, ~5.0:1 on #111114)
    "#ef949e", // 9 bright red
    "#85dcb4", // 10 bright green
    "#edd08e", // 11 bright yellow
    "#99c2f2", // 12 bright blue
    "#d2aef0", // 13 bright magenta
    "#8cdce8", // 14 bright cyan
    "#f5f7ff", // 15 bright white
  ];

  function buildXtermTheme(hue) {
    const safeHue = Number.isFinite(hue) ? hue : 200;
    return {
      background: "#111114",
      foreground: "#dce2f2",
      cursor: `hsl(${safeHue}, 85%, 68%)`,
      cursorAccent: "#040509",
      selectionBackground: `hsla(${safeHue}, 82%, 62%, 0.28)`,
      selectionForeground: "#f5f7ff",
      black: ANSI_PALETTE[0],
      red: ANSI_PALETTE[1],
      green: ANSI_PALETTE[2],
      yellow: ANSI_PALETTE[3],
      blue: ANSI_PALETTE[4],
      magenta: ANSI_PALETTE[5],
      cyan: ANSI_PALETTE[6],
      white: ANSI_PALETTE[7],
      brightBlack: ANSI_PALETTE[8],
      brightRed: ANSI_PALETTE[9],
      brightGreen: ANSI_PALETTE[10],
      brightYellow: ANSI_PALETTE[11],
      brightBlue: ANSI_PALETTE[12],
      brightMagenta: ANSI_PALETTE[13],
      brightCyan: ANSI_PALETTE[14],
      brightWhite: ANSI_PALETTE[15],
    };
  }

  let cachedXtermModulesPromise = null;

  async function loadXtermModules(consoleEl) {
    if (
      typeof globalThis !== "undefined" &&
      typeof globalThis.__krewosXtermLoader === "function"
    ) {
      return globalThis.__krewosXtermLoader(consoleEl);
    }
    const xtermPath = consoleEl ? consoleEl.getAttribute("data-xterm-module") || "" : "";
    const fitPath = consoleEl ? consoleEl.getAttribute("data-xterm-fit-module") || "" : "";
    const unicodePath = consoleEl
      ? consoleEl.getAttribute("data-xterm-unicode-module") || ""
      : "";
    if (!xtermPath || !fitPath || !unicodePath) {
      throw new Error("Missing vendored xterm module attributes on terminal console.");
    }
    if (!cachedXtermModulesPromise) {
      cachedXtermModulesPromise = Promise.all([
        import(xtermPath),
        import(fitPath),
        import(unicodePath),
      ])
        .then(([xtermMod, fitMod, unicodeMod]) => ({
          Terminal: xtermMod.Terminal,
          FitAddon: fitMod.FitAddon,
          Unicode11Addon: unicodeMod.Unicode11Addon,
        }))
        .catch((err) => {
          cachedXtermModulesPromise = null;
          throw err;
        });
    }
    return cachedXtermModulesPromise;
  }

  function createKeyboardProtocolState() {
    return {
      useAlt: false,
      kittyKeyStack: [],
      altKittyKeyStack: [],
      modifyOtherKeys: 0,
      replayingSnapshot: false,
      activeKittyStack() {
        return this.useAlt ? this.altKittyKeyStack : this.kittyKeyStack;
      },
      kittyKeyFlags() {
        const stack = this.activeKittyStack();
        return stack.length > 0 ? stack[stack.length - 1] : 0;
      },
      resetAll() {
        this.useAlt = false;
        this.kittyKeyStack = [];
        this.altKittyKeyStack = [];
        this.modifyOtherKeys = 0;
      },
    };
  }

  function translateModifiedEnterToAnsi(event, keyProto) {
    if (!event || event.key !== "Enter" || event.metaKey) return null;
    const kittyFlags =
      keyProto && typeof keyProto.kittyKeyFlags === "function" ? keyProto.kittyKeyFlags() : 0;
    const modifyOtherKeys =
      keyProto && typeof keyProto.modifyOtherKeys === "number" ? keyProto.modifyOtherKeys : 0;
    const modMask =
      (event.shiftKey ? 1 : 0) | (event.altKey ? 2 : 0) | (event.ctrlKey ? 4 : 0);
    if (modMask === 0) {
      return (kittyFlags & 8) !== 0 ? `${CSI_INTRO}13u` : null;
    }
    if ((kittyFlags & 1) !== 0 || (kittyFlags & 8) !== 0) {
      return `${CSI_INTRO}13;${1 + modMask}u`;
    }
    if (modifyOtherKeys >= 1) {
      return `${CSI_INTRO}27;${1 + modMask};13~`;
    }
    if (event.altKey && !event.ctrlKey) {
      return "\x1b\r";
    }
    if (event.shiftKey || event.ctrlKey) {
      return "\n";
    }
    return null;
  }

  function isAltGraphEvent(event) {
    if (!event) return false;
    if (event.ctrlKey && event.altKey) return true;
    if (typeof event.getModifierState === "function" && event.getModifierState("AltGraph")) {
      return true;
    }
    return false;
  }

  function parseCsiParams(params) {
    if (!params) return [];
    const out = [];
    for (let i = 0; i < params.length; i += 1) {
      const val = params.params ? params.params[i] : params[i];
      const num = Number(val);
      out.push(Number.isFinite(num) && num >= 0 ? Math.min(65535, Math.floor(num)) : 0);
    }
    return out;
  }

  function registerKeyboardProtocolHandlers(term, keyProto, sendReply) {
    if (!term || !term.parser || typeof term.parser.registerCsiHandler !== "function") {
      return;
    }
    const pushKitty = (rawFlags) => {
      const stack = keyProto.activeKittyStack();
      if (stack.length >= KITTY_KEY_STACK_MAX) {
        stack.shift();
      }
      stack.push((rawFlags || 0) & KITTY_SUPPORTED_FLAGS);
    };

    term.parser.registerCsiHandler({ prefix: ">", final: "u" }, (params) => {
      const list = parseCsiParams(params);
      pushKitty(list.length ? list[0] : 0);
      return true;
    });

    term.parser.registerCsiHandler({ prefix: "<", final: "u" }, (params) => {
      const list = parseCsiParams(params);
      const count = Math.max(1, list.length ? list[0] : 1);
      const stack = keyProto.activeKittyStack();
      for (let i = 0; i < count && stack.length > 0; i += 1) {
        stack.pop();
      }
      return true;
    });

    term.parser.registerCsiHandler({ prefix: "=", final: "u" }, (params) => {
      const list = parseCsiParams(params);
      const flags = (list.length ? list[0] : 0) & KITTY_SUPPORTED_FLAGS;
      const mode = list.length >= 2 ? list[1] : 1;
      const stack = keyProto.activeKittyStack();
      const cur = stack.length > 0 ? stack[stack.length - 1] : 0;
      let next = cur;
      if (mode === 1) next = flags;
      else if (mode === 2) next = cur | flags;
      else if (mode === 3) next = cur & ~flags;
      if (stack.length > 0) stack[stack.length - 1] = next;
      else stack.push(next);
      return true;
    });

    term.parser.registerCsiHandler({ prefix: "?", final: "u" }, (params) => {
      const list = parseCsiParams(params);
      if (list.length === 0 && !keyProto.replayingSnapshot) {
        sendReply(`${CSI_INTRO}?${keyProto.kittyKeyFlags()}u`);
      }
      return true;
    });

    term.parser.registerCsiHandler({ prefix: ">", final: "m" }, (params) => {
      const list = parseCsiParams(params);
      if (list.length === 0) {
        keyProto.modifyOtherKeys = 0;
      } else if (list[0] === 4) {
        keyProto.modifyOtherKeys = Math.max(0, Math.min(2, list.length >= 2 ? list[1] : 0));
      }
      return true;
    });

    term.parser.registerCsiHandler({ prefix: "?", final: "m" }, (params) => {
      const list = parseCsiParams(params);
      if (list.length === 1 && list[0] === 4 && !keyProto.replayingSnapshot) {
        sendReply(`${CSI_INTRO}>4;${keyProto.modifyOtherKeys}m`);
      }
      return true;
    });

    const handleAltMode = (setMode) => (params) => {
      const list = parseCsiParams(params);
      for (const mode of list) {
        if (mode === 47 || mode === 1047 || mode === 1049) {
          if (setMode && !keyProto.useAlt) {
            keyProto.useAlt = true;
            keyProto.altKittyKeyStack = [];
          } else if (!setMode && keyProto.useAlt) {
            keyProto.useAlt = false;
            keyProto.altKittyKeyStack = [];
          }
        }
      }
      return false;
    };
    term.parser.registerCsiHandler({ prefix: "?", final: "h" }, handleAltMode(true));
    term.parser.registerCsiHandler({ prefix: "?", final: "l" }, handleAltMode(false));

    if (typeof term.parser.registerEscHandler === "function") {
      term.parser.registerEscHandler({ final: "c" }, () => {
        keyProto.resetAll();
        return false;
      });
    }
  }

  const EXEC_OUTPUT_PIN_SLACK_PX = 24;
  const terminalExecScrollState = new Map();
  const observedExecOutputs = new WeakSet();
  const terminalLiveBusyAgents = new Map();
  let terminalRefreshSeq = 0;
  let terminalMountSeq = 0;
  let activeTerminalSession = null;
  let terminalResizeObserver = null;
  let terminalObservedViewport = null;

  function resetTerminalExecScrollState() {
    terminalExecScrollState.clear();
  }

  function execOutputDistanceFromBottom(pre) {
    return Math.max(0, (pre.scrollHeight || 0) - (pre.scrollTop || 0) - (pre.clientHeight || 0));
  }

  function isExecOutputAtBottom(pre) {
    return execOutputDistanceFromBottom(pre) <= EXEC_OUTPUT_PIN_SLACK_PX;
  }

  function onExecOutputScrolled(event) {
    const pre = event && (event.currentTarget || event.target);
    if (!pre || typeof pre.getAttribute !== "function") return;
    const execId = pre.getAttribute("data-terminal-exec-output") || "";
    if (!execId || execId === "exec-template") return;
    const prev = terminalExecScrollState.get(execId) || { pinned: true, top: 0 };
    const top = pre.scrollTop || 0;
    let pinned = prev.pinned;
    if (isExecOutputAtBottom(pre)) {
      pinned = true;
    } else if (top < prev.top) {
      pinned = false;
    }
    terminalExecScrollState.set(execId, { pinned, top });
  }

  function syncTerminalExecOutputs(rootEl) {
    const scope = rootEl || terminalConsole();
    if (!scope) return;
    const pres = $$("[data-terminal-exec-output]", scope);
    for (const pre of pres) {
      const execId = pre.getAttribute("data-terminal-exec-output") || "";
      if (!execId || execId === "exec-template") continue;
      if (!observedExecOutputs.has(pre) && typeof pre.addEventListener === "function") {
        observedExecOutputs.add(pre);
        pre.addEventListener("scroll", onExecOutputScrolled, { passive: true });
      }
      const state = terminalExecScrollState.get(execId);
      if (!state || state.pinned) {
        pre.scrollTop = pre.scrollHeight || 0;
        terminalExecScrollState.set(execId, { pinned: true, top: pre.scrollTop || 0 });
      } else {
        pre.scrollTop = state.top;
        terminalExecScrollState.set(execId, { pinned: false, top: pre.scrollTop || 0 });
      }
    }
  }

  function decodeUtf8Base64(b64) {
    if (!b64 || typeof atob !== "function") return "";
    try {
      const bin = atob(b64);
      const bytes = new Uint8Array(bin.length);
      for (let i = 0; i < bin.length; i += 1) {
        bytes[i] = bin.charCodeAt(i);
      }
      if (typeof TextDecoder === "function") {
        return new TextDecoder("utf-8").decode(bytes);
      }
      return bin;
    } catch (_) {
      return "";
    }
  }

  function encodeUtf8Base64(str) {
    if (!str) return "";
    try {
      if (typeof TextEncoder === "function") {
        const bytes = new TextEncoder().encode(str);
        let bin = "";
        for (let i = 0; i < bytes.length; i += 1) {
          bin += String.fromCharCode(bytes[i]);
        }
        return btoa(bin);
      }
      return btoa(unescape(encodeURIComponent(str)));
    } catch (_) {
      return "";
    }
  }

  function escapeSelectorAttr(value) {
    if (typeof cssEscape === "function") return cssEscape(value);
    return String(value ?? "").replace(/["\\]/g, "\\$&");
  }

  function appendExecOutputChunk(rootEl, execId, chunkB64) {
    const scope = rootEl || terminalConsole();
    if (!scope || !execId || !chunkB64) return false;
    const pre = $(`[data-terminal-exec-output="${escapeSelectorAttr(execId)}"]`, scope);
    if (!pre) return false;
    const chunkText = decodeUtf8Base64(chunkB64);
    if (!chunkText) return false;
    const codeEl = $("code", pre) || pre;
    const currentText = codeEl.textContent || "";
    if (currentText === "Waiting for output…") {
      if (typeof codeEl.replaceChildren === "function") {
        codeEl.replaceChildren(chunkText);
      }
    } else if (typeof codeEl.append === "function") {
      codeEl.append(chunkText);
    }
    const copyBtn = $(
      `[data-terminal-exec-id="${escapeSelectorAttr(execId)}"] [data-terminal-exec-copy]`,
      scope,
    );
    if (copyBtn && typeof copyBtn.setAttribute === "function") {
      copyBtn.setAttribute("data-terminal-exec-raw", codeEl.textContent || "");
    }
    syncTerminalExecOutputs(scope);
    return true;
  }

  function currentTerminalTarget() {
    const consoleEl = terminalConsole();
    if (!consoleEl) return null;
    const agentId = consoleEl.getAttribute("data-terminal-agent") || "";
    const tabId = consoleEl.getAttribute("data-terminal-active-tab") || "main";
    if (!agentId) return null;
    const wsPath =
      consoleEl.getAttribute("data-terminal-active-ws-path") ||
      `/api/agents/${encodeURIComponent(agentId)}/terminal/tabs/${encodeURIComponent(tabId)}/ws`;
    const inputPath =
      consoleEl.getAttribute("data-terminal-active-input-path") ||
      `/api/agents/${encodeURIComponent(agentId)}/terminal/tabs/${encodeURIComponent(tabId)}/input`;
    const hue = parseInt(consoleEl.getAttribute("data-terminal-hue") || "200", 10) || 200;
    const enabled = consoleEl.getAttribute("data-terminal-enabled") !== "false";
    return { consoleEl, agentId, tabId, wsPath, inputPath, hue, enabled };
  }

  function buildTerminalWsUrl(wsPath) {
    if (!wsPath || typeof wsPath !== "string" || !wsPath.startsWith("/api/")) return "";
    if (typeof window !== "undefined" && window.location && window.location.host) {
      const proto = window.location.protocol === "https:" ? "wss:" : "ws:";
      return `${proto}//${window.location.host}${wsPath}`;
    }
    return `ws://127.0.0.1${wsPath}`;
  }

  function encodeTextToUtf8Bytes(text) {
    if (!text) return new Uint8Array(0);
    if (typeof TextEncoder === "function") {
      return new TextEncoder().encode(text);
    }
    const bytes = new Uint8Array(text.length);
    for (let i = 0; i < text.length; i += 1) {
      bytes[i] = text.charCodeAt(i) & 0xff;
    }
    return bytes;
  }

  function sendBytesOverWs(ws, rawBytes) {
    if (!ws || ws.readyState !== 1 || !rawBytes || rawBytes.length === 0) return false;
    let offset = 0;
    while (offset < rawBytes.length) {
      const end = Math.min(rawBytes.length, offset + PTY_INPUT_CHUNK_MAX_BYTES);
      const slice = rawBytes.subarray(offset, end);
      const frame = new Uint8Array(1 + slice.length);
      frame[0] = PTY_WS_FRAME_TAG_OUTPUT;
      frame.set(slice, 1);
      ws.send(frame);
      offset = end;
    }
    return true;
  }

  function sendSessionPtyInput(session, rawText) {
    if (!session || !rawText) return false;
    const normalized = String(rawText).replace(/\r\n/g, "\n");
    if (!normalized) return false;
    const bytes = encodeTextToUtf8Bytes(normalized);
    if (session.ws && session.ws.readyState === 1) {
      return sendBytesOverWs(session.ws, bytes);
    }
    if (session.pendingInputQueue) {
      session.pendingInputQueue.push(bytes);
      return true;
    }
    return false;
  }

  function sendSessionWsResize(session, cols, rows) {
    if (!session || !session.ws || session.ws.readyState !== 1) return;
    if (!cols || !rows) return;
    if (session.lastSentCols === cols && session.lastSentRows === rows) return;
    session.lastSentCols = cols;
    session.lastSentRows = rows;
    session.ws.send(JSON.stringify({ type: "resize", cols, rows }));
  }

  async function sendPtyInput(rawText) {
    if (!rawText) return;
    const target = currentTerminalTarget();
    if (!target) return;
    if (
      activeTerminalSession &&
      activeTerminalSession.agentId === target.agentId &&
      activeTerminalSession.tabId === target.tabId &&
      sendSessionPtyInput(activeTerminalSession, rawText)
    ) {
      return;
    }
    const normalized = String(rawText).replace(/\r\n/g, "\n");
    if (!normalized || !target.inputPath || typeof postJson !== "function") return;
    let offset = 0;
    const bytes = encodeTextToUtf8Bytes(normalized);
    while (offset < bytes.length) {
      const end = Math.min(bytes.length, offset + PTY_INPUT_CHUNK_MAX_BYTES);
      let bin = "";
      for (let i = offset; i < end; i += 1) {
        bin += String.fromCharCode(bytes[i]);
      }
      const dataB64 = typeof btoa === "function" ? btoa(bin) : encodeUtf8Base64(normalized);
      if (dataB64) {
        await postJson(target.inputPath, { data_b64: dataB64 });
      }
      offset = end;
    }
  }

  function clearSessionReconnectTimer(session) {
    if (session && session.reconnectTimer && typeof clearTimeout === "function") {
      clearTimeout(session.reconnectTimer);
    }
    if (session) session.reconnectTimer = 0;
  }

  function disposeTerminalSession(session) {
    if (!session) return;
    session.disposed = true;
    clearSessionReconnectTimer(session);
    if (session.ws) {
      const ws = session.ws;
      session.ws = null;
      try {
        ws.onopen = null;
        ws.onmessage = null;
        ws.onerror = null;
        ws.onclose = null;
        ws.close();
      } catch (_) {}
    }
    if (session.term && typeof session.term.dispose === "function") {
      try {
        session.term.dispose();
      } catch (_) {}
    }
    if (activeTerminalSession === session) {
      activeTerminalSession = null;
    }
  }

  function fitTerminalSession(session) {
    if (!session || session.disposed || !session.fitAddon) return;
    const dialog = terminalDialog();
    if (!dialog || !dialog.open) return;
    const host = terminalXtermHost();
    if (!host) return;
    if (typeof host.getBoundingClientRect === "function") {
      const rect = host.getBoundingClientRect();
      if (!rect || rect.width < 40 || rect.height < 40) return;
    }
    try {
      session.fitAddon.fit();
      if (session.term && session.term.cols && session.term.rows) {
        sendSessionWsResize(session, session.term.cols, session.term.rows);
      }
    } catch (_) {}
  }

  function scheduleSessionWsReconnect(session) {
    if (!session || session.disposed || session.exited) return;
    const dialog = terminalDialog();
    if (!dialog || !dialog.open) return;
    if (activeTerminalSession !== session) return;
    if (session.reconnectTimer || typeof setTimeout !== "function") return;
    const idx = Math.min(session.reconnectAttempt, WS_RECONNECT_DELAYS_MS.length - 1);
    const delay = WS_RECONNECT_DELAYS_MS[idx];
    session.reconnectAttempt += 1;
    session.reconnectTimer = setTimeout(() => {
      session.reconnectTimer = 0;
      if (!session.disposed && !session.exited && activeTerminalSession === session) {
        const d = terminalDialog();
        if (d && d.open) connectTerminalSessionWs(session);
      }
    }, delay);
  }

  function connectTerminalSessionWs(session) {
    if (!session || session.disposed || session.exited) return;
    if (typeof WebSocket !== "function") return;
    clearSessionReconnectTimer(session);
    const url = buildTerminalWsUrl(session.wsPath);
    if (!url) return;
    if (session.ws) {
      try {
        session.ws.onopen = null;
        session.ws.onmessage = null;
        session.ws.onerror = null;
        session.ws.onclose = null;
        session.ws.close();
      } catch (_) {}
      session.ws = null;
    }

    const ws = new WebSocket(url);
    ws.binaryType = "arraybuffer";
    session.ws = ws;

    ws.onopen = () => {
      if (session.disposed || session.ws !== ws) return;
      session.reconnectAttempt = 0;
      session.lastSentCols = 0;
      session.lastSentRows = 0;
      fitTerminalSession(session);
      if (session.term && session.term.cols && session.term.rows) {
        sendSessionWsResize(session, session.term.cols, session.term.rows);
      }
      if (session.pendingInputQueue && session.pendingInputQueue.length > 0) {
        const queued = session.pendingInputQueue.splice(0, session.pendingInputQueue.length);
        for (const chunk of queued) {
          sendBytesOverWs(ws, chunk);
        }
      }
    };

    ws.onmessage = (event) => {
      if (session.disposed || session.ws !== ws) return;
      if (typeof event.data === "string") {
        let msg = null;
        try {
          msg = JSON.parse(event.data);
        } catch (_) {
          return;
        }
        if (!msg || typeof msg.type !== "string") return;
        if (msg.type === "exited") {
          session.exited = true;
          clearSessionReconnectTimer(session);
          try {
            ws.close();
          } catch (_) {}
          session.ws = null;
          handleTerminalTabExited(session.agentId, session.tabId);
        }
        return;
      }

      let bytes = null;
      if (event.data instanceof ArrayBuffer) {
        bytes = new Uint8Array(event.data);
      } else if (ArrayBuffer.isView(event.data)) {
        bytes = new Uint8Array(event.data.buffer, event.data.byteOffset, event.data.byteLength);
      }
      if (!bytes || bytes.length === 0) return;

      const tag = bytes[0];
      const payload = bytes.subarray(1);
      if (tag === PTY_WS_FRAME_TAG_SNAPSHOT) {
        session.keyProto.replayingSnapshot = true;
        session.keyProto.resetAll();
        if (typeof session.term.reset === "function") {
          session.term.reset();
        }
        if (payload.length > 0) {
          session.term.write(payload, () => {
            session.keyProto.replayingSnapshot = false;
          });
        } else {
          session.keyProto.replayingSnapshot = false;
        }
      } else if (tag === PTY_WS_FRAME_TAG_OUTPUT) {
        if (payload.length > 0) {
          session.term.write(payload);
        }
      }
    };

    ws.onerror = () => {
      if (session.disposed || session.ws !== ws) return;
    };

    ws.onclose = () => {
      if (session.disposed || session.ws !== ws) return;
      session.ws = null;
      scheduleSessionWsReconnect(session);
    };
  }

  async function mountActiveTerminalSession() {
    const target = currentTerminalTarget();
    const dialog = terminalDialog();
    if (!target || !dialog || !dialog.open || !target.enabled) return;

    if (
      activeTerminalSession &&
      !activeTerminalSession.disposed &&
      activeTerminalSession.agentId === target.agentId &&
      activeTerminalSession.tabId === target.tabId &&
      activeTerminalSession.wsPath === target.wsPath
    ) {
      if (activeTerminalSession.term && activeTerminalSession.term.options) {
        activeTerminalSession.term.options.theme = buildXtermTheme(target.hue);
      }
      fitTerminalSession(activeTerminalSession);
      if (!activeTerminalSession.ws && !activeTerminalSession.exited) {
        connectTerminalSessionWs(activeTerminalSession);
      }
      return;
    }

    const mountSeq = ++terminalMountSeq;
    disposeTerminalSession(activeTerminalSession);

    let mods;
    try {
      mods = await loadXtermModules(target.consoleEl);
    } catch (err) {
      console.warn("krewos:", err);
      return;
    }
    if (mountSeq !== terminalMountSeq) return;
    const latestDialog = terminalDialog();
    const latestTarget = currentTerminalTarget();
    if (
      !latestDialog ||
      !latestDialog.open ||
      !latestTarget ||
      !latestTarget.enabled ||
      latestTarget.agentId !== target.agentId ||
      latestTarget.tabId !== target.tabId
    ) {
      return;
    }
    const host = terminalXtermHost();
    if (!host) return;
    if (typeof host.replaceChildren === "function") {
      host.replaceChildren();
    }

    const { Terminal, FitAddon, Unicode11Addon } = mods;
    const term = new Terminal({
      allowProposedApi: true,
      fontSize: 14,
      lineHeight: 1.35,
      scrollback: 2000,
      cursorBlink: false,
      fontFamily:
        '"Iosevka Term", ui-monospace, "SFMono-Regular", Menlo, Monaco, Consolas, monospace',
      theme: buildXtermTheme(latestTarget.hue),
    });

    const fitAddon = new FitAddon();
    term.loadAddon(fitAddon);
    if (Unicode11Addon) {
      const unicode11 = new Unicode11Addon();
      term.loadAddon(unicode11);
      if (term.unicode) {
        term.unicode.activeVersion = "11";
      }
    }

    const keyProto = createKeyboardProtocolState();
    const session = {
      agentId: latestTarget.agentId,
      tabId: latestTarget.tabId,
      wsPath: latestTarget.wsPath,
      term,
      fitAddon,
      keyProto,
      ws: null,
      disposed: false,
      exited: false,
      reconnectAttempt: 0,
      reconnectTimer: 0,
      lastSentCols: 0,
      lastSentRows: 0,
      pendingInputQueue: [],
    };
    activeTerminalSession = session;

    registerKeyboardProtocolHandlers(term, keyProto, (reply) => {
      sendSessionPtyInput(session, reply);
    });

    if (typeof term.attachCustomKeyEventHandler === "function") {
      term.attachCustomKeyEventHandler((event) => {
        if (!event) return true;
        const isAltGr = isAltGraphEvent(event);
        if (
          (event.ctrlKey || event.metaKey) &&
          !event.altKey &&
          !event.shiftKey &&
          !isAltGr &&
          (event.key === "`" || event.key.toLowerCase() === "j")
        ) {
          return false;
        }
        if (
          event.type === "keydown" &&
          (event.ctrlKey || event.metaKey) &&
          !isAltGr &&
          event.key.toLowerCase() === "c"
        ) {
          if (selectedTerminalDomText(terminalDialog())) {
            return false;
          }
          if (typeof term.hasSelection === "function" && term.hasSelection()) {
            const selected =
              typeof term.getSelection === "function" ? term.getSelection() : "";
            if (selected && navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
              event.preventDefault();
              try {
                void navigator.clipboard.writeText(selected);
              } catch (_) {}
              if (typeof term.clearSelection === "function") {
                term.clearSelection();
              }
              return false;
            }
          }
          return true;
        }
        if ((event.ctrlKey || event.metaKey) && !isAltGr && event.key.toLowerCase() === "v") {
          return false;
        }
        if (event.type === "keydown" && event.key === "Enter" && !event.metaKey) {
          const modified = translateModifiedEnterToAnsi(event, keyProto);
          if (modified !== null) {
            event.preventDefault();
            sendSessionPtyInput(session, modified);
            return false;
          }
        }
        return true;
      });
    }

    if (typeof term.onData === "function") {
      term.onData((data) => {
        if (!session.disposed && data) {
          sendSessionPtyInput(session, data);
        }
      });
    }

    if (typeof term.onResize === "function") {
      term.onResize((dims) => {
        if (!session.disposed && dims) {
          sendSessionWsResize(session, dims.cols, dims.rows);
        }
      });
    }

    term.open(host);
    ensureTerminalResizeObserver();
    fitTerminalSession(session);
    connectTerminalSessionWs(session);
    if (typeof term.focus === "function") {
      term.focus();
    }
  }

  function syncTerminalAgentPills() {
    for (const [agentId, isLit] of terminalLiveBusyAgents.entries()) {
      const escaped = cssEscape(agentId);
      for (const pill of $$(`.terminal__agent-pill[data-terminal-agent="${escaped}"]`)) {
        pill.toggleAttribute("data-lit", isLit);
      }
    }
  }

  function isAuxiliaryTerminalInput(el) {
    if (!(el instanceof Element)) return false;
    const host = terminalXtermHost();
    if (host && host.contains(el)) return false;
    return el.matches("input, textarea, select, [contenteditable='true']");
  }

  function selectedTerminalDomText(dialog) {
    if (typeof window === "undefined" || typeof window.getSelection !== "function") return "";
    const sel = window.getSelection();
    if (!sel || sel.isCollapsed) return "";
    const text = typeof sel.toString === "function" ? sel.toString() : "";
    if (!text) return "";
    if (!dialog || typeof dialog.contains !== "function") return text;
    const anchor = sel.anchorNode;
    const focus = sel.focusNode;
    if ((anchor && dialog.contains(anchor)) || (focus && dialog.contains(focus))) {
      return text;
    }
    return "";
  }

  function focusTerminalSink() {
    const dialog = terminalDialog();
    if (!dialog || !dialog.open) return;
    if (isAuxiliaryTerminalInput(document.activeElement)) return;
    if (
      activeTerminalSession &&
      !activeTerminalSession.disposed &&
      activeTerminalSession.term &&
      typeof activeTerminalSession.term.focus === "function"
    ) {
      activeTerminalSession.term.focus();
      return;
    }
    const viewport = terminalViewport();
    if (viewport && typeof viewport.focus === "function") {
      viewport.focus({ preventScroll: true });
    }
  }

  async function refreshTerminal(opts = {}) {
    const dialog = terminalDialog();
    const consoleEl = terminalConsole();
    if (!dialog || !consoleEl) return false;
    const uiPath = dialog.getAttribute("data-terminal-ui-path") || "/ui/terminal";
    const prevAgent = consoleEl.getAttribute("data-terminal-agent") || "";
    const prevTab = consoleEl.getAttribute("data-terminal-active-tab") || "";
    const agent = opts.agent !== undefined ? opts.agent : prevAgent;
    if (opts.agent !== undefined && prevAgent && opts.agent !== prevAgent) {
      resetTerminalExecScrollState();
    }
    const tab = opts.tab !== undefined ? opts.tab : prevTab;
    const notice = opts.notice || "";

    if (agent) {
      consoleEl.setAttribute("data-terminal-agent", agent);
    }
    if (tab) {
      consoleEl.setAttribute("data-terminal-active-tab", tab);
    }

    const params = new URLSearchParams();
    if (agent) params.set("agent", agent);
    if (tab) params.set("tab", tab);
    if (notice) params.set("notice", notice);

    const refreshSeq = ++terminalRefreshSeq;
    if (typeof ensureEventsConnected === "function") ensureEventsConnected();
    consoleEl.setAttribute("data-pending", "");
    try {
      const frag = await getHtml(`${uiPath}?${params}`);
      if (refreshSeq !== terminalRefreshSeq) {
        return false;
      }
      const next = $("[data-terminal-console]", frag);
      const nextChrome = next ? $("[data-terminal-chrome]", next) : null;
      const nextTabsBar = next ? $("[data-terminal-tabs-bar]", next) : null;
      const nextDrawer = next ? $("[data-terminal-drawer]", next) : null;
      const chrome = $("[data-terminal-chrome]", consoleEl);
      const tabsBar = $("[data-terminal-tabs-bar]", consoleEl);
      const drawer = $("[data-terminal-drawer]", consoleEl);
      if (!next || !nextChrome || !chrome) {
        consoleEl.removeAttribute("data-pending");
        return false;
      }
      const tabsBarOutsideChrome = Boolean(
        tabsBar &&
          nextTabsBar &&
          typeof chrome.contains === "function" &&
          !chrome.contains(tabsBar) &&
          !(typeof nextChrome.contains === "function" && nextChrome.contains(nextTabsBar)),
      );
      const prevExecListTop =
        drawer && (!prevAgent || prevAgent === agent)
          ? $("[data-terminal-exec-list]", drawer)?.scrollTop ?? 0
          : 0;
      copyAttributes(next, consoleEl);
      chrome.replaceChildren(...Array.from(nextChrome.childNodes));
      if (tabsBarOutsideChrome) {
        copyAttributes(nextTabsBar, tabsBar);
        tabsBar.replaceChildren(...Array.from(nextTabsBar.childNodes));
      }
      if (drawer && nextDrawer) {
        copyAttributes(nextDrawer, drawer);
        drawer.replaceChildren(...Array.from(nextDrawer.childNodes));
        const nextExecList = $("[data-terminal-exec-list]", drawer);
        if (nextExecList && prevExecListTop > 0) {
          nextExecList.scrollTop = prevExecListTop;
        }
      }
      syncTerminalExecOutputs(consoleEl);
      requestAnimationFrame(() => syncTerminalExecOutputs(consoleEl));
      const nextFallback = $("[data-terminal-screen-fallback]", next);
      const fallback = $("[data-terminal-screen-fallback]", consoleEl);
      if (fallback && nextFallback) {
        fallback.replaceChildren(...Array.from(nextFallback.childNodes));
      }
      ensureTerminalResizeObserver();
      await mountActiveTerminalSession();
      syncTerminalAgentPills();
      syncMeridianToolStations();
      return true;
    } catch (failure) {
      if (refreshSeq === terminalRefreshSeq) {
        consoleEl.removeAttribute("data-pending");
      }
      console.warn("krewos:", failure);
      return false;
    }
  }

  function handleTerminalTabExited(agentId, tabId) {
    if (!agentId || !tabId) return;
    if (
      activeTerminalSession &&
      activeTerminalSession.agentId === agentId &&
      activeTerminalSession.tabId === tabId
    ) {
      disposeTerminalSession(activeTerminalSession);
    }
    const dialog = terminalDialog();
    const consoleEl = terminalConsole();
    if (!dialog || !dialog.open || !consoleEl) return;
    const currentAgent = consoleEl.getAttribute("data-terminal-agent") || "";
    if (currentAgent && currentAgent !== agentId) return;
    const groups = $$("[data-terminal-tab-group]:not([hidden])", consoleEl);
    const matchingGroup = groups.find(
      (g) => g.getAttribute("data-terminal-tab-id") === tabId,
    );
    if (!matchingGroup && groups.length > 0) {
      return;
    }
    if (groups.length <= 1) {
      if (matchingGroup) {
        matchingGroup.setAttribute("data-terminal-tab-buffer", "");
        matchingGroup.setAttribute("data-terminal-tab-seq", "0");
      }
      closeTerminalModal();
      return;
    }
    const activeTab = consoleEl.getAttribute("data-terminal-active-tab") || "main";
    if (activeTab === tabId) {
      const idx = groups.indexOf(matchingGroup);
      const neighbor =
        idx > 0 ? groups[idx - 1] : idx === 0 ? groups[1] || null : groups[0] || null;
      const nextTab = neighbor
        ? neighbor.getAttribute("data-terminal-tab-id") || "main"
        : "main";
      void refreshTerminal({ tab: nextTab }).then(() => {
        focusTerminalSink();
      });
    } else {
      void refreshTerminal({});
    }
  }

  async function openTerminalModal(opts = {}) {
    const dialog = terminalDialog();
    const consoleEl = terminalConsole();
    if (!dialog || !consoleEl) return;
    closeCreateMenu();
    closeOtherConsoles("[data-terminal-dialog]");
    if (typeof rememberMeridianToolPanel === "function") rememberMeridianToolPanel("terminal");
    const viewKind = cosmosData("data-view");
    const viewId = cosmosData("data-view-id");
    const litAgent =
      $(".terminal__agent-pill[data-lit]", consoleEl)?.getAttribute("data-terminal-agent") || "";
    const firstAgent =
      $(".terminal__agent-pill[data-terminal-agent]", consoleEl)?.getAttribute(
        "data-terminal-agent",
      ) || "";
    const currentAgent = consoleEl.getAttribute("data-terminal-agent") || "";
    const preferredAgent =
      opts.agent ||
      (viewKind === "intimate" && viewId ? viewId : litAgent || firstAgent || currentAgent);

    if (!dialog.open) {
      if (typeof dialog.showModal === "function") dialog.showModal();
      else dialog.setAttribute("open", "");
    }
    if (typeof syncOrbitPause === "function") syncOrbitPause();
    $("[data-circles-terminal]")?.setAttribute("data-tool-open", "");
    resetTerminalExecScrollState();

    if (opts.cwd !== undefined && preferredAgent) {
      const tabsPath = `/api/agents/${encodeURIComponent(preferredAgent)}/terminal/tabs`;
      const created = await postJson(tabsPath, {
        title: opts.cwd ? opts.cwd.split("/").pop() || "work" : "main",
        cwd: opts.cwd,
      });
      const nextTab =
        created.ok && created.json && typeof created.json.id === "string"
          ? created.json.id
          : undefined;
      await Promise.all([
        refreshTerminal({ agent: preferredAgent, tab: nextTab }),
        switchCosmosToAgent(preferredAgent),
      ]);
    } else {
      await Promise.all([
        refreshTerminal({ agent: preferredAgent, tab: opts.tab }),
        switchCosmosToAgent(preferredAgent),
      ]);
    }
    focusTerminalSink();
  }

  function closeTerminalModal(moveFocus = true) {
    terminalMountSeq += 1;
    disposeTerminalSession(activeTerminalSession);
    const dialog = terminalDialog();
    if (!dialog || !dialog.open) return;
    if (typeof dialog.close === "function") dialog.close();
    else dialog.removeAttribute("open");
    if (typeof syncOrbitPause === "function") syncOrbitPause();
    $("[data-circles-terminal]")?.removeAttribute("data-tool-open");
    if (moveFocus) focusComposerMessage();
  }

  function ensureTerminalResizeObserver() {
    const viewport = terminalViewport();
    if (!viewport || typeof ResizeObserver !== "function") return;
    if (!terminalResizeObserver) {
      terminalResizeObserver = new ResizeObserver(() => {
        fitTerminalSession(activeTerminalSession);
      });
    }
    if (terminalObservedViewport !== viewport) {
      if (terminalObservedViewport) {
        terminalResizeObserver.unobserve(terminalObservedViewport);
      }
      terminalObservedViewport = viewport;
      terminalResizeObserver.observe(viewport);
    }
  }

  function wireTerminal() {
    ensureTerminalResizeObserver();
    syncTerminalExecOutputs();

    document.addEventListener(
      "close",
      (event) => {
        if (event.target instanceof Element && event.target.matches("[data-terminal-dialog]")) {
          terminalMountSeq += 1;
          disposeTerminalSession(activeTerminalSession);
          $("[data-circles-terminal]")?.removeAttribute("data-tool-open");
          focusComposerMessage();
        }
      },
      true,
    );

    document.addEventListener("keydown", async (event) => {
      if (event.defaultPrevented) return;
      const isAltGr = isAltGraphEvent(event);
      if (
        (event.ctrlKey || event.metaKey) &&
        !event.altKey &&
        !event.shiftKey &&
        !isAltGr &&
        event.key === "`"
      ) {
        const dialog = terminalDialog();
        if (!dialog) return;
        event.preventDefault();
        if (dialog.open) closeTerminalModal();
        else await openTerminalModal({});
        return;
      }

      const dialog = terminalDialog();
      if (!dialog || !dialog.open) return;

      if (isAuxiliaryTerminalInput(document.activeElement)) return;
      if (
        event.key === "Escape" &&
        document.activeElement instanceof Element &&
        document.activeElement.closest(".terminal__header, .terminal__tabs")
      ) {
        return;
      }

      const domSelected = selectedTerminalDomText(dialog);
      if (
        domSelected &&
        (event.ctrlKey || event.metaKey) &&
        !isAltGr &&
        event.key.toLowerCase() === "c"
      ) {
        const host = terminalXtermHost();
        const activeInXterm = Boolean(
          host &&
            document.activeElement instanceof Element &&
            host.contains(document.activeElement),
        );
        if (activeInXterm && navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
          event.preventDefault();
          try {
            await navigator.clipboard.writeText(domSelected);
          } catch (_) {}
        }
        return;
      }
    });

    document.addEventListener("mousedown", (event) => {
      if (event.button !== 0) return;
      const target = event.target instanceof Element ? event.target : null;
      if (!target) return;
      const dialog = terminalDialog();
      if (!dialog || !dialog.open) return;
      const host = terminalXtermHost();
      if (!host || !host.contains(target)) return;
      if (typeof window !== "undefined" && typeof window.getSelection === "function") {
        const sel = window.getSelection();
        if (sel && !sel.isCollapsed && typeof sel.removeAllRanges === "function") {
          sel.removeAllRanges();
        }
      }
      focusTerminalSink();
    });

    document.addEventListener("click", async (event) => {
      const target = event.target instanceof Element ? event.target : null;
      if (!target) return;

      if (target.closest("[data-circles-terminal]")) {
        event.preventDefault();
        const dialog = terminalDialog();
        if (dialog && dialog.open) closeTerminalModal();
        else await openTerminalModal({});
        return;
      }

      const liveToolPill = target.closest(".utterance--live .utterance__tool-name");
      if (liveToolPill) {
        const toolText = (liveToolPill.textContent || "").trim();
        if (
          liveToolPill.getAttribute("data-tool-console") === "terminal" ||
          toolText === "shell_exec" ||
          toolText === "terminal"
        ) {
          const article = liveToolPill.closest("article[data-assistant-agent-id]");
          const agent = article ? article.getAttribute("data-assistant-agent-id") || "" : "";
          event.preventDefault();
          await openTerminalModal({ agent });
          return;
        }
      }

      const dialog = terminalDialog();
      if (!dialog || !dialog.open) return;

      const wasBackdrop =
        typeof isDialogBackdropClick === "function"
          ? isDialogBackdropClick(event, dialog)
          : target === dialog;
      if (wasBackdrop || target.closest("[data-terminal-close]")) {
        event.preventDefault();
        closeTerminalModal(!wasBackdrop);
        if (wasBackdrop) {
          forwardMeridianBackdropClick(event, "[data-circles-terminal]");
          focusComposerMessage();
        }
        return;
      }

      const agentBtn = target.closest(".terminal__agent-pill[data-terminal-agent]");
      if (agentBtn) {
        event.preventDefault();
        const nextAgent = agentBtn.getAttribute("data-terminal-agent") || "";
        resetTerminalExecScrollState();
        await Promise.all([
          refreshTerminal({ agent: nextAgent, tab: "main" }),
          switchCosmosToAgent(nextAgent),
        ]);
        focusTerminalSink();
        return;
      }

      const tabBtn = target.closest("button[data-terminal-tab]");
      if (tabBtn) {
        event.preventDefault();
        const nextTab = tabBtn.getAttribute("data-terminal-tab") || "main";
        await refreshTerminal({ tab: nextTab });
        focusTerminalSink();
        return;
      }

      if (target.closest("[data-terminal-tab-new]")) {
        event.preventDefault();
        const consoleEl = terminalConsole();
        const tabsPath = consoleEl ? consoleEl.getAttribute("data-terminal-tabs-path") || "" : "";
        if (!tabsPath) return;
        const reply = await postJson(tabsPath, {});
        const nextTab =
          reply.ok && reply.json && typeof reply.json.id === "string" ? reply.json.id : undefined;
        if (nextTab && consoleEl) {
          consoleEl.setAttribute("data-terminal-active-tab", nextTab);
        }
        const notice =
          !reply.ok && reply.json && typeof reply.json.detail === "string"
            ? reply.json.detail
            : "";
        await refreshTerminal({ tab: nextTab, notice });
        focusTerminalSink();
        return;
      }

      const killBtn = target.closest("button[data-terminal-exec-kill]");
      if (killBtn) {
        event.preventDefault();
        const killPath = killBtn.getAttribute("data-terminal-exec-kill-path") || "";
        if (killPath) {
          await postJson(killPath, {});
          await refreshTerminal({});
        }
        focusTerminalSink();
        return;
      }

      const rerunBtn = target.closest("button[data-terminal-exec-rerun]");
      if (rerunBtn) {
        event.preventDefault();
        const cmd = rerunBtn.getAttribute("data-terminal-exec-rerun") || "";
        if (cmd) {
          await sendPtyInput(`${cmd}\r`);
          focusTerminalSink();
        }
        return;
      }

      const copyBtn = target.closest("button[data-terminal-exec-copy]");
      if (copyBtn) {
        event.preventDefault();
        const raw = copyBtn.getAttribute("data-terminal-exec-raw") || "";
        if (raw && navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
          try {
            await navigator.clipboard.writeText(raw);
            copyBtn.setAttribute("data-copied", "");
          } catch (_) {}
        }
        focusTerminalSink();
        return;
      }

      if (
        target.closest("[data-terminal-dialog]") &&
        !isAuxiliaryTerminalInput(target) &&
        !selectedTerminalDomText(dialog)
      ) {
        focusTerminalSink();
      }
    });

    onEvent("presence.changed", (event) => {
      if (!event || typeof event.agent_id !== "string") return;
      const name = typeof event.tool_name === "string" ? event.tool_name.trim() : "";
      terminalLiveBusyAgents.set(event.agent_id, name === "terminal" || name === "shell_exec");
      syncTerminalAgentPills();
    });

    function resyncTerminalAfterEventsGap() {
      const dialog = terminalDialog();
      if (dialog && dialog.open) {
        void refreshTerminal({});
      }
    }

    if (typeof onEventsReconnected === "function") {
      onEventsReconnected(resyncTerminalAfterEventsGap);
    }
    onEvent("events.resync_required", resyncTerminalAfterEventsGap);

    onEvent("terminal.updated", (event) => {
      if (!event || typeof event.agent_id !== "string") return;
      if (event.status === "pty_output") {
        return;
      }
      const dialog = terminalDialog();
      const consoleEl = terminalConsole();
      if (dialog && dialog.open && consoleEl) {
        const currentAgent = consoleEl.getAttribute("data-terminal-agent") || "";
        if (!currentAgent || currentAgent === event.agent_id) {
          if (
            event.status === "exec_output" &&
            typeof event.exec_id === "string" &&
            event.chunk_b64
          ) {
            appendExecOutputChunk(consoleEl, event.exec_id, event.chunk_b64);
            return;
          }
          if (event.status === "tab_opened" && typeof event.tab_id === "string") {
            const activeTab = consoleEl.getAttribute("data-terminal-active-tab") || "main";
            if (
              typeof consoleEl.hasAttribute === "function" &&
              consoleEl.hasAttribute("data-pending") &&
              activeTab === event.tab_id
            ) {
              return;
            }
            void refreshTerminal({ agent: event.agent_id, tab: event.tab_id }).then(() => {
              focusTerminalSink();
            });
            return;
          }
          if (
            (event.status === "tab_closed" || event.status === "tab_exited") &&
            typeof event.tab_id === "string"
          ) {
            handleTerminalTabExited(event.agent_id, event.tab_id);
            return;
          }
          refreshTerminal({});
        }
      }
    });

    if (document.fonts && typeof document.fonts.load === "function") {
      document.fonts
        .load('14px "Iosevka Term"')
        .then(() => {
          const dialog = terminalDialog();
          if (dialog && dialog.open) {
            fitTerminalSession(activeTerminalSession);
          }
        })
        .catch(() => {});
    }
  }
