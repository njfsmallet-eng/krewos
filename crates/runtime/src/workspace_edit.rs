//! Pure deterministic text slicing, revision hashing, and 3-tier cascading edit engine.
//!
//! Designed for BYOK multi-model reliability ("The Harness Problem"):
//! 1. Tier 1 (`exact`): exact character-for-character match (after normalizing `\r\n` to `\n`).
//! 2. Tier 2 (`trimmed_trailing`): line-by-line match ignoring trailing spaces/tabs when unique.
//! 3. Tier 3 (`reindented`): relative block-indentation match when unique, shifting `new_text`
//!    by the exact indentation delta of the target file.
//!
//! Original file invariants (UTF-8 BOM and dominant `LF` vs `CRLF` line endings) are preserved.
//! Never guesses fuzzily via Levenshtein distance; `0` or `> 1` matches fail closed with
//! structured line diagnostics so the model can self-correct in one turn.

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

/// Maximum UTF-8 text file size accepted by `read_file`, `write_file`, `edit_file`, and `search_files` (`4 MiB`).
pub const WORKSPACE_TEXT_MAX_BYTES: usize = 4 * 1024 * 1024;

/// Default maximum line span returned by a single `read_file` call when `end_line` is omitted.
pub const READ_FILE_DEFAULT_MAX_LINES: usize = 400;

/// Hard ceiling on lines returned by a single `read_file` call.
pub const READ_FILE_HARD_MAX_LINES: usize = 800;

/// Maximum byte budget of formatted numbered lines returned by `read_file` (`64 KiB`).
pub const READ_FILE_MAX_OUTPUT_BYTES: usize = 64 * 1024;

/// Maximum atomic edit operations accepted in a single `edit_file` batch.
pub const EDIT_FILE_MAX_EDITS: usize = 32;

/// Surrounding context lines (`±4`) included around each modified region in `edit_file` snippets.
pub const EDIT_SNIPPET_CONTEXT_LINES: usize = 4;

/// Maximum byte size of the post-edit context snippet returned to the model (`16 KiB`).
pub const EDIT_SNIPPET_MAX_BYTES: usize = 16 * 1024;

/// Default maximum matches returned by `search_files`.
pub const SEARCH_FILES_DEFAULT_MAX_RESULTS: usize = 50;

/// Hard maximum matches returned by `search_files`.
pub const SEARCH_FILES_HARD_MAX_RESULTS: usize = 200;

/// Maximum directory entries returned by `list_files`.
pub const LIST_FILES_MAX_ENTRIES: usize = 500;

/// Dominant line-ending convention of a decoded text file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LineEnding {
    Lf,
    Crlf,
}

impl LineEnding {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lf => "lf",
            Self::Crlf => "crlf",
        }
    }
}

/// Errors encountered while decoding a raw byte buffer as an editable UTF-8 text file.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TextDecodeError {
    #[error("file exceeds the {WORKSPACE_TEXT_MAX_BYTES} byte limit for text operations")]
    TooLarge,
    #[error("binary files (containing NUL bytes) are not supported by text tools")]
    Binary,
    #[error("file is not valid UTF-8 text")]
    InvalidUtf8,
}

/// Decoded UTF-8 text file with preserved BOM and line-ending metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedTextFile {
    pub has_bom: bool,
    pub line_ending: LineEnding,
    /// Working text with optional UTF-8 BOM stripped and all `\r\n` normalized to `\n`.
    pub normalized_text: String,
    /// Short 12-hex-char SHA-256 revision of the original raw bytes on disk.
    pub rev: String,
}

impl DecodedTextFile {
    pub fn decode(bytes: &[u8]) -> Result<Self, TextDecodeError> {
        if bytes.len() > WORKSPACE_TEXT_MAX_BYTES {
            return Err(TextDecodeError::TooLarge);
        }
        if bytes.contains(&0) {
            return Err(TextDecodeError::Binary);
        }
        let raw_str = std::str::from_utf8(bytes).map_err(|_| TextDecodeError::InvalidUtf8)?;
        let (has_bom, body) = match raw_str.strip_prefix('\u{feff}') {
            Some(stripped) => (true, stripped),
            None => (false, raw_str),
        };
        let line_ending = detect_dominant_line_ending(body);
        let normalized_text = normalize_newlines(body);
        let rev = compute_file_rev(bytes);
        Ok(Self {
            has_bom,
            line_ending,
            normalized_text,
            rev,
        })
    }

    /// Re-encode `normalized_body` (`\n` newlines) restoring original BOM and line endings.
    pub fn encode(&self, normalized_body: &str) -> Vec<u8> {
        let with_eol = match self.line_ending {
            LineEnding::Lf => normalized_body.to_string(),
            LineEnding::Crlf => normalized_body.replace('\n', "\r\n"),
        };
        if self.has_bom {
            let mut out = Vec::with_capacity(3 + with_eol.len());
            out.extend_from_slice("\u{feff}".as_bytes());
            out.extend_from_slice(with_eol.as_bytes());
            out
        } else {
            with_eol.into_bytes()
        }
    }

    /// Re-encode a full-file replacement `caller_content` while preserving existing UTF-8 BOM
    /// and dominant CRLF line endings (unless `caller_content` already supplies explicit `\r\n`).
    pub fn encode_overwrite(&self, caller_content: &str) -> Vec<u8> {
        let (caller_bom, body) = match caller_content.strip_prefix('\u{feff}') {
            Some(stripped) => (true, stripped),
            None => (false, caller_content),
        };
        let with_eol = if body.contains("\r\n") {
            body.to_string()
        } else {
            match self.line_ending {
                LineEnding::Lf => body.to_string(),
                LineEnding::Crlf => body.replace('\n', "\r\n"),
            }
        };
        if caller_bom || self.has_bom {
            let mut out = Vec::with_capacity(3 + with_eol.len());
            out.extend_from_slice("\u{feff}".as_bytes());
            out.extend_from_slice(with_eol.as_bytes());
            out
        } else {
            with_eol.into_bytes()
        }
    }
}

