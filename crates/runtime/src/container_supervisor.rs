//! Unified single-container Distroless/Hardened supervisor and embedded noVNC/CA routes.
//!
//! When `KREWOS_CONTAINER_MODE=1` is set in the container image, `krewos` natively supervises:
//! - TLS certificate provisioning in `<KREWOS_DATA_DIR>/tls` (`0700` `root:root`) and public
//!   download of the root CA at `GET /ca.crt`.
//! - Unprivileged `nginx` (`10004:10004`) terminating TLS on `:8443` and redirecting `:8080`.
//! - Unprivileged interactive `browser` stack (`10002:10002`): `Xtigervnc :99` (locked with
//!   `0600` `.Xauthority` and Unix socket `/var/lib/krewos-browser/run/vnc.sock` with `-rfbport -1`),
//!   `openbox`, and `@playwright/mcp` on `127.0.0.1:8931` (locked with an ephemeral 256-bit
//!   `x-krewos-mcp-token` header and anonymous `--remote-debugging-pipe` Chromium channels).
//! - Session-authenticated `/browser/` static assets and `/browser/websockify` RFC 6455 binary
//!   WebSocket <-> VNC Unix socket bridge (eliminating `websockify` and `python3` from the image).

use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use axum::{
    Router,
    body::Body,
    extract::Request,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
    routing::get,
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const KREWOS_CONTAINER_MODE_ENV: &str = "KREWOS_CONTAINER_MODE";
pub const KREWOS_BROWSER_ENABLED_ENV: &str = "KREWOS_BROWSER_ENABLED";
pub const KREWOS_NOVNC_WEB_DIR_ENV: &str = "KREWOS_NOVNC_WEB_DIR";
pub const KREWOS_BROWSER_VNC_SOCKET_ENV: &str = "KREWOS_BROWSER_VNC_SOCKET";
pub const KREWOS_BROWSER_VNC_TCP_ADDR_ENV: &str = "KREWOS_BROWSER_VNC_TCP_ADDR";

pub const CA_CERT_ROUTE_PATH: &str = "/ca.crt";
pub const BROWSER_ROOT_EXACT_PATH: &str = "/browser";
pub const BROWSER_INDEX_PATH: &str = "/browser/";
pub const BROWSER_WEBSOCKIFY_PATH: &str = "/browser/websockify";
pub const BROWSER_WILDCARD_PATH: &str = "/browser/*path";

pub const DEFAULT_TLS_HOSTNAME: &str = "krewos.localhost";
pub const DEFAULT_NOVNC_WEB_DIR: &str = "/usr/share/novnc";
pub const DEFAULT_BROWSER_HOME_DIR: &str = "/var/lib/krewos-browser";
pub const DEFAULT_BROWSER_PROFILES_DIR: &str = "/var/lib/krewos-browser/profiles";
pub const DEFAULT_BROWSER_RUN_DIR: &str = "/var/lib/krewos-browser/run";
pub const DEFAULT_BROWSER_VNC_SOCKET: &str = "/var/lib/krewos-browser/run/vnc.sock";
pub const DEFAULT_BROWSER_XAUTHORITY: &str = "/var/lib/krewos-browser/.Xauthority";
pub const DEFAULT_NGINX_RUNTIME_DIR: &str = "/tmp/krewos-nginx";

pub const DEFAULT_BROWSER_UID: u32 = 10_002;
pub const DEFAULT_BROWSER_GID: u32 = 10_002;
pub const DEFAULT_NGINX_UID: u32 = 10_004;
pub const DEFAULT_NGINX_GID: u32 = 10_004;

/// Clean Obsidian noVNC landing page using RFB directly (no orange sidebar) with
/// dynamic remote resize (`resizeSession = true`) and bidirectional clipboard sync.
pub const NOVNC_INDEX_HTML: &str = r##"<!DOCTYPE html>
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
      background: #06070a;
      color: #e8ebf7;
      font-family: system-ui, -apple-system, sans-serif;
      overflow: hidden;
    }
    #screen {
      width: 100vw;
      height: 100vh;
      display: flex;
      background: #06070a;
    }
  </style>
</head>
<body>
  <div id="screen"></div>
  <script type="module">
    import RFB from "./core/rfb.js";

    const screen = document.getElementById("screen");
    const proto = window.location.protocol === "https:" ? "wss" : "ws";
    const wsUrl = `${proto}://${window.location.host}/browser/websockify`;

    let rfb = null;
    let lastClipboardText = "";

    const XK_Control_L = 0xffe3;
    const MAC_KEY_MAP = {
      c: [0x0063, "KeyC"],
      x: [0x0078, "KeyX"],
      a: [0x0061, "KeyA"],
      z: [0x007a, "KeyZ"],
    };

    function pushToRemoteClipboard(text) {
      if (!rfb || typeof text !== "string" || !text) return;
      lastClipboardText = text;
      try {
        rfb.clipboardPasteFrom(text);
      } catch (_) {}
    }

    function sendCtrlKeyCombo(keysym, code) {
      if (!rfb) return;
      try {
        rfb.sendKey(XK_Control_L, "ControlLeft", true);
        rfb.sendKey(keysym, code, true);
        rfb.sendKey(keysym, code, false);
        rfb.sendKey(XK_Control_L, "ControlLeft", false);
      } catch (_) {}
    }

    function connect() {
      rfb = new RFB(screen, wsUrl, { shared: true });
      rfb.qualityLevel = 9;
      rfb.compressionLevel = 1;
      rfb.resizeSession = true;
      rfb.scaleViewport = true;
      rfb.clipViewport = false;
      rfb.background = "#06070a";
      rfb.focusOnClick = true;

      rfb.addEventListener("connect", () => {
        try {
          if (window.parent && window.parent !== window) {
            window.parent.postMessage({ type: "krewos:browser-ready" }, window.location.origin);
          }
        } catch (_) {}
      });

      rfb.addEventListener("clipboard", async (event) => {
        const text = event.detail && typeof event.detail.text === "string" ? event.detail.text : "";
        if (!text) return;
        lastClipboardText = text;
        if (navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
          try {
            await navigator.clipboard.writeText(text);
          } catch (_) {}
        }
        try {
          if (window.parent && window.parent !== window) {
            window.parent.postMessage(
              { type: "krewos:browser-clipboard", text },
              window.location.origin
            );
          }
        } catch (_) {}
      });

      rfb.addEventListener("disconnect", () => {
        rfb = null;
        window.setTimeout(connect, 1000);
      });
    }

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
          sendCtrlKeyCombo(0x0076, "KeyV");
          event.preventDefault();
        }
      },
      true
    );

    window.addEventListener(
      "keydown",
      (event) => {
        if (event.altKey || event.shiftKey) return;
        const key = (event.key || "").toLowerCase();
        if ((event.ctrlKey || event.metaKey) && (key === "j" || key === "`")) {
          event.stopImmediatePropagation();
          event.preventDefault();
          try {
            if (window.parent && window.parent !== window) {
              window.parent.postMessage(
                { type: "krewos:toggle-panel", shortcut: key },
                window.location.origin
              );
            }
          } catch (_) {}
          return;
        }
        if (!rfb) return;

        if (event.metaKey && !event.ctrlKey && Object.prototype.hasOwnProperty.call(MAC_KEY_MAP, key)) {
          event.stopImmediatePropagation();
          event.preventDefault();
          const [keysym, code] = MAC_KEY_MAP[key];
          sendCtrlKeyCombo(keysym, code);
        }
      },
      true
    );

    connect();
  </script>
</body>
</html>
"##;

/// Minimal Openbox config: maximize normal browser windows cleanly without titlebar clutter or focus stealing.
pub const OPENBOX_RC_XML: &str = r##"<?xml version="1.0" encoding="UTF-8"?>
<openbox_config xmlns="http://openbox.org/3.4/rc">
  <focus>
    <focusNew>no</focusNew>
  </focus>
  <applications>
    <application class="*">
      <maximized>true</maximized>
      <decor>no</decor>
    </application>
  </applications>
