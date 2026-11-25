<h1 align="center">KrewOS</h1>

<p align="center">
  Self-hosted, single-user multi-agent runtime packaged as a single hardened container image (<code>Axum</code> + <code>Leptos</code> SSR + <code>Three.js</code> 3D Observatory + <code>SQLite</code> + integrated TLS &amp; Chromium browser).
</p>

- **1:1 & circle orchestration** — Direct threads with individual agents, peer-to-peer agent messaging (`send_to_agent`), and multi-agent group conversations coordinated by the Circle Lead (`Helios`) with live user preemption.
- **Sandboxed execution & tools** — Per-agent isolated Linux UIDs (`20001+`) and workspaces, sandboxed `shell_exec`, persistent PTY terminals, scheduled routines, isolated headful Chromium profiles (`@playwright/mcp` + noVNC), and Model Context Protocol (`mcp.json`) servers.
- **Local persistence & secret vault** — Conversations, transactional SSE event outbox, tool audit logs, and background memory consolidation ("dream" jobs) are persisted in SQLite (`/var/lib/krewos`). Secrets live in an encrypted per-agent vault (`ChaCha20-Poly1305`), injected at execution time, and redacted from outputs.

Published on GitHub Container Registry as a multi-architecture image (`linux/amd64`, `linux/arm64`):

```text
ghcr.io/njfsmallet-eng/krewos:latest
```

---

## Prerequisites

- **Docker Engine** with **Docker Compose v2** (`docker compose`)
- Free host ports **`80`** and **`443`** (configurable in `compose.yaml`)
- An API key for an OpenAI-compatible or Google Gemini LLM provider (BYOK)

---

## Installation

### 1. Create a deployment directory

```bash
mkdir krewos && cd krewos
```

### 2. Generate your password hash

KrewOS requires an Argon2id password hash at startup. Generate one directly from the container image:

```bash
docker run --rm -it ghcr.io/njfsmallet-eng/krewos:latest /usr/local/bin/krewos --hash-password
```

Copy the resulting `$argon2id$...` line. When pasting it into `.env`, wrap it in **single quotes** (`'...'`) so `$` characters are not expanded.

### 3. Create `.env`

Create a `.env` file in your `krewos` directory:

```dotenv
# --- 1. Authentication (required) --------------------------------------------
# KREWOS_AUTH_USERNAME=owner
KREWOS_AUTH_PASSWORD_HASH='$argon2id$...'
# Exact browser origin; drives the auto-generated TLS certificate SAN:
KREWOS_AUTH_ORIGIN=https://krewos.localhost

# --- 2. LLM Provider — BYOK (required for turns) -----------------------------
# Base URL ending in `/v1` or `/v1beta`, no trailing slash:
# - OpenAI:     https://api.openai.com/v1
# - OpenRouter: https://openrouter.ai/api/v1
# - Gemini:     https://generativelanguage.googleapis.com/v1beta  (set KREWOS_LLM_WIRE_API=gemini)
KREWOS_LLM_BASE_URL=https://api.openai.com/v1
KREWOS_LLM_API_KEY=your-api-key
# KREWOS_LLM_MODEL=gpt-6-luna
# Wire protocol: chat_completions (default) | responses | gemini
# KREWOS_LLM_WIRE_API=chat_completions
# KREWOS_LLM_REASONING_EFFORT=

# --- 3. Optional MCP Credentials ---------------------------------------------
# Enables the built-in `brave_search` MCP server when set (skipped if unset):
# BRAVE_API_KEY=

# --- 4. Optional Container Resource Limits & Sandbox -------------------------
# KREWOS_MEM_LIMIT=8g
# KREWOS_CPUS=4.0
# Comma-separated whitelist of third-party Homebrew taps (`owner/repo`):
# KREWOS_BREW_ALLOWED_TAPS=hashicorp/tap
```

### 4. Create `compose.yaml`

Create a `compose.yaml` file in the same directory (you may replace `:latest` with a specific release tag such as `:v0.1.0`):

