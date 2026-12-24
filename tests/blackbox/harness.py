"""Black-box daemon harness (69ix.22): run a daemon as a process and talk to it over the wire.

`TN_TEST_DAEMON` selects the daemon under test:

* unset: in-process (a thread runs uvicorn over the real ASGI app; tests may reach `service`);
* `python`: this checkout's Python daemon as a subprocess (`python -m telemetry_nerd.cli serve`);
* a command: a binary path or a command line, run as a subprocess. Placeholders `{port}`,
  `{data_dir}`, `{source_url}` and `{source_flavor}` are substituted; a command without them
  gets `serve --port {port} --data-dir {data_dir} --source-url {source_url} --source-flavor
  {source_flavor}` appended (the CLI both daemons share);
* `http://...` / `https://...`: an already-running daemon at that URL. Nothing is spawned, so its
  state is shared and its source is whatever it was started with: only the golden comparer
  accepts this form (tests that need a fresh daemon skip).

A process daemon gets a fresh data dir and an isolated environment: `TN_*` variables of the
caller are dropped (except the ones a test passes), `XDG_DATA_HOME` points into the data dir.
"""

from __future__ import annotations

import os
import shlex
import socket
import subprocess
import sys
import threading
import time
from collections.abc import Iterator, Mapping
from contextlib import contextmanager
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

import httpx

ENV = "TN_TEST_DAEMON"
ROOT = Path(__file__).resolve().parents[2]
_SERVE_TAIL = (
    "serve --port {port} --data-dir {data_dir} --source-url {source_url} "
    "--source-flavor {source_flavor}"
)
_PLACEHOLDERS = ("{port}", "{data_dir}", "{source_url}", "{source_flavor}")


def daemon_spec() -> str | None:
    """The TN_TEST_DAEMON value, or None for in-process."""
    return os.environ.get(ENV) or None


def is_blackbox() -> bool:
    return daemon_spec() is not None


def is_attached() -> bool:
    spec = daemon_spec()
    return spec is not None and spec.startswith(("http://", "https://"))


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def wait_healthy(url: str, dead, timeout_s: float = 30.0, path: str = "/api/health") -> None:
    deadline = time.monotonic() + timeout_s
    while True:
        try:
            if httpx.get(f"{url}{path}", timeout=0.5).status_code == 200:
                return
        except httpx.HTTPError:
            pass
        if dead() or time.monotonic() > deadline:
            raise RuntimeError(f"{url} did not become healthy ({path})")
        time.sleep(0.05)


@dataclass
class Daemon:
    """A running daemon. `service` is the in-process TelemetryService, None for a process."""

    url: str
    data_dir: Path | None = None
    source_url: str | None = None
    service: Any = None
    proc: subprocess.Popen | None = None
    kind: str = "inprocess"  # inprocess | process | attached
    extra: dict[str, Any] = field(default_factory=dict)

    @property
    def mcp_url(self) -> str:
        return f"{self.url}/mcp"


def _clean_env(extra: Mapping[str, str] | None, data_dir: Path) -> dict[str, str]:
    env = {k: v for k, v in os.environ.items() if not k.startswith("TN_")}
    env["XDG_DATA_HOME"] = str(data_dir / "xdg")
    # the daemon opens the user's browser for a Charts panel with no UI tab (and OAuth logins):
    # never from a test daemon (webbrowser runs $BROWSER with the URL; `true` ignores it)
    env["BROWSER"] = "true"
    env.setdefault("POLARS_MAX_THREADS", "1")
    env.update(extra or {})
    return env


def _argv(spec: str, values: Mapping[str, str]) -> list[str]:
    if spec == "python":
        base = [sys.executable, "-m", "telemetry_nerd.cli"]
        tail = shlex.split(_SERVE_TAIL)
    else:
        base = shlex.split(spec)
        tail = [] if any(p in spec for p in _PLACEHOLDERS) else shlex.split(_SERVE_TAIL)
    return [arg.format(**values) for arg in [*base, *tail]]


