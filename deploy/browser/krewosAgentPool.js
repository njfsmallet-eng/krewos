"use strict";
const fs = require("fs");
const path = require("path");
const { spawn, execFileSync } = require("child_process");
let dlopen = null;
let FFIType = null;
let ptr = null;
try {
  ({ dlopen, FFIType, ptr } = require("bun:ffi"));
} catch (_) {}

const PROFILES_ROOT = process.env.KREWOS_BROWSER_PROFILES_DIR || "/var/lib/krewos-browser/profiles";
const RUN_DIR = path.join(path.dirname(PROFILES_ROOT), "run");
const MAX_INSTANCES = Math.max(1, parseInt(process.env.KREWOS_BROWSER_MAX_INSTANCES || "4", 10) || 4);
const DISPLAY_NAME = process.env.DISPLAY || ":99";
const ROOT_BG_PIXEL = 0x111114n;
const THEME_EXTENSION_DIR =
  process.env.KREWOS_BROWSER_THEME_DIR || path.join(__dirname, "obsidian-theme");

if (!globalThis.__krewosCdpPipes) {
  globalThis.__krewosCdpPipes = new Map();
}

let x11 = null;
if (dlopen && FFIType) {
  for (const candidate of [
    "/usr/lib/x86_64-linux-gnu/libX11.so.6",
    "/usr/lib/aarch64-linux-gnu/libX11.so.6",
    "libX11.so.6",
  ]) {
    try {
      x11 = dlopen(candidate, {
        XOpenDisplay: { args: [FFIType.cstring], returns: FFIType.ptr },
        XCloseDisplay: { args: [FFIType.ptr], returns: FFIType.i32 },
        XDefaultScreen: { args: [FFIType.ptr], returns: FFIType.i32 },
        XDisplayWidth: { args: [FFIType.ptr, FFIType.i32], returns: FFIType.i32 },
        XDisplayHeight: { args: [FFIType.ptr, FFIType.i32], returns: FFIType.i32 },
        XDefaultRootWindow: { args: [FFIType.ptr], returns: FFIType.u64 },
        XSetWindowBackground: { args: [FFIType.ptr, FFIType.u64, FFIType.u64], returns: FFIType.i32 },
        XClearWindow: { args: [FFIType.ptr, FFIType.u64], returns: FFIType.i32 },
        XInternAtom: { args: [FFIType.ptr, FFIType.cstring, FFIType.i32], returns: FFIType.u64 },
        XMoveResizeWindow: {
          args: [FFIType.ptr, FFIType.u64, FFIType.i32, FFIType.i32, FFIType.u32, FFIType.u32],
          returns: FFIType.i32,
        },
        XRaiseWindow: { args: [FFIType.ptr, FFIType.u64], returns: FFIType.i32 },
        XLowerWindow: { args: [FFIType.ptr, FFIType.u64], returns: FFIType.i32 },
        XSetInputFocus: { args: [FFIType.ptr, FFIType.u64, FFIType.i32, FFIType.u64], returns: FFIType.i32 },
        XSendEvent: { args: [FFIType.ptr, FFIType.u64, FFIType.i32, FFIType.i64, FFIType.ptr], returns: FFIType.i32 },
        XSync: { args: [FFIType.ptr, FFIType.i32], returns: FFIType.i32 },
      });
      break;
    } catch (_) {
      x11 = null;
    }
  }
}

const entries = new Map();
const agentLocks = new Map();
let focusedAgentId = null;
let lastDisplayW = 0;
let lastDisplayH = 0;
let resizeWatchTimer = null;
let rootBgInitialized = false;

function paintRootWindowDark() {
  if (!x11) return;
  const dpy = x11.symbols.XOpenDisplay(Buffer.from(`${DISPLAY_NAME}\0`));
  if (!dpy) return;
  try {
    const root = x11.symbols.XDefaultRootWindow(dpy);
    x11.symbols.XSetWindowBackground(dpy, BigInt(root), ROOT_BG_PIXEL);
    x11.symbols.XClearWindow(dpy, BigInt(root));
    x11.symbols.XSync(dpy, 0);
    rootBgInitialized = true;
  } catch (_) {
  } finally {
    x11.symbols.XCloseDisplay(dpy);
  }
}

function getDisplayDimensions() {
  if (!x11) return { width: 1920, height: 1080 };
  const dpy = x11.symbols.XOpenDisplay(Buffer.from(`${DISPLAY_NAME}\0`));
  if (!dpy) return { width: 1920, height: 1080 };
  try {
    const screen = x11.symbols.XDefaultScreen(dpy);
    const width = Math.max(320, x11.symbols.XDisplayWidth(dpy, screen) || 1920);
    const height = Math.max(240, x11.symbols.XDisplayHeight(dpy, screen) || 1080);
    return { width, height };
  } catch (_) {
    return { width: 1920, height: 1080 };
  } finally {
    x11.symbols.XCloseDisplay(dpy);
  }
}

