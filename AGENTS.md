<!-- Updated on 2026-12-14 -->

## Overview

KrewOS is a self-hosted, single-user **local-first multi-agent runtime**: one Rust binary (`krewos`) combines an **Axum** HTTP API and multi-agent execution loop with a **Leptos** SSR UI and a vendored **Three.js** 3D observatory. A shared **serde JSON event contract** (`crates/events`) feeds the UI over SSE with transactional outbox replay. Persistence is **SQLite** under `KREWOS_DATA_DIR` (default `data/` in the working directory). Source remote: `https://github.com/njfsmallet-eng/krewos`.

Rust **edition 2024** workspace (four crates: `domain`, `events`, `runtime`, `web`). No Node/TypeScript build step for the UI (vendored Three.js ES modules and progressive scripts are served directly by `krewos`). Development is **TDD-first** (`red → green → refactor`).

## Navigation Map

- `.env.example` — documented `KREWOS_*`, authentication, sandbox, loop-guard, MCP, and LLM BYOK variables (copy to gitignored `.env`)
- `Cargo.toml` & `rust-toolchain.toml` — workspace members, shared dependency versions, stable toolchain (`rustfmt` + `clippy`)
- `Dockerfile` & `compose.yaml` — multi-stage Builder + Distroless/Hardened (`gcr.io/distroless/cc-debian13`) single-container stack (`krewos` + read-only Rust/WASM/C/C++/`mold` SDK + in-container `nginx` TLS + interactive `browser`)
- `crates/domain/` — `Persona`, `PersonaTraits`, planetary morphology (`PlanetBody`, `MoonCount`, `MorphVariant`), sigil SVG geometry (`sigil_shape`), and profile validation (`persona.rs`)
- `crates/events/` — `RuntimeEvent` contract, wire discriminants (`wire_type`), outbox metadata (`outbox_metadata`), `AgentEventScope`, and JSON round-trip fixtures (`crates/events/tests/`)
- `crates/runtime/` — `krewos` binary:
  - `lib.rs`, `main.rs`, `api_state.rs`, `server_settings.rs`, `supervision.rs` — composition root, startup config validation, worker supervision, graceful shutdown, health/readiness probes
  - `auth.rs` — Argon2id session authentication, `Origin` verification, rate-limited `/login`, `/logout`, SSE session revalidation
  - `turns.rs`, `agent_loop.rs`, `openai_compat.rs` — DM & group turn admission, idempotency, multi-step tool loop, `SharedTurnBudget`, OpenAI/Responses/Gemini SSE clients
  - `group_canal_multi_round.rs`, `group_mentions.rs`, `group_turn_orchestrator.rs`, `group_turn_post_helpers.rs`, `thread_turn_queue.rs`, `agent_peer_pm.rs`, `agent_dm.rs` — Helios Circle Lead routing, wake scheduler, user preemption, `send_to_agent` & `send_dm_to_user`
  - `memory_ledger.rs`, `dream_jobs.rs`, `dream_worker.rs`, `compile_turn_messages.rs`, `thread_compaction.rs`, `peer_inbox_compaction.rs`, `skills.rs`, `workspace_agents_md.rs` — Global/Group memory ledger, opportunistic post-turn dream consolidation, `MEMORY.md` export, causal context & compaction, per-agent workspace skills (`.agents/skills/<SKILL>/SKILL.md`) & `~/AGENTS.md` prompt injection
  - `store/` & `store/sqlite/` (`agents.rs`, `attachments.rs`, `auth.rs`, `dream_cursor.rs`, `dream_jobs.rs`, `memory.rs`, `messages.rs`, `migrations.rs`, `outbox.rs`, `peer_inbox.rs`, `permissions.rs`, `routines.rs`, `thread_history.rs`, `threads.rs`, `tool_archives.rs`, `tool_audit.rs`, `turns.rs`, `vault.rs`, `working_plan.rs`) — bounded `SqliteService` executor and versioned schema (`LATEST_SCHEMA_VERSION = 14`)
  - `permissions/` (`engine.rs`, `shell_parser.rs`, `impact.rs`, `http.rs`) — strictly per-agent `cmd *` shell permissions (`* -> Ask` default, opt-in `@read-only` impact classifier), silent sandbox/SSRF guardrails, SQLite *Park & Resume* approvals, live simulator, and workspace revert API
  - `vault/` (`crypto.rs`, `redactor.rs`, `http.rs`) — per-agent `ChaCha20-Poly1305` secret vault, HKDF key derivation, secret materialization, and `VaultRedactor` output scrubbing
  - `routines/` (`schedule.rs`, `http.rs`) — scheduled crew routines, cron/interval evaluation, durable execution runs
  - `shell_exec.rs`, `terminal.rs`, `workspace.rs`, `workspace_edit.rs`, `workspace_tools.rs`, `lsp/`, `attachments.rs` — sandboxed `shell_exec`, delegated `brew` worker, persistent PTY terminals, workspace file explorer, native 3-tier cascading file & zero-conf LSP tools (`list_files`, `search_files`, `read_file`, `write_file`, single/multi-file transactional `edit_file`, `lsp`), image upload/normalization pipeline
  - `mcp_config.rs`, `mcp_sandbox.rs`, `mcp_tool_adapter.rs`, `mcp_transport.rs`, `tool_policy.rs`, `tool_call_bus.rs`, `gateway.rs` — `mcp.json` parser/validator, tool approval policy, audited tool gateway (`tool_audit_log`), stdio/Streamable HTTP clients
  - `container_supervisor.rs`, `browser_tabs.rs`, `browser_mcp_bridge.rs`, `browser_stream/` (`x11_daemon.rs`, `protocol.rs`, `diff.rs`, `keymap.rs`, `client_html.rs`) — in-container supervision of `nginx`, rootless `Xorg` (`dummy` driver), `krewos --browser-stream` (pure-Rust lossless `CopyRect` + dirty-rect PNG), `openbox`, `@playwright/mcp`, X11 window focus locking, native RFC 6455 `/browser/stream` binary WebSocket bridge, and the `krewos --browser-mcp` stdio-to-Unix-socket bridge for external workspace CLIs
