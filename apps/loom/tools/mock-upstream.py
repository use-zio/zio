#!/usr/bin/env python3
"""A scripted OpenAI-compatible upstream for offline loom development.

Answers POST requests in the chat-completions shape. The reply depends
on the prompt: a candidate request (loom's canonical agent prompt asks
for a Zio program) gets a JSON {"source": ...} reply; anything else
gets a plain sentence — which exercises both branches of the
reply→source contract. Usage: mock-upstream.py [port]
"""
import json
import sys
from http.server import BaseHTTPRequestHandler, HTTPServer


class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        length = int(self.headers.get("Content-Length", 0))
        body = json.loads(self.rfile.read(length) or b"{}")
        prompt = ""
        for message in body.get("messages", []):
            if message.get("role") == "user":
                prompt = str(message.get("content", ""))
        if "Write a Zio program" in prompt:
            content = '{"source": "(println 42)"}'
        else:
            content = "hello from the loom mock upstream"
        reply = {
            "choices": [
                {
                    "finish_reason": "stop",
                    "message": {"role": "assistant", "content": content},
                }
            ],
            "usage": {"prompt_tokens": 3, "completion_tokens": 5,
                      "cost_micros": 7},
        }
        payload = json.dumps(reply).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def log_message(self, fmt, *args):
        sys.stderr.write("mock-upstream: " + fmt % args + "\n")


if __name__ == "__main__":
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 8099
    HTTPServer(("127.0.0.1", port), Handler).serve_forever()
