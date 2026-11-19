//! MCP proxy settings come from the shell (`HTTP_PROXY` / `HTTPS_PROXY` / `NO_PROXY`), not from
//! a krewos-specific variable. Remote transports use reqwest's env proxy support; stdio children
//! inherit the parent environment verbatim.
//!
//! Own test binary: tests mutate process env, serialized by [`ENV_LOCK`].

use crate::rmcp_http_fixture;

use std::collections::HashMap;
#[cfg(unix)]
use std::path::PathBuf;
use std::sync::MutexGuard;

use krewos_runtime::{McpClientSettings, McpServerEndpoint, McpTransportClient, ResolvedMcpServer};
use rmcp_http_fixture::spawn_rmcp_http_fixture;

const PROXY_KEYS: &[&str] = &[
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
    "KREWOS_MCP_PROXY",
];

/// Sets exactly `vars` among [`PROXY_KEYS`] (others unset); restores the original env on drop.
struct ProxyEnv {
    saved: Vec<(&'static str, Option<String>)>,
    _guard: MutexGuard<'static, ()>,
}

impl ProxyEnv {
    fn set(vars: &[(&str, &str)]) -> Self {
        let guard = krewos_runtime::llm_env_test_serial_guard();
        let saved = PROXY_KEYS
            .iter()
            .map(|k| (*k, std::env::var(k).ok()))
            .collect();
        for key in PROXY_KEYS {
            // SAFETY: env mutation serialized by the shared process-wide env guard.
            unsafe { std::env::remove_var(key) };
        }
        for (key, value) in vars {
            unsafe { std::env::set_var(key, value) };
        }
        Self {
            saved,
            _guard: guard,
        }
    }
}

impl Drop for ProxyEnv {
    fn drop(&mut self) {
        for (key, value) in &self.saved {
            match value {
                Some(v) => unsafe { std::env::set_var(key, v) },
                None => unsafe { std::env::remove_var(key) },
            }
        }
    }
}

fn remote(url: &str) -> Vec<ResolvedMcpServer> {
    vec![ResolvedMcpServer {
        approved_tools: None,
        name: "remote".into(),
        endpoint: McpServerEndpoint::Remote {
            url: url.into(),
            headers: HashMap::new(),
        },
    }]
}

/// `.invalid` never resolves: the connect only succeeds if it went through `HTTP_PROXY`.
#[test]
fn remote_http_routes_through_shell_http_proxy() {
    const FAKE_HOST: &str = "mcp.proxy-test.invalid";
    let proxy = spawn_rmcp_http_fixture("proxied", &[], &[FAKE_HOST]);
    let _env = ProxyEnv::set(&[("HTTP_PROXY", &format!("http://127.0.0.1:{}", proxy.port))]);
    let client = McpTransportClient::connect_catalog(
        remote(&format!("http://{FAKE_HOST}/mcp")),
        McpClientSettings::default(),
    )
    .expect("connect_catalog");
    assert!(
        client.has_tool("clock"),
        "remote MCP must reach the server through the shell HTTP_PROXY"
    );
}

#[test]
fn remote_http_honors_shell_no_proxy() {
    let fixture = spawn_rmcp_http_fixture("direct", &[], &[]);
    let _env = ProxyEnv::set(&[
        ("HTTP_PROXY", "http://127.0.0.1:1"),
        ("NO_PROXY", "127.0.0.1,localhost"),
    ]);
    let client =
        McpTransportClient::connect_catalog(remote(&fixture.url), McpClientSettings::default())
            .expect("connect_catalog");
    assert!(
        client.has_tool("clock"),
        "NO_PROXY hosts must bypass the (dead) HTTP_PROXY"
    );
}

#[cfg(unix)]
fn fixture_script(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

#[cfg(unix)]
fn stdio_child_env_dump() -> HashMap<String, String> {
    let dump = crate::test_temp_dir().join(format!("krewos-mcp-env-{}.txt", std::process::id()));
    let _ = std::fs::remove_file(&dump);
    let client = McpTransportClient::connect_catalog(
        vec![ResolvedMcpServer {
            approved_tools: None,
            name: "env-dump".into(),
            endpoint: McpServerEndpoint::Stdio {
                command: "sh".into(),
                args: vec![
                    "-c".into(),
                    format!(
                        "env > \"$DUMP\"; exec python3 '{}'",
                        fixture_script("mcp_list_tools_stdio.py").display()
                    ),
                ],
                env: HashMap::from([("DUMP".into(), dump.to_string_lossy().into_owned())]),
            },
        }],
        McpClientSettings::default(),
    )
    .expect("connect_catalog");
    assert!(client.has_tool("fixture_echo"), "stdio fixture connected");
    let text = std::fs::read_to_string(&dump).expect("env dump");
    let _ = std::fs::remove_file(&dump);
    text.lines()
        .filter_map(|line| line.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[cfg(unix)]
#[test]
fn stdio_child_sees_shell_proxy_vars_verbatim() {
    let _env = ProxyEnv::set(&[
        ("HTTPS_PROXY", "http://only-https.example:3128"),
        ("NO_PROXY", "internal.example"),
    ]);
    let env = stdio_child_env_dump();
    assert_eq!(
        env.get("HTTPS_PROXY").map(String::as_str),
        Some("http://only-https.example:3128")
    );
    assert_eq!(
        env.get("NO_PROXY").map(String::as_str),
        Some("internal.example")
    );
    for key in ["HTTP_PROXY", "http_proxy", "https_proxy"] {
        assert!(
            !env.contains_key(key),
            "{key} must not be synthesized for stdio children, got {:?}",
            env.get(key)
        );
    }
}

#[cfg(unix)]
#[test]
fn stdio_child_ignores_legacy_krewos_mcp_proxy() {
    let _env = ProxyEnv::set(&[("KREWOS_MCP_PROXY", "http://legacy.example:8000")]);
    let env = stdio_child_env_dump();
    for key in ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"] {
        assert!(
            !env.contains_key(key),
            "KREWOS_MCP_PROXY must no longer inject {key}"
        );
    }
}