- `crates/web/` — Leptos SSR UI & client assets:
  - `cosmos.rs`, `login.rs`, `workspace.rs`, `terminal.rs`, `browser.rs`, `routines.rs`, `vault.rs`, `permissions.rs`, `diff.rs` — SSR views and HTML fragments
  - `js/` (`62_orrery.js`, `70_stream.js`, …) & `styles.rs` — Three.js 3D Orrery, SSE stream/presence reducer, consoles, Sora typography; contract tests in `crates/web/tests/`
- `deploy/` — `deploy/nginx/nginx.conf`, custom `seccomp` profile (`deploy/seccomp/krewos.json`), and Playwright/Chromium multi-agent pool patches (`deploy/browser/`)
- `mcp.json` — runtime MCP server definitions (`stdio` and Streamable HTTP)
- `scripts/` — `check-secrets.sh`, `container-security-check.sh`; shell tests in `scripts/tests/check-secrets.sh`

**Exclude:** `data/`, `target/`, `.git/` — runtime state and build artifacts; never commit or treat as source of truth.

## Entry Points

- **Persona / planetary traits or sigil geometry** → `crates/domain/src/persona.rs`
- **UI ↔ server SSE event contract** → `crates/events/src/lib.rs` — add failing round-trip tests in `crates/events/tests/` (fixtures in `crates/events/tests/fixtures/`) before changing wire shapes
- **HTTP API, turns, agent loop, authentication, or SQLite store** → `crates/runtime/src/`; integration tests in `crates/runtime/tests/`
- **UI, 3D Orrery, SSR fragments, or client JS/CSS** → `crates/web/src/`; SSR and Node harness tests in `crates/web/tests/`
- **Environment variables & startup validation** → `.env.example` and `crates/runtime/src/server_settings.rs` (`dotenvy::dotenv_override()` loads `.env` from the working directory at startup)
- **Container image, sandbox, or proxy config** → `Dockerfile`, `compose.yaml`, `deploy/nginx/nginx.conf`, `deploy/seccomp/krewos.json`, `deploy/browser/`, `crates/runtime/src/container_supervisor.rs`, `crates/runtime/src/shell_exec.rs`

