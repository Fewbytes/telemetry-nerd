"""Shared fixtures. `live_daemon` runs the real ASGI app under uvicorn in a thread.

Black-box mode (69ix.22): with TN_TEST_DAEMON set (see tests/blackbox/harness.py), the tests
marked `blackbox` (every `live_daemon` / `wire` user is, automatically) run against a fresh
daemon process instead: `python` for this checkout's Python daemon, or a binary/command (the
Rust daemon). Its source is the promfixture PromQL server, not the in-process FakeSource, and
`.service` is unavailable (a test that reaches it is skipped: it is in-process by nature).
"""

from __future__ import annotations

import atexit
import os
import socket
import subprocess
import tempfile
import threading
import time
import webbrowser
from collections.abc import Iterator
from contextlib import ExitStack, contextmanager
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import httpx
import pytest
import uvicorn

from telemetry_nerd.api.app import create_app
from telemetry_nerd.core.service import TelemetryService
from telemetry_nerd.mcp.server import build_mcp
from tests.blackbox import harness
from tests.unit.fakes import make_service

#: the daemon fixtures tests reach the daemon through; their users run black-box
BLACKBOX_FIXTURES = ("live_daemon", "wire")


@pytest.fixture(autouse=True)
def _no_real_browser(monkeypatch):
    """OAuth login opens the user's browser (bead C1); never actually pop one in tests."""
    monkeypatch.setattr(webbrowser, "open", lambda url: False)


def _blackbox(request) -> bool:
    """This test runs against TN_TEST_DAEMON: the mode is on and the test is not `inprocess`."""
    return harness.is_blackbox() and request.node.get_closest_marker("inprocess") is None


def _no_service() -> Any:
    pytest.skip(f"reaches the in-process service: not run against {harness.ENV}")


@dataclass
class LiveDaemon:
    url: str  # http://127.0.0.1:<port>
    _service: TelemetryService | None

    @property
    def service(self) -> TelemetryService:
        if self._service is None:
            return _no_service()
        return self._service

    @property
    def mcp_url(self) -> str:
        return f"{self.url}/mcp"


_SHARED: dict[str, Any] = {}


def shared_fixture_source() -> str:
    """One promfixture source per test process (xdist worker), started on first use."""
    if "url" not in _SHARED:
        stack = ExitStack()
        root = Path(tempfile.mkdtemp(prefix="tn-bb-fixture-"))
        _SHARED["url"] = stack.enter_context(harness.fixture_source(root))
        atexit.register(stack.close)
    return _SHARED["url"]


def _free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


@contextmanager
def spawned_daemon(url: str, tmp_path, *, blackbox: bool | None = None) -> Iterator[LiveDaemon]:
    """Run a real daemon on an already-chosen `url` (lets tests bring it up mid-test).

    TN_TEST_SHELL=<path to a tn-shell binary> (opt-in, 69ix.9): the Rust shell serves `url`
    and fronts the daemon, which runs on a private port; tests talk to the shell black-box.
    TN_TEST_DAEMON (69ix.22): the daemon is that process (`blackbox`: default, the mode)."""
    blackbox = harness.is_blackbox() if blackbox is None else blackbox
    shell = os.environ.get("TN_TEST_SHELL")
    if shell:
        with _shell_fronted(shell, url, tmp_path, blackbox) as daemon:
            yield daemon
        return
    with _daemon(url, url, tmp_path, blackbox) as daemon:
        yield daemon


@contextmanager
def _daemon(url: str, public_url: str, tmp_path, blackbox: bool) -> Iterator[LiveDaemon]:
    if not blackbox:
        with _threaded_daemon(url, public_url, tmp_path) as daemon:
            yield daemon
        return
    spec = harness.daemon_spec()
    if spec is None or harness.is_attached():
        pytest.skip(f"{harness.ENV}={spec}: a black-box test needs a daemon it can start")
    env = {"TN_PUBLIC_URL": public_url} if public_url != url else {}
    with harness.process_daemon(
        spec, Path(tmp_path) / "bb-daemon", shared_fixture_source(), env=env,
        port=int(url.rsplit(":", 1)[1]),
    ) as d:  # fmt: skip
        yield LiveDaemon(d.url, None)


@contextmanager
def _shell_fronted(shell: str, url: str, tmp_path, blackbox: bool) -> Iterator[LiveDaemon]:
    inner = f"http://127.0.0.1:{_free_port()}"
    with _daemon(inner, url, tmp_path, blackbox) as daemon:
        port = url.rsplit(":", 1)[1]
        proc = subprocess.Popen([shell, "serve", "--port", port, "--upstream", inner])
        try:
            _wait_healthy(url, proc.poll)
            yield LiveDaemon(url, daemon._service)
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
def live_daemon(request, tmp_path) -> Iterator[LiveDaemon]:
    url = f"http://127.0.0.1:{_free_port()}"
    with spawned_daemon(url, tmp_path, blackbox=_blackbox(request)) as daemon:
        yield daemon


@dataclass
class Wire:
    """A daemon reached through its wire protocols only, for tests that ran over the in-process
    MCP server / ASGI app. In-process (default): `make_service(tmp_path)` with its FakeSource,
    `target` the FastMCP server object, `url` "http://x". Black-box: a fresh daemon process,
    `target` its MCP URL (`mcp.Client` takes either). `http()`: a TestClient or an httpx client
    (same API). `service` skips the test in black-box mode."""

    target: Any
    url: str
    _service: TelemetryService | None
    _app: Any = None

    @property
    def service(self) -> TelemetryService:
        if self._service is None:
            return _no_service()
        return self._service

    @property
    def blackbox(self) -> bool:
        return self._service is None

    def http(self, **kw) -> httpx.Client:
        if self._app is None:
            return httpx.Client(base_url=self.url, timeout=60, **kw)
        from starlette.testclient import TestClient

        return TestClient(self._app, **kw)


@pytest.fixture
def wire(request, tmp_path) -> Iterator[Wire]:
    if not _blackbox(request):
        svc = make_service(tmp_path)
        yield Wire(build_mcp(svc, "http://x"), "http://x", svc, create_app(svc, None))
        return
    url = f"http://127.0.0.1:{_free_port()}"
    with spawned_daemon(url, tmp_path, blackbox=True) as d:
        yield Wire(d.mcp_url, d.url, None)


def pytest_collection_modifyitems(config, items) -> None:
    """Tests through a daemon fixture are `blackbox`: `-m blackbox` selects what runs against
    TN_TEST_DAEMON, `-m "not blackbox"` the in-process rest."""
    for item in items:
        if any(f in getattr(item, "fixturenames", ()) for f in BLACKBOX_FIXTURES):
            item.add_marker(pytest.mark.blackbox)


def pytest_terminal_summary(terminalreporter, config) -> None:
    """Test order is random (pytest-randomly; zek0.3): name the seed even under -q, so any
    order-dependent failure reproduces with that one flag."""
    seed = getattr(config.option, "randomly_seed", None)
    if isinstance(seed, int) and config.pluginmanager.has_plugin("randomly"):
        terminalreporter.write_line(
            f"test order: --randomly-seed={seed} (-p no:randomly: file order)"
        )