</openbox_config>
"##;

/// GTK3/GTK4 settings for the unprivileged `browser` user: prefer dark mode and clear CSD window
/// controls (`_`, `□`, `×`) so Chromium fills the VNC viewport without duplicate titlebar buttons.
pub const GTK_SETTINGS_INI: &str =
    "[Settings]\ngtk-application-prefer-dark-theme=1\ngtk-decoration-layout=:\n";

static INTERNAL_BROWSER_MCP_TOKEN: OnceLock<String> = OnceLock::new();

/// Retrieve or initialize the process-wide 256-bit internal token shared exclusively between
/// `krewos` (`uid 0`) and `@playwright/mcp` (`uid 10002`).
pub fn internal_browser_mcp_token() -> &'static str {
    INTERNAL_BROWSER_MCP_TOKEN.get_or_init(|| {
        if let Ok(explicit) = std::env::var(crate::mcp_config::KREWOS_BROWSER_MCP_TOKEN_ENV) {
            let trimmed = explicit.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        let mut bytes = [0u8; 32];
        if let Err(err) = getrandom::getrandom(&mut bytes) {
            tracing::error!(
                error = %err,
                "OS CSPRNG unavailable while generating internal browser MCP token; aborting"
            );
            std::process::abort();
        }
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    })
}

/// Returns `true` when the embedded browser stack is enabled (`KREWOS_BROWSER_ENABLED`, default `true`).
pub fn browser_enabled_from_lookup(lookup: impl Fn(&str) -> Option<String>) -> bool {
    match lookup(KREWOS_BROWSER_ENABLED_ENV) {
        Some(raw) => !matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        ),
        None => true,
    }
}

/// Returns `true` when `KREWOS_CONTAINER_MODE=1` is set.
pub fn container_mode_enabled_from_lookup(lookup: impl Fn(&str) -> Option<String>) -> bool {
    matches!(
        lookup(KREWOS_CONTAINER_MODE_ENV)
            .map(|v| v.trim().to_ascii_lowercase())
            .as_deref(),
        Some("1" | "true" | "yes" | "on")
    )
}

/// Encode a 44-byte X11 `FamilyWild` (`0xffff`) `MIT-MAGIC-COOKIE-1` `.Xauthority` entry for
/// `display_number` (e.g. `"99"`).
pub fn encode_xauthority_wild_cookie(display_number: &str, cookie: &[u8; 16]) -> Vec<u8> {
    let display_bytes = display_number.trim_start_matches(':').as_bytes();
    let name_bytes = b"MIT-MAGIC-COOKIE-1";
    let mut out =
        Vec::with_capacity(2 + 2 + 2 + display_bytes.len() + 2 + name_bytes.len() + 2 + 16);
    out.extend_from_slice(&0xffffu16.to_be_bytes()); // FamilyWild
    out.extend_from_slice(&0u16.to_be_bytes()); // empty address
    out.extend_from_slice(&(display_bytes.len() as u16).to_be_bytes());
    out.extend_from_slice(display_bytes);
    out.extend_from_slice(&(name_bytes.len() as u16).to_be_bytes());
    out.extend_from_slice(name_bytes);
    out.extend_from_slice(&16u16.to_be_bytes());
    out.extend_from_slice(cookie);
    out
}

/// Normalize a Chromium `Default/Preferences` JSON payload for dark mode, download directory,
/// and clean crash-recovery state (replacing external `jq` shell invocations).
pub fn normalize_chromium_preferences_json(
    existing_raw: Option<&str>,
    download_dir: &str,
) -> String {
    let mut obj = existing_raw
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|val| match val {
            Value::Object(map) => Some(map),
            _ => None,
        })
        .unwrap_or_default();
    let browser = obj
        .entry("browser")
        .or_insert_with(|| json!({}))
        .as_object_mut();
    if let Some(browser_obj) = browser {
        browser_obj.remove("window_placement");
        browser_obj.insert("custom_chrome_frame".into(), json!(false));
        let theme = browser_obj
            .entry("theme")
            .or_insert_with(|| json!({}))
            .as_object_mut();
        if let Some(theme_obj) = theme {
            theme_obj.insert("color_scheme".into(), json!(2));
            theme_obj.insert("color_scheme2".into(), json!(2));
            theme_obj.insert("is_grayscale".into(), json!(true));
        }
    }

    if let Some(ext_obj) = obj
        .entry("extensions")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        && let Some(theme_obj) = ext_obj
            .entry("theme")
            .or_insert_with(|| json!({}))
            .as_object_mut()
    {
        theme_obj.insert("system_theme".into(), json!(0));
    }

    if let Some(dl_obj) = obj
        .entry("download")
        .or_insert_with(|| json!({}))
        .as_object_mut()
    {
        dl_obj.insert("default_directory".into(), json!(download_dir));
        dl_obj.insert("prompt_for_download".into(), json!(false));
    }

    if let Some(sf_obj) = obj
        .entry("savefile")
        .or_insert_with(|| json!({}))
        .as_object_mut()
    {
        sf_obj.insert("default_directory".into(), json!(download_dir));
    }

    if let Some(prof_obj) = obj
        .entry("profile")
        .or_insert_with(|| json!({}))
        .as_object_mut()
    {
        prof_obj.insert("exit_type".into(), json!("Normal"));
        prof_obj.insert("exited_cleanly".into(), json!(true));
    }

    obj.insert("exit_type".into(), json!("Normal"));
    obj.insert("exited_cleanly".into(), json!(true));

    let mut serialized =
        serde_json::to_string(&Value::Object(obj)).unwrap_or_else(|_| "{}".to_string());
    serialized.push('\n');
    serialized
}

fn is_safe_tls_hostname(candidate: &str) -> bool {
    !candidate.is_empty()
        && candidate.len() <= 253
        && candidate
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        && !candidate.starts_with('-')
        && !candidate.ends_with('-')
}

/// Resolve the target host (DNS name or IP literal) for auto-generated TLS certificates from
/// `KREWOS_AUTH_ORIGIN`, falling back to `"krewos.localhost"`.
pub fn resolve_tls_hostname(auth_origin: Option<&str>) -> String {
    if let Some(origin) = auth_origin.map(str::trim).filter(|s| !s.is_empty())
        && let Ok(url) = reqwest::Url::parse(origin)
        && let Some(raw_host) = url.host_str()
    {
        let unbracketed = raw_host
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(raw_host);
        if unbracketed.parse::<std::net::IpAddr>().is_ok() || is_safe_tls_hostname(unbracketed) {
            return unbracketed.to_string();
        }
    }
    DEFAULT_TLS_HOSTNAME.to_string()
}

/// Build the OpenSSL `subjectAltName` value for `host`, always including
/// `DNS:krewos.localhost, DNS:localhost, IP:127.0.0.1` and adding `IP:<addr>` or `DNS:<host>`
/// when `host` is a distinct IP or domain.
pub fn build_tls_subject_alt_name(host: &str) -> String {
    let base = "DNS:krewos.localhost, DNS:localhost, IP:127.0.0.1";
    let trimmed = host.trim();
    if let Ok(ip) = trimmed.parse::<std::net::IpAddr>() {
        if ip == std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST) {
            base.to_string()
        } else {
            format!("IP:{ip}, {base}")
        }
    } else if is_safe_tls_hostname(trimmed) && !matches!(trimmed, "krewos.localhost" | "localhost")
    {
        format!("DNS:{trimmed}, {base}")
    } else {
        base.to_string()
    }
}

/// Read the active CA certificate (`<data_dir>/tls/ca.crt`).
pub fn resolve_ca_cert_bytes(data_dir: &Path) -> Option<Vec<u8>> {
    let generated = data_dir.join("tls").join("ca.crt");
    if let Ok(bytes) = std::fs::read(&generated)
        && !bytes.is_empty()
    {
        return Some(bytes);
    }
    None
}

