"""Bridge: stdio MCP proxy + session presence; UI events go through the pending hook."""

from __future__ import annotations

import inspect
import io
import json
import logging
import time
from collections.abc import Awaitable, Callable
from typing import Any

import anyio
import httpx
import pytest
import websockets
from mcp import Client
from mcp.types import TextContent

from telemetry_nerd.bridge.presence import PresencePump
from telemetry_nerd.bridge.proxy import build_bridge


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


def test_bridge_declares_tools_and_no_experimental_capability():
    bridge = build_bridge("http://127.0.0.1:7070")
    opts = bridge.create_initialization_options()
    assert opts.capabilities.tools is not None
    assert not opts.capabilities.experimental


# --- proxy against the live daemon -------------------------------------------


async def test_bridge_handshake_serves_instructions(live_daemon):
    bridge = build_bridge(live_daemon.url)
    async with Client(bridge, mode="legacy") as client:
        caps = client.session.server_capabilities
        assert caps is not None
        assert caps.tools is not None
        assert not caps.experimental
        instructions = client.session.instructions or ""
        assert "Telemetry Nerd workspace" in instructions
        assert live_daemon.url in instructions
        assert "<telemetry-nerd-ui-events" in instructions


async def test_bridge_lists_daemon_tools_and_forwards_calls(live_daemon):
    bridge = build_bridge(live_daemon.url)
    async with Client(live_daemon.mcp_url) as daemon:
        daemon_tools = (await daemon.list_tools()).tools
        direct = await daemon.call_tool("workspace_get", {})
    assert [t.name for t in daemon_tools]
    async with Client(bridge) as client:
        tools = (await client.list_tools()).tools
        assert [(t.name, t.description, t.input_schema) for t in tools] == [
            (t.name, t.description, t.input_schema) for t in daemon_tools
        ]
        brief = await client.call_tool("workspace_get", {})
        bad = await client.call_tool("reply", {"thread": "t99", "text": "x"})
    assert not brief.is_error
    assert _text(brief) == _text(direct)
    assert bad.is_error
    assert "hint" in _text(bad)


# --- pump against the live daemon --------------------------------------------


def test_bridge_cli_resolves_url(tmp_path, monkeypatch):
    from telemetry_nerd import cli, daemon

    settings = cli.Settings.from_env()
    settings.data_dir = tmp_path
    log = logging.getLogger("test")

    spawned = []
    monkeypatch.setattr(
        daemon, "ensure_daemon", lambda s, wait_s=15.0: spawned.append(s) or "http://d"
    )
    monkeypatch.setattr(daemon, "healthy", lambda url, timeout=1.0: False)
    # Default: autostart (or adopt) the daemon.
    assert cli._bridge_url(cli._parse(["bridge"]), settings, log) == "http://d"
    assert spawned
    # --no-autostart: use the configured URL without spawning.
    spawned.clear()
    assert (
        cli._bridge_url(cli._parse(["bridge", "--no-autostart"]), settings, log)
        == settings.daemon_url
    )
    assert not spawned
    # Explicit --daemon-url: never spawns, and an unhealthy one exits 1.
    with pytest.raises(SystemExit) as e:
        cli._bridge_url(cli._parse(["bridge", "--daemon-url", "http://dead:1"]), settings, log)
    assert e.value.code == 1
    assert not spawned


async def _status(url: str) -> dict[str, Any]:
    return await _get_json(f"{url}/api/channel/status", params={"consumer": "claude"})


async def _ask(url: str, text: str = "why?") -> dict[str, Any]:
    return await _post_json(f"{url}/api/threads", json={"text": text, "anchor": None})


async def _status_is(url: str, status: str) -> bool:
    return (await _status(url))["status"] == status


async def test_pump_reports_hook_presence_and_hook_delivers(live_daemon):
    pump = PresencePump(live_daemon.url)
    async with anyio.create_task_group() as tg:
        tg.start_soon(pump.run)
        await _until(lambda: _status_is(live_daemon.url, "terminal"))
        status = await _status(live_daemon.url)
        assert status["mode"] == "hook"
        assert not status["channel_active"]
        await _ask(live_daemon.url)
        await anyio.sleep(0.3)
        # the pump never takes deliveries: the cursor stays until the hook claims
        assert (await _status(live_daemon.url))["delivered_up_to"] == 0
        claim = await _post_json(
            f"{live_daemon.url}/api/channel/claim", json={"consumer": "claude"}
        )
        assert "why?" in claim["content"]
        assert (await _status(live_daemon.url))["delivered_up_to"] >= 1
        tg.cancel_scope.cancel()
    await _until(lambda: _status_is(live_daemon.url, "offline"))


