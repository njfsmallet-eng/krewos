//! Unified single-container Distroless/Hardened supervisor and embedded Browser/CA routes.
//!
//! When `KREWOS_CONTAINER_MODE=1` is set in the container image, `krewos` natively supervises:
//! - TLS certificate provisioning in `<KREWOS_DATA_DIR>/tls` (`0700` `root:root`) and public
//!   download of the root CA at `GET /ca.crt`.
//! - Unprivileged `nginx` (`10004:10004`) terminating TLS on `:8443` and redirecting `:8080`.
//! - Unprivileged interactive `browser` stack (`10002:10002`): rootless `Xorg` (`dummy` driver on
//!   `:99` with `0600` `.Xauthority` and dynamic `XRandR` resize), `krewos --browser-stream`
//!   (`x11rb` `XDamage`/`MIT-SHM` → pure-Rust 100% lossless `CopyRect` + dirty-rect PNG on Unix
//!   socket `/var/lib/krewos-browser/run/stream.sock`), `openbox`, and `@playwright/mcp` on
//!   `127.0.0.1:8931` (locked with an ephemeral 256-bit `x-krewos-mcp-token` header and anonymous
//!   `--remote-debugging-pipe` Chromium channels).
//! - Session-authenticated `/browser/` lossless HTML viewer and `/browser/stream` full-duplex
//!   RFC 6455 binary WebSocket <-> framed Unix socket bridge (zero `Xtigervnc`, `noVNC`, `python3`,
//!   or `websockify`).

use std::path::Path;
use std::sync::OnceLock;

