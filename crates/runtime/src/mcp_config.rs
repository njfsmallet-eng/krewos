//! Repo-root `mcp.json` (Cursor / Claude Code `mcpServers` shape): stdio and streamable HTTP.

use std::collections::HashMap;

use serde::Deserialize;
use thiserror::Error;

pub const MCP_CONFIG_FILE_NAME: &str = "mcp.json";
pub const KREWOS_BROWSER_MCP_TOKEN_ENV: &str = "KREWOS_BROWSER_MCP_TOKEN";
pub const BROWSER_MCP_TOKEN_HEADER: &str = "x-krewos-mcp-token";
const LEGACY_BROWSER_SIDECAR_URL: &str = "http://browser:8931/mcp";
const LOCAL_BROWSER_MCP_URL: &str = "http://127.0.0.1:8931/mcp";

/// Normalize the in-container `browser` MCP server URL (`http://browser:8931/mcp` ->
/// `http://127.0.0.1:8931/mcp`) and attach the runtime-internal `x-krewos-mcp-token` header
/// ONLY when the URL targets the local in-container browser MCP endpoint so the secret token can
/// never be sent to an external endpoint.
pub fn apply_internal_browser_mcp_auth(servers: &mut [ResolvedMcpServer], token: Option<&str>) {
    let token = token.map(str::trim).filter(|t| !t.is_empty());
    for server in servers {
        if server.name != "browser" {
            continue;
        }
        if let McpServerEndpoint::Remote { url, headers } = &mut server.endpoint {
            if url == LEGACY_BROWSER_SIDECAR_URL {
                *url = LOCAL_BROWSER_MCP_URL.to_string();
            }
            if url == LOCAL_BROWSER_MCP_URL
                && let Some(secret) = token
            {
                headers
                    .entry(BROWSER_MCP_TOKEN_HEADER.to_string())
                    .or_insert_with(|| secret.to_string());
            }
        }
    }
}

const ENV_REF_PREFIX: &str = "${env:";
const ENV_REF_SUFFIX: &str = "}";

#[derive(Clone, PartialEq, Eq)]
pub enum McpServerEndpoint {
    Stdio {
        command: String,
        args: Vec<String>,
        env: HashMap<String, String>,
    },
    Remote {
        url: String,
        headers: HashMap<String, String>,
    },
}

