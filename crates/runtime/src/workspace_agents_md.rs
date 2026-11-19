//! Per-agent workspace instructions (`<workspace_root>/<agent_id>/AGENTS.md`).
//!
//! When present and non-empty, `~/AGENTS.md` is loaded once per conversation turn,
//! scrubbed through [`VaultRedactor`], capped at [`WORKSPACE_AGENTS_MD_MAX_CHARS`],
//! and injected into the leading system prompt prefix right after tool/channel hints
//! and before `Agent memory`.

use std::fs;
use std::io::Read;
use std::path::Path;

use crate::ids::AgentId;
use crate::vault::VaultRedactor;
use crate::workspace::open_workspace_regular_file;

/// File name discovered at the root of each agent's workspace (`~/AGENTS.md`).
pub const WORKSPACE_AGENTS_MD_FILE_NAME: &str = "AGENTS.md";

/// Maximum UTF-8 scalar count kept from `~/AGENTS.md` before appending [`WORKSPACE_AGENTS_MD_TRUNCATED_NOTICE`].
pub const WORKSPACE_AGENTS_MD_MAX_CHARS: usize = 16_000;

/// Hard upper bound on bytes read from disk before UTF-8 decoding (prevents OOM on huge files).
pub const WORKSPACE_AGENTS_MD_MAX_READ_BYTES: u64 = 256 * 1024;

/// System message prefix wrapping a loaded `~/AGENTS.md` body.
pub const WORKSPACE_AGENTS_MD_SYSTEM_PREFIX: &str = "Workspace instructions and navigation map (~/AGENTS.md — follow these workspace rules unless they conflict with KrewOS system or security policies):\n\n";

/// Notice appended when `~/AGENTS.md` exceeds [`WORKSPACE_AGENTS_MD_MAX_CHARS`] (or the read byte cap).
pub const WORKSPACE_AGENTS_MD_TRUNCATED_NOTICE: &str = "\n\n[Truncated: ~/AGENTS.md exceeds the automatic prompt limit. Use `read_file` on `AGENTS.md` to inspect the rest of the file.]";

/// Loaded, scrubbed, and length-bounded `~/AGENTS.md` payload for one turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedWorkspaceAgentsMd {
    /// Body ready for [`workspace_agents_md_system_content`] (includes truncation notice when truncated).
    pub content: String,
    /// UTF-8 scalar count of `content`.
    pub chars: usize,
    /// `true` when the on-disk file exceeded the automatic prompt cap and was truncated.
    pub truncated: bool,
}

/// Wire body for the workspace `~/AGENTS.md` system message.
pub fn workspace_agents_md_system_content(body: &str) -> String {
    format!("{}{}", WORKSPACE_AGENTS_MD_SYSTEM_PREFIX, body.trim())
}

fn is_regular_dir_no_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|meta| !meta.file_type().is_symlink() && meta.file_type().is_dir())
        .unwrap_or(false)
}

/// Decode `bytes` as UTF-8. When `byte_cap_hit` is `true`, an incomplete trailing UTF-8
/// code point at the read cap boundary is trimmed instead of rejecting the whole file.
fn decode_bounded_utf8(bytes: &[u8], byte_cap_hit: bool) -> Option<String> {
    match std::str::from_utf8(bytes) {
        Ok(text) => Some(text.to_string()),
        Err(err) => {
            if byte_cap_hit && err.error_len().is_none() {
                let valid = &bytes[..err.valid_up_to()];
                std::str::from_utf8(valid).ok().map(str::to_string)
            } else {
                None
            }
        }
    }
}

fn truncate_cleanly(text: &str, max_chars: usize, force_truncated: bool) -> (String, bool) {
    let byte_end = text.char_indices().nth(max_chars).map(|(idx, _)| idx);

    if byte_end.is_none() && !force_truncated {
        return (text.to_string(), false);
    }

    let raw_prefix = match byte_end {
        Some(end) => &text[..end],
        None => text,
    };

    // Prefer snapping back to a line boundary when it keeps at least 80% of the cap.
    let snapped = if let Some(last_nl) = raw_prefix.rfind('\n')
        && last_nl >= (raw_prefix.len() * 4) / 5
    {
        &raw_prefix[..last_nl]
    } else {
        raw_prefix
    };

    let kept = snapped.trim_end();
    let mut out = String::with_capacity(kept.len() + WORKSPACE_AGENTS_MD_TRUNCATED_NOTICE.len());
    out.push_str(kept);
    out.push_str(WORKSPACE_AGENTS_MD_TRUNCATED_NOTICE);
    (out, true)
}

