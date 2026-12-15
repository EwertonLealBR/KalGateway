#!/usr/bin/env python3
"""The stand-in upstream every gateway in the benchmark calls.

It answers one OpenAI-compatible chat completion as fast as it can, with a
fixed body, and records nothing: the benchmark measures the gateways, not
this process. Standard library only.
"""

import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

ANSWER = json.dumps(
    {
        "id": "chatcmpl-bench",
        "object": "chat.completion",
        "model": "bench-model",
        "choices": [
            {
                "index": 0,
                "message": {"role": "assistant", "content": "ok"},
                "finish_reason": "stop",
            }
        ],
        "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15},
    }
).encode()

NOT_FOUND = b'{"error": "not found"}'
HEALTH = b'{"ok": true}'

# The payload pass that asks for a large answer: a prompt carrying this marker
# is answered with a body of LARGE_RESPONSE_BYTES instead of the fixed one.
LARGE_RESPONSE_MARKER = "bench-large-response"
LARGE_RESPONSE_BYTES = 256 * 1024


def large_answer():
    """The fixed completion with its content padded to the size the pass claims."""
    body = json.loads(ANSWER)
    body["choices"][0]["message"]["content"] = "x" * LARGE_RESPONSE_BYTES
    return json.dumps(body).encode()


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    # Headers and body leave in two writes. With Nagle on, the second waits for
    # the peer's delayed acknowledgement, which costs about 40 ms per call and
    # would swamp the gateways this upstream exists to measure.
    disable_nagle_algorithm = True

    def log_message(self, *args):
        pass

    def respond(self, status, raw):
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def do_GET(self):
        if self.path == "/health":
            self.respond(200, HEALTH)
        else:
            self.respond(404, NOT_FOUND)

    def do_POST(self):
        # The body has to be read even when it is not used, or the connection
        # cannot be reused for the next request.
        length = int(self.headers.get("Content-Length") or 0)
        body = self.rfile.read(length) if length else b""
        if self.path == "/v1/chat/completions":
            if LARGE_RESPONSE_MARKER.encode() in body:
                self.respond(200, large_answer())
            else:
                self.respond(200, ANSWER)
        else:
            self.respond(404, NOT_FOUND)


class Server(ThreadingHTTPServer):
    # A burst of client connections must not be refused by the listen backlog.
    # The sweep opens 256 at once, over eight client processes; a shorter queue
    # resets connections and the ceiling it measures stops being the upstream's.
    request_queue_size = 1024
    daemon_threads = True


if __name__ == "__main__":
    Server(("0.0.0.0", 8000), Handler).serve_forever()
