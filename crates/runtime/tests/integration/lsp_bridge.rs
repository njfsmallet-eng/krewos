//! End-to-end TDD integration tests for the zero-conf sandboxed LSP bridge:
//! - Automatic post-edit `Error`-only diagnostics on `write_file` and `edit_file` (push debounce + LSP 3.17 pull)
//! - Cold-start / missing-binary non-blocking writes
//! - Unified `lsp` workspace tool (`definition`, `references`, `hover`, `symbols`, `diagnostics`)
//! - Confinement inside `<workspace_root>/<agent_id>`, symlink & Vault `secret_paths` protection, and `VaultRedactor` scrubbing
//! - Per-`(agent_id, project_root, language)` process isolation, `max = 3` LRU eviction, idle TTL reaper, and `purge_agent`
//! - `KREWOS_LSP_ENABLED=0` circuit breaker and `WORKSPACE_TOOL_NAMES` / OpenAI wire registration

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use krewos_runtime::lsp::{KREWOS_LSP_ENABLED_ENV, LspManager, lsp_enabled_from_lookup};
use krewos_runtime::shell_exec::{SandboxIdentity, ShellExecConfig};
use krewos_runtime::vault::{ResolvedVaultSecret, VaultRedactor, VaultScope};
use krewos_runtime::{
    EDIT_FILE_TOOL_NAME, LSP_TOOL_NAME, WORKSPACE_TOOL_NAMES, WORKSPACE_TOOLS_SYSTEM_HINT,
    WRITE_FILE_TOOL_NAME, execute_workspace_tool, is_workspace_tool_name,
    workspace_tools_openai_wire,
};
use serde_json::{Value, json};

static NEXT_TEST_ID: AtomicU64 = AtomicU64::new(1);

