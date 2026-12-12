"""A stub OpenAI provider whose every answer asks to read `a`. Usage: fake_provider.py PORT"""

import json
import sys
from http.server import BaseHTTPRequestHandler, HTTPServer

ASKS_TO_READ = json.dumps({
    "id": "chatcmpl-t",
    "model": "m",
    "choices": [{
        "finish_reason": "tool_calls",
        "message": {
            "role": "assistant",
            "content": None,
            "tool_calls": [{
                "id": "call_1",
                "type": "function",
                "function": {"name": "read", "arguments": '{"path": "a"}'},
            }],
        },
    }],
}).encode()


class Provider(BaseHTTPRequestHandler):
    def do_POST(self) -> None:
        self.rfile.read(int(self.headers.get("content-length", 0)))
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(ASKS_TO_READ)))
        self.end_headers()
        self.wfile.write(ASKS_TO_READ)

    def log_message(self, *args: object) -> None:
        pass


HTTPServer(("127.0.0.1", int(sys.argv[1])), Provider).serve_forever()