# --- degraded start and lazy recovery (grd) ------------------------------------


async def test_bridge_survives_daemon_down_at_start_and_recovers(tmp_path):
    """Daemon unreachable at startup: bridge serves, calls error typed; recovers live (grd)."""
    from tests.unit.conftest import _free_port, spawned_daemon

    url = f"http://127.0.0.1:{_free_port()}"
    bridge = build_bridge(url)
    async with Client(bridge) as client:
        # degraded start: no tools, typed error on calls — but the bridge is up
        tools = (await client.list_tools()).tools
        assert tools == []
        res = await client.call_tool("workspace_get", {})
        assert res.is_error
        assert "daemon unreachable" in _text(res)

        # the daemon comes up on the same URL mid-session
        with spawned_daemon(url, tmp_path) as daemon:
            await _until(lambda: _daemon_healthy(daemon.url))
            tools = (await client.list_tools()).tools
            assert [t.name for t in tools]
            res = await client.call_tool("workspace_get", {})
            assert not res.is_error


def _daemon_healthy(url: str) -> bool:
    try:
        return httpx.get(f"{url}/api/health", timeout=0.5).status_code == 200
    except httpx.HTTPError:
        return False


# --- per-session consumers (dtk) -----------------------------------------------


def test_consumer_id_and_kind():
    from telemetry_nerd.core.consumer import consumer_id, kind_of

    assert consumer_id("claude", None) == "claude"  # legacy fallback
    assert consumer_id("claude", "a1b2") == "claude-a1b2"
    assert kind_of("claude") == "claude"
    # session ids contain dashes: split on the FIRST dash only
    assert kind_of("claude-550e8400-e29b-41d4") == "claude"
    assert kind_of("pi-x") == "pi"


async def test_per_session_hooks_claim_disjoint_events(live_daemon):
    """Two hook-mode sessions with their own consumer ids never steal each other's events."""
    d = live_daemon.url
    await _post_json(f"{d}/api/threads", json={"text": "first", "anchor": None})
    a = await _post_json(f"{d}/api/channel/claim", json={"consumer": "claude-s1"})
    assert "first" in a["content"]

    await _post_json(f"{d}/api/threads", json={"text": "second", "anchor": None})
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


def test_hook_consumer_resolves_session_and_env(monkeypatch, tmp_path):
    from telemetry_nerd.cli import _hook_consumer

    monkeypatch.setattr(
        "sys.stdin", io.StringIO('{"session_id": "abc-123", "hook_event_name": "x"}')
    )
    monkeypatch.delenv("TN_CONSUMER", raising=False)
    assert _hook_consumer(None) == "claude-abc-123"
    monkeypatch.setenv("TN_CONSUMER", "claude-mine")
    assert _hook_consumer(None) == "claude-mine"  # env beats derived id
    assert _hook_consumer("explicit") == "explicit"  # flag beats everything
    monkeypatch.setattr("sys.stdin", io.StringIO("not json"))
    monkeypatch.delenv("TN_CONSUMER", raising=False)
    assert _hook_consumer(None) == "claude"  # unparseable stdin → legacy fallback


def test_bridge_consumer_resolves_env(monkeypatch):
    from telemetry_nerd.cli import _bridge_consumer

    monkeypatch.delenv("TN_CONSUMER", raising=False)
    monkeypatch.delenv("CLAUDE_SESSION_ID", raising=False)
    assert _bridge_consumer() == "claude"
    monkeypatch.setenv("CLAUDE_SESSION_ID", "s-9")
    assert _bridge_consumer() == "claude-s-9"
    monkeypatch.setenv("TN_CONSUMER", "claude-mine")
    assert _bridge_consumer() == "claude-mine"


async def test_pump_survives_the_daemon_dropping_the_socket_mid_session():
    """kpa9: a /ws/bridge socket the daemon drops (restart, crash, 1011) is reconnected, never
    raised out of the pump: run_bridge's task group would take the stdio session down with it
    and Claude Code would see 'Connection closed'."""
    connections = 0

    async def handler(ws: Any) -> None:
        nonlocal connections
        connections += 1
        await ws.recv()  # the pump's hello
        await ws.close(code=1011, reason="internal error")

    async with websockets.serve(handler, "127.0.0.1", 0) as server:
        port = next(iter(server.sockets)).getsockname()[1]

        pump = PresencePump(f"http://127.0.0.1:{port}", backoff_s=0.01)
        async with anyio.create_task_group() as tg:
            tg.start_soon(pump.run)
            await _until(lambda: connections >= 3)
            tg.cancel_scope.cancel()
