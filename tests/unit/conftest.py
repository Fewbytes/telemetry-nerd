"""Shared fixtures. `live_daemon` runs the real ASGI app under uvicorn in a thread."""

from __future__ import annotations

import os
import socket
import subprocess
import threading
import time
import webbrowser
from collections.abc import Iterator
from contextlib import contextmanager
from dataclasses import dataclass

import httpx
import pytest
import uvicorn

from telemetry_nerd.api.app import create_app
from telemetry_nerd.core.service import TelemetryService
from telemetry_nerd.mcp.server import build_mcp
from tests.unit.fakes import make_service


@pytest.fixture(autouse=True)
def _no_real_browser(monkeypatch):
    """OAuth login opens the user's browser (bead C1); never actually pop one in tests."""
    monkeypatch.setattr(webbrowser, "open", lambda url: False)


@dataclass
class LiveDaemon:
    url: str  # http://127.0.0.1:<port>
    service: TelemetryService

    @property
    def mcp_url(self) -> str:
        return f"{self.url}/mcp"


def _free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


@contextmanager
def spawned_daemon(url: str, tmp_path) -> Iterator[LiveDaemon]:
    """Run a real daemon on an already-chosen `url` (lets tests bring it up mid-test).

    TN_TEST_SHELL=<path to a tn-shell binary> (opt-in, 69ix.9): the Rust shell serves `url`
    and fronts the daemon, which runs on a private port; tests talk to the shell black-box."""
    shell = os.environ.get("TN_TEST_SHELL")
    if shell:
        with _shell_fronted(shell, url, tmp_path) as daemon:
            yield daemon
        return
    with _threaded_daemon(url, url, tmp_path) as daemon:
        yield daemon


@contextmanager
def _shell_fronted(shell: str, url: str, tmp_path) -> Iterator[LiveDaemon]:
    inner = f"http://127.0.0.1:{_free_port()}"
    with _threaded_daemon(inner, url, tmp_path) as daemon:
        port = url.rsplit(":", 1)[1]
        proc = subprocess.Popen([shell, "serve", "--port", port, "--upstream", inner])
        try:
            _wait_healthy(url, proc.poll)
            yield LiveDaemon(url, daemon.service)
        finally:
            proc.terminate()
            proc.wait(timeout=10)


def _wait_healthy(url: str, dead) -> None:
    deadline = time.monotonic() + 10
    while True:
        try:
            if httpx.get(f"{url}/api/health", timeout=0.5).status_code == 200:
                return
        except httpx.HTTPError:
            pass
        if dead() or time.monotonic() > deadline:
            raise RuntimeError("spawned_daemon did not become healthy")
        time.sleep(0.05)


@contextmanager
def _threaded_daemon(url: str, public_url: str, tmp_path) -> Iterator[LiveDaemon]:
    service = make_service(tmp_path)
    port = int(url.rsplit(":", 1)[1])
    app = create_app(service, None, mcp=build_mcp(service, public_url))
    server = uvicorn.Server(
        uvicorn.Config(app, host="127.0.0.1", port=port, log_level="warning", access_log=False)
    )
    thread = threading.Thread(target=server.run, daemon=True)
    thread.start()
    try:
        _wait_healthy(url, lambda: not thread.is_alive())
        yield LiveDaemon(url, service)
    finally:
        server.should_exit = True
        thread.join(timeout=10)


@pytest.fixture
def live_daemon(tmp_path) -> Iterator[LiveDaemon]:
    with spawned_daemon(f"http://127.0.0.1:{_free_port()}", tmp_path) as daemon:
        yield daemon


def pytest_terminal_summary(terminalreporter, config) -> None:
    """Test order is random (pytest-randomly; zek0.3): name the seed even under -q, so any
    order-dependent failure reproduces with that one flag."""
    seed = getattr(config.option, "randomly_seed", None)
    if isinstance(seed, int) and config.pluginmanager.has_plugin("randomly"):
        terminalreporter.write_line(
            f"test order: --randomly-seed={seed} (-p no:randomly: file order)"
        )