/// Short 12-hex-character SHA-256 fingerprint of raw file bytes.
pub fn compute_file_rev(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(12);
    for byte in &digest[..6] {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Normalize `\r\n` sequences to `\n` while leaving standalone `\n` intact.
pub fn normalize_newlines(text: &str) -> String {
    if text.contains("\r\n") {
        text.replace("\r\n", "\n")
    } else {
        text.to_string()
    }
}

fn detect_dominant_line_ending(text: &str) -> LineEnding {
    let bytes = text.as_bytes();
    let mut crlf = 0usize;
    let mut bare_lf = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            crlf += 1;
            i += 2;
            continue;
        }
        if bytes[i] == b'\n' {
            bare_lf += 1;
        }
        i += 1;
    }
    if crlf > 0 && crlf >= bare_lf {
        LineEnding::Crlf
    } else {
        LineEnding::Lf
    }
}

/// Split `\n`-normalized text into logical lines (without trailing `\n` phantom empty line).
pub fn split_logical_lines(normalized: &str) -> Vec<&str> {
    if normalized.is_empty() {
        return Vec::new();
    }
    let body = normalized.strip_suffix('\n').unwrap_or(normalized);
    body.split('\n').collect()
}

/// Formatted slice returned by `read_file`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadSliceOutput {
    pub total_lines: usize,
    pub start_line: usize,
    pub end_line: usize,
    pub truncated: bool,
    pub content: String,
}

/// Render a 1-indexed inclusive `[start_line, end_line]` slice with line numbers (`   1 | ...`).
pub fn read_numbered_slice(
    normalized_text: &str,
    start_line: Option<usize>,
    end_line: Option<usize>,
) -> Result<ReadSliceOutput, String> {
    let start = start_line.unwrap_or(1);
    if start == 0 {
        return Err("start_line must be >= 1".to_string());
    }
    if let Some(end) = end_line
        && end < start
    {
        return Err("end_line must be >= start_line".to_string());
    }

    let lines = split_logical_lines(normalized_text);
    let total_lines = lines.len();
    if total_lines == 0 {
        return Ok(ReadSliceOutput {
            total_lines: 0,
            start_line: 0,
            end_line: 0,
            truncated: false,
            content: String::new(),
        });
    }
    if start > total_lines {
        return Ok(ReadSliceOutput {
            total_lines,
            start_line: start,
            end_line: total_lines,
            truncated: false,
            content: String::new(),
        });
    }

    let requested_end =
        end_line.unwrap_or_else(|| start.saturating_add(READ_FILE_DEFAULT_MAX_LINES - 1));
    let hard_cap_end = start.saturating_add(READ_FILE_HARD_MAX_LINES - 1);
    let clamped_end = requested_end.min(hard_cap_end).min(total_lines);
    let mut truncated = clamped_end < total_lines && end_line.is_none_or(|e| e > clamped_end);

    let width = clamped_end.max(1).ilog10() as usize + 1;
    let gutter_width = width.max(4);

    let mut out = String::new();
    let mut actual_end = start - 1;
    for (offset, &line_text) in lines[start - 1..clamped_end].iter().enumerate() {
        let line_no = start + offset;
        let prefix = if out.is_empty() {
            format!("{line_no:>gutter_width$} | ")
        } else {
            format!("\n{line_no:>gutter_width$} | ")
        };
        if out.len() + prefix.len() >= READ_FILE_MAX_OUTPUT_BYTES {
            truncated = true;
            break;
        }
        let remaining = READ_FILE_MAX_OUTPUT_BYTES - out.len() - prefix.len();
        out.push_str(&prefix);
        if line_text.len() <= remaining {
            out.push_str(line_text);
            actual_end = line_no;
        } else {
            const SUFFIX: &str = " …[line truncated]";
            let budget = remaining.saturating_sub(SUFFIX.len());
            let cut = floor_utf8_boundary(line_text, budget);
            out.push_str(&line_text[..cut]);
            if remaining >= SUFFIX.len() {
                out.push_str(SUFFIX);
            }
            actual_end = line_no;
            truncated = true;
            break;
        }
    }

    if actual_end < clamped_end {
        truncated = true;
    }

    Ok(ReadSliceOutput {
        total_lines,
        start_line: start,
        end_line: actual_end.max(start),
        truncated,
        content: out,
    })
}

fn floor_utf8_boundary(s: &str, max_bytes: usize) -> usize {
    if max_bytes >= s.len() {
        return s.len();
    }
    let mut idx = max_bytes;
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

/// Which tier of the cascading matcher resolved one edit operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchTier {
    Exact,
    TrimmedTrailing,
    Reindented,
}

impl MatchTier {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::TrimmedTrailing => "trimmed_trailing",
            Self::Reindented => "reindented",
        }
    }
}

/// One search-and-replace operation inside `edit_file`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditOperation {
    pub old_text: String,
    pub new_text: String,
    #[serde(default)]
    pub replace_all: bool,
}

/// Structured failure of `apply_edits` with self-correction diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum EditApplyError {
    #[error("edits list cannot be empty")]
    EmptyBatch,
    #[error("edits batch exceeds the maximum of {EDIT_FILE_MAX_EDITS} operations")]
    TooManyEdits,
    #[error("edit #{edit_index}: old_text cannot be empty")]
    EmptyOldText { edit_index: usize },
    #[error("edit #{edit_index}: old_text and new_text are identical")]
    IdenticalTexts { edit_index: usize },
    #[error(
        "edit #{edit_index}: old_text matched {count} locations (lines {lines_display}); include more surrounding context lines to disambiguate or set replace_all: true"
    )]
    AmbiguousMatch {
        edit_index: usize,
        count: usize,
        match_lines: Vec<usize>,
        lines_display: String,
    },
    #[error("edit #{edit_index}: old_text was not found in file")]
    NotFound {
        edit_index: usize,
        closest_match: Option<ClosestMatchHint>,
    },
}