```yaml
services:
  krewos:
    image: ghcr.io/njfsmallet-eng/krewos:latest
    init: false # tini is the image entrypoint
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

    # Unprivileged nginx (10004:10004) listens on 8080 (HTTP -> HTTPS + /ca.crt) and 8443 (TLS).
    ports:
      - "80:8080"
      - "443:8443"

    # --- Hardening ---------------------------------------------------------------
    # The runtime starts as root inside the container with only the capabilities needed
    # to drop system services (mcp, browser, linuxbrew, nginx) and agent commands (20001+)
    # to their isolated UIDs/GIDs and terminate their process groups.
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
      # `exec` is required for `bunx --bun` shims and Rust proc-macros/tests in /tmp.
      - /tmp:rw,exec,nosuid,nodev,size=2g,mode=1777
    pids_limit: 2048
    mem_limit: ${KREWOS_MEM_LIMIT:-8g}
    cpus: ${KREWOS_CPUS:-4.0}
    ulimits:
      nofile:
        soft: 65536
        hard: 65536

    volumes:
      - krewos-data:/var/lib/krewos # SQLite, MEMORY.md, auto-generated TLS certs
      - krewos-mcp-cache:/var/cache/krewos-mcp # Isolated uv / bun caches
      - krewos-workspace:/workspace # Per-agent isolated workspaces
      - krewos-linuxbrew:/home/linuxbrew # Homebrew prefix + installed formulae
      - krewos-browser-profile:/var/lib/krewos-browser # Per-agent Chromium profiles + VNC socket
      # Optional: uncomment to override the built-in /app/mcp.json
      # - ./mcp.json:/app/mcp.json:ro

volumes:
  krewos-data:
  krewos-mcp-cache:
  krewos-workspace:
  krewos-linuxbrew:
  krewos-browser-profile:
```

### 5. Start KrewOS & verify

```bash
docker compose up -d
curl -s http://127.0.0.1/ca.crt -o ca.crt
curl -s --cacert ca.crt https://krewos.localhost/api/health
```

Open **`https://krewos.localhost`** in your browser and sign in with your username (default `owner`) and the password you hashed in Step 2.

---

## Customizing MCP Servers (`mcp.json`, Optional)

The container image already bundles a default `/app/mcp.json` that configures:
- **`browser`** — the integrated headful Chromium server (`http://127.0.0.1:8931/mcp`), enabled automatically.
- **`brave_search`** — enabled automatically when `BRAVE_API_KEY` is set in `.env`, and cleanly skipped when unset.

To add or customize MCP servers (`stdio` or `streamable-http`; `${env:VAR}` references are resolved from `.env`):

1. Create a local `mcp.json` in your `krewos` directory (include the `browser` entry below if you want to keep the integrated browser tools):

   ```json
   {
     "mcpServers": {
       "browser": {
         "type": "streamable-http",
         "url": "http://127.0.0.1:8931/mcp",
         "tools": [
           "browser_navigate",
           "browser_navigate_back",
           "browser_snapshot",
           "browser_take_screenshot",
           "browser_console_messages",
           "browser_click",
           "browser_type",
           "browser_fill_form",
           "browser_select_option",
           "browser_hover",
           "browser_press_key",
           "browser_handle_dialog",
           "browser_file_upload",
           "browser_wait_for"
         ]
       },
       "example_server": {
         "command": "uvx",
         "args": ["my-mcp-server"],
         "env": {
           "MY_API_KEY": "${env:MY_API_KEY}"
         }
       }
     }
   }
   ```

2. Uncomment `- ./mcp.json:/app/mcp.json:ro` in `compose.yaml`.
3. Recreate the container:

   ```bash
   docker compose up -d
   ```

---

## Updating & Maintenance

```bash
# Pull the latest image and recreate the container (data volumes are preserved)
docker compose pull && docker compose up -d

# Stream runtime logs
docker compose logs -f krewos

# Stop KrewOS without deleting data
docker compose down

# Stop and permanently delete all persistent volumes (database, workspaces, browser profiles, caches)
docker compose down -v
```

---

<details>
<summary><strong>Advanced Configuration Reference (<code>.env</code>)</strong></summary>

All variables below are optional and have production-ready defaults:

