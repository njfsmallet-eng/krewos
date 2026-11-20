//! Binary wire protocol for KrewOS native 100% lossless browser streaming (`Dirty-Rects + CopyRect`).
//!
//! Each message is transmitted as:
//! - One RFC 6455 binary WebSocket frame between the browser client and Axum (`/browser/stream`).
//! - One big-endian `u32` length-prefixed frame over the internal Unix socket
//!   (`/var/lib/krewos-browser/run/stream.sock`) between Axum and `krewos --browser-stream`.

use std::io;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use super::diff::CopyRectOp;

/// Maximum accepted Server->Client frame payload (16 MiB — covers 4K lossless PNG snapshots).
pub const MAX_S2C_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// Maximum accepted Client->Server frame payload (256 KiB — covers clipboard pastes + input).
pub const MAX_C2S_FRAME_BYTES: usize = 256 * 1024;

/// Minimum/maximum supported remote X11 viewport dimensions.
pub const MIN_VIEWPORT_WIDTH: u16 = 320;
pub const MIN_VIEWPORT_HEIGHT: u16 = 240;
pub const MAX_VIEWPORT_WIDTH: u16 = 3840;
pub const MAX_VIEWPORT_HEIGHT: u16 = 2160;

// Server -> Client message tags
pub const TAG_S2C_FRAME_BATCH: u8 = 0x01;
pub const TAG_S2C_CURSOR: u8 = 0x03;
pub const TAG_S2C_CLIPBOARD: u8 = 0x04;
pub const TAG_S2C_SERVER_INFO: u8 = 0x05;

// FrameBatch sub-operation tags
pub const FRAME_OP_COPY_RECT: u8 = 0x01;
pub const FRAME_OP_RECT_PNG: u8 = 0x02;

// Client -> Server message tags
pub const TAG_C2S_CLIENT_HELLO: u8 = 0x10;
pub const TAG_C2S_RESIZE: u8 = 0x11;
pub const TAG_C2S_MOUSE_MOVE: u8 = 0x12;
pub const TAG_C2S_MOUSE_BUTTON: u8 = 0x13;
pub const TAG_C2S_WHEEL: u8 = 0x14;
pub const TAG_C2S_KEY_EVENT: u8 = 0x15;
pub const TAG_C2S_CLIPBOARD_SET: u8 = 0x16;
pub const TAG_C2S_REQUEST_FULL_FRAME: u8 = 0x17;
pub const TAG_C2S_FRAME_ACK: u8 = 0x18;

/// Clamp viewport dimensions to `[320..=3840]` × `[240..=2160]` and round down to even integers
/// for clean XRandR mode timing.
pub fn clamp_even_dimensions(width: u16, height: u16) -> (u16, u16) {
    let w = width.clamp(MIN_VIEWPORT_WIDTH, MAX_VIEWPORT_WIDTH) & !1;
    let h = height.clamp(MIN_VIEWPORT_HEIGHT, MAX_VIEWPORT_HEIGHT) & !1;
    (w.max(MIN_VIEWPORT_WIDTH), h.max(MIN_VIEWPORT_HEIGHT))
}

/// Apply an optional display scale factor (`1.0..=2.0`) to logical CSS viewport dimensions and
/// clamp the resulting physical X11 dimensions to valid even bounds.
pub fn scale_and_clamp_dimensions(css_w: u16, css_h: u16, scale_factor: f32) -> (u16, u16) {
    let s = if scale_factor.is_finite() {
        scale_factor.clamp(1.0, 2.0)
    } else {
        1.0
    };
    let scaled_w = ((f32::from(css_w) * s).round()).clamp(0.0, f32::from(u16::MAX)) as u16;
    let scaled_h = ((f32::from(css_h) * s).round()).clamp(0.0, f32::from(u16::MAX)) as u16;
    clamp_even_dimensions(scaled_w, scaled_h)
}

/// Parse an optional `KREWOS_BROWSER_SCALE_FACTOR` value into `(scale_f32, scale_milli)`.
pub fn parse_scale_factor(raw: Option<&str>) -> (f32, u16) {
    let scale = raw
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .map(|v| v.clamp(1.0, 2.0))
        .unwrap_or(1.0);
    let milli = (scale * 1000.0).round().clamp(1000.0, 2000.0) as u16;
    (f32::from(milli) / 1000.0, milli)
}