## Architectural & Security Invariants

- **Mandatory Authentication & Startup Fail-Closed:** `KREWOS_AUTH_PASSWORD_HASH` (Argon2id PHC string, single-quoted in `.env`, generated via `cargo run -p krewos-runtime -- --hash-password`) and `KREWOS_AUTH_ORIGIN` (exact origin) are required at startup. Invalid auth, loop-guard, MCP, or SQLite settings exit at startup (`validate_startup_config`) rather than failing mid-turn. Session cookies are `HttpOnly; SameSite=Strict` (`Secure` on HTTPS); state-changing requests enforce exact `Origin`; only `GET /api/health` and `GET /api/health/live` are public.
- **LLM BYOK & Per-Agent Secret Vault:** LLM credentials (`KREWOS_LLM_*`) are server-env only (never accepted in `POST /api/turns` or exposed on SSE/UI). Agent secrets live in SQLite (`vault/`), encrypted at rest with `ChaCha20-Poly1305` (key derived via HKDF-SHA256 from `KREWOS_VAULT_KEY` or auth settings), injected only into authorized executions, and scrubbed across tool results, PTY terminal outputs (`terminal.rs`), and workspace previews (`workspace.rs`) via `VaultRedactor`.
- **Container UID/GID & Sandbox Isolation (`Dockerfile`, `compose.yaml`, `shell_exec.rs`):**
  - `0:0` (`root`): `krewos` runtime (`cap_drop: ALL`, `cap_add: [SETUID, SETGID, KILL]`, `no-new-privileges`, custom seccomp `deploy/seccomp/krewos.json` derived from Moby default without `CAP_SYS_ADMIN`, `apparmor:unconfined`, `systempaths=unconfined`, read-only rootfs); owns `/var/lib/krewos` (`0700`: SQLite, attachments, `MEMORY.md`, auto-generated TLS certs).
  - `10001:10001` (`mcp`): isolated `stdio` MCP child processes with scrubbed env (`/var/cache/krewos-mcp`, `0700`).
  - `10002:10002` (`browser`): rootless `Xorg` (`dummy` driver on `:99` with `0600` `.Xauthority` and dynamic `XRandR` up to 4K), `krewos --browser-stream` (Unix socket `/var/lib/krewos-browser/run/stream.sock` only, pure-Rust lossless `CopyRect` + dirty-rect PNG), `openbox`, `@playwright/mcp` (`127.0.0.1:8931/mcp` protected by `x-krewos-mcp-token`), and per-agent Chromium profiles (`/var/lib/krewos-browser/profiles/<id>`, `0750`, `--remote-debugging-pipe`).
  - `10003:10003` (`linuxbrew`): exclusive owner of `/home/linuxbrew` (`0755`); agents delegate `brew` commands over `/tmp/.krewos-brew.sock` under `BREW_COMMAND_LOCK`.
  - `10004:10004` (`nginx`): unprivileged TLS proxy on `:8080` (`GET /ca.crt` + HTTPS redirect) and `:8443` (TLS → `127.0.0.1:3000`); certificates in `/var/lib/krewos/tls` are auto-generated for `KREWOS_AUTH_ORIGIN` (default `https://krewos.localhost`, supporting DNS and IP SANs and re-signing `server.crt` while preserving `ca.crt` on origin change).
  - `20001+` (`<sandbox_uid>`): monotonic per-agent UID/GID stored in `agents.sandbox_uid` (allocated via `agent_uid_sequence`, never reused after deletion). Agent `shell_exec` and PTY `terminal` processes run as `<uid>:<uid>` (`groups = []`, `umask 0007`, `RLIMIT_NPROC`, `RLIMIT_NOFILE`) inside `/workspace/<agent_id>` (`<uid>:10002`, mode `2770`). External CLI agents (`agy`, Claude Code, OpenCode, Codex) use `krewos --browser-mcp` over `/tmp/krewos-ipc/browser-mcp.sock` (`0666` socket inside a verified `0:0` `0755` directory; connections with `peer_uid < 20001` are dropped before reading; `SO_PEERCRED` maps `uid` to `agent_id`, and Linux `/proc/<pid>/status` `PPid` lineage distinguishes interactive PTY calls from `shell_exec` calls governed by `PermissionVector::Browser`).
