"""Bridge: stdio MCP proxy + session presence; UI events go through the pending hook."""

from __future__ import annotations

import inspect
import json
import time
from collections.abc import Awaitable, Callable
from typing import Any

import anyio
import httpx
import websockets
from mcp.types import TextContent

from tests.blackbox.harness import first_workspace


async def _until(predicate: Callable[[], bool | Awaitable[bool]], timeout_s: float = 10.0) -> None:
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        result = predicate()
        if inspect.isawaitable(result):
            result = await result
        if result:
            return
        await anyio.sleep(0.05)
    raise AssertionError(f"condition not met within {timeout_s:.0f}s")


async def _get_json(url: str, **kw: Any) -> Any:
    async with httpx.AsyncClient() as client:
        return (await client.get(url, **kw)).json()


async def _post_json(url: str, **kw: Any) -> Any:
    async with httpx.AsyncClient() as client:
        return (await client.post(url, **kw)).json()


async def _bridge_live(daemon_url: str, consumer: str) -> bool:
    status = await _get_json(f"{daemon_url}/api/channel/status", params={"consumer": consumer})
    return status["status"] == "live"


def _text(result) -> str:
    block = result.content[0]
    assert isinstance(block, TextContent)
    return block.text


# --- capabilities ----------------------------------------------------------------


# --- proxy against the live daemon -------------------------------------------


# --- pump against the live daemon --------------------------------------------


async def _status(url: str) -> dict[str, Any]:
    params = {"consumer": "claude", "workspace": first_workspace(url)}
    return await _get_json(f"{url}/api/channel/status", params=params)


async def _ask(url: str, text: str = "why?") -> dict[str, Any]:
    threads = f"{url}/api/w/{first_workspace(url)}/threads"
    return await _post_json(threads, json={"text": text, "anchor": None})


async def _status_is(url: str, status: str) -> bool:
    return (await _status(url))["status"] == status


# --- degraded start and lazy recovery (grd) ------------------------------------


def _daemon_healthy(url: str) -> bool:
    try:
        return httpx.get(f"{url}/api/health", timeout=0.5).status_code == 200
    except httpx.HTTPError:
        return False


# --- per-session consumers (dtk) -----------------------------------------------


async def test_per_session_hooks_claim_disjoint_events(live_daemon):
    """Two hook-mode sessions with their own consumer ids never steal each other's events."""
    d = live_daemon.url
    await _ask(d, "first")
    a = await _post_json(f"{d}/api/channel/claim", json={"consumer": "claude-s1"})
    assert "first" in a["content"]

    await _ask(d, "second")
    # s2 is new: seeded past s1's cursor, gets only the event after it
    b = await _post_json(f"{d}/api/channel/claim", json={"consumer": "claude-s2"})
    assert "second" in b["content"] and "first" not in b["content"]
    # cursors are independent watermarks: s1 also sees "second" (broadcast per consumer)
    a2 = await _post_json(f"{d}/api/channel/claim", json={"consumer": "claude-s1"})
    assert "second" in a2["content"]


async def test_hook_claim_refused_when_any_kind_bridge_is_live(live_daemon):
    """Refusal is per kind: a live push bridge (pi's mode) under another session id still owns
    delivery."""
    d = live_daemon.url
    async with websockets.connect(
        f"{d}".replace("http", "ws", 1) + "/ws/bridge?consumer=claude-other", open_timeout=5
    ) as bridge_ws:
        await bridge_ws.send(json.dumps({"type": "hello", "mode": "channel"}))
        await bridge_ws.send(json.dumps({"type": "ready"}))
        await _until(lambda: _bridge_live(d, "claude-other"))  # t75b: ready lands async
        res = await _post_json(f"{d}/api/channel/claim", json={"consumer": "claude-s1"})
        assert res["content"] is None and res["live"] is True


async def test_sessions_endpoint_lists_per_consumer(live_daemon):
    d = live_daemon.url
    async with websockets.connect(
        f"{d}".replace("http", "ws", 1) + "/ws/bridge?consumer=claude-s1", open_timeout=5
    ) as bridge_ws:
        await bridge_ws.send(json.dumps({"type": "hello", "mode": "channel"}))
        await bridge_ws.send(json.dumps({"type": "ready"}))
        await _until(lambda: _bridge_live(d, "claude-s1"))  # t75b: ready lands async
        sessions = (await _get_json(f"{d}/api/channel/sessions"))["sessions"]
        assert [(s["consumer"], s["kind"], s["status"]) for s in sessions] == [
            ("claude-s1", "claude", "live")
        ]