/// Diagnostic snippet pointing to the most similar region in the file when `old_text` is not found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClosestMatchHint {
    pub start_line: usize,
    pub end_line: usize,
    pub snippet: String,
}

/// Successful result of `apply_edits` on normalized text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditApplyOutcome {
    pub updated_text: String,
    pub edits_applied: usize,
    pub match_tiers: Vec<MatchTier>,
    pub snippet: String,
}

#[derive(Debug, Clone, Copy)]
struct IndexedLine<'a> {
    text: &'a str,
    start_byte: usize,
    content_end_byte: usize,
    full_end_byte: usize,
}

fn index_lines(normalized: &str) -> Vec<IndexedLine<'_>> {
    if normalized.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut cursor = 0usize;
    for chunk in normalized.split_inclusive('\n') {
        let start_byte = cursor;
        let full_end_byte = cursor + chunk.len();
        let text = chunk.strip_suffix('\n').unwrap_or(chunk);
        let content_end_byte = start_byte + text.len();
        out.push(IndexedLine {
            text,
            start_byte,
            content_end_byte,
            full_end_byte,
        });
        cursor = full_end_byte;
    }
    out
}

fn byte_offset_to_line_number(text: &str, byte_offset: usize) -> usize {
    let clamped = byte_offset.min(text.len());
    text.as_bytes()[..clamped]
        .iter()
        .filter(|&&b| b == b'\n')
        .count()
        + 1
}

fn format_line_list(lines: &[usize]) -> String {
    let preview: Vec<String> = lines.iter().take(8).map(usize::to_string).collect();
    if lines.len() > 8 {
        format!("{}, …", preview.join(", "))
    } else {
        preview.join(", ")
    }
}

/// Shift previously recorded byte spans `(start, end)` after replacing `rep_start..rep_end` with `new_len` bytes.
fn shift_tracked_spans(
    spans: &mut Vec<(usize, usize)>,
    rep_start: usize,
    rep_end: usize,
    new_len: usize,
) {
    let old_len = rep_end.saturating_sub(rep_start);
    let new_end = rep_start + new_len;
    for (ps, pe) in spans.iter_mut() {
        if *pe <= rep_start {
            continue;
        }
        if *ps >= rep_end {
            *ps = ps.saturating_sub(old_len) + new_len;
            *pe = pe.saturating_sub(old_len) + new_len;
        } else {
            *ps = (*ps).min(rep_start);
            let shifted_pe = if *pe > rep_end {
                pe.saturating_sub(old_len) + new_len
            } else {
                new_end
            };
            *pe = shifted_pe.max(new_end);
        }
    }
    spans.push((rep_start, new_end));
}

/// Apply `edits` sequentially and atomically on `\n`-normalized file text.
pub fn apply_edits(
    normalized_text: &str,
    edits: &[EditOperation],
) -> Result<EditApplyOutcome, EditApplyError> {
    if edits.is_empty() {
        return Err(EditApplyError::EmptyBatch);
    }
    if edits.len() > EDIT_FILE_MAX_EDITS {
        return Err(EditApplyError::TooManyEdits);
    }

    let mut current = normalized_text.to_string();
    let mut match_tiers = Vec::with_capacity(edits.len());
    let mut tracked_spans: Vec<(usize, usize)> = Vec::new();

    for (idx, op) in edits.iter().enumerate() {
        let edit_index = idx + 1;
        let old_norm = normalize_newlines(&op.old_text);
        let new_norm = normalize_newlines(&op.new_text);

        if old_norm.is_empty() {
            return Err(EditApplyError::EmptyOldText { edit_index });
        }
        if old_norm == new_norm {
            return Err(EditApplyError::IdenticalTexts { edit_index });
        }

        // --- Tier 1: Exact match ---
        let exact_matches = find_exact_occurrences(&current, &old_norm, op.replace_all);
        if !exact_matches.is_empty() {
            if !op.replace_all && exact_matches.len() > 1 {
                let match_lines: Vec<usize> = exact_matches
                    .iter()
                    .map(|&(pos, _)| byte_offset_to_line_number(&current, pos))
                    .collect();
                let lines_display = format_line_list(&match_lines);
                return Err(EditApplyError::AmbiguousMatch {
                    edit_index,
                    count: exact_matches.len(),
                    match_lines,
                    lines_display,
                });
            }

            if op.replace_all {
                let mut rebuilt = String::with_capacity(current.len());
                let mut cursor = 0usize;
                for &(s, e) in &exact_matches {
                    rebuilt.push_str(&current[cursor..s]);
                    rebuilt.push_str(&new_norm);
                    cursor = e;
                }
                rebuilt.push_str(&current[cursor..]);
                for &(s, e) in exact_matches.iter().rev() {
                    shift_tracked_spans(&mut tracked_spans, s, e, new_norm.len());
                }
                current = rebuilt;
                match_tiers.push(MatchTier::Exact);
                continue;
            }

            let (s, e) = exact_matches[0];
            current.replace_range(s..e, &new_norm);
            shift_tracked_spans(&mut tracked_spans, s, e, new_norm.len());
            match_tiers.push(MatchTier::Exact);
            continue;
        }

        // `replace_all` is restricted strictly to Tier 1 exact matches.
        if op.replace_all {
            let closest_match = find_closest_match(&current, &old_norm);
            return Err(EditApplyError::NotFound {
                edit_index,
                closest_match,
            });
        }

        // Prepare line-level representation for Tier 2 & Tier 3.
        let indexed_file = index_lines(&current);
        let old_lines = split_logical_lines(&old_norm);
        let has_non_blank_old = old_lines.iter().any(|l| !l.trim().is_empty());

        if has_non_blank_old && !old_lines.is_empty() && indexed_file.len() >= old_lines.len() {
            // --- Tier 2: Trailing-whitespace-insensitive line match ---
            let tier2_windows = find_tier2_windows(&indexed_file, &old_lines);
            if tier2_windows.len() > 1 {
                let match_lines: Vec<usize> = tier2_windows.iter().map(|&idx| idx + 1).collect();
                let lines_display = format_line_list(&match_lines);
                return Err(EditApplyError::AmbiguousMatch {
                    edit_index,
                    count: tier2_windows.len(),
                    match_lines,
                    lines_display,
                });
            }
            if tier2_windows.len() == 1 {
                let win_start = tier2_windows[0];
                let (byte_s, byte_e, adjusted_new) = compute_window_replacement(
                    &indexed_file,
                    win_start,
                    old_lines.len(),
                    old_norm.ends_with('\n'),
                    &new_norm,
                );
                current.replace_range(byte_s..byte_e, &adjusted_new);
                shift_tracked_spans(&mut tracked_spans, byte_s, byte_e, adjusted_new.len());
                match_tiers.push(MatchTier::TrimmedTrailing);
                continue;
            }

            // --- Tier 3: Relative block-indentation match ---
            let tier3_windows = find_tier3_reindent_windows(&indexed_file, &old_lines);
            if tier3_windows.len() > 1 {
                let match_lines: Vec<usize> =
                    tier3_windows.iter().map(|m| m.start_idx + 1).collect();
                let lines_display = format_line_list(&match_lines);
                return Err(EditApplyError::AmbiguousMatch {
                    edit_index,
                    count: tier3_windows.len(),
                    match_lines,
                    lines_display,
                });
            }
            if tier3_windows.len() == 1 {
                let m = tier3_windows[0];
                let reindented_new = reindent_replacement(&new_norm, m.indent_char, m.indent_delta);
                let (byte_s, byte_e, adjusted_new) = compute_window_replacement(
                    &indexed_file,
                    m.start_idx,
                    old_lines.len(),
                    old_norm.ends_with('\n'),
                    &reindented_new,
                );
                current.replace_range(byte_s..byte_e, &adjusted_new);
                shift_tracked_spans(&mut tracked_spans, byte_s, byte_e, adjusted_new.len());
                match_tiers.push(MatchTier::Reindented);
                continue;
            }
        }

        let closest_match = find_closest_match(&current, &old_norm);
        return Err(EditApplyError::NotFound {
            edit_index,
            closest_match,
        });
    }

    let snippet = render_modified_regions_snippet(&current, &tracked_spans);
    Ok(EditApplyOutcome {
        updated_text: current,
        edits_applied: edits.len(),
        match_tiers,
        snippet,
    })
}

