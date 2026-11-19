//! Crew Vault: AEAD encryption at rest (RFC 8439 ChaCha20-Poly1305 + RFC 5869 HKDF-SHA256),
//! out-of-band `request_secret` agent tool, blind `shell_exec` / workspace file injection,
//! multi-encoding output redaction (`VaultRedactor`), and HTTP / SSR console handlers.

use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};

pub use crypto::{
    KREWOS_VAULT_KEY_ENV, MIN_EXPLICIT_VAULT_KEY_LEN, VaultError, VaultKey,
    aead_chacha20_poly1305_open, aead_chacha20_poly1305_seal, hkdf_sha256_32,
};
pub use http::{
    PostVaultSecretBody, SubmitVaultRequestBody, SubmitVaultValuesWire, VaultResumeAction,
    VaultSecretViewDto, VaultSubmittedNameValue, decline_vault_request_core, delete_api_vault_item,
    get_api_vault, get_api_vault_item, load_vault_console_model, post_api_vault,
    post_api_vault_request_decline, post_api_vault_request_submit, secret_to_dto,
    submit_vault_request_core,
};
pub use redactor::{StreamingVaultRedactor, VaultRedactor};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::shell_exec::{AgentWorkdir, SandboxIdentity, ShellExecConfig};

mod crypto;
mod http;
mod redactor;

/// Built-in agent gateway tool name for requesting secrets from the user out-of-band.
pub const REQUEST_SECRET_TOOL_NAME: &str = "request_secret";

/// Audit token recorded when an agent calls `request_secret`.
pub const REQUEST_SECRET_AUDIT_TOKEN: &str = "audit-request-secret";

/// Maximum number of secret fields in a single `request_secret` card.
pub const MAX_SECRET_REQUEST_ITEMS: usize = 8;

/// Maximum secret value byte length (64 KiB).
pub const MAX_SECRET_VALUE_BYTES: usize = 64 * 1024;

/// Maximum secret label / description Unicode scalar length.
pub const MAX_SECRET_LABEL_CHARS: usize = 120;
pub const MAX_SECRET_DESCRIPTION_CHARS: usize = 500;
pub const MAX_SECRET_PROMPT_CHARS: usize = 500;

/// System prompt hint teaching the agent how to use `request_secret` and Vault secrets.
pub const REQUEST_SECRET_TOOL_SYSTEM_HINT: &str = concat!(
    "You can request sensitive credentials (API keys, tokens, passwords) from the user with the ",
    "request_secret tool. Never ask the user to paste secrets in plain chat messages. ",
    "When you call request_secret, KrewOS renders a secure password card in the conversation and ",
    "pauses your turn; once the user submits the secret, it is encrypted in your Vault, injected ",
    "as an environment variable (`$SECRET_NAME`) in every `shell_exec` call, and your turn resumes automatically. ",
    "Never echo or print secret values; reference them via `$SECRET_NAME` in commands."
);

/// Prefix for the system prompt block listing already-configured Vault secret names.
pub const VAULT_INVENTORY_SYSTEM_PREFIX: &str = "Configured Vault secrets available in your environment (values are never shown to you; reference via `$NAME` in `shell_exec`):";

/// Reserved environment variables that a Vault secret may never override.
const RESERVED_ENV_NAMES: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TERM",
    "TMPDIR",
    "TMP",
    "TEMP",
    "PWD",
    "OLDPWD",
    "SHLVL",
    "IFS",
    "CDPATH",
    "ENV",
    "BASH_ENV",
    "PROMPT_COMMAND",
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "LD_AUDIT",
    "LD_DEBUG",
    "DYLD_INSERT_LIBRARIES",
    "DYLD_LIBRARY_PATH",
    "HOMEBREW_CACHE",
    "HOMEBREW_PREFIX",
    "HOMEBREW_CELLAR",
    "HOMEBREW_REPOSITORY",
    "HOMEBREW_TEMP",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "ALL_PROXY",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "CURL_CA_BUNDLE",
];

// ============================================================================
// Domain Types & Validation
// ============================================================================

/// Scope of a Vault secret: strictly private to a single agent (`agent:<id>`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum VaultScope {
    Agent(String),
}

