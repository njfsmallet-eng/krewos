//! Per-agent memory primitives: `MEMORY.md` export path and legacy load, the 8k cap, and the
//! secret-shape filter shared by the memory ledger and dream ops.

use std::path::PathBuf;

use crate::server_settings::app_data_dir_from_env;

/// Max UTF-8 scalar count of one rendered memory view (and of a legacy file on import).
pub const AGENT_MEMORY_MAX_CHARS: usize = 8_000;

/// System message prefix when non-empty agent memory is compiled into the turn.
pub const AGENT_MEMORY_SYSTEM_PREFIX: &str = "Agent memory:\n";

fn is_valid_memory_agent_id(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 128
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// On-disk path relative to data dir: `agents/<agent_id>/MEMORY.md`.
pub fn agent_memory_file_path(agent_id: &str) -> PathBuf {
    let trimmed = agent_id.trim();
    let safe_id = if is_valid_memory_agent_id(trimmed) {
        trimmed
    } else {
        "_invalid"
    };
    app_data_dir_from_env()
        .join("agents")
        .join(safe_id)
        .join("MEMORY.md")
}

/// Load agent memory from disk; missing/unreadable → empty. Long files are prefix-kept at [`AGENT_MEMORY_MAX_CHARS`].
pub fn load_agent_memory(agent_id: &str) -> String {
    let trimmed = agent_id.trim();
    if !is_valid_memory_agent_id(trimmed) {
        return String::new();
    }
    let path = agent_memory_file_path(trimmed);
    let raw = std::fs::read_to_string(&path).unwrap_or_default();
    truncate_to_max_chars(&raw, AGENT_MEMORY_MAX_CHARS)
}

/// Wire body for the agent memory system message (prefix + memory text).
pub fn agent_memory_system_content(memory: &str) -> String {
    format!("{}{}", AGENT_MEMORY_SYSTEM_PREFIX, memory.trim())
}

/// Atomic full replace of `MEMORY.md` for `agent_id` (write temp → rename).
/// Used for the generated ledger export (and to seed legacy files in tests).
pub fn write_agent_memory(agent_id: &str, content: &str) -> std::io::Result<()> {
    let trimmed = agent_id.trim();
    if !is_valid_memory_agent_id(trimmed) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid agent id for memory file",
        ));
    }
    let path = agent_memory_file_path(trimmed);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_file_name(".MEMORY.md.write.tmp");
    std::fs::write(&tmp, content)?;
    match std::fs::rename(&tmp, &path) {
        Ok(()) => Ok(()),
        Err(err) => {
            let _ = std::fs::remove_file(&tmp);
            Err(err)
        }
    }
}

/// Remove `agents/<agent_id>/` (memory export) once the agent is deleted; missing is fine.
pub(crate) fn remove_agent_data_dir(agent_id: &str) -> std::io::Result<()> {
    let trimmed = agent_id.trim();
    if !is_valid_memory_agent_id(trimmed) {
        return Ok(());
    }
    let dir = app_data_dir_from_env().join("agents").join(trimmed);
    match std::fs::remove_dir_all(&dir) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

fn truncate_to_max_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    s.chars().take(max).collect()
}

pub(crate) fn content_contains_obvious_secret(content: &str) -> bool {
    let lower = content.to_ascii_lowercase();
    if lower.contains("sk-ant-") || lower.contains("sk-proj-") {
        return true;
    }
    if content.contains("ghp_") || content.contains("github_pat_") {
        return true;
    }
    if lower.contains("xoxb-") || lower.contains("xoxp-") || lower.contains("xoxa-") {
        return true;
    }
    contains_api_key_token(content)
        || contains_aws_access_key_id(content)
        || contains_bearer_token(&lower, content)
}

/// `sk-` at a word start followed by at least 20 token characters (every occurrence is checked).
fn contains_api_key_token(content: &str) -> bool {
    content.match_indices("sk-").any(|(idx, prefix)| {
        starts_word(content, idx)
            && content[idx + prefix.len()..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .count()
                >= 20
    })
}

/// `AKIA`/`ASIA` at a word start followed by exactly 16 uppercase alphanumerics.
fn contains_aws_access_key_id(content: &str) -> bool {
    ["AKIA", "ASIA"].iter().any(|prefix| {
        content.match_indices(prefix).any(|(idx, prefix)| {
            let tail = &content[idx + prefix.len()..];
            let run = tail
                .chars()
                .take_while(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
                .count();
            starts_word(content, idx)
                && run == 16
                && !tail
                    .chars()
                    .nth(16)
                    .is_some_and(|c| c.is_ascii_alphanumeric())
        })
    })
}

/// `bearer ` followed by a single whitespace-delimited word of at least 20 token characters.
fn contains_bearer_token(lower: &str, content: &str) -> bool {
    lower.match_indices("bearer ").any(|(idx, prefix)| {
        content[idx + prefix.len()..]
            .split_whitespace()
            .next()
            .is_some_and(|word| {
                word.len() >= 20
                    && word
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "._~+/=-".contains(c))
            })
    })
}

fn starts_word(text: &str, idx: usize) -> bool {
    text[..idx]
        .chars()
        .next_back()
        .is_none_or(|c| !c.is_ascii_alphanumeric())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_keeps_prefix() {
        let long = "a".repeat(AGENT_MEMORY_MAX_CHARS + 100);
        let loaded = truncate_to_max_chars(&long, AGENT_MEMORY_MAX_CHARS);
        assert_eq!(loaded.chars().count(), AGENT_MEMORY_MAX_CHARS);
        assert_eq!(loaded.chars().next(), Some('a'));
    }

    #[test]
    fn benign_prose_is_not_secret_shaped() {
        for benign in [
            "User prefers dark mode.",
            "bearer token authentication is enabled for the API",
            "Uses Bearer authentication with short-lived tokens",
            "task-runner-with-long-name-and-more-parts",
            "disk-encryption_enabled_for_all_volumes",
            "AKIA is the prefix AWS uses for access key ids",
            "Prefers ask-before-deploying-to-production-always",
        ] {
            assert!(
                !content_contains_obvious_secret(benign),
                "false positive on: {benign}"
            );
        }
    }

    #[test]
    fn secret_shaped_tokens_are_detected() {
        let alnum = "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8s9T0u1V2";
        for secret in [
            format!("Bearer {}", "z".repeat(20)),
            format!("auth header: bearer {}", alnum),
            format!("key {}{}", "AKIA", "IOSFODNN7EXAMPLE"),
            format!("temp {}{}", "ASIA", "IOSFODNN7EXAMPLE"),
            format!("{}{}", "sk-proj-", alnum),
            format!("{}{}", "ghp_", alnum),
            format!("{}{}", "xoxb-", alnum),
            format!("{}{}", "sk-", "a".repeat(48)),
            format!("my key is {}{}", "sk-", alnum),
            format!("ask-me then {}{}", "sk-", alnum),
        ] {
            assert!(
                content_contains_obvious_secret(&secret),
                "missed secret shape #{}",
                secret.len()
            );
        }
    }
}