fn find_exact_occurrences(
    haystack: &str,
    needle: &str,
    non_overlapping_only: bool,
) -> Vec<(usize, usize)> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return Vec::new();
    }
    if non_overlapping_only {
        return haystack
            .match_indices(needle)
            .map(|(idx, s)| (idx, idx + s.len()))
            .collect();
    }
    // For single-replacement mode, also detect overlapping duplicates (e.g. `"aba"` in `"ababa"`).
    let mut matches = Vec::new();
    let mut search_from = 0usize;
    while search_from <= haystack.len().saturating_sub(needle.len()) {
        let Some(rel) = haystack[search_from..].find(needle) else {
            break;
        };
        let abs = search_from + rel;
        matches.push((abs, abs + needle.len()));
        if matches.len() >= 64 {
            break;
        }
        let next_char = haystack[abs..].chars().next().map_or(1, char::len_utf8);
        search_from = abs + next_char;
    }
    matches
}

fn trim_trailing_ws(line: &str) -> &str {
    line.trim_end_matches([' ', '\t'])
}

fn find_tier2_windows(file_lines: &[IndexedLine<'_>], old_lines: &[&str]) -> Vec<usize> {
    let k = old_lines.len();
    if k == 0 || file_lines.len() < k {
        return Vec::new();
    }
    let mut hits = Vec::new();
    'window: for start in 0..=file_lines.len() - k {
        for j in 0..k {
            if trim_trailing_ws(file_lines[start + j].text) != trim_trailing_ws(old_lines[j]) {
                continue 'window;
            }
        }
        hits.push(start);
        if hits.len() >= 64 {
            break;
        }
    }
    hits
}

