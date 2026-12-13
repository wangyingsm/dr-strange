"""End-to-end tests of `drsg.replay`: a real `drsg serve` relaying to a stub
provider, with a tool recorded and then replayed.

Requires the `drsg` binary, found as `test_client.py` finds it.
"""

from __future__ import annotations

import json
import pathlib
import subprocess
import tempfile
import threading
import time
import urllib.request
from http.server import BaseHTTPRequestHandler, HTTPServer

import pytest
from test_client import _find_binary, _free_port

from drsg.replay import Replay, ToolRefused

ASKS_TO_READ = {
    "id": "chatcmpl-t",
    "model": "m",
    "choices": [
        {
            "finish_reason": "tool_calls",
            "message": {
                "role": "assistant",
                "content": None,
                "tool_calls": [
                    {
                        "id": "call_1",
                        "type": "function",
                        "function": {"name": "read", "arguments": '{"path": "a"}'},
                    }
                ],
            },
        }
    ],
}


class _Provider(BaseHTTPRequestHandler):
    def do_POST(self) -> None:
        self.rfile.read(int(self.headers.get("content-length", 0)))
        body = json.dumps(ASKS_TO_READ).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args: object) -> None:
        pass


@pytest.fixture(scope="module")
def server():
    binary = _find_binary()
    if not binary:
        pytest.skip("drsg binary not found; run `cargo build -p drsg`")
    provider = HTTPServer(("127.0.0.1", 0), _Provider)
    threading.Thread(target=provider.serve_forever, daemon=True).start()
    tmp = pathlib.Path(tempfile.mkdtemp())
    config = tmp / "drsg.toml"
    config.write_text(f'[replay.upstream]\nopenai = "http://127.0.0.1:{provider.server_port}"\n')
    port = _free_port()
    proc = subprocess.Popen(
        [binary, "--config", str(config), "--db", str(tmp / "replay.drsg"), "serve", "--addr", f"127.0.0.1:{port}"],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    for _ in range(100):
        try:
            urllib.request.urlopen(f"http://127.0.0.1:{port}/health", timeout=0.2)
            break
        except OSError:
            time.sleep(0.05)
    else:
        proc.terminate()
        pytest.fail("server never started listening")
    yield f"http://127.0.0.1:{port}"
    proc.terminate()
    proc.wait(timeout=5)
    provider.shutdown()


def _ask(base_url: str) -> dict:
    body = json.dumps({"model": "m", "messages": [{"role": "user", "content": "read a"}]}).encode()
    req = urllib.request.Request(  # noqa: S310
        f"{base_url}/v1/chat/completions",
        data=body,
        headers={"content-type": "application/json", "authorization": "Bearer sk-test"},
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=10) as resp:  # noqa: S310
        return json.loads(resp.read())


def test_a_tool_is_recorded_then_replayed_without_running(server):
    replay = Replay(plane="sdk", base_url=server)
    ran = []

    def read_file(path: str) -> dict:
        ran.append(path)
        return {"path": path, "text": "A!"}

    read = replay.tool("fs", "read", read_file)
    assert read.__name__ == "read_file"

    with replay.run("reads-a"):
        _ask(replay.base_url("record", "openai"))
        assert read(path="a") == {"path": "a", "text": "A!"}
    assert ran == ["a"]

    _ask(replay.base_url("replay", "openai"))
    assert read(path="a") == {"path": "a", "text": "A!"}
    assert ran == ["a"], "a replay did not run the tool"

    _ask(replay.base_url("strict", "openai"))
    with pytest.raises(ToolRefused, match="does not run tools"):
        read(path="b")
    assert ran == ["a"]

    _ask(replay.base_url("replay", "openai"))
    assert read(path="b") == {"path": "b", "text": "A!"}, "a replay runs what it never recorded"
    assert ran == ["a", "b"]


def test_a_result_no_wrapper_saw_is_the_text_the_model_was_shown(server):
    replay = Replay(plane="sdk-derived", base_url=server)
    record = replay.base_url("record", "openai")
    _ask(record)
    told = {
        "model": "m",
        "messages": [
            {"role": "user", "content": "read a"},
            ASKS_TO_READ["choices"][0]["message"],
            {"role": "tool", "tool_call_id": "call_1", "content": "A, as shown"},
        ],
    }
    req = urllib.request.Request(  # noqa: S310
        f"{record}/v1/chat/completions",
        data=json.dumps(told).encode(),
        headers={"content-type": "application/json"},
        method="POST",
    )
    urllib.request.urlopen(req, timeout=10).read()  # noqa: S310
    _ask(replay.base_url("replay", "openai"))
    read = replay.tool("fs", "read", lambda path: pytest.fail("ran"))
    assert read(path="a") == "A, as shown"


def test_base_url_names_plane_policy_and_format():
    replay = Replay(plane="my agent", base_url="http://127.0.0.1:7700/")
    assert replay.base_url("pin:run 1", "anthropic") == "http://127.0.0.1:7700/replay/my%20agent/pin:run%201/anthropic"
