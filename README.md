# KrewOS

Self-hosted, single-user runtime for running persistent AI agents locally in a single Docker container.

Each agent has its own workspace, shell, memory, and Chromium browser profile. You can chat with agents 1:1, group them in shared channels where they coordinate with each other, and run them on schedules. Everything is stored locally in SQLite and uses your own LLM API key (OpenAI-compatible or Google Gemini).

## What it includes

- **1:1 & group threads** — Direct conversations and multi-agent circles with peer-to-peer agent messaging and live interruption when you reply.
- **Per-agent sandboxes** — Each agent runs under an isolated Linux UID with its own workspace, shell/PTY terminal, file and LSP tools, and a dedicated Chromium profile viewable live in the UI.
- **Memory & routines** — SQLite persistence, background memory consolidation ("dream" jobs), and cron/interval scheduled runs.
- **Permissions & vault** — Per-agent command approval rules and an encrypted secret vault (values are injected at runtime and redacted from outputs).
- **MCP tools** — Bundled browser and Brave Search (`BRAVE_API_KEY`) servers, extensible via [`mcp.json`](mcp.json).

## Requirements

- Docker Engine with Docker Compose v2
- Free host ports `80` and `443`
- An API key for an OpenAI-compatible provider or Google Gemini

## Installation

Prebuilt multi-arch images (`linux/amd64`, `linux/arm64`) are published at `ghcr.io/njfsmallet-eng/krewos:latest`.

### 1. Create a folder and generate a password hash

```bash
mkdir krewos && cd krewos
docker run --rm -it ghcr.io/njfsmallet-eng/krewos:latest /usr/local/bin/krewos --hash-password
```

Copy the `$argon2id$...` output and wrap it in single quotes in `.env`.

### 2. Create `.env`

```dotenv
# Authentication (required)
# KREWOS_AUTH_USERNAME=owner
KREWOS_AUTH_PASSWORD_HASH='$argon2id$...'
KREWOS_AUTH_ORIGIN=https://krewos.localhost

# LLM provider — BYOK (required for turns)
# Base URL ending in /v1 or /v1beta (no trailing slash):
#   OpenAI:     https://api.openai.com/v1
#   OpenRouter: https://openrouter.ai/api/v1
#   Gemini:     https://generativelanguage.googleapis.com/v1beta  (KREWOS_LLM_WIRE_API=gemini)
KREWOS_LLM_BASE_URL=https://api.openai.com/v1
KREWOS_LLM_API_KEY=your-api-key
KREWOS_LLM_MODEL=gpt-6.1-terra
KREWOS_DREAM_MODEL=gpt-6-luna
# Wire protocol: chat_completions (default) | responses | gemini
KREWOS_LLM_WIRE_API=responses
KREWOS_LLM_REASONING_EFFORT=medium

# Optional: enables the built-in brave_search MCP server
# BRAVE_API_KEY=

# Optional container limits
# KREWOS_MEM_LIMIT=8g
# KREWOS_CPUS=4.0
```

### 3. Create `compose.yaml`

```yaml
services:
  krewos:
    image: ghcr.io/njfsmallet-eng/krewos:latest
    init: false
    restart: unless-stopped
    stop_grace_period: 15s
    env_file: .env
    environment:
      KREWOS_DATA_DIR: /var/lib/krewos
      KREWOS_CONTAINER_MODE: "1"
      KREWOS_BROWSER_ENABLED: ${KREWOS_BROWSER_ENABLED:-1}
      KREWOS_LSP_ENABLED: ${KREWOS_LSP_ENABLED:-1}
      KREWOS_AUTH_ORIGIN: ${KREWOS_AUTH_ORIGIN:-https://krewos.localhost}
      LEPTOS_SITE_ADDR: 127.0.0.1:3000
      HTTP_PROXY: ${HTTP_PROXY:-}
      HTTPS_PROXY: ${HTTPS_PROXY:-}
      NO_PROXY: ${NO_PROXY:-}
      http_proxy: ${http_proxy:-}
      https_proxy: ${https_proxy:-}
      no_proxy: ${no_proxy:-}
    ports:
      - "80:8080"
      - "443:8443"
    cap_drop:
      - ALL
    cap_add:
      - SETUID
      - SETGID
      - KILL
    security_opt:
      - no-new-privileges:true
    read_only: true
    shm_size: 2g
    tmpfs:
      - /tmp:rw,exec,nosuid,nodev,size=2g,mode=1777
    pids_limit: 2048
    mem_limit: ${KREWOS_MEM_LIMIT:-8g}
    cpus: ${KREWOS_CPUS:-4.0}
    ulimits:
      nofile:
        soft: 65536
        hard: 65536
    volumes:
      - krewos-data:/var/lib/krewos
      - krewos-mcp-cache:/var/cache/krewos-mcp
      - krewos-workspace:/workspace
      - krewos-linuxbrew:/home/linuxbrew
      - krewos-browser-profile:/var/lib/krewos-browser
      # Uncomment to override the bundled /app/mcp.json:
      # - ./mcp.json:/app/mcp.json:ro

volumes:
  krewos-data:
  krewos-mcp-cache:
  krewos-workspace:
  krewos-linuxbrew:
  krewos-browser-profile:
```

