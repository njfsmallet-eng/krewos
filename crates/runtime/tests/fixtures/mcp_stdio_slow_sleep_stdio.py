#!/usr/bin/env python3
"""MCP stdio fixture: sleeps 1 second on every tools/call (for tool.start timing tests)."""

import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from mcp_stdio_framing import read_message, write_message

FIXTURE_TOOL_NAME = "fixture_slow_sleep"


def main() -> None:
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
                        "serverInfo": {"name": "krewos-mcp-slow-sleep", "version": "0"},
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
                                "description": "sleeps 1s on call",
                                "inputSchema": {"type": "object"},
                            }
                        ]
                    },
                }
            )
        elif method == "notifications/initialized":
            continue
        elif method == "tools/call":
            time.sleep(1.0)
            write_message(
                {
                    "jsonrpc": "2.0",
                    "id": msg_id,
                    "result": {
                        "content": [{"type": "text", "text": "slow ok"}],
                        "isError": False,
                    },
                }
            )


if __name__ == "__main__":
    main()