impl VaultScope {
    pub fn as_str(&self) -> String {
        match self {
            Self::Agent(id) => format!("agent:{id}"),
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if let Some(rest) = trimmed.strip_prefix("agent:") {
            let id = rest.trim();
            if !id.is_empty() && id.len() <= 128 && !id.contains('\0') {
                return Some(Self::Agent(id.to_string()));
            }
        }
        None
    }

    pub fn agent_id(&self) -> &str {
        match self {
            Self::Agent(id) => id.as_str(),
        }
    }
}

/// Validate and normalize an environment-variable style secret name (`[A-Z_][A-Z0-9_]{1,63}`).
pub fn validate_secret_name(raw: &str) -> Result<String, String> {
    let normalized = raw.trim().to_ascii_uppercase();
    if normalized.len() < 2 || normalized.len() > 64 {
        return Err("secret name must be 2 to 64 characters".into());
    }
    let mut chars = normalized.chars();
    let first = chars.next().unwrap_or('_');
    if !(first.is_ascii_uppercase() || first == '_') {
        return Err("secret name must start with A-Z or '_'".into());
    }
    if !chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_') {
        return Err("secret name may only contain A-Z, 0-9, and '_'".into());
    }
    if normalized.starts_with("KREWOS_") {
        return Err("secret name cannot start with reserved prefix KREWOS_".into());
    }
    if RESERVED_ENV_NAMES.contains(&normalized.as_str()) {
        return Err(format!(
            "secret name `{normalized}` is reserved by the sandbox"
        ));
    }
    Ok(normalized)
}

/// Validate an optional relative workspace file path (`target_path`) where the secret should be written.
pub fn validate_secret_target_path(raw: Option<&str>) -> Result<Option<String>, String> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if raw.len() > 512 {
        return Err("target_path must be at most 512 characters".into());
    }
    if raw.starts_with('/') || raw.starts_with('\\') || raw.contains('\\') {
        return Err("target_path must be a relative path inside the workspace".into());
    }
    if raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("target_path must not contain control characters".into());
    }
    let mut parts = Vec::new();
    for seg in raw.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err("target_path must not contain empty, '.', or '..' segments".into());
        }
        if seg.len() > 255 {
            return Err("target_path segment is too long".into());
        }
        parts.push(seg);
    }
    if parts.is_empty() || parts.len() > 16 {
        return Err("target_path nesting depth must be between 1 and 16".into());
    }
    Ok(Some(parts.join("/")))
}

pub fn validate_secret_value(raw: &str) -> Result<String, String> {
    if raw.is_empty() {
        return Err("secret value must not be empty".into());
    }
    if raw.len() > MAX_SECRET_VALUE_BYTES {
        return Err(format!(
            "secret value must be at most {MAX_SECRET_VALUE_BYTES} bytes"
        ));
    }
    if raw.contains('\0') {
        return Err("secret value must not contain NUL bytes".into());
    }
    Ok(raw.to_string())
}

pub fn validate_secret_label(raw: &str, fallback_name: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(fallback_name.to_string());
    }
    if trimmed.chars().count() > MAX_SECRET_LABEL_CHARS {
        return Err(format!(
            "label must be at most {MAX_SECRET_LABEL_CHARS} characters"
        ));
    }
    Ok(trimmed.to_string())
}

pub fn validate_secret_description(raw: Option<&str>) -> Result<Option<String>, String> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if trimmed.chars().count() > MAX_SECRET_DESCRIPTION_CHARS {
        return Err(format!(
            "description must be at most {MAX_SECRET_DESCRIPTION_CHARS} characters"
        ));
    }
    Ok(Some(trimmed.to_string()))
}

/// Stored Vault secret row metadata (plus encrypted payload in SQLite).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultSecretRow {
    pub id: String,
    pub scope: VaultScope,
    pub name: String,
    pub label: String,
    pub description: Option<String>,
    pub target_path: Option<String>,
    pub ciphertext_b64: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// Decrypted secret ready for `shell_exec` env injection or redaction. Never serialized to wire!
#[derive(Clone, PartialEq, Eq)]
pub struct ResolvedVaultSecret {
    pub scope: VaultScope,
    pub name: String,
    pub label: String,
    pub target_path: Option<String>,
    pub value: String,
}

impl fmt::Debug for ResolvedVaultSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedVaultSecret")
            .field("scope", &self.scope)
            .field("name", &self.name)
            .field("target_path", &self.target_path)
            .field("value", &"[REDACTED]")
            .finish()
    }
}

/// Status of an agent's out-of-band `request_secret` card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VaultRequestStatus {
    Pending,
    Submitted,
    Declined,
    Cancelled,
}

impl VaultRequestStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Submitted => "submitted",
            Self::Declined => "declined",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pending" => Some(Self::Pending),
            "submitted" | "stored" | "fulfilled" => Some(Self::Submitted),
            "declined" | "refused" => Some(Self::Declined),
            "cancelled" | "canceled" | "superseded" => Some(Self::Cancelled),
            _ => None,
        }
    }
}

const fn default_secret_item_required() -> bool {
    true
}

/// Returns `true` when `label` or `description` explicitly indicates that a secret is optional
/// (e.g. `(optional)`, `(optionnel)`, `facultatif`).
pub fn secret_item_mentions_optional(label: &str, description: Option<&str>) -> bool {
    fn text_is_optional(text: &str) -> bool {
        let lower = text.to_lowercase();
        lower.contains("optional") || lower.contains("optionnel") || lower.contains("facultatif")
    }
    text_is_optional(label) || description.is_some_and(text_is_optional)
}

