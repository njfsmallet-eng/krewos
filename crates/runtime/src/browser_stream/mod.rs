//! Native 100% lossless browser streaming stack (`krewos --browser-stream`), replacing
//! `Xtigervnc + noVNC` completely.
//!
//! Architecture:
//! - Rootless `Xorg` (`xserver-xorg-video-dummy`, `uid 10002`, `DISPLAY=:99`) with dynamic
//!   arbitrary `XRandR` resizing up to `3840x2160`.
//! - Pure-Rust `x11rb` event-driven capture (`XDamage` + `MIT-SHM` with `GetImage` fallback)
//!   running at 0% CPU when idle and up to 60 FPS during active interaction.
//! - Pure-Rust lossless differ ([`diff`]): fast vertical scroll `CopyRect` detection (isolating
//!   fixed toolbars, sticky headers, and sidebars) + exact `32x32` tile diff and minimal dirty
//!   rectangles encoded with fast lossless PNG (`fdeflate` + `Sub` filter).
//! - Atomic `FrameBatch` delivery + `FrameAck` WAN backpressure (never drops delta consistency,
//!   never pixelates, zero blur/sharp ping-pong).
//! - Full international keyboard input (`XTest` + TigerVNC-style dynamic high-keycode LRU slots
//!   for AZERTY, French accents, dead keys, Windows `AltGr`, and Mac `Cmd->Ctrl`), proportional
//!   multi-step wheel accumulator, `XFixes` cursor sync, and `CLIPBOARD` sync.

pub mod client_html;
pub mod diff;
pub mod keymap;
pub mod protocol;
pub mod x11_daemon;

pub use client_html::BROWSER_STREAM_INDEX_HTML;
pub use x11_daemon::{
    DEFAULT_BROWSER_STREAM_SOCKET, KREWOS_BROWSER_FPS_ENV, KREWOS_BROWSER_SCALE_FACTOR_ENV,
    KREWOS_BROWSER_STREAM_SOCKET_ENV, run_browser_stream_daemon,
};