use axum::{
    Router,
    body::Body,
    extract::Request,
    http::{StatusCode, header},
    response::{IntoResponse, Redirect, Response},
    routing::get,
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::browser_stream::protocol::{
    MAX_C2S_FRAME_BYTES, MAX_S2C_FRAME_BYTES, read_framed_packet, write_framed_packet,
};
pub use crate::browser_stream::{
    BROWSER_STREAM_INDEX_HTML, DEFAULT_BROWSER_STREAM_SOCKET, KREWOS_BROWSER_STREAM_SOCKET_ENV,
};

pub const KREWOS_CONTAINER_MODE_ENV: &str = "KREWOS_CONTAINER_MODE";
pub const KREWOS_BROWSER_ENABLED_ENV: &str = "KREWOS_BROWSER_ENABLED";
pub const KREWOS_BROWSER_STREAM_TCP_ADDR_ENV: &str = "KREWOS_BROWSER_STREAM_TCP_ADDR";

pub const CA_CERT_ROUTE_PATH: &str = "/ca.crt";
pub const BROWSER_ROOT_EXACT_PATH: &str = "/browser";
pub const BROWSER_INDEX_PATH: &str = "/browser/";
pub const BROWSER_INDEX_HTML_PATH: &str = "/browser/index.html";
pub const BROWSER_STREAM_PATH: &str = "/browser/stream";

pub const DEFAULT_TLS_HOSTNAME: &str = "krewos.localhost";
pub const DEFAULT_BROWSER_HOME_DIR: &str = "/var/lib/krewos-browser";
pub const DEFAULT_BROWSER_PROFILES_DIR: &str = "/var/lib/krewos-browser/profiles";
pub const DEFAULT_BROWSER_RUN_DIR: &str = "/var/lib/krewos-browser/run";
pub const DEFAULT_BROWSER_XAUTHORITY: &str = "/var/lib/krewos-browser/.Xauthority";
pub const DEFAULT_BROWSER_XORG_CONF: &str = "/var/lib/krewos-browser/.config/xorg.conf";
pub const DEFAULT_BROWSER_XKB_DIR: &str = "/tmp/krewos-xkb";
pub const DEFAULT_NGINX_RUNTIME_DIR: &str = "/tmp/krewos-nginx";

pub const DEFAULT_BROWSER_UID: u32 = 10_002;
pub const DEFAULT_BROWSER_GID: u32 = 10_002;
pub const DEFAULT_NGINX_UID: u32 = 10_004;
pub const DEFAULT_NGINX_GID: u32 = 10_004;

/// Rootless Xorg dummy-driver configuration supporting dynamic `XRandR` modes up to 4K (`3840x2160`)
/// without `/dev/dri`, setuid, or hardware input devices.
pub const XORG_DUMMY_CONF: &str = r##"Section "ServerFlags"
    Option "AutoAddDevices" "false"
    Option "AutoEnableDevices" "false"
    Option "AutoAddGPU" "false"
    Option "DontVTSwitch" "true"
    Option "AllowMouseOpenFail" "true"
EndSection

Section "Device"
    Identifier "DummyDevice"
    Driver "dummy"
    VideoRam 131072
EndSection

Section "Monitor"
    Identifier "DummyMonitor"
    HorizSync 1.0 - 1000.0
    VertRefresh 1.0 - 200.0
EndSection

Section "Screen"
    Identifier "DummyScreen"
    Device "DummyDevice"
    Monitor "DummyMonitor"
    DefaultDepth 24
    SubSection "Display"
        Depth 24
        Virtual 3840 2160
        Modes "1920x1080"
    EndSubSection
EndSection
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
        .route(BROWSER_INDEX_PATH, get(get_browser_index))
        .route(BROWSER_INDEX_HTML_PATH, get(get_browser_index))
        .route(BROWSER_STREAM_PATH, get(get_browser_stream))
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

async fn get_browser_index() -> impl IntoResponse {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        BROWSER_STREAM_INDEX_HTML,
    )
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

async fn get_browser_stream(mut request: Request) -> Response {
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

    let accept = websocket_accept_key(&ws_key);
    let on_upgrade = hyper::upgrade::on(&mut request);

    tokio::spawn(async move {
        let Ok(upgraded) = on_upgrade.await else {
            return;
        };
        let ws_io = TokioIo::new(upgraded);
        if let Some(trimmed) = std::env::var(KREWOS_BROWSER_STREAM_TCP_ADDR_ENV)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            if let Ok(stream_tcp) = tokio::net::TcpStream::connect(&trimmed).await {
                let _ = stream_tcp.set_nodelay(true);
                let _ = bridge_websocket_and_framed_stream(ws_io, stream_tcp).await;
            }
        } else {
            #[cfg(unix)]
            {
                let sock_path = std::env::var(KREWOS_BROWSER_STREAM_SOCKET_ENV)
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| DEFAULT_BROWSER_STREAM_SOCKET.to_string());
                if let Ok(stream_unix) = tokio::net::UnixStream::connect(&sock_path).await {
                    let _ = bridge_websocket_and_framed_stream(ws_io, stream_unix).await;
                }
            }
            #[cfg(not(unix))]
            let _ = ws_io;
        }
    });

    Response::builder()
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .header(header::UPGRADE, "websocket")
        .header(header::CONNECTION, "Upgrade")
        .header(header::SEC_WEBSOCKET_ACCEPT, accept)
        .body(Body::empty())
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// Full-duplex, cancel-safe RFC 6455 binary WebSocket <-> length-prefixed browser stream bridge.
///
/// Server->Client frames (H.264 access units, lossless PNGs, cursors, clipboard) and
/// Client->Server frames (mouse, wheel, keyboard, resize, clipboard) run concurrently without
/// head-of-line blocking, and each outbound WebSocket frame is written in a single contiguous buffer.
pub async fn bridge_websocket_and_framed_stream<W, S>(
    ws_stream: W,
    ipc_stream: S,
) -> std::io::Result<()>
where
    W: AsyncRead + AsyncWrite + Unpin,
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (mut ws_read, mut ws_write) = tokio::io::split(ws_stream);
    let (mut ipc_read, mut ipc_write) = tokio::io::split(ipc_stream);
    let (ws_tx, mut ws_rx) = tokio::sync::mpsc::channel::<(u8, Vec<u8>)>(16);

    let ws_writer = async move {
        while let Some((opcode, payload)) = ws_rx.recv().await {
            if write_ws_frame(&mut ws_write, opcode, &payload)
                .await
                .is_err()
            {
                break;
            }
            if opcode == 0x8 {
                break;
            }
        }
    };

    let ws_tx_ipc = ws_tx.clone();
    let ipc_to_ws = async move {
        while let Ok(Some(payload)) = read_framed_packet(&mut ipc_read, MAX_S2C_FRAME_BYTES).await {
            if ws_tx_ipc.send((0x2, payload)).await.is_err() {
                break;
            }
        }
        let _ = ws_tx_ipc.send((0x8, Vec::new())).await;
    };

    let ws_tx_ctrl = ws_tx;
    let ws_to_ipc = async move {
        let mut header_buf = [0u8; 2];
        let mut assembled: Vec<u8> = Vec::new();
        let mut assembling = false;

        loop {
            if ws_read.read_exact(&mut header_buf).await.is_err() {
                break;
            }
            let fin = (header_buf[0] & 0x80) != 0;
            let rsv = header_buf[0] & 0x70;
            let opcode = header_buf[0] & 0x0f;
            let masked = (header_buf[1] & 0x80) != 0;
            if rsv != 0 || !masked {
                let _ = ws_tx_ctrl.send((0x8, 1002u16.to_be_bytes().to_vec())).await;
                break;
            }

            let len_code = header_buf[1] & 0x7f;
            let raw_len: u64 = if len_code < 126 {
                u64::from(len_code)
            } else if len_code == 126 {
                let mut ext = [0u8; 2];
                if ws_read.read_exact(&mut ext).await.is_err() {
                    break;
                }
                u64::from(u16::from_be_bytes(ext))
            } else {
                let mut ext = [0u8; 8];
                if ws_read.read_exact(&mut ext).await.is_err() {
                    break;
                }
                let parsed = u64::from_be_bytes(ext);
                if (parsed >> 63) != 0 {
                    let _ = ws_tx_ctrl.send((0x8, 1002u16.to_be_bytes().to_vec())).await;
                    break;
                }
                parsed
            };

            if opcode >= 0x8 {
                if !fin || raw_len > 125 {
                    let _ = ws_tx_ctrl.send((0x8, 1002u16.to_be_bytes().to_vec())).await;
                    break;
                }
                let mut mask = [0u8; 4];
                if ws_read.read_exact(&mut mask).await.is_err() {
                    break;
                }
                let ctrl_len = raw_len as usize;
                let mut ctrl_buf = vec![0u8; ctrl_len];
                if ctrl_len > 0 {
                    if ws_read.read_exact(&mut ctrl_buf).await.is_err() {
                        break;
                    }
                    for (i, byte) in ctrl_buf.iter_mut().enumerate() {
                        *byte ^= mask[i & 3];
                    }
                }
                match opcode {
                    0x8 => {
                        let _ = ws_tx_ctrl.send((0x8, Vec::new())).await;
                        break;
                    }
                    0x9 => {
                        if ws_tx_ctrl.send((0xA, ctrl_buf)).await.is_err() {
                            break;
                        }
                    }
                    0xA => {}
                    _ => {
                        let _ = ws_tx_ctrl.send((0x8, 1002u16.to_be_bytes().to_vec())).await;
                        break;
                    }
                }
            } else if matches!(opcode, 0x0..=0x2) {
                if (opcode == 0x0 && !assembling) || (opcode != 0x0 && assembling) {
                    let _ = ws_tx_ctrl.send((0x8, 1002u16.to_be_bytes().to_vec())).await;
                    break;
                }
                let chunk_len = raw_len as usize;
                if raw_len > MAX_C2S_FRAME_BYTES as u64
                    || assembled.len().saturating_add(chunk_len) > MAX_C2S_FRAME_BYTES
                {
                    let _ = ws_tx_ctrl.send((0x8, 1009u16.to_be_bytes().to_vec())).await;
                    break;
                }
                let mut mask = [0u8; 4];
                if ws_read.read_exact(&mut mask).await.is_err() {
                    break;
                }
                let start = assembled.len();
                assembled.resize(start + chunk_len, 0);
                if chunk_len > 0 {
                    if ws_read.read_exact(&mut assembled[start..]).await.is_err() {
                        break;
                    }
                    for (i, byte) in assembled[start..].iter_mut().enumerate() {
                        *byte ^= mask[i & 3];
                    }
                }
                if fin {
                    assembling = false;
                    if write_framed_packet(&mut ipc_write, &assembled)
                        .await
                        .is_err()
                    {
                        break;
                    }
                    assembled.clear();
                } else {
                    assembling = true;
                }
            } else {
                let _ = ws_tx_ctrl.send((0x8, 1002u16.to_be_bytes().to_vec())).await;
                break;
            }
        }
    };

    let relay = async {
        tokio::select! {
            _ = ipc_to_ws => {}
            _ = ws_to_ipc => {}
        }
    };
    tokio::join!(relay, ws_writer);
    Ok(())
}

