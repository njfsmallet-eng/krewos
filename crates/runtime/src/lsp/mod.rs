//! Zero-conf sandboxed Language Server Protocol (LSP) bridge for KrewOS workspace tools.
//!
//! Provides automatic post-edit `Error` diagnostics on `write_file` / `edit_file` and the unified
//! `lsp` workspace tool (`definition`, `references`, `hover`, `symbols`, `diagnostics`), running
//! each language server under the acting agent's sandbox UID/GID with scrubbed environment,
//! confined `rootUri`, LRU memory bounds (`max = 3`), and 3-minute idle TTL eviction.

pub mod manager;
pub mod protocol;
pub mod provision;
pub mod servers;

pub use manager::{
    BATCH_POST_EDIT_LSP_MAX_WAIT, DEFAULT_LSP_IDLE_TTL, DEFAULT_MAX_ACTIVE_LSP_SERVERS,
    EXPLICIT_LSP_MAX_WAIT, LspAcquireError, LspDiagnosticItem, LspLocationRaw, LspManager,
    LspSymbolRaw, LspWorkspaceSymbolRaw, POST_EDIT_LSP_MAX_WAIT, POST_EDIT_LSP_SETTLE_QUIET,
    POST_EDIT_MAX_DIAGNOSTICS, SharedLspManager,
};
pub use protocol::{
    LspProtocolError, MAX_LSP_FRAME_BYTES, PositionResolveError, ResolvedLspPosition,
    file_path_to_uri, read_lsp_message, resolve_lsp_position, uri_to_file_path,
    utf16_pos_to_1_based, write_lsp_message,
};
pub use provision::{
    KREWOS_LSP_BIN_DIR, KREWOS_LSP_BUN_BIN_DIR, KREWOS_LSP_BUN_DIR, KREWOS_LSP_ROOT_DIR,
    LspProvisioner, ProvisionStatus, resolve_binary_in_path,
};
pub use servers::{LspLanguage, detect_lsp_language, resolve_project_root};

/// Environment toggle (`1`/`true` by default; `0`/`false` disables LSP bridge).
pub const KREWOS_LSP_ENABLED_ENV: &str = "KREWOS_LSP_ENABLED";

/// Parse `KREWOS_LSP_ENABLED` from an environment lookup closure (`true` when unset).
pub fn lsp_enabled_from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<bool, String> {
    let raw = lookup(KREWOS_LSP_ENABLED_ENV)
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    match raw.as_deref().map(str::to_ascii_lowercase).as_deref() {
        None | Some("1") | Some("true") => Ok(true),
        Some("0") | Some("false") => Ok(false),
        Some(_) => Err(format!(
            "{KREWOS_LSP_ENABLED_ENV} must be 0, 1, true, or false (got {:?})",
            raw.unwrap_or_default()
        )),
    }
}