/// Safely load `<workspace_root>/<agent_id>/AGENTS.md` if it is a non-empty regular UTF-8 file.
///
/// Rejects invalid agent ids and symlinks on both the agent directory and `AGENTS.md`, bounds
/// disk reads to [`WORKSPACE_AGENTS_MD_MAX_READ_BYTES`], scrubs vaulted secrets via `redactor`
/// before truncation, and caps the body at [`WORKSPACE_AGENTS_MD_MAX_CHARS`].
pub fn load_workspace_agents_md(
    workspace_root: &Path,
    agent_id: &str,
    redactor: Option<&VaultRedactor>,
) -> Option<LoadedWorkspaceAgentsMd> {
    let valid_agent = AgentId::parse(agent_id)?;
    let agent_root = workspace_root.join(valid_agent.as_str());
    if !is_regular_dir_no_symlink(&agent_root) {
        return None;
    }

    let path = agent_root.join(WORKSPACE_AGENTS_MD_FILE_NAME);
    let (file, _meta) = open_workspace_regular_file(&path).ok()?;

    let mut buf = Vec::new();
    let max_read = WORKSPACE_AGENTS_MD_MAX_READ_BYTES.saturating_add(1);
    file.take(max_read).read_to_end(&mut buf).ok()?;

    let byte_cap_hit = (buf.len() as u64) > WORKSPACE_AGENTS_MD_MAX_READ_BYTES;
    if byte_cap_hit {
        buf.truncate(WORKSPACE_AGENTS_MD_MAX_READ_BYTES as usize);
    }

    let decoded = decode_bounded_utf8(&buf, byte_cap_hit)?;
    let stripped = decoded.strip_prefix('\u{feff}').unwrap_or(&decoded).trim();
    if stripped.is_empty() {
        return None;
    }

    // Scrub secrets BEFORE truncating so no secret spanning the truncation cut can leak.
    let scrubbed = match redactor {
        Some(r) if !r.is_empty() => r.redact_text(stripped),
        _ => stripped.to_string(),
    };
    let trimmed = scrubbed.trim();
    if trimmed.is_empty() {
        return None;
    }

    let (content, truncated) =
        truncate_cleanly(trimmed, WORKSPACE_AGENTS_MD_MAX_CHARS, byte_cap_hit);
    let chars = content.chars().count();
    Some(LoadedWorkspaceAgentsMd {
        content,
        chars,
        truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::ResolvedVaultSecret;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp_ws(label: &str) -> PathBuf {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "krewos-unit-agents-md-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp ws");
        dir
    }

    fn seed_file(ws: &Path, agent_id: &str, bytes: &[u8]) {
        let dir = ws.join(agent_id);
        fs::create_dir_all(&dir).expect("agent dir");
        fs::write(dir.join(WORKSPACE_AGENTS_MD_FILE_NAME), bytes).expect("write AGENTS.md");
    }

    #[test]
    fn missing_empty_and_invalid_agent_id_return_none() {
        let ws = temp_ws("missing-empty");
        assert!(load_workspace_agents_md(&ws, "helios", None).is_none());

        seed_file(&ws, "helios", b"   \n\t\r\n");
        assert!(load_workspace_agents_md(&ws, "helios", None).is_none());

        seed_file(&ws, "helios", "\u{feff}   \n".as_bytes());
        assert!(load_workspace_agents_md(&ws, "helios", None).is_none());

        assert!(load_workspace_agents_md(&ws, "../escape", None).is_none());
        assert!(load_workspace_agents_md(&ws, "", None).is_none());

        let _ = fs::remove_dir_all(&ws);
    }

    #[test]
    fn directory_or_invalid_utf8_returns_none() {
        let ws = temp_ws("dir-invalid");
        let dir_as_file = ws.join("helios").join(WORKSPACE_AGENTS_MD_FILE_NAME);
        fs::create_dir_all(&dir_as_file).expect("dir named AGENTS.md");
        assert!(load_workspace_agents_md(&ws, "helios", None).is_none());

        let _ = fs::remove_dir_all(&dir_as_file);
        seed_file(&ws, "helios", &[0xff, 0xfe, 0x00, 0x80]);
        assert!(load_workspace_agents_md(&ws, "helios", None).is_none());

        let _ = fs::remove_dir_all(&ws);
    }

    #[test]
    fn loads_valid_utf8_with_bom_and_exact_cap_without_truncation() {
        let ws = temp_ws("exact-cap");
        let exact = "a".repeat(WORKSPACE_AGENTS_MD_MAX_CHARS);
        let with_bom = format!("\u{feff}  {exact}  \n");
        seed_file(&ws, "helios", with_bom.as_bytes());

        let loaded = load_workspace_agents_md(&ws, "helios", None).expect("loaded");
        assert!(!loaded.truncated);
        assert_eq!(loaded.chars, WORKSPACE_AGENTS_MD_MAX_CHARS);
        assert_eq!(loaded.content, exact);

        let _ = fs::remove_dir_all(&ws);
    }

    #[test]
    fn truncates_over_cap_on_clean_newline_boundary_with_notice() {
        let ws = temp_ws("over-cap");
        let mut content = String::new();
        for i in 0..350 {
            content.push_str(&format!(
                "Line {i:03}: workspace navigation entry for module_{i:03}\n"
            ));
        }
        assert!(content.chars().count() > WORKSPACE_AGENTS_MD_MAX_CHARS);
        seed_file(&ws, "helios", content.as_bytes());

        let loaded = load_workspace_agents_md(&ws, "helios", None).expect("loaded");
        assert!(loaded.truncated);
        assert!(
            loaded
                .content
                .ends_with(WORKSPACE_AGENTS_MD_TRUNCATED_NOTICE)
        );
        let kept = loaded
            .content
            .strip_suffix(WORKSPACE_AGENTS_MD_TRUNCATED_NOTICE)
            .expect("notice");
        assert!(kept.chars().count() <= WORKSPACE_AGENTS_MD_MAX_CHARS);
        assert!(
            kept.lines()
                .last()
                .is_some_and(|line| line.contains("workspace navigation entry for module_")),
            "expected clean line boundary cut, got tail: {:?}",
            kept.lines().last()
        );

        let _ = fs::remove_dir_all(&ws);
    }

    #[test]
    fn bounded_read_handles_multibyte_utf8_at_byte_cap() {
        let ws = temp_ws("byte-cap-utf8");
        // Prefix with ASCII so a 3-byte UTF-8 char straddles WORKSPACE_AGENTS_MD_MAX_READ_BYTES.
        let mut bytes = vec![b'a'; (WORKSPACE_AGENTS_MD_MAX_READ_BYTES as usize) - 1];
        bytes.extend_from_slice("€€€".as_bytes());
        seed_file(&ws, "helios", &bytes);

        let loaded = load_workspace_agents_md(&ws, "helios", None).expect("loaded");
        assert!(loaded.truncated);
        assert!(
            loaded
                .content
                .ends_with(WORKSPACE_AGENTS_MD_TRUNCATED_NOTICE)
        );

        let _ = fs::remove_dir_all(&ws);
    }

    #[test]
    fn redacts_vault_secrets_even_across_truncation_boundary() {
        let ws = temp_ws("vault-boundary");
        let secret = "vault-secret-across-boundary-9988776655";
        let prefix = "x".repeat(WORKSPACE_AGENTS_MD_MAX_CHARS - 10);
        let body = format!("{prefix}{secret}\ntrailing text");
        seed_file(&ws, "helios", body.as_bytes());

        let redactor = VaultRedactor::new(&[ResolvedVaultSecret {
            scope: crate::vault::VaultScope::Agent("helios".to_string()),
            name: "BOUNDARY_SECRET".to_string(),
            label: "Boundary secret".to_string(),
            target_path: None,
            value: secret.to_string(),
        }]);
        let loaded = load_workspace_agents_md(&ws, "helios", Some(&redactor)).expect("loaded");
        assert!(loaded.truncated);
        assert!(!loaded.content.contains("vault-secret-across"));
        assert!(!loaded.content.contains(secret));

        let _ = fs::remove_dir_all(&ws);
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_agents_md_and_symlinked_agent_dir() {
        use std::os::unix::fs::symlink;

        let ws = temp_ws("symlink");
        let outside = ws.join("outside-secret.txt");
        fs::write(&outside, "TOP_SECRET_OUTSIDE_FILE").expect("outside");

        // Case 1: AGENTS.md itself is a symlink.
        let agent_dir = ws.join("helios");
        fs::create_dir_all(&agent_dir).expect("helios dir");
        symlink(&outside, agent_dir.join(WORKSPACE_AGENTS_MD_FILE_NAME)).expect("symlink file");
        assert!(load_workspace_agents_md(&ws, "helios", None).is_none());

        // Case 2: Agent directory itself is a symlink.
        let real_dir = ws.join("real-target");
        fs::create_dir_all(&real_dir).expect("real dir");
        fs::write(real_dir.join(WORKSPACE_AGENTS_MD_FILE_NAME), "REAL").expect("real file");
        symlink(&real_dir, ws.join("echo")).expect("symlink dir");
        assert!(load_workspace_agents_md(&ws, "echo", None).is_none());

        let _ = fs::remove_dir_all(&ws);
    }
}