#[derive(Debug, Clone, Copy)]
struct ReindentMatch {
    start_idx: usize,
    indent_char: char,
    indent_delta: isize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IndentKind {
    None,
    Spaces(usize),
    Tabs(usize),
    Mixed,
}

fn classify_leading_indent(line: &str) -> (IndentKind, &str) {
    let bytes = line.as_bytes();
    let mut spaces = 0usize;
    let mut tabs = 0usize;
    let mut idx = 0usize;
    while idx < bytes.len() {
        match bytes[idx] {
            b' ' => spaces += 1,
            b'\t' => tabs += 1,
            _ => break,
        }
        idx += 1;
    }
    let rest = trim_trailing_ws(&line[idx..]);
    let kind = match (spaces, tabs) {
        (0, 0) => IndentKind::None,
        (s, 0) => IndentKind::Spaces(s),
        (0, t) => IndentKind::Tabs(t),
        _ => IndentKind::Mixed,
    };
    (kind, rest)
}

#[derive(Debug)]
struct BlockIndentProfile<'a> {
    indent_char: Option<char>,
    min_indent: usize,
    /// `None` for blank lines; `Some((rel_indent, trimmed_content))` for non-blank lines.
    lines: Vec<Option<(usize, &'a str)>>,
}

fn compute_block_profile<'a>(lines: &[&'a str]) -> Option<BlockIndentProfile<'a>> {
    let mut indent_char: Option<char> = None;
    let mut parsed: Vec<Option<(usize, &'a str)>> = Vec::with_capacity(lines.len());
    let mut min_indent = usize::MAX;
    let mut non_blank_count = 0usize;
    let mut max_content_len = 0usize;

    for &line in lines {
        if line.trim().is_empty() {
            parsed.push(None);
            continue;
        }
        let (kind, content) = classify_leading_indent(line);
        let count = match kind {
            IndentKind::None => 0,
            IndentKind::Spaces(n) => {
                if indent_char == Some('\t') {
                    return None;
                }
                indent_char = Some(' ');
                n
            }
            IndentKind::Tabs(n) => {
                if indent_char == Some(' ') {
                    return None;
                }
                indent_char = Some('\t');
                n
            }
            IndentKind::Mixed => return None,
        };
        min_indent = min_indent.min(count);
        non_blank_count += 1;
        max_content_len = max_content_len.max(content.len());
        parsed.push(Some((count, content)));
    }

    if non_blank_count == 0 {
        return None;
    }
    // Guard against matching a single trivial delimiter line (e.g. `}` or `end`) across indentation levels.
    if non_blank_count == 1 && max_content_len < 4 {
        return None;
    }

    for (count, _) in parsed.iter_mut().flatten() {
        *count -= min_indent;
    }

    Some(BlockIndentProfile {
        indent_char,
        min_indent,
        lines: parsed,
    })
}

fn find_tier3_reindent_windows(
    file_lines: &[IndexedLine<'_>],
    old_lines: &[&str],
) -> Vec<ReindentMatch> {
    let k = old_lines.len();
    if k == 0 || file_lines.len() < k {
        return Vec::new();
    }
    let Some(old_profile) = compute_block_profile(old_lines) else {
        return Vec::new();
    };

    let mut matches = Vec::new();
    'window: for start in 0..=file_lines.len() - k {
        let mut cand_char: Option<char> = None;
        let mut cand_min = usize::MAX;
        let mut cand_counts: Vec<Option<usize>> = Vec::with_capacity(k);

        for j in 0..k {
            let cand_line = file_lines[start + j].text;
            match old_profile.lines[j] {
                None => {
                    if !cand_line.trim().is_empty() {
                        continue 'window;
                    }
                    cand_counts.push(None);
                }
                Some((_, expected_content)) => {
                    if cand_line.trim().is_empty() {
                        continue 'window;
                    }
                    let (kind, cand_content) = classify_leading_indent(cand_line);
                    if cand_content != expected_content {
                        continue 'window;
                    }
                    let count = match kind {
                        IndentKind::None => 0,
                        IndentKind::Spaces(n) => {
                            if cand_char == Some('\t') {
                                continue 'window;
                            }
                            cand_char = Some(' ');
                            n
                        }
                        IndentKind::Tabs(n) => {
                            if cand_char == Some(' ') {
                                continue 'window;
                            }
                            cand_char = Some('\t');
                            n
                        }
                        IndentKind::Mixed => continue 'window,
                    };
                    cand_min = cand_min.min(count);
                    cand_counts.push(Some(count));
                }
            }
        }

        // Require compatible indent character when both sides used non-zero indentation.
        if let (Some(oc), Some(cc)) = (old_profile.indent_char, cand_char)
            && oc != cc
        {
            continue 'window;
        }

        for (old_line, cand_line) in old_profile.lines.iter().zip(&cand_counts).take(k) {
            if let (Some((expected_rel, _)), Some(cand_abs)) = (*old_line, *cand_line)
                && cand_abs - cand_min != expected_rel
            {
                continue 'window;
            }
        }

        let effective_char = cand_char.or(old_profile.indent_char).unwrap_or(' ');
        let indent_delta = (cand_min as isize) - (old_profile.min_indent as isize);
        matches.push(ReindentMatch {
            start_idx: start,
            indent_char: effective_char,
            indent_delta,
        });
        if matches.len() >= 64 {
            break;
        }
    }

    matches
}

fn reindent_replacement(new_norm: &str, indent_char: char, delta: isize) -> String {
    if delta == 0 || new_norm.is_empty() {
        return new_norm.to_string();
    }
    let trailing_nl = new_norm.ends_with('\n');
    let lines = split_logical_lines(new_norm);
    let mut out_lines: Vec<String> = Vec::with_capacity(lines.len());

    for line in lines {
        if line.trim().is_empty() {
            out_lines.push(String::new());
            continue;
        }
        let mut lead_count = 0usize;
        let mut lead_bytes = 0usize;
        for ch in line.chars() {
            if ch == indent_char {
                lead_count += 1;
                lead_bytes += ch.len_utf8();
            } else {
                break;
            }
        }
        let shifted = ((lead_count as isize) + delta).max(0) as usize;
        let mut rebuilt = String::with_capacity(shifted * indent_char.len_utf8() + line.len());
        for _ in 0..shifted {
            rebuilt.push(indent_char);
        }
        rebuilt.push_str(&line[lead_bytes..]);
        out_lines.push(rebuilt);
    }

    let mut joined = out_lines.join("\n");
    if trailing_nl {
        joined.push('\n');
    }
    joined
}