/// Encode a sub-rectangle `(x, y, width, height)` of an X11 `BGRX` (`B, G, R, X` 4-byte LE)
/// framebuffer directly into a fast 100% lossless PNG (`CompressionType::Fast` / `fdeflate` + `Sub`).
pub fn encode_bgrx_rect_to_fast_png(
    bgrx: &[u8],
    stride: usize,
    x: u16,
    y: u16,
    width: u16,
    height: u16,
    rgb_scratch: &mut Vec<u8>,
) -> Result<Vec<u8>, String> {
    use image::ImageEncoder as _;
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};

    let rx = usize::from(x);
    let ry = usize::from(y);
    let rw = usize::from(width);
    let rh = usize::from(height);
    if rw == 0 || rh == 0 {
        return Err("empty PNG rectangle".to_string());
    }
    let rect_row_bytes = rw.checked_mul(4).ok_or("image row overflow")?;
    let x_byte_off = rx.checked_mul(4).ok_or("x offset overflow")?;
    let row_end = x_byte_off
        .checked_add(rect_row_bytes)
        .ok_or("row end overflow")?;
    if stride < row_end {
        return Err("invalid BGRX stride for sub-rectangle".to_string());
    }
    let last_row_end = stride
        .checked_mul(ry + rh - 1)
        .and_then(|v| v.checked_add(row_end))
        .ok_or("image buffer size overflow")?;
    if bgrx.len() < last_row_end {
        return Err("truncated BGRX buffer".to_string());
    }

    rgb_scratch.clear();
    let rgb_len = rw * rh * 3;
    if rgb_scratch.capacity() < rgb_len {
        rgb_scratch.reserve(rgb_len - rgb_scratch.capacity());
    }
    for row_idx in ry..(ry + rh) {
        let start = row_idx * stride + x_byte_off;
        let row = &bgrx[start..start + rect_row_bytes];
        for px in row.as_chunks::<4>().0 {
            rgb_scratch.push(px[2]); // R
            rgb_scratch.push(px[1]); // G
            rgb_scratch.push(px[0]); // B
        }
    }

    let mut out = Vec::with_capacity((rw * rh) / 4 + 512);
    let encoder = PngEncoder::new_with_quality(&mut out, CompressionType::Fast, FilterType::Sub);
    encoder
        .write_image(
            rgb_scratch,
            u32::from(width),
            u32::from(height),
            image::ExtendedColorType::Rgb8,
        )
        .map_err(|e| format!("PNG encode failed: {e}"))?;
    Ok(out)
}