| Variable | Default | Description |
|---|---|---|
| `KREWOS_AUTH_USERNAME` | `owner` | Single-user sign-in username (`1..=128` bytes) |
| `KREWOS_AUTH_PASSWORD_HASH` | *(required)* | Single-quoted Argon2id PHC password hash |
| `KREWOS_AUTH_ORIGIN` | `https://krewos.localhost` | Exact browser origin (`https://...`); drives auto-TLS SAN (supports DNS names and IP addresses) |
| `KREWOS_VAULT_KEY` | *(derived)* | Optional master passphrase (`≥ 16` chars) for Agent Vault (`ChaCha20-Poly1305`); derived via HKDF from auth settings when unset |
| `KREWOS_LLM_BASE_URL` | *(required for turns)* | Provider API origin ending in `/v1` or `/v1beta` (no trailing slash) |
| `KREWOS_LLM_API_KEY` | *(required for turns)* | Provider API key (server-side only; never exposed to UI/SSE/agents) |
| `KREWOS_LLM_MODEL` | `gpt-6-luna` | Chat completion model identifier |
| `KREWOS_LLM_WIRE_API` | `chat_completions` | Wire protocol: `chat_completions`, `responses`, or `gemini` |
| `KREWOS_LLM_REASONING_EFFORT` | *(provider default)* | Optional reasoning effort (`none`, `low`, `medium`, `high`, or numeric token budget on Gemini 2.5) |
| `KREWOS_DREAM_MODEL` | `KREWOS_LLM_MODEL` | Optional model override for background memory dream consolidation |
| `KREWOS_DREAM_WIRE_API` | `KREWOS_LLM_WIRE_API` | Optional wire protocol override for memory dreams |
| `KREWOS_DREAM_REASONING_EFFORT` | `KREWOS_LLM_REASONING_EFFORT` | Optional reasoning effort override for memory dreams |
| `KREWOS_DATA_DIR` | `/var/lib/krewos` | Directory for `krewos.sqlite`, `attachments/`, `agents/<id>/MEMORY.md`, and `tls/` |
| `LEPTOS_SITE_ADDR` | `127.0.0.1:3000` | Internal HTTP bind address for `krewos` |
| `KREWOS_CONTAINER_MODE` | `1` | Supervise in-container `nginx` (`10004`) and browser stack (`10002`) |
| `KREWOS_BROWSER_ENABLED` | `1` | Start `Xtigervnc`, `openbox`, and `@playwright/mcp` (`0` for headless) |
| `KREWOS_BROWSER_MAX_INSTANCES` | `4` | Max warm per-agent Chromium processes in the LRU pool |
| `KREWOS_SHELL_EXEC` | `1` | Enable sandboxed `shell_exec` and PTY `terminal` (`0` or `1`) |
| `KREWOS_LSP_ENABLED` | `1` | Enable zero-conf sandboxed LSP diagnostics and `lsp` workspace tool (`0` to disable) |
| `KREWOS_SHELL_EXEC_WORKSPACE` | `/workspace` | Root directory for per-agent workspaces (`<workspace>/<agent_id>`) |
| `KREWOS_SHELL_EXEC_TIMEOUT_SECS` | `600` | Per-command `shell_exec` wall-clock timeout in seconds (`1..=3600`) |
| `KREWOS_SHELL_EXEC_OUTPUT_MAX_CHARS` | `16000` | Max characters per stream (`stdout` and `stderr` separately, keeping head and tail) per `shell_exec` call (`256..=200000`) |
| `KREWOS_SHELL_EXEC_NPROC_MAX` | `2048` | `RLIMIT_NPROC` per agent sandbox UID (`1..=65536`) |
| `KREWOS_SHELL_EXEC_UID` / `_GID` | `20001` / `10002` | Base agent sandbox UID and shared browser/workspace GID |
| `KREWOS_MCP_UID` / `_GID` | `10001` / `10001` | Isolated UID/GID for `stdio` MCP child processes |
| `KREWOS_BREW_UID` / `_GID` | `10003` / `10003` | Dedicated owner UID/GID for `/home/linuxbrew` |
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
| `KREWOS_DEBUG` | off | Set to `1` / `true` for structured turn/wake/tool/dream logs (`RUST_LOG` overrides) |

</details>

---

## License

Licensed under the MIT License. The full license text and third-party attributions are bundled inside the container image at `/usr/share/doc/krewos/` (`LICENSE` and `NOTICE`).
