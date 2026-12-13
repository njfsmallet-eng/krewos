//! Native X11 (`x11rb`) + `MIT-SHM` + `XDamage` + `XRandR` + `XTest` + `XFixes` + pure-Rust
//! 100% lossless `CopyRect` + dirty-rect PNG streaming daemon (`krewos --browser-stream`,
//! running as unprivileged `uid 10002`).

#[cfg(unix)]
use std::collections::{HashMap, VecDeque};
#[cfg(unix)]
use std::os::fd::AsRawFd;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::path::Path;
#[cfg(unix)]
use std::sync::mpsc as std_mpsc;
#[cfg(unix)]
use std::time::{Duration, Instant};

#[cfg(unix)]
use tokio::net::UnixListener;
#[cfg(unix)]
use tokio::sync::mpsc as tokio_mpsc;
#[cfg(unix)]
use x11rb::connection::Connection;
#[cfg(unix)]
use x11rb::protocol::Event as X11Event;
#[cfg(unix)]
use x11rb::protocol::damage;
#[cfg(unix)]
use x11rb::protocol::randr;
#[cfg(unix)]
use x11rb::protocol::shm::{self, ConnectionExt as _};
#[cfg(unix)]
use x11rb::protocol::xfixes;
#[cfg(unix)]
use x11rb::protocol::xproto::{
    self, AtomEnum, ConnectionExt as _, ImageFormat, PropMode, SelectionNotifyEvent, WindowClass,
};
#[cfg(unix)]
use x11rb::protocol::xtest::ConnectionExt as _;
#[cfg(unix)]
use x11rb::rust_connection::RustConnection;

#[cfg(unix)]
use super::diff::FrameDiffer;
#[cfg(unix)]
use super::keymap::{DynamicKeyMap, XK_SHIFT_L, XK_SHIFT_R, is_modifier_keysym};
#[cfg(unix)]
use super::protocol::{
    C2SMessage, FrameOp, MAX_C2S_FRAME_BYTES, S2CMessage, clamp_even_dimensions,
    encode_bgrx_rect_to_fast_png, parse_scale_factor, read_framed_packet,
    scale_and_clamp_dimensions, write_framed_packet,
};

pub const DEFAULT_BROWSER_STREAM_SOCKET: &str = "/var/lib/krewos-browser/run/stream.sock";
pub const KREWOS_BROWSER_STREAM_SOCKET_ENV: &str = "KREWOS_BROWSER_STREAM_SOCKET";
pub const KREWOS_BROWSER_FPS_ENV: &str = "KREWOS_BROWSER_FPS";
pub const KREWOS_BROWSER_SCALE_FACTOR_ENV: &str = "KREWOS_BROWSER_SCALE_FACTOR";

#[cfg(unix)]
const MAX_CLIPBOARD_BYTES: usize = 256 * 1024;
#[cfg(unix)]
const CLIENT_OUTBOUND_QUEUE_CAP: usize = 16;
/// Maximum unacknowledged `FrameBatch` messages pipelined per client for low-latency WAN pacing.
#[cfg(unix)]
const MAX_IN_FLIGHT_FRAMES: u32 = 2;

#[cfg(unix)]
struct StreamConfig {
    socket_path: String,
    fps: u16,
    scale_factor: f32,
    scale_milli: u16,
}

#[cfg(unix)]
impl StreamConfig {
    fn from_env() -> Self {
        let socket_path = std::env::var(KREWOS_BROWSER_STREAM_SOCKET_ENV)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_BROWSER_STREAM_SOCKET.to_string());
        let fps = std::env::var(KREWOS_BROWSER_FPS_ENV)
            .ok()
            .and_then(|s| s.trim().parse::<u16>().ok())
            .map(|v| v.clamp(15, 60))
            .unwrap_or(60);
        let scale_raw = std::env::var(KREWOS_BROWSER_SCALE_FACTOR_ENV).ok();
        let (scale_factor, scale_milli) = parse_scale_factor(scale_raw.as_deref());
        Self {
            socket_path,
            fps,
            scale_factor,
            scale_milli,
        }
    }
}

#[cfg(unix)]
enum DaemonCmd {
    Connected {
        id: u64,
        tx: tokio_mpsc::Sender<Vec<u8>>,
    },
    Disconnected {
        id: u64,
    },
    Message {
        id: u64,
        msg: C2SMessage,
    },
}

#[cfg(unix)]
struct ClientHandle {
    tx: tokio_mpsc::Sender<Vec<u8>>,
    hello_received: bool,
    needs_full_frame: bool,
    pending_frame_ids: VecDeque<u32>,
}

#[cfg(unix)]
impl ClientHandle {
    fn in_flight(&self) -> u32 {
        self.pending_frame_ids.len() as u32
    }

    fn can_accept_frame(&self) -> bool {
        self.hello_received && self.in_flight() < MAX_IN_FLIGHT_FRAMES
    }

    fn record_sent(&mut self, frame_id: u32) {
        self.pending_frame_ids.push_back(frame_id);
    }

    fn record_ack(&mut self, ack_id: u32) {
        if let Some(pos) = self.pending_frame_ids.iter().position(|&id| id == ack_id) {
            self.pending_frame_ids.drain(..=pos);
        }
    }

    fn reset_in_flight(&mut self) {
        self.pending_frame_ids.clear();
    }
}

#[cfg(unix)]
struct WakePipe {
    read_fd: i32,
    write_fd: i32,
}

#[cfg(unix)]
impl WakePipe {
    fn new() -> Result<Self, String> {
        let mut fds = [0i32; 2];
        // SAFETY: Valid 2-int array for pipe2.
        let rc = unsafe {
            nix::libc::pipe2(
                fds.as_mut_ptr(),
                nix::libc::O_NONBLOCK | nix::libc::O_CLOEXEC,
            )
        };
        if rc != 0 {
            return Err("pipe2 failed".to_string());
        }
        Ok(Self {
            read_fd: fds[0],
            write_fd: fds[1],
        })
    }

