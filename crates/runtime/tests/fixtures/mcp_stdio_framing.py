"""Shared MCP stdio framing helpers for Python fixtures (MCP SDK newline-delimited JSON)."""

import json
import sys


def read_message() -> dict:
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            raise EOFError("stdin closed")
        text = line.decode("utf-8", errors="replace").strip()
        if not text:
            continue
        if text.startswith("{"):
            return json.loads(text)
        headers: dict[str, str] = {}
        if ":" in text:
            key, value = text.split(":", 1)
            headers[key.strip().lower()] = value.strip()
        while True:
            line = sys.stdin.buffer.readline()
            if not line:
                raise EOFError("stdin closed")
            if line in (b"\r\n", b"\n"):
                break
            header = line.decode("utf-8", errors="replace").strip()
            if ":" in header:
                key, value = header.split(":", 1)
                headers[key.strip().lower()] = value.strip()
        length = int(headers.get("content-length", "0"))
        body = sys.stdin.buffer.read(length)
        return json.loads(body.decode("utf-8"))


def write_message(payload: dict) -> None:
    data = json.dumps(payload, separators=(",", ":"))
    sys.stdout.buffer.write(data.encode("utf-8") + b"\n")
    sys.stdout.buffer.flush()