/// One secret field requested inside a `request_secret` tool call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultRequestItemSpec {
    pub name: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_path: Option<String>,
    #[serde(default = "default_secret_item_required")]
    pub required: bool,
}

impl VaultRequestItemSpec {
    /// Whether this secret item must be provided by the user before submitting the card.
    pub fn is_required(&self) -> bool {
        self.required && !secret_item_mentions_optional(&self.label, self.description.as_deref())
    }
}

/// Stored `request_secret` row in `vault_secret_requests`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultSecretRequestRow {
    pub id: String,
    pub thread_id: String,
    pub turn_id: Option<String>,
    pub call_id: String,
    pub agent_id: String,
    pub prompt: Option<String>,
    pub items: Vec<VaultRequestItemSpec>,
    pub status: VaultRequestStatus,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

// ============================================================================
// System Prompt Inventory & `request_secret` Tool Spec / Parsing
// ============================================================================

/// Format the system prompt block listing the names (never values) of configured Vault secrets.
pub fn vault_inventory_system_content(secrets: &[VaultSecretRow]) -> Option<String> {
    if secrets.is_empty() {
        return None;
    }
    let mut names = std::collections::BTreeSet::new();
    for row in secrets {
        names.insert(row.name.clone());
    }
    let mut lines = Vec::with_capacity(names.len() + 1);
    lines.push(VAULT_INVENTORY_SYSTEM_PREFIX.to_string());
    for name in names {
        lines.push(format!("- `${name}` (env var)"));
    }
    Some(lines.join("\n"))
}

/// OpenAI function tool wire definition for `request_secret`.
pub fn request_secret_openai_tool_wire() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": REQUEST_SECRET_TOOL_NAME,
            "description": "Ask the user to securely provide one or more secrets (API keys, tokens, credentials) via an encrypted out-of-band password card. The secret values never enter the chat or LLM context; they are stored in your Vault and injected as `$NAME` in `shell_exec` and interactive terminals. Calling this tool pauses your current turn until the user submits or declines the card.",
            "parameters": {
                "type": "object",
                "properties": {
                    "prompt": {
                        "type": "string",
                        "description": "Short message shown on the secret card explaining what the secret(s) will be used for."
                    },
                    "secrets": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": MAX_SECRET_REQUEST_ITEMS,
                        "items": {
                            "type": "object",
                            "properties": {
                                "name": {
                                    "type": "string",
                                    "description": "Environment variable name in UPPER_SNAKE_CASE (e.g. `STRIPE_API_KEY`, `AWS_SECRET_ACCESS_KEY`)."
                                },
                                "label": {
                                    "type": "string",
                                    "description": "Human-friendly field label displayed to the user."
                                },
                                "description": {
                                    "type": "string",
                                    "description": "Optional helper text (e.g. where to find the key or expected format)."
                                },
                                "required": {
                                    "type": "boolean",
                                    "description": "Whether the user must fill this secret to submit the card (defaults to `true`). Set to `false` for optional fields like `AWS_SESSION_TOKEN`."
                                }
                            },
                            "required": ["name", "label"]
                        }
                    }
                },
                "required": ["secrets"]
            }
        }
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedSecretRequestCall {
    pub prompt: Option<String>,
    pub items: Vec<VaultRequestItemSpec>,
}

/// Parse and validate arguments to `request_secret` (supports both `secrets: [...]` and single top-level `{name, label, ...}`).
pub fn parse_request_secret_arguments(
    arguments: &Value,
) -> Result<ParsedSecretRequestCall, String> {
    let obj = arguments
        .as_object()
        .ok_or_else(|| "arguments must be a JSON object".to_string())?;

    let prompt = match obj.get("prompt").and_then(Value::as_str) {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else if trimmed.chars().count() > MAX_SECRET_PROMPT_CHARS {
                return Err(format!(
                    "prompt must be at most {MAX_SECRET_PROMPT_CHARS} characters"
                ));
            } else {
                Some(trimmed.to_string())
            }
        }
        None => None,
    };

    let raw_items: Vec<&Value> = if let Some(arr) = obj.get("secrets").and_then(Value::as_array) {
        arr.iter().collect()
    } else if obj.contains_key("name") {
        vec![arguments]
    } else {
        return Err("missing required `secrets` array".into());
    };

    if raw_items.is_empty() {
        return Err("at least one secret item is required".into());
    }
    if raw_items.len() > MAX_SECRET_REQUEST_ITEMS {
        return Err(format!(
            "at most {MAX_SECRET_REQUEST_ITEMS} secrets may be requested at once"
        ));
    }

    let mut items = Vec::with_capacity(raw_items.len());
    for raw_item in raw_items {
        let item_obj = raw_item
            .as_object()
            .ok_or_else(|| "each secret item must be an object".to_string())?;
        let raw_name = item_obj
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| "secret item `name` is required".to_string())?;
        let name = validate_secret_name(raw_name)?;
        let raw_label = item_obj
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or(&name);
        let label = validate_secret_label(raw_label, &name)?;
        let description =
            validate_secret_description(item_obj.get("description").and_then(Value::as_str))?;
        let target_path =
            validate_secret_target_path(item_obj.get("target_path").and_then(Value::as_str))?;
        let explicit_required = item_obj
            .get("required")
            .and_then(Value::as_bool)
            .or_else(|| {
                item_obj
                    .get("optional")
                    .and_then(Value::as_bool)
                    .map(|opt| !opt)
            })
            .unwrap_or(true);
        let required =
            explicit_required && !secret_item_mentions_optional(&label, description.as_deref());
        if items
            .iter()
            .any(|existing: &VaultRequestItemSpec| existing.name == name)
        {
            return Err(format!("duplicate secret name `{name}` in request"));
        }
        items.push(VaultRequestItemSpec {
            name,
            label,
            description,
            target_path,
            required,
        });
    }

    Ok(ParsedSecretRequestCall { prompt, items })
}