fn temp_lsp_dir(prefix: &str) -> PathBuf {
    let id = NEXT_TEST_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "krewos-lsp-it-{prefix}-{}-{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

/// Write a self-contained mock LSP server executable (Python 3 stdlib only, zero external deps).
///
/// Supports both push (`publishDiagnostics` in two waves 35ms apart to exercise 150ms debounce)
/// and LSP 3.17 pull (`textDocument/diagnostic` when `mode == "pull"`), plus server->client
/// JSON-RPC requests (`client/registerCapability` and `workspace/configuration`) to prove
/// non-deadlocking bidirectional framing.
fn write_mock_lsp_binary(bin_dir: &Path, binary_name: &str, mode: &str, pid_log: &Path) {
    fs::create_dir_all(bin_dir).expect("create bin_dir");
    let script_path = bin_dir.join(binary_name);
    let pid_log_str = pid_log.to_string_lossy();
    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, sys, time, urllib.parse

MODE = {mode:?}
PID_LOG = {pid_log_str:?}

with open(PID_LOG, "a", encoding="utf-8") as pf:
    pf.write(json.dumps({{
        "event": "spawn",
        "pid": os.getpid(),
        "cwd": os.getcwd(),
        "home": os.environ.get("HOME", ""),
        "gotoolchain": os.environ.get("GOTOOLCHAIN", ""),
        "env_keys": sorted(list(os.environ.keys())),
    }}) + "\n")

def send(msg):
    body = json.dumps(msg).encode("utf-8")
    header = f"Content-Length: {{len(body)}}\r\n\r\n".encode("ascii")
    sys.stdout.buffer.write(header + body)
    sys.stdout.buffer.flush()

def read_msg():
    content_len = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        s = line.decode("ascii", errors="replace").strip()
        if s == "":
            break
        if s.lower().startswith("content-length:"):
            content_len = int(s.split(":", 1)[1].strip())
    if content_len is None:
        return None
    body = b""
    while len(body) < content_len:
        chunk = sys.stdin.buffer.read(content_len - len(body))
        if not chunk:
            return None
        body += chunk
    return json.loads(body.decode("utf-8"))

docs = {{}}

def compute_diags(text):
    items = []
    for idx, line in enumerate(text.splitlines()):
        if "WARN_HERE" in line:
            items.append({{
                "range": {{"start": {{"line": idx, "character": 4}}, "end": {{"line": idx, "character": 13}}}},
                "severity": 2,
                "code": "W001",
                "source": "mock-lsp",
                "message": "unused variable warning"
            }})
        if "ERR_TYPE" in line:
            items.append({{
                "range": {{"start": {{"line": idx, "character": 8}}, "end": {{"line": idx, "character": 16}}}},
                "severity": 1,
                "code": "E0308",
                "source": "mock-lsp",
                "message": "mismatched types: leaked sk-vault-ultra-secret-999 in literal"
            }})
        if "ERR_EARLY" in line:
            items.append({{
                "range": {{"start": {{"line": idx, "character": 2}}, "end": {{"line": idx, "character": 11}}}},
                "severity": 1,
                "code": "E0001",
                "source": "mock-lsp",
                "message": "earlier column error"
            }})
        if "CALLS_COMPUTE_V2" in line and not any("DEFINES_COMPUTE_V2" in t for t in docs.values()):
            items.append({{
                "range": {{"start": {{"line": idx, "character": 0}}, "end": {{"line": idx, "character": 16}}}},
                "severity": 1,
                "code": "E0425",
                "source": "mock-lsp",
                "message": "unresolved symbol compute_v2 (provider file not synced yet)"
            }})
        if "TRIGGER_25_ERRORS" in line:
            for k in range(25):
                items.append({{
                    "range": {{"start": {{"line": idx, "character": k}}, "end": {{"line": idx, "character": k + 1}}}},
                    "severity": 1,
                    "code": f"E{{100 + k}}",
                    "source": "mock-lsp",
                    "message": f"bulk error #{{k + 1}}"
                }})
    return items

while True:
    msg = read_msg()
    if msg is None:
        break
    method = msg.get("method")
    msg_id = msg.get("id")

    # Ignore client responses to our server-initiated requests (ids 9001, 9002).
    if method is None:
        continue

    if method == "initialize":
        if MODE == "ts_strict":
            ts_opts = (
                msg.get("params", {{}})
                .get("initializationOptions", {{}})
                .get("tsserver", {{}})
            )
            fb = ts_opts.get("fallbackPath", "")
            watched_caps = (
                msg.get("params", {{}})
                .get("capabilities", {{}})
                .get("workspace", {{}})
                .get("didChangeWatchedFiles", {{}})
            )
            if (
                not fb
                or not os.path.isfile(fb)
                or ts_opts.get("useClientFileWatcher") is not True
                or ts_opts.get("useSyntaxServer") != "never"
                or watched_caps.get("dynamicRegistration") is not True
                or watched_caps.get("relativePatternSupport") is not True
            ):
                send({{
                    "jsonrpc": "2.0",
                    "id": msg_id,
                    "error": {{
                        "code": -32603,
                        "message": "Missing tsserver.fallbackPath, useClientFileWatcher, useSyntaxServer='never', or didChangeWatchedFiles capabilities."
                    }}
                }})
                sys.exit(1)
        caps = {{
            "textDocumentSync": {{"openClose": True, "change": 1, "save": {{"includeText": True}}}},
            "definitionProvider": True,
            "referencesProvider": True,
            "hoverProvider": True,
            "documentSymbolProvider": True,
            "workspaceSymbolProvider": True,
        }}
        if MODE == "pull":
            caps["diagnosticProvider"] = {{"interFileDependencies": True, "workspaceDiagnostics": False}}
        send({{"jsonrpc": "2.0", "id": msg_id, "result": {{"capabilities": caps}}}})
        # Immediately issue server->client requests that real servers send before handling traffic:
        send({{"jsonrpc": "2.0", "id": 9001, "method": "client/registerCapability", "params": {{"registrations": []}}}})
        send({{"jsonrpc": "2.0", "id": 9002, "method": "workspace/configuration", "params": {{"items": [{{"section": "mock"}}]}}}})
    elif method == "initialized":
        pass
    elif method == "shutdown":
        send({{"jsonrpc": "2.0", "id": msg_id, "result": None}})
    elif method == "exit":
        sys.exit(0)
    elif method in ("textDocument/didOpen", "textDocument/didChange"):
        params = msg.get("params", {{}})
        if method == "textDocument/didOpen":
            td = params["textDocument"]
            uri = td["uri"]
            text = td["text"]
        else:
            uri = params["textDocument"]["uri"]
            text = params["contentChanges"][-1]["text"]
        docs[uri] = text
        if MODE in ("push", "ts_strict"):
            # Wave 1: noise on unrelated URI + warning only
            send({{
                "jsonrpc": "2.0",
                "method": "textDocument/publishDiagnostics",
                "params": {{
                    "uri": uri + ".other.rs",
                    "diagnostics": [{{
                        "range": {{"start": {{"line": 0, "character": 0}}, "end": {{"line": 0, "character": 3}}}},
                        "severity": 1,
                        "code": "OTHER",
                        "message": "error in another file must be ignored"
                    }}]
                }}
            }})
            send({{
                "jsonrpc": "2.0",
                "method": "textDocument/publishDiagnostics",
                "params": {{"uri": uri, "diagnostics": [d for d in compute_diags(text) if d["severity"] != 1]}}
            }})
            time.sleep(0.035)
            # Wave 2: final semantic diagnostics within 150ms debounce window
            send({{
                "jsonrpc": "2.0",
                "method": "textDocument/publishDiagnostics",
                "params": {{"uri": uri, "diagnostics": compute_diags(text)}}
            }})
    elif method == "textDocument/didSave":
        pass
    elif method == "textDocument/diagnostic":
        uri = msg["params"]["textDocument"]["uri"]
        text = docs.get(uri, "")
        send({{
            "jsonrpc": "2.0",
            "id": msg_id,
            "result": {{"kind": "full", "items": compute_diags(text)}}
        }})
    elif method == "textDocument/definition":
        uri = msg["params"]["textDocument"]["uri"]
        pos = msg["params"]["position"]
        text = docs.get(uri, "")
        lines = text.splitlines()
        line_text = lines[pos["line"]] if pos["line"] < len(lines) else ""
        # Verify UTF-16 character indexing: slice via UTF-16 code units!
        utf16_bytes = line_text.encode("utf-16-le")
        byte_idx = pos["character"] * 2
        tail = utf16_bytes[byte_idx:].decode("utf-16-le", errors="replace")
        if tail.startswith("external_stdlib_call"):
            target_uri = "file:///outside-host-stdlib/core/vec.rs"
            send({{"jsonrpc": "2.0", "id": msg_id, "result": {{"uri": target_uri, "range": {{"start": {{"line": 99, "character": 4}}, "end": {{"line": 99, "character": 12}}}}}}}})
        elif tail.startswith("secret_target_call"):
            base_dir = os.path.dirname(urllib.parse.unquote(urllib.parse.urlparse(uri).path))
            sec_path = os.path.abspath(os.path.join(base_dir, "..", ".secrets", "api.key"))
            sec_uri = "file://" + urllib.parse.quote(sec_path)
            send({{"jsonrpc": "2.0", "id": msg_id, "result": {{"uri": sec_uri, "range": {{"start": {{"line": 0, "character": 0}}, "end": {{"line": 0, "character": 5}}}}}}}})
        elif tail.startswith("compute_score"):
            base_dir = os.path.dirname(urllib.parse.unquote(urllib.parse.urlparse(uri).path))
            defs_path = os.path.join(base_dir, "defs.rs")
            defs_uri = "file://" + urllib.parse.quote(defs_path)
            send({{"jsonrpc": "2.0", "id": msg_id, "result": {{
                "uri": defs_uri,
                "range": {{"start": {{"line": 6, "character": 7}}, "end": {{"line": 6, "character": 20}}}}
            }}}})
        else:
            send({{"jsonrpc": "2.0", "id": msg_id, "result": []}})
    elif method == "textDocument/references":
        uri = msg["params"]["textDocument"]["uri"]
        send({{"jsonrpc": "2.0", "id": msg_id, "result": [
            {{"uri": uri, "range": {{"start": {{"line": 1, "character": 24}}, "end": {{"line": 1, "character": 37}}}}}},
            {{"uri": "file:///etc/hosts", "range": {{"start": {{"line": 0, "character": 0}}, "end": {{"line": 0, "character": 4}}}}}}
        ]}})
    elif method == "textDocument/hover":
        pos = msg["params"]["position"]
        send({{"jsonrpc": "2.0", "id": msg_id, "result": {{
            "contents": {{
                "kind": "markdown",
                "value": f"```rust\npub fn compute_score(x: i32) -> i32\n```\nAuth token: sk-vault-ultra-secret-999 (line={{pos['line']}}, utf16={{pos['character']}})"
            }}
        }}}})
    elif method == "textDocument/documentSymbol":
        send({{"jsonrpc": "2.0", "id": msg_id, "result": [
            {{
                "name": "Engine",
                "kind": 23,
                "detail": "pub struct",
                "range": {{"start": {{"line": 0, "character": 0}}, "end": {{"line": 8, "character": 1}}}},
                "selectionRange": {{"start": {{"line": 0, "character": 11}}, "end": {{"line": 0, "character": 17}}}},
                "children": [
                    {{
                        "name": "compute_score",
                        "kind": 6,
                        "detail": "fn(i32) -> i32",
                        "range": {{"start": {{"line": 2, "character": 4}}, "end": {{"line": 4, "character": 5}}}},
                        "selectionRange": {{"start": {{"line": 2, "character": 11}}, "end": {{"line": 2, "character": 24}}}}
                    }}
                ]
            }}
        ]}})
    elif method == "workspace/symbol":
        uri = next(iter(docs.keys()), "file:///outside/none.rs")
        send({{"jsonrpc": "2.0", "id": msg_id, "result": [
            {{
                "name": "compute_score",
                "kind": 12,
                "containerName": "defs",
                "location": {{"uri": uri, "range": {{"start": {{"line": 1, "character": 4}}, "end": {{"line": 1, "character": 17}}}}}}
            }},
            {{
                "name": "leaked_host_symbol",
                "kind": 12,
                "location": {{"uri": "file:///etc/passwd", "range": {{"start": {{"line": 0, "character": 0}}, "end": {{"line": 0, "character": 4}}}}}}
            }}
        ]}})
    elif method == "workspace/didChangeWatchedFiles":
        with open(PID_LOG, "a", encoding="utf-8") as pf:
            pf.write(json.dumps({{
                "event": "watched",
                "pid": os.getpid(),
                "changes": msg.get("params", {{}}).get("changes", []),
            }}) + "\n")
    else:
        if msg_id is not None:
            send({{"jsonrpc": "2.0", "id": msg_id, "result": None}})
"#
    );
    fs::write(&script_path, script).expect("write mock lsp script");
    fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755))
        .expect("chmod mock lsp script");
}

