"""A query lands in the workspace its session was bound to when it was called, whatever another
session does while its fetch runs (was test_workspace_pinning.py's in-process test; black-box
against the binary; design workspace-scoping R1, R5)."""

import asyncio
import threading
import time
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse

import httpx
import orjson
import pytest
from mcp import Client
from mcp.client.streamable_http import create_mcp_http_client, streamable_http_client
from mcp.types import TextContent

from tests.blackbox import harness

pytestmark = pytest.mark.blackbox

DELAY_S = 1.5


def _seconds(text: str) -> float:
    units = {"ms": 0.001, "s": 1, "m": 60, "h": 3600}
    for suffix in ("ms", "s", "m", "h"):
        if text.endswith(suffix):
            return float(text[: -len(suffix)]) * units[suffix]
    return float(text)


@contextmanager
def _slow_prometheus():
    """A Prometheus whose range queries answer one flat series after DELAY_S."""

    class Handler(BaseHTTPRequestHandler):
        def _answer(self, params: dict) -> None:
            path = urlparse(self.path).path
            if path.endswith("/query_range"):
                time.sleep(DELAY_S)
                start, end = float(params["start"][0]), float(params["end"][0])
                step = _seconds(params["step"][0])
                n = int((end - start) // step) + 1
                values = [[start + i * step, "1"] for i in range(n)]
                data = {"resultType": "matrix",
                        "result": [{"metric": {"job": "slow"}, "values": values}]}  # fmt: skip
            else:
                data = {"resultType": "vector", "result": [], "version": "0.0-test"}
            body = orjson.dumps({"status": "success", "data": data})
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            self._answer(parse_qs(urlparse(self.path).query))

        def do_POST(self):
            n = int(self.headers.get("Content-Length") or 0)
            params = parse_qs(self.rfile.read(n).decode())
            params.update(parse_qs(urlparse(self.path).query))
            self._answer(params)

        def log_message(self, *args):
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        yield f"http://127.0.0.1:{server.server_address[1]}"
    finally:
        server.shutdown()
        server.server_close()


def text(result) -> str:
    block = result.content[0]
    assert isinstance(block, TextContent)
    return block.text


async def test_a_query_in_flight_while_another_session_creates_stays_in_its_workspace(tmp_path):
    if harness.is_attached():
        pytest.skip("needs a daemon it can start with its own source")
    with (
        _slow_prometheus() as source,
        harness.process_daemon(
            harness.daemon_spec(), tmp_path / "d", source, env={"TN_COMPUTE": "off"}
        ) as d,
    ):
        # two agents (X-TN-Agent), each with its own binding (design workspace-scoping R5)
        async with _client(d.url, "claude-q") as q, _client(d.url, "claude-other") as other:
            pending = asyncio.create_task(
                q.call_tool("query", {"expr": "up", "start": "now-30m", "step": "60s"})
            )
            await asyncio.sleep(DELAY_S / 3)
            assert not pending.done()
            made = await other.call_tool("workspace_create", {"title": "elsewhere"})
            assert not made.is_error, text(made)
            made = orjson.loads(text(made))
            home, elsewhere = made["previous"], made["workspace"]["id"]
            r = await pending
            assert not r.is_error, text(r)
            answer = orjson.loads(text(r))
            assert answer["workspace_id"] == home
            # the querying session is still bound where it was
            got = orjson.loads(text(await q.call_tool("workspace_get", {})))
            assert got["workspace"]["id"] == home
            in_new = _created(d.url, elsewhere)
            in_old = _created(d.url, home)
    assert in_new == [], in_new
    assert in_old == [(answer["dataset"], home)], in_old


def _client(url: str, agent: str) -> Client:
    http = create_mcp_http_client(headers={"X-TN-Agent": agent})
    return Client(streamable_http_client(f"{url}/mcp", http_client=http))


def _created(url: str, wid: str) -> list[tuple]:
    events = httpx.get(
        f"{url}/api/events", params={"since": "0", "workspace": wid}, timeout=10
    ).json()["events"]
    return [(e["object_id"], e["workspace_id"]) for e in events if e["type"] == "dataset.created"]