@contextmanager
def process_daemon(
    spec: str,
    data_dir: Path,
    source_url: str,
    *,
    flavor: str = "prometheus",
    env: Mapping[str, str] | None = None,
    port: int | None = None,
    log_path: Path | None = None,
) -> Iterator[Daemon]:
    port = port or free_port()
    url = f"http://127.0.0.1:{port}"
    data_dir.mkdir(parents=True, exist_ok=True)
    values = {
        "port": str(port),
        "data_dir": str(data_dir),
        "source_url": source_url,
        "source_flavor": flavor,
    }
    log = open(log_path or data_dir / "daemon.log", "ab")  # noqa: SIM115
    proc = subprocess.Popen(
        _argv(spec, values),
        cwd=ROOT,
        env=_clean_env(env, data_dir),
        stdout=log,
        stderr=subprocess.STDOUT,
    )
    try:
        wait_healthy(url, lambda: proc.poll() is not None)
        yield Daemon(url, data_dir, source_url, proc=proc, kind="process")
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=10)
        log.close()


@contextmanager
def threaded_app(app, port: int) -> Iterator[str]:
    import uvicorn

    url = f"http://127.0.0.1:{port}"
    server = uvicorn.Server(
        uvicorn.Config(app, host="127.0.0.1", port=port, log_level="warning", access_log=False)
    )
    thread = threading.Thread(target=server.run, daemon=True)
    thread.start()
    try:
        wait_healthy(url, lambda: not thread.is_alive())
        yield url
    finally:
        server.should_exit = True
        thread.join(timeout=10)


@contextmanager
def inprocess_daemon(
    data_dir: Path, source_url: str, *, flavor: str = "prometheus", port: int | None = None
) -> Iterator[Daemon]:
    """The production wiring (`build_service` over a data dir), served from a thread."""
    from telemetry_nerd.api.app import create_app
    from telemetry_nerd.config import Settings
    from telemetry_nerd.core.bootstrap import build_service
    from telemetry_nerd.mcp.server import build_mcp

    port = port or free_port()
    settings = Settings(
        data_dir=data_dir, source_url=source_url, source_flavor=flavor, port=port, ui_dir=None
    )
    service = build_service(settings)
    app = create_app(service, None, mcp=build_mcp(service, settings.ui_url))
    with threaded_app(app, port) as url:
        yield Daemon(url, data_dir, source_url, service=service)


@contextmanager
def start_daemon(
    data_dir: Path,
    source_url: str,
    *,
    flavor: str = "prometheus",
    env: Mapping[str, str] | None = None,
    spec: str | None = None,
) -> Iterator[Daemon]:
    """The daemon TN_TEST_DAEMON names (or `spec`), fresh, on `source_url`."""
    spec = spec if spec is not None else daemon_spec()
    if spec is None:
        with inprocess_daemon(data_dir, source_url, flavor=flavor) as d:
            yield d
    elif spec.startswith(("http://", "https://")):
        wait_healthy(spec.rstrip("/"), lambda: False, timeout_s=5)
        yield Daemon(spec.rstrip("/"), kind="attached")
    else:
        with process_daemon(spec, data_dir, source_url, flavor=flavor, env=env) as d:
            yield d


@contextmanager
def fixture_source(
    data_dir: Path, *, env: Mapping[str, str] | None = None, hours: int = 6
) -> Iterator[str]:
    """The promfixture PromQL source as a subprocess (seeded with the synthetic demo series
    anchored at its start; TN_TEST_NOW_MS in `env` freezes that anchor). Yields its URL."""
    port = free_port()
    url = f"http://127.0.0.1:{port}"
    data_dir.mkdir(parents=True, exist_ok=True)
    log = open(data_dir / "promfixture.log", "ab")  # noqa: SIM115
    proc = subprocess.Popen(
        [
            sys.executable,
            "-m",
            "telemetry_nerd.devtools.promfixture",
            "--port",
            str(port),
            "--hours",
            str(hours),
        ],
        cwd=ROOT,
        env=_clean_env(env, data_dir),
        stdout=log,
        stderr=subprocess.STDOUT,
    )
    try:
        wait_healthy(url, lambda: proc.poll() is not None, path="/api/v1/status/buildinfo")
        yield url
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            proc.kill()
        log.close()


def import_series(source_url: str, text: str) -> None:
    """Add exposition-format series to a fixture source (the VictoriaMetrics import API)."""
    r = httpx.post(f"{source_url}/api/v1/import/prometheus", content=text.encode(), timeout=30)
    r.raise_for_status()