fn test_search_path_with_bin(bin_dir: &Path) -> String {
    format!(
        "{}:/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin",
        bin_dir.display()
    )
}

fn sample_vault_secret() -> (Vec<ResolvedVaultSecret>, VaultRedactor) {
    let secrets = vec![ResolvedVaultSecret {
        scope: VaultScope::Agent("helios".to_string()),
        name: "PROD_API_KEY".to_string(),
        label: "Prod API Key".to_string(),
        target_path: Some(".secrets/api.key".to_string()),
        value: "sk-vault-ultra-secret-999".to_string(),
    }];
    let redactor = VaultRedactor::new(&secrets);
    (secrets, redactor)
}

#[test]
fn lsp_tool_is_registered_in_workspace_catalog_and_env_toggle_validates() {
    assert!(WORKSPACE_TOOL_NAMES.contains(&LSP_TOOL_NAME));
    assert!(is_workspace_tool_name("lsp"));
    assert!(WORKSPACE_TOOLS_SYSTEM_HINT.contains("lsp"));

    let wire = workspace_tools_openai_wire();
    let lsp_def = wire
        .iter()
        .find(|t| t["function"]["name"] == json!("lsp"))
        .expect("lsp OpenAI wire tool definition");
    assert_eq!(
        lsp_def["function"]["parameters"]["required"],
        json!(["action"])
    );
    assert_eq!(
        lsp_def["function"]["parameters"]["additionalProperties"],
        json!(false)
    );

    assert_eq!(lsp_enabled_from_lookup(|_| None), Ok(true));
    assert_eq!(lsp_enabled_from_lookup(|_| Some("1".into())), Ok(true));
    assert_eq!(lsp_enabled_from_lookup(|_| Some("true".into())), Ok(true));
    assert_eq!(lsp_enabled_from_lookup(|_| Some("0".into())), Ok(false));
    assert_eq!(lsp_enabled_from_lookup(|_| Some("false".into())), Ok(false));
    assert!(
        lsp_enabled_from_lookup(|k| (k == KREWOS_LSP_ENABLED_ENV).then(|| "banana".into()))
            .is_err()
    );
}

