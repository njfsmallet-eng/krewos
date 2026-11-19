#!/usr/bin/env python3
"""MCP stdio fixture: `read_page` returns a title or long body."""

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from mcp_stdio_framing import read_message, write_message

TOOL_NAME = "read_page"


def page_body(url: str) -> str:
    if url.endswith("long"):
        return "L" * 60_000
    if url.endswith("short"):
        return "S" * 4000
    return f"Title for {url}"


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
                        "serverInfo": {"name": "mcp-read-page-fixture", "version": "0"},
                    },
                }
            )
        elif method == "notifications/initialized":
            continue
        elif method == "tools/list":
            write_message(
                {
                    "jsonrpc": "2.0",
                    "id": msg_id,
                    "result": {
                        "tools": [
                            {
                                "name": TOOL_NAME,
                                "description": "Read a public page",
                                "inputSchema": {
                                    "type": "object",
                                    "properties": {"url": {"type": "string"}},
                                },
                            }
                        ]
                    },
                }
            )
        elif method == "tools/call":
            params = msg.get("params") or {}
            url = (params.get("arguments") or {}).get("url", "https://example.test/")
            text = page_body(str(url))
            write_message(
                {
                    "jsonrpc": "2.0",
                    "id": msg_id,
                    "result": {
                        "content": [{"type": "text", "text": text}],
                        "isError": False,
                    },
                }
            )


if __name__ == "__main__":
    main()