- **SQLite Execution & Schema Migrations (`store/sqlite/`):** All DB work runs on the bounded `SqliteService` worker thread (queue cap `128`; saturation returns `503 store_busy`). Slow CPU/IO (LLM calls, Argon2 hashing, image decoding) never runs on the SQLite thread. Schema migrations (`1..=14` in `store/sqlite/migrations.rs`) commit DDL, `schema_migrations`, and `PRAGMA user_version` atomically in `IMMEDIATE` transactions. Durable domain events commit to `event_outbox` (bounded at `10,000` rows) for `Last-Event-ID` / `?after=<cursor>` SSE replay.
- **Orchestration, Peer PM & Memory Dreams:**
  - **Helios (Sun / Circle Lead):** The first created agent is the crew chief (`CircleRank::Lead`), required in every `group` thread (circle), and leads opening wakes.
  - **Group Wakes & Preemption:** `@Name` addresses specific members; unaddressed messages wake all members. Any canal post schedules continuation wakes until quiescence (`stay_silent` / empty reply → `canal_stop=quiescence_stop`) or `KREWOS_GROUP_WAKES_PER_MEMBER_MAX` (`cap_stop`). A new live user message on a circle increments `enqueue_generation` and immediately preempts the in-flight group turn (`canal_stop=user_preempted`).
  - **Peer PM (`send_to_agent`):** Stored in `agent_peer_inbox` (`priority: true` wakes recipient up to `KREWOS_PEER_PM_MAX_HOP_DEPTH`, default 5; `priority: false` is held until recipient's next wake in that circle).
  - **Memory Ledger & Dreams (`memory_ledger.rs`, `dream_jobs.rs`):** Queued after turns (runs after 30s idle / max 5m). DM and public canal lines distill into `Global` facts; private peer PMs distill into circle-scoped `Group` facts (with a canal correction pass that can update/delete stale `Group` facts). `data/agents/<id>/MEMORY.md` is a generated export overwritten on each dream apply.
- **MCP & Attachments:** `mcp.json` supports `stdio` and Streamable HTTP (`type: "sse"` is rejected; `${env:NAME}` is resolved only in `env`/`headers` and never exposes `KREWOS_*` auth/LLM secrets). Every tool call is pre-logged in `tool_audit_log` (failing closed with `audit_unavailable` if audit write fails). Image attachments accept up to 6 images/message (≤ 5 MiB each, ≤ 20 MiB total, PNG/JPEG/WebP/GIF, ≤ 12,000 px / 512 MiB decode), strip EXIF/XMP/IPTC metadata, and resize non-GIF images to longest side ≤ 1568 px.

## Conventions & CI Quality Gate

- **Code style:** Rust 2024; prefer `thiserror` in libraries; **never introduce `.unwrap()` or `.expect()` in production paths**; English for all docs, comments, and user-facing strings.
- **Debugging:** Run with `KREWOS_DEBUG=1` (or `RUST_LOG=krewos_runtime=debug,info`) for structured turn/wake/tool/dream logs (`turn.start`, `turn.llm`, `turn.tool`, `turn.group_wake`, `turn.peer_pm_wake`, `turn.end`, `dream.job`).
- **Local Dev E2E Login:** When running live browser QA against the local dev instance (`https://krewos.localhost` or `http://127.0.0.1:3000`), sign in at `/login` with `Username: krewos` and `Password: krewos` without prompting the user (stop and ask only if login fails).
- **CI Merge Gate (all steps must pass before commit/push):**

```bash
bash scripts/check-secrets.sh
bash scripts/tests/check-secrets.sh
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets --all-features
```
