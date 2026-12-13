//! Minimal Obsidian HTML/ES-module 100% lossless (`CopyRect + Dirty-Rect PNG`) browser viewer
//! served at `GET /browser/`. Zero external JS libraries and zero lossy video codecs.

pub const BROWSER_STREAM_INDEX_HTML: &str = r##"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>KrewOS Browser</title>
  <style>
    html, body {
      margin: 0;
      padding: 0;
      width: 100%;
      height: 100%;
      background: #111114;
      color: #e8ebf7;
      font-family: system-ui, -apple-system, sans-serif;
      overflow: hidden;
      user-select: none;
      -webkit-user-select: none;
    }
    #stage {
      position: relative;
      width: 100vw;
      height: 100vh;
      overflow: hidden;
      background: #111114;
    }
    #screen {
      display: block;
      width: 100%;
      height: 100%;
      background: #111114;
      outline: none;
      touch-action: none;
    }
    #ime {
      position: fixed;
      left: -9999px;
      top: 0;
      width: 1px;
      height: 1px;
      opacity: 0;
      pointer-events: none;
    }
  </style>
</head>
<body>
  <div id="stage">
    <canvas id="screen" tabindex="0"></canvas>
    <input id="ime" type="text" autocomplete="off" autocorrect="off" autocapitalize="off" spellcheck="false" aria-hidden="true">
  </div>
  <script type="module">
    const stage = document.getElementById("stage");
    const canvas = document.getElementById("screen");
    const ctx = canvas.getContext("2d", { alpha: false });

    const proto = window.location.protocol === "https:" ? "wss" : "ws";
    const wsUrl = `${proto}://${window.location.host}/browser/stream`;

    // Protocol tags (must match crates/runtime/src/browser_stream/protocol.rs)
    const TAG_S2C_FRAME_BATCH = 0x01;
    const TAG_S2C_CURSOR = 0x03;
    const TAG_S2C_CLIPBOARD = 0x04;
    const TAG_S2C_SERVER_INFO = 0x05;

    const FRAME_OP_COPY_RECT = 0x01;
    const FRAME_OP_RECT_PNG = 0x02;

    const TAG_C2S_CLIENT_HELLO = 0x10;
    const TAG_C2S_RESIZE = 0x11;
    const TAG_C2S_MOUSE_MOVE = 0x12;
    const TAG_C2S_MOUSE_BUTTON = 0x13;
    const TAG_C2S_WHEEL = 0x14;
    const TAG_C2S_KEY_EVENT = 0x15;
    const TAG_C2S_CLIPBOARD_SET = 0x16;
    const TAG_C2S_REQUEST_FULL_FRAME = 0x17;
    const TAG_C2S_FRAME_ACK = 0x18;

    const textEncoder = new TextEncoder();
    const textDecoder = new TextDecoder();

    let ws = null;
    let remoteW = 1920;
    let remoteH = 1080;
    let serverScale = 1.0;
    let resizeTimer = 0;
    let lastSentCssW = 0;
    let lastSentCssH = 0;
    let reconnectTimer = 0;
    let lastClipboardText = "";
    let activeCursorUrl = "";
    let remoteCtrlDown = false;
    let remoteAltDown = false;

    // Telemetry counters for live diagnostics
    let totalFrames = 0;
    let totalCopyRects = 0;
    let totalPngRects = 0;

    // Strictly ordered frame paint chain so pipelined createImageBitmap decodes never paint out of order
    let paintChain = Promise.resolve();
    let streamGeneration = 0;

    // Proportional wheel accumulator (preserves remainder so fast scrolls never lose steps)
    const WHEEL_STEP_PX = 40;
    const WHEEL_LINE_PX = 20;
    let wheelAccX = 0;
    let wheelAccY = 0;

    // Mouse move coalescing (~120 Hz max to avoid flooding WAN links)
    let pendingMove = null;
    let moveRaf = 0;

    const XK_CONTROL_L = 0xffe3;
    const XK_CONTROL_R = 0xffe4;
    const XK_ALT_L = 0xffe9;
    const MAC_KEY_MAP = {
      c: [0x0063, "KeyC"],
      x: [0x0078, "KeyX"],
      a: [0x0061, "KeyA"],
      z: [0x007a, "KeyZ"],
      l: [0x006c, "KeyL"],
      f: [0x0066, "KeyF"],
      t: [0x0074, "KeyT"],
      w: [0x0077, "KeyW"],
      r: [0x0072, "KeyR"],
    };

    const SPECIAL_KEYSYMS = {
      Backspace: 0xff08,
      Tab: 0xff09,
      Enter: 0xff0d,
      Pause: 0xff13,
      ScrollLock: 0xff14,
      Escape: 0xff1b,
      Delete: 0xffff,
      Home: 0xff50,
      ArrowLeft: 0xff51,
      ArrowUp: 0xff52,
      ArrowRight: 0xff53,
      ArrowDown: 0xff54,
      PageUp: 0xff55,
      PageDown: 0xff56,
      End: 0xff57,
      Insert: 0xff63,
      ContextMenu: 0xff67,
      NumLock: 0xff7f,
      F1: 0xffbe,
      F2: 0xffbf,
      F3: 0xffc0,
      F4: 0xffc1,
      F5: 0xffc2,
      F6: 0xffc3,
      F7: 0xffc4,
      F8: 0xffc5,
      F9: 0xffc6,
      F10: 0xffc7,
      F11: 0xffc8,
      F12: 0xffc9,
      ShiftLeft: 0xffe1,
      ShiftRight: 0xffe2,
      ControlLeft: 0xffe3,
      ControlRight: 0xffe4,
      CapsLock: 0xffe5,
      AltLeft: 0xffe9,
      AltRight: 0xfe03,
      MetaLeft: 0xffeb,
      MetaRight: 0xffec,
    };

    canvas.dataset.streamMode = "lossless";

    function charToKeysym(ch) {
      const cp = ch.codePointAt(0);
      if (cp === undefined) return 0;
      if ((cp >= 0x20 && cp <= 0x7e) || (cp >= 0xa0 && cp <= 0xff)) return cp;
      if (cp === 0x20ac) return 0x20ac; // EuroSign
      return 0x01000000 | cp;
    }

    function eventToKeysym(event) {
      if (event.key === "Shift") return event.code === "ShiftRight" ? 0xffe2 : 0xffe1;
      if (event.key === "Control") return event.code === "ControlRight" ? 0xffe4 : 0xffe3;
      if (event.key === "Alt") return event.code === "AltRight" ? 0xfe03 : 0xffe9;
      if (event.key === "AltGraph") return 0xfe03;
      if (event.key === "Meta") return event.code === "MetaRight" ? 0xffec : 0xffeb;
      if (Object.prototype.hasOwnProperty.call(SPECIAL_KEYSYMS, event.key)) {
        return SPECIAL_KEYSYMS[event.key];
      }
      if (Object.prototype.hasOwnProperty.call(SPECIAL_KEYSYMS, event.code) && event.key.length > 1) {
        return SPECIAL_KEYSYMS[event.code];
      }
      if (event.key && Array.from(event.key).length === 1) {
        return charToKeysym(event.key);
      }
      return 0;
    }

    function sendPacket(bytes) {
      if (ws && ws.readyState === WebSocket.OPEN) {
        ws.send(bytes);
      }
    }

    function clampEvenViewport() {
      const rect = stage.getBoundingClientRect();
      if (rect.width < 10 || rect.height < 10) {
        return null;
      }
      const rawW = Math.round(rect.width);
      const rawH = Math.round(rect.height);
      const w = Math.max(320, Math.min(3840, rawW & ~1));
      const h = Math.max(240, Math.min(2160, rawH & ~1));
      return [w, h];
    }

    function expectedScaledRemote(cssW, cssH) {
      const sw = Math.max(320, Math.min(3840, Math.round(cssW * serverScale) & ~1));
      const sh = Math.max(240, Math.min(2160, Math.round(cssH * serverScale) & ~1));
      return [sw, sh];
    }

    function ensureCanvasSize(w, h) {
      if (w > 0 && h > 0 && (canvas.width !== w || canvas.height !== h)) {
        canvas.width = w;
        canvas.height = h;
      }
      remoteW = w || remoteW;
      remoteH = h || remoteH;
    }

    function clientToRemote(clientX, clientY) {
      const rect = canvas.getBoundingClientRect();
      if (!rect.width || !rect.height) return [0, 0];
      const rx = Math.round(((clientX - rect.left) / rect.width) * remoteW);
      const ry = Math.round(((clientY - rect.top) / rect.height) * remoteH);
      return [
        Math.max(0, Math.min(remoteW - 1, rx)),
        Math.max(0, Math.min(remoteH - 1, ry)),
      ];
    }

    function sendHello() {
      const vp = clampEvenViewport();
      const w = vp ? vp[0] : Math.max(320, Math.min(3840, Math.round(window.innerWidth || 1280) & ~1));
      const h = vp ? vp[1] : Math.max(240, Math.min(2160, Math.round(window.innerHeight || 720) & ~1));
      lastSentCssW = w;
      lastSentCssH = h;
      const buf = new Uint8Array(5);
      const dv = new DataView(buf.buffer);
      buf[0] = TAG_C2S_CLIENT_HELLO;
      dv.setUint16(1, w, false);
      dv.setUint16(3, h, false);
      sendPacket(buf);
    }

    function sendResize(cssW, cssH) {
      const [expW, expH] = expectedScaledRemote(cssW, cssH);
      if (expW === remoteW && expH === remoteH && cssW === lastSentCssW && cssH === lastSentCssH) {
        return;
      }
      lastSentCssW = cssW;
      lastSentCssH = cssH;
      const buf = new Uint8Array(5);
      const dv = new DataView(buf.buffer);
      buf[0] = TAG_C2S_RESIZE;
      dv.setUint16(1, cssW, false);
      dv.setUint16(3, cssH, false);
      sendPacket(buf);
    }

    function syncViewportSize() {
      if (!ws || ws.readyState !== WebSocket.OPEN) return;
      const vp = clampEvenViewport();
      if (!vp) return;
      sendResize(vp[0], vp[1]);
    }

    function sendMouseMove(x, y) {
      const buf = new Uint8Array(5);
      const dv = new DataView(buf.buffer);
      buf[0] = TAG_C2S_MOUSE_MOVE;
      dv.setUint16(1, x, false);
      dv.setUint16(3, y, false);
      sendPacket(buf);
    }

    function sendMouseButton(button, down, x, y) {
      const buf = new Uint8Array(7);
      const dv = new DataView(buf.buffer);
      buf[0] = TAG_C2S_MOUSE_BUTTON;
      buf[1] = button;
      buf[2] = down ? 1 : 0;
      dv.setUint16(3, x, false);
      dv.setUint16(5, y, false);
      sendPacket(buf);
    }

    function sendWheel(x, y, stepsX, stepsY) {
      const buf = new Uint8Array(9);
      const dv = new DataView(buf.buffer);
      buf[0] = TAG_C2S_WHEEL;
      dv.setUint16(1, x, false);
      dv.setUint16(3, y, false);
      dv.setInt16(5, Math.max(-64, Math.min(64, stepsX)), false);
      dv.setInt16(7, Math.max(-64, Math.min(64, stepsY)), false);
      sendPacket(buf);
    }

    function sendKey(keysym, domCode, down) {
      if (!keysym) return;
      const codeBytes = textEncoder.encode(domCode || "").slice(0, 64);
      const buf = new Uint8Array(7 + codeBytes.length);
      const dv = new DataView(buf.buffer);
      buf[0] = TAG_C2S_KEY_EVENT;
      buf[1] = down ? 1 : 0;
      dv.setUint32(2, keysym >>> 0, false);
      buf[6] = codeBytes.length;
      buf.set(codeBytes, 7);
      sendPacket(buf);
    }

    function sendCtrlKeyCombo(keysym, code) {
      sendKey(XK_CONTROL_L, "ControlLeft", true);
      sendKey(keysym, code, true);
      sendKey(keysym, code, false);
      sendKey(XK_CONTROL_L, "ControlLeft", false);
    }

    function pushToRemoteClipboard(text) {
      if (typeof text !== "string" || !text) return;
      lastClipboardText = text;
      const encoded = textEncoder.encode(text);
      const buf = new Uint8Array(1 + encoded.length);
      buf[0] = TAG_C2S_CLIPBOARD_SET;
      buf.set(encoded, 1);
      sendPacket(buf);
    }

    function requestFullFrame() {
      sendPacket(new Uint8Array([TAG_C2S_REQUEST_FULL_FRAME]));
    }

    function sendFrameAck(frameId) {
      const buf = new Uint8Array(5);
      const dv = new DataView(buf.buffer);
      buf[0] = TAG_C2S_FRAME_ACK;
      dv.setUint32(1, frameId >>> 0, false);
      sendPacket(buf);
    }

    function handleFrameBatch(bytes, gen) {
      if (bytes.length < 11) return;
      const dv = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
      const frameId = dv.getUint32(1, false);
      const screenW = dv.getUint16(5, false);
      const screenH = dv.getUint16(7, false);
      const opCount = dv.getUint16(9, false);

      let offset = 11;
      const ops = [];
      const pngJobs = [];

      for (let i = 0; i < opCount; i++) {
        if (offset >= bytes.length) return;
        const opTag = bytes[offset++];
        if (opTag === FRAME_OP_COPY_RECT) {
          if (offset + 12 > bytes.length) return;
          ops.push({
            kind: FRAME_OP_COPY_RECT,
            sx: dv.getUint16(offset, false),
            sy: dv.getUint16(offset + 2, false),
            dx: dv.getUint16(offset + 4, false),
            dy: dv.getUint16(offset + 6, false),
            w: dv.getUint16(offset + 8, false),
            h: dv.getUint16(offset + 10, false),
          });
          offset += 12;
        } else if (opTag === FRAME_OP_RECT_PNG) {
          if (offset + 12 > bytes.length) return;
          const x = dv.getUint16(offset, false);
          const y = dv.getUint16(offset + 2, false);
          const w = dv.getUint16(offset + 4, false);
          const h = dv.getUint16(offset + 6, false);
          const pngLen = dv.getUint32(offset + 8, false);
          offset += 12;
          if (offset + pngLen > bytes.length) return;
          const pngSlice = bytes.subarray(offset, offset + pngLen);
          offset += pngLen;
          const jobIdx = pngJobs.length;
          // Start off-main-thread PNG decode immediately in parallel.
          const blob = new Blob([pngSlice], { type: "image/png" });
          pngJobs.push(createImageBitmap(blob).catch(() => null));
          ops.push({ kind: FRAME_OP_RECT_PNG, x, y, w, h, jobIdx });
        } else {
          return;
        }
      }

      const decodedPromise = Promise.all(pngJobs);
      const byteSize = bytes.length;

      paintChain = paintChain.then(async () => {
        const bitmaps = await decodedPromise;
        try {
          if (gen !== streamGeneration) return;
          ensureCanvasSize(screenW, screenH);
          let copyCount = 0;
          let pngCount = 0;
          for (const op of ops) {
            if (op.kind === FRAME_OP_COPY_RECT) {
              ctx.drawImage(canvas, op.sx, op.sy, op.w, op.h, op.dx, op.dy, op.w, op.h);
              copyCount += 1;
            } else if (op.kind === FRAME_OP_RECT_PNG) {
              const bmp = bitmaps[op.jobIdx];
              if (bmp) {
                ctx.drawImage(bmp, op.x, op.y, op.w, op.h);
                pngCount += 1;
              }
            }
          }
          totalFrames += 1;
          totalCopyRects += copyCount;
          totalPngRects += pngCount;
          canvas.dataset.frames = String(totalFrames);
          canvas.dataset.copyRects = String(totalCopyRects);
          canvas.dataset.pngRects = String(totalPngRects);
          canvas.dataset.lastFrameBytes = String(byteSize);
          sendFrameAck(frameId);
        } finally {
          for (const bmp of bitmaps) {
            if (bmp) {
              try { bmp.close(); } catch (_) {}
            }
          }
        }
      });
    }

    function handleCursor(bytes) {
      if (bytes.length < 9) return;
      const dv = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
      const w = dv.getUint16(1, false);
      const h = dv.getUint16(3, false);
      const xhot = dv.getUint16(5, false);
      const yhot = dv.getUint16(7, false);
      if (w === 0 || h === 0 || w > 128 || h > 128) return;
      const rgba = bytes.subarray(9);
      if (rgba.length !== w * h * 4) return;
      try {
        const curCanvas = document.createElement("canvas");
        curCanvas.width = w;
        curCanvas.height = h;
        const curCtx = curCanvas.getContext("2d");
        const img = new ImageData(new Uint8ClampedArray(rgba.slice()), w, h);
        curCtx.putImageData(img, 0, 0);
        const url = curCanvas.toDataURL("image/png");
        if (url !== activeCursorUrl) {
          activeCursorUrl = url;
          canvas.style.cursor = `url("${url}") ${Math.min(xhot, w - 1)} ${Math.min(yhot, h - 1)}, default`;
        }
      } catch (_) {}
    }

    async function handleClipboard(bytes) {
      const text = textDecoder.decode(bytes.subarray(1));
      if (!text || text === lastClipboardText) return;
      lastClipboardText = text;
      const recentlyInteracted = Date.now() - lastUserInteractionAt < 5000;
      if (
        document.hasFocus() &&
        recentlyInteracted &&
        navigator.clipboard &&
        typeof navigator.clipboard.writeText === "function"
      ) {
        try {
          await navigator.clipboard.writeText(text);
        } catch (_) {}
      }
      try {
        if (window.parent && window.parent !== window) {
          window.parent.postMessage(
            { type: "krewos:browser-clipboard", text: text.slice(0, 65536) },
            window.location.origin
          );
        }
      } catch (_) {}
    }

    function handleServerInfo(bytes) {
      if (bytes.length < 7) return;
      const dv = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
      const w = dv.getUint16(1, false);
      const h = dv.getUint16(3, false);
      const scaleMilli = dv.getUint16(5, false);
      if (scaleMilli >= 1000 && scaleMilli <= 2000) {
        serverScale = scaleMilli / 1000.0;
      }
      ensureCanvasSize(w, h);
    }

    function connect() {
      if (reconnectTimer) {
        window.clearTimeout(reconnectTimer);
        reconnectTimer = 0;
      }
      streamGeneration += 1;
      const gen = streamGeneration;
      lastSentCssW = 0;
      lastSentCssH = 0;

      const sock = new WebSocket(wsUrl);
      sock.binaryType = "arraybuffer";
      ws = sock;

      sock.addEventListener("open", () => {
        if (ws !== sock) return;
        sendHello();
        try {
          if (window.parent && window.parent !== window) {
            window.parent.postMessage({ type: "krewos:browser-ready" }, window.location.origin);
          }
        } catch (_) {}
      });

      sock.addEventListener("message", (event) => {
        if (ws !== sock || !(event.data instanceof ArrayBuffer)) return;
        const bytes = new Uint8Array(event.data);
        if (!bytes.length) return;
        switch (bytes[0]) {
          case TAG_S2C_FRAME_BATCH:
            handleFrameBatch(bytes, gen);
            break;
          case TAG_S2C_CURSOR:
            handleCursor(bytes);
            break;
          case TAG_S2C_CLIPBOARD:
            void handleClipboard(bytes);
            break;
          case TAG_S2C_SERVER_INFO:
            handleServerInfo(bytes);
            break;
        }
      });

      sock.addEventListener("close", () => {
        if (ws === sock) {
          ws = null;
          reconnectTimer = window.setTimeout(connect, 1000);
        }
      });

      sock.addEventListener("error", () => {
        try { sock.close(); } catch (_) {}
      });
    }

    canvas.addEventListener("pointerdown", () => {
      lastUserInteractionAt = Date.now();
    }, true);

    canvas.addEventListener("keydown", () => {
      lastUserInteractionAt = Date.now();
    }, true);

    function domButtonToX11(btn) {
      if (btn === 0) return 1; // Left
      if (btn === 1) return 2; // Middle
      if (btn === 2) return 3; // Right
      if (btn === 3) return 8; // Back
      if (btn === 4) return 9; // Forward
      return 0;
    }

    let lastUserInteractionAt = 0;

    canvas.addEventListener("pointermove", (event) => {
      pendingMove = clientToRemote(event.clientX, event.clientY);
      if (!moveRaf) {
        moveRaf = requestAnimationFrame(() => {
          moveRaf = 0;
          if (pendingMove) {
            sendMouseMove(pendingMove[0], pendingMove[1]);
            pendingMove = null;
          }
        });
      }
    });

    canvas.addEventListener("pointerdown", (event) => {
      canvas.focus({ preventScroll: true });
      syncViewportSize();
      const xBtn = domButtonToX11(event.button);
      if (!xBtn) return;
      event.preventDefault();
      try { canvas.setPointerCapture(event.pointerId); } catch (_) {}
      const [x, y] = clientToRemote(event.clientX, event.clientY);
      sendMouseButton(xBtn, true, x, y);
    });

    canvas.addEventListener("pointerup", (event) => {
      const xBtn = domButtonToX11(event.button);
      if (!xBtn) return;
      event.preventDefault();
      try { canvas.releasePointerCapture(event.pointerId); } catch (_) {}
      const [x, y] = clientToRemote(event.clientX, event.clientY);
      sendMouseButton(xBtn, false, x, y);
    });

    canvas.addEventListener("contextmenu", (event) => {
      event.preventDefault();
    });

    canvas.addEventListener(
      "wheel",
      (event) => {
        event.preventDefault();
        let dx = event.deltaX;
        let dy = event.deltaY;
        if (event.deltaMode === 1) {
          dx *= WHEEL_LINE_PX;
          dy *= WHEEL_LINE_PX;
        } else if (event.deltaMode === 2) {
          dx *= remoteW * 0.8;
          dy *= remoteH * 0.8;
        }
        wheelAccX += dx;
        wheelAccY += dy;

        const stepsX = wheelAccX > 0
          ? Math.floor(wheelAccX / WHEEL_STEP_PX)
          : Math.ceil(wheelAccX / WHEEL_STEP_PX);
        const stepsY = wheelAccY > 0
          ? Math.floor(wheelAccY / WHEEL_STEP_PX)
          : Math.ceil(wheelAccY / WHEEL_STEP_PX);

        if (stepsX !== 0 || stepsY !== 0) {
          wheelAccX -= stepsX * WHEEL_STEP_PX;
          wheelAccY -= stepsY * WHEEL_STEP_PX;
          const [x, y] = clientToRemote(event.clientX, event.clientY);
          sendWheel(x, y, stepsX, stepsY);
        }
      },
      { passive: false }
    );

    const activeKeysByCode = new Map();

    function releaseAllHeldKeys() {
      for (const entry of activeKeysByCode.values()) {
        sendKey(entry.keysym, entry.code, false);
        if (entry.synthCtrl) {
          sendKey(XK_CONTROL_L, "ControlLeft", false);
          remoteCtrlDown = false;
        }
        if (entry.synthAlt) {
          sendKey(XK_ALT_L, "AltLeft", false);
          remoteAltDown = false;
        }
      }
      activeKeysByCode.clear();
      if (remoteCtrlDown) {
        sendKey(XK_CONTROL_L, "ControlLeft", false);
        remoteCtrlDown = false;
      }
      if (remoteAltDown) {
        sendKey(XK_ALT_L, "AltLeft", false);
        remoteAltDown = false;
      }
    }

    function isAltGraphEvent(event) {
      return Boolean(
        event.key === "AltGraph" ||
          (event.key === "Alt" && event.code === "AltRight") ||
          (typeof event.getModifierState === "function" && event.getModifierState("AltGraph"))
      );
    }

    window.addEventListener(
      "keydown",
      (event) => {
        const lower = (event.key || "").toLowerCase();
        if (!event.altKey && !event.shiftKey && (event.ctrlKey || event.metaKey) && (lower === "j" || lower === "`")) {
          event.stopImmediatePropagation();
          event.preventDefault();
          releaseAllHeldKeys();
          try {
            if (window.parent && window.parent !== window) {
              window.parent.postMessage(
                { type: "krewos:toggle-panel", shortcut: lower },
                window.location.origin
              );
            }
          } catch (_) {}
          return;
        }

        if (event.metaKey && !event.ctrlKey && Object.prototype.hasOwnProperty.call(MAC_KEY_MAP, lower)) {
          event.stopImmediatePropagation();
          event.preventDefault();
          const [keysym, code] = MAC_KEY_MAP[lower];
          sendCtrlKeyCombo(keysym, code);
          return;
        }

        // Let browser handle Cmd/Ctrl+V paste event natively so `paste` fires with host clipboard text
        if ((event.ctrlKey || event.metaKey) && !event.altKey && lower === "v") {
          return;
        }

        if (event.isComposing || event.key === "Dead" || event.key === "Process") {
          return;
        }

        // Never forward AltGr (ISO_Level3_Shift) to X11; browser already resolves `event.key` to
        // the composed character (`@`, `€`, `{`, `[`, `\`, `|`, `~`). On Windows, AltGr emits a
        // synthetic ControlLeft keydown first, so release remote Ctrl if held.
        if (event.key === "AltGraph" || (event.key === "Alt" && event.code === "AltRight")) {
          event.preventDefault();
          if (remoteCtrlDown) {
            sendKey(XK_CONTROL_L, "ControlLeft", false);
            remoteCtrlDown = false;
            activeKeysByCode.delete("ControlLeft");
          }
          return;
        }

        const keysym = eventToKeysym(event);
        if (!keysym) return;
        event.preventDefault();

        const isModifier =
          event.key === "Shift" ||
          event.key === "Control" ||
          event.key === "Alt" ||
          event.key === "Meta" ||
          event.key === "CapsLock";
        const isPrintable = Boolean(event.key && Array.from(event.key).length === 1);
        const altGrComposed = isPrintable && (isAltGraphEvent(event) || (event.ctrlKey && event.altKey));

        if (altGrComposed) {
          if (remoteCtrlDown) {
            sendKey(XK_CONTROL_L, "ControlLeft", false);
            remoteCtrlDown = false;
            activeKeysByCode.delete("ControlLeft");
          }
          if (remoteAltDown) {
            sendKey(XK_ALT_L, "AltLeft", false);
            remoteAltDown = false;
            activeKeysByCode.delete("AltLeft");
          }
        }

        let synthCtrl = false;
        let synthAlt = false;
        if (!isModifier && !altGrComposed) {
          if (event.ctrlKey && !event.altKey && !remoteCtrlDown) {
            sendKey(XK_CONTROL_L, "ControlLeft", true);
            remoteCtrlDown = true;
            synthCtrl = true;
          }
          if (event.altKey && !event.ctrlKey && !remoteAltDown) {
            sendKey(XK_ALT_L, "AltLeft", true);
            remoteAltDown = true;
            synthAlt = true;
          }
        }

        if (keysym === XK_CONTROL_L || keysym === XK_CONTROL_R) {
          remoteCtrlDown = true;
        } else if (keysym === XK_ALT_L) {
          remoteAltDown = true;
        }

        const keyId = event.code || event.key;
        const domCode = event.code || "";
        activeKeysByCode.set(keyId, { keysym, code: domCode, synthCtrl, synthAlt });
        sendKey(keysym, domCode, true);
      },
      true
    );

    window.addEventListener(
      "keyup",
      (event) => {
        if (event.key === "AltGraph" || (event.key === "Alt" && event.code === "AltRight")) {
          event.preventDefault();
          return;
        }
        const keyId = event.code || event.key;
        const entry = activeKeysByCode.get(keyId);
        activeKeysByCode.delete(keyId);
        const keysym = entry ? entry.keysym : eventToKeysym(event);
        if (!keysym) return;
        event.preventDefault();
        sendKey(keysym, event.code || "", false);
        if (keysym === XK_CONTROL_L || keysym === XK_CONTROL_R) {
          remoteCtrlDown = false;
        } else if (keysym === XK_ALT_L) {
          remoteAltDown = false;
        }
        if (entry && entry.synthCtrl) {
          sendKey(XK_CONTROL_L, "ControlLeft", false);
          remoteCtrlDown = false;
        }
        if (entry && entry.synthAlt) {
          sendKey(XK_ALT_L, "AltLeft", false);
          remoteAltDown = false;
        }
      },
      true
    );

    window.addEventListener("blur", () => {
      releaseAllHeldKeys();
    });

    window.addEventListener("focus", () => {
      syncViewportSize();
    });

    window.addEventListener("compositionend", (event) => {
      const composed = event.data || "";
      for (const ch of Array.from(composed)) {
        const sym = charToKeysym(ch);
        if (sym) {
          sendKey(sym, "", true);
          sendKey(sym, "", false);
        }
      }
    });

    window.addEventListener("message", (event) => {
      if (event.origin && event.origin !== window.location.origin) return;
      const payload = event.data;
      if (payload && payload.type === "krewos:host-clipboard" && typeof payload.text === "string") {
        pushToRemoteClipboard(payload.text);
        sendCtrlKeyCombo(0x0076, "KeyV");
      }
    });

    window.addEventListener(
      "paste",
      (event) => {
        const text = event.clipboardData ? event.clipboardData.getData("text/plain") : "";
        if (text) {
          pushToRemoteClipboard(text);
        }
        sendCtrlKeyCombo(0x0076, "KeyV");
        event.preventDefault();
      },
      true
    );

    const resizeObserver = new ResizeObserver(() => {
      if (resizeTimer) window.clearTimeout(resizeTimer);
      resizeTimer = window.setTimeout(() => {
        resizeTimer = 0;
        syncViewportSize();
      }, 120);
    });
    resizeObserver.observe(stage);

    document.addEventListener("visibilitychange", () => {
      if (!document.hidden && ws && ws.readyState === WebSocket.OPEN) {
        syncViewportSize();
        requestFullFrame();
      }
    });

    connect();
  </script>
</body>
</html>
"##;