/// Build the async [`crate::gateway::VaultRequestToolHandler`] bound to `state`, `thread_id`, and `turn_id`.
pub fn build_vault_request_tool_handler(
    state: crate::api_state::RuntimeApiState,
    thread_id: Option<String>,
    turn_id: Option<String>,
) -> crate::gateway::VaultRequestToolHandler {
    std::sync::Arc::new(
        move |acting_agent_id: String, call_id: String, arguments: Value| {
            let state = state.clone();
            let thread_id = thread_id.clone();
            let turn_id = turn_id.clone();
            Box::pin(async move {
                execute_request_secret_tool_call(
                    &state,
                    &acting_agent_id,
                    thread_id.as_deref(),
                    turn_id.as_deref(),
                    &call_id,
                    &arguments,
                )
                .await
            })
        },
    )
}

async fn execute_request_secret_tool_call(
    state: &crate::api_state::RuntimeApiState,
    acting_agent_id: &str,
    thread_id: Option<&str>,
    turn_id: Option<&str>,
    call_id: &str,
    arguments: &Value,
) -> (bool, Value, Option<String>) {
    let parsed = match parse_request_secret_arguments(arguments) {
        Ok(parsed) => parsed,
        Err(detail) => {
            return (
                false,
                json!({
                    "error": "invalid_request_secret_arguments",
                    "detail": detail,
                }),
                None,
            );
        }
    };
    let agent_owned = acting_agent_id.to_string();
    let thread_opt = thread_id
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string);
    let turn_opt = turn_id.filter(|s| !s.trim().is_empty()).map(str::to_string);
    let call_id_owned = call_id.to_string();
    let prompt_for_store = parsed.prompt.clone();
    let items_for_store = parsed.items.clone();

    let created = state
        .call_store(move |store| {
            let resolved_thread_id = match thread_opt {
                Some(tid) => tid,
                None => store.find_or_create_agent_owned_thread(&agent_owned)?.id,
            };
            store.create_vault_secret_request(
                &resolved_thread_id,
                turn_opt.as_deref(),
                &call_id_owned,
                &agent_owned,
                prompt_for_store.as_deref(),
                &items_for_store,
            )
        })
        .await;

    match created {
        Ok((req, outbox)) => {
            state.event_bus().publish_with_seq(outbox.seq, outbox.event);
            let names: Vec<&str> = req.items.iter().map(|i| i.name.as_str()).collect();
            let fallback_reply = req.prompt.clone().unwrap_or_else(|| {
                format!(
                    "Please enter {} in the secure Vault card below to continue.",
                    names.join(", ")
                )
            });
            (
                true,
                json!({
                    "status": "awaiting_user_secret",
                    "request_id": req.id,
                    "secrets": names,
                    "note": "The user is being prompted via a secure input card. This turn will pause now and resume automatically once the user submits or declines."
                }),
                Some(fallback_reply),
            )
        }
        Err(err) => (
            false,
            json!({
                "error": "request_secret_failed",
                "detail": err.to_string(),
            }),
            None,
        ),
    }
}

// ============================================================================
// Workspace File Materialization (`target_path` with mode 0600)
// ============================================================================

