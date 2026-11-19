<p align="center">
  <img src="crates/web/assets/logo.svg" width="120" height="120" alt="KrewOS logo" />
</p>

<h1 align="center">KrewOS</h1>

<p align="center">
  Self-hosted, single-user multi-agent runtime built in Rust (<code>Axum</code> + <code>Leptos</code> SSR + <code>Three.js</code> 3D Observatory + <code>SQLite</code> in a single <code>krewos</code> binary).
</p>

- **1:1 & circle orchestration** — Direct threads with individual agents, peer-to-peer agent messaging (`send_to_agent`), and multi-agent group conversations coordinated by the Circle Lead (`Helios`) with live user preemption.
- **Sandboxed execution & tools** — Per-agent isolated Linux UIDs (`20001+`) and workspaces, sandboxed `shell_exec`, persistent PTY terminals, scheduled routines, isolated headful Chromium profiles (`@playwright/mcp` + noVNC), and Model Context Protocol (`mcp.json`) servers.
- **Local persistence & secret vault** — Conversations, transactional SSE event outbox, tool audit logs, and background memory consolidation ("dream" jobs) are persisted in SQLite (`KREWOS_DATA_DIR`). Secrets live in an encrypted per-agent vault (`ChaCha20-Poly1305`), injected at execution time, and redacted from outputs.

See [`AGENTS.md`](./AGENTS.md) for the full architecture navigation map, module entry points, and runtime invariants.

---

## Quickstart

### Local Development

```bash
cp .env.example .env
cargo run -p krewos-runtime -- --hash-password   # put single-quoted PHC hash in .env
cargo run -p krewos-runtime --bin krewos         # listens on http://127.0.0.1:3000
```

Set `KREWOS_AUTH_PASSWORD_HASH`, `KREWOS_AUTH_ORIGIN=http://127.0.0.1:3000` (or `https://krewos.localhost` in Docker Compose), `KREWOS_LLM_BASE_URL`, and `KREWOS_LLM_API_KEY` in `.env` (see [`.env.example`](.env.example)).

### Hardened Container (`Dockerfile` + `compose.yaml`)

```bash
cp .env.example .env
cargo run -p krewos-runtime -- --hash-password
docker build -t krewos:local .
docker compose up -d
curl -s http://127.0.0.1/ca.crt -o ca.crt
curl -s --cacert ca.crt https://krewos.localhost/api/health
bash scripts/container-security-check.sh
```

<details>
<summary><strong>Advanced Configuration Reference (<code>.env</code>)</strong></summary>

All variables below are optional and have production-ready defaults:

