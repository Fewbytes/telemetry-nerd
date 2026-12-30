"""E2E: daemon subprocess + stdio bridge + pending hook round trip (Task 11).

Starts the daemon binary (`telemetry-nerd serve`, tests/blackbox/harness.py) against a
testcontainer VictoriaMetrics, then spawns `telemetry-nerd bridge` over stdio using the MCP stdio
client transport. The bridge only reports presence (offline → terminal → offline); a user thread
event reaches Claude through `telemetry-nerd hook pending` (the UserPromptSubmit hook) exactly once, also when
it was asked before the bridge started; Claude's `reply` through the bridge lands in that
thread and queues nothing for the hook.
"""

from __future__ import annotations

import os
import subprocess
import time
from collections.abc import Awaitable, Callable, Iterator
from pathlib import Path
from typing import Any

import anyio
import httpx
import pytest
from mcp import Client, StdioServerParameters

from tests.blackbox import harness
from tests.blackbox.harness import first_workspace

pytestmark = pytest.mark.integration

REPO_ROOT = Path(__file__).resolve().parents[2]


def _binary() -> str:
    spec = harness.daemon_spec()
    if harness.is_attached():
        pytest.skip("TN_TEST_DAEMON names a running daemon: this test starts its own")
    if why := harness.binary_missing(spec):
        pytest.fail(why)
    return spec


@pytest.fixture
def daemon_url(tmp_path: Path, vm_url: str) -> Iterator[str]:
    """The daemon binary on a free port with a throwaway data dir."""
    with harness.process_daemon(_binary(), tmp_path / "data", vm_url) as d:
        yield d.url


async def _until(predicate: Callable[[], Awaitable[bool]], timeout_s: float = 10.0) -> None:
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        if await predicate():
            return
        await anyio.sleep(0.05)
    raise AssertionError(f"condition not met within {timeout_s:.0f}s")


async def _get(url: str) -> Any:
    async with httpx.AsyncClient() as client:
        r = await client.get(url)
        r.raise_for_status()
        return r.json()


async def _post(url: str, json: dict) -> Any:
    async with httpx.AsyncClient() as client:
        r = await client.post(url, json=json)
        r.raise_for_status()
        return r.json()


def _bridge_params(url: str) -> StdioServerParameters:
    return StdioServerParameters(
        command=_binary(),
        args=["bridge", "--daemon-url", url, "--no-autostart"],
        cwd=REPO_ROOT,
    )


def _pending(url: str) -> str:
    """Run the UserPromptSubmit hook once against the daemon; its stdout (session context)."""
    env = {
        k: v
        for k, v in os.environ.items()
        if k not in ("TN_CONSUMER", "CLAUDE_SESSION_ID", "CLAUDE_CODE_SESSION_ID")
    }
    env.update(TN_DAEMON_URL=url, TN_CONSUMER="claude")
    proc = subprocess.run(
        [_binary(), "hook", "pending"],
        cwd=REPO_ROOT,
        env=env,
        input="",
        capture_output=True,
        text=True,
        timeout=60,
        check=True,
    )
    return proc.stdout


async def _status(url: str) -> dict[str, Any]:
    return await _get(f"{url}/api/channel/status?consumer=claude&workspace={first_workspace(url)}")


def _w(url: str) -> str:
    """The workspace-scoped routes of the daemon's first investigation."""
    return f"{url}/api/w/{first_workspace(url)}"


async def test_hook_round_trip_with_stdio_bridge(daemon_url: str) -> None:
    url = daemon_url
    assert (await _status(url))["status"] == "offline"
    async with Client(_bridge_params(url), mode="legacy") as client:
        caps = client.session.server_capabilities
        assert caps is not None
        assert not caps.experimental

        async def connected() -> bool:
            return (await _status(url))["status"] == "terminal"

        await _until(connected)
        assert (await _status(url))["mode"] == "hook"

        thread = await _post(f"{_w(url)}/threads", json={"text": "why the dip?"})
        tid = thread["id"]
        await anyio.sleep(0.5)
        # the bridge takes nothing: the event waits for the hook
        assert (await _status(url))["delivered_up_to"] == 0
        out = await anyio.to_thread.run_sync(_pending, url)
        assert out.startswith('<telemetry-nerd-ui-events seqs="')
        assert f'user asked in {tid}: "why the dip?"' in out

        # Claude replies through the bridge: the message lands in the thread...
        res = await client.call_tool("reply", {"thread": tid, "text": "the cache was cold"})
        assert not res.is_error
        snapshot = await _get(f"{_w(url)}/snapshot")
        got = next(t for t in snapshot["threads"] if t["id"] == tid)
        texts = [m["text"] for m in got["messages"]]
        assert "the cache was cold" in texts
        assert any(m["author"] == "claude" for m in got["messages"])

        # ...and a claude-authored event is internal: nothing more for the hook.
        assert await anyio.to_thread.run_sync(_pending, url) == ""

    async def offline() -> bool:
        return (await _status(url))["status"] == "offline"

    await _until(offline)  # bridge exit closes its socket


async def test_question_asked_before_bridge_arrives_once(daemon_url: str) -> None:
    """jxp: an event pending before the session exists is delivered by the hook, once."""
    url = daemon_url
    await _post(f"{_w(url)}/threads", json={"text": "asked before the bridge started"})
    async with Client(_bridge_params(url), mode="legacy"):
        out = await anyio.to_thread.run_sync(_pending, url)
        assert "asked before the bridge started" in out
        assert (await _status(url))["delivered_up_to"] >= 1
        assert await anyio.to_thread.run_sync(_pending, url) == ""