/// Axum router for `/ca.crt` and `/browser/*` (merged into `app_router`).
pub fn browser_and_tls_router<S>() -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route(CA_CERT_ROUTE_PATH, get(get_ca_crt))
        .route(
            BROWSER_ROOT_EXACT_PATH,
            get(|| async { Redirect::permanent(BROWSER_INDEX_PATH) }),
        )
        .route(BROWSER_INDEX_PATH, get(get_novnc_index))
        .route(BROWSER_WEBSOCKIFY_PATH, get(get_browser_websockify))
        .route(BROWSER_WILDCARD_PATH, get(get_novnc_static))
}

async fn get_ca_crt() -> Response {
    let data_dir = crate::server_settings::app_data_dir_from_env();
    match resolve_ca_cert_bytes(&data_dir) {
        Some(bytes) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "application/x-x509-ca-cert"),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"krewos-ca.crt\"",
                ),
                (header::CACHE_CONTROL, "no-cache"),
            ],
            bytes,
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn get_novnc_index() -> impl IntoResponse {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        NOVNC_INDEX_HTML,
    )
}

fn sanitize_novnc_relative_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim_start_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let mut clean = PathBuf::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::Normal(part) => {
                let s = part.to_str()?;
                if s.starts_with('.') || s.contains('\\') {
                    return None;
                }
                clean.push(part);
            }
            _ => return None,
        }
    }
    if clean.as_os_str().is_empty() {
        None
    } else {
        Some(clean)
    }
}

fn content_type_for_path(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()) {
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("html") => "text/html; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("woff2") => "font/woff2",
        _ => "application/octet-stream",
    }
}

async fn get_novnc_static(axum::extract::Path(rel): axum::extract::Path<String>) -> Response {
    if rel == "index.html" {
        return get_novnc_index().await.into_response();
    }
    let Some(clean_rel) = sanitize_novnc_relative_path(&rel) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let root = std::env::var(KREWOS_NOVNC_WEB_DIR_ENV)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_NOVNC_WEB_DIR.to_string());
    let full_path = Path::new(&root).join(&clean_rel);
    match tokio::fs::read(&full_path).await {
        Ok(bytes) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, content_type_for_path(&clean_rel)),
                (header::CACHE_CONTROL, "public, max-age=86400"),
            ],
            bytes,
        )
            .into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Pure-Rust SHA-1 (RFC 3174) used exclusively for RFC 6455 `Sec-WebSocket-Accept` computation.
pub fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xefcd_ab89;
    let mut h2: u32 = 0x98ba_dcfe;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xc3d2_e1f0;

    let bit_len = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (i, &word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(word);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5a82_7999),
                20..=39 => (b ^ c ^ d, 0x6ed9_eba1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
                _ => (b ^ c ^ d, 0xca62_c1d6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }

        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    out
}

pub fn websocket_accept_key(sec_websocket_key: &str) -> String {
    let mut input = Vec::with_capacity(sec_websocket_key.len() + 36);
    input.extend_from_slice(sec_websocket_key.trim().as_bytes());
    input.extend_from_slice(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    BASE64_STANDARD.encode(sha1_digest(&input))
}

async fn get_browser_websockify(mut request: Request) -> Response {
    let is_upgrade = request
        .headers()
        .get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"));
    let Some(ws_key) = request
        .headers()
        .get(header::SEC_WEBSOCKET_KEY)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if !is_upgrade {
        return StatusCode::BAD_REQUEST.into_response();
    }

    let wants_binary_proto = request
        .headers()
        .get(header::SEC_WEBSOCKET_PROTOCOL)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|p| p.trim() == "binary"));

    let accept = websocket_accept_key(&ws_key);
    let on_upgrade = hyper::upgrade::on(&mut request);

    tokio::spawn(async move {
        let Ok(upgraded) = on_upgrade.await else {
            return;
        };
        let ws_io = TokioIo::new(upgraded);
        if let Some(trimmed) = std::env::var(KREWOS_BROWSER_VNC_TCP_ADDR_ENV)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            if let Ok(vnc_tcp) = tokio::net::TcpStream::connect(&trimmed).await {
                let _ = bridge_websocket_and_vnc(ws_io, vnc_tcp).await;
            }
        } else {
            #[cfg(unix)]
            {
                let sock_path = std::env::var(KREWOS_BROWSER_VNC_SOCKET_ENV)
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| DEFAULT_BROWSER_VNC_SOCKET.to_string());
                if let Ok(vnc_unix) = tokio::net::UnixStream::connect(&sock_path).await {
                    let _ = bridge_websocket_and_vnc(ws_io, vnc_unix).await;
                }
            }
            #[cfg(not(unix))]
            let _ = ws_io;
        }
    });

    let mut response = Response::builder()
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .header(header::UPGRADE, "websocket")
        .header(header::CONNECTION, "Upgrade")
        .header(header::SEC_WEBSOCKET_ACCEPT, accept)
        .body(Body::empty())
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());

    if wants_binary_proto {
        response.headers_mut().insert(
            header::SEC_WEBSOCKET_PROTOCOL,
            HeaderValue::from_static("binary"),
        );
    }
    response
}

const MAX_VNC_CLIENT_FRAME_BYTES: u64 = 256 * 1024;
const WS_RELAY_CHUNK_BYTES: usize = 8 * 1024;

/// Bidirectional RFC 6455 binary WebSocket <-> raw VNC stream relay.
pub async fn bridge_websocket_and_vnc<W, V>(ws_stream: W, vnc_stream: V) -> std::io::Result<()>
where
    W: AsyncRead + AsyncWrite + Unpin,
    V: AsyncRead + AsyncWrite + Unpin,
{
    let (mut ws_read, mut ws_write) = tokio::io::split(ws_stream);
    let (mut vnc_read, mut vnc_write) = tokio::io::split(vnc_stream);

    let mut vnc_buf = vec![0u8; 32 * 1024];
    let mut header_buf = [0u8; 2];
    let mut relay_chunk = [0u8; WS_RELAY_CHUNK_BYTES];

    loop {
        tokio::select! {
            read_res = vnc_read.read(&mut vnc_buf) => {
                let n = read_res?;
                if n == 0 {
                    let _ = write_ws_frame(&mut ws_write, 0x8, &[]).await;
                    break;
                }
                write_ws_frame(&mut ws_write, 0x2, &vnc_buf[..n]).await?;
            }
            hdr_res = ws_read.read_exact(&mut header_buf) => {
                if hdr_res.is_err() {
                    break;
                }
                let fin = (header_buf[0] & 0x80) != 0;
                let rsv = header_buf[0] & 0x70;
                let opcode = header_buf[0] & 0x0f;
                let masked = (header_buf[1] & 0x80) != 0;
                if rsv != 0 || !masked {
                    let _ = write_ws_frame(&mut ws_write, 0x8, &1002u16.to_be_bytes()).await;
                    break;
                }

                let len_code = header_buf[1] & 0x7f;
                let raw_len: u64 = if len_code < 126 {
                    len_code as u64
                } else if len_code == 126 {
                    let mut ext = [0u8; 2];
                    ws_read.read_exact(&mut ext).await?;
                    u16::from_be_bytes(ext) as u64
                } else {
                    let mut ext = [0u8; 8];
                    ws_read.read_exact(&mut ext).await?;
                    let parsed = u64::from_be_bytes(ext);
                    if (parsed >> 63) != 0 {
                        let _ = write_ws_frame(&mut ws_write, 0x8, &1002u16.to_be_bytes()).await;
                        break;
                    }
                    parsed
                };

                if opcode >= 0x8 {
                    if !fin || raw_len > 125 {
                        let _ = write_ws_frame(&mut ws_write, 0x8, &1002u16.to_be_bytes()).await;
                        break;
                    }
                    let mut mask = [0u8; 4];
                    ws_read.read_exact(&mut mask).await?;
                    let ctrl_len = raw_len as usize;
                    let mut ctrl_buf = [0u8; 125];
                    if ctrl_len > 0 {
                        ws_read.read_exact(&mut ctrl_buf[..ctrl_len]).await?;
                        for (i, byte) in ctrl_buf[..ctrl_len].iter_mut().enumerate() {
                            *byte ^= mask[i & 3];
                        }
                    }
                    match opcode {
                        0x8 => {
                            let _ = write_ws_frame(&mut ws_write, 0x8, &[]).await;
                            break;
                        }
                        0x9 => {
                            write_ws_frame(&mut ws_write, 0xA, &ctrl_buf[..ctrl_len]).await?;
                        }
                        0xA => {}
                        _ => {
                            let _ = write_ws_frame(&mut ws_write, 0x8, &1002u16.to_be_bytes()).await;
                            break;
                        }
                    }
                } else if matches!(opcode, 0x0..=0x2) {
                    if raw_len > MAX_VNC_CLIENT_FRAME_BYTES {
                        let _ = write_ws_frame(&mut ws_write, 0x8, &1009u16.to_be_bytes()).await;
                        break;
                    }
                    let mut mask = [0u8; 4];
                    ws_read.read_exact(&mut mask).await?;
                    let mut remaining = raw_len as usize;
                    let mut mask_offset = 0usize;
                    while remaining > 0 {
                        let step = remaining.min(WS_RELAY_CHUNK_BYTES);
                        ws_read.read_exact(&mut relay_chunk[..step]).await?;
                        for (i, byte) in relay_chunk[..step].iter_mut().enumerate() {
                            *byte ^= mask[(mask_offset + i) & 3];
                        }
                        vnc_write.write_all(&relay_chunk[..step]).await?;
                        mask_offset = mask_offset.wrapping_add(step);
                        remaining -= step;
                    }
                    if raw_len > 0 {
                        vnc_write.flush().await?;
                    }
                } else {
                    let _ = write_ws_frame(&mut ws_write, 0x8, &1002u16.to_be_bytes()).await;
                    break;
                }
            }
        }
    }
    Ok(())
}