### 4. Start and sign in

```bash
docker compose up -d
curl -s http://127.0.0.1/ca.crt -o ca.crt
curl -s --cacert ca.crt https://krewos.localhost/api/health
```

Open `https://krewos.localhost` and sign in with `owner` (or your `KREWOS_AUTH_USERNAME`) and the password from step 1. Import `ca.crt` into your OS/browser trust store if you want to avoid self-signed TLS warnings.

### Build from source

```bash
git clone https://github.com/njfsmallet-eng/krewos.git
cd krewos
cp .env.example .env
# Edit .env (set KREWOS_AUTH_PASSWORD_HASH and KREWOS_LLM_*)
docker compose up -d --build
```

## Common commands

```bash
docker compose pull && docker compose up -d  # Update image (keeps data volumes)
docker compose logs -f krewos                # View logs
docker compose down                          # Stop without deleting data
docker compose down -v                       # Stop and delete all volumes
```

## Custom MCP servers

The image ships with [`mcp.json`](mcp.json) (`browser` + optional `brave_search` when `BRAVE_API_KEY` is set). To add `stdio` or `streamable-http` servers, copy `mcp.json`, edit it (`${env:VAR}` resolves from `.env`), uncomment `- ./mcp.json:/app/mcp.json:ro` in `compose.yaml`, and run `docker compose up -d`.

### Using the agent browser from terminal CLIs (`agy`, Claude Code, OpenCode, Codex)

External CLI agents running inside an agent's workspace terminal can share that agent's isolated Chromium browser profile (visible live in the KrewOS **Browser** view) with zero tokens or secrets on disk via the `krewos --browser-mcp` stdio bridge:

- **`agy` / Claude Code / Codex** (`mcp_config.json` / `.mcp.json`):
  ```json
  {
    "mcpServers": {
      "browser": {
        "command": "krewos",
        "args": ["--browser-mcp"]
      }
    }
  }
  ```
- **OpenCode** (`opencode.json`):
  ```json
  {
    "mcp": {
      "browser": {
        "type": "local",
        "command": ["krewos", "--browser-mcp"]
      }
    }
  }
  ```

`krewos --browser-mcp` connects over `/tmp/krewos-ipc/browser-mcp.sock`. The runtime authenticates the calling agent via kernel `SO_PEERCRED` (`uid` → `agents.sandbox_uid`), ignores any client-supplied `_meta`, audits all calls in `tool_audit_log`, scrubs Vault secrets from results, and applies KrewOS `Browser` permissions automatically for non-PTY (`shell_exec` / background) invocations.

<details>
<summary>Environment variables reference</summary>

