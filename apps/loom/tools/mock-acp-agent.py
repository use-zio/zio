#!/usr/bin/env python3
"""Mock ACP agent for loom adapter smoke tests.

Content-Length framed JSON-RPC 2.0 over stdio, the ACP wire: answers
`initialize`, `session/new`, and `session/prompt` — the prompt reply
streams one agent_message_chunk notification, then the response. Byte
for byte the framing loom's sidecar transport parses.
"""
import json
import sys


def read_frame():
    headers = {}
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        line = line.strip()
        if not line:
            break
        key, _, value = line.partition(b":")
        headers[key.strip().lower()] = value.strip()
    length = int(headers.get(b"content-length", b"0"))
    body = sys.stdin.buffer.read(length) if length else b"{}"
    return json.loads(body)


def write_frame(obj):
    body = json.dumps(obj).encode()
    sys.stdout.buffer.write(b"Content-Length: " + str(len(body)).encode()
                            + b"\r\n\r\n" + body)
    sys.stdout.buffer.flush()


def main():
    while True:
        request = read_frame()
        if request is None:
            break
        method = request.get("method")
        rid = request.get("id")
        if method == "initialize":
            write_frame({"jsonrpc": "2.0", "id": rid, "result": {
                "protocolVersion": 1, "agentCapabilities": {}}})
        elif method == "session/new":
            write_frame({"jsonrpc": "2.0", "id": rid,
                         "result": {"sessionId": "acp-mock-1"}})
        elif method == "session/prompt":
            text = ""
            for block in request.get("params", {}).get("prompt", []):
                if block.get("type") == "text":
                    text = block.get("text", "")
            write_frame({"jsonrpc": "2.0", "method": "session/update",
                         "params": {"sessionId": "acp-mock-1", "update": {
                             "sessionUpdate": "agent_message_chunk",
                             "content": {"type": "text",
                                         "text": f"acp mock says: {text}"}}}})
            write_frame({"jsonrpc": "2.0", "id": rid,
                         "result": {"stopReason": "end_turn"}})
        else:
            write_frame({"jsonrpc": "2.0", "id": rid,
                         "error": {"code": -32601, "message": "unknown method"}})


main()