/// Atomic lossless draw operation inside a [`S2CMessage::FrameBatch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameOp {
    CopyRect(CopyRectOp),
    RectPng {
        x: u16,
        y: u16,
        width: u16,
        height: u16,
        png_bytes: Vec<u8>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum S2CMessage {
    FrameBatch {
        frame_id: u32,
        screen_w: u16,
        screen_h: u16,
        ops: Vec<FrameOp>,
    },
    Cursor {
        width: u16,
        height: u16,
        xhot: u16,
        yhot: u16,
        rgba: Vec<u8>,
    },
    Clipboard(String),
    ServerInfo {
        width: u16,
        height: u16,
        scale_milli: u16,
    },
}

impl S2CMessage {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Self::FrameBatch {
                frame_id,
                screen_w,
                screen_h,
                ops,
            } => {
                let extra: usize = ops
                    .iter()
                    .map(|op| match op {
                        FrameOp::CopyRect(_) => 13,
                        FrameOp::RectPng { png_bytes, .. } => 13 + png_bytes.len(),
                    })
                    .sum();
                let count = ops.len().min(u16::MAX as usize);
                let mut out = Vec::with_capacity(11 + extra);
                out.push(TAG_S2C_FRAME_BATCH);
                out.extend_from_slice(&frame_id.to_be_bytes());
                out.extend_from_slice(&screen_w.to_be_bytes());
                out.extend_from_slice(&screen_h.to_be_bytes());
                out.extend_from_slice(&(count as u16).to_be_bytes());
                for op in ops.iter().take(count) {
                    match op {
                        FrameOp::CopyRect(c) => {
                            out.push(FRAME_OP_COPY_RECT);
                            out.extend_from_slice(&c.src_x.to_be_bytes());
                            out.extend_from_slice(&c.src_y.to_be_bytes());
                            out.extend_from_slice(&c.dst_x.to_be_bytes());
                            out.extend_from_slice(&c.dst_y.to_be_bytes());
                            out.extend_from_slice(&c.width.to_be_bytes());
                            out.extend_from_slice(&c.height.to_be_bytes());
                        }
                        FrameOp::RectPng {
                            x,
                            y,
                            width,
                            height,
                            png_bytes,
                        } => {
                            out.push(FRAME_OP_RECT_PNG);
                            out.extend_from_slice(&x.to_be_bytes());
                            out.extend_from_slice(&y.to_be_bytes());
                            out.extend_from_slice(&width.to_be_bytes());
                            out.extend_from_slice(&height.to_be_bytes());
                            out.extend_from_slice(&(png_bytes.len() as u32).to_be_bytes());
                            out.extend_from_slice(png_bytes);
                        }
                    }
                }
                out
            }
            Self::Cursor {
                width,
                height,
                xhot,
                yhot,
                rgba,
            } => {
                let mut out = Vec::with_capacity(9 + rgba.len());
                out.push(TAG_S2C_CURSOR);
                out.extend_from_slice(&width.to_be_bytes());
                out.extend_from_slice(&height.to_be_bytes());
                out.extend_from_slice(&xhot.to_be_bytes());
                out.extend_from_slice(&yhot.to_be_bytes());
                out.extend_from_slice(rgba);
                out
            }
            Self::Clipboard(text) => {
                let bytes = text.as_bytes();
                let mut out = Vec::with_capacity(1 + bytes.len());
                out.push(TAG_S2C_CLIPBOARD);
                out.extend_from_slice(bytes);
                out
            }
            Self::ServerInfo {
                width,
                height,
                scale_milli,
            } => {
                let mut out = Vec::with_capacity(7);
                out.push(TAG_S2C_SERVER_INFO);
                out.extend_from_slice(&width.to_be_bytes());
                out.extend_from_slice(&height.to_be_bytes());
                out.extend_from_slice(&scale_milli.to_be_bytes());
                out
            }
        }
    }

    pub fn decode(raw: &[u8]) -> Option<Self> {
        let (&tag, rest) = raw.split_first()?;
        match tag {
            TAG_S2C_FRAME_BATCH => {
                if rest.len() < 10 {
                    return None;
                }
                let frame_id = u32::from_be_bytes([rest[0], rest[1], rest[2], rest[3]]);
                let screen_w = u16::from_be_bytes([rest[4], rest[5]]);
                let screen_h = u16::from_be_bytes([rest[6], rest[7]]);
                let op_count = usize::from(u16::from_be_bytes([rest[8], rest[9]]));
                let mut cursor = &rest[10..];
                let mut ops = Vec::with_capacity(op_count.min(256));
                for _ in 0..op_count {
                    let (&op_tag, body) = cursor.split_first()?;
                    match op_tag {
                        FRAME_OP_COPY_RECT => {
                            if body.len() < 12 {
                                return None;
                            }
                            ops.push(FrameOp::CopyRect(CopyRectOp {
                                src_x: u16::from_be_bytes([body[0], body[1]]),
                                src_y: u16::from_be_bytes([body[2], body[3]]),
                                dst_x: u16::from_be_bytes([body[4], body[5]]),
                                dst_y: u16::from_be_bytes([body[6], body[7]]),
                                width: u16::from_be_bytes([body[8], body[9]]),
                                height: u16::from_be_bytes([body[10], body[11]]),
                            }));
                            cursor = &body[12..];
                        }
                        FRAME_OP_RECT_PNG => {
                            if body.len() < 12 {
                                return None;
                            }
                            let x = u16::from_be_bytes([body[0], body[1]]);
                            let y = u16::from_be_bytes([body[2], body[3]]);
                            let width = u16::from_be_bytes([body[4], body[5]]);
                            let height = u16::from_be_bytes([body[6], body[7]]);
                            let png_len =
                                u32::from_be_bytes([body[8], body[9], body[10], body[11]]) as usize;
                            if body.len() < 12 + png_len {
                                return None;
                            }
                            ops.push(FrameOp::RectPng {
                                x,
                                y,
                                width,
                                height,
                                png_bytes: body[12..12 + png_len].to_vec(),
                            });
                            cursor = &body[12 + png_len..];
                        }
                        _ => return None,
                    }
                }
                if !cursor.is_empty() {
                    return None;
                }
                Some(Self::FrameBatch {
                    frame_id,
                    screen_w,
                    screen_h,
                    ops,
                })
            }
            TAG_S2C_CURSOR => {
                if rest.len() < 8 {
                    return None;
                }
                let width = u16::from_be_bytes([rest[0], rest[1]]);
                let height = u16::from_be_bytes([rest[2], rest[3]]);
                let xhot = u16::from_be_bytes([rest[4], rest[5]]);
                let yhot = u16::from_be_bytes([rest[6], rest[7]]);
                let expected = (width as usize)
                    .checked_mul(height as usize)?
                    .checked_mul(4)?;
                if rest.len() != 8 + expected {
                    return None;
                }
                Some(Self::Cursor {
                    width,
                    height,
                    xhot,
                    yhot,
                    rgba: rest[8..].to_vec(),
                })
            }
            TAG_S2C_CLIPBOARD => {
                let text = std::str::from_utf8(rest).ok()?.to_string();
                Some(Self::Clipboard(text))
            }
            TAG_S2C_SERVER_INFO => {
                if rest.len() < 6 {
                    return None;
                }
                Some(Self::ServerInfo {
                    width: u16::from_be_bytes([rest[0], rest[1]]),
                    height: u16::from_be_bytes([rest[2], rest[3]]),
                    scale_milli: u16::from_be_bytes([rest[4], rest[5]]),
                })
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum C2SMessage {
    ClientHello {
        width: u16,
        height: u16,
    },
    Resize {
        width: u16,
        height: u16,
    },
    MouseMove {
        x: u16,
        y: u16,
    },
    MouseButton {
        button: u8,
        down: bool,
        x: u16,
        y: u16,
    },
    Wheel {
        x: u16,
        y: u16,
        steps_x: i16,
        steps_y: i16,
    },
    KeyEvent {
        down: bool,
        keysym: u32,
        code: String,
    },
    ClipboardSet(String),
    RequestFullFrame,
    FrameAck {
        frame_id: u32,
    },
}

impl C2SMessage {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Self::ClientHello { width, height } => {
                let mut out = Vec::with_capacity(5);
                out.push(TAG_C2S_CLIENT_HELLO);
                out.extend_from_slice(&width.to_be_bytes());
                out.extend_from_slice(&height.to_be_bytes());
                out
            }
            Self::Resize { width, height } => {
                let mut out = Vec::with_capacity(5);
                out.push(TAG_C2S_RESIZE);
                out.extend_from_slice(&width.to_be_bytes());
                out.extend_from_slice(&height.to_be_bytes());
                out
            }
            Self::MouseMove { x, y } => {
                let mut out = Vec::with_capacity(5);
                out.push(TAG_C2S_MOUSE_MOVE);
                out.extend_from_slice(&x.to_be_bytes());
                out.extend_from_slice(&y.to_be_bytes());
                out
            }
            Self::MouseButton { button, down, x, y } => {
                let mut out = Vec::with_capacity(7);
                out.push(TAG_C2S_MOUSE_BUTTON);
                out.push(*button);
                out.push(u8::from(*down));
                out.extend_from_slice(&x.to_be_bytes());
                out.extend_from_slice(&y.to_be_bytes());
                out
            }
            Self::Wheel {
                x,
                y,
                steps_x,
                steps_y,
            } => {
                let mut out = Vec::with_capacity(9);
                out.push(TAG_C2S_WHEEL);
                out.extend_from_slice(&x.to_be_bytes());
                out.extend_from_slice(&y.to_be_bytes());
                out.extend_from_slice(&steps_x.to_be_bytes());
                out.extend_from_slice(&steps_y.to_be_bytes());
                out
            }
            Self::KeyEvent { down, keysym, code } => {
                let code_bytes = code.as_bytes();
                let code_len = code_bytes.len().min(64);
                let mut out = Vec::with_capacity(7 + code_len);
                out.push(TAG_C2S_KEY_EVENT);
                out.push(u8::from(*down));
                out.extend_from_slice(&keysym.to_be_bytes());
                out.push(code_len as u8);
                out.extend_from_slice(&code_bytes[..code_len]);
                out
            }
            Self::ClipboardSet(text) => {
                let bytes = text.as_bytes();
                let mut out = Vec::with_capacity(1 + bytes.len());
                out.push(TAG_C2S_CLIPBOARD_SET);
                out.extend_from_slice(bytes);
                out
            }
            Self::RequestFullFrame => vec![TAG_C2S_REQUEST_FULL_FRAME],
            Self::FrameAck { frame_id } => {
                let mut out = Vec::with_capacity(5);
                out.push(TAG_C2S_FRAME_ACK);
                out.extend_from_slice(&frame_id.to_be_bytes());
                out
            }
        }
    }

    pub fn decode(raw: &[u8]) -> Option<Self> {
        let (&tag, rest) = raw.split_first()?;
        match tag {
            TAG_C2S_CLIENT_HELLO => {
                if rest.len() < 4 {
                    return None;
                }
                Some(Self::ClientHello {
                    width: u16::from_be_bytes([rest[0], rest[1]]),
                    height: u16::from_be_bytes([rest[2], rest[3]]),
                })
            }
            TAG_C2S_RESIZE => {
                if rest.len() < 4 {
                    return None;
                }
                Some(Self::Resize {
                    width: u16::from_be_bytes([rest[0], rest[1]]),
                    height: u16::from_be_bytes([rest[2], rest[3]]),
                })
            }
            TAG_C2S_MOUSE_MOVE => {
                if rest.len() < 4 {
                    return None;
                }
                Some(Self::MouseMove {
                    x: u16::from_be_bytes([rest[0], rest[1]]),
                    y: u16::from_be_bytes([rest[2], rest[3]]),
                })
            }
            TAG_C2S_MOUSE_BUTTON => {
                if rest.len() < 6 {
                    return None;
                }
                Some(Self::MouseButton {
                    button: rest[0],
                    down: rest[1] != 0,
                    x: u16::from_be_bytes([rest[2], rest[3]]),
                    y: u16::from_be_bytes([rest[4], rest[5]]),
                })
            }
            TAG_C2S_WHEEL => {
                if rest.len() < 8 {
                    return None;
                }
                Some(Self::Wheel {
                    x: u16::from_be_bytes([rest[0], rest[1]]),
                    y: u16::from_be_bytes([rest[2], rest[3]]),
                    steps_x: i16::from_be_bytes([rest[4], rest[5]]),
                    steps_y: i16::from_be_bytes([rest[6], rest[7]]),
                })
            }
            TAG_C2S_KEY_EVENT => {
                if rest.len() < 6 {
                    return None;
                }
                let down = rest[0] != 0;
                let keysym = u32::from_be_bytes([rest[1], rest[2], rest[3], rest[4]]);
                let code_len = rest[5] as usize;
                if rest.len() < 6 + code_len {
                    return None;
                }
                let code = std::str::from_utf8(&rest[6..6 + code_len])
                    .ok()?
                    .to_string();
                Some(Self::KeyEvent { down, keysym, code })
            }
            TAG_C2S_CLIPBOARD_SET => {
                let text = std::str::from_utf8(rest).ok()?.to_string();
                Some(Self::ClipboardSet(text))
            }
            TAG_C2S_REQUEST_FULL_FRAME => Some(Self::RequestFullFrame),
            TAG_C2S_FRAME_ACK => {
                if rest.len() < 4 {
                    return None;
                }
                Some(Self::FrameAck {
                    frame_id: u32::from_be_bytes([rest[0], rest[1], rest[2], rest[3]]),
                })
            }
            _ => None,
        }
    }
}

/// Write a single big-endian `u32` length-prefixed binary packet in one contiguous write.
pub async fn write_framed_packet<W: AsyncWrite + Unpin>(
    writer: &mut W,
    payload: &[u8],
) -> io::Result<()> {
    let len = u32::try_from(payload.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "frame exceeds u32"))?;
    let mut buf = Vec::with_capacity(4 + payload.len());
    buf.extend_from_slice(&len.to_be_bytes());
    buf.extend_from_slice(payload);
    writer.write_all(&buf).await?;
    writer.flush().await
}