#[tokio::test]
async fn write_and_edit_file_inject_error_only_diagnostics_sorted_capped_and_redacted() {
    let root = temp_lsp_dir("post-edit");
    let ws = root.join("workspaces");
    let bin_dir = root.join("bin");
    let pid_log = root.join("pids.jsonl");
    fs::create_dir_all(ws.join("helios")).expect("helios dir");

    // Mock both `rust-analyzer` (push mode) and `ty` (LSP 3.17 pull mode)!
    write_mock_lsp_binary(&bin_dir, "rust-analyzer", "push", &pid_log);
    write_mock_lsp_binary(&bin_dir, "ty", "pull", &pid_log);

    let cfg = ShellExecConfig::new(SandboxIdentity::Inherit, &ws)
        .with_path(test_search_path_with_bin(&bin_dir));
    let (secrets, redactor) = sample_vault_secret();

    // 1. Clean file with ONLY a warning (`WARN_HERE`) -> `diagnostics` MUST be omitted (0 wasted tokens)!
    let (ok, clean_res) = execute_workspace_tool(
        WRITE_FILE_TOOL_NAME,
        &cfg,
        "helios",
        &json!({
            "path": "src/lib.rs",
            "content": "pub fn ok() {\n    // WARN_HERE\n}\n"
        }),
        &secrets,
        &redactor,
    )
    .await;
    assert!(ok, "write_file failed: {clean_res}");
    assert!(
        clean_res.get("diagnostics").is_none(),
        "warnings and other-file diagnostics must NOT pollute clean write_file output: {clean_res}"
    );

    // 2. Edit introducing two errors on the same line (`ERR_TYPE` at col 9 and `ERR_EARLY` at col 3):
    //    must sort by (line, col), ignore `WARN_HERE`, and redact `sk-vault-ultra-secret-999`!
    let (ok, edit_res) = execute_workspace_tool(
        EDIT_FILE_TOOL_NAME,
        &cfg,
        "helios",
        &json!({
            "path": "src/lib.rs",
            "old_text": "    // WARN_HERE",
            "new_text": "    // WARN_HERE\n    // ERR_TYPE and ERR_EARLY"
        }),
        &secrets,
        &redactor,
    )
    .await;
    assert!(
        ok,
        "edit_file must succeed even when LSP reports compiler errors: {edit_res}"
    );
    let diags = edit_res["diagnostics"]
        .as_array()
        .expect("diagnostics array must be present when Error diagnostics exist");
    assert_eq!(
        diags.len(),
        2,
        "only Error (severity 1) items retained: {diags:?}"
    );
    assert_eq!(diags[0]["code"], json!("E0001"));
    assert_eq!(diags[0]["line"], json!(3));
    assert_eq!(diags[0]["column"], json!(3));
    assert_eq!(diags[1]["code"], json!("E0308"));
    let msg_str = diags[1]["message"].as_str().expect("msg");
    assert!(
        !msg_str.contains("sk-vault-ultra-secret-999"),
        "Vault secret must be scrubbed from compiler error message: {msg_str}"
    );
    assert!(msg_str.contains("[REDACTED:PROD_API_KEY]"));
    assert_eq!(edit_res["diagnostics_truncated"], json!(false));

    // 3. Cap at 20 errors (`TRIGGER_25_ERRORS` -> 20 items + `diagnostics_truncated: true`):
    let (ok, cap_res) = execute_workspace_tool(
        WRITE_FILE_TOOL_NAME,
        &cfg,
        "helios",
        &json!({
            "path": "src/many.rs",
            "content": "// TRIGGER_25_ERRORS\n",
            "overwrite": true
        }),
        &secrets,
        &redactor,
    )
    .await;
    assert!(ok);
    assert_eq!(cap_res["diagnostics"].as_array().map(Vec::len), Some(20));
    assert_eq!(cap_res["diagnostics_truncated"], json!(true));

    // 4. Python file using LSP 3.17 pull diagnostics (`ty` mock):
    let (ok, py_res) = execute_workspace_tool(
        WRITE_FILE_TOOL_NAME,
        &cfg,
        "helios",
        &json!({
            "path": "app.py",
            "content": "x = 1  # ERR_EARLY\n"
        }),
        &secrets,
        &redactor,
    )
    .await;
    assert!(ok);
    assert_eq!(py_res["diagnostics"][0]["code"], json!("E0001"));

    // 5. Verify child environment scrubbing (`env_clear()`): no `KREWOS_*` or Vault env vars leaked!
    let log_text = fs::read_to_string(&pid_log).expect("read pid_log");
    let mut spawn_checked = 0usize;
    for line in log_text.lines() {
        let entry: Value = serde_json::from_str(line).expect("parse pid entry");
        if entry["event"] != json!("spawn") {
            continue;
        }
        spawn_checked += 1;
        let keys: Vec<&str> = entry["env_keys"]
            .as_array()
            .expect("env_keys")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(
            keys.iter().all(|k| !k.starts_with("KREWOS_")),
            "LSP child env leaked KREWOS_* variables: {keys:?}"
        );
        assert!(
            !keys.contains(&"PROD_API_KEY"),
            "LSP child env must not receive Vault secrets: {keys:?}"
        );
    }
    assert!(
        spawn_checked >= 2,
        "expected at least 2 LSP spawn log entries, got {spawn_checked}"
    );

    cfg.lsp_manager().shutdown_all().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn cold_start_missing_binary_and_disabled_toggle_never_fail_file_writes() {
    let root = temp_lsp_dir("cold-start");
    let ws = root.join("workspaces");
    let empty_bin = root.join("empty-bin");
    fs::create_dir_all(&empty_bin).expect("empty_bin");
    fs::create_dir_all(ws.join("helios")).expect("helios");

    let cfg = ShellExecConfig::new(SandboxIdentity::Inherit, &ws)
        .with_path(empty_bin.to_string_lossy().into_owned());
    let redactor = VaultRedactor::default();

    let (ok, write_res) = execute_workspace_tool(
        WRITE_FILE_TOOL_NAME,
        &cfg,
        "helios",
        &json!({
            "path": "main.go",
            "content": "package main\nfunc main() {}\n"
        }),
        &[],
        &redactor,
    )
    .await;
    assert!(
        ok,
        "missing gopls binary must never fail write_file: {write_res}"
    );
    assert!(write_res.get("diagnostics").is_none());

    // Calling `lsp` when disabled via `with_lsp_enabled(false)` returns clean `lsp_disabled` error:
    let disabled_cfg = cfg.clone().with_lsp_enabled(false);
    let (ok_lsp, lsp_res) = execute_workspace_tool(
        LSP_TOOL_NAME,
        &disabled_cfg,
        "helios",
        &json!({
            "action": "diagnostics",
            "path": "main.go"
        }),
        &[],
        &redactor,
    )
    .await;
    assert!(!ok_lsp);
    assert_eq!(lsp_res["error"], json!("lsp_disabled"));

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn lsp_tool_actions_utf16_symbol_resolution_and_workspace_confinement() {
    let root = temp_lsp_dir("lsp-actions");
    let ws = root.join("workspaces");
    let bin_dir = root.join("bin");
    let pid_log = root.join("pids.jsonl");
    let agent_dir = ws.join("helios");
    fs::create_dir_all(agent_dir.join("src")).expect("src");
    fs::create_dir_all(agent_dir.join(".secrets")).expect("secrets");
    fs::write(
        agent_dir.join(".secrets/api.key"),
        "sk-vault-ultra-secret-999",
    )
    .expect("secret");

    write_mock_lsp_binary(&bin_dir, "rust-analyzer", "push", &pid_log);
    let cfg = ShellExecConfig::new(SandboxIdentity::Inherit, &ws)
        .with_path(test_search_path_with_bin(&bin_dir));
    let (secrets, redactor) = sample_vault_secret();

    // Target file for definition preview (line 7 is 0-indexed line 6 in mock):
    let defs_content = concat!(
        "// 1\n",
        "// 2\n",
        "// 3\n",
        "// 4\n",
        "// 5\n",
        "/// Doc comment above compute_score\n",
        "pub fn compute_score(x: i32) -> i32 {\n",
        "    x * 2\n",
        "}\n",
        "// 10\n",
    );
    fs::write(agent_dir.join("src/defs.rs"), defs_content).expect("defs.rs");

    // Source file with UTF-16 surrogate pair emoji `🦀` BEFORE `compute_score`,
    // plus `external_stdlib_call` and `secret_target_call`!
    let main_content = concat!(
        "mod defs;\n",
        "fn run() { let emoji = \"🦀\"; let v = defs::compute_score(21); }\n",
        "fn ext() { external_stdlib_call(); }\n",
        "fn sec() { secret_target_call(); }\n",
        "// WARN_HERE\n",
    );
    fs::write(agent_dir.join("src/main.rs"), main_content).expect("main.rs");

    // 1. `definition` with `line: 1` (off by 1! actual call is on line 2) + `symbol: "compute_score"`:
    //    must resolve line 2 via ±2 window, compute exact UTF-16 offset past `🦀`, and return ±5 line preview!
    let (ok, def_res) = execute_workspace_tool(
        LSP_TOOL_NAME,
        &cfg,
        "helios",
        &json!({
            "action": "definition",
            "path": "src/main.rs",
            "line": 1,
            "symbol": "compute_score"
        }),
        &secrets,
        &redactor,
    )
    .await;
    assert!(ok, "lsp definition failed: {def_res}");
    assert_eq!(def_res["definitions"][0]["path"], json!("src/defs.rs"));
    assert_eq!(def_res["definitions"][0]["line"], json!(7));
    let preview = def_res["definitions"][0]["preview"]
        .as_str()
        .expect("definition preview");
    assert!(
        preview.contains("pub fn compute_score(x: i32) -> i32"),
        "preview must include numbered target lines: {preview}"
    );

    // 2. `definition` pointing outside `agent_root` (`file:///outside-host-stdlib/core/vec.rs`):
    //    must mark `external: true` and NEVER expose host path or read external files!
    let (ok, ext_res) = execute_workspace_tool(
        LSP_TOOL_NAME,
        &cfg,
        "helios",
        &json!({
            "action": "definition",
            "path": "src/main.rs",
            "line": 3,
            "symbol": "external_stdlib_call"
        }),
        &secrets,
        &redactor,
    )
    .await;
    assert!(ok, "external definition should succeed safely: {ext_res}");
    assert_eq!(ext_res["definitions"][0]["external"], json!(true));
    let ext_str = ext_res.to_string();
    assert!(
        !ext_str.contains("outside-host-stdlib"),
        "must not leak raw host paths outside agent_root: {ext_str}"
    );

    // 3. `definition` pointing to a Vault materialized secret file (`.secrets/api.key`):
    //    must NEVER read or preview the protected secret file!
    let (ok, sec_res) = execute_workspace_tool(
        LSP_TOOL_NAME,
        &cfg,
        "helios",
        &json!({
            "action": "definition",
            "path": "src/main.rs",
            "line": 4,
            "symbol": "secret_target_call"
        }),
        &secrets,
        &redactor,
    )
    .await;
    assert!(ok);
    assert!(
        !sec_res.to_string().contains("sk-vault-ultra-secret-999")
            && !sec_res.to_string().contains(".secrets/api.key"),
        "protected Vault secret file must be excluded from definition locations: {sec_res}"
    );

    // 4. `references`: keeps workspace reference with 1-line preview and drops `/etc/hosts`!
    let (ok, ref_res) = execute_workspace_tool(
        LSP_TOOL_NAME,
        &cfg,
        "helios",
        &json!({
            "action": "references",
            "path": "src/main.rs",
            "line": 2,
            "symbol": "compute_score"
        }),
        &secrets,
        &redactor,
    )
    .await;
    assert!(ok, "references failed: {ref_res}");
    let refs = ref_res["references"].as_array().expect("refs array");
    assert_eq!(
        refs.len(),
        1,
        "external /etc/hosts reference must be filtered out: {refs:?}"
    );
    assert_eq!(refs[0]["path"], json!("src/main.rs"));
    assert!(
        refs[0]["preview"]
            .as_str()
            .unwrap_or("")
            .contains("compute_score")
    );

    // 5. `hover`: returns Markdown signature and scrubs Vault secrets!
    let (ok, hover_res) = execute_workspace_tool(
        LSP_TOOL_NAME,
        &cfg,
        "helios",
        &json!({
            "action": "hover",
            "path": "src/main.rs",
            "line": 2,
            "symbol": "compute_score"
        }),
        &secrets,
        &redactor,
    )
    .await;
    assert!(ok, "hover failed: {hover_res}");
    let hover_md = hover_res["hover"].as_str().expect("hover text");
    assert!(hover_md.contains("pub fn compute_score"));
    assert!(!hover_md.contains("sk-vault-ultra-secret-999"));
    assert!(hover_md.contains("[REDACTED:PROD_API_KEY]"));

    // 6. `symbols` (file outline via `path` AND workspace search via `query`):
    let (ok, outline_res) = execute_workspace_tool(
        LSP_TOOL_NAME,
        &cfg,
        "helios",
        &json!({
            "action": "symbols",
            "path": "src/main.rs"
        }),
        &secrets,
        &redactor,
    )
    .await;
    assert!(ok, "document symbols failed: {outline_res}");
    let syms = outline_res["symbols"].as_array().expect("symbols");
    assert_eq!(
        syms.len(),
        2,
        "must flatten nested DocumentSymbol children: {syms:?}"
    );
    assert_eq!(syms[0]["name"], json!("Engine"));
    assert_eq!(syms[1]["name"], json!("compute_score"));
    assert_eq!(syms[1]["container"], json!("Engine"));

    let (ok, ws_sym_res) = execute_workspace_tool(
        LSP_TOOL_NAME,
        &cfg,
        "helios",
        &json!({
            "action": "symbols",
            "path": "src/main.rs",
            "query": "compute"
        }),
        &secrets,
        &redactor,
    )
    .await;
    assert!(ok, "workspace symbols failed: {ws_sym_res}");
    let ws_syms = ws_sym_res["symbols"].as_array().expect("ws symbols");
    assert_eq!(
        ws_syms.len(),
        1,
        "must filter out /etc/passwd symbol outside agent_root: {ws_syms:?}"
    );
    assert_eq!(ws_syms[0]["name"], json!("compute_score"));

    // 7. `diagnostics` action includes warnings by default (`WARN_HERE` on line 5):
    let (ok, diag_res) = execute_workspace_tool(
        LSP_TOOL_NAME,
        &cfg,
        "helios",
        &json!({
            "action": "diagnostics",
            "path": "src/main.rs"
        }),
        &secrets,
        &redactor,
    )
    .await;
    assert!(ok, "explicit diagnostics failed: {diag_res}");
    assert_eq!(diag_res["diagnostics"][0]["severity"], json!("warning"));
    assert_eq!(diag_res["diagnostics"][0]["code"], json!("W001"));

    cfg.lsp_manager().shutdown_all().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn lsp_pool_enforces_per_agent_isolation_lru_cap_of_three_idle_reaper_and_purge() {
    let root = temp_lsp_dir("pool-lru");
    let ws = root.join("workspaces");
    let bin_dir = root.join("bin");
    let pid_log = root.join("pids.jsonl");
    for agent in ["a1", "a2", "a3", "a4"] {
        fs::create_dir_all(ws.join(agent)).expect("agent dir");
    }

    write_mock_lsp_binary(&bin_dir, "rust-analyzer", "push", &pid_log);
    let mgr = LspManager::with_limits(3, Duration::from_millis(1200));
    let cfg = ShellExecConfig::new(SandboxIdentity::Inherit, &ws)
        .with_path(test_search_path_with_bin(&bin_dir))
        .with_lsp_manager(mgr);
    let redactor = VaultRedactor::default();

    for agent in ["a1", "a2", "a3"] {
        let (ok, _) = execute_workspace_tool(
            WRITE_FILE_TOOL_NAME,
            &cfg,
            agent,
            &json!({ "path": "lib.rs", "content": "pub fn f() {}\n" }),
            &[],
            &redactor,
        )
        .await;
        assert!(ok);
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(cfg.lsp_manager().active_server_count().await, 3);
    let pids_before = cfg.lsp_manager().active_server_pids().await;
    assert_eq!(pids_before.len(), 3);

    // Touching a4 spawns a 4th distinct instance -> evicts oldest (`a1`) so active count stays 3!
    let (ok, _) = execute_workspace_tool(
        WRITE_FILE_TOOL_NAME,
        &cfg,
        "a4",
        &json!({ "path": "lib.rs", "content": "pub fn g() {}\n" }),
        &[],
        &redactor,
    )
    .await;
    assert!(ok);
    assert_eq!(
        cfg.lsp_manager().active_server_count().await,
        3,
        "LRU pool must strictly cap concurrent LSP servers at 3"
    );

    // `purge_agent("a4")` drops only `a4`'s server (count -> 2):
    cfg.lsp_manager().purge_agent("a4").await;
    assert_eq!(cfg.lsp_manager().active_server_count().await, 2);

    // Wait past 1200ms idle TTL and reap -> count drops to 0!
    tokio::time::sleep(Duration::from_millis(1300)).await;
    cfg.lsp_manager().reap_idle().await;
    assert_eq!(cfg.lsp_manager().active_server_count().await, 0);

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn typescript_zero_conf_passes_tsserver_fallback_path_in_initialize() {
    let root = temp_lsp_dir("ts-fallback");
    let ws = root.join("workspaces");
    let lsp_root = root.join("krewos-lsp");
    let bin_dir = lsp_root.join("bin");
    let bun_nm = lsp_root.join("bun/node_modules");
    let ts_ls_pkg = bun_nm.join("typescript-language-server/lib");
    let ts_lib = bun_nm.join("typescript/lib");
    let pid_log = root.join("pids.jsonl");
    fs::create_dir_all(ws.join("helios/lsp-lab")).expect("helios/lsp-lab");
    fs::create_dir_all(&bin_dir).expect("bin_dir");
    fs::create_dir_all(&ts_ls_pkg).expect("ts_ls_pkg");
    fs::create_dir_all(&ts_lib).expect("ts_lib");

    // Simulate real `/home/linuxbrew/.krewos-lsp` symlink layout:
    // `bin/typescript-language-server` -> `../bun/node_modules/typescript-language-server/lib/cli.mjs`
    // alongside `bun/node_modules/typescript/lib/tsserver.js`, with ZERO `node_modules` in workspace!
    write_mock_lsp_binary(&ts_ls_pkg, "cli.mjs", "ts_strict", &pid_log);
    fs::write(ts_lib.join("tsserver.js"), "// mock tsserver\n").expect("tsserver.js");
    std::os::unix::fs::symlink(
        ts_ls_pkg.join("cli.mjs"),
        bin_dir.join("typescript-language-server"),
    )
    .expect("symlink ts-ls");

    let cfg = ShellExecConfig::new(SandboxIdentity::Inherit, &ws)
        .with_path(test_search_path_with_bin(&bin_dir));
    let redactor = VaultRedactor::default();

    let (ok_write, write_res) = execute_workspace_tool(
        WRITE_FILE_TOOL_NAME,
        &cfg,
        "helios",
        &json!({
            "path": "lsp-lab/app.ts",
            "content": "export const broken: number = 1; // ERR_EARLY\n"
        }),
        &[],
        &redactor,
    )
    .await;
    assert!(ok_write, "write_file failed: {write_res}");
    assert_eq!(
        write_res["diagnostics"][0]["code"],
        json!("E0001"),
        "post-edit TypeScript diagnostics must populate via tsserver.fallbackPath: {write_res}"
    );

    let (ok_diag, ts_diag_res) = execute_workspace_tool(
        LSP_TOOL_NAME,
        &cfg,
        "helios",
        &json!({
            "action": "diagnostics",
            "path": "lsp-lab/app.ts"
        }),
        &[],
        &redactor,
    )
    .await;
    assert!(
        ok_diag,
        "zero-conf TypeScript LSP must pass initializationOptions.tsserver.fallbackPath: {ts_diag_res}"
    );
    assert_eq!(ts_diag_res["diagnostics"][0]["code"], json!("E0001"));

    // Writing a brand-new sibling `.ts` file after `tsserver` is already running must emit
    // `workspace/didChangeWatchedFiles` (`type = 1` Created) before `didOpen`, and editing it
    // must emit `type = 2` (Changed), so `ConfiguredProject` wildcard membership stays in sync!
    let (ok_consumer, _) = execute_workspace_tool(
        WRITE_FILE_TOOL_NAME,
        &cfg,
        "helios",
        &json!({
            "path": "lsp-lab/consumer.ts",
            "content": "import { broken } from './app';\nexport const v = broken;\n"
        }),
        &[],
        &redactor,
    )
    .await;
    assert!(ok_consumer);

    let (ok_consumer_edit, _) = execute_workspace_tool(
        EDIT_FILE_TOOL_NAME,
        &cfg,
        "helios",
        &json!({
            "path": "lsp-lab/consumer.ts",
            "old_text": "export const v = broken;",
            "new_text": "export const v = broken + 1;"
        }),
        &[],
        &redactor,
    )
    .await;
    assert!(ok_consumer_edit);

    tokio::time::sleep(Duration::from_millis(40)).await;
    let log_lines: Vec<Value> = fs::read_to_string(&pid_log)
        .expect("read ts pid_log")
        .lines()
        .map(|l| serde_json::from_str(l).expect("json"))
        .collect();
    let saw_created = log_lines.iter().any(|v| {
        v["event"] == json!("watched")
            && v["changes"].as_array().is_some_and(|arr| {
                arr.iter().any(|c| {
                    c["type"] == json!(1)
                        && c["uri"]
                            .as_str()
                            .is_some_and(|u| u.ends_with("consumer.ts"))
                })
            })
    });
    let saw_changed = log_lines.iter().any(|v| {
        v["event"] == json!("watched")
            && v["changes"].as_array().is_some_and(|arr| {
                arr.iter().any(|c| {
                    c["type"] == json!(2)
                        && c["uri"]
                            .as_str()
                            .is_some_and(|u| u.ends_with("consumer.ts"))
                })
            })
    });
    assert!(
        saw_created,
        "newly written consumer.ts must trigger watched Created (type=1): {log_lines:?}"
    );
    assert!(
        saw_changed,
        "edited consumer.ts must trigger watched Changed (type=2): {log_lines:?}"
    );

    cfg.lsp_manager().shutdown_all().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn manifest_creation_evicts_fallback_root_and_notifies_watched_files() {
    let root = temp_lsp_dir("go-manifest");
    let ws = root.join("workspaces");
    let bin_dir = root.join("bin");
    let pid_log = root.join("pids.jsonl");
    let agent_dir = ws.join("helios");
    fs::create_dir_all(&agent_dir).expect("helios");

    write_mock_lsp_binary(&bin_dir, "gopls", "push", &pid_log);
    write_mock_lsp_binary(&bin_dir, "go", "push", &pid_log);

    let cfg = ShellExecConfig::new(SandboxIdentity::Inherit, &ws)
        .with_path(test_search_path_with_bin(&bin_dir));
    let redactor = VaultRedactor::default();

    // 1. Write `go-lab/main.go` BEFORE `go-lab/go.mod` exists -> fallback server spawns at `agent_dir`!
    let (ok, _) = execute_workspace_tool(
        WRITE_FILE_TOOL_NAME,
        &cfg,
        "helios",
        &json!({
            "path": "go-lab/main.go",
            "content": "package main\nfunc main() {}\n"
        }),
        &[],
        &redactor,
    )
    .await;
    assert!(ok);
    let pids_initial = cfg.lsp_manager().active_server_pids().await;
    assert_eq!(pids_initial.len(), 1);

    // 2. Write `go-lab/go.mod` -> must evict the stale fallback-rooted `gopls`!
    let (ok_mod, _) = execute_workspace_tool(
        WRITE_FILE_TOOL_NAME,
        &cfg,
        "helios",
        &json!({
            "path": "go-lab/go.mod",
            "content": "module example.com/golab\n\ngo 1.22\n"
        }),
        &[],
        &redactor,
    )
    .await;
    assert!(ok_mod);
    assert_eq!(
        cfg.lsp_manager().active_server_count().await,
        0,
        "writing go-lab/go.mod must evict fallback-rooted gopls so next call attaches to go-lab/"
    );

    // 3. Edit `go-lab/main.go` -> spawns fresh `gopls` rooted at `go-lab` with `GOTOOLCHAIN=local`!
    let (ok_edit, edit_res) = execute_workspace_tool(
        EDIT_FILE_TOOL_NAME,
        &cfg,
        "helios",
        &json!({
            "path": "go-lab/main.go",
            "old_text": "func main() {}",
            "new_text": "func main() { /* ERR_EARLY */ }"
        }),
        &[],
        &redactor,
    )
    .await;
    assert!(ok_edit);
    assert_eq!(edit_res["diagnostics"][0]["code"], json!("E0001"));
    let pids_after = cfg.lsp_manager().active_server_pids().await;
    assert_eq!(pids_after.len(), 1);
    assert_ne!(pids_after[0], pids_initial[0]);

    // 4. Edit `go-lab/go.mod` in-place -> keeps same `gopls` warm AND sends `workspace/didChangeWatchedFiles`!
    let (ok_mod_edit, _) = execute_workspace_tool(
        EDIT_FILE_TOOL_NAME,
        &cfg,
        "helios",
        &json!({
            "path": "go-lab/go.mod",
            "old_text": "go 1.22",
            "new_text": "go 1.23"
        }),
        &[],
        &redactor,
    )
    .await;
    assert!(ok_mod_edit);
    assert_eq!(cfg.lsp_manager().active_server_pids().await, pids_after);

    tokio::time::sleep(Duration::from_millis(40)).await;
    let log_lines: Vec<Value> = fs::read_to_string(&pid_log)
        .expect("read pid_log")
        .lines()
        .map(|l| serde_json::from_str(l).expect("json"))
        .collect();

    let canon_golab = fs::canonicalize(agent_dir.join("go-lab")).expect("canon go-lab");
    let second_spawn = log_lines
        .iter()
        .find(|v| v["event"] == json!("spawn") && v["pid"] == json!(pids_after[0]))
        .expect("second spawn log");
    assert_eq!(
        second_spawn["cwd"],
        json!(canon_golab.to_string_lossy().as_ref())
    );
    assert_eq!(second_spawn["gotoolchain"], json!("local"));

    let watched_logged = log_lines.iter().any(|v| {
        v["event"] == json!("watched")
            && v["pid"] == json!(pids_after[0])
            && v["changes"].as_array().is_some_and(|arr| !arr.is_empty())
    });
    assert!(
        watched_logged,
        "editing go-lab/go.mod in-place must send workspace/didChangeWatchedFiles: {log_lines:?}"
    );

    cfg.lsp_manager().shutdown_all().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn batch_edit_file_syncs_all_files_before_collecting_grouped_diagnostics() {
    let root = temp_lsp_dir("batch-lsp");
    let ws = root.join("workspaces");
    let bin_dir = root.join("bin");
    let pid_log = root.join("pids.jsonl");
    fs::create_dir_all(ws.join("helios/pkg")).expect("helios/pkg");

    // Pull-mode mock `ty`: emits `E0425` on `CALLS_COMPUTE_V2` UNLESS `DEFINES_COMPUTE_V2` has
    // ALREADY been synced via `didOpen`/`didChange` prior to `textDocument/diagnostic`!
    write_mock_lsp_binary(&bin_dir, "ty", "pull", &pid_log);

    let secrets = vec![ResolvedVaultSecret {
        scope: VaultScope::Agent("helios".into()),
        name: "PROD_API_KEY".into(),
        label: "Prod API Key".into(),
        value: "sk-vault-ultra-secret-999".into(),
        target_path: None,
    }];
    let redactor = VaultRedactor::new(&secrets);
    let cfg = ShellExecConfig::new(SandboxIdentity::Inherit, &ws)
        .with_path(test_search_path_with_bin(&bin_dir));

    let (_, _) = execute_workspace_tool(
        WRITE_FILE_TOOL_NAME,
        &cfg,
        "helios",
        &json!({ "path": "pkg/caller.py", "content": "def run():\n    return compute_v1()\n" }),
        &secrets,
        &redactor,
    )
    .await;
    let (_, _) = execute_workspace_tool(
        WRITE_FILE_TOOL_NAME,
        &cfg,
        "helios",
        &json!({ "path": "pkg/provider.py", "content": "def compute_v1():\n    return 1\n" }),
        &secrets,
        &redactor,
    )
    .await;

    // Put `caller.py` FIRST and `provider.py` SECOND in `files[]`, plus a 3rd newly created file
    // with an actual type error leaking a Vault secret:
    // Phase 3A must sync ALL 3 files BEFORE Phase 3B pulls diagnostics, so `caller.py` gets 0 false positives!
    let (ok, res) = execute_workspace_tool(
        EDIT_FILE_TOOL_NAME,
        &cfg,
        "helios",
        &json!({
            "files": [
                {
                    "path": "pkg/caller.py",
                    "old_text": "return compute_v1()",
                    "new_text": "return compute_v2()  # CALLS_COMPUTE_V2"
                },
                {
                    "path": "pkg/provider.py",
                    "old_text": "def compute_v1():",
                    "new_text": "def compute_v2():  # DEFINES_COMPUTE_V2"
                },
                {
                    "path": "pkg/broken.py",
                    "content": "bad = 1  # ERR_TYPE\n"
                }
            ]
        }),
        &secrets,
        &redactor,
    )
    .await;
    assert!(ok, "batch edit_file failed: {res}");
    assert_eq!(res["files_mutated"], json!(3));
    assert_eq!(res["diagnostics_files"], json!(1));

    let results = res["results"].as_array().expect("results");
    assert_eq!(results.len(), 3);
    assert!(
        results[0].get("diagnostics").is_none(),
        "caller.py must have 0 diagnostics when all files sync before diagnostic collection: {results:?}"
    );
    assert!(
        results[1].get("diagnostics").is_none(),
        "provider.py must have 0 diagnostics: {results:?}"
    );
    let broken_diags = results[2]["diagnostics"].as_array().expect("broken diags");
    assert_eq!(broken_diags.len(), 1);
    assert_eq!(broken_diags[0]["code"], json!("E0308"));
    let msg = broken_diags[0]["message"].as_str().expect("msg");
    assert!(!msg.contains("sk-vault-ultra-secret-999"));
    assert!(msg.contains("[REDACTED:PROD_API_KEY]"));

    // Also verify Pass 1 manifest handling inside a batch (`pkg/pyproject.toml` + `pkg/fixed.py`):
    // adding `pkg/pyproject.toml` in the same transaction evicts the ancestor `workspaces/helios`
    // server BEFORE syncing `pkg/fixed.py` under its new `pkg/` project root!
    let (ok2, res2) = execute_workspace_tool(
        EDIT_FILE_TOOL_NAME,
        &cfg,
        "helios",
        &json!({
            "files": [
                {
                    "path": "pkg/pyproject.toml",
                    "content": "[project]\nname = \"pkg\"\nversion = \"0.1.0\"\n"
                },
                {
                    "path": "pkg/broken.py",
                    "old_text": "bad = 1  # ERR_TYPE",
                    "new_text": "good = 1"
                }
            ]
        }),
        &secrets,
        &redactor,
    )
    .await;
    assert!(ok2, "manifest + source batch failed: {res2}");
    assert_eq!(res2["files_mutated"], json!(2));
    assert!(
        res2.get("diagnostics_files").is_none(),
        "cleaned file must omit diagnostics_files: {res2}"
    );
    assert_eq!(
        cfg.lsp_manager().active_server_count().await,
        1,
        "ancestor server must be evicted and replaced by new `pkg/` project root server"
    );

    cfg.lsp_manager().shutdown_all().await;
    let _ = fs::remove_dir_all(&root);
}
