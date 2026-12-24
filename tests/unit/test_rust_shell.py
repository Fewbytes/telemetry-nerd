"""Black-box checks of the Rust shell's stdio bridge (`tn-shell bridge`, 69ix.9).

Opt-in: skipped unless TN_TEST_SHELL names a built tn-shell binary
(`cargo build --release --manifest-path rust/tn-shell/Cargo.toml`). With it set, `live_daemon`
is itself fronted by `tn-shell serve` (conftest), so the bridge goes shell -> shell -> Python.
Speaks raw JSON-RPC lines over stdio, as Claude Code does, so the custom
`notifications/claude/channel` notification is visible as sent.
"""

from __future__ import annotations

import json
import os
import subprocess
import time
from typing import Any

import httpx
import pytest

SHELL = os.environ.get("TN_TEST_SHELL")
pytestmark = pytest.mark.skipif(not SHELL, reason="TN_TEST_SHELL (a tn-shell binary) not set")


class StdioPeer:
    def __init__(self, daemon_url: str, env: dict[str, str] | None = None) -> None:
        assert SHELL is not None
        self.proc = subprocess.Popen(
            [SHELL, "bridge", "--daemon-url", daemon_url],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            env={**os.environ, "RUST_LOG": "warn", **(env or {})},
            text=True,
        )
        self.next_id = 0
        self.notifications: list[dict[str, Any]] = []

    def send(self, msg: dict[str, Any]) -> None:
        assert self.proc.stdin is not None
        self.proc.stdin.write(json.dumps(msg) + "\n")
        self.proc.stdin.flush()

    def read(self) -> dict[str, Any]:
        assert self.proc.stdout is not None
        line = self.proc.stdout.readline()
        assert line, "bridge closed stdout"
        return json.loads(line)

    def request(self, method: str, params: dict[str, Any] | None = None) -> dict[str, Any]:
        self.next_id += 1
        self.send({"jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params or {}})
        while True:
            msg = self.read()
            if msg.get("id") == self.next_id:
                return msg
            self.notifications.append(msg)

    def initialize(self, experimental: dict[str, Any] | None = None) -> dict[str, Any]:
        res = self.request(
            "initialize",
            {
                "protocolVersion": "2025-06-18",
                "capabilities": {"experimental": experimental} if experimental else {},
                "clientInfo": {"name": "blackbox", "version": "1"},
            },
        )
        self.send({"jsonrpc": "2.0", "method": "notifications/initialized"})
        return res["result"]

    def wait_notification(self, method: str, timeout_s: float = 10.0) -> dict[str, Any]:
        deadline = time.monotonic() + timeout_s
        while time.monotonic() < deadline:
            for n in self.notifications:
                if n.get("method") == method:
                    return n
            # a cheap request flushes pending notifications into self.notifications
            self.request("ping")
            time.sleep(0.05)
        raise AssertionError(f"no {method} within {timeout_s}s")

    def close(self) -> None:
        assert self.proc.stdin is not None
        self.proc.stdin.close()
        self.proc.wait(timeout=10)


def test_bridge_lists_daemon_tools_and_forwards_calls(live_daemon):
    peer = StdioPeer(live_daemon.url)
    try:
        info = peer.initialize()
        assert "claude/channel" in info["capabilities"]["experimental"]
        assert live_daemon.url in info["instructions"]
        tools = peer.request("tools/list")["result"]["tools"]
        direct = httpx.post(
            f"{live_daemon.url}/api/query",
            json={"expr": "up", "start": "now-2h", "end": "now-1h"},
        )
        assert direct.status_code == 200
        names = [t["name"] for t in tools]
        assert {"query", "show", "workspace_get", "reply"} <= set(names)
        brief = peer.request("tools/call", {"name": "workspace_get", "arguments": {}})["result"]
        assert not brief.get("isError")
        bad = peer.request(
            "tools/call", {"name": "reply", "arguments": {"thread": "t99", "text": "x"}}
        )
        assert bad["result"]["isError"]
        unknown = peer.request("tools/call", {"name": "no_such_tool", "arguments": {}})
        assert unknown.get("error") or unknown["result"]["isError"]
    finally:
        peer.close()


def test_bridge_delivers_channel_events_and_acks(live_daemon):
    d = live_daemon.url
    peer = StdioPeer(d, env={"TN_CONSUMER": "claude-rs1"})
    try:
        peer.initialize(experimental={"claude/channel": {}})
        deadline = time.monotonic() + 10
        while (
            httpx.get(f"{d}/api/channel/status", params={"consumer": "claude-rs1"}).json()["status"]
            != "live"
        ):
            assert time.monotonic() < deadline, "bridge never reported ready"
            time.sleep(0.05)
        thread = httpx.post(f"{d}/api/threads", json={"text": "why?", "anchor": None}).json()
        n = peer.wait_notification("notifications/claude/channel")
        assert "why?" in n["params"]["content"]
        assert n["params"]["meta"]["thread"] == thread["id"]
        deadline = time.monotonic() + 10
        while (
            httpx.get(f"{d}/api/channel/status", params={"consumer": "claude-rs1"}).json()[
                "delivered_up_to"
            ]
            < 1
        ):
            assert time.monotonic() < deadline, "delivery never acked"
            time.sleep(0.05)
    finally:
        peer.close()


def test_bridge_survives_daemon_down_at_start(tmp_path):
    peer = StdioPeer("http://127.0.0.1:9")  # nothing listens on the discard port
    try:
        peer.initialize()
        assert peer.request("tools/list")["result"]["tools"] == []
        res = peer.request("tools/call", {"name": "workspace_get", "arguments": {}})["result"]
        assert res["isError"]
        assert "daemon unreachable" in res["content"][0]["text"]
    finally:
        peer.close()