/// Read a single big-endian `u32` length-prefixed binary packet bounded by `max_len`.
/// Returns `Ok(None)` on clean EOF before the header begins.
pub async fn read_framed_packet<R: AsyncRead + Unpin>(
    reader: &mut R,
    max_len: usize,
) -> io::Result<Option<Vec<u8>>> {
    let mut header = [0u8; 4];
    match reader.read_exact(&mut header).await {
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(err) => return Err(err),
    }
    let len = u32::from_be_bytes(header) as usize;
    if len == 0 || len > max_len {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid framed packet length: {len} (max {max_len})"),
        ));
    }
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload).await?;
    Ok(Some(payload))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_and_scale_dimensions_enforce_bounds_and_parity() {
        assert_eq!(clamp_even_dimensions(100, 100), (320, 240));
        assert_eq!(clamp_even_dimensions(1365, 769), (1364, 768));
        assert_eq!(clamp_even_dimensions(5000, 3000), (3840, 2160));
        assert_eq!(scale_and_clamp_dimensions(1280, 800, 1.0), (1280, 800));
        assert_eq!(scale_and_clamp_dimensions(1280, 800, 1.5), (1920, 1200));
        assert_eq!(scale_and_clamp_dimensions(2560, 1440, 2.0), (3840, 2160));
        assert_eq!(parse_scale_factor(None), (1.0, 1000));
        assert_eq!(parse_scale_factor(Some("1.25")), (1.25, 1250));
        assert_eq!(parse_scale_factor(Some("5.0")), (2.0, 2000));
    }

    #[test]
    fn s2c_and_c2s_messages_round_trip_cleanly() {
        let s2c_samples = [
            S2CMessage::FrameBatch {
                frame_id: 42,
                screen_w: 1920,
                screen_h: 1080,
                ops: vec![
                    FrameOp::CopyRect(CopyRectOp {
                        src_x: 160,
                        src_y: 120,
                        dst_x: 160,
                        dst_y: 80,
                        width: 1744,
                        height: 960,
                    }),
                    FrameOp::RectPng {
                        x: 160,
                        y: 1040,
                        width: 1744,
                        height: 40,
                        png_bytes: vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a],
                    },
                ],
            },
            S2CMessage::Cursor {
                width: 2,
                height: 2,
                xhot: 1,
                yhot: 0,
                rgba: vec![255; 16],
            },
            S2CMessage::Clipboard("Bonjour café €".to_string()),
            S2CMessage::ServerInfo {
                width: 1920,
                height: 1080,
                scale_milli: 1250,
            },
        ];
        for msg in s2c_samples {
            let enc = msg.encode();
            let dec = S2CMessage::decode(&enc).expect("valid s2c decode");
            assert_eq!(dec, msg);
        }

        let c2s_samples = [
            C2SMessage::ClientHello {
                width: 1440,
                height: 900,
            },
            C2SMessage::Resize {
                width: 2058,
                height: 958,
            },
            C2SMessage::MouseMove { x: 512, y: 384 },
            C2SMessage::MouseButton {
                button: 1,
                down: true,
                x: 512,
                y: 384,
            },
            C2SMessage::Wheel {
                x: 600,
                y: 400,
                steps_x: -1,
                steps_y: 3,
            },
            C2SMessage::KeyEvent {
                down: true,
                keysym: 0x00e9,
                code: "Digit2".to_string(),
            },
            C2SMessage::ClipboardSet("hello world".to_string()),
            C2SMessage::RequestFullFrame,
            C2SMessage::FrameAck { frame_id: 99 },
        ];
        for msg in c2s_samples {
            let enc = msg.encode();
            let dec = C2SMessage::decode(&enc).expect("valid c2s decode");
            assert_eq!(dec, msg);
        }
    }

    #[test]
    fn encode_bgrx_rect_to_fast_png_preserves_subrect_rgb_channel_order() {
        // 4x4 BGRX image where (2,1) is red (R=255,G=0,B=0) and (3,2) is blue (R=0,G=0,B=255).
        let mut bgrx = vec![0u8; 4 * 4 * 4];
        let set_rgb = |buf: &mut [u8], x: usize, y: usize, r: u8, g: u8, b: u8| {
            let off = (y * 4 + x) * 4;
            buf[off] = b;
            buf[off + 1] = g;
            buf[off + 2] = r;
            buf[off + 3] = 255;
        };
        set_rgb(&mut bgrx, 2, 1, 255, 0, 0);
        set_rgb(&mut bgrx, 3, 2, 0, 0, 255);

        let mut scratch = Vec::new();
        let png = encode_bgrx_rect_to_fast_png(&bgrx, 16, 2, 1, 2, 2, &mut scratch)
            .expect("sub-rect png encode");
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        let decoded = image::load_from_memory(&png).expect("png decode").to_rgb8();
        assert_eq!(decoded.dimensions(), (2, 2));
        assert_eq!(decoded.get_pixel(0, 0).0, [255, 0, 0]);
        assert_eq!(decoded.get_pixel(1, 1).0, [0, 0, 255]);
    }

    #[tokio::test]
    async fn framed_packet_round_trips_and_enforces_size_limit() {
        let (mut a, mut b) = tokio::io::duplex(4096);
        let payload = b"krewos-lossless-browser-stream";
        write_framed_packet(&mut a, payload).await.expect("write");
        let got = read_framed_packet(&mut b, 1024)
            .await
            .expect("read")
            .expect("packet");
        assert_eq!(got, payload);

        write_framed_packet(&mut a, &[0u8; 64])
            .await
            .expect("write oversized");
        let err = read_framed_packet(&mut b, 32).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }
}