function ensureHealthServer() {
  if (!rootBgInitialized) {
    paintRootWindowDark();
  }
  if (!resizeWatchTimer && x11) {
    resizeWatchTimer = setInterval(() => {
      if (entries.size === 0) return;
      const { width, height } = getDisplayDimensions();
      if (width !== lastDisplayW || height !== lastDisplayH) {
        syncX11Stacking();
      }
    }, 400);
    if (typeof resizeWatchTimer.unref === "function") resizeWatchTimer.unref();
  }
}

function sanitizeAgentId(raw) {
  const cleaned = String(raw || "")
    .trim()
    .replace(/[^a-zA-Z0-9_-]/g, "");
  return cleaned || "_default";
}

function resolveProfileDir(agentId) {
  return path.join(PROFILES_ROOT, sanitizeAgentId(agentId));
}

const RESERVED_INTERNAL_LOOPBACK_PORTS = new Set([3000, 5900, 8080, 8443, 8931, 9222]);
const LOCAL_DEV_URL_RE = /^(https?|wss?):\/\/(localhost|127\.0\.0\.1|\[::1\]):(\d+)(?:[/?#]|$)/i;

function isReservedInternalLoopbackPort(port) {
  if (!Number.isInteger(port) || port < 1024 || port > 65535) return true;
  if (RESERVED_INTERNAL_LOOPBACK_PORTS.has(port)) return true;
  const runtimePort = Number.parseInt(process.env.KREWOS_RUNTIME_PORT || "", 10);
  if (Number.isInteger(runtimePort) && runtimePort > 0 && port === runtimePort) return true;
  return false;
}

function isAllowedLocalDevUrl(rawUrl) {
  const s = String(rawUrl || "").trim();
  if (!s || /[\x00-\x1f\x7f]/.test(s)) return false;
  const match = LOCAL_DEV_URL_RE.exec(s);
  if (!match) return false;
  const port = Number.parseInt(match[3], 10);
  if (isReservedInternalLoopbackPort(port)) return false;
  let parsed;
  try {
    parsed = new URL(s);
  } catch (_) {
    return false;
  }
  if (parsed.username || parsed.password) return false;
  const parsedPort = Number.parseInt(parsed.port || "", 10);
  return parsedPort === port;
}

function isLoopbackOrMetadataIpv4(host) {
  const m = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(host);
  if (!m) return false;
  const a = Number(m[1]);
  const b = Number(m[2]);
  const c = Number(m[3]);
  const d = Number(m[4]);
  if (a > 255 || b > 255 || c > 255 || d > 255) return true;
  if (a === 0 || a === 127) return true;
  if (a === 169 && b === 254) return true;
  if (a === 100 && b === 100 && c === 100 && d === 200) return true;
  if (a >= 224) return true;
  return false;
}

function isWildcardLoopbackOrInternalDomain(host) {
  return (
    host === "localhost" ||
    host.endsWith(".localhost") ||
    host === "host.docker.internal" ||
    host === "gateway.docker.internal" ||
    host === "kubernetes.default" ||
    host.endsWith(".internal") ||
    host === "nip.io" ||
    host.endsWith(".nip.io") ||
    host === "sslip.io" ||
    host.endsWith(".sslip.io") ||
    host === "xip.io" ||
    host.endsWith(".xip.io") ||
    host === "lvh.me" ||
    host.endsWith(".lvh.me") ||
    host === "localtest.me" ||
    host.endsWith(".localtest.me") ||
    host === "vcap.me" ||
    host.endsWith(".vcap.me")
  );
}

function isBlockedBrowserTargetUrl(rawUrl) {
  if (isAllowedLocalDevUrl(rawUrl)) return false;
  const s = String(rawUrl || "").trim();
  if (!s || s === "about:blank") return false;
  let parsed;
  try {
    parsed = new URL(s);
  } catch (_) {
    return true;
  }
  const proto = parsed.protocol.toLowerCase();
  if (proto === "about:" || proto === "blob:") {
    return proto === "blob:" && s.toLowerCase().startsWith("blob:file:");
  }
  if (proto !== "http:" && proto !== "https:" && proto !== "ws:" && proto !== "wss:") {
    return true;
  }
  let host = parsed.hostname.toLowerCase();
  if (host.startsWith("[") && host.endsWith("]")) {
    host = host.slice(1, -1);
  }
  while (host.endsWith(".")) {
    host = host.slice(0, -1);
  }
  if (!host) return true;
  if (
    isWildcardLoopbackOrInternalDomain(host) ||
    isLoopbackOrMetadataIpv4(host) ||
    host === "::1" ||
    host === "::" ||
    host === "0:0:0:0:0:0:0:1" ||
    host === "0:0:0:0:0:0:0:0" ||
    host === "fd00:ec2::254" ||
    host === "metadata" ||
    host === "instance-data" ||
    host === "metadata.goog" ||
    host.endsWith(".metadata.goog") ||
    host.startsWith("::7f") ||
    host.startsWith("::127.") ||
    host.startsWith("0:0:0:0:0:0:7f") ||
    host.startsWith("::ffff:") ||
    host.startsWith("0:0:0:0:0:ffff:") ||
    host.startsWith("fe80:")
  ) {
    return true;
  }
  return false;
}

/**
 * Full request-level SSRF + Private Network Access guard:
 * - Always blocks reserved internal ports (KrewOS :3000, Nginx :8080/:8443, MCP :8931, CDP :9222,
 *   VNC :5900, privileged <1024), cloud metadata endpoints, `*.localhost`, and obfuscated loopback.
 * - Allows clean local dev server URLs (`http(s)/ws(s)://(localhost|127.0.0.1|[::1]):<dev_port>`)
 *   ONLY for direct navigation or same-class local-dev requests, blocking external websites from
 *   performing drive-by fetches, iframes, or 30x redirects into local dev servers.
 */
function isBlockedBrowserRequest(req) {
  const targetUrl = typeof req.url === "function" ? req.url() : String(req || "");
  if (!isAllowedLocalDevUrl(targetUrl)) {
    return isBlockedBrowserTargetUrl(targetUrl);
  }

  let prev = typeof req.redirectedFrom === "function" ? req.redirectedFrom() : null;
  while (prev) {
    const prevUrl = typeof prev.url === "function" ? prev.url() : "";
    if (prevUrl && !isAllowedLocalDevUrl(prevUrl)) {
      return true;
    }
    prev = typeof prev.redirectedFrom === "function" ? prev.redirectedFrom() : null;
  }

  const isNav = typeof req.isNavigationRequest === "function" ? Boolean(req.isNavigationRequest()) : false;
  const frame = typeof req.frame === "function" ? req.frame() : null;
  const parentFrame = frame && typeof frame.parentFrame === "function" ? frame.parentFrame() : null;
  const frameUrl = frame && typeof frame.url === "function" ? String(frame.url() || "") : "";
  const parentUrl =
    parentFrame && typeof parentFrame.url === "function" ? String(parentFrame.url() || "") : "";

  if (parentUrl && parentUrl !== "about:blank" && !isAllowedLocalDevUrl(parentUrl)) {
    return true;
  }
  if (!isNav && frameUrl && frameUrl !== "about:blank" && !isAllowedLocalDevUrl(frameUrl)) {
    return true;
  }

  const rawHeaders = typeof req.headers === "function" ? req.headers() || {} : {};
  const origin = String(rawHeaders.origin || rawHeaders.Origin || "").trim();
  const referer = String(rawHeaders.referer || rawHeaders.Referer || "").trim();
  if (origin) {
    if (origin.toLowerCase() === "null") {
      if (!isNav || parentFrame) {
        if (!isAllowedLocalDevUrl(frameUrl)) return true;
      }
    } else if (!isAllowedLocalDevUrl(origin)) {
      return true;
    }
  }
  if (referer && !isAllowedLocalDevUrl(referer)) {
    return true;
  }

  return false;
}

const PROTECTED_WORKSPACE_DIRS = new Set([".ssh", ".gnupg", ".aws", ".kube"]);
const PROTECTED_WORKSPACE_ROOT_FILES = new Set([
  ".env",
  ".bashrc",
  ".bash_profile",
  ".bash_login",
  ".bash_logout",
  ".profile",
  ".zshrc",
  ".zshenv",
  ".zprofile",
  ".zlogin",
]);

function isProtectedWorkspaceRelPath(relPath) {
  const segs = String(relPath || "")
    .split(/[\\/]+/)
    .filter((s) => s && s !== ".");
  if (segs.length === 0) return false;
  const firstLower = segs[0].toLowerCase();
  if (PROTECTED_WORKSPACE_DIRS.has(firstLower)) return true;
  if (segs.length === 1 && PROTECTED_WORKSPACE_ROOT_FILES.has(firstLower)) return true;
  if (segs.length === 1 && firstLower === ".git") return true;
  for (let i = 0; i + 1 < segs.length; i++) {
    const a = segs[i].toLowerCase();
    const b = segs[i + 1].toLowerCase();
    if (a === ".git" && (b === "config" || b === "hooks")) return true;
    if (a === ".cargo" && (b === "config" || b === "config.toml")) return true;
  }
  if (
    segs.length === 3 &&
    segs[0].toLowerCase() === ".config" &&
    segs[1].toLowerCase() === "git" &&
    segs[2].toLowerCase() === "config"
  ) {
    return true;
  }
  return false;
}

function validateWorkspaceFilePath(rawPath, cwd, opts) {
  const mustExist = Boolean(opts && opts.mustExist);
  if (typeof rawPath !== "string") {
    return "Workspace file path must be a string.";
  }
  const trimmed = rawPath.trim();
  if (!trimmed || /[\x00-\x1f\x7f]/.test(trimmed)) {
    return "Workspace file path is empty or contains invalid control characters.";
  }
  if (typeof cwd !== "string" || !cwd.trim()) {
    return "Agent workspace directory is unavailable.";
  }

  let wsRoot;
  let wsStat;
  try {
    wsStat = fs.lstatSync(cwd);
    if (wsStat.isSymbolicLink() || !wsStat.isDirectory()) {
      return "Agent workspace directory must be a non-symlink directory.";
    }
    wsRoot = fs.realpathSync(cwd);
  } catch (_) {
    return "Agent workspace directory cannot be resolved.";
  }

  const candidate =
    path.isAbsolute(trimmed) || trimmed.startsWith("/") || trimmed.startsWith("\\")
      ? path.resolve(wsRoot, trimmed)
      : path.resolve(wsRoot, trimmed);

  if (candidate === wsRoot) {
    return "Path must reference a file inside the agent workspace, not the workspace root.";
  }
  if (!candidate.startsWith(wsRoot + path.sep)) {
    return "Accessing paths outside the agent workspace sandbox is blocked.";
  }

  const rel = path.relative(wsRoot, candidate);
  if (!rel || rel === ".." || rel.startsWith(".." + path.sep) || path.isAbsolute(rel)) {
    return "Accessing paths outside the agent workspace sandbox is blocked.";
  }
  if (isProtectedWorkspaceRelPath(rel)) {
    return "Accessing protected workspace configuration or credential files is blocked.";
  }

  const segments = rel.split(path.sep).filter(Boolean);
  let cur = wsRoot;
  let deepestExisting = wsRoot;
  let leafExists = false;

  for (let i = 0; i < segments.length; i++) {
    const seg = segments[i];
    if (seg === "." || seg === "..") {
      return "Path traversal segments are blocked.";
    }
    cur = path.join(cur, seg);
    let st;
    try {
      st = fs.lstatSync(cur);
    } catch (err) {
      if (err && err.code === "ENOENT") {
        if (mustExist) {
          return "Target file does not exist inside the agent workspace.";
        }
        break;
      }
      return "Workspace path validation failed (stat error).";
    }
    if (st.isSymbolicLink()) {
      return "Accessing files through symbolic links is blocked.";
    }
    deepestExisting = cur;
    if (i === segments.length - 1) {
      leafExists = true;
      if (mustExist && !st.isFile()) {
        return "Upload target must be a regular file inside the agent workspace.";
      }
    }
  }

  let realDeepest;
  try {
    realDeepest = fs.realpathSync(deepestExisting);
  } catch (_) {
    return "Workspace path canonicalization failed.";
  }
  if (realDeepest !== wsRoot && !realDeepest.startsWith(wsRoot + path.sep)) {
    return "Resolved path escapes the agent workspace sandbox.";
  }
  if (leafExists && !realDeepest.startsWith(wsRoot + path.sep)) {
    return "Resolved file escapes the agent workspace sandbox.";
  }
  return null;
}

function validateBrowserToolArguments(name, rawArguments, cwd) {
  if (name === "browser_tabs") return null;
  if (!rawArguments || typeof rawArguments !== "object") return null;

  if (rawArguments.url !== undefined && rawArguments.url !== null) {
    if (typeof rawArguments.url !== "string" || isBlockedBrowserTargetUrl(rawArguments.url)) {
      return "Navigation to local files, reserved internal services, or cloud metadata endpoints is blocked.";
    }
  }

  if (rawArguments.paths !== undefined && rawArguments.paths !== null) {
    if (!Array.isArray(rawArguments.paths)) {
      return "Browser `paths` argument must be an array of workspace file paths.";
    }
    for (const p of rawArguments.paths) {
      const err = validateWorkspaceFilePath(p, cwd, { mustExist: name === "browser_file_upload" });
      if (err) return err;
    }
  }

  for (const key of ["path", "filename", "outputPath", "filePath"]) {
    if (rawArguments[key] !== undefined && rawArguments[key] !== null) {
      const err = validateWorkspaceFilePath(rawArguments[key], cwd, { mustExist: false });
      if (err) return err;
    }
  }

  return null;
}

function attachFrameNavigationGuard(page) {
  if (!page || typeof page.on !== "function") return;
  if (page.__krewosNavGuardAttached) return;
  page.__krewosNavGuardAttached = true;
  page.on("framenavigated", (frame) => {
    try {
      const url = frame && typeof frame.url === "function" ? String(frame.url() || "") : "";
      if (url && isBlockedBrowserTargetUrl(url)) {
        const isMain = typeof page.mainFrame === "function" && frame === page.mainFrame();
        if (isMain && typeof page.goto === "function") {
          void Promise.resolve(page.goto("about:blank")).catch(() => {});
        } else if (frame && typeof frame.goto === "function") {
          void Promise.resolve(frame.goto("about:blank")).catch(() => {});
        }
      }
    } catch (_) {}
  });
}

function withAgentLock(agentId, fn) {
  const prev = agentLocks.get(agentId) || Promise.resolve();
  const next = prev.then(fn, fn);
  agentLocks.set(
    agentId,
    next.catch(() => {})
  );
  return next;
}

function listClientWindows() {
  try {
    const out = execFileSync("xprop", ["-display", DISPLAY_NAME, "-root", "_NET_CLIENT_LIST"], {
      encoding: "utf8",
      stdio: ["ignore", "pipe", "ignore"],
    });
    const matches = out.match(/0x[0-9a-fA-F]+/g) || [];
    return matches
      .map((hex) => {
        try {
          const info = execFileSync(
            "xprop",
            ["-display", DISPLAY_NAME, "-id", hex, "_NET_WM_PID", "WM_CLASS"],
            { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] }
          );
          return { id: BigInt(hex), hex, info };
        } catch {
          return null;
        }
      })
      .filter(Boolean);
  } catch {
    return [];
  }
}

function findWindowForEntry(entry, wins) {
  const list = wins || listClientWindows();
  for (const w of list) {
    if (entry.profileDir && w.info.includes(`(${entry.profileDir})`)) return w.id;
    if (entry.proc && entry.proc.pid && w.info.includes(`_NET_WM_PID(CARDINAL) = ${entry.proc.pid}`)) {
      return w.id;
    }
  }
  return null;
}

function syncX11Stacking() {
  if (!x11) return;
  const wins = listClientWindows();
  if (!wins.length) return;
  const dpy = x11.symbols.XOpenDisplay(Buffer.from(`${DISPLAY_NAME}\0`));
  if (!dpy) return;
  try {
    const screen = x11.symbols.XDefaultScreen(dpy);
    const displayW = Math.max(320, x11.symbols.XDisplayWidth(dpy, screen) || 1920);
    const displayH = Math.max(240, x11.symbols.XDisplayHeight(dpy, screen) || 1080);
    lastDisplayW = displayW;
    lastDisplayH = displayH;

    const root = x11.symbols.XDefaultRootWindow(dpy);
    x11.symbols.XSetWindowBackground(dpy, BigInt(root), ROOT_BG_PIXEL);
    const netWmState = x11.symbols.XInternAtom(dpy, Buffer.from("_NET_WM_STATE\0"), 0);
    const netWmStateAbove = x11.symbols.XInternAtom(dpy, Buffer.from("_NET_WM_STATE_ABOVE\0"), 0);
    const netActiveWindow = x11.symbols.XInternAtom(dpy, Buffer.from("_NET_ACTIVE_WINDOW\0"), 0);
    const mask = (1n << 20n) | (1n << 19n);

    const setAbove = (winId, above) => {
      const ev = Buffer.alloc(192);
      ev.writeInt32LE(33, 0);
      ev.writeInt32LE(1, 16);
      ev.writeBigUInt64LE(BigInt(winId), 32);
      ev.writeBigUInt64LE(BigInt(netWmState), 40);
      ev.writeInt32LE(32, 48);
      ev.writeBigInt64LE(above ? 1n : 0n, 56);
      ev.writeBigUInt64LE(BigInt(netWmStateAbove), 64);
      ev.writeBigInt64LE(2n, 72);
      x11.symbols.XSendEvent(dpy, root, 0, mask, ptr(ev));
    };

    let focusedWinId = null;
    for (const [id, entry] of entries.entries()) {
      const winId = findWindowForEntry(entry, wins);
      if (!winId) continue;
      entry.windowId = winId;
      x11.symbols.XMoveResizeWindow(dpy, BigInt(winId), 0, 0, displayW, displayH);
      if (id === focusedAgentId) {
        focusedWinId = winId;
      } else {
        setAbove(winId, false);
        x11.symbols.XLowerWindow(dpy, BigInt(winId));
      }
    }

    if (focusedWinId) {
      x11.symbols.XMoveResizeWindow(dpy, BigInt(focusedWinId), 0, 0, displayW, displayH);
      setAbove(focusedWinId, true);
      const actEv = Buffer.alloc(192);
      actEv.writeInt32LE(33, 0);
      actEv.writeInt32LE(1, 16);
      actEv.writeBigUInt64LE(BigInt(focusedWinId), 32);
      actEv.writeBigUInt64LE(BigInt(netActiveWindow), 40);
      actEv.writeInt32LE(32, 48);
      actEv.writeBigInt64LE(2n, 56);
      x11.symbols.XSendEvent(dpy, root, 0, mask, ptr(actEv));
      x11.symbols.XRaiseWindow(dpy, BigInt(focusedWinId));
      x11.symbols.XSetInputFocus(dpy, BigInt(focusedWinId), 2, 0n);
    }

    x11.symbols.XSync(dpy, 0);
  } catch (_) {
  } finally {
    x11.symbols.XCloseDisplay(dpy);
  }
}

function prepareProfileDir(profileDir, downloadDir) {
  fs.mkdirSync(path.join(profileDir, "Default"), { recursive: true });
  fs.mkdirSync(downloadDir, { recursive: true, mode: 0o2770 });
  if (downloadDir !== "/workspace/downloads") {
    try {
      const st = fs.lstatSync(downloadDir);
      if (
        st.isDirectory() &&
        typeof process.getuid === "function" &&
        st.uid === process.getuid() &&
        (st.mode & 0o2777) !== 0o2770
      ) {
        fs.chmodSync(downloadDir, 0o2770);
      }
    } catch (_) {}
  }
  for (const lockName of ["SingletonLock", "SingletonCookie", "SingletonSocket"]) {
    try {
      fs.rmSync(path.join(profileDir, lockName), { force: true });
    } catch (_) {}
  }
  const prefsPath = path.join(profileDir, "Default", "Preferences");
  let prefs = {};
  try {
    if (fs.existsSync(prefsPath)) {
      prefs = JSON.parse(fs.readFileSync(prefsPath, "utf8")) || {};
    }
  } catch (_) {
    prefs = {};
  }
  prefs.browser = prefs.browser || {};
  delete prefs.browser.window_placement;
  prefs.browser.custom_chrome_frame = false;
  prefs.browser.theme = Object.assign(prefs.browser.theme || {}, {
    color_scheme: 2,
    color_scheme2: 2,
    is_grayscale: true,
  });
  prefs.extensions = prefs.extensions || {};
  prefs.extensions.theme = Object.assign(prefs.extensions.theme || {}, {
    system_theme: 0,
  });
  prefs.download = Object.assign(prefs.download || {}, {
    default_directory: downloadDir,
    prompt_for_download: false,
  });
  prefs.savefile = Object.assign(prefs.savefile || {}, {
    default_directory: downloadDir,
  });
  prefs.profile = Object.assign(prefs.profile || {}, {
    exit_type: "Normal",
    exited_cleanly: true,
  });
  prefs.exit_type = "Normal";
  prefs.exited_cleanly = true;
  fs.writeFileSync(prefsPath, JSON.stringify(prefs) + "\n", "utf8");
}

function isEntryAlive(entry) {
  return Boolean(
    entry &&
      entry.proc &&
      entry.proc.exitCode === null &&
      !entry.proc.killed &&
      entry.browser &&
      entry.browser.isConnected()
  );
}

async function stopEntry(entry) {
  if (!entry) return;
  entries.delete(entry.agentId);
  if (entry.pipeUrl) {
    globalThis.__krewosCdpPipes.delete(entry.pipeUrl);
  }
  try {
    await entry.context?.dispose();
  } catch (_) {}
  try {
    await entry.browser?.close();
  } catch (_) {}
  if (entry.proc && entry.proc.exitCode === null) {
    try {
      entry.proc.kill("SIGTERM");
    } catch (_) {}
    for (let i = 0; i < 15; i++) {
      if (entry.proc.exitCode !== null) break;
      await new Promise((r) => setTimeout(r, 50));
    }
    if (entry.proc.exitCode === null) {
      try {
        entry.proc.kill("SIGKILL");
      } catch (_) {}
    }
  }
}

async function evictLruIfNeeded(incomingAgentId) {
  while (entries.size >= MAX_INSTANCES) {
    let victim = null;
    for (const entry of entries.values()) {
      if (entry.agentId === incomingAgentId) continue;
      if (entry.agentId === focusedAgentId && entries.size > 1) continue;
      if (!victim || entry.lastUsed < victim.lastUsed) {
        victim = entry;
      }
    }
    if (!victim) {
      for (const entry of entries.values()) {
        if (entry.agentId === incomingAgentId) continue;
        if (!victim || entry.lastUsed < victim.lastUsed) {
          victim = entry;
        }
      }
    }
    if (!victim) break;
    await stopEntry(victim);
  }
}

async function dismissStartupThemeInfobar(browserContext) {
  if (!fs.existsSync(path.join(THEME_EXTENSION_DIR, "manifest.json"))) return;
  const pages = browserContext.pages();
  if (pages.length !== 1) return;
  const initialPage = pages[0];
  if (!initialPage || initialPage.url() !== "about:blank") return;

  // Chromium attaches ThemeInstalledInfoBarDelegate ("Installed theme ... Undo") to the single
  // initial startup tab when loading an unpacked theme via --load-extension. Wait briefly until
  // the infobar expands browser chrome height (~86px -> ~134px, threshold 115px), then swap the
  // startup about:blank tab for a fresh one so the per-tab infobar disappears while the theme stays active.
  const deadline = Date.now() + 1200;
  while (Date.now() < deadline) {
    try {
      const chromeH = await initialPage.evaluate(() => window.outerHeight - window.innerHeight);
      if (typeof chromeH === "number" && chromeH >= 115) break;
    } catch (_) {
      return;
    }
    await new Promise((r) => setTimeout(r, 50));
  }

  try {
    const currentPages = browserContext.pages();
    if (
      currentPages.length === 1 &&
      currentPages[0] === initialPage &&
      initialPage.url() === "about:blank"
    ) {
      await browserContext.newPage();
      await initialPage.close();
    }
  } catch (_) {}
}

async function spawnAgentEntry(agentId, profileDir, cwd, config, clientInfo, pwDeps) {
  await evictLruIfNeeded(agentId);
  prepareProfileDir(profileDir, cwd);
  const { width: displayW, height: displayH } = getDisplayDimensions();
  try {
    fs.mkdirSync(RUN_DIR, { recursive: true, mode: 0o700 });
  } catch (_) {}
  const logPath = path.join(RUN_DIR, `chromium-${agentId}.log`);
  const logFd = fs.openSync(logPath, "a", 0o600);
  const chromiumArgs = [
    `--user-data-dir=${profileDir}`,
    "--remote-debugging-pipe",
    "--disable-blink-features=AutomationControlled",
    "--force-dark-mode",
    "--enable-features=WebUIDarkMode,WebContentsForceDark",
    "--blink-settings=forceDarkModeEnabled=true",
    "--disable-gpu-rasterization",
    "--font-render-hinting=medium",
    "--disable-background-timer-throttling",
    "--disable-backgrounding-occluded-windows",
    "--disable-renderer-backgrounding",
    "--no-first-run",
    "--no-default-browser-check",
    "--hide-crash-restore-bubble",
    "--disable-session-crashed-bubble",
    "--disable-dev-shm-usage",
    "--disable-background-networking",
    "--disable-sync",
    "--password-store=basic",
    "--no-sandbox",
    "--test-type",
    "--start-maximized",
    "--window-position=0,0",
    `--window-size=${displayW},${displayH}`,
  ];
  const rawScale = Number.parseFloat(process.env.KREWOS_BROWSER_SCALE_FACTOR || "");
  if (Number.isFinite(rawScale) && rawScale > 1.0 && rawScale <= 2.0) {
    chromiumArgs.push(`--force-device-scale-factor=${rawScale.toFixed(2)}`);
  }
  if (fs.existsSync(path.join(THEME_EXTENSION_DIR, "manifest.json"))) {
    chromiumArgs.push(`--load-extension=${THEME_EXTENSION_DIR}`);
  }
  chromiumArgs.push("about:blank");

  const chromiumEnv = {};
  for (const [k, v] of Object.entries(process.env)) {
    if (!k.startsWith("KREWOS_") && typeof v === "string") {
      chromiumEnv[k] = v;
    }
  }
  chromiumEnv.DISPLAY = DISPLAY_NAME;

  const proc = spawn("chromium", chromiumArgs, {
    stdio: ["ignore", logFd, logFd, "pipe", "pipe"],
    env: chromiumEnv,
  });
  try {
    fs.closeSync(logFd);
  } catch (_) {}

  const pipeUrl = `pipe://${agentId}-${Date.now()}`;
  globalThis.__krewosCdpPipes.set(pipeUrl, {
    write: proc.stdio[3],
    read: proc.stdio[4],
  });

  const entry = {
    agentId,
    profileDir,
    pipeUrl,
    proc,
    browser: null,
    browserContext: null,
    context: null,
    windowId: null,
    lastUsed: Date.now(),
  };

  try {
    const artifactsDir = await pwDeps.computeTracesDir(config, clientInfo);
    const browser = await pwDeps.playwright.chromium.connectOverCDP(pipeUrl, {
      timeout: config.browser?.cdpTimeout || 15000,
      noDefaults: true,
      isLocal: true,
      artifactsDir,
    });
    const browserContext =
      browser.contexts()[0] ?? (await browser.newContext(config.browser?.contextOptions));
    if (typeof browserContext.on === "function") {
      browserContext.on("page", (page) => attachFrameNavigationGuard(page));
    }
    if (typeof browserContext.pages === "function") {
      for (const page of browserContext.pages()) {
        attachFrameNavigationGuard(page);
      }
    }
    await browserContext.route("**/*", async (route) => {
      if (isBlockedBrowserRequest(route.request())) {
        try {
          await route.abort("blockedbyclient");
        } catch (_) {}
        return;
      }
      try {
        await route.continue();
      } catch (_) {}
    });
    entry.browser = browser;
    entry.browserContext = browserContext;

    for (let i = 0; i < 20; i++) {
      const winId = findWindowForEntry(entry);
      if (winId) {
        entry.windowId = winId;
        break;
      }
      await new Promise((r) => setTimeout(r, 50));
    }

    await dismissStartupThemeInfobar(browserContext);

    const context = new pwDeps.Context(browserContext, {
      config,
      sessionLog: void 0,
      cwd,
      onWebMCPToolsChanged: () => {},
    });
    context._clientWorkspace = cwd;
    entry.context = context;
    entries.set(agentId, entry);
    syncX11Stacking();
    return entry;
  } catch (err) {
    await stopEntry(entry);
    throw err;
  }
}

async function resolveCall(name, rawArguments, config, clientInfo, pwDeps) {
  ensureHealthServer();
  const meta =
    rawArguments && typeof rawArguments === "object" && rawArguments._meta
      ? rawArguments._meta
      : {};
  const agentId = sanitizeAgentId(meta.agent_id);
  const profileDir = resolveProfileDir(agentId);
  const cwd =
    typeof meta.cwd === "string" && meta.cwd
      ? meta.cwd
      : agentId !== "_default"
        ? `/workspace/${agentId}`
        : "/workspace/downloads";
  const focus = Boolean(meta.focus);
  const profileOp = typeof meta.profile_op === "string" ? meta.profile_op : null;

  const argValidationErr = validateBrowserToolArguments(name, rawArguments, cwd);
  if (argValidationErr) {
    return {
      earlyResponse: {
        isError: true,
        content: [
          {
            type: "text",
            text: argValidationErr,
          },
        ],
      },
    };
  }

  return await withAgentLock(agentId, async () => {
    if (profileOp === "purge") {
      const existing = entries.get(agentId);
      if (existing) await stopEntry(existing);
      try {
        fs.rmSync(profileDir, { recursive: true, force: true });
      } catch (_) {}
      if (focusedAgentId === agentId) {
        focusedAgentId = entries.keys().next().value || null;
        syncX11Stacking();
      }
      return {
        earlyResponse: {
          content: [
            {
              type: "text",
              text: "### Result\nNo open tabs. Navigate to a URL to create one.",
            },
          ],
        },
      };
    }

    if (profileOp === "reset") {
      const existing = entries.get(agentId);
      if (existing) await stopEntry(existing);
      try {
        fs.rmSync(profileDir, { recursive: true, force: true });
      } catch (_) {}
    }

    if (focus || !focusedAgentId) {
      focusedAgentId = agentId;
    }

    let entry = entries.get(agentId);
    if (entry && !isEntryAlive(entry)) {
      await stopEntry(entry);
      entry = null;
    }

    if (!entry) {
      entry = await spawnAgentEntry(agentId, profileDir, cwd, config, clientInfo, pwDeps);
    } else {
      entry.lastUsed = Date.now();
      entry.context._clientWorkspace = cwd;
      if (focus) {
        syncX11Stacking();
      }
    }

    return { context: entry.context };
  });
}

async function shutdownAll() {
  const list = Array.from(entries.values());
  for (const entry of list) {
    await stopEntry(entry);
  }
}

process.on("SIGTERM", () => {
  void shutdownAll().finally(() => process.exit(0));
});
process.on("SIGINT", () => {
  void shutdownAll().finally(() => process.exit(0));
});

module.exports = {
  ensureHealthServer,
  resolveCall,
  shutdownAll,
  isAllowedLocalDevUrl,
  isBlockedBrowserTargetUrl,
  isBlockedBrowserRequest,
  validateWorkspaceFilePath,
  validateBrowserToolArguments,
  attachFrameNavigationGuard,
};
