//! Explicit least-privilege process configuration for stdio MCP servers.
use std::collections::HashMap;
use std::num::NonZeroU32;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum McpSandboxError {
    #[error(
        "MCP UID and GID must both be non-zero integers; root requires an explicit MCP identity"
    )]
    Identity,
    #[error("MCP servers cannot receive runtime authentication or LLM environment variables")]
    RuntimeSecret,
}

enum Identity {
    LocalUser,
    Drop { uid: NonZeroU32, gid: NonZeroU32 },
}
pub struct StdioSandbox {
    identity: Identity,
}
pub struct StdioCommand {
    pub program: String,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
}

/// Explicit exports and environment references cannot expose control-plane secrets.
pub fn runtime_secret_variable(name: &str) -> bool {
    name == "KREWOS_BROWSER_MCP_TOKEN"
        || name == "KREWOS_BREW_PROXY_TOKEN"
        || name == crate::vault::KREWOS_VAULT_KEY_ENV
        || [
            "KREWOS_AUTH_",
            "KREWOS_LLM_",
            "KREWOS_DREAM_",
            "KREWOS_VAULT_",
            "KREWOS_PROXY_BASIC_AUTH_",
        ]
        .iter()
        .any(|prefix| name.starts_with(prefix))
        || matches!(
            name,
            "OPENAI_API_KEY" | "ANTHROPIC_API_KEY" | "GEMINI_API_KEY"
        )
}

fn sanitize_proxy_env_value(name: &str, raw: String) -> String {
    let is_proxy = matches!(
        name.to_ascii_lowercase().as_str(),
        "http_proxy" | "https_proxy" | "all_proxy"
    );
    if !is_proxy {
        return raw;
    }
    let Ok(mut parsed) = reqwest::Url::parse(raw.trim()) else {
        return raw;
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        let _ = parsed.set_username("");
        let _ = parsed.set_password(None);
        return parsed.to_string();
    }
    raw
}

impl StdioSandbox {
    pub fn from_lookup(
        lookup: impl Fn(&str) -> Option<String>,
        root: bool,
    ) -> Result<Self, McpSandboxError> {
        let uid = lookup("KREWOS_MCP_UID");
        let gid = lookup("KREWOS_MCP_GID");
        let identity = match (uid, gid) {
            (None, None) if !root => Identity::LocalUser,
            (Some(uid), Some(gid)) => Identity::Drop {
                uid: uid
                    .parse::<NonZeroU32>()
                    .map_err(|_| McpSandboxError::Identity)?,
                gid: gid
                    .parse::<NonZeroU32>()
                    .map_err(|_| McpSandboxError::Identity)?,
            },
            (None, None) | (Some(_), None) | (None, Some(_)) => {
                return Err(McpSandboxError::Identity);
            }
        };
        Ok(Self { identity })
    }

    pub fn command(
        &self,
        program: &str,
        args: &[String],
        explicit: &HashMap<String, String>,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<StdioCommand, McpSandboxError> {
        if explicit.keys().any(|name| runtime_secret_variable(name)) {
            return Err(McpSandboxError::RuntimeSecret);
        }
        let mut env = HashMap::new();
        for name in [
            "PATH",
            "LANG",
            "LC_ALL",
            "TZ",
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "NO_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "no_proxy",
            "all_proxy",
            "SSL_CERT_FILE",
            "SSL_CERT_DIR",
            "CURL_CA_BUNDLE",
            "XDG_CACHE_HOME",
            "UV_CACHE_DIR",
            "UV_TOOL_DIR",
            "UV_PYTHON_INSTALL_DIR",
            "BUN_INSTALL",
            "BUN_INSTALL_CACHE_DIR",
        ] {
            if let Some(value) = lookup(name) {
                env.insert(name.to_owned(), sanitize_proxy_env_value(name, value));
            }
        }
        env.entry("PATH".into())
            .or_insert_with(|| "/usr/local/bin:/usr/bin:/bin".into());
        let home = match self.identity {
            Identity::LocalUser => lookup("HOME").unwrap_or_else(|| "/tmp".into()),
            Identity::Drop { .. } => {
                lookup("XDG_CACHE_HOME").unwrap_or_else(|| "/var/cache/krewos-mcp".into())
            }
        };
        env.insert("HOME".into(), home);
        env.extend(explicit.clone());
        let (program, args) = match self.identity {
            Identity::LocalUser => (program.to_owned(), args.to_vec()),
            Identity::Drop { uid, gid } => {
                let mut wrapped = vec![
                    format!("--reuid={uid}"),
                    format!("--regid={gid}"),
                    "--clear-groups".into(),
                    "--no-new-privs".into(),
                    "--".into(),
                    program.to_owned(),
                ];
                wrapped.extend_from_slice(args);
                ("/usr/bin/setpriv".into(), wrapped)
            }
        };
        Ok(StdioCommand { program, args, env })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_mcp_token_is_treated_as_runtime_secret() {
        assert!(
            runtime_secret_variable("KREWOS_BROWSER_MCP_TOKEN"),
            "internal browser MCP token must never be exported to stdio MCP children"
        );
    }

    #[test]
    fn vault_master_key_variables_are_treated_as_runtime_secrets() {
        for name in ["KREWOS_VAULT_KEY", "KREWOS_VAULT_MASTER_SEED"] {
            assert!(
                runtime_secret_variable(name),
                "{name} must never be exported via mcp.json env/header references"
            );
        }
    }
}