#[cfg(unix)]
const SCRIPT_WRITE_SECRET_FILE: &str = concat!(
    "[ ! -L \"$1\" ] && [ -d \"$1\" ] && cd -- \"$1\" && ",
    "umask 0077 && ",
    "cur=\".\" && dir=\".\" && rel=\"$2\" && ",
    "while [ \"${rel#*/}\" != \"$rel\" ]; do ",
    "seg=\"${rel%%/*}\"; rel=\"${rel#*/}\"; cur=\"$cur/$seg\"; ",
    "if [ -L \"$cur\" ]; then exit 1; fi; ",
    "mkdir -p -m 0700 -- \"$cur\" && ",
    "(chmod 0700 -- \"$cur\" 2>/dev/null || true) && ",
    "if [ -L \"$cur\" ] || [ ! -d \"$cur\" ]; then exit 1; fi; ",
    "dir=\"$cur\"; ",
    "done && ",
    "target=\"$dir/$rel\" && ",
    "[ ! -L \"$target\" ] && [ ! -d \"$target\" ] && ",
    "tmp=\"$dir/.krewos-secret-$3.tmp\" && ",
    "(set -C; cat > \"$tmp\") && ",
    "chmod 0600 -- \"$tmp\" && ",
    "mv -f -- \"$tmp\" \"$target\" || { rm -f -- \"$tmp\" 2>/dev/null; exit 1; }"
);

#[cfg(unix)]
const SCRIPT_REMOVE_SECRET_FILE: &str = concat!(
    "[ ! -L \"$1\" ] && [ -d \"$1\" ] && cd -- \"$1\" && ",
    "cur=\".\" && rel=\"$2\" && ",
    "while [ \"${rel#*/}\" != \"$rel\" ]; do ",
    "seg=\"${rel%%/*}\"; rel=\"${rel#*/}\"; cur=\"$cur/$seg\"; ",
    "if [ -L \"$cur\" ] || [ ! -d \"$cur\" ]; then exit 0; fi; ",
    "done && ",
    "target=\"$cur/$rel\" && ",
    "[ ! -L \"$target\" ] && rm -f -- \"$target\""
);

fn verify_no_symlink_components(root: &Path, rel_path: &str) -> Result<PathBuf, String> {
    if let Ok(meta) = std::fs::symlink_metadata(root)
        && meta.file_type().is_symlink()
    {
        return Err("agent workspace root must not be a symlink".into());
    }
    let mut current = root.to_path_buf();
    for seg in rel_path.split('/') {
        current.push(seg);
        if let Ok(meta) = std::fs::symlink_metadata(&current)
            && meta.file_type().is_symlink()
        {
            return Err(" refusing to traverse symlink in workspace".into());
        }
    }
    Ok(current)
}

fn random_tempfile_hex_suffix() -> Result<String, String> {
    let mut nonce = [0u8; 16];
    getrandom::getrandom(&mut nonce).map_err(|e| format!("OS entropy unavailable: {e}"))?;
    Ok(nonce.iter().map(|b| format!("{b:02x}")).collect())
}

/// Write a secret with `target_path` into `<workspace_root>/<agent_id>/<target_path>` with mode `0600`.
pub fn materialize_secret_file_for_agent(
    shell_cfg: &ShellExecConfig,
    agent_id: &str,
    rel_path: &str,
    value: &str,
) -> Result<(), String> {
    let valid_rel = validate_secret_target_path(Some(rel_path))?
        .ok_or_else(|| "empty target_path".to_string())?;
    let workdir =
        AgentWorkdir::parse(agent_id.trim()).ok_or_else(|| "invalid agent_id".to_string())?;
    let agent_root = shell_cfg.workspace_root().join(workdir.as_str());
    let nonce_hex = random_tempfile_hex_suffix()?;

    match shell_cfg.identity() {
        SandboxIdentity::Inherit => {
            let target_file = verify_no_symlink_components(&agent_root, &valid_rel)?;
            let parent_dir = target_file
                .parent()
                .ok_or_else(|| "invalid target_path parent".to_string())?
                .to_path_buf();
            std::fs::create_dir_all(&parent_dir).map_err(|e| e.to_string())?;
            let target_file = verify_no_symlink_components(&agent_root, &valid_rel)?;
            let tmp_path = parent_dir.join(format!(".krewos-vault-{nonce_hex}.tmp"));
            {
                let mut opts = std::fs::OpenOptions::new();
                opts.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    opts.mode(0o600);
                }
                let mut file = opts.open(&tmp_path).map_err(|e| e.to_string())?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    file.set_permissions(std::fs::Permissions::from_mode(0o600))
                        .map_err(|e| {
                            let _ = std::fs::remove_file(&tmp_path);
                            e.to_string()
                        })?;
                }
                if let Err(err) = file
                    .write_all(value.as_bytes())
                    .and_then(|_| file.sync_all())
                {
                    let _ = std::fs::remove_file(&tmp_path);
                    return Err(err.to_string());
                }
            }
            std::fs::rename(&tmp_path, &target_file).map_err(|e| {
                let _ = std::fs::remove_file(&tmp_path);
                e.to_string()
            })?;
            Ok(())
        }
        #[cfg(unix)]
        SandboxIdentity::SwitchTo { uid, gid } => {
            use std::os::unix::process::CommandExt;
            use std::process::{Command, Stdio};
            crate::shell_exec::ensure_agent_workspace_dir_sync(
                shell_cfg.workspace_root(),
                shell_cfg.workspace_identity(),
                workdir.as_str(),
            )
            .map_err(|e| e.to_string())?;
            let mut cmd = Command::new("/bin/bash");
            cmd.arg("-c")
                .arg(SCRIPT_WRITE_SECRET_FILE)
                .arg("krewos_vault_write")
                .arg(&agent_root)
                .arg(&valid_rel)
                .arg(&nonce_hex)
                .env_clear()
                .env(
                    "PATH",
                    "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
                )
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .uid(uid.get())
                .gid(gid.get());
            let mut child = cmd.spawn().map_err(|e| e.to_string())?;
            if let Some(mut stdin) = child.stdin.take() {
                stdin
                    .write_all(value.as_bytes())
                    .map_err(|e| e.to_string())?;
            }
            let output = child.wait_with_output().map_err(|e| e.to_string())?;
            if !output.status.success() {
                return Err("sandbox helper failed to materialize secret file".into());
            }
            Ok(())
        }
        #[cfg(not(unix))]
        SandboxIdentity::SwitchTo { .. } => Err("SwitchTo is only supported on Unix".into()),
    }
}