async fn write_ws_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    opcode: u8,
    payload: &[u8],
) -> std::io::Result<()> {
    let first = 0x80 | (opcode & 0x0f);
    let len = payload.len();
    if len < 126 {
        writer.write_all(&[first, len as u8]).await?;
    } else if len <= u16::MAX as usize {
        let ext = (len as u16).to_be_bytes();
        writer.write_all(&[first, 126, ext[0], ext[1]]).await?;
    } else {
        let ext = (len as u64).to_be_bytes();
        let mut hdr = [0u8; 10];
        hdr[0] = first;
        hdr[1] = 127;
        hdr[2..10].copy_from_slice(&ext);
        writer.write_all(&hdr).await?;
    }
    if !payload.is_empty() {
        writer.write_all(payload).await?;
    }
    writer.flush().await
}

/// Handle to the in-container supervised processes (`nginx` and the `browser` stack).
pub struct ContainerSupervisorHandle {
    #[cfg(unix)]
    shutdown_tx: Option<tokio::sync::watch::Sender<bool>>,
    #[cfg(unix)]
    nginx_started: bool,
}

impl ContainerSupervisorHandle {
    pub fn noop() -> Self {
        Self {
            #[cfg(unix)]
            shutdown_tx: None,
            #[cfg(unix)]
            nginx_started: false,
        }
    }

    /// Start the unprivileged in-container `nginx` TLS reverse proxy once the runtime HTTP
    /// listener is bound, avoiding a startup `502 Bad Gateway` window during restarts.
    pub fn start_nginx(&mut self) -> Result<(), String> {
        #[cfg(unix)]
        {
            if self.nginx_started {
                return Ok(());
            }
            let Some(shutdown_tx) = self.shutdown_tx.as_ref() else {
                return Ok(());
            };
            unix_supervisor::spawn_and_supervise_nginx(shutdown_tx.clone())?;
            self.nginx_started = true;
        }
        Ok(())
    }

    pub fn shutdown(&mut self) {
        #[cfg(unix)]
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(true);
        }
    }
}

impl Drop for ContainerSupervisorHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Start the in-container Distroless supervisor when `KREWOS_CONTAINER_MODE=1`.
pub async fn start_container_supervisor_if_enabled() -> Result<ContainerSupervisorHandle, String> {
    let lookup = |key: &str| std::env::var(key).ok();
    if !container_mode_enabled_from_lookup(lookup) {
        return Ok(ContainerSupervisorHandle::noop());
    }
    #[cfg(unix)]
    {
        unix_supervisor::start_unix_container_supervisor().await
    }
    #[cfg(not(unix))]
    {
        Ok(ContainerSupervisorHandle::noop())
    }
}

#[cfg(unix)]
mod unix_supervisor {
    use super::*;
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    use std::time::Duration;

