"""Shared fixtures. `live_daemon` and `wire` run a fresh daemon process and reach it over the wire.

The daemon is TN_TEST_DAEMON (see tests/blackbox/harness.py): by default this checkout's release
binary, `rust/target/release/telemetry-nerd`. Its source is the promfixture PromQL server (one per
xdist worker). Every test that uses one of these fixtures is marked `blackbox` automatically.
"""

from __future__ import annotations

import atexit
import os
import socket
import subprocess
import tempfile
import time
import webbrowser
from collections.abc import Iterator
from contextlib import ExitStack, contextmanager
from dataclasses import dataclass
from pathlib import Path

import httpx
import pytest

from tests.blackbox import harness

#: the daemon fixtures tests reach the daemon through; their users run black-box
BLACKBOX_FIXTURES = ("live_daemon", "wire")


@pytest.fixture(autouse=True)
def _no_real_browser(monkeypatch):
    """OAuth login opens the user's browser (bead C1); never actually pop one in tests."""
    monkeypatch.setattr(webbrowser, "open", lambda url: False)


@dataclass
class LiveDaemon:
    url: str  # http://127.0.0.1:<port>

    @property
    def mcp_url(self) -> str:
        return f"{self.url}/mcp"


_SHARED: dict[str, str] = {}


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
def spawned_daemon(url: str, tmp_path) -> Iterator[LiveDaemon]:
    """Run a fresh daemon on an already-chosen `url` (lets tests bring it up mid-test).

    TN_TEST_SHELL=<path to a tn-shell binary> (opt-in, 69ix.9): the Rust shell serves `url`
    and fronts the daemon, which runs on a private port; tests talk to the shell."""
    shell = os.environ.get("TN_TEST_SHELL")
    if shell:
        with _shell_fronted(shell, url, tmp_path) as daemon:
            yield daemon
        return
    with _daemon(url, url, tmp_path) as daemon:
        yield daemon


@contextmanager
def _daemon(url: str, public_url: str, tmp_path) -> Iterator[LiveDaemon]:
    spec = harness.daemon_spec()
    if harness.is_attached():
        pytest.skip(f"{harness.ENV}={spec}: a black-box test needs a daemon it can start")
    if why := harness.binary_missing(spec):
        pytest.fail(why)
    env = {"TN_PUBLIC_URL": public_url} if public_url != url else {}
    with harness.process_daemon(
        spec, Path(tmp_path) / "bb-daemon", shared_fixture_source(), env=env,
        port=int(url.rsplit(":", 1)[1]),
    ) as d:  # fmt: skip
        yield LiveDaemon(d.url)


@contextmanager
def _shell_fronted(shell: str, url: str, tmp_path) -> Iterator[LiveDaemon]:
    inner = f"http://127.0.0.1:{_free_port()}"
    with _daemon(inner, url, tmp_path):
        port = url.rsplit(":", 1)[1]
        proc = subprocess.Popen([shell, "serve", "--port", port, "--upstream", inner])
        try:
            _wait_healthy(url, proc.poll)
            yield LiveDaemon(url)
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


@pytest.fixture
def live_daemon(tmp_path) -> Iterator[LiveDaemon]:
    url = f"http://127.0.0.1:{_free_port()}"
    with spawned_daemon(url, tmp_path) as daemon:
        yield daemon


@dataclass
class Wire:
    """A fresh daemon reached through its wire protocols only: `target` its MCP URL (what
    `mcp.Client` takes), `url` its base URL, `http()` an httpx client on it."""

    target: str
    url: str

    def http(self, **kw) -> httpx.Client:
        return httpx.Client(base_url=self.url, timeout=60, **kw)


@pytest.fixture
def wire(tmp_path) -> Iterator[Wire]:
    url = f"http://127.0.0.1:{_free_port()}"
    with spawned_daemon(url, tmp_path) as d:
        yield Wire(d.mcp_url, d.url)


def pytest_collection_modifyitems(config, items) -> None:
    """Tests through a daemon fixture are `blackbox`: `-m blackbox` selects what runs against
    TN_TEST_DAEMON, `-m "not blackbox"` the rest (the compute package, in-process)."""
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
