//! Multi-encoding output redactor (`VaultRedactor`) scrubbing raw, Base64, and URL-encoded secrets.

use std::collections::BTreeMap;

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use serde_json::Value;

use super::ResolvedVaultSecret;

/// Minimum secret byte length for exact raw value scrubbing.
const MIN_RAW_REDACT_LEN: usize = 4;
/// Minimum secret byte length for Base64 and URL-encoded variant scrubbing.
const MIN_ENCODED_REDACT_LEN: usize = 6;

#[derive(Debug, Clone, Default)]
pub struct VaultRedactor {
    /// `(needle, replacement)` sorted by descending needle byte length.
    patterns: Vec<(String, String)>,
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
                    let url_enc: String = form_urlencoded::byte_serialize(bytes).collect();
                    if url_enc.len() >= MIN_ENCODED_REDACT_LEN && url_enc != candidate {
                        map.insert(url_enc, marker.clone());
                    }
                }
            }
        }

        let mut patterns: Vec<(String, String)> = map.into_iter().collect();
        patterns.sort_by(|(a, _), (b, _)| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        Self { patterns }
    }

    pub fn is_empty(&self) -> bool {
        self.patterns.is_empty()
    }

    /// Replace all occurrences of any known secret (raw, Base64, URL-encoded) with `[REDACTED:NAME]`.
    pub fn redact_text(&self, text: &str) -> String {
        if self.patterns.is_empty() || text.is_empty() {
            return text.to_string();
        }
        let mut out = text.to_string();
        for (needle, replacement) in &self.patterns {
            if out.contains(needle.as_str()) {
                out = out.replace(needle.as_str(), replacement.as_str());
            }
        }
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
        if self.patterns.is_empty() || haystack.is_empty() {
            return None;
        }
        for i in 0..haystack.len() {
            let rem = &haystack[i..];
            for (needle, replacement) in &self.patterns {
                let nb = needle.as_bytes();
                if rem.len() >= nb.len() && rem[0] == nb[0] && &rem[..nb.len()] == nb {
                    return Some((i, i + nb.len(), replacement.as_bytes()));
                }
            }
        }
        None
    }

    /// Replace all occurrences of any known secret (raw, Base64, URL-encoded) in arbitrary bytes
    /// without corrupting surrounding ANSI escape sequences or non-UTF-8 bytes.
    pub fn redact_bytes(&self, bytes: &[u8]) -> Vec<u8> {
        if self.patterns.is_empty() || bytes.is_empty() {
            return bytes.to_vec();
        }
        let mut out = Vec::with_capacity(bytes.len());
        let mut cursor = 0;
        while let Some((rel_s, rel_e, replacement)) = self.leftmost_longest_match(&bytes[cursor..])
        {
            out.extend_from_slice(&bytes[cursor..cursor + rel_s]);
            out.extend_from_slice(replacement);
            cursor += rel_e;
        }
        if cursor == 0 {
            return bytes.to_vec();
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