| Variable | Default | Description |
|---|---|---|
| `KREWOS_AUTH_USERNAME` | `owner` | Single-user sign-in username (`1..=128` bytes) |
| `KREWOS_AUTH_PASSWORD_HASH` | *(required)* | Single-quoted Argon2id PHC password hash |
| `KREWOS_AUTH_ORIGIN` | `https://krewos.localhost` | Exact browser origin (`https://...` or loopback `http://...`); drives auto-TLS SAN in container mode |
| `KREWOS_VAULT_KEY` | *(derived)* | Optional master passphrase (`≥ 16` chars) for Agent Vault (`ChaCha20-Poly1305`); derived via HKDF from auth settings when unset |
| `KREWOS_LLM_BASE_URL` | *(required for turns)* | Provider API origin ending in `/v1` or `/v1beta` (no trailing slash) |
| `KREWOS_LLM_API_KEY` | *(required for turns)* | Provider API key (server-side only; never exposed to UI/SSE/agents) |
| `KREWOS_LLM_MODEL` | `gpt-6-luna` | Chat completion model identifier |
| `KREWOS_LLM_WIRE_API` | `chat_completions` | Wire protocol: `chat_completions`, `responses`, or `gemini` |
| `KREWOS_LLM_REASONING_EFFORT` | *(provider default)* | Optional reasoning effort (`none`, `low`, `medium`, `high`, or numeric token budget on Gemini 2.5) |
| `KREWOS_DREAM_MODEL` | `KREWOS_LLM_MODEL` | Optional model override for background memory dream consolidation |
| `KREWOS_DREAM_WIRE_API` | `KREWOS_LLM_WIRE_API` | Optional wire protocol override for memory dreams |
| `KREWOS_DREAM_REASONING_EFFORT` | `KREWOS_LLM_REASONING_EFFORT` | Optional reasoning effort override for memory dreams |
| `KREWOS_DATA_DIR` | `data/` (`/var/lib/krewos` in container) | Directory for `krewos.sqlite`, `attachments/`, `agents/<id>/MEMORY.md`, and `tls/` |
| `LEPTOS_SITE_ADDR` | `127.0.0.1:3000` | Internal HTTP bind address for `krewos` |
| `KREWOS_CONTAINER_MODE` | `0` (`1` in container) | Supervise in-container `nginx` (`10004`) and browser stack (`10002`) |
| `KREWOS_BROWSER_ENABLED` | `1` | Start `Xtigervnc`, `openbox`, and `@playwright/mcp` when `KREWOS_CONTAINER_MODE=1` (`0` for headless) |
| `KREWOS_BROWSER_MAX_INSTANCES` | `4` | Max warm per-agent Chromium processes in the LRU pool |
| `KREWOS_SHELL_EXEC` | `0` (`1` in container) | Enable sandboxed `shell_exec` and PTY `terminal` (`0` or `1`) |
| `KREWOS_LSP_ENABLED` | `1` | Enable zero-conf sandboxed LSP diagnostics and `lsp` workspace tool (`0` to disable) |
| `KREWOS_SHELL_EXEC_WORKSPACE` | `/workspace` | Root directory for per-agent workspaces (`<workspace>/<agent_id>`) |
| `KREWOS_SHELL_EXEC_TIMEOUT_SECS` | `600` | Per-command `shell_exec` wall-clock timeout in seconds (`1..=3600`) |
| `KREWOS_SHELL_EXEC_OUTPUT_MAX_CHARS` | `16000` | Max combined stdout/stderr characters per `shell_exec` call (`256..=200000`) |
| `KREWOS_SHELL_EXEC_NPROC_MAX` | `2048` | `RLIMIT_NPROC` per agent sandbox UID (`1..=65536`) |
| `KREWOS_SHELL_EXEC_UID` / `_GID` | `20001` / `10002` (container) | Base agent sandbox UID and shared browser/workspace GID |
| `KREWOS_MCP_UID` / `_GID` | `10001` / `10001` (container) | Isolated UID/GID for `stdio` MCP child processes |
| `KREWOS_BREW_UID` / `_GID` | `10003` / `10003` (container) | Dedicated owner UID/GID for `/home/linuxbrew` |
| `KREWOS_BREW_ALLOWED_TAPS` | *(empty)* | Comma-separated whitelist of canonical third-party GitHub Homebrew taps (`owner/repo`, e.g. `hashicorp/tap`) |
| `HOMEBREW_NO_AUTO_UPDATE` | `1` | Skip Homebrew formula index auto-update on agent `brew` calls (`0` to enable) |
| `KREWOS_AGENT_TOOL_LOOP_MAX` | `50` | Max LLM↔tool round-trips per agent wake (`1..=500`) |
| `KREWOS_AGENT_TOOL_TIME_BUDGET_SECS` | `600` | Cumulative wall-clock tool budget per turn across wakes (`30..=3600`) |
| `KREWOS_TURN_TOOL_CALLS_MAX` | `200` | Max individual tool invocations per turn (`1..=5000`) |
| `KREWOS_GROUP_WAKES_PER_MEMBER_MAX` | `10` | Max group wakes per active circle member per turn (`1..=100`) |
| `KREWOS_PEER_PM_MAX_HOP_DEPTH` | `5` | Max priority `send_to_agent` hop chain depth (`0..=16`) |
| `KREWOS_GROUP_QUEUE_MAX` | `64` | Max queued turns per circle thread (`1..=1000`) |
| `KREWOS_MAX_CONCURRENT_TURNS` | `8` | Max concurrent active turns across all threads (`1..=256`) |
| `KREWOS_MAX_CONCURRENT_TOOL_CALLS` | `8` | Max concurrent tool executions across active wakes (`1..=256`) |
| `KREWOS_MCP_CONNECT_TIMEOUT_SECS` | `60` | Per-server MCP startup handshake timeout in seconds |
| `KREWOS_MCP_CALL_TIMEOUT_SECS` | `120` | Per-call MCP `tools/call` timeout in seconds |
| `KREWOS_MCP_TOOL_RESULT_MAX_CHARS` | `48000` | Max characters per MCP tool result injected into context (`256..=100000`) |
| `KREWOS_DEBUG` | off | Set to `1` / `true` for structured turn/wake/tool/dream terminal logs (`RUST_LOG` overrides) |

</details>

---

## CI Quality Gate

```bash
bash scripts/check-secrets.sh
bash scripts/tests/check-secrets.sh
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets --all-features
```

---

## License

Licensed under the [MIT License](LICENSE) (third-party attributions in [NOTICE](NOTICE)).