async fn write_ws_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    opcode: u8,
    payload: &[u8],
) -> std::io::Result<()> {
    let first = 0x80 | (opcode & 0x0f);
    let len = payload.len();
    let mut frame = Vec::with_capacity(10 + len);
    if len < 126 {
        frame.extend_from_slice(&[first, len as u8]);
    } else if len <= u16::MAX as usize {
        let ext = (len as u16).to_be_bytes();
        frame.extend_from_slice(&[first, 126, ext[0], ext[1]]);
    } else {
        let ext = (len as u64).to_be_bytes();
        frame.push(first);
        frame.push(127);
        frame.extend_from_slice(&ext);
    }
    frame.extend_from_slice(payload);
    writer.write_all(&frame).await?;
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
        let config_dir = browser_home.join(".config");
        let openbox_dir = config_dir.join("openbox");
        let gtk3_dir = config_dir.join("gtk-3.0");
        let gtk4_dir = config_dir.join("gtk-4.0");
        let mcp_out_dir = Path::new("/tmp/playwright-mcp-output/traces");
        let xkb_dir = Path::new(DEFAULT_BROWSER_XKB_DIR);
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
        ensure_dir_owner_mode(&config_dir, DEFAULT_BROWSER_UID, DEFAULT_BROWSER_GID, 0o700)?;
        ensure_dir_owner_mode(
            &openbox_dir,
            DEFAULT_BROWSER_UID,
            DEFAULT_BROWSER_GID,
            0o700,
        )?;
        ensure_dir_owner_mode(&gtk3_dir, DEFAULT_BROWSER_UID, DEFAULT_BROWSER_GID, 0o700)?;
        ensure_dir_owner_mode(&gtk4_dir, DEFAULT_BROWSER_UID, DEFAULT_BROWSER_GID, 0o700)?;
        ensure_dir_owner_mode(xkb_dir, DEFAULT_BROWSER_UID, DEFAULT_BROWSER_GID, 0o700)?;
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
            r#"rm -rf -- /tmp/.X99-lock /tmp/.X11-unix/X99 "$1/profile" "$1/run/vnc.sock" "$2" "$3"/SingletonLock "$3"/*/SingletonLock "$3"/*/SingletonCookie "$3"/*/SingletonSocket 2>/dev/null || true"#,
            &[
                DEFAULT_BROWSER_HOME_DIR,
                DEFAULT_BROWSER_STREAM_SOCKET,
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
            Path::new(DEFAULT_BROWSER_XORG_CONF),
            XORG_DUMMY_CONF.as_bytes(),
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

    fn spawn_as_user_io(
        program: &str,
        args: &[&str],
        uid: u32,
        gid: u32,
        env_vars: &[(&str, &str)],
        stderr: Stdio,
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
            .stderr(stderr);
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
            crate::browser_stream::KREWOS_BROWSER_FPS_ENV,
            crate::browser_stream::KREWOS_BROWSER_SCALE_FACTOR_ENV,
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

    fn spawn_as_user(
        program: &str,
        args: &[&str],
        uid: u32,
        gid: u32,
        env_vars: &[(&str, &str)],
    ) -> Result<tokio::process::Child, String> {
        spawn_as_user_io(program, args, uid, gid, env_vars, Stdio::null())
    }

    pub async fn start_unix_container_supervisor() -> Result<ContainerSupervisorHandle, String> {
        if let Some(browser_gid) = crate::shell_exec::SandboxGid::new(DEFAULT_BROWSER_GID) {
            crate::shell_exec::ensure_runtime_in_workspace_group(browser_gid);
        }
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

            let (mut xorg, mut stream, mut openbox, mut mcp) = spawn_browser_stack(&token).await?;

            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        changed = shutdown_rx.changed() => {
                            if changed.is_err() || *shutdown_rx.borrow() {
                                terminate_browser_children(&mut xorg, &mut stream, &mut openbox, &mut mcp).await;
                                break;
                            }
                        }
                        _ = xorg.wait() => {
                            if *shutdown_rx.borrow() {
                                break;
                            }
                            tracing::warn!("Xorg exited unexpectedly; restarting browser stack");
                            terminate_browser_children(&mut xorg, &mut stream, &mut openbox, &mut mcp).await;
                            tokio::time::sleep(Duration::from_millis(500)).await;
                            let _ = prepare_browser_filesystem(&xauth_cookie);
                            if let Ok((nx, ns, no, nm)) = spawn_browser_stack(&token).await {
                                xorg = nx;
                                stream = ns;
                                openbox = no;
                                mcp = nm;
                            }
                        }
                        _ = stream.wait() => {
                            if *shutdown_rx.borrow() {
                                break;
                            }
                            tracing::warn!("browser-stream daemon exited unexpectedly; restarting browser stack");
                            terminate_browser_children(&mut xorg, &mut stream, &mut openbox, &mut mcp).await;
                            tokio::time::sleep(Duration::from_millis(500)).await;
                            let _ = prepare_browser_filesystem(&xauth_cookie);
                            if let Ok((nx, ns, no, nm)) = spawn_browser_stack(&token).await {
                                xorg = nx;
                                stream = ns;
                                openbox = no;
                                mcp = nm;
                            }
                        }
                        _ = mcp.wait() => {
                            if *shutdown_rx.borrow() {
                                break;
                            }
                            tracing::warn!("@playwright/mcp exited unexpectedly; restarting browser stack");
                            terminate_browser_children(&mut xorg, &mut stream, &mut openbox, &mut mcp).await;
                            tokio::time::sleep(Duration::from_millis(500)).await;
                            let _ = prepare_browser_filesystem(&xauth_cookie);
                            if let Ok((nx, ns, no, nm)) = spawn_browser_stack(&token).await {
                                xorg = nx;
                                stream = ns;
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
            tokio::process::Child,
        ),
        String,
    > {
        let runtime_port = std::env::var("LEPTOS_SITE_ADDR")
            .ok()
            .and_then(|raw| raw.trim().rsplit_once(':').map(|(_, p)| p.to_string()))
            .filter(|p| p.parse::<u16>().is_ok())
            .unwrap_or_else(|| "3000".to_string());
        let base_env = [
            ("PATH", "/usr/local/bin:/usr/bin:/bin"),
            ("HOME", DEFAULT_BROWSER_HOME_DIR),
            ("DISPLAY", ":99"),
            ("XAUTHORITY", DEFAULT_BROWSER_XAUTHORITY),
            ("LANG", "C.UTF-8"),
            ("GTK_THEME", "Adwaita:dark"),
            ("PLAYWRIGHT_MCP_ALLOWED_HOSTS", "*"),
            ("PLAYWRIGHT_MCP_OUTPUT_DIR", "/tmp/playwright-mcp-output"),
            ("KREWOS_RUNTIME_PORT", runtime_port.as_str()),
            (
                KREWOS_BROWSER_STREAM_SOCKET_ENV,
                DEFAULT_BROWSER_STREAM_SOCKET,
            ),
            (crate::mcp_config::KREWOS_BROWSER_MCP_TOKEN_ENV, mcp_token),
        ];

        let xorg = spawn_as_user(
            "/usr/lib/xorg/Xorg",
            &[
                ":99",
                "-nolisten",
                "tcp",
                "-noreset",
                "-config",
                DEFAULT_BROWSER_XORG_CONF,
                "-logfile",
                "/tmp/krewos-xorg.log",
                "-auth",
                DEFAULT_BROWSER_XAUTHORITY,
                "+extension",
                "RANDR",
                "+extension",
                "DAMAGE",
                "+extension",
                "MIT-SHM",
                "+extension",
                "XTEST",
                "+extension",
                "XFIXES",
            ],
            DEFAULT_BROWSER_UID,
            DEFAULT_BROWSER_GID,
            &base_env,
        )?;

        for _ in 0..50 {
            if Path::new("/tmp/.X11-unix/X99").exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        let krewos_bin = std::env::current_exe()
            .ok()
            .and_then(|p| p.to_str().map(str::to_owned))
            .unwrap_or_else(|| "/usr/local/bin/krewos".to_string());
        let stream = spawn_as_user_io(
            &krewos_bin,
            &["--browser-stream"],
            DEFAULT_BROWSER_UID,
            DEFAULT_BROWSER_GID,
            &base_env,
            Stdio::inherit(),
        )?;

        for _ in 0..50 {
            if Path::new(DEFAULT_BROWSER_STREAM_SOCKET).exists() {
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

        Ok((xorg, stream, openbox, mcp))
    }

    async fn terminate_browser_children(
        xorg: &mut tokio::process::Child,
        stream: &mut tokio::process::Child,
        openbox: &mut tokio::process::Child,
        mcp: &mut tokio::process::Child,
    ) {
        let _ = mcp.kill().await;
        let _ = openbox.kill().await;
        let _ = stream.kill().await;
        let _ = xorg.kill().await;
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
    fn gtk_settings_xorg_dummy_and_lossless_viewer_satisfy_contracts() {
        assert!(
            GTK_SETTINGS_INI.contains("gtk-decoration-layout=:")
                && GTK_SETTINGS_INI.contains("gtk-application-prefer-dark-theme=1"),
            "GTK settings must disable Linux CSD window controls while keeping dark theme"
        );
        assert!(
            XORG_DUMMY_CONF.contains("Driver \"dummy\"")
                && XORG_DUMMY_CONF.contains("Virtual 3840 2160"),
            "Xorg dummy config must enable dynamic XRandR up to 4K"
        );
        assert!(
            BROWSER_STREAM_INDEX_HTML.contains("createImageBitmap")
                && BROWSER_STREAM_INDEX_HTML.contains("FRAME_OP_COPY_RECT")
                && BROWSER_STREAM_INDEX_HTML.contains("TAG_C2S_FRAME_ACK")
                && !BROWSER_STREAM_INDEX_HTML.contains("VideoDecoder")
                && BROWSER_STREAM_INDEX_HTML.contains("/browser/stream")
                && BROWSER_STREAM_INDEX_HTML.contains("krewos:toggle-panel")
                && BROWSER_STREAM_INDEX_HTML.contains("krewos:browser-clipboard")
                && BROWSER_STREAM_INDEX_HTML.contains("krewos:host-clipboard")
                && !BROWSER_STREAM_INDEX_HTML.contains("readText")
                && BROWSER_STREAM_INDEX_HTML.contains("lower === \"j\"")
                && BROWSER_STREAM_INDEX_HTML.contains("lower === \"`\"")
                && BROWSER_STREAM_INDEX_HTML.contains("#111114"),
            "native lossless viewer must use --bg-canvas (#111114), connect to /browser/stream with CopyRect + FrameAck (no VideoDecoder), bridge clipboard without readText, and forward Ctrl+J / Ctrl+` toggle shortcuts"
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
    async fn browser_stream_bridges_framed_binary_messages_bidirectionally() {
        let (ws_client, ws_server) = tokio::io::duplex(8192);
        let (mut daemon_side, bridge_side) = tokio::io::duplex(8192);

        let bridge = tokio::spawn(async move {
            bridge_websocket_and_framed_stream(ws_server, bridge_side)
                .await
                .expect("bridge ok");
        });

        let (mut ws_rx, mut ws_tx) = tokio::io::split(ws_client);

        // 1. Daemon sends length-prefixed ServerInfo -> client receives single binary WS frame (0x82)
        let s2c_payload = crate::browser_stream::protocol::S2CMessage::ServerInfo {
            width: 2058,
            height: 958,
            scale_milli: 1000,
        }
        .encode();
        write_framed_packet(&mut daemon_side, &s2c_payload)
            .await
            .expect("daemon write");
        let mut frame_hdr = [0u8; 2];
        ws_rx.read_exact(&mut frame_hdr).await.expect("ws hdr");
        assert_eq!(frame_hdr[0], 0x82);
        assert_eq!(frame_hdr[1] as usize, s2c_payload.len());
        let mut payload = vec![0u8; frame_hdr[1] as usize];
        ws_rx.read_exact(&mut payload).await.expect("ws payload");
        assert_eq!(payload, s2c_payload);

        // 2. Client sends masked binary Wheel frame -> daemon receives exact length-prefixed packet
        let mask = [0x12, 0x34, 0x56, 0x78];
        let c2s_payload = crate::browser_stream::protocol::C2SMessage::Wheel {
            x: 640,
            y: 480,
            steps_x: 0,
            steps_y: 3,
        }
        .encode();
        let mut masked_frame = vec![0x82, 0x80 | (c2s_payload.len() as u8)];
        masked_frame.extend_from_slice(&mask);
        for (i, b) in c2s_payload.iter().enumerate() {
            masked_frame.push(b ^ mask[i & 3]);
        }
        ws_tx.write_all(&masked_frame).await.expect("ws write");
        let recv = read_framed_packet(&mut daemon_side, MAX_C2S_FRAME_BYTES)
            .await
            .expect("daemon read")
            .expect("frame");
        assert_eq!(recv, c2s_payload);

        // 3. Client sends close frame (0x88) -> bridge terminates cleanly
        ws_tx
            .write_all(&[0x88, 0x80, 0, 0, 0, 0])
            .await
            .expect("ws close");
        bridge.await.expect("join");
    }

    #[tokio::test]
    async fn bridge_websocket_rejects_unmasked_client_frames_and_oversized_control_frames() {
        // Case 1: Unmasked client binary frame must be rejected without forwarding to daemon.
        {
            let (mut ws_client, ws_server) = tokio::io::duplex(4096);
            let (mut daemon_side, bridge_side) = tokio::io::duplex(4096);
            let bridge = tokio::spawn(async move {
                let _ = bridge_websocket_and_framed_stream(ws_server, bridge_side).await;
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
            let n = daemon_side.read(&mut leak).await.expect("daemon eof");
            assert_eq!(n, 0, "unmasked client frame must never reach stream socket");
        }

        // Case 2: Masked Ping control frame with payload > 125 bytes (126 bytes) violates RFC 6455 §5.5.
        {
            let (mut ws_client, ws_server) = tokio::io::duplex(4096);
            let (_daemon_side, bridge_side) = tokio::io::duplex(4096);
            let bridge = tokio::spawn(async move {
                let _ = bridge_websocket_and_framed_stream(ws_server, bridge_side).await;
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
