//! Bounded LSP JSON-RPC `Content-Length` framing, `file://` URI codecs, and UTF-16 / symbol
//! position resolution.

use std::path::{Path, PathBuf};

use serde_json::Value;
use thiserror::Error;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::workspace_edit::{normalize_newlines, split_logical_lines};

/// Maximum accepted JSON-RPC payload size on an LSP `stdio` stream (`8 MiB`).
pub const MAX_LSP_FRAME_BYTES: usize = 8 * 1024 * 1024;
const MAX_LSP_HEADER_LINE_BYTES: usize = 4096;
const MAX_LSP_HEADERS: usize = 32;
const PREVIEW_LINE_MAX_CHARS: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum LspProtocolError {
    #[error("lsp stream io error: {0}")]
    Io(String),
    #[error("invalid lsp header: {0}")]
    InvalidHeader(String),
    #[error("missing Content-Length header in lsp message")]
    MissingContentLength,
    #[error("lsp frame length {len} exceeds maximum {max} bytes")]
    FrameTooLarge { len: usize, max: usize },
    #[error("invalid lsp json payload: {0}")]
    InvalidJson(String),
    #[error("invalid file uri: {0}")]
    InvalidUri(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedLspPosition {
    /// 0-indexed line number for LSP wire requests.
    pub line_0: u32,
    /// 0-indexed UTF-16 code unit offset on `line_0` for LSP wire requests.
    pub col_utf16: u32,
    /// Resolved 1-indexed line number (may differ by `±2` when `symbol` matched an adjacent line).
    pub line_1: usize,
    /// Resolved 1-indexed Unicode scalar (`char`) column on `line_1`.
    pub col_1: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PositionResolveError {
    pub code: &'static str,
    pub detail: String,
    pub line_preview: Option<String>,
}

/// Serialize `msg` as a `Content-Length` framed JSON-RPC message.
pub async fn write_lsp_message<W: AsyncWrite + Unpin>(
    writer: &mut W,
    msg: &Value,
) -> Result<(), LspProtocolError> {
    let payload =
        serde_json::to_vec(msg).map_err(|e| LspProtocolError::InvalidJson(e.to_string()))?;
    if payload.len() > MAX_LSP_FRAME_BYTES {
        return Err(LspProtocolError::FrameTooLarge {
            len: payload.len(),
            max: MAX_LSP_FRAME_BYTES,
        });
    }
    let header = format!("Content-Length: {}\r\n\r\n", payload.len());
    writer
        .write_all(header.as_bytes())
        .await
        .map_err(|e| LspProtocolError::Io(e.to_string()))?;
    writer
        .write_all(&payload)
        .await
        .map_err(|e| LspProtocolError::Io(e.to_string()))?;
    writer
        .flush()
        .await
        .map_err(|e| LspProtocolError::Io(e.to_string()))
}

async fn read_bounded_header_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<Vec<u8>>, LspProtocolError> {
    let mut acc = Vec::new();
    loop {
        let buf = reader
            .fill_buf()
            .await
            .map_err(|e| LspProtocolError::Io(e.to_string()))?;
        if buf.is_empty() {
            if acc.is_empty() {
                return Ok(None);
            }
            return Err(LspProtocolError::InvalidHeader(
                "unexpected EOF inside header".to_string(),
            ));
        }
        if let Some(nl_idx) = buf.iter().position(|&b| b == b'\n') {
            let take = nl_idx + 1;
            if acc.len() + take > max_bytes {
                return Err(LspProtocolError::InvalidHeader(
                    "header line exceeds byte ceiling".to_string(),
                ));
            }
            acc.extend_from_slice(&buf[..take]);
            reader.consume(take);
            return Ok(Some(acc));
        }
        let len = buf.len();
        if acc.len() + len > max_bytes {
            return Err(LspProtocolError::InvalidHeader(
                "header line exceeds byte ceiling".to_string(),
            ));
        }
        acc.extend_from_slice(buf);
        reader.consume(len);
    }
}

/// Read a single `Content-Length` framed JSON-RPC message (`Ok(None)` on clean EOF).
pub async fn read_lsp_message<R: AsyncBufRead + Unpin>(
    reader: &mut R,
) -> Result<Option<Value>, LspProtocolError> {
    let mut content_length: Option<usize> = None;
    let mut headers_seen = 0usize;

    loop {
        let Some(raw_line) = read_bounded_header_line(reader, MAX_LSP_HEADER_LINE_BYTES).await?
        else {
            if headers_seen == 0 {
                return Ok(None);
            }
            return Err(LspProtocolError::InvalidHeader(
                "unexpected EOF before end of headers".to_string(),
            ));
        };

        let trimmed = raw_line
            .strip_suffix(b"\r\n")
            .or_else(|| raw_line.strip_suffix(b"\n"))
            .unwrap_or(&raw_line);

        if trimmed.is_empty() {
            if headers_seen == 0 {
                continue;
            }
            break;
        }

        headers_seen += 1;
        if headers_seen > MAX_LSP_HEADERS {
            return Err(LspProtocolError::InvalidHeader(
                "too many header lines in lsp message".to_string(),
            ));
        }

        let line_str = std::str::from_utf8(trimmed)
            .map_err(|_| LspProtocolError::InvalidHeader("non-ascii lsp header".to_string()))?;
        let Some((name, val)) = line_str.split_once(':') else {
            return Err(LspProtocolError::InvalidHeader(format!(
                "malformed header line: {line_str:?}"
            )));
        };
        if name.trim().eq_ignore_ascii_case("content-length") {
            let parsed = val.trim().parse::<usize>().map_err(|_| {
                LspProtocolError::InvalidHeader(format!("invalid Content-Length value: {val:?}"))
            })?;
            if parsed > MAX_LSP_FRAME_BYTES {
                return Err(LspProtocolError::FrameTooLarge {
                    len: parsed,
                    max: MAX_LSP_FRAME_BYTES,
                });
            }
            content_length = Some(parsed);
        }
    }

    let Some(len) = content_length else {
        return Err(LspProtocolError::MissingContentLength);
    };

    let mut body = vec![0u8; len];
    reader
        .read_exact(&mut body)
        .await
        .map_err(|e| LspProtocolError::Io(e.to_string()))?;

    let parsed =
        serde_json::from_slice(&body).map_err(|e| LspProtocolError::InvalidJson(e.to_string()))?;
    Ok(Some(parsed))
}

fn is_uri_unreserved(b: u8) -> bool {
    matches!(
        b,
        b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~'
    )
}

/// Convert an absolute filesystem path to an RFC 8089 `file://` URI.
pub fn file_path_to_uri(path: &Path) -> Result<String, LspProtocolError> {
    if !path.is_absolute() {
        return Err(LspProtocolError::InvalidUri(format!(
            "path must be absolute: {}",
            path.display()
        )));
    }
    #[cfg(unix)]
    let raw_bytes: &[u8] = std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str());
    #[cfg(not(unix))]
    let raw_bytes: &[u8] = path
        .to_str()
        .ok_or_else(|| LspProtocolError::InvalidUri("non-utf8 path".to_string()))?
        .as_bytes();

    let mut out = String::with_capacity(7 + raw_bytes.len());
    out.push_str("file://");
    for &b in raw_bytes {
        if b == b'/' || is_uri_unreserved(b) {
            out.push(char::from(b));
        } else {
            use std::fmt::Write;
            let _ = write!(&mut out, "%{b:02X}");
        }
    }
    Ok(out)
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Decode a `file://` URI back into an absolute [`PathBuf`].
pub fn uri_to_file_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let path_part = if let Some(after_host) = rest.strip_prefix("localhost/") {
        format!("/{after_host}")
    } else if rest.starts_with('/') {
        rest.to_string()
    } else {
        return None;
    };
    let clean = path_part
        .split(['?', '#'])
        .next()
        .unwrap_or(path_part.as_str());
    let bytes = clean.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = hex_val(bytes[i + 1])?;
            let lo = hex_val(bytes[i + 2])?;
            let byte = (hi << 4) | lo;
            if byte == 0 {
                return None;
            }
            decoded.push(byte);
            i += 3;
        } else {
            if bytes[i] == 0 {
                return None;
            }
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    #[cfg(unix)]
    let path = {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        PathBuf::from(OsString::from_vec(decoded))
    };
    #[cfg(not(unix))]
    let path = PathBuf::from(String::from_utf8(decoded).ok()?);

    path.is_absolute().then_some(path)
}

fn is_ident_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_' || ch == '$'
}

fn find_symbol_byte_offsets(line: &str, sym: &str, require_word_boundary: bool) -> Vec<usize> {
    if sym.is_empty() {
        return Vec::new();
    }
    let sym_starts_ident = sym.chars().next().is_some_and(is_ident_char);
    let sym_ends_ident = sym.chars().next_back().is_some_and(is_ident_char);

    let mut offsets = Vec::new();
    let mut search_from = 0usize;
    while let Some(rel) = line[search_from..].find(sym) {
        let start = search_from + rel;
        let end = start + sym.len();
        let boundary_ok = if require_word_boundary {
            let prev_ok = if sym_starts_ident {
                !line[..start].chars().next_back().is_some_and(is_ident_char)
            } else {
                true
            };
            let next_ok = if sym_ends_ident {
                !line[end..].chars().next().is_some_and(is_ident_char)
            } else {
                true
            };
            prev_ok && next_ok
        } else {
            true
        };
        if boundary_ok {
            offsets.push(start);
        }
        let step = line[start..].chars().next().map_or(1, char::len_utf8);
        search_from = start + step;
    }
    offsets
}

fn pick_best_offset(line: &str, offsets: &[usize], column_1_based: Option<usize>) -> Option<usize> {
    let first = *offsets.first()?;
    let Some(target_col_1) = column_1_based else {
        return Some(first);
    };
    offsets.iter().copied().min_by_key(|&byte_off| {
        let col_1 = line[..byte_off].chars().count() + 1;
        col_1.abs_diff(target_col_1)
    })
}

fn position_from_byte_offset(line_idx: usize, line: &str, byte_off: usize) -> ResolvedLspPosition {
    let prefix = &line[..byte_off];
    let col_utf16 = u32::try_from(prefix.encode_utf16().count()).unwrap_or(u32::MAX);
    let col_1 = prefix.chars().count() + 1;
    ResolvedLspPosition {
        line_0: u32::try_from(line_idx).unwrap_or(u32::MAX),
        col_utf16,
        line_1: line_idx + 1,
        col_1,
    }
}

/// Resolve LLM-friendly `(line 1-based, optional column 1-based, optional symbol)` into LSP
/// `(line 0-based, UTF-16 character offset)` with `±2` line symbol tolerance and identifier
/// word-boundary preference.
pub fn resolve_lsp_position(
    text: &str,
    line_1_based: usize,
    column_1_based: Option<usize>,
    symbol: Option<&str>,
) -> Result<ResolvedLspPosition, PositionResolveError> {
    let normalized = normalize_newlines(text);
    let mut lines = split_logical_lines(&normalized);
    if lines.is_empty() {
        lines.push("");
    }
    if line_1_based == 0 || line_1_based > lines.len() {
        return Err(PositionResolveError {
            code: "line_out_of_range",
            detail: format!(
                "line {line_1_based} is out of range (file has {} line(s))",
                lines.len()
            ),
            line_preview: None,
        });
    }

    let base_idx = line_1_based - 1;
    if let Some(sym) = symbol.map(str::trim).filter(|s| !s.is_empty()) {
        let mut candidate_indices = Vec::with_capacity(5);
        candidate_indices.push(base_idx);
        for delta in [1usize, 2usize] {
            if let Some(up) = base_idx.checked_sub(delta) {
                candidate_indices.push(up);
            }
            let down = base_idx + delta;
            if down < lines.len() {
                candidate_indices.push(down);
            }
        }

        for require_boundary in [true, false] {
            for &idx in &candidate_indices {
                let line_str = lines[idx];
                let offsets = find_symbol_byte_offsets(line_str, sym, require_boundary);
                if let Some(byte_off) = pick_best_offset(line_str, &offsets, column_1_based) {
                    return Ok(position_from_byte_offset(idx, line_str, byte_off));
                }
            }
        }

        if column_1_based.is_none() {
            let preview: String = lines[base_idx]
                .chars()
                .take(PREVIEW_LINE_MAX_CHARS)
                .collect();
            return Err(PositionResolveError {
                code: "symbol_not_found",
                detail: format!(
                    "symbol '{sym}' was not found on line {line_1_based} (±2 lines); inspect the file with `read_file` or pass `column`"
                ),
                line_preview: Some(format!("{line_1_based}| {preview}")),
            });
        }
    }

    let col_1 = column_1_based.unwrap_or(1).max(1);
    let line_str = lines[base_idx];
    let mut utf16_units = 0usize;
    let mut chars_taken = 0usize;
    for ch in line_str.chars().take(col_1 - 1) {
        utf16_units += ch.len_utf16();
        chars_taken += 1;
    }
    Ok(ResolvedLspPosition {
        line_0: u32::try_from(base_idx).unwrap_or(u32::MAX),
        col_utf16: u32::try_from(utf16_units).unwrap_or(u32::MAX),
        line_1: base_idx + 1,
        col_1: chars_taken + 1,
    })
}

/// Convert an LSP `(line_0, col_utf16)` back to 1-indexed `(line, char_column)`.
pub fn utf16_pos_to_1_based(text: Option<&str>, line_0: u32, col_utf16: u32) -> (usize, usize) {
    let line_idx = line_0 as usize;
    let line_1 = line_idx.saturating_add(1);
    let target_utf16 = col_utf16 as usize;

    let Some(src) = text else {
        return (line_1, target_utf16.saturating_add(1));
    };
    let normalized = normalize_newlines(src);
    let lines = split_logical_lines(&normalized);
    let Some(line_str) = lines.get(line_idx) else {
        return (line_1, target_utf16.saturating_add(1));
    };

    let mut utf16_acc = 0usize;
    let mut char_count = 0usize;
    for ch in line_str.chars() {
        let w = ch.len_utf16();
        if utf16_acc >= target_utf16 || utf16_acc + w > target_utf16 {
            break;
        }
        utf16_acc += w;
        char_count += 1;
    }
    (line_1, char_count + 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::io::BufReader;

    #[tokio::test]
    async fn lsp_framing_roundtrips_multibyte_utf8_and_rejects_oversized_frames() {
        let mut wire = Vec::new();
        let msg1 = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "textDocument/hover",
            "params": { "note": "émoji 🦀 café" }
        });
        let msg2 = json!({
            "jsonrpc": "2.0",
            "method": "initialized",
            "params": {}
        });
        write_lsp_message(&mut wire, &msg1).await.expect("write 1");
        write_lsp_message(&mut wire, &msg2).await.expect("write 2");

        let mut reader = BufReader::new(wire.as_slice());
        assert_eq!(
            read_lsp_message(&mut reader).await.expect("read 1"),
            Some(msg1)
        );
        assert_eq!(
            read_lsp_message(&mut reader).await.expect("read 2"),
            Some(msg2)
        );
        assert_eq!(read_lsp_message(&mut reader).await.expect("eof"), None);

        let oversized_header = format!(
            "Content-Type: application/vscode-jsonrpc; charset=utf-8\r\nContent-Length: {}\r\n\r\n{{}}",
            MAX_LSP_FRAME_BYTES + 1
        );
        let mut bad_reader = BufReader::new(oversized_header.as_bytes());
        let err = read_lsp_message(&mut bad_reader)
            .await
            .expect_err("oversized frame must fail");
        assert_eq!(
            err,
            LspProtocolError::FrameTooLarge {
                len: MAX_LSP_FRAME_BYTES + 1,
                max: MAX_LSP_FRAME_BYTES
            }
        );
    }

    #[test]
    fn file_uri_codec_handles_spaces_and_unicode_paths() {
        let p = Path::new("/workspace/agent-1/src/my file 🦀.rs");
        let uri = file_path_to_uri(p).expect("uri");
        assert!(uri.starts_with("file:///workspace/agent-1/src/my%20file%20"));
        let decoded = uri_to_file_path(&uri).expect("decode uri");
        assert_eq!(decoded, p);
    }

    #[test]
    fn resolve_position_handles_utf16_surrogate_pairs_word_boundaries_and_pm2_window() {
        let src = concat!(
            "// header\n",
            "let tag = \"🦀\"; let foobar = 1; let foo = compute_value(foobar);\n",
            "let next_line = 2;\n",
            "let target_on_four = run_engine();\n",
        );

        let pos = resolve_lsp_position(src, 2, None, Some("foo")).expect("resolve foo");
        assert_eq!(pos.line_0, 1);
        assert_eq!(pos.line_1, 2);
        assert_eq!(pos.col_utf16 as usize, pos.col_1 - 1 + 1);
        let (back_line, back_col) = utf16_pos_to_1_based(Some(src), pos.line_0, pos.col_utf16);
        assert_eq!((back_line, back_col), (pos.line_1, pos.col_1));

        let shifted =
            resolve_lsp_position(src, 2, None, Some("run_engine")).expect("±2 window match");
        assert_eq!(shifted.line_1, 4);
        assert_eq!(shifted.line_0, 3);

        let err = resolve_lsp_position(src, 2, None, Some("nonexistent_ident"))
            .expect_err("missing symbol");
        assert_eq!(err.code, "symbol_not_found");
        assert!(err.line_preview.is_some());
    }
}
