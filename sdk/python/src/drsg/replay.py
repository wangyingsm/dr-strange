"""Record and replay an agent's model and tool calls through `drsg serve`.

For an agent's own tests. Point the agent's provider client at
:meth:`Replay.base_url`, name each test's run with :meth:`Replay.run`, and wrap
each tool function with :meth:`Replay.tool`::

    from drsg.replay import Replay

    replay = Replay(plane="myagent")
    client = OpenAI(base_url=replay.base_url("replay", "openai") + "/v1")
    read = replay.tool("fs", "read", read_file)

    with replay.run("reads-a-file"):
        agent(client, tools=[read]).run("read a")

Under `record` each tool runs and its result is kept under the model answer
that asked for it. Under `replay` a kept result is returned without running the
tool, else the tool runs and is recorded; under `strict` a call with no kept
result raises :class:`ToolRefused`. The policy is the one the agent's last
model call went through.

These routes answer this machine only and carry no token: the provider key
the agent sends is forwarded to the provider, never kept.
"""

from __future__ import annotations

import functools
import json
import urllib.error
import urllib.request
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from typing import Any
from urllib.parse import quote

__all__ = ["Replay", "ToolRefused"]

DEFAULT_BASE_URL = "http://127.0.0.1:7700"


class ToolRefused(Exception):
    """A strict or pinned replay had no recorded result for a tool call."""


class Replay:
    """The replay routes of one `drsg serve`, for the runs of one plane."""

    def __init__(self, plane: str, base_url: str = DEFAULT_BASE_URL, timeout: float = 30.0) -> None:
        self.plane = plane
        self.server = base_url.rstrip("/")
        self.timeout = timeout

    def base_url(self, policy: str, api: str) -> str:
        """The URL to give a provider client: `policy` is `record`, `replay`,
        `strict`, `pin:<run>` or `pin-prefix:<name>`; `api` is `openai`,
        `responses`, `anthropic` or `gemini`. Append the provider's own path prefix (`/v1`)
        where its client expects one in the base URL."""
        return f"{self._root()}/{quote(policy, safe=':')}/{quote(api)}"

    @contextmanager
    def run(self, name: str) -> Iterator[None]:
        """Names the runs the model calls inside start, then goes back to
        telling them apart by conversation."""
        self._post(f"{self._root()}/run/{quote(name, safe='')}", {})
        try:
            yield
        finally:
            self._post(f"{self._root()}/run", {})

    def tool(self, server: str, name: str, fn: Callable[..., Any]) -> Callable[..., Any]:
        """`fn`, recorded or replayed as the tool `name` of `server`. It is
        called with keyword arguments, which are the call's arguments; what it
        returns must be JSON. A result read back from a conversation rather
        than recorded is the text the model was shown."""

        @functools.wraps(fn)
        def wrapped(**arguments: Any) -> Any:
            decided = self._tool(server, {"op": "call", "tool": name, "arguments": arguments})
            action = decided.get("action")
            if action == "serve":
                kept = decided.get("recorded")
                return _text(kept) if decided.get("derived") else kept
            if action == "refuse":
                raise ToolRefused(decided.get("why", "refused"))
            result = fn(**arguments)
            if ticket := decided.get("ticket"):
                self._tool(
                    server,
                    {"op": "result", "ticket": ticket, "tool": name, "arguments": arguments, "result": result},
                )
            return result

        return wrapped

    def _root(self) -> str:
        return f"{self.server}/replay/{quote(self.plane, safe='')}"

    def _tool(self, server: str, op: dict) -> dict:
        return self._post(f"{self._root()}/tool/{quote(server, safe='')}", op)

    def _post(self, url: str, body: dict) -> Any:
        data = json.dumps(body).encode()
        req = urllib.request.Request(  # noqa: S310 — a loopback drsg
            url, data=data, headers={"content-type": "application/json"}, method="POST"
        )
        try:
            with urllib.request.urlopen(req, timeout=self.timeout) as resp:  # noqa: S310
                return json.loads(resp.read() or b"null")
        except urllib.error.HTTPError as e:
            raise RuntimeError(f"{url} answered HTTP {e.code}: {e.read().decode(errors='replace')}") from e


def _text(result: Any) -> str:
    """The text of an MCP result's text parts."""
    parts = (result or {}).get("content", [])
    return "\n".join(p.get("text", "") for p in parts if p.get("type") == "text")
