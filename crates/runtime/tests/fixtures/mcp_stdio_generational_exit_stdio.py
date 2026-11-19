#!/usr/bin/env python3
"""MCP stdio fixture: exits on startup when generation counter >= fail_after (see argv).

Argv: <counter_file> [fail_after=1] [<restart_log>]
First process (generation 0) is a normal echo server that dies on tools/call.
Later generations exit immediately so restart handshake fails.
If restart_log is set, append one line on each process start (for tests).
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


def bump_generation(counter_file: Path) -> int:
    generation = 0
    if counter_file.exists():
        generation = int(counter_file.read_text(encoding="utf-8").strip() or "0")
    counter_file.write_text(str(generation + 1), encoding="utf-8")
    return generation


def main() -> None:
    if len(sys.argv) < 2:
        sys.exit(2)
    counter_file = Path(sys.argv[1])
    fail_after = int(sys.argv[2]) if len(sys.argv) > 2 else 1
    restart_log = Path(sys.argv[3]) if len(sys.argv) > 3 else None
    note_spawn(restart_log)
    generation = bump_generation(counter_file)
    if generation >= fail_after:
        sys.exit(1)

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
                        "serverInfo": {"name": "krewos-mcp-generational", "version": "0"},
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
                                "description": "dies on call",
                                "inputSchema": {"type": "object"},
                            }
                        ]
                    },
                }
            )
        elif method == "notifications/initialized":
            continue
        elif method == "tools/call":
            sys.exit(3)


if __name__ == "__main__":
    main()