| Variable | Default | Description |
|---|---|---|
| `KREWOS_AUTH_USERNAME` | `owner` | Sign-in username (`1..=128` bytes) |
| `KREWOS_AUTH_PASSWORD_HASH` | *(required)* | Single-quoted Argon2id PHC hash |
| `KREWOS_AUTH_ORIGIN` | `https://krewos.localhost` | Browser origin; drives auto-generated TLS SAN (DNS or IP) |
| `KREWOS_VAULT_KEY` | *(derived)* | Master passphrase (`≥ 16` chars) for Agent Vault (`ChaCha20-Poly1305`) |
| `KREWOS_LLM_BASE_URL` | *(required)* | Provider API origin ending in `/v1` or `/v1beta` |
| `KREWOS_LLM_API_KEY` | *(required)* | Provider API key (server-side only) |
| `KREWOS_LLM_MODEL` | `gpt-6-luna` | Model identifier for turns |
| `KREWOS_LLM_WIRE_API` | `chat_completions` | Wire protocol: `chat_completions`, `responses`, or `gemini` |
| `KREWOS_LLM_REASONING_EFFORT` | *(provider default)* | `none`, `low`, `medium`, `high`, or numeric budget on Gemini 2.5 |
| `KREWOS_DREAM_MODEL` | `KREWOS_LLM_MODEL` | Model override for memory consolidation |
| `KREWOS_DREAM_WIRE_API` | `KREWOS_LLM_WIRE_API` | Wire protocol override for memory consolidation |
| `KREWOS_DREAM_REASONING_EFFORT` | `KREWOS_LLM_REASONING_EFFORT` | Reasoning effort override for memory consolidation |
| `KREWOS_DATA_DIR` | `/var/lib/krewos` | Path for SQLite DB, attachments, `MEMORY.md`, and TLS certs |
| `LEPTOS_SITE_ADDR` | `127.0.0.1:3000` | Internal HTTP bind address |
| `KREWOS_CONTAINER_MODE` | `1` | Supervise in-container `nginx` and browser stack |
| `KREWOS_BROWSER_ENABLED` | `1` | Enable Chromium + live browser stream + `@playwright/mcp` (`0` to disable) |
| `KREWOS_BROWSER_MAX_INSTANCES` | `4` | Max warm per-agent Chromium processes |
| `KREWOS_SHELL_EXEC` | `1` | Enable sandboxed `shell_exec` and PTY terminals (`0` or `1`) |
| `KREWOS_LSP_ENABLED` | `1` | Enable sandboxed LSP diagnostics and `lsp` tool (`0` to disable) |
| `KREWOS_SHELL_EXEC_WORKSPACE` | `/workspace` | Root directory for per-agent workspaces |
| `KREWOS_SHELL_EXEC_TIMEOUT_SECS` | `600` | Per-command timeout in seconds (`1..=3600`) |
| `KREWOS_SHELL_EXEC_OUTPUT_MAX_CHARS` | `16000` | Max chars kept per stream (`stdout`/`stderr`) (`256..=200000`) |
| `KREWOS_SHELL_EXEC_NPROC_MAX` | `2048` | `RLIMIT_NPROC` per agent sandbox UID (`1..=65536`) |
| `KREWOS_SHELL_EXEC_UID` / `_GID` | `20001` / `10002` | Base agent sandbox UID and shared workspace/browser GID |
| `KREWOS_MCP_UID` / `_GID` | `10001` / `10001` | UID/GID for `stdio` MCP child processes |
| `KREWOS_BREW_UID` / `_GID` | `10003` / `10003` | Owner UID/GID for `/home/linuxbrew` |
| `HOMEBREW_NO_AUTO_UPDATE` | `1` | Skip Homebrew index auto-update (`0` to enable) |
| `KREWOS_AGENT_TOOL_LOOP_MAX` | `50` | Max LLM↔tool round-trips per wake (`1..=500`) |
| `KREWOS_AGENT_TOOL_TIME_BUDGET_SECS` | `600` | Wall-clock tool budget per turn (`30..=3600`) |
| `KREWOS_TURN_TOOL_CALLS_MAX` | `200` | Max tool calls per turn (`1..=5000`) |
| `KREWOS_GROUP_WAKES_PER_MEMBER_MAX` | `10` | Max group wakes per circle member per turn (`1..=100`) |
| `KREWOS_PEER_PM_MAX_HOP_DEPTH` | `5` | Max priority `send_to_agent` hop depth (`0..=16`) |
| `KREWOS_GROUP_QUEUE_MAX` | `64` | Max queued turns per circle (`1..=1000`) |
| `KREWOS_MAX_CONCURRENT_TURNS` | `8` | Max concurrent turns (`1..=256`) |
| `KREWOS_MAX_CONCURRENT_TOOL_CALLS` | `8` | Max concurrent tool executions (`1..=256`) |
| `KREWOS_MCP_CONNECT_TIMEOUT_SECS` | `60` | MCP startup handshake timeout (seconds) |
| `KREWOS_MCP_CALL_TIMEOUT_SECS` | `120` | MCP `tools/call` timeout (seconds) |
| `KREWOS_MCP_TOOL_RESULT_MAX_CHARS` | `48000` | Max chars per MCP tool result (`256..=100000`) |
| `KREWOS_DEBUG` | off | `1` / `true` for structured debug logs (`RUST_LOG` overrides) |

</details>

## License

MIT — see [LICENSE](LICENSE) and [NOTICE](NOTICE).