impl std::fmt::Debug for McpServerEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Stdio { command, args, env } => {
                let redacted_env: std::collections::BTreeMap<&str, &str> =
                    env.keys().map(|k| (k.as_str(), "[REDACTED]")).collect();
                f.debug_struct("Stdio")
                    .field("command", command)
                    .field("args", args)
                    .field("env", &redacted_env)
                    .finish()
            }
            Self::Remote { url, headers } => {
                let redacted_headers: std::collections::BTreeMap<&str, &str> =
                    headers.keys().map(|k| (k.as_str(), "[REDACTED]")).collect();
                f.debug_struct("Remote")
                    .field("url", url)
                    .field("headers", &redacted_headers)
                    .finish()
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedMcpServer {
    pub name: String,
    pub endpoint: McpServerEndpoint,
    /// Explicitly approved tool names (`tools` in `mcp.json`). `None` approves the catalog the
    /// server advertises at its initial handshake; tools added later are never exposed.
    pub approved_tools: Option<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct McpConfigFile {
    mcp_servers: HashMap<String, McpServerEntryRaw>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct McpServerEntryRaw {
    /// Optional Cursor / Claude Code transport hint (`stdio`, `http`, `streamable-http`).
    #[serde(default, rename = "type")]
    transport: Option<String>,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    args: Option<Vec<String>>,
    #[serde(default)]
    env: Option<HashMap<String, String>>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    headers: Option<HashMap<String, String>>,
    /// Optional shared-catalog approval list for this server.
    #[serde(default)]
    tools: Option<Vec<String>>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum McpConfigError {
    #[error("mcp.json read failed: {0}")]
    ReadFailed(String),
    #[error("mcp.json invalid JSON: {0}")]
    InvalidJson(String),
    #[error("mcp.json validation: {0}")]
    Validation(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum EnvRefOutcome {
    Resolved(String),
    SkipServer { missing_env_var: String },
}

/// Parse and resolve `mcp.json` text (no I/O).
pub fn parse_mcp_config(json: &str) -> Result<Vec<ResolvedMcpServer>, McpConfigError> {
    let root: serde_json::Value =
        serde_json::from_str(json).map_err(|e| McpConfigError::InvalidJson(e.to_string()))?;
    let obj = root
        .as_object()
        .ok_or_else(|| McpConfigError::Validation("root must be a JSON object".into()))?;
    for key in obj.keys() {
        if key != "mcpServers" {
            return Err(McpConfigError::Validation(format!("unknown key `{key}`")));
        }
    }
    let file: McpConfigFile =
        serde_json::from_str(json).map_err(|e| McpConfigError::InvalidJson(e.to_string()))?;
    let mut out = Vec::new();
    for (name, entry) in file.mcp_servers {
        if name.is_empty() {
            return Err(McpConfigError::Validation(
                "mcpServers key must not be empty".into(),
            ));
        }
        let server_name = name.trim();
        if server_name.is_empty() {
            return Err(McpConfigError::Validation(
                "mcpServers key must not be empty".into(),
            ));
        }
        let command_opt = entry
            .command
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty());
        let url_opt = entry
            .url
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty());
        validate_transport_type(
            server_name,
            entry.transport.as_deref(),
            command_opt.is_some(),
        )?;
        let approved_tools = validate_approved_tools(server_name, entry.tools.clone())?;
        match (command_opt, url_opt) {
            (None, None) => {
                return Err(McpConfigError::Validation(format!(
                    "server `{server_name}` requires command or url"
                )));
            }
            (Some(_), Some(_)) => {
                return Err(McpConfigError::Validation(format!(
                    "server `{server_name}` must not have both command and url"
                )));
            }
            (Some(command), None) => {
                if entry.url.is_some() || entry.headers.is_some() {
                    return Err(McpConfigError::Validation(format!(
                        "server `{server_name}` stdio must not have url or headers"
                    )));
                }
                let env = match resolve_stdio_env_map(server_name, entry.env)? {
                    Some(map) => map,
                    None => continue,
                };
                out.push(ResolvedMcpServer {
                    name: server_name.to_string(),
                    endpoint: McpServerEndpoint::Stdio {
                        command: command.to_string(),
                        args: entry.args.clone().unwrap_or_default(),
                        env,
                    },
                    approved_tools,
                });
            }
            (None, Some(url)) => {
                if entry.command.is_some() || entry.args.is_some() || entry.env.is_some() {
                    return Err(McpConfigError::Validation(format!(
                        "server `{server_name}` remote must not have command, args, or env"
                    )));
                }
                if !url.starts_with("http://") && !url.starts_with("https://") {
                    return Err(McpConfigError::Validation(format!(
                        "server `{server_name}` url must be http or https"
                    )));
                }
                validate_remote_mcp_url(server_name, url)?;
                let headers = match resolve_headers_map(entry.headers)? {
                    Some(map) => map,
                    None => continue,
                };
                out.push(ResolvedMcpServer {
                    name: server_name.to_string(),
                    endpoint: McpServerEndpoint::Remote {
                        url: url.to_string(),
                        headers,
                    },
                    approved_tools,
                });
            }
        }
    }
    Ok(out)
}

fn validate_remote_mcp_url(server_name: &str, url: &str) -> Result<(), McpConfigError> {
    let parsed = reqwest::Url::parse(url).map_err(|err| {
        McpConfigError::Validation(format!("server `{server_name}` invalid url: {err}"))
    })?;
    let host = parsed
        .host_str()
        .unwrap_or("")
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if host.is_empty() {
        return Err(McpConfigError::Validation(format!(
            "server `{server_name}` url must include a host"
        )));
    }
    if matches!(
        host.as_str(),
        "169.254.169.254"
            | "100.100.100.200"
            | "[fd00:ec2::254]"
            | "fd00:ec2::254"
            | "metadata"
            | "metadata.google.internal"
            | "metadata.goog"
    ) || host.ends_with(".metadata.google.internal")
        || host.ends_with(".metadata.goog")
    {
        return Err(McpConfigError::Validation(format!(
            "server `{server_name}` remote url cannot target cloud metadata endpoints"
        )));
    }
    let is_loopback = matches!(host.as_str(), "127.0.0.1" | "localhost" | "[::1]" | "::1");
    if server_name != "browser" && is_loopback && matches!(parsed.port(), Some(3000 | 8931)) {
        return Err(McpConfigError::Validation(format!(
            "server `{server_name}` cannot target internal container loopback ports"
        )));
    }
    Ok(())
}

/// `tools` entries must be distinct names the LLM wire accepts (`^[a-zA-Z0-9_-]{1,64}$`).
fn validate_approved_tools(
    server_name: &str,
    tools: Option<Vec<String>>,
) -> Result<Option<Vec<String>>, McpConfigError> {
    let Some(tools) = tools else {
        return Ok(None);
    };
    let mut seen = std::collections::HashSet::new();
    for name in &tools {
        let valid = !name.is_empty()
            && name.len() <= 64
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if !valid {
            return Err(McpConfigError::Validation(format!(
                "server `{server_name}`: tools entry {name:?} is not a valid tool name"
            )));
        }
        if !seen.insert(name.as_str()) {
            return Err(McpConfigError::Validation(format!(
                "server `{server_name}`: tools entry {name:?} is listed twice"
            )));
        }
    }
    Ok(Some(tools))
}

/// `type` is optional; when present it must agree with `command` (stdio) or `url` (streamable HTTP).
fn validate_transport_type(
    server_name: &str,
    transport: Option<&str>,
    has_command: bool,
) -> Result<(), McpConfigError> {
    let Some(transport) = transport.map(str::trim) else {
        return Ok(());
    };
    let expects_command = match transport {
        "stdio" => true,
        "http" | "streamable-http" => false,
        "sse" => {
            return Err(McpConfigError::Validation(format!(
                "server `{server_name}`: legacy SSE transport is not supported; use a stdio bridge such as `uvx fastmcp run <url>` or `npx mcp-remote <url>`"
            )));
        }
        other => {
            return Err(McpConfigError::Validation(format!(
                "server `{server_name}`: unknown type `{other}` (expected stdio, http, or streamable-http)"
            )));
        }
    };
    if expects_command != has_command {
        return Err(McpConfigError::Validation(format!(
            "server `{server_name}`: type `{transport}` contradicts its command/url"
        )));
    }
    Ok(())
}

fn resolve_stdio_env_map(
    server_name: &str,
    raw: Option<HashMap<String, String>>,
) -> Result<Option<HashMap<String, String>>, McpConfigError> {
    resolve_keyed_string_map(raw, resolve_literal_or_env_value).inspect(|opt| {
        if opt.is_none() {
            tracing::warn!(
                server = server_name,
                "MCP stdio server omitted from catalog"
            );
        }
    })
}

fn resolve_headers_map(
    raw: Option<HashMap<String, String>>,
) -> Result<Option<HashMap<String, String>>, McpConfigError> {
    if let Some(raw) = raw.as_ref() {
        for (name, value) in raw {
            if header_name_carries_credentials(name) && !value.contains(ENV_REF_PREFIX) {
                return Err(McpConfigError::Validation(format!(
                    "header `{name}` looks like a credential; use a ${{env:NAME}} reference"
                )));
            }
        }
    }
    resolve_keyed_string_map(raw, resolve_literal_or_env_value)
}

fn header_name_carries_credentials(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name == "authorization"
        || ["key", "token", "secret", "cookie"]
            .iter()
            .any(|marker| name.contains(marker))
}

fn resolve_keyed_string_map(
    raw: Option<HashMap<String, String>>,
    resolve: fn(&str) -> Result<EnvRefOutcome, McpConfigError>,
) -> Result<Option<HashMap<String, String>>, McpConfigError> {
    let Some(raw) = raw else {
        return Ok(Some(HashMap::new()));
    };
    if raw.is_empty() {
        return Ok(Some(HashMap::new()));
    }
    let mut out = HashMap::new();
    for (key, value) in raw {
        match resolve(&value)? {
            EnvRefOutcome::Resolved(resolved) => out.insert(key, resolved),
            EnvRefOutcome::SkipServer { missing_env_var } => {
                tracing::warn!(
                    env_var = missing_env_var.as_str(),
                    "MCP server skipped: required env var missing or empty"
                );
                return Ok(None);
            }
        };
    }
    Ok(Some(out))
}

/// Stdio `env` entries and non-credential headers may be literals or `${env:NAME}` references.
fn resolve_literal_or_env_value(value: &str) -> Result<EnvRefOutcome, McpConfigError> {
    let trimmed = value.trim();
    if !trimmed.contains(ENV_REF_PREFIX) {
        return Ok(EnvRefOutcome::Resolved(trimmed.to_string()));
    }
    interpolate_env_refs(trimmed)
}

fn interpolate_env_refs(value: &str) -> Result<EnvRefOutcome, McpConfigError> {
    let mut out = value.to_string();
    while let Some(start) = out.find(ENV_REF_PREFIX) {
        let rest = &out[start + ENV_REF_PREFIX.len()..];
        let close = rest
            .find(ENV_REF_SUFFIX)
            .ok_or_else(|| McpConfigError::Validation("malformed ${env:NAME} reference".into()))?;
        let end = start + ENV_REF_PREFIX.len() + close;
        let inner = out[start + ENV_REF_PREFIX.len()..end].trim();
        if crate::mcp_sandbox::runtime_secret_variable(inner) {
            return Err(McpConfigError::Validation(
                "MCP references cannot export runtime authentication or LLM secrets".into(),
            ));
        }
        if inner.is_empty() {
            return Err(McpConfigError::Validation(
                "malformed ${env:NAME} reference".into(),
            ));
        }
        let resolved = match std::env::var(inner) {
            Ok(v) if !v.trim().is_empty() => v.trim().to_string(),
            _ => {
                return Ok(EnvRefOutcome::SkipServer {
                    missing_env_var: inner.to_string(),
                });
            }
        };
        out.replace_range(start..end + ENV_REF_SUFFIX.len(), &resolved);
    }
    Ok(EnvRefOutcome::Resolved(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_server_name_refuses_startup() {
        let json = r#"{"mcpServers":{"":{"command":"python3"}}}"#;
        let err = parse_mcp_config(json).expect_err("empty key");
        assert!(err.to_string().contains("empty"));
    }

    #[test]
    fn rejects_literal_header_secret() {
        let json = r#"{
          "mcpServers": {
            "live": {
              "url": "https://example.test/mcp",
              "headers": { "Authorization": "Bearer sk-live" }
            }
          }
        }"#;
        let err = parse_mcp_config(json).expect_err("literal");
        assert!(err.to_string().contains("${env:"));
    }

    #[test]
    fn resolves_bearer_env_ref_in_headers() {
        unsafe { std::env::set_var("KREWOS_TEST_MCP_HDR", "tok-abc") };
        let json = r#"{
          "mcpServers": {
            "live": {
              "url": "https://example.test/mcp",
              "headers": { "Authorization": "Bearer ${env:KREWOS_TEST_MCP_HDR}" }
            }
          }
        }"#;
        let servers = parse_mcp_config(json).expect("parse");
        assert_eq!(servers.len(), 1);
        assert_eq!(
            servers[0].endpoint,
            McpServerEndpoint::Remote {
                url: "https://example.test/mcp".into(),
                headers: HashMap::from([("Authorization".into(), "Bearer tok-abc".into(),)]),
            }
        );
        unsafe { std::env::remove_var("KREWOS_TEST_MCP_HDR") };
    }

    #[test]
    fn stdio_env_allows_literal_non_secret_values() {
        unsafe { std::env::set_var("KREWOS_TEST_BRAVE_KEY", "key-xyz") };
        let json = r#"{
          "mcpServers": {
            "brave_search": {
              "command": "bunx",
              "args": ["--bun", "@brave/brave-search-mcp-server"],
              "env": {
                "BRAVE_API_KEY": "${env:KREWOS_TEST_BRAVE_KEY}",
                "BRAVE_MCP_ENABLED_TOOLS": "brave_llm_context"
              }
            }
          }
        }"#;
        let servers = parse_mcp_config(json).expect("parse");
        assert_eq!(servers.len(), 1);
        assert_eq!(
            servers[0].endpoint,
            McpServerEndpoint::Stdio {
                command: "bunx".into(),
                args: vec!["--bun".into(), "@brave/brave-search-mcp-server".into()],
                env: HashMap::from([
                    ("BRAVE_API_KEY".into(), "key-xyz".into()),
                    ("BRAVE_MCP_ENABLED_TOOLS".into(), "brave_llm_context".into()),
                ]),
            }
        );
        unsafe { std::env::remove_var("KREWOS_TEST_BRAVE_KEY") };
    }

    #[test]
    fn accepts_type_field_for_stdio_and_streamable_http() {
        let json = r#"{
          "mcpServers": {
            "local": { "type": "stdio", "command": "python3" },
            "remote": { "type": "http", "url": "https://example.test/mcp" },
            "remote2": { "type": "streamable-http", "url": "https://example.test/mcp2" }
          }
        }"#;
        let mut servers = parse_mcp_config(json).expect("parse");
        servers.sort_by(|a, b| a.name.cmp(&b.name));
        assert_eq!(servers.len(), 3);
        assert!(matches!(
            servers[0].endpoint,
            McpServerEndpoint::Stdio { .. }
        ));
        assert!(matches!(
            servers[1].endpoint,
            McpServerEndpoint::Remote { .. }
        ));
        assert!(matches!(
            servers[2].endpoint,
            McpServerEndpoint::Remote { .. }
        ));
    }

    #[test]
    fn rejects_legacy_sse_type_with_bridge_hint() {
        let json = r#"{"mcpServers":{"old":{"type":"sse","url":"https://example.test/sse"}}}"#;
        let err = parse_mcp_config(json).expect_err("sse");
        let msg = err.to_string();
        assert!(msg.contains("legacy SSE"), "got: {msg}");
        assert!(msg.contains("stdio bridge"), "got: {msg}");
    }

    #[test]
    fn rejects_type_that_contradicts_endpoint() {
        let json = r#"{"mcpServers":{"x":{"type":"stdio","url":"https://example.test/mcp"}}}"#;
        let err = parse_mcp_config(json).expect_err("mismatch");
        assert!(err.to_string().contains("type"), "got: {err}");
        let json = r#"{"mcpServers":{"x":{"type":"http","command":"python3"}}}"#;
        assert!(parse_mcp_config(json).is_err());
        let json = r#"{"mcpServers":{"x":{"type":"websocket","command":"python3"}}}"#;
        assert!(parse_mcp_config(json).is_err());
    }

    #[test]
    fn allows_literal_non_credential_header() {
        let json = r#"{
          "mcpServers": {
            "live": {
              "url": "https://example.test/mcp",
              "headers": { "X-Client": "krewos" }
            }
          }
        }"#;
        let servers = parse_mcp_config(json).expect("parse");
        assert_eq!(
            servers[0].endpoint,
            McpServerEndpoint::Remote {
                url: "https://example.test/mcp".into(),
                headers: HashMap::from([("X-Client".into(), "krewos".into())]),
            }
        );
    }

    #[test]
    fn rejects_literal_credential_like_headers() {
        for name in ["X-Api-Key", "X-Auth-Token", "Cookie", "X-Client-Secret"] {
            let json = format!(
                r#"{{"mcpServers":{{"live":{{"url":"https://example.test/mcp","headers":{{"{name}":"literal"}}}}}}}}"#
            );
            let err = parse_mcp_config(&json).expect_err(name);
            assert!(err.to_string().contains("${env:"), "{name}: {err}");
        }
    }

    #[test]
    fn skips_server_when_env_ref_missing() {
        let json = r#"{
          "mcpServers": {
            "skip-me": {
              "url": "https://example.test/mcp",
              "headers": { "Authorization": "Bearer ${env:MISSING_MCP_TOKEN}" }
            },
            "clock": {
              "command": "python3",
              "args": ["clock.py"]
            }
          }
        }"#;
        let servers = parse_mcp_config(json).expect("parse");
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].name, "clock");
    }

    #[test]
    fn approved_tools_list_is_optional_and_parsed() {
        let json = r#"{
          "mcpServers": {
            "listed": { "command": "python3", "tools": ["fixture_echo", "clock"] },
            "frozen": { "command": "python3" },
            "none": { "url": "https://example.test/mcp", "tools": [] }
          }
        }"#;
        let mut servers = parse_mcp_config(json).expect("parse");
        servers.sort_by(|a, b| a.name.cmp(&b.name));
        assert_eq!(servers[0].name, "frozen");
        assert_eq!(servers[0].approved_tools, None);
        assert_eq!(servers[1].name, "listed");
        assert_eq!(
            servers[1].approved_tools,
            Some(vec!["fixture_echo".to_string(), "clock".to_string()])
        );
        assert_eq!(servers[2].name, "none");
        assert_eq!(servers[2].approved_tools, Some(Vec::new()));
    }

    #[test]
    fn approved_tools_reject_names_the_llm_wire_cannot_carry() {
        for bad in [r#""""#, r#""has space""#, r#""dot.name""#] {
            let json =
                format!(r#"{{"mcpServers":{{"x":{{"command":"python3","tools":[{bad}]}}}}}}"#);
            let err = parse_mcp_config(&json).expect_err(bad);
            assert!(err.to_string().contains("tools"), "{bad}: {err}");
        }
        let json = r#"{"mcpServers":{"x":{"command":"python3","tools":["a","a"]}}}"#;
        assert!(parse_mcp_config(json).is_err(), "duplicates are refused");
    }

    #[test]
    fn repo_root_mcp_json_parses_and_declares_browser_server_with_approved_tools() {
        let raw = include_str!("../../../mcp.json");
        let servers = parse_mcp_config(raw).expect("valid repo-root mcp.json");
        let browser = servers
            .iter()
            .find(|server| server.name == "browser")
            .expect("browser MCP server in mcp.json");
        assert_eq!(
            browser.endpoint,
            McpServerEndpoint::Remote {
                url: "http://127.0.0.1:8931/mcp".into(),
                headers: HashMap::new(),
            }
        );
        let tools = browser
            .approved_tools
            .as_ref()
            .expect("browser server must whitelist approved tools");
        for required in [
            "browser_navigate",
            "browser_snapshot",
            "browser_click",
            "browser_type",
            "browser_fill_form",
            "browser_press_key",
            "browser_file_upload",
            "browser_take_screenshot",
        ] {
            assert!(
                tools.iter().any(|t| t == required),
                "missing approved browser tool {required} in {tools:?}"
            );
        }
        assert!(
            !tools.iter().any(|t| t == "browser_tabs"),
            "browser_tabs is runtime-internal and must not be in mcp.json model allowlist: {tools:?}"
        );
    }

    #[test]
    fn browser_mcp_server_rewrites_legacy_sidecar_url_and_injects_internal_token() {
        let mut servers = vec![ResolvedMcpServer {
            name: "browser".into(),
            endpoint: McpServerEndpoint::Remote {
                url: "http://browser:8931/mcp".into(),
                headers: HashMap::new(),
            },
            approved_tools: None,
        }];
        apply_internal_browser_mcp_auth(&mut servers, Some("tok-secret-123"));
        assert_eq!(
            servers[0].endpoint,
            McpServerEndpoint::Remote {
                url: "http://127.0.0.1:8931/mcp".into(),
                headers: HashMap::from([("x-krewos-mcp-token".into(), "tok-secret-123".into(),)]),
            }
        );
        let endpoint_dbg = format!("{:?}", servers[0].endpoint);
        assert!(
            !endpoint_dbg.contains("tok-secret-123"),
            "McpServerEndpoint Debug must redact header values: {endpoint_dbg}"
        );
        assert!(endpoint_dbg.contains("[REDACTED]"));
    }
}