    fn run_as_uid_gid(
        uid: u32,
        gid: u32,
        script: &str,
        args: &[&str],
        stdin_bytes: Option<&[u8]>,
    ) -> Result<(), String> {
        let mut cmd = std::process::Command::new("/bin/bash");
        cmd.arg("-c")
            .arg(script)
            .arg("_")
            .args(args)
            .env_clear()
            .env(
                "PATH",
                "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
            )
            .current_dir("/")
            .uid(uid)
            .gid(gid)
            .stdin(if stdin_bytes.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn helper as {uid}:{gid}: {e}"))?;
        if let Some(bytes) = stdin_bytes
            && let Some(mut stdin) = child.stdin.take()
        {
            stdin
                .write_all(bytes)
                .map_err(|e| format!("failed to write stdin to helper {uid}:{gid}: {e}"))?;
        }
        let output = child
            .wait_with_output()
            .map_err(|e| format!("failed waiting for helper {uid}:{gid}: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "helper as {uid}:{gid} failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(())
    }

    fn ensure_dir_owner_mode(path: &Path, uid: u32, gid: u32, mode: u32) -> Result<(), String> {
        if uid == 0 && gid == 0 {
            std::fs::create_dir_all(path)
                .map_err(|e| format!("failed to create directory {}: {e}", path.display()))?;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
                .map_err(|e| format!("failed to chmod {:o} {}: {e}", mode, path.display()))?;
            return Ok(());
        }
        let path_str = path.to_string_lossy();
        let mode_str = format!("{mode:o}");
        run_as_uid_gid(
            uid,
            gid,
            r#"mkdir -p -- "$1" && chmod "$2" -- "$1""#,
            &[&path_str, &mode_str],
            None,
        )
        .map_err(|e| {
            format!(
                "failed to provision dir {} ({:o}): {e}",
                path.display(),
                mode
            )
        })
    }

    fn write_file_owner_mode(
        path: &Path,
        contents: &[u8],
        uid: u32,
        gid: u32,
        mode: u32,
    ) -> Result<(), String> {
        if uid == 0 && gid == 0 {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
            }
            std::fs::write(path, contents)
                .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
                .map_err(|e| format!("failed to chmod {:o} {}: {e}", mode, path.display()))?;
            return Ok(());
        }
        let path_str = path.to_string_lossy();
        let mode_str = format!("{mode:o}");
        run_as_uid_gid(
            uid,
            gid,
            r#"mkdir -p -- "$(dirname "$1")" && cat > "$1" && chmod "$2" -- "$1""#,
            &[&path_str, &mode_str],
            Some(contents),
        )
        .map_err(|e| format!("failed to write file {} ({:o}): {e}", path.display(), mode))
    }

    fn provision_tls_certificates(data_dir: &Path, nginx_tls_dir: &Path) -> Result<(), String> {
        let hostname = resolve_tls_hostname(std::env::var("KREWOS_AUTH_ORIGIN").ok().as_deref());
        let tls_dir = data_dir.join("tls");
        ensure_dir_owner_mode(&tls_dir, 0, 0, 0o700)?;
        ensure_tls_certificates(&tls_dir, &hostname)?;

        let fullchain = tls_dir.join("fullchain.pem");
        let server_key = tls_dir.join("server.key");
        let chain_bytes = std::fs::read(&fullchain)
            .map_err(|e| format!("failed to read {}: {e}", fullchain.display()))?;
        let key_bytes = std::fs::read(&server_key)
            .map_err(|e| format!("failed to read {}: {e}", server_key.display()))?;

        write_file_owner_mode(
            &nginx_tls_dir.join("fullchain.pem"),
            &chain_bytes,
            DEFAULT_NGINX_UID,
            DEFAULT_NGINX_GID,
            0o600,
        )?;
        write_file_owner_mode(
            &nginx_tls_dir.join("server.key"),
            &key_bytes,
            DEFAULT_NGINX_UID,
            DEFAULT_NGINX_GID,
            0o600,
        )?;
        Ok(())
    }

    pub(super) fn ensure_tls_certificates(tls_dir: &Path, hostname: &str) -> Result<(), String> {
        let ca_key = tls_dir.join("ca.key");
        let ca_crt = tls_dir.join("ca.crt");
        let server_key = tls_dir.join("server.key");
        let server_crt = tls_dir.join("server.crt");
        let fullchain = tls_dir.join("fullchain.pem");
        let san_file = tls_dir.join("san.txt");
        let expected_san = build_tls_subject_alt_name(hostname);

        if !ca_key.is_file() || !ca_crt.is_file() {
            let _ = std::fs::remove_file(&ca_key);
            let _ = std::fs::remove_file(&ca_crt);
            let _ = std::fs::remove_file(&san_file);
            run_openssl(&["genrsa", "-out", &ca_key.to_string_lossy(), "4096"])?;
            run_openssl(&[
                "req",
                "-x509",
                "-new",
                "-nodes",
                "-key",
                &ca_key.to_string_lossy(),
                "-sha256",
                "-days",
                "3650",
                "-out",
                &ca_crt.to_string_lossy(),
                "-subj",
                "/CN=KrewOS Proxy CA/O=KrewOS",
            ])?;
            let _ = std::fs::set_permissions(&ca_key, std::fs::Permissions::from_mode(0o600));
            let _ = std::fs::set_permissions(&ca_crt, std::fs::Permissions::from_mode(0o644));
        }

        let current_san = std::fs::read_to_string(&san_file).unwrap_or_default();
        if !fullchain.is_file()
            || !server_key.is_file()
            || !server_crt.is_file()
            || current_san.trim() != expected_san
        {
            issue_tls_server_cert(tls_dir, hostname, &expected_san)?;
        }
        Ok(())
    }

    fn issue_tls_server_cert(
        tls_dir: &Path,
        hostname: &str,
        expected_san: &str,
    ) -> Result<(), String> {
        let ca_key = tls_dir.join("ca.key");
        let ca_crt = tls_dir.join("ca.crt");
        let server_key = tls_dir.join("server.key");
        let server_crt = tls_dir.join("server.crt");
        let csr = tls_dir.join("server.csr");
        let ext = tls_dir.join("server.ext");
        let fullchain = tls_dir.join("fullchain.pem");
        let san_file = tls_dir.join("san.txt");

        let _ = std::fs::remove_file(&server_key);
        let _ = std::fs::remove_file(&server_crt);
        let _ = std::fs::remove_file(&csr);
        let _ = std::fs::remove_file(&ext);
        let _ = std::fs::remove_file(&fullchain);

        run_openssl(&["genrsa", "-out", &server_key.to_string_lossy(), "2048"])?;
        run_openssl(&[
            "req",
            "-new",
            "-key",
            &server_key.to_string_lossy(),
            "-out",
            &csr.to_string_lossy(),
            "-subj",
            &format!("/CN={hostname}/O=KrewOS"),
        ])?;

        let ext_contents = format!(
            "basicConstraints = critical, CA:FALSE\n\
             subjectAltName = {expected_san}\n\
             extendedKeyUsage = serverAuth\n\
             subjectKeyIdentifier = hash\n\
             authorityKeyIdentifier = keyid,issuer\n"
        );
        write_file_owner_mode(&ext, ext_contents.as_bytes(), 0, 0, 0o600)?;

        let mut serial_bytes = [0u8; 16];
        let _ = getrandom::getrandom(&mut serial_bytes);
        serial_bytes[0] &= 0x7f;
        serial_bytes[0] |= 0x01;
        let serial_hex: String = serial_bytes.iter().map(|b| format!("{b:02x}")).collect();

        run_openssl(&[
            "x509",
            "-req",
            "-in",
            &csr.to_string_lossy(),
            "-CA",
            &ca_crt.to_string_lossy(),
            "-CAkey",
            &ca_key.to_string_lossy(),
            "-set_serial",
            &format!("0x{serial_hex}"),
            "-out",
            &server_crt.to_string_lossy(),
            "-days",
            "825",
            "-sha256",
            "-extfile",
            &ext.to_string_lossy(),
        ])?;

        let _ = std::fs::remove_file(&csr);
        let _ = std::fs::remove_file(&ext);

        let mut chain = std::fs::read(&server_crt)
            .map_err(|e| format!("failed to read {}: {e}", server_crt.display()))?;
        let ca = std::fs::read(&ca_crt)
            .map_err(|e| format!("failed to read {}: {e}", ca_crt.display()))?;
        chain.extend_from_slice(&ca);

        write_file_owner_mode(&fullchain, &chain, 0, 0, 0o644)?;
        write_file_owner_mode(&san_file, expected_san.as_bytes(), 0, 0, 0o600)?;
        let _ = std::fs::set_permissions(&server_key, std::fs::Permissions::from_mode(0o600));
        let _ = std::fs::set_permissions(&server_crt, std::fs::Permissions::from_mode(0o644));
        Ok(())
    }

    fn run_openssl(args: &[&str]) -> Result<(), String> {
        let output = std::process::Command::new("openssl")
            .args(args)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("failed to execute openssl: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "openssl {:?} failed: {}",
                args,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(())
    }

    fn prepare_browser_filesystem(xauth_cookie: &[u8; 16]) -> Result<(), String> {
        let browser_home = Path::new(DEFAULT_BROWSER_HOME_DIR);
        let profiles_dir = Path::new(DEFAULT_BROWSER_PROFILES_DIR);
        let run_dir = Path::new(DEFAULT_BROWSER_RUN_DIR);
        let vnc_dir = browser_home.join(".vnc");
        let openbox_dir = browser_home.join(".config/openbox");
        let gtk3_dir = browser_home.join(".config/gtk-3.0");
        let gtk4_dir = browser_home.join(".config/gtk-4.0");
        let mcp_out_dir = Path::new("/tmp/playwright-mcp-output/traces");
        let workspace_dir = Path::new("/workspace");
        let downloads_dir = Path::new("/workspace/downloads");
        let x11_unix = Path::new("/tmp/.X11-unix");

        ensure_dir_owner_mode(
            browser_home,
            DEFAULT_BROWSER_UID,
            DEFAULT_BROWSER_GID,
            0o750,
        )?;
        ensure_dir_owner_mode(
            profiles_dir,
            DEFAULT_BROWSER_UID,
            DEFAULT_BROWSER_GID,
            0o700,
        )?;
        ensure_dir_owner_mode(run_dir, DEFAULT_BROWSER_UID, DEFAULT_BROWSER_GID, 0o770)?;
        ensure_dir_owner_mode(&vnc_dir, DEFAULT_BROWSER_UID, DEFAULT_BROWSER_GID, 0o700)?;
        ensure_dir_owner_mode(
            &openbox_dir,
            DEFAULT_BROWSER_UID,
            DEFAULT_BROWSER_GID,
            0o700,
        )?;
        ensure_dir_owner_mode(&gtk3_dir, DEFAULT_BROWSER_UID, DEFAULT_BROWSER_GID, 0o700)?;
        ensure_dir_owner_mode(&gtk4_dir, DEFAULT_BROWSER_UID, DEFAULT_BROWSER_GID, 0o700)?;
        ensure_dir_owner_mode(
            Path::new("/tmp/playwright-mcp-output"),
            DEFAULT_BROWSER_UID,
            DEFAULT_BROWSER_GID,
            0o700,
        )?;
        ensure_dir_owner_mode(mcp_out_dir, DEFAULT_BROWSER_UID, DEFAULT_BROWSER_GID, 0o700)?;
        ensure_dir_owner_mode(workspace_dir, 0, DEFAULT_BROWSER_GID, 0o1775)?;
        ensure_dir_owner_mode(
            downloads_dir,
            DEFAULT_BROWSER_UID,
            DEFAULT_BROWSER_GID,
            0o755,
        )?;
        ensure_dir_owner_mode(x11_unix, 0, 0, 0o1777)?;

        let _ = run_as_uid_gid(
            DEFAULT_BROWSER_UID,
            DEFAULT_BROWSER_GID,
            r#"rm -rf -- /tmp/.X99-lock /tmp/.X11-unix/X99 "$1/profile" "$2" "$3"/SingletonLock "$3"/*/SingletonLock "$3"/*/SingletonCookie "$3"/*/SingletonSocket 2>/dev/null || true"#,
            &[
                DEFAULT_BROWSER_HOME_DIR,
                DEFAULT_BROWSER_VNC_SOCKET,
                DEFAULT_BROWSER_PROFILES_DIR,
            ],
            None,
        );

        let xauth_bytes = encode_xauthority_wild_cookie("99", xauth_cookie);
        write_file_owner_mode(
            Path::new(DEFAULT_BROWSER_XAUTHORITY),
            &xauth_bytes,
            DEFAULT_BROWSER_UID,
            DEFAULT_BROWSER_GID,
            0o600,
        )?;
        write_file_owner_mode(
            &openbox_dir.join("rc.xml"),
            OPENBOX_RC_XML.as_bytes(),
            DEFAULT_BROWSER_UID,
            DEFAULT_BROWSER_GID,
            0o600,
        )?;
        write_file_owner_mode(
            &gtk3_dir.join("settings.ini"),
            GTK_SETTINGS_INI.as_bytes(),
            DEFAULT_BROWSER_UID,
            DEFAULT_BROWSER_GID,
            0o600,
        )?;
        write_file_owner_mode(
            &gtk4_dir.join("settings.ini"),
            GTK_SETTINGS_INI.as_bytes(),
            DEFAULT_BROWSER_UID,
            DEFAULT_BROWSER_GID,
            0o600,
        )?;
        Ok(())
    }

    fn spawn_as_user(
        program: &str,
        args: &[&str],
        uid: u32,
        gid: u32,
        env_vars: &[(&str, &str)],
    ) -> Result<tokio::process::Child, String> {
        let mut cmd = tokio::process::Command::new("/usr/bin/setpriv");
        cmd.arg(format!("--reuid={uid}"))
            .arg(format!("--regid={gid}"))
            .arg("--clear-groups")
            .arg("--no-new-privs")
            .arg("--")
            .arg(program)
            .args(args)
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for (k, v) in env_vars {
            cmd.env(k, v);
        }
        for passthrough in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "NO_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "no_proxy",
            "all_proxy",
            "SSL_CERT_FILE",
            "SSL_CERT_DIR",
            "CURL_CA_BUNDLE",
            "KREWOS_BROWSER_MAX_INSTANCES",
        ] {
            if let Ok(val) = std::env::var(passthrough)
                && !val.trim().is_empty()
            {
                cmd.env(passthrough, val);
            }
        }
        cmd.spawn()
            .map_err(|e| format!("failed to spawn {program}: {e}"))
    }

    pub async fn start_unix_container_supervisor() -> Result<ContainerSupervisorHandle, String> {
        let data_dir = crate::server_settings::app_data_dir_from_env();
        ensure_dir_owner_mode(&data_dir, 0, 0, 0o700)?;

        let nginx_dir = Path::new(DEFAULT_NGINX_RUNTIME_DIR);
        let nginx_tls_dir = nginx_dir.join("tls");
        ensure_dir_owner_mode(nginx_dir, DEFAULT_NGINX_UID, DEFAULT_NGINX_GID, 0o700)?;
        ensure_dir_owner_mode(&nginx_tls_dir, DEFAULT_NGINX_UID, DEFAULT_NGINX_GID, 0o700)?;
        for sub in [
            "client_body",
            "body",
            "proxy",
            "fastcgi",
            "uwsgi",
            "scgi",
            "logs",
        ] {
            ensure_dir_owner_mode(
                &nginx_dir.join(sub),
                DEFAULT_NGINX_UID,
                DEFAULT_NGINX_GID,
                0o700,
            )?;
        }

        provision_tls_certificates(&data_dir, &nginx_tls_dir)?;

        let token = internal_browser_mcp_token().to_string();
        let browser_enabled = browser_enabled_from_lookup(|k| std::env::var(k).ok());
        let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(false);

        if browser_enabled {
            let mut xauth_cookie = [0u8; 16];
            let _ = getrandom::getrandom(&mut xauth_cookie);
            prepare_browser_filesystem(&xauth_cookie)?;

            let (mut xvnc, mut openbox, mut mcp) = spawn_browser_stack(&token).await?;

            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        changed = shutdown_rx.changed() => {
                            if changed.is_err() || *shutdown_rx.borrow() {
                                terminate_browser_children(&mut xvnc, &mut openbox, &mut mcp).await;
                                break;
                            }
                        }
                        _ = xvnc.wait() => {
                            if *shutdown_rx.borrow() {
                                break;
                            }
                            tracing::warn!("Xtigervnc exited unexpectedly; restarting browser stack");
                            terminate_browser_children(&mut xvnc, &mut openbox, &mut mcp).await;
                            tokio::time::sleep(Duration::from_millis(500)).await;
                            let _ = prepare_browser_filesystem(&xauth_cookie);
                            if let Ok((nx, no, nm)) = spawn_browser_stack(&token).await {
                                xvnc = nx;
                                openbox = no;
                                mcp = nm;
                            }
                        }
                        _ = mcp.wait() => {
                            if *shutdown_rx.borrow() {
                                break;
                            }
                            tracing::warn!("@playwright/mcp exited unexpectedly; restarting browser stack");
                            terminate_browser_children(&mut xvnc, &mut openbox, &mut mcp).await;
                            tokio::time::sleep(Duration::from_millis(500)).await;
                            let _ = prepare_browser_filesystem(&xauth_cookie);
                            if let Ok((nx, no, nm)) = spawn_browser_stack(&token).await {
                                xvnc = nx;
                                openbox = no;
                                mcp = nm;
                            }
                        }
                    }
                }
            });
        }

        Ok(ContainerSupervisorHandle {
            shutdown_tx: Some(shutdown_tx),
            nginx_started: false,
        })
    }

    pub(super) fn spawn_and_supervise_nginx(
        shutdown_tx: tokio::sync::watch::Sender<bool>,
    ) -> Result<(), String> {
        let mut nginx_child = spawn_as_user(
            "/usr/sbin/nginx",
            &["-g", "daemon off;", "-c", "/etc/nginx/nginx.conf"],
            DEFAULT_NGINX_UID,
            DEFAULT_NGINX_GID,
            &[
                ("PATH", "/usr/local/bin:/usr/bin:/bin"),
                ("HOME", DEFAULT_NGINX_RUNTIME_DIR),
                ("LANG", "C.UTF-8"),
            ],
        )?;
        let mut shutdown_rx = shutdown_tx.subscribe();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            let _ = nginx_child.kill().await;
                            break;
                        }
                    }
                    status = nginx_child.wait() => {
                        if *shutdown_rx.borrow() {
                            break;
                        }
                        tracing::error!(?status, "nginx exited inside container; initiating shutdown");
                        let _ = shutdown_tx.send(true);
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        std::process::exit(1);
                    }
                }
            }
        });
        Ok(())
    }

    async fn spawn_browser_stack(
        mcp_token: &str,
    ) -> Result<
        (
            tokio::process::Child,
            tokio::process::Child,
            tokio::process::Child,
        ),
        String,
    > {
        let base_env = [
            ("PATH", "/usr/local/bin:/usr/bin:/bin"),
            ("HOME", DEFAULT_BROWSER_HOME_DIR),
            ("DISPLAY", ":99"),
            ("XAUTHORITY", DEFAULT_BROWSER_XAUTHORITY),
            ("LANG", "C.UTF-8"),
            ("GTK_THEME", "Adwaita:dark"),
            ("PLAYWRIGHT_MCP_ALLOWED_HOSTS", "*"),
            ("PLAYWRIGHT_MCP_OUTPUT_DIR", "/tmp/playwright-mcp-output"),
            (crate::mcp_config::KREWOS_BROWSER_MCP_TOKEN_ENV, mcp_token),
        ];

        let xvnc = spawn_as_user(
            "/usr/bin/Xtigervnc",
            &[
                ":99",
                "-desktop",
                "KrewOS Browser",
                "-geometry",
                "1920x1080",
                "-depth",
                "24",
                "-FrameRate",
                "60",
                "-rfbunixpath",
                DEFAULT_BROWSER_VNC_SOCKET,
                "-rfbport",
                "-1",
                "-SecurityTypes",
                "None",
                "-AlwaysShared",
                "-AcceptSetDesktopSize=1",
                "-AcceptCutText=1",
                "-SendCutText=1",
                "-auth",
                DEFAULT_BROWSER_XAUTHORITY,
            ],
            DEFAULT_BROWSER_UID,
            DEFAULT_BROWSER_GID,
            &base_env,
        )?;

        for _ in 0..50 {
            if Path::new("/tmp/.X11-unix/X99").exists()
                && Path::new(DEFAULT_BROWSER_VNC_SOCKET).exists()
            {
                let _ = run_as_uid_gid(
                    DEFAULT_BROWSER_UID,
                    DEFAULT_BROWSER_GID,
                    r#"chmod 0660 -- "$1""#,
                    &[DEFAULT_BROWSER_VNC_SOCKET],
                    None,
                );
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        let openbox = spawn_as_user(
            "/usr/bin/openbox",
            &[
                "--config-file",
                "/var/lib/krewos-browser/.config/openbox/rc.xml",
            ],
            DEFAULT_BROWSER_UID,
            DEFAULT_BROWSER_GID,
            &base_env,
        )?;

        let mcp = spawn_as_user(
            "/usr/local/bin/bun",
            &[
                "/opt/playwright-mcp/node_modules/@playwright/mcp/cli.js",
                "--cdp-endpoint",
                "http://127.0.0.1:9222",
                "--host",
                "127.0.0.1",
                "--port",
                "8931",
                "--allowed-hosts",
                "*",
                "--output-dir",
                "/tmp/playwright-mcp-output",
                "--output-max-size",
                "10485760",
                "--file-paths",
                "absolute",
            ],
            DEFAULT_BROWSER_UID,
            DEFAULT_BROWSER_GID,
            &base_env,
        )?;

        for _ in 0..100 {
            if tokio::net::TcpStream::connect("127.0.0.1:8931")
                .await
                .is_ok()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        Ok((xvnc, openbox, mcp))
    }

    async fn terminate_browser_children(
        xvnc: &mut tokio::process::Child,
        openbox: &mut tokio::process::Child,
        mcp: &mut tokio::process::Child,
    ) {
        let _ = mcp.kill().await;
        let _ = openbox.kill().await;
        let _ = xvnc.kill().await;
        if let Ok(entries) = std::fs::read_dir("/proc") {
            for entry in entries.flatten() {
                let status_path = entry.path().join("status");
                let Ok(status) = std::fs::read_to_string(&status_path) else {
                    continue;
                };
                let is_browser_uid = status.lines().any(|line| {
                    line.strip_prefix("Uid:")
                        .and_then(|rest| rest.split_whitespace().next())
                        .and_then(|u| u.parse::<u32>().ok())
                        == Some(DEFAULT_BROWSER_UID)
                });
                if is_browser_uid
                    && let Some(pid) = entry
                        .file_name()
                        .to_str()
                        .and_then(|s| s.parse::<i32>().ok())
                {
                    let _ = nix::sys::signal::kill(
                        nix::unistd::Pid::from_raw(pid),
                        nix::sys::signal::Signal::SIGKILL,
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xauthority_wild_cookie_encodes_valid_mit_magic_cookie_record() {
        let cookie = [
            0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x10, 0x32, 0x54, 0x76, 0x98, 0xba,
            0xdc, 0xfe,
        ];
        let encoded = encode_xauthority_wild_cookie(":99", &cookie);
        assert_eq!(encoded.len(), 46);
        assert_eq!(&encoded[0..2], &[0xff, 0xff]); // FamilyWild
        assert_eq!(&encoded[2..4], &[0x00, 0x00]); // address len = 0
        assert_eq!(&encoded[4..6], &[0x00, 0x02]); // display len = 2
        assert_eq!(&encoded[6..8], b"99");
        assert_eq!(&encoded[8..10], &[0x00, 18]); // "MIT-MAGIC-COOKIE-1"
        assert_eq!(&encoded[10..28], b"MIT-MAGIC-COOKIE-1");
        assert_eq!(&encoded[28..30], &[0x00, 16]);
        assert_eq!(&encoded[30..46], &cookie);
    }

    #[test]
    fn normalize_chromium_preferences_enforces_dark_mode_and_download_dir() {
        let input = r#"{
            "browser": {
                "window_placement": { "top": 10 },
                "custom_flag": true
            },
            "profile": {
                "exit_type": "Crashed",
                "exited_cleanly": false
            }
        }"#;
        let out = normalize_chromium_preferences_json(Some(input), "/workspace/downloads");
        let parsed: Value = serde_json::from_str(&out).expect("valid JSON");
        assert!(parsed["browser"]["window_placement"].is_null());
        assert_eq!(parsed["browser"]["custom_flag"], json!(true));
        assert_eq!(parsed["browser"]["theme"]["color_scheme"], json!(2));
        assert_eq!(parsed["browser"]["theme"]["color_scheme2"], json!(2));
        assert_eq!(parsed["browser"]["theme"]["is_grayscale"], json!(true));
        assert_eq!(parsed["browser"]["custom_chrome_frame"], json!(false));
        assert_eq!(parsed["extensions"]["theme"]["system_theme"], json!(0));
        assert_eq!(
            parsed["download"]["default_directory"],
            json!("/workspace/downloads")
        );
        assert_eq!(parsed["download"]["prompt_for_download"], json!(false));
        assert_eq!(
            parsed["savefile"]["default_directory"],
            json!("/workspace/downloads")
        );
        assert_eq!(parsed["profile"]["exit_type"], json!("Normal"));
        assert_eq!(parsed["profile"]["exited_cleanly"], json!(true));
        assert_eq!(parsed["exit_type"], json!("Normal"));
        assert_eq!(parsed["exited_cleanly"], json!(true));
    }

    #[test]
    fn gtk_settings_and_novnc_hide_window_controls_and_forward_panel_shortcut() {
        assert!(
            GTK_SETTINGS_INI.contains("gtk-decoration-layout=:")
                && GTK_SETTINGS_INI.contains("gtk-application-prefer-dark-theme=1"),
            "GTK settings must disable Linux CSD window controls while keeping dark theme"
        );
        assert!(
            NOVNC_INDEX_HTML.contains("krewos:toggle-panel")
                && NOVNC_INDEX_HTML.contains("key === \"j\"")
                && NOVNC_INDEX_HTML.contains("key === \"`\"")
                && NOVNC_INDEX_HTML.contains("#06070a"),
            "noVNC landing page must use --bg-canvas (#06070a) and forward Ctrl+J / Cmd+J and Ctrl+` / Cmd+` to the parent shell"
        );
    }

    #[test]
    fn resolve_tls_hostname_and_san_support_krewos_localhost_domains_and_ips() {
        assert_eq!(
            resolve_tls_hostname(Some("https://observatory.example.com:8443")),
            "observatory.example.com"
        );
        assert_eq!(
            resolve_tls_hostname(Some("https://192.168.1.50:8443")),
            "192.168.1.50"
        );
        assert_eq!(resolve_tls_hostname(Some("https://[::1]:8443")), "::1");
        assert_eq!(resolve_tls_hostname(None), "krewos.localhost");
        assert_eq!(resolve_tls_hostname(Some("")), "krewos.localhost");
        assert_eq!(resolve_tls_hostname(Some("not a url")), "krewos.localhost");

        assert_eq!(
            build_tls_subject_alt_name("krewos.localhost"),
            "DNS:krewos.localhost, DNS:localhost, IP:127.0.0.1"
        );
        assert_eq!(
            build_tls_subject_alt_name("localhost"),
            "DNS:krewos.localhost, DNS:localhost, IP:127.0.0.1"
        );
        assert_eq!(
            build_tls_subject_alt_name("127.0.0.1"),
            "DNS:krewos.localhost, DNS:localhost, IP:127.0.0.1"
        );
        assert_eq!(
            build_tls_subject_alt_name("observatory.example.com"),
            "DNS:observatory.example.com, DNS:krewos.localhost, DNS:localhost, IP:127.0.0.1"
        );
        assert_eq!(
            build_tls_subject_alt_name("192.168.1.50"),
            "IP:192.168.1.50, DNS:krewos.localhost, DNS:localhost, IP:127.0.0.1"
        );
    }

    #[cfg(unix)]
    #[test]
    fn ensure_tls_certificates_signs_and_resigns_leaf_preserving_ca_on_origin_change() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let tls_dir = tmp.path();

        unix_supervisor::ensure_tls_certificates(tls_dir, "krewos.localhost")
            .expect("initial tls generation");
        let ca_initial = std::fs::read(tls_dir.join("ca.crt")).expect("ca.crt");
        let server_initial = std::fs::read(tls_dir.join("server.crt")).expect("server.crt");
        assert!(!ca_initial.is_empty());
        assert!(!server_initial.is_empty());

        // Second call with unchanged host keeps the exact same leaf cert.
        unix_supervisor::ensure_tls_certificates(tls_dir, "krewos.localhost")
            .expect("idempotent tls check");
        assert_eq!(
            std::fs::read(tls_dir.join("server.crt")).expect("server.crt"),
            server_initial
        );

        // Changing origin to a LAN IP keeps the exact same CA while re-signing server.crt with IP SAN.
        unix_supervisor::ensure_tls_certificates(tls_dir, "192.168.1.50")
            .expect("resign for ip origin");
        assert_eq!(
            std::fs::read(tls_dir.join("ca.crt")).expect("ca.crt unchanged"),
            ca_initial
        );
        let san_out = std::process::Command::new("openssl")
            .args([
                "x509",
                "-in",
                &tls_dir.join("server.crt").to_string_lossy(),
                "-noout",
                "-ext",
                "subjectAltName",
            ])
            .output()
            .expect("openssl x509");
        let san_text = String::from_utf8_lossy(&san_out.stdout);
        assert!(san_text.contains("IP Address:192.168.1.50"), "{san_text}");
        assert!(san_text.contains("DNS:krewos.localhost"), "{san_text}");
    }

    #[test]
    fn rfc6455_websocket_accept_vector_matches_spec() {
        assert_eq!(
            websocket_accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[tokio::test]
    async fn browser_websockify_bridges_binary_frames_bidirectionally() {
        let (ws_client, ws_server) = tokio::io::duplex(4096);
        let (mut vnc_server, vnc_client) = tokio::io::duplex(4096);

        let bridge = tokio::spawn(async move {
            bridge_websocket_and_vnc(ws_server, vnc_client)
                .await
                .expect("bridge ok");
        });

        let (mut ws_rx, mut ws_tx) = tokio::io::split(ws_client);

        // 1. VNC server sends RFB banner -> client receives unmasked binary WebSocket frame (0x82)
        vnc_server
            .write_all(b"RFB 003.008\n")
            .await
            .expect("vnc write");
        let mut frame_hdr = [0u8; 2];
        ws_rx.read_exact(&mut frame_hdr).await.expect("ws hdr");
        assert_eq!(frame_hdr[0], 0x82);
        assert_eq!(frame_hdr[1] as usize, b"RFB 003.008\n".len());
        let mut payload = vec![0u8; frame_hdr[1] as usize];
        ws_rx.read_exact(&mut payload).await.expect("ws payload");
        assert_eq!(&payload, b"RFB 003.008\n");

        // 2. Client sends masked binary frame -> VNC server receives unmasked bytes
        let mask = [0x12, 0x34, 0x56, 0x78];
        let plain = b"ClientInit";
        let mut masked_frame = vec![0x82, 0x80 | (plain.len() as u8)];
        masked_frame.extend_from_slice(&mask);
        for (i, b) in plain.iter().enumerate() {
            masked_frame.push(b ^ mask[i & 3]);
        }
        ws_tx.write_all(&masked_frame).await.expect("ws write");
        let mut vnc_recv = vec![0u8; plain.len()];
        vnc_server
            .read_exact(&mut vnc_recv)
            .await
            .expect("vnc read");
        assert_eq!(&vnc_recv, plain);

        // 3. Client sends close frame (0x88) -> bridge terminates cleanly
        ws_tx
            .write_all(&[0x88, 0x80, 0, 0, 0, 0])
            .await
            .expect("ws close");
        bridge.await.expect("join");
    }

    #[tokio::test]
    async fn bridge_websocket_rejects_unmasked_client_frames_and_oversized_control_frames() {
        // Case 1: Unmasked client binary frame must be rejected without forwarding to VNC.
        {
            let (mut ws_client, ws_server) = tokio::io::duplex(4096);
            let (mut vnc_server, vnc_client) = tokio::io::duplex(4096);
            let bridge = tokio::spawn(async move {
                let _ = bridge_websocket_and_vnc(ws_server, vnc_client).await;
            });
            // Unmasked binary frame: opcode=0x2, FIN=1, MASK=0, len=4
            ws_client
                .write_all(&[0x82, 0x04, b'P', b'W', b'N', b'!'])
                .await
                .expect("write unmasked");
            tokio::time::timeout(std::time::Duration::from_secs(2), bridge)
                .await
                .expect("bridge did not terminate on unmasked frame")
                .expect("bridge join");
            let mut leak = [0u8; 8];
            let n = vnc_server.read(&mut leak).await.expect("vnc eof");
            assert_eq!(n, 0, "unmasked client frame must never reach VNC socket");
        }

        // Case 2: Masked Ping control frame with payload > 125 bytes (126 bytes) violates RFC 6455 §5.5.
        {
            let (mut ws_client, ws_server) = tokio::io::duplex(4096);
            let (_vnc_server, vnc_client) = tokio::io::duplex(4096);
            let bridge = tokio::spawn(async move {
                let _ = bridge_websocket_and_vnc(ws_server, vnc_client).await;
            });
            let mut bad_ping = vec![0x89, 0x80 | 126, 0x00, 126, 0xAA, 0xBB, 0xCC, 0xDD];
            bad_ping.extend_from_slice(&[0u8; 126]);
            ws_client
                .write_all(&bad_ping)
                .await
                .expect("write oversized ping");
            tokio::time::timeout(std::time::Duration::from_secs(2), bridge)
                .await
                .expect("bridge did not terminate on invalid ping")
                .expect("bridge join");
        }
    }

    #[test]
    fn main_binds_http_listener_before_starting_nginx_proxy() {
        let main_src = include_str!("main.rs");
        let bind_pos = main_src
            .find("TcpListener::bind(&addr)")
            .expect("main.rs must bind HTTP listener");
        let start_nginx_pos = main_src
            .find("start_nginx()")
            .expect("main.rs must start nginx explicitly after binding HTTP listener");
        let serve_pos = main_src
            .find("axum::serve(listener")
            .expect("main.rs must call axum::serve");
        assert!(
            bind_pos < start_nginx_pos && start_nginx_pos < serve_pos,
            "nginx must start only after TcpListener::bind succeeds so container restarts do not serve 502 Bad Gateway to reconnecting EventSource clients"
        );
    }
}