fn compute_window_replacement(
    file_lines: &[IndexedLine<'_>],
    start_idx: usize,
    line_count: usize,
    old_had_trailing_nl: bool,
    replacement: &str,
) -> (usize, usize, String) {
    let last_idx = start_idx + line_count - 1;
    let byte_start = file_lines[start_idx].start_byte;
    if old_had_trailing_nl {
        let last_line = file_lines[last_idx];
        let file_had_nl = last_line.full_end_byte > last_line.content_end_byte;
        let adjusted = if !file_had_nl && replacement.ends_with('\n') {
            replacement
                .strip_suffix('\n')
                .unwrap_or(replacement)
                .to_string()
        } else {
            replacement.to_string()
        };
        (byte_start, last_line.full_end_byte, adjusted)
    } else {
        (
            byte_start,
            file_lines[last_idx].content_end_byte,
            replacement.to_string(),
        )
    }
}

/// Locate the most similar region in `normalized_file` to help the model self-correct a failed edit.
pub fn find_closest_match(normalized_file: &str, old_norm: &str) -> Option<ClosestMatchHint> {
    let file_lines = split_logical_lines(normalized_file);
    let old_lines = split_logical_lines(old_norm);
    if file_lines.is_empty() || old_lines.is_empty() {
        return None;
    }

    let old_trimmed: Vec<String> = old_lines
        .iter()
        .map(|l| l.trim().to_ascii_lowercase())
        .filter(|l| !l.is_empty())
        .collect();
    if old_trimmed.is_empty() {
        return None;
    }

    let anchor_first = &old_trimmed[0];
    let anchor_last = &old_trimmed[old_trimmed.len() - 1];
    let anchor_longest = old_trimmed
        .iter()
        .max_by_key(|s| s.len())
        .unwrap_or(anchor_first);

    // Collect candidate start indices where a line shares content with one of our anchors.
    let mut candidate_starts: Vec<usize> = Vec::new();
    for (idx, &fline) in file_lines.iter().enumerate() {
        let fl = fline.trim().to_ascii_lowercase();
        if fl.is_empty() {
            continue;
        }
        if lines_loosely_similar(&fl, anchor_first)
            || lines_loosely_similar(&fl, anchor_longest)
            || lines_loosely_similar(&fl, anchor_last)
        {
            let proposed = idx.saturating_sub(old_lines.len() / 2);
            candidate_starts.push(proposed);
            if idx < file_lines.len() {
                candidate_starts.push(idx);
            }
            if candidate_starts.len() >= 128 {
                break;
            }
        }
    }

    candidate_starts.sort_unstable();
    candidate_starts.dedup();

    let win_len = old_lines.len().min(file_lines.len()).max(1);
    let mut best: Option<(usize, usize)> = None; // (score_permille, start_idx)

    for start in candidate_starts {
        let clamped_start = start.min(file_lines.len().saturating_sub(win_len));
        let window = &file_lines[clamped_start..clamped_start + win_len];
        let score = score_window_similarity(window, &old_trimmed);
        if score >= 300 && best.is_none_or(|(best_score, _)| score > best_score) {
            best = Some((score, clamped_start));
        }
    }

    let (_, best_start) = best?;
    let context_start = best_start.saturating_sub(2) + 1;
    let context_end = (best_start + win_len + 2).min(file_lines.len());
    let slice =
        read_numbered_slice(normalized_file, Some(context_start), Some(context_end)).ok()?;
    if slice.content.is_empty() {
        return None;
    }
    Some(ClosestMatchHint {
        start_line: slice.start_line,
        end_line: slice.end_line,
        snippet: slice.content,
    })
}

fn lines_loosely_similar(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    if a.len() >= 6 && b.len() >= 6 && (a.contains(b) || b.contains(a)) {
        return true;
    }
    // Check shared identifier/word tokens (>= 3 chars).
    let a_tokens: Vec<&str> = a
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|t| t.len() >= 3)
        .collect();
    if a_tokens.len() < 2 {
        return false;
    }
    let hits = a_tokens.iter().filter(|&&t| b.contains(t)).count();
    hits * 2 >= a_tokens.len()
}

fn score_window_similarity(window: &[&str], old_trimmed_lower: &[String]) -> usize {
    if old_trimmed_lower.is_empty() {
        return 0;
    }
    let win_lower: Vec<String> = window
        .iter()
        .map(|l| l.trim().to_ascii_lowercase())
        .filter(|l| !l.is_empty())
        .collect();
    if win_lower.is_empty() {
        return 0;
    }
    let mut matched_units = 0usize;
    for target in old_trimmed_lower {
        if win_lower.iter().any(|w| w == target) {
            matched_units += 1000;
        } else if win_lower.iter().any(|w| lines_loosely_similar(w, target)) {
            matched_units += 550;
        }
    }
    matched_units / old_trimmed_lower.len()
}

fn render_modified_regions_snippet(final_text: &str, byte_spans: &[(usize, usize)]) -> String {
    let lines = split_logical_lines(final_text);
    if lines.is_empty() {
        return String::new();
    }
    if byte_spans.is_empty() {
        return read_numbered_slice(final_text, Some(1), Some(lines.len().min(12)))
            .map(|s| s.content)
            .unwrap_or_default();
    }

    let total = lines.len();
    let mut intervals: Vec<(usize, usize)> = byte_spans
        .iter()
        .map(|&(s, e)| {
            let l1 = byte_offset_to_line_number(final_text, s).min(total);
            let end_probe = if e > s && final_text.as_bytes().get(e - 1) == Some(&b'\n') {
                e - 1
            } else {
                e
            };
            let l2 = byte_offset_to_line_number(final_text, end_probe)
                .max(l1)
                .min(total);
            let ctx_s = l1.saturating_sub(EDIT_SNIPPET_CONTEXT_LINES).max(1);
            let ctx_e = l2.saturating_add(EDIT_SNIPPET_CONTEXT_LINES).min(total);
            (ctx_s, ctx_e)
        })
        .collect();

    intervals.sort_unstable_by_key(|&(s, _)| s);
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (s, e) in intervals {
        if let Some(last) = merged.last_mut()
            && s <= last.1 + 1
        {
            last.1 = last.1.max(e);
            continue;
        }
        merged.push((s, e));
    }

    let max_line = merged.last().map_or(1, |&(_, e)| e);
    let gutter_width = (max_line.max(1).ilog10() as usize + 1).max(4);
    let mut out = String::new();

    for (hunk_idx, &(s, e)) in merged.iter().enumerate() {
        if hunk_idx > 0 {
            if out.len() + 8 >= EDIT_SNIPPET_MAX_BYTES {
                break;
            }
            out.push_str("\n  ...");
        }
        for (offset, &line_text) in lines[s - 1..e].iter().enumerate() {
            let line_no = s + offset;
            let prefix = if out.is_empty() {
                format!("{line_no:>gutter_width$} | ")
            } else {
                format!("\n{line_no:>gutter_width$} | ")
            };
            if out.len() + prefix.len() >= EDIT_SNIPPET_MAX_BYTES {
                out.push_str("\n  ...[snippet truncated]");
                return out;
            }
            out.push_str(&prefix);
            let budget = EDIT_SNIPPET_MAX_BYTES.saturating_sub(out.len());
            if line_text.len() <= budget {
                out.push_str(line_text);
            } else {
                let cut = floor_utf8_boundary(line_text, budget);
                out.push_str(&line_text[..cut]);
                out.push_str("\n  ...[snippet truncated]");
                return out;
            }
        }
    }

    out
}

