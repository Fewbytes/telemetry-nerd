"""E2E: daemon subprocess + stdio bridge + pending hook round trip (Task 11).

Starts a real `telemetry-nerd serve` subprocess against a testcontainer VictoriaMetrics,
then spawns `telemetry-nerd bridge` over stdio using the MCP stdio client transport. The
bridge only reports presence (offline → terminal → offline); a user thread event reaches
Claude through `telemetry-nerd pending` (the UserPromptSubmit hook) exactly once, also when
it was asked before the bridge started; Claude's `reply` through the bridge lands in that
thread and queues nothing for the hook.
"""

from __future__ import annotations

import os
import socket
import subprocess
import sys
import time
from collections.abc import Awaitable, Callable, Iterator
from pathlib import Path
from typing import Any

import anyio
import httpx
import pytest
from mcp import Client, StdioServerParameters

pytestmark = pytest.mark.integration

REPO_ROOT = Path(__file__).resolve().parents[2]


def _free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


@pytest.fixture
def daemon_url(tmp_path: Path, vm_url: str) -> Iterator[str]:
    """A real `telemetry-nerd serve` subprocess on a free port with a throwaway data dir."""
    port = _free_port()
    url = f"http://127.0.0.1:{port}"
    log_path = tmp_path / "daemon.log"
    with log_path.open("wb") as log:
        proc = subprocess.Popen(
            [
                sys.executable,
                "-m",
                "telemetry_nerd.cli",
                "serve",
                "--port",
                str(port),
                "--data-dir",
                str(tmp_path / "data"),
                "--source-url",
                vm_url,
            ],
            cwd=REPO_ROOT,
            stdout=log,
            stderr=subprocess.STDOUT,
        )
        try:
            deadline = time.monotonic() + 20
            while True:
                try:
                    if httpx.get(f"{url}/api/health", timeout=0.5).status_code == 200:
                        break
                except httpx.HTTPError:
                    pass
                if proc.poll() is not None:
                    raise RuntimeError(f"daemon exited early:\n{log_path.read_text()}")
                if time.monotonic() > deadline:
                    raise RuntimeError("daemon did not become healthy within 20 s")
                time.sleep(0.05)
            yield url
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                proc.kill()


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
        command=sys.executable,
        args=["-m", "telemetry_nerd.cli", "bridge", "--daemon-url", url],
        cwd=REPO_ROOT,
    )


def _pending(url: str) -> str:
    """Run the UserPromptSubmit hook once against the daemon; its stdout (session context)."""
    env = {k: v for k, v in os.environ.items() if k not in ("TN_CONSUMER", "CLAUDE_SESSION_ID")}
    env.update(TN_DAEMON_URL=url, TN_CONSUMER="claude")
    proc = subprocess.run(
        [sys.executable, "-m", "telemetry_nerd.cli", "pending"],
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
    return await _get(f"{url}/api/channel/status?consumer=claude")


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

        thread = await _post(f"{url}/api/threads", json={"text": "why the dip?"})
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
        snapshot = await _get(f"{url}/api/workspace")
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
    await _post(f"{url}/api/threads", json={"text": "asked before the bridge started"})
    async with Client(_bridge_params(url), mode="legacy"):
        out = await anyio.to_thread.run_sync(_pending, url)
        assert "asked before the bridge started" in out
        assert (await _status(url))["delivered_up_to"] >= 1
        assert await anyio.to_thread.run_sync(_pending, url) == ""
