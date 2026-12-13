//! Multi-encoding single-pass output redactor (`VaultRedactor`) scrubbing raw, Base64
//! (including phase-aligned inner slices), hex, JSON-escaped, and URL-encoded secrets.

use std::collections::BTreeMap;

use aho_corasick::{AhoCorasick, AhoCorasickBuilder, MatchKind};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use serde_json::Value;

use super::ResolvedVaultSecret;

/// Minimum secret byte length for exact raw and JSON-escaped value scrubbing.
const MIN_RAW_REDACT_LEN: usize = 4;
/// Minimum secret byte length for Base64 and URL-encoded variant scrubbing.
const MIN_ENCODED_REDACT_LEN: usize = 6;
/// Minimum secret byte length for phase-shifted Base64 interior block extraction.
const MIN_PHASED_B64_SECRET_LEN: usize = 9;
/// Minimum secret byte length for lowercase/uppercase hex scrubbing.
const MIN_HEX_REDACT_LEN: usize = 8;

#[derive(Debug, Clone, Default)]
pub struct VaultRedactor {
    /// `(needle, replacement)` sorted by descending needle byte length.
    patterns: Vec<(String, String)>,
    matcher: Option<AhoCorasick>,
}

fn push_phased_base64_slices(map: &mut BTreeMap<String, String>, bytes: &[u8], marker: &str) {
    if bytes.len() < MIN_PHASED_B64_SECRET_LEN {
        return;
    }
    for pad_len in [1usize, 2usize] {
        let mut padded = Vec::with_capacity(pad_len + bytes.len());
        padded.resize(pad_len, 0u8);
        padded.extend_from_slice(bytes);
        let clean_blocks = (bytes.len() - (3 - pad_len)) / 3;
        if clean_blocks == 0 {
            continue;
        }
        let end_char = 4 + clean_blocks * 4;
        for b64 in [STANDARD.encode(&padded), URL_SAFE.encode(&padded)] {
            if let Some(inner) = b64.get(4..end_char)
                && inner.len() >= MIN_ENCODED_REDACT_LEN
            {
                map.entry(inner.to_string())
                    .or_insert_with(|| marker.to_string());
            }
        }
    }
}

