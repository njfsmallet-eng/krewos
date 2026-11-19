//! Stdio servers never inherit runtime secrets or run as container root.
use krewos_runtime::mcp_sandbox::StdioSandbox;
use std::collections::HashMap;

#[test]
fn stdio_environment_is_scrubbed_and_identity_is_dropped() {
    let inherited = HashMap::from([
        ("KREWOS_MCP_UID".to_owned(), "10002".to_owned()),
        ("KREWOS_MCP_GID".to_owned(), "10002".to_owned()),
        ("KREWOS_AUTH_PASSWORD_HASH".to_owned(), "private".to_owned()),
        ("KREWOS_LLM_API_KEY".to_owned(), "private".to_owned()),
        ("HTTP_PROXY".to_owned(), "http://proxy.test".to_owned()),
    ]);
    let sandbox =
        StdioSandbox::from_lookup(|key| inherited.get(key).cloned(), true).expect("sandbox");
    let command = sandbox
        .command(
            "bunx",
            &["--bun".into(), "fixture".into()],
            &HashMap::from([("BRAVE_API_KEY".into(), "server-specific".into())]),
            |key| inherited.get(key).cloned(),
        )
        .expect("command");
    assert_eq!(command.program, "/usr/bin/setpriv");
    assert!(command.args.iter().any(|arg| arg == "--clear-groups"));
    assert!(command.args.iter().any(|arg| arg == "--reuid=10002"));
    assert!(!command.env.contains_key("KREWOS_AUTH_PASSWORD_HASH"));
    assert!(!command.env.contains_key("KREWOS_LLM_API_KEY"));
    assert_eq!(command.env["BRAVE_API_KEY"], "server-specific");
    assert_eq!(command.env["HTTP_PROXY"], "http://proxy.test");
}

#[test]
fn root_without_a_sandbox_and_explicit_runtime_secret_exports_are_rejected() {
    assert!(StdioSandbox::from_lookup(|_| None, true).is_err());
    assert!(StdioSandbox::from_lookup(|_| Some("0".into()), true).is_err());
    let sandbox = StdioSandbox::from_lookup(|_| Some("10002".into()), true).expect("sandbox");
    assert!(
        sandbox
            .command(
                "fixture",
                &[],
                &HashMap::from([("KREWOS_AUTH_PASSWORD_HASH".into(), "private".into())]),
                |_| None
            )
            .is_err()
    );
}

#[test]
fn renaming_a_runtime_secret_in_mcp_config_cannot_export_it() {
    let config = r#"{"mcpServers":{"fixture":{"command":"fixture","env":{"RENAMED":"${env:KREWOS_AUTH_PASSWORD_HASH}"}}}}"#;
    assert!(krewos_runtime::parse_mcp_config(config).is_err());
}