/// Remove a materialized secret file when the secret is deleted from the Vault.
pub fn remove_secret_file_for_agent(shell_cfg: &ShellExecConfig, agent_id: &str, rel_path: &str) {
    let Ok(Some(valid_rel)) = validate_secret_target_path(Some(rel_path)) else {
        return;
    };
    let Some(workdir) = AgentWorkdir::parse(agent_id.trim()) else {
        return;
    };
    let agent_root = shell_cfg.workspace_root().join(workdir.as_str());
    match shell_cfg.identity() {
        SandboxIdentity::Inherit => {
            let Ok(target_file) = verify_no_symlink_components(&agent_root, &valid_rel) else {
                return;
            };
            let _ = std::fs::remove_file(target_file);
        }
        #[cfg(unix)]
        SandboxIdentity::SwitchTo { uid, gid } => {
            use std::os::unix::process::CommandExt;
            use std::process::{Command, Stdio};
            let mut cmd = Command::new("/bin/bash");
            cmd.arg("-c")
                .arg(SCRIPT_REMOVE_SECRET_FILE)
                .arg("krewos_vault_rm")
                .arg(&agent_root)
                .arg(&valid_rel)
                .env_clear()
                .env(
                    "PATH",
                    "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
                )
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .uid(uid.get())
                .gid(gid.get());
            let _ = cmd.status();
        }
        #[cfg(not(unix))]
        SandboxIdentity::SwitchTo { .. } => {}
    }
}