    fn wake(&self) {
        let byte = [1u8; 1];
        // SAFETY: Non-blocking write of 1 byte to valid wake pipe fd.
        let _ = unsafe { nix::libc::write(self.write_fd, byte.as_ptr().cast(), 1) };
    }

    fn drain(&self) {
        let mut buf = [0u8; 64];
        loop {
            // SAFETY: Non-blocking read from valid wake pipe fd.
            let n = unsafe { nix::libc::read(self.read_fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                break;
            }
        }
    }
}

#[cfg(unix)]
impl Drop for WakePipe {
    fn drop(&mut self) {
        // SAFETY: Closing fds owned exclusively by WakePipe.
        unsafe {
            nix::libc::close(self.read_fd);
            nix::libc::close(self.write_fd);
        }
    }
}

/// SysV shared-memory framebuffer attached to X11 via `MIT-SHM` for zero-copy screen capture.
#[cfg(unix)]
struct ShmCapture {
    seg_id: u32,
    ptr: *mut u8,
    size: usize,
    width: u16,
    height: u16,
}

#[cfg(unix)]
impl ShmCapture {
    fn create(conn: &RustConnection, width: u16, height: u16) -> Option<Self> {
        let size = (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(4)?;
        if size == 0 {
            return None;
        }
        // SAFETY: Requesting private SysV shared memory segment.
        let shmid = unsafe {
            nix::libc::shmget(nix::libc::IPC_PRIVATE, size, nix::libc::IPC_CREAT | 0o600)
        };
        if shmid < 0 {
            return None;
        }
        // SAFETY: Attaching newly allocated SysV segment.
        let ptr = unsafe { nix::libc::shmat(shmid, std::ptr::null(), 0) };
        if ptr == (-1isize) as *mut nix::libc::c_void || ptr.is_null() {
            // SAFETY: Cleaning up unattached segment.
            unsafe { nix::libc::shmctl(shmid, nix::libc::IPC_RMID, std::ptr::null_mut()) };
            return None;
        }
        let seg_id = match conn.generate_id() {
            Ok(id) => id,
            Err(_) => {
                unsafe {
                    nix::libc::shmdt(ptr);
                    nix::libc::shmctl(shmid, nix::libc::IPC_RMID, std::ptr::null_mut());
                }
                return None;
            }
        };
        let attach_ok = conn
            .shm_attach(seg_id, shmid as u32, false)
            .ok()
            .and_then(|c| c.check().ok())
            .is_some();
        // Always mark IPC_RMID immediately after Xorg attaches so the kernel frees the segment
        // automatically even on abrupt termination.
        // SAFETY: Valid shmid.
        unsafe { nix::libc::shmctl(shmid, nix::libc::IPC_RMID, std::ptr::null_mut()) };
        if !attach_ok {
            // SAFETY: Valid attached address.
            unsafe { nix::libc::shmdt(ptr) };
            return None;
        }
        Some(Self {
            seg_id,
            ptr: ptr.cast::<u8>(),
            size,
            width,
            height,
        })
    }

    fn capture(&self, conn: &RustConnection, root: u32) -> Option<&[u8]> {
        conn.shm_get_image(
            root,
            0,
            0,
            self.width,
            self.height,
            !0u32,
            ImageFormat::Z_PIXMAP.into(),
            self.seg_id,
            0,
        )
        .ok()?
        .reply()
        .ok()?;
        // SAFETY: `self.ptr` stays valid and owned by `ShmCapture` for `self.size` bytes.
        Some(unsafe { std::slice::from_raw_parts(self.ptr, self.size) })
    }

    fn detach(self, conn: &RustConnection) {
        let _ = conn.shm_detach(self.seg_id);
        let _ = conn.flush();
        // `Drop` performs `shmdt`.
    }
}

#[cfg(unix)]
impl Drop for ShmCapture {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` was returned by `shmat`.
            unsafe { nix::libc::shmdt(self.ptr.cast()) };
            self.ptr = std::ptr::null_mut();
        }
    }
}

#[cfg(unix)]
struct ClipboardAtoms {
    clipboard: u32,
    utf8_string: u32,
    string: u32,
    targets: u32,
    prop: u32,
}

#[cfg(unix)]
fn intern_atom(conn: &RustConnection, name: &[u8]) -> Result<u32, String> {
    conn.intern_atom(false, name)
        .map_err(|e| format!("intern_atom request failed: {e}"))?
        .reply()
        .map(|r| r.atom)
        .map_err(|e| format!("intern_atom reply failed: {e}"))
}

#[cfg(unix)]
struct X11StreamState {
    conn: RustConnection,
    root: u32,
    screen_w: u16,
    screen_h: u16,
    damage_id: u32,
    shm: Option<ShmCapture>,
    fallback_buf: Vec<u8>,
    rgb_scratch: Vec<u8>,
    differ: FrameDiffer,
    cfg: StreamConfig,
    keymap: DynamicKeyMap,
    shift_l_held: bool,
    shift_r_held: bool,
    custom_modes: Vec<u32>,
    clients: HashMap<u64, ClientHandle>,
    dirty: bool,
    next_frame_seq: u32,
    last_frame_sent: Instant,
    last_cursor_serial: u32,
    clipboard_win: u32,
    atoms: ClipboardAtoms,
    owned_clipboard: String,
    last_remote_clipboard: String,
}

#[cfg(unix)]
impl X11StreamState {
    fn connect(cfg: StreamConfig) -> Result<Self, String> {
        let mut last_err = None;
        let mut connected = None;
        for attempt in 0..20 {
            match x11rb::connect(None) {
                Ok(pair) => {
                    connected = Some(pair);
                    break;
                }
                Err(e) => {
                    last_err = Some(e);
                    if attempt < 19 {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
            }
        }
        let (conn, screen_num) = connected.ok_or_else(|| {
            format!(
                "failed to connect to X11 display: {}",
                last_err.map(|e| e.to_string()).unwrap_or_default()
            )
        })?;
        let setup = conn.setup();
        let screen = setup
            .roots
            .get(screen_num)
            .ok_or_else(|| "missing X11 default screen".to_string())?;
        let root = screen.root;
        let (screen_w, screen_h) =
            clamp_even_dimensions(screen.width_in_pixels, screen.height_in_pixels);

        // Initialize XDamage
        let _ = damage::query_version(&conn, 1, 1)
            .map_err(|e| format!("xdamage query failed: {e}"))?
            .reply()
            .map_err(|e| format!("xdamage reply failed: {e}"))?;
        let damage_id = conn
            .generate_id()
            .map_err(|e| format!("generate damage id failed: {e}"))?;
        damage::create(&conn, damage_id, root, damage::ReportLevel::NON_EMPTY)
            .map_err(|e| format!("xdamage create failed: {e}"))?;

        // Initialize XFixes (cursor + clipboard notifications)
        let _ = xfixes::query_version(&conn, 5, 0)
            .ok()
            .and_then(|c| c.reply().ok());
        let _ = xfixes::select_cursor_input(&conn, root, xfixes::CursorNotifyMask::DISPLAY_CURSOR);

        // Initialize XRandR notifications
        let _ = randr::query_version(&conn, 1, 5)
            .ok()
            .and_then(|c| c.reply().ok());
        let _ = randr::select_input(&conn, root, randr::NotifyMask::SCREEN_CHANGE);

        // Initialize MIT-SHM
        let shm_ok = shm::query_version(&conn)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some();
        let shm = if shm_ok {
            ShmCapture::create(&conn, screen_w, screen_h)
        } else {
            None
        };

        // Load X11 keyboard mapping
        let min_kc = setup.min_keycode;
        let max_kc = setup.max_keycode;
        let count = max_kc.saturating_sub(min_kc).saturating_add(1);
        let km_reply = conn
            .get_keyboard_mapping(min_kc, count)
            .map_err(|e| format!("get_keyboard_mapping failed: {e}"))?
            .reply()
            .map_err(|e| format!("get_keyboard_mapping reply failed: {e}"))?;
        let keymap = DynamicKeyMap::from_x11_mapping(
            min_kc,
            km_reply.keysyms_per_keycode,
            &km_reply.keysyms,
        );

        // Hidden helper window for X11 CLIPBOARD ownership & selection conversion
        let clipboard_win = conn
            .generate_id()
            .map_err(|e| format!("generate clipboard window id failed: {e}"))?;
        conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            clipboard_win,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &xproto::CreateWindowAux::new(),
        )
        .map_err(|e| format!("create clipboard window failed: {e}"))?;

        let atoms = ClipboardAtoms {
            clipboard: intern_atom(&conn, b"CLIPBOARD")?,
            utf8_string: intern_atom(&conn, b"UTF8_STRING")?,
            string: AtomEnum::STRING.into(),
            targets: intern_atom(&conn, b"TARGETS")?,
            prop: intern_atom(&conn, b"KREWOS_CLIP_PROP")?,
        };
        let _ = xfixes::select_selection_input(
            &conn,
            clipboard_win,
            atoms.clipboard,
            xfixes::SelectionEventMask::SET_SELECTION_OWNER,
        );
        let _ = conn.flush();

        let now = Instant::now();
        Ok(Self {
            conn,
            root,
            screen_w,
            screen_h,
            damage_id,
            shm,
            fallback_buf: Vec::new(),
            rgb_scratch: Vec::new(),
            differ: FrameDiffer::new(),
            cfg,
            keymap,
            shift_l_held: false,
            shift_r_held: false,
            custom_modes: Vec::new(),
            clients: HashMap::new(),
            dirty: true,
            next_frame_seq: 1,
            last_frame_sent: now.checked_sub(Duration::from_secs(1)).unwrap_or(now),
            last_cursor_serial: 0,
            clipboard_win,
            atoms,
            owned_clipboard: String::new(),
            last_remote_clipboard: String::new(),
        })
    }

    fn alloc_frame_id(&mut self) -> u32 {
        let id = self.next_frame_seq;
        self.next_frame_seq = self.next_frame_seq.wrapping_add(1).max(1);
        id
    }

    fn rebuild_capture(&mut self, width: u16, height: u16) {
        let (w, h) = clamp_even_dimensions(width, height);
        self.screen_w = w;
        self.screen_h = h;
        if let Some(old_shm) = self.shm.take() {
            old_shm.detach(&self.conn);
        }
        self.shm = ShmCapture::create(&self.conn, w, h);
        self.fallback_buf.clear();
        self.differ.reset();
        for client in self.clients.values_mut() {
            client.needs_full_frame = true;
            client.reset_in_flight();
        }
        self.dirty = true;
    }

    fn resize_display_from_css(&mut self, css_w: u16, css_h: u16) {
        let (w, h) = scale_and_clamp_dimensions(css_w, css_h, self.cfg.scale_factor);
        if w == self.screen_w && h == self.screen_h {
            return;
        }
        let Ok(res_cookie) = randr::get_screen_resources_current(&self.conn, self.root) else {
            return;
        };
        let Ok(res) = res_cookie.reply() else {
            return;
        };

        // Find the first connected output (e.g. DUMMY0) and its CRTC.
        let mut target_output = None;
        let mut target_crtc = None;
        for &out_id in &res.outputs {
            let Ok(info_cookie) = randr::get_output_info(&self.conn, out_id, res.config_timestamp)
            else {
                continue;
            };
            let Ok(info) = info_cookie.reply() else {
                continue;
            };
            if info.connection == randr::Connection::CONNECTED {
                target_output = Some(out_id);
                target_crtc = if info.crtc != 0 {
                    Some(info.crtc)
                } else {
                    info.crtcs.first().copied()
                };
                break;
            }
        }
        let (Some(output_id), Some(crtc_id)) = (target_output, target_crtc) else {
            return;
        };

        let mode_name = format!("{w}x{h}");
        let mut mode_id: Option<u32> = None;
        let mut name_offset = 0usize;
        for mode in &res.modes {
            let nlen = mode.name_len as usize;
            let name_slice = res
                .names
                .get(name_offset..name_offset.saturating_add(nlen))
                .unwrap_or(&[]);
            name_offset = name_offset.saturating_add(nlen);
            if mode.width == w && mode.height == h && name_slice == mode_name.as_bytes() {
                mode_id = Some(mode.id);
                break;
            }
        }

        let created_new_mode = mode_id.is_none();
        let mode_id = match mode_id {
            Some(existing) => existing,
            None => {
                let h_sync_start = w.saturating_add(48);
                let h_sync_end = w.saturating_add(80);
                let h_total = w.saturating_add(160);
                let v_sync_start = h.saturating_add(3);
                let v_sync_end = h.saturating_add(8);
                let v_total = h.saturating_add(24);
                let dot_clock = (h_total as u32)
                    .saturating_mul(v_total as u32)
                    .saturating_mul(60);
                let mode_info = randr::ModeInfo {
                    id: 0,
                    width: w,
                    height: h,
                    dot_clock,
                    hsync_start: h_sync_start,
                    hsync_end: h_sync_end,
                    htotal: h_total,
                    hskew: 0,
                    vsync_start: v_sync_start,
                    vsync_end: v_sync_end,
                    vtotal: v_total,
                    name_len: mode_name.len() as u16,
                    mode_flags: randr::ModeFlag::HSYNC_POSITIVE | randr::ModeFlag::VSYNC_NEGATIVE,
                };
                let Ok(created_cookie) =
                    randr::create_mode(&self.conn, self.root, mode_info, mode_name.as_bytes())
                else {
                    return;
                };
                let Ok(created) = created_cookie.reply() else {
                    return;
                };
                let _ = randr::add_output_mode(&self.conn, output_id, created.mode);
                created.mode
            }
        };

        let config_timestamp = if created_new_mode {
            randr::get_screen_resources_current(&self.conn, self.root)
                .ok()
                .and_then(|c| c.reply().ok())
                .map(|r| r.config_timestamp)
                .unwrap_or(res.config_timestamp)
        } else {
            res.config_timestamp
        };

        // Universal XRandR sequence: detach CRTC -> set_screen_size -> attach CRTC with new mode.
        let _ = randr::set_crtc_config(
            &self.conn,
            crtc_id,
            x11rb::CURRENT_TIME,
            config_timestamp,
            0,
            0,
            0,
            randr::Rotation::ROTATE0,
            &[],
        )
        .ok()
        .and_then(|c| c.reply().ok());

        // Exact 96 DPI physical mm dimensions
        let mm_w = ((u32::from(w) * 254) / 960).max(1);
        let mm_h = ((u32::from(h) * 254) / 960).max(1);
        let _ = randr::set_screen_size(&self.conn, self.root, w, h, mm_w, mm_h);

        let enable_ok = randr::set_crtc_config(
            &self.conn,
            crtc_id,
            x11rb::CURRENT_TIME,
            config_timestamp,
            0,
            0,
            mode_id,
            randr::Rotation::ROTATE0,
            &[output_id],
        )
        .ok()
        .and_then(|c| c.reply().ok())
        .is_some_and(|r| r.status == randr::SetConfig::SUCCESS);

        if !enable_ok {
            tracing::warn!(width = w, height = h, "XRandR set_crtc_config failed");
            return;
        }

        let prev_modes = std::mem::take(&mut self.custom_modes);
        for old_mode in prev_modes {
            if old_mode != mode_id {
                let _ = randr::delete_output_mode(&self.conn, output_id, old_mode);
                let _ = randr::destroy_mode(&self.conn, old_mode);
            }
        }
        if created_new_mode {
            self.custom_modes.push(mode_id);
        }
        let _ = self.conn.flush();

        self.rebuild_capture(w, h);
        self.broadcast_reliable(&S2CMessage::ServerInfo {
            width: w,
            height: h,
            scale_milli: self.cfg.scale_milli,
        });
    }

    fn inject_pointer_move(&self, x: u16, y: u16) {
        let clamped_x = x.min(self.screen_w.saturating_sub(1)) as i16;
        let clamped_y = y.min(self.screen_h.saturating_sub(1)) as i16;
        let _ = self.conn.xtest_fake_input(
            xproto::MOTION_NOTIFY_EVENT,
            0,
            x11rb::CURRENT_TIME,
            self.root,
            clamped_x,
            clamped_y,
            0,
        );
        let _ = self.conn.flush();
    }

    fn inject_mouse_button(&self, button: u8, down: bool, x: u16, y: u16) {
        if !matches!(button, 1 | 2 | 3 | 8 | 9) {
            return;
        }
        self.inject_pointer_move(x, y);
        let ev_type = if down {
            xproto::BUTTON_PRESS_EVENT
        } else {
            xproto::BUTTON_RELEASE_EVENT
        };
        let _ =
            self.conn
                .xtest_fake_input(ev_type, button, x11rb::CURRENT_TIME, self.root, 0, 0, 0);
        let _ = self.conn.flush();
    }

    fn inject_wheel(&self, x: u16, y: u16, steps_x: i16, steps_y: i16) {
        self.inject_pointer_move(x, y);
        let click_button = |btn: u8, count: i16| {
            let n = count.unsigned_abs().min(32);
            for _ in 0..n {
                let _ = self.conn.xtest_fake_input(
                    xproto::BUTTON_PRESS_EVENT,
                    btn,
                    x11rb::CURRENT_TIME,
                    self.root,
                    0,
                    0,
                    0,
                );
                let _ = self.conn.xtest_fake_input(
                    xproto::BUTTON_RELEASE_EVENT,
                    btn,
                    x11rb::CURRENT_TIME,
                    self.root,
                    0,
                    0,
                    0,
                );
            }
        };
        if steps_y < 0 {
            click_button(4, steps_y); // Scroll up
        } else if steps_y > 0 {
            click_button(5, steps_y); // Scroll down
        }
        if steps_x < 0 {
            click_button(6, steps_x); // Scroll left
        } else if steps_x > 0 {
            click_button(7, steps_x); // Scroll right
        }
        let _ = self.conn.flush();
    }

    fn inject_key_event(&mut self, down: bool, keysym: u32) {
        if keysym == 0 {
            return;
        }
        if keysym == XK_SHIFT_L {
            self.shift_l_held = down;
        } else if keysym == XK_SHIFT_R {
            self.shift_r_held = down;
        }

        if down {
            let Some(resolved) = self.keymap.resolve_for_press(keysym) else {
                return;
            };
            if let Some(sym) = resolved.remap_keysym {
                let _ = self
                    .conn
                    .change_keyboard_mapping(1, resolved.keycode, 2, &[sym, sym]);
                let _ = self
                    .conn
                    .get_input_focus()
                    .ok()
                    .and_then(|c| c.reply().ok());
            }
            let shift_now = self.shift_l_held || self.shift_r_held;
            let shift_kc = self.keymap.shift_l_keycode();
            let toggle_shift = match (resolved.needs_shift, shift_kc) {
                (Some(req), Some(skc)) if req != shift_now && !is_modifier_keysym(keysym) => {
                    Some((skc, req))
                }
                _ => None,
            };
            if let Some((skc, want_down)) = toggle_shift {
                let ev = if want_down {
                    xproto::KEY_PRESS_EVENT
                } else {
                    xproto::KEY_RELEASE_EVENT
                };
                let _ =
                    self.conn
                        .xtest_fake_input(ev, skc, x11rb::CURRENT_TIME, self.root, 0, 0, 0);
            }
            let _ = self.conn.xtest_fake_input(
                xproto::KEY_PRESS_EVENT,
                resolved.keycode,
                x11rb::CURRENT_TIME,
                self.root,
                0,
                0,
                0,
            );
            if let Some((skc, want_down)) = toggle_shift {
                let restore = if want_down {
                    xproto::KEY_RELEASE_EVENT
                } else {
                    xproto::KEY_PRESS_EVENT
                };
                let _ = self.conn.xtest_fake_input(
                    restore,
                    skc,
                    x11rb::CURRENT_TIME,
                    self.root,
                    0,
                    0,
                    0,
                );
            }
        } else if let Some(kc) = self.keymap.resolve_for_release(keysym) {
            let _ = self.conn.xtest_fake_input(
                xproto::KEY_RELEASE_EVENT,
                kc,
                x11rb::CURRENT_TIME,
                self.root,
                0,
                0,
                0,
            );
        }
        let _ = self.conn.flush();
    }

    fn release_shift_keys(&mut self) {
        let mut released_any = false;
        if self.shift_l_held {
            self.shift_l_held = false;
            if let Some(kc) = self.keymap.resolve_for_release(XK_SHIFT_L) {
                let _ = self.conn.xtest_fake_input(
                    xproto::KEY_RELEASE_EVENT,
                    kc,
                    x11rb::CURRENT_TIME,
                    self.root,
                    0,
                    0,
                    0,
                );
                released_any = true;
            }
        }
        if self.shift_r_held {
            self.shift_r_held = false;
            if let Some(kc) = self.keymap.resolve_for_release(XK_SHIFT_R) {
                let _ = self.conn.xtest_fake_input(
                    xproto::KEY_RELEASE_EVENT,
                    kc,
                    x11rb::CURRENT_TIME,
                    self.root,
                    0,
                    0,
                    0,
                );
                released_any = true;
            }
        }
        if released_any {
            let _ = self.conn.flush();
        }
    }

    fn release_all_held_keys(&mut self) {
        for kc in self.keymap.drain_pressed_keycodes() {
            let _ = self.conn.xtest_fake_input(
                xproto::KEY_RELEASE_EVENT,
                kc,
                x11rb::CURRENT_TIME,
                self.root,
                0,
                0,
                0,
            );
        }
        self.shift_l_held = false;
        self.shift_r_held = false;
        let _ = self.conn.flush();
    }

    fn set_remote_clipboard(&mut self, text: String) {
        if text.len() > MAX_CLIPBOARD_BYTES {
            return;
        }
        self.owned_clipboard = text;
        let _ = self.conn.set_selection_owner(
            self.clipboard_win,
            self.atoms.clipboard,
            x11rb::CURRENT_TIME,
        );
        let _ = self.conn.flush();
    }

    fn handle_selection_request(&self, req: &xproto::SelectionRequestEvent) {
        let mut property = if req.property == x11rb::NONE {
            req.target
        } else {
            req.property
        };
        if req.selection == self.atoms.clipboard {
            if req.target == self.atoms.targets {
                let supported = [
                    self.atoms.targets,
                    self.atoms.utf8_string,
                    self.atoms.string,
                ];
                let mut bytes = Vec::with_capacity(supported.len() * 4);
                for atom in supported {
                    bytes.extend_from_slice(&atom.to_ne_bytes());
                }
                let _ = self.conn.change_property(
                    PropMode::REPLACE,
                    req.requestor,
                    property,
                    AtomEnum::ATOM,
                    32,
                    supported.len() as u32,
                    &bytes,
                );
            } else if req.target == self.atoms.utf8_string || req.target == self.atoms.string {
                let bytes = self.owned_clipboard.as_bytes();
                let _ = self.conn.change_property(
                    PropMode::REPLACE,
                    req.requestor,
                    property,
                    req.target,
                    8,
                    bytes.len() as u32,
                    bytes,
                );
            } else {
                property = x11rb::NONE;
            }
        } else {
            property = x11rb::NONE;
        }
        let notify = SelectionNotifyEvent {
            response_type: xproto::SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: req.time,
            requestor: req.requestor,
            selection: req.selection,
            target: req.target,
            property,
        };
        let _ = self
            .conn
            .send_event(false, req.requestor, xproto::EventMask::NO_EVENT, notify);
        let _ = self.conn.flush();
    }

    fn handle_selection_notify(&mut self, ev: &SelectionNotifyEvent) {
        if ev.property != self.atoms.prop {
            return;
        }
        let Ok(prop_cookie) = self.conn.get_property(
            true,
            self.clipboard_win,
            self.atoms.prop,
            AtomEnum::ANY,
            0,
            (MAX_CLIPBOARD_BYTES / 4) as u32,
        ) else {
            return;
        };
        let Ok(reply) = prop_cookie.reply() else {
            return;
        };
        if reply.value.is_empty() {
            return;
        }
        let Ok(text) = std::str::from_utf8(&reply.value) else {
            return;
        };
        if text == self.owned_clipboard || text == self.last_remote_clipboard {
            return;
        }
        self.last_remote_clipboard = text.to_string();
        self.broadcast_reliable(&S2CMessage::Clipboard(text.to_string()));
    }

    fn fetch_and_broadcast_cursor(&mut self, force: bool, only_client: Option<u64>) {
        let Ok(cookie) = xfixes::get_cursor_image(&self.conn) else {
            return;
        };
        let Ok(reply) = cookie.reply() else {
            return;
        };
        if !force && reply.cursor_serial == self.last_cursor_serial {
            return;
        }
        self.last_cursor_serial = reply.cursor_serial;
        if reply.width == 0 || reply.height == 0 || reply.width > 128 || reply.height > 128 {
            return;
        }
        // XFixes returns premultiplied ARGB u32 pixels -> un-premultiply into RGBA u8.
        let mut rgba = Vec::with_capacity(reply.cursor_image.len() * 4);
        for px in &reply.cursor_image {
            let a = ((px >> 24) & 0xff) as u8;
            let r = ((px >> 16) & 0xff) as u8;
            let g = ((px >> 8) & 0xff) as u8;
            let b = (px & 0xff) as u8;
            if a == 0 || a == 255 {
                rgba.extend_from_slice(&[r, g, b, a]);
            } else {
                let af = f32::from(a);
                let ur = ((f32::from(r) * 255.0) / af).min(255.0) as u8;
                let ug = ((f32::from(g) * 255.0) / af).min(255.0) as u8;
                let ub = ((f32::from(b) * 255.0) / af).min(255.0) as u8;
                rgba.extend_from_slice(&[ur, ug, ub, a]);
            }
        }
        let msg = S2CMessage::Cursor {
            width: reply.width,
            height: reply.height,
            xhot: reply.xhot,
            yhot: reply.yhot,
            rgba,
        };
        let wire = msg.encode();
        if let Some(cid) = only_client {
            if let Some(client) = self.clients.get(&cid) {
                let _ = client.tx.try_send(wire);
            }
        } else {
            for client in self.clients.values() {
                let _ = client.tx.try_send(wire.clone());
            }
        }
    }

    fn broadcast_reliable(&self, msg: &S2CMessage) {
        if self.clients.is_empty() {
            return;
        }
        let wire = msg.encode();
        for client in self.clients.values() {
            let _ = client.tx.try_send(wire.clone());
        }
    }

    fn handle_cmd(&mut self, cmd: DaemonCmd) {
        match cmd {
            DaemonCmd::Connected { id, tx } => {
                let info = S2CMessage::ServerInfo {
                    width: self.screen_w,
                    height: self.screen_h,
                    scale_milli: self.cfg.scale_milli,
                }
                .encode();
                let _ = tx.try_send(info);
                self.clients.insert(
                    id,
                    ClientHandle {
                        tx,
                        hello_received: false,
                        needs_full_frame: true,
                        pending_frame_ids: VecDeque::new(),
                    },
                );
                self.fetch_and_broadcast_cursor(true, Some(id));
            }
            DaemonCmd::Disconnected { id } => {
                self.clients.remove(&id);
                if self.clients.is_empty() {
                    self.release_all_held_keys();
                } else {
                    // Release sticky Shift modifiers if the disconnecting viewer held Shift down.
                    self.release_shift_keys();
                }
            }
            DaemonCmd::Message { id, msg } => match msg {
                C2SMessage::ClientHello { width, height } => {
                    if let Some(c) = self.clients.get_mut(&id) {
                        c.hello_received = true;
                        c.needs_full_frame = true;
                        c.reset_in_flight();
                    }
                    self.resize_display_from_css(width, height);
                    self.dirty = true;
                }
                C2SMessage::Resize { width, height } => {
                    self.resize_display_from_css(width, height);
                }
                C2SMessage::MouseMove { x, y } => self.inject_pointer_move(x, y),
                C2SMessage::MouseButton { button, down, x, y } => {
                    self.inject_mouse_button(button, down, x, y);
                }
                C2SMessage::Wheel {
                    x,
                    y,
                    steps_x,
                    steps_y,
                } => self.inject_wheel(x, y, steps_x, steps_y),
                C2SMessage::KeyEvent { down, keysym, .. } => self.inject_key_event(down, keysym),
                C2SMessage::ClipboardSet(text) => self.set_remote_clipboard(text),
                C2SMessage::RequestFullFrame => {
                    if let Some(c) = self.clients.get_mut(&id) {
                        c.needs_full_frame = true;
                        c.reset_in_flight();
                    }
                    self.dirty = true;
                }
                C2SMessage::FrameAck { frame_id } => {
                    if let Some(c) = self.clients.get_mut(&id) {
                        c.record_ack(frame_id);
                    }
                }
            },
        }
    }

    fn drain_x11_events(&mut self) -> Result<(), String> {
        loop {
            let ev = self
                .conn
                .poll_for_event()
                .map_err(|e| format!("X11 poll_for_event failed: {e}"))?;
            let Some(event) = ev else {
                break;
            };
            match event {
                X11Event::DamageNotify(_) => {
                    self.dirty = true;
                }
                X11Event::XfixesCursorNotify(_) => {
                    if !self.clients.is_empty() {
                        self.fetch_and_broadcast_cursor(false, None);
                    }
                }
                X11Event::XfixesSelectionNotify(sel) => {
                    if sel.selection == self.atoms.clipboard
                        && sel.owner != self.clipboard_win
                        && sel.owner != x11rb::NONE
                    {
                        let _ = self.conn.convert_selection(
                            self.clipboard_win,
                            self.atoms.clipboard,
                            self.atoms.utf8_string,
                            self.atoms.prop,
                            x11rb::CURRENT_TIME,
                        );
                        let _ = self.conn.flush();
                    }
                }
                X11Event::SelectionRequest(req) => {
                    self.handle_selection_request(&req);
                }
                X11Event::SelectionNotify(notify) => {
                    self.handle_selection_notify(&notify);
                }
                X11Event::RandrScreenChangeNotify(sc) => {
                    let (w, h) = clamp_even_dimensions(sc.width, sc.height);
                    if w != self.screen_w || h != self.screen_h {
                        self.rebuild_capture(w, h);
                        self.broadcast_reliable(&S2CMessage::ServerInfo {
                            width: w,
                            height: h,
                            scale_milli: self.cfg.scale_milli,
                        });
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn maybe_emit_frame(&mut self) {
        let any_ready_full = self
            .clients
            .values()
            .any(|c| c.can_accept_frame() && c.needs_full_frame);
        let any_ready_delta = self
            .clients
            .values()
            .any(|c| c.can_accept_frame() && !c.needs_full_frame);

        if !any_ready_full && (!self.dirty || !any_ready_delta) {
            return;
        }

        let now = Instant::now();
        let frame_interval = Duration::from_micros(1_000_000 / u64::from(self.cfg.fps.max(1)));
        if !any_ready_full && now.duration_since(self.last_frame_sent) < frame_interval {
            return;
        }

        // Subtract damage BEFORE reading framebuffer so concurrent paints re-arm XDamage cleanly.
        let _ = damage::subtract(&self.conn, self.damage_id, x11rb::NONE, x11rb::NONE);
        let _ = self.conn.flush();
        self.dirty = false;

        let w = self.screen_w;
        let h = self.screen_h;
        let stride = usize::from(w) * 4;

        // Zero-copy SHM capture borrowed strictly within this scope for diff + sub-rect PNG encode.
        let (delta_ops, full_png) = {
            let bgrx_slice: Option<&[u8]> = if let Some(ref shm) = self.shm
                && shm.width == w
                && shm.height == h
                && let Some(slice) = shm.capture(&self.conn, self.root)
            {
                Some(slice)
            } else {
                self.conn
                    .get_image(ImageFormat::Z_PIXMAP, self.root, 0, 0, w, h, !0u32)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .map(|reply| {
                        self.fallback_buf = reply.data;
                        self.fallback_buf.as_slice()
                    })
            };
            let Some(bgrx) = bgrx_slice else {
                return;
            };

            let delta_ops = if any_ready_delta {
                let diff = self.differ.diff_and_commit(w, h, bgrx);
                if diff.is_empty() {
                    None
                } else {
                    let mut ops = Vec::with_capacity(
                        diff.dirty_rects.len() + usize::from(diff.copy_rect.is_some()),
                    );
                    if let Some(cr) = diff.copy_rect {
                        ops.push(FrameOp::CopyRect(cr));
                    }
                    for rect in diff.dirty_rects {
                        if let Ok(png_bytes) = encode_bgrx_rect_to_fast_png(
                            bgrx,
                            stride,
                            rect.x,
                            rect.y,
                            rect.width,
                            rect.height,
                            &mut self.rgb_scratch,
                        ) {
                            ops.push(FrameOp::RectPng {
                                x: rect.x,
                                y: rect.y,
                                width: rect.width,
                                height: rect.height,
                                png_bytes,
                            });
                        }
                    }
                    if ops.is_empty() { None } else { Some(ops) }
                }
            } else {
                if any_ready_full {
                    self.differ.commit_full_frame(w, h, bgrx);
                }
                None
            };

            let full_png = if any_ready_full {
                encode_bgrx_rect_to_fast_png(bgrx, stride, 0, 0, w, h, &mut self.rgb_scratch).ok()
            } else {
                None
            };

            (delta_ops, full_png)
        };

        if let Some(ops) = delta_ops {
            let frame_id = self.alloc_frame_id();
            let wire = S2CMessage::FrameBatch {
                frame_id,
                screen_w: w,
                screen_h: h,
                ops,
            }
            .encode();
            for client in self.clients.values_mut() {
                if !client.hello_received || client.needs_full_frame {
                    continue;
                }
                if client.can_accept_frame() && client.tx.try_send(wire.clone()).is_ok() {
                    client.record_sent(frame_id);
                } else {
                    // Client missed a delta due to WAN backpressure or full queue: mark for a
                    // clean lossless full-frame resync on its next ack.
                    client.needs_full_frame = true;
                }
            }
            self.last_frame_sent = now;
        }

        if let Some(png_bytes) = full_png {
            let frame_id = self.alloc_frame_id();
            let wire = S2CMessage::FrameBatch {
                frame_id,
                screen_w: w,
                screen_h: h,
                ops: vec![FrameOp::RectPng {
                    x: 0,
                    y: 0,
                    width: w,
                    height: h,
                    png_bytes,
                }],
            }
            .encode();
            for client in self.clients.values_mut() {
                if client.can_accept_frame()
                    && client.needs_full_frame
                    && client.tx.try_send(wire.clone()).is_ok()
                {
                    client.needs_full_frame = false;
                    client.record_sent(frame_id);
                }
            }
            self.last_frame_sent = now;
        }
    }

    fn next_poll_timeout_ms(&self) -> i32 {
        let any_ready_full = self
            .clients
            .values()
            .any(|c| c.can_accept_frame() && c.needs_full_frame);
        if any_ready_full {
            return 0;
        }
        let any_ready_delta = self
            .clients
            .values()
            .any(|c| c.can_accept_frame() && !c.needs_full_frame);
        if self.dirty && any_ready_delta {
            let interval = Duration::from_micros(1_000_000 / u64::from(self.cfg.fps.max(1)));
            let elapsed = Instant::now().duration_since(self.last_frame_sent);
            if elapsed >= interval {
                return 0;
            }
            return (interval - elapsed).as_millis().clamp(1, 20) as i32;
        }
        5_000
    }
}

/// Entry point for `krewos --browser-stream` (spawned as unprivileged `uid 10002` by supervisor).
#[cfg(unix)]
pub fn run_browser_stream_daemon() -> i32 {
    let cfg = StreamConfig::from_env();
    let socket_path = cfg.socket_path.clone();

    let wake = match WakePipe::new() {
        Ok(p) => std::sync::Arc::new(p),
        Err(err) => {
            eprintln!("browser-stream wake pipe failed: {err}");
            return 1;
        }
    };
    let (cmd_tx, cmd_rx) = std_mpsc::sync_channel::<DaemonCmd>(256);
    let (x11_exit_tx, mut x11_exit_rx) = tokio::sync::oneshot::channel::<String>();

    let wake_for_x11 = std::sync::Arc::clone(&wake);
    let _x11_handle = std::thread::spawn(move || {
        let res = (|| -> Result<(), String> {
            let mut state = X11StreamState::connect(cfg)?;
            let x11_fd = state.conn.stream().as_raw_fd();
            let wake_fd = wake_for_x11.read_fd;

            loop {
                while let Ok(cmd) = cmd_rx.try_recv() {
                    state.handle_cmd(cmd);
                }
                state.drain_x11_events()?;
                state.maybe_emit_frame();

                let timeout_ms = state.next_poll_timeout_ms();
                let mut pfds = [
                    nix::libc::pollfd {
                        fd: x11_fd,
                        events: nix::libc::POLLIN,
                        revents: 0,
                    },
                    nix::libc::pollfd {
                        fd: wake_fd,
                        events: nix::libc::POLLIN,
                        revents: 0,
                    },
                ];
                // SAFETY: Valid pollfd array of length 2.
                let rc = unsafe { nix::libc::poll(pfds.as_mut_ptr(), 2, timeout_ms) };
                if rc < 0 {
                    let err = std::io::Error::last_os_error();
                    if err.kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(format!("poll failed: {err}"));
                }
                if (pfds[0].revents & (nix::libc::POLLERR | nix::libc::POLLHUP)) != 0 {
                    return Err("X11 display connection closed".to_string());
                }
                if (pfds[1].revents & nix::libc::POLLIN) != 0 {
                    wake_for_x11.drain();
                }
            }
        })();
        let msg = match res {
            Ok(()) => "X11 loop ended".to_string(),
            Err(err) => err,
        };
        let _ = x11_exit_tx.send(msg);
    });

    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(err) => {
            eprintln!("browser-stream tokio runtime failed: {err}");
            return 1;
        }
    };

    let accept_res: Result<(), String> = rt.block_on(async move {
        let sock = Path::new(&socket_path);
        if let Some(parent) = sock.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::remove_file(sock);
        let listener =
            UnixListener::bind(sock).map_err(|e| format!("failed to bind {socket_path}: {e}"))?;
        let _ = std::fs::set_permissions(sock, std::fs::Permissions::from_mode(0o660));

        let mut next_client_id: u64 = 1;
        loop {
            let accept_step = tokio::select! {
                res = listener.accept() => res,
                reason = &mut x11_exit_rx => {
                    let detail = reason.unwrap_or_else(|_| "X11 thread terminated".to_string());
                    return Err(detail);
                }
            };
            let (stream, _) = accept_step.map_err(|e| format!("accept failed: {e}"))?;
            let client_id = next_client_id;
            next_client_id = next_client_id.wrapping_add(1).max(1);

            let (out_tx, mut out_rx) = tokio_mpsc::channel::<Vec<u8>>(CLIENT_OUTBOUND_QUEUE_CAP);
            if cmd_tx
                .send(DaemonCmd::Connected {
                    id: client_id,
                    tx: out_tx,
                })
                .is_err()
            {
                break;
            }
            wake.wake();

            let cmd_tx_c = cmd_tx.clone();
            let wake_c = std::sync::Arc::clone(&wake);
            tokio::spawn(async move {
                let (mut rd, mut wr) = stream.into_split();
                let write_task = tokio::spawn(async move {
                    while let Some(frame) = out_rx.recv().await {
                        if write_framed_packet(&mut wr, &frame).await.is_err() {
                            break;
                        }
                    }
                });

                while let Ok(Some(raw)) = read_framed_packet(&mut rd, MAX_C2S_FRAME_BYTES).await {
                    if let Some(msg) = C2SMessage::decode(&raw) {
                        if cmd_tx_c
                            .try_send(DaemonCmd::Message { id: client_id, msg })
                            .is_ok()
                        {
                            wake_c.wake();
                        }
                    }
                }

                write_task.abort();
                let _ = cmd_tx_c.send(DaemonCmd::Disconnected { id: client_id });
                wake_c.wake();
            });
        }
        Ok(())
    });

    if let Err(err) = accept_res {
        eprintln!("browser-stream daemon error: {err}");
        return 1;
    }
    0
}

#[cfg(not(unix))]
pub fn run_browser_stream_daemon() -> i32 {
    eprintln!("--browser-stream is only supported on Unix");
    1
}
