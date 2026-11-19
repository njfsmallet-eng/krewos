#!/usr/bin/env python3
"""MCP stdio fixture: only the first tools/call (global counter file) exits; later calls succeed.

Argv:
  <counter_file> — incremented on each tools/call; exit when the value before increment is 0.
  [<restart_log>] — if set, append one line on each process start (for tests).
"""

from __future__ import annotations

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from mcp_stdio_framing import read_message, write_message

FIXTURE_TOOL_NAME = "fixture_echo"


def note_spawn(restart_log: Path | None) -> None:
    if restart_log is None:
        return
    restart_log.parent.mkdir(parents=True, exist_ok=True)
    with restart_log.open("a", encoding="utf-8") as handle:
        handle.write("spawn\n")


def call_index(counter_file: Path) -> int:
    index = 0
    if counter_file.exists():
        index = int(counter_file.read_text(encoding="utf-8").strip() or "0")
    counter_file.write_text(str(index + 1), encoding="utf-8")
    return index


def main() -> None:
    if len(sys.argv) < 2:
        sys.exit(2)
    counter_file = Path(sys.argv[1])
    restart_log = Path(sys.argv[2]) if len(sys.argv) > 2 else None
    note_spawn(restart_log)

    while True:
        try:
            msg = read_message()
        except EOFError:
            return
        method = msg.get("method")
        msg_id = msg.get("id")
        if method == "initialize":
            write_message(
                {
                    "jsonrpc": "2.0",
                    "id": msg_id,
                    "result": {
                        "protocolVersion": "2024-11-05",
                        "capabilities": {},
                        "serverInfo": {"name": "krewos-mcp-die-first-call", "version": "0"},
                    },
                }
            )
        elif method == "tools/list":
            write_message(
                {
                    "jsonrpc": "2.0",
                    "id": msg_id,
                    "result": {
                        "tools": [
                            {
                                "name": FIXTURE_TOOL_NAME,
                                "description": "dies on first global call only",
                                "inputSchema": {"type": "object"},
                            }
                        ]
                    },
                }
            )
        elif method == "notifications/initialized":
            continue
        elif method == "tools/call":
            if call_index(counter_file) == 0:
                sys.exit(3)
            write_message(
                {
                    "jsonrpc": "2.0",
                    "id": msg_id,
                    "result": {
                        "content": [{"type": "text", "text": "ok"}],
                        "isError": False,
                    },
                }
            )


if __name__ == "__main__":
    main()
