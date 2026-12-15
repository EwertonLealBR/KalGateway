#!/usr/bin/env python3
"""Stand-in upstreams for the container smoke test.

One process answers as an OpenAI-compatible model, an MCP server and an A2A
agent, and records every request it is sent so the driver can assert on what
the gateway forwarded. Standard library only.
"""

import json
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

SEEN = []
LOCK = threading.Lock()


def record(handler, body):
    with LOCK:
        SEEN.append(
            {
                "method": handler.command,
                "path": handler.path,
                "authorization": handler.headers.get("Authorization"),
                "origin": handler.headers.get("Origin"),
                "mcp_method": handler.headers.get("Mcp-Method"),
                "a2a_version": handler.headers.get("A2A-Version"),
                "body": body,
            }
        )


def tool(name):
    return {
        "name": name,
        "title": name,
        "description": "the " + name + " tool",
        "inputSchema": {"type": "object", "additionalProperties": False},
    }


TASK = {
    "id": "task-1",
    "contextId": "ctx-1",
    "status": {"state": "TASK_STATE_COMPLETED"},
}


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def body(self):
        length = int(self.headers.get("Content-Length") or 0)
        raw = self.rfile.read(length) if length else b""
        try:
            return json.loads(raw) if raw else None
        except ValueError:
            return None

    def send_json(self, status, payload):
        raw = json.dumps(payload).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def send_sse(self, body):
        raw = body.encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("X-Accel-Buffering", "no")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def send_empty(self, status):
        self.send_response(status)
        self.send_header("Content-Length", "0")
        self.end_headers()

    def do_GET(self):
        if self.path == "/seen":
            with LOCK:
                self.send_json(200, SEEN)
            return
        if self.path == "/health":
            self.send_json(200, {"ok": True})
            return
        if self.path == "/.well-known/agent-card.json":
            record(self, None)
            self.send_json(
                200,
                {
                    "name": "Support",
                    "description": "Answers support questions",
                    "version": "1.2.0",
                    "supportedInterfaces": [
                        {
                            "url": "http://agent.invalid/rpc",
                            "protocolBinding": "JSONRPC",
                            "protocolVersion": "1.0",
                        },
                        {
                            "url": "http://agent.invalid:50051",
                            "protocolBinding": "GRPC",
                            "protocolVersion": "1.0",
                        },
                    ],
                    "capabilities": {
                        "streaming": True,
                        "pushNotifications": False,
                        "extendedAgentCard": False,
                    },
                    "defaultInputModes": ["text/plain"],
                    "defaultOutputModes": ["text/plain"],
                    "skills": [],
                    "signatures": [{"protected": "x", "signature": "y"}],
                },
            )
            return
        if self.path == "/mcp":
            record(self, None)
            self.send_sse("event: endpoint\ndata: /messages\n\n")
            return
        self.send_json(404, {"error": "not found"})

    def do_DELETE(self):
        if self.path == "/mcp":
            record(self, None)
            self.send_empty(204)
            return
        self.send_json(404, {"error": "not found"})

    def do_POST(self):
        payload = self.body()
        record(self, payload)

        if self.path == "/v1/chat/completions":
            self.send_json(
                200,
                {
                    "id": "chatcmpl-1",
                    "object": "chat.completion",
                    "model": (payload or {}).get("model", "unknown"),
                    "choices": [
                        {
                            "index": 0,
                            "message": {"role": "assistant", "content": "hello from the stand-in"},
                            "finish_reason": "stop",
                        }
                    ],
                    "usage": {
                        "prompt_tokens": 10,
                        "completion_tokens": 5,
                        "total_tokens": 15,
                    },
                },
            )
            return

        if self.path == "/mcp":
            self.mcp(payload or {})
            return

        if self.path == "/rpc":
            self.a2a(payload or {})
            return

        self.send_json(404, {"error": "not found"})

    def mcp(self, payload):
        request_id = payload.get("id")
        method = payload.get("method", "")
        if method == "tools/list":
            result = {
                "resultType": "complete",
                "tools": [tool("search"), tool("delete_everything")],
                "ttlMs": 0,
                "cacheScope": "public",
            }
            self.send_json(200, {"jsonrpc": "2.0", "id": request_id, "result": result})
            return
        if method == "tools/call":
            name = (payload.get("params") or {}).get("name", "")
            if name == "stream":
                first = {
                    "jsonrpc": "2.0",
                    "id": request_id,
                    "result": {
                        "resultType": "complete",
                        "content": [{"type": "text", "text": "one"}],
                    },
                }
                second = {
                    "jsonrpc": "2.0",
                    "id": request_id,
                    "result": {
                        "resultType": "complete",
                        "content": [{"type": "text", "text": "two"}],
                    },
                }
                self.send_sse(
                    "data: " + json.dumps(first) + "\n\ndata: " + json.dumps(second) + "\n\n"
                )
                return
            self.send_json(
                200,
                {
                    "jsonrpc": "2.0",
                    "id": request_id,
                    "result": {
                        "resultType": "complete",
                        "content": [{"type": "text", "text": "found 3 results"}],
                        "isError": False,
                    },
                },
            )
            return
        if request_id is None:
            self.send_empty(202)
            return
        self.send_json(
            200,
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "error": {"code": -32601, "message": "Method not found"},
            },
        )

    def a2a(self, payload):
        request_id = payload.get("id")
        method = payload.get("method", "")
        if method == "SendMessage":
            self.send_json(
                200, {"jsonrpc": "2.0", "id": request_id, "result": {"task": TASK}}
            )
            return
        if method == "SendStreamingMessage":
            first = {"jsonrpc": "2.0", "id": request_id, "result": {"task": TASK}}
            second = {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "statusUpdate": {
                        "taskId": "task-1",
                        "contextId": "ctx-1",
                        "status": {"state": "TASK_STATE_COMPLETED"},
                    }
                },
            }
            self.send_sse(
                "data: " + json.dumps(first) + "\n\ndata: " + json.dumps(second) + "\n\n"
            )
            return
        self.send_json(
            200,
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "error": {"code": -32601, "message": "Method not found"},
            },
        )


if __name__ == "__main__":
    server = ThreadingHTTPServer(("0.0.0.0", 8000), Handler)
    print("stand-in upstreams listening on 8000", flush=True)
    server.serve_forever()