/// Detect if `new_content` introduces a literal `[REDACTED:<NAME>]` placeholder for any active
/// Vault secret that was not already literally present in `existing_disk_content`.
pub fn find_introduced_redacted_placeholder(
    existing_disk_content: Option<&str>,
    new_content: &str,
    secret_names: &[&str],
) -> Option<String> {
    if new_content.is_empty() || secret_names.is_empty() {
        return None;
    }
    for &name in secret_names {
        let marker = format!("[REDACTED:{name}]");
        if new_content.contains(&marker)
            && !existing_disk_content.is_some_and(|orig| orig.contains(&marker))
        {
            return Some(marker);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_and_encode_preserve_bom_and_crlf() {
        let raw = "\u{feff}first = 1\r\nsecond = 2\r\n".as_bytes();
        let decoded = DecodedTextFile::decode(raw).expect("decode utf8 bom crlf");
        assert!(decoded.has_bom);
        assert_eq!(decoded.line_ending, LineEnding::Crlf);
        assert_eq!(decoded.normalized_text, "first = 1\nsecond = 2\n");
        assert_eq!(decoded.rev.len(), 12);

        let reencoded = decoded.encode("first = 10\nsecond = 2\n");
        assert_eq!(reencoded, "\u{feff}first = 10\r\nsecond = 2\r\n".as_bytes());

        // Overwrite with explicit CRLF preserves BOM without doubling \r.
        assert_eq!(
            decoded.encode_overwrite("first = 10\r\nsecond = 2\r\n"),
            "\u{feff}first = 10\r\nsecond = 2\r\n".as_bytes()
        );

        // Overwrite on BOM + LF preserves BOM + LF.
        let bom_lf = DecodedTextFile::decode("\u{feff}a = 1\nb = 2\n".as_bytes()).expect("bom lf");
        assert!(bom_lf.has_bom);
        assert_eq!(bom_lf.line_ending, LineEnding::Lf);
        assert_eq!(
            bom_lf.encode_overwrite("a = 2\nb = 3\n"),
            "\u{feff}a = 2\nb = 3\n".as_bytes()
        );
    }

    #[test]
    fn decode_rejects_binary_and_invalid_utf8() {
        assert_eq!(
            DecodedTextFile::decode(b"hello\0world"),
            Err(TextDecodeError::Binary)
        );
        assert_eq!(
            DecodedTextFile::decode(&[0xff, 0xfe, 0xfd]),
            Err(TextDecodeError::InvalidUtf8)
        );
    }

    #[test]
    fn read_numbered_slice_handles_bounds_and_pagination() {
        let doc = "alpha\nbeta\ngamma\ndelta\n";
        let full = read_numbered_slice(doc, None, None).expect("full");
        assert_eq!(full.total_lines, 4);
        assert_eq!(full.start_line, 1);
        assert_eq!(full.end_line, 4);
        assert!(!full.truncated);
        assert_eq!(
            full.content,
            "   1 | alpha\n   2 | beta\n   3 | gamma\n   4 | delta"
        );

        let mid = read_numbered_slice(doc, Some(2), Some(3)).expect("mid");
        assert_eq!(mid.start_line, 2);
        assert_eq!(mid.end_line, 3);
        assert!(!mid.truncated);
        assert_eq!(mid.content, "   2 | beta\n   3 | gamma");

        assert!(read_numbered_slice(doc, Some(0), None).is_err());
        assert!(read_numbered_slice(doc, Some(3), Some(2)).is_err());
    }

    #[test]
    fn tier1_exact_and_overlapping_ambiguity_guard() {
        let src = "fn a() {}\nfn b() {}\n";
        let out = apply_edits(
            src,
            &[EditOperation {
                old_text: "fn b() {}".into(),
                new_text: "fn b() { return; }".into(),
                replace_all: false,
            }],
        )
        .expect("exact match");
        assert_eq!(out.updated_text, "fn a() {}\nfn b() { return; }\n");
        assert_eq!(out.match_tiers, vec![MatchTier::Exact]);
        assert!(out.snippet.contains("2 | fn b() { return; }"));

        // Overlapping duplicate `"aba"` in `"ababa"` must be caught when `replace_all: false`.
        let err = apply_edits(
            "ababa\n",
            &[EditOperation {
                old_text: "aba".into(),
                new_text: "xyz".into(),
                replace_all: false,
            }],
        )
        .expect_err("overlapping duplicate must fail");
        assert!(matches!(
            err,
            EditApplyError::AmbiguousMatch { count: 2, .. }
        ));
    }

    #[test]
    fn tier2_trimmed_trailing_whitespace_matches_and_deletes_line_cleanly() {
        // Notice trailing spaces on line 2 break exact `\n` matching across lines 2..3!
        let src = "header\nvalue = 42   \nfooter\n";
        let out = apply_edits(
            src,
            &[EditOperation {
                old_text: "value = 42\nfooter".into(),
                new_text: "value = 99\nfooter".into(),
                replace_all: false,
            }],
        )
        .expect("tier 2 trailing ws");
        assert_eq!(out.updated_text, "header\nvalue = 99\nfooter\n");
        assert_eq!(out.match_tiers, vec![MatchTier::TrimmedTrailing]);

        // Deleting a full line with trailing `\n` leaves no blank line behind.
        let del = apply_edits(
            src,
            &[EditOperation {
                old_text: "value = 42\n".into(),
                new_text: String::new(),
                replace_all: false,
            }],
        )
        .expect("delete line");
        assert_eq!(del.updated_text, "header\nfooter\n");
    }

    #[test]
    fn tier3_reindents_block_positively_and_negatively_for_spaces_and_tabs() {
        let src = concat!(
            "impl Worker {\n",
            "    fn run(&self) {\n",
            "        if self.ready {\n",
            "            self.execute();\n",
            "        }\n",
            "    }\n",
            "}\n",
        );
        // Model mis-indented by -4 spaces (wrote 4 spaces instead of 8).
        let out = apply_edits(
            src,
            &[EditOperation {
                old_text: "    if self.ready {\n        self.execute();\n    }".into(),
                new_text:
                    "    if self.ready {\n        self.prepare();\n        self.execute();\n    }"
                        .into(),
                replace_all: false,
            }],
        )
        .expect("tier 3 positive reindent");
        assert_eq!(out.match_tiers, vec![MatchTier::Reindented]);
        assert_eq!(
            out.updated_text,
            concat!(
                "impl Worker {\n",
                "    fn run(&self) {\n",
                "        if self.ready {\n",
                "            self.prepare();\n",
                "            self.execute();\n",
                "        }\n",
                "    }\n",
                "}\n",
            )
        );

        // Negative delta: model over-indented by +4 spaces on top-level config block.
        let flat_src = "server:\n  port: 8080\n";
        let out_neg = apply_edits(
            flat_src,
            &[EditOperation {
                old_text: "    server:\n      port: 8080".into(),
                new_text: "    server:\n      port: 9090\n      tls: true".into(),
                replace_all: false,
            }],
        )
        .expect("tier 3 negative reindent");
        assert_eq!(out_neg.updated_text, "server:\n  port: 9090\n  tls: true\n");

        // Tab indentation shift (+1 tab).
        let tab_src = "func main() {\n\tif ok {\n\t\trun()\n\t}\n}\n";
        let out_tab = apply_edits(
            tab_src,
            &[EditOperation {
                old_text: "if ok {\n\trun()\n}".into(),
                new_text: "if ok {\n\tsetup()\n\trun()\n}".into(),
                replace_all: false,
            }],
        )
        .expect("tier 3 tab reindent");
        assert_eq!(
            out_tab.updated_text,
            "func main() {\n\tif ok {\n\t\tsetup()\n\t\trun()\n\t}\n}\n"
        );
    }

    #[test]
    fn batch_edits_are_atomic_and_not_found_returns_closest_match() {
        let src = "line 1\nmax_retries = 3\ntimeout_ms = 5000\nline 4\n";
        let err = apply_edits(
            src,
            &[
                EditOperation {
                    old_text: "line 1".into(),
                    new_text: "CHANGED".into(),
                    replace_all: false,
                },
                EditOperation {
                    old_text: "max_retries = 999\ntimeout_ms = 5000".into(),
                    new_text: "max_retries = 5\ntimeout_ms = 1000".into(),
                    replace_all: false,
                },
            ],
        )
        .expect_err("second edit must fail atomically");

        match err {
            EditApplyError::NotFound {
                edit_index,
                closest_match,
            } => {
                assert_eq!(edit_index, 2);
                let hint = closest_match.expect("closest match should locate retries block");
                assert!(hint.snippet.contains("max_retries = 3"));
            }
            other => panic!("expected NotFound, got {other:?}"),
        }
    }

    #[test]
    fn replace_all_replaces_every_exact_occurrence_and_rejects_fuzzy_tiers() {
        let src = "foo = 1\nbar = foo\n";
        let out = apply_edits(
            src,
            &[EditOperation {
                old_text: "foo".into(),
                new_text: "baz".into(),
                replace_all: true,
            }],
        )
        .expect("replace all");
        assert_eq!(out.updated_text, "baz = 1\nbar = baz\n");

        // Trailing-whitespace difference across lines with `replace_all: true` must NOT guess via Tier 2.
        let ws_src = "item = 1   \nnext = 2\n";
        let err = apply_edits(
            ws_src,
            &[EditOperation {
                old_text: "item = 1\nnext = 2".into(),
                new_text: "item = 2\nnext = 2".into(),
                replace_all: true,
            }],
        )
        .expect_err("replace_all must not fall back to Tier 2");
        assert!(matches!(err, EditApplyError::NotFound { .. }));
    }

    #[test]
    fn redacted_placeholder_guard_catches_new_markers_only() {
        assert_eq!(
            find_introduced_redacted_placeholder(
                Some("token = \"real_secret\""),
                "token = \"[REDACTED:GITHUB_TOKEN]\"",
                &["GITHUB_TOKEN"]
            ),
            Some("[REDACTED:GITHUB_TOKEN]".to_string())
        );
        // Existing literal marker in docs is allowed to stay untouched.
        assert_eq!(
            find_introduced_redacted_placeholder(
                Some("Example: [REDACTED:GITHUB_TOKEN]\n"),
                "Example: [REDACTED:GITHUB_TOKEN]\nUpdated note.\n",
                &["GITHUB_TOKEN"]
            ),
            None
        );
    }
}
