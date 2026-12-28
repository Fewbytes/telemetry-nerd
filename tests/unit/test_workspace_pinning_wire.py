"""A query lands in the workspace active when it was called, not the one active when its fetch
finished (was test_workspace_pinning.py's in-process test; black-box against the binary)."""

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


async def test_a_query_in_flight_across_a_switch_stays_in_its_workspace(tmp_path):
    if harness.is_attached():
        pytest.skip("needs a daemon it can start with its own source")
    with (
        _slow_prometheus() as source,
        harness.process_daemon(
            harness.daemon_spec(), tmp_path / "d", source, env={"TN_COMPUTE": "off"}
        ) as d,
    ):
        async with Client(f"{d.url}/mcp") as q, Client(f"{d.url}/mcp") as other:
            pending = asyncio.create_task(
                q.call_tool("query", {"expr": "up", "start": "now-30m", "step": "60s"})
            )
            await asyncio.sleep(DELAY_S / 3)
            assert not pending.done()
            made = await other.call_tool("workspace_create", {"title": "elsewhere"})
            assert not made.is_error, text(made)
            home = orjson.loads(text(made))["previous"]
            r = await pending
            assert not r.is_error, text(r)
            dataset = orjson.loads(text(r))["dataset"]
            # /api/events reads the active workspace's log
            in_new = _created(d.url)
            back = await other.call_tool("workspace_switch", {"id": home})
            assert not back.is_error, text(back)
            in_old = _created(d.url)
    assert in_new == [], in_new
    assert in_old == [(dataset, home)], in_old


def _created(url: str) -> list[tuple]:
    events = httpx.get(f"{url}/api/events", params={"since": "0"}, timeout=10).json()["events"]
    return [(e["object_id"], e["workspace"]) for e in events if e["type"] == "dataset.created"]
