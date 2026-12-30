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


async def _bind(daemon_url: str, agent: str) -> None:
    """`agent` (an X-TN-Agent session) makes a call: it is bound to the first workspace."""
    from mcp.client.session import ClientSession
    from mcp.client.streamable_http import create_mcp_http_client, streamable_http_client

    async with (
        create_mcp_http_client(headers={"X-TN-Agent": agent}) as http,
        streamable_http_client(f"{daemon_url}/mcp", http_client=http) as streams,
        ClientSession(streams[0], streams[1]) as session,
    ):
        await session.initialize()
        res = await session.call_tool("workspace_get", {})
        assert not res.is_error, res


async def test_per_session_hooks_claim_disjoint_events(live_daemon):
    """Sessions bound to no workspace share its pool: one claim takes a message, never two."""
    d = live_daemon.url
    await _ask(d, "first")
    a = await _post_json(f"{d}/api/channel/claim", json={"consumer": "claude-s1"})
    assert "first" in a["content"]

    await _ask(d, "second")
    b = await _post_json(f"{d}/api/channel/claim", json={"consumer": "claude-s2"})
    assert "second" in b["content"] and "first" not in b["content"]
    a2 = await _post_json(f"{d}/api/channel/claim", json={"consumer": "claude-s1"})
    assert a2["content"] is None


async def test_sessions_bound_to_a_workspace_each_get_its_messages(live_daemon):
    """Design section 9 (ukbj.23): two sessions bound to one workspace both get a message sent
    while they are, each once; a session bound elsewhere, or to nothing, does not."""
    d = live_daemon.url
    for agent in ("claude-s1", "claude-s2"):
        await _bind(d, agent)
    await _ask(d, "both?")
    for agent in ("claude-s1", "claude-s2"):
        got = await _post_json(f"{d}/api/channel/claim", json={"consumer": agent})
        assert "both?" in got["content"], (agent, got)
        again = await _post_json(f"{d}/api/channel/claim", json={"consumer": agent})
        assert again["content"] is None
    other = await _post_json(f"{d}/api/channel/claim", json={"consumer": "claude-s3"})
    assert other["content"] is None
    status = await _status(d)
    assert status["bound"] == ["claude-s1", "claude-s2"]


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