impl VaultRedactor {
    pub fn new(secrets: &[ResolvedVaultSecret]) -> Self {
        let mut map: BTreeMap<String, String> = BTreeMap::new();
        for secret in secrets {
            let marker = format!("[REDACTED:{}]", secret.name);
            let raw = secret.value.as_str();
            let trimmed = raw.trim();

            for candidate in [raw, trimmed] {
                if candidate.len() >= MIN_RAW_REDACT_LEN {
                    map.insert(candidate.to_string(), marker.clone());
                    if let Ok(json_quoted) = serde_json::to_string(candidate) {
                        let escaped = &json_quoted[1..json_quoted.len() - 1];
                        if escaped != candidate && escaped.len() >= MIN_RAW_REDACT_LEN {
                            map.insert(escaped.to_string(), marker.clone());
                        }
                    }
                }
                if candidate.len() >= MIN_ENCODED_REDACT_LEN {
                    let bytes = candidate.as_bytes();
                    for b64 in [
                        STANDARD.encode(bytes),
                        STANDARD_NO_PAD.encode(bytes),
                        URL_SAFE.encode(bytes),
                        URL_SAFE_NO_PAD.encode(bytes),
                    ] {
                        if b64.len() >= MIN_ENCODED_REDACT_LEN {
                            map.insert(b64, marker.clone());
                        }
                    }
                    push_phased_base64_slices(&mut map, bytes, &marker);
                    if bytes.len() >= MIN_HEX_REDACT_LEN {
                        use std::fmt::Write as _;
                        let mut hex_lower = String::with_capacity(bytes.len() * 2);
                        let mut hex_upper = String::with_capacity(bytes.len() * 2);
                        for &b in bytes {
                            let _ = write!(&mut hex_lower, "{b:02x}");
                            let _ = write!(&mut hex_upper, "{b:02X}");
                        }
                        map.insert(hex_lower, marker.clone());
                        map.insert(hex_upper, marker.clone());
                    }
                    let url_enc: String = form_urlencoded::byte_serialize(bytes).collect();
                    if url_enc.len() >= MIN_ENCODED_REDACT_LEN && url_enc != candidate {
                        map.insert(url_enc, marker.clone());
                    }
                }
            }
        }

        let mut patterns: Vec<(String, String)> = map.into_iter().collect();
        patterns.sort_by(|(a, _), (b, _)| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        let matcher = if patterns.is_empty() {
            None
        } else {
            AhoCorasickBuilder::new()
                .match_kind(MatchKind::LeftmostLongest)
                .build(patterns.iter().map(|(needle, _)| needle.as_str()))
                .ok()
        };
        Self { patterns, matcher }
    }

    pub fn is_empty(&self) -> bool {
        self.matcher.is_none()
    }

    /// Replace all occurrences of any known secret (raw, Base64, hex, JSON-escaped, URL-encoded)
    /// with `[REDACTED:NAME]` in a single linear pass.
    pub fn redact_text(&self, text: &str) -> String {
        let Some(ref matcher) = self.matcher else {
            return text.to_string();
        };
        if text.is_empty() {
            return String::new();
        }
        let mut iter = matcher.find_iter(text.as_bytes()).peekable();
        if iter.peek().is_none() {
            return text.to_string();
        }
        let mut out = String::with_capacity(text.len());
        let mut last = 0usize;
        for m in iter {
            out.push_str(&text[last..m.start()]);
            out.push_str(&self.patterns[m.pattern().as_usize()].1);
            last = m.end();
        }
        out.push_str(&text[last..]);
        out
    }

    /// Recursively scrub all string values inside a JSON `Value`.
    pub fn redact_json_value(&self, value: &Value) -> Value {
        if self.patterns.is_empty() {
            return value.clone();
        }
        match value {
            Value::String(s) => Value::String(self.redact_text(s)),
            Value::Array(items) => {
                Value::Array(items.iter().map(|v| self.redact_json_value(v)).collect())
            }
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(k, v)| (k.clone(), self.redact_json_value(v)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }

    pub fn max_pattern_len(&self) -> usize {
        self.patterns.first().map_or(0, |(needle, _)| needle.len())
    }

    pub fn is_proper_prefix(&self, prefix: &[u8]) -> bool {
        if prefix.is_empty() {
            return false;
        }
        self.patterns
            .iter()
            .any(|(needle, _)| needle.len() > prefix.len() && needle.as_bytes().starts_with(prefix))
    }

    fn leftmost_longest_match<'a>(&'a self, haystack: &[u8]) -> Option<(usize, usize, &'a [u8])> {
        let matcher = self.matcher.as_ref()?;
        if haystack.is_empty() {
            return None;
        }
        matcher.find(haystack).map(|m| {
            (
                m.start(),
                m.end(),
                self.patterns[m.pattern().as_usize()].1.as_bytes(),
            )
        })
    }

    /// Replace all occurrences of any known secret (raw, Base64, hex, JSON-escaped, URL-encoded)
    /// in arbitrary bytes without corrupting surrounding ANSI escape sequences or non-UTF-8 bytes.
    pub fn redact_bytes(&self, bytes: &[u8]) -> Vec<u8> {
        let Some(ref matcher) = self.matcher else {
            return bytes.to_vec();
        };
        if bytes.is_empty() {
            return Vec::new();
        }
        let mut iter = matcher.find_iter(bytes).peekable();
        if iter.peek().is_none() {
            return bytes.to_vec();
        }
        let mut out = Vec::with_capacity(bytes.len());
        let mut cursor = 0usize;
        for m in iter {
            out.extend_from_slice(&bytes[cursor..m.start()]);
            out.extend_from_slice(self.patterns[m.pattern().as_usize()].1.as_bytes());
            cursor = m.end();
        }
        out.extend_from_slice(&bytes[cursor..]);
        out
    }
}

/// Stateful streaming redactor for live PTY output chunks (`chunk_b64`).
///
/// Holds back a trailing suffix only when that suffix is a non-empty proper prefix of a registered
/// Vault secret pattern (or a complete shorter secret pattern that is itself a prefix of a longer
/// registered pattern), preventing secrets split across `read()` boundaries from leaking.
#[derive(Debug, Clone, Default)]
pub struct StreamingVaultRedactor {
    pending: Vec<u8>,
}

impl StreamingVaultRedactor {
    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn push_chunk(&mut self, chunk: &[u8], redactor: &VaultRedactor) -> Vec<u8> {
        if redactor.is_empty() {
            if self.pending.is_empty() {
                return chunk.to_vec();
            }
            self.pending.extend_from_slice(chunk);
            return std::mem::take(&mut self.pending);
        }
        if chunk.is_empty() && self.pending.is_empty() {
            return Vec::new();
        }
        self.pending.extend_from_slice(chunk);

        let mut out = Vec::with_capacity(self.pending.len());
        let mut cursor = 0;
        while let Some((rel_s, rel_e, replacement)) =
            redactor.leftmost_longest_match(&self.pending[cursor..])
        {
            let abs_s = cursor + rel_s;
            let abs_e = cursor + rel_e;
            if abs_e == self.pending.len() && redactor.is_proper_prefix(&self.pending[abs_s..]) {
                out.extend_from_slice(&self.pending[cursor..abs_s]);
                self.pending.drain(..abs_s);
                return out;
            }
            out.extend_from_slice(&self.pending[cursor..abs_s]);
            out.extend_from_slice(replacement);
            cursor = abs_e;
        }

        let tail = &self.pending[cursor..];
        let max_hold = redactor.max_pattern_len().saturating_sub(1).min(tail.len());
        let mut hold_len = 0;
        for k in (1..=max_hold).rev() {
            if redactor.is_proper_prefix(&tail[tail.len() - k..]) {
                hold_len = k;
                break;
            }
        }

        let emit_end = tail.len() - hold_len;
        out.extend_from_slice(&tail[..emit_end]);
        let next_pending = tail[emit_end..].to_vec();
        self.pending = next_pending;
        out
    }

    pub fn flush(&mut self, redactor: &VaultRedactor) -> Vec<u8> {
        if self.pending.is_empty() {
            return Vec::new();
        }
        let rest = std::mem::take(&mut self.pending);
        redactor.redact_bytes(&rest)
    }
}