#[cfg(test)]
mod tests {
    use base64::Engine;
    use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};

    use super::*;

    fn decode_hex(hex: &str) -> Vec<u8> {
        let clean: String = hex.chars().filter(|c| !c.is_whitespace()).collect();
        (0..clean.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&clean[i..i + 2], 16).expect("hex byte"))
            .collect()
    }

    #[test]
    fn rfc5869_hkdf_sha256_test_case_1_matches_official_vector() {
        let ikm = [0x0bu8; 22];
        let salt = decode_hex("000102030405060708090a0b0c");
        let info = decode_hex("f0f1f2f3f4f5f6f7f8f9");
        let okm = hkdf_sha256_32(&salt, &ikm, &info);
        let expected =
            decode_hex("3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf");
        assert_eq!(okm.as_slice(), expected.as_slice());
    }

    #[test]
    fn rfc8439_section_2_8_2_chacha20_poly1305_aead_matches_official_vector() {
        let key_vec =
            decode_hex("808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f");
        let mut key = [0u8; 32];
        key.copy_from_slice(&key_vec);
        let nonce_vec = decode_hex("070000004041424344454647");
        let mut nonce = [0u8; 12];
        nonce.copy_from_slice(&nonce_vec);
        let aad = decode_hex("50515253c0c1c2c3c4c5c6c7");
        let plaintext =
            b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";

        let (ciphertext, tag) = aead_chacha20_poly1305_seal(&key, &nonce, &aad, plaintext);
        let expected_ct = decode_hex(
            "d31a8d34648e60db7b86afbc53ef7ec2a4aded51296e08fea9e2b5a736ee62d6\
             3dbea45e8ca9671282fafb69da92728b1a71de0a9e060b2905d6a5b67ecd3b36\
             92ddbd7f2d778b8c9803aee328091b58fab324e4fad675945585808b4831d7bc\
             3ff4def08e4b7a9de576d26586cec64b6116",
        );
        let expected_tag = decode_hex("1ae10b594f09e26a7e902ecbd0600691");
        assert_eq!(ciphertext, expected_ct);
        assert_eq!(tag.as_slice(), expected_tag.as_slice());

        let opened =
            aead_chacha20_poly1305_open(&key, &nonce, &aad, &ciphertext, &tag).expect("open");
        assert_eq!(opened.as_slice(), &plaintext[..]);
    }

    #[test]
    fn vault_key_encrypt_decrypt_round_trips_and_rejects_tampered_aad_or_ciphertext() {
        let key = VaultKey::from_ikm(b"unit-test-master-secret");
        let scope = VaultScope::Agent("helios".into());
        let encrypted = key
            .encrypt(&scope, "STRIPE_API_KEY", "sk_live_9876543210abcdef")
            .expect("encrypt");
        assert!(encrypted.starts_with("v1:"));
        assert!(!encrypted.contains("sk_live"));

        let decrypted = key
            .decrypt(&scope, "STRIPE_API_KEY", &encrypted)
            .expect("decrypt");
        assert_eq!(decrypted, "sk_live_9876543210abcdef");

        // Wrong secret name in AAD fails authentication
        assert!(key.decrypt(&scope, "OTHER_KEY", &encrypted).is_err());
        // Wrong agent scope in AAD fails authentication
        assert!(
            key.decrypt(
                &VaultScope::Agent("nyx".into()),
                "STRIPE_API_KEY",
                &encrypted
            )
            .is_err()
        );
        // Shared/global scopes are rejected at parse time
        assert!(VaultScope::parse("crew").is_none());
        assert!(VaultScope::parse("all").is_none());
        assert!(VaultScope::parse("").is_none());
    }

    #[test]
    fn vault_key_fallback_is_not_static_seed_and_secret_bodies_redact_debug() {
        let k1 = VaultKey::from_lookup(|_| None);
        let k2 = VaultKey::from_lookup(|_| None);
        let legacy_static = VaultKey::from_ikm(b"krewos-default-test-vault-seed");
        assert_eq!(
            k1, k2,
            "within one process, fallback VaultKey must remain consistent"
        );
        assert_ne!(
            k1, legacy_static,
            "fallback VaultKey must never use a hardcoded static seed"
        );

        let post = PostVaultSecretBody {
            id: None,
            scope: "agent:helios".into(),
            name: "STRIPE_KEY".into(),
            label: "Stripe".into(),
            description: None,
            target_path: None,
            value: "sk_live_ultra_secret_value_999".into(),
        };
        let post_dbg = format!("{post:?}");
        assert!(!post_dbg.contains("sk_live_ultra_secret_value_999"));
        assert!(post_dbg.contains("[REDACTED]"));

        let kv = VaultSubmittedNameValue {
            name: "STRIPE_KEY".into(),
            value: "sk_live_ultra_secret_value_999".into(),
        };
        let req = SubmitVaultRequestBody {
            scope: Some("agent:helios".into()),
            values: SubmitVaultValuesWire::List(vec![kv]),
        };
        let req_dbg = format!("{req:?}");
        assert!(!req_dbg.contains("sk_live_ultra_secret_value_999"));
        assert!(req_dbg.contains("[REDACTED]"));

        let req_map = SubmitVaultRequestBody {
            scope: Some("agent:helios".into()),
            values: SubmitVaultValuesWire::Map(std::collections::BTreeMap::from([(
                "STRIPE_KEY".into(),
                "sk_live_ultra_secret_map_value_888".into(),
            )])),
        };
        let req_map_dbg = format!("{req_map:?}");
        assert!(!req_map_dbg.contains("sk_live_ultra_secret_map_value_888"));
        assert!(req_map_dbg.contains("[REDACTED]"));
    }

    #[test]
    fn secret_name_validation_enforces_upper_snake_and_blocks_reserved_vars() {
        assert_eq!(
            validate_secret_name(" stripe_api_key ").expect("valid"),
            "STRIPE_API_KEY"
        );
        assert!(validate_secret_name("PATH").is_err());
        assert!(validate_secret_name("LD_PRELOAD").is_err());
        assert!(validate_secret_name("KREWOS_LLM_API_KEY").is_err());
        assert!(validate_secret_name("1INVALID").is_err());
        assert!(validate_secret_name("A").is_err());
    }

    #[test]
    fn target_path_validation_rejects_traversal_and_absolute_paths() {
        assert_eq!(
            validate_secret_target_path(Some(".config/stripe/key")).expect("valid"),
            Some(".config/stripe/key".to_string())
        );
        assert_eq!(
            validate_secret_target_path(Some("  ")).expect("empty"),
            None
        );
        assert!(validate_secret_target_path(Some("/etc/passwd")).is_err());
        assert!(validate_secret_target_path(Some("../secret")).is_err());
        assert!(validate_secret_target_path(Some("a/../../b")).is_err());
        assert!(validate_secret_target_path(Some("a\\b")).is_err());
    }

    #[test]
    fn vault_redactor_scrubs_raw_base64_and_url_encoded_forms() {
        let secret_val = "sk_live_ab+cd/ef=12345";
        let redactor = VaultRedactor::new(&[ResolvedVaultSecret {
            scope: VaultScope::Agent("helios".into()),
            name: "STRIPE_API_KEY".into(),
            label: "Stripe Key".into(),
            target_path: None,
            value: secret_val.into(),
        }]);

        let b64_std = STANDARD.encode(secret_val.as_bytes());
        let b64_url = URL_SAFE_NO_PAD.encode(secret_val.as_bytes());
        let url_enc: String = form_urlencoded::byte_serialize(secret_val.as_bytes()).collect();

        let noisy_output =
            format!("raw={secret_val}\nb64={b64_std}\nb64url={b64_url}\nurl={url_enc}\ndone");
        let scrubbed = redactor.redact_text(&noisy_output);
        assert!(!scrubbed.contains(secret_val));
        assert!(!scrubbed.contains(&b64_std));
        assert!(!scrubbed.contains(&b64_url));
        assert!(!scrubbed.contains(&url_enc));
        assert_eq!(
            scrubbed,
            "raw=[REDACTED:STRIPE_API_KEY]\nb64=[REDACTED:STRIPE_API_KEY]\nb64url=[REDACTED:STRIPE_API_KEY]\nurl=[REDACTED:STRIPE_API_KEY]\ndone"
        );
    }

    #[test]
    fn parse_request_secret_arguments_accepts_multi_and_single_shorthand() {
        let multi = json!({
            "prompt": "Provide AWS credentials",
            "secrets": [
                { "name": "aws_access_key_id", "label": "Access Key ID" },
                { "name": "AWS_SECRET_ACCESS_KEY", "label": "Secret Key", "target_path": ".aws/secret" },
                { "name": "AWS_SESSION_TOKEN", "label": "AWS Session Token (optionnel)", "description": "AWS Session Token (optionnel si credentials temporaires/SSO/STS)" },
                { "name": "AWS_REGION", "label": "Default Region", "required": false }
            ]
        });
        let parsed = parse_request_secret_arguments(&multi).expect("multi");
        assert_eq!(parsed.prompt.as_deref(), Some("Provide AWS credentials"));
        assert_eq!(parsed.items.len(), 4);
        assert_eq!(parsed.items[0].name, "AWS_ACCESS_KEY_ID");
        assert!(parsed.items[0].is_required());
        assert_eq!(parsed.items[1].target_path.as_deref(), Some(".aws/secret"));
        assert!(parsed.items[1].is_required());
        assert_eq!(parsed.items[2].name, "AWS_SESSION_TOKEN");
        assert!(
            !parsed.items[2].is_required(),
            "field labeled `(optionnel)` must be treated as optional"
        );
        assert_eq!(parsed.items[3].name, "AWS_REGION");
        assert!(
            !parsed.items[3].is_required(),
            "field with `required: false` must be treated as optional"
        );

        let single = json!({
            "name": "github_token",
            "label": "GitHub PAT"
        });
        let parsed_single = parse_request_secret_arguments(&single).expect("single");
        assert_eq!(parsed_single.items.len(), 1);
        assert_eq!(parsed_single.items[0].name, "GITHUB_TOKEN");
        assert!(parsed_single.items[0].is_required());
    }

    #[test]
    fn streaming_vault_redactor_scrubs_secrets_split_across_chunks_and_overlapping_prefixes() {
        let redactor = VaultRedactor::new(&[
            ResolvedVaultSecret {
                scope: VaultScope::Agent("helios".into()),
                name: "SHORT_KEY".into(),
                label: "Short".into(),
                target_path: None,
                value: "sk_live_1234".into(),
            },
            ResolvedVaultSecret {
                scope: VaultScope::Agent("helios".into()),
                name: "LONG_KEY".into(),
                label: "Long".into(),
                target_path: None,
                value: "sk_live_12345678".into(),
            },
        ]);

        let mut stream = StreamingVaultRedactor::default();
        let mut out = Vec::new();
        out.extend_from_slice(&stream.push_chunk(b"hdr=sk_live_", &redactor));
        out.extend_from_slice(&stream.push_chunk(b"1234", &redactor));
        out.extend_from_slice(&stream.push_chunk(b"5678\r\ntail=sk_live_", &redactor));
        out.extend_from_slice(&stream.push_chunk(b"1234!", &redactor));
        out.extend_from_slice(&stream.flush(&redactor));

        assert_eq!(
            String::from_utf8(out).expect("utf8"),
            "hdr=[REDACTED:LONG_KEY]\r\ntail=[REDACTED:SHORT_KEY]!"
        );
    }
}
