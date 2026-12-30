"""Black-box checks of the Rust shell's stdio bridge (`tn-shell bridge`, 69ix.9).

Opt-in: skipped unless TN_TEST_SHELL names a built tn-shell binary
(`cargo build --release --manifest-path rust/Cargo.toml -p tn-shell`). With it set, `live_daemon`
is itself fronted by `tn-shell serve` (conftest), so the bridge goes shell -> shell -> daemon
binary. Speaks raw JSON-RPC lines over stdio, as Claude Code does. The hooks are compared with
the daemon binary's (`telemetry-nerd hook`), which replaced the Python CLI they were first
checked against (69ix.27.4).
"""

from __future__ import annotations

import json
import os
import signal
import socket
import subprocess
import threading
import time
from collections.abc import Iterator
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any
from urllib.parse import parse_qs, urlsplit

import httpx
import pytest

from tests.blackbox.harness import first_workspace

SHELL = os.environ.get("TN_TEST_SHELL")
ROOT = Path(__file__).resolve().parents[2]
#: the daemon binary's hooks (`telemetry-nerd hook ensure|pending`), what tn-shell's are checked by
BINARY = os.environ.get("TN_TEST_DAEMON") or str(ROOT / "rust/target/release/telemetry-nerd")
BIN_HOOK = [BINARY, "hook"]
pytestmark = pytest.mark.skipif(not SHELL, reason="TN_TEST_SHELL (a tn-shell binary) not set")


class StdioPeer:
    def __init__(
        self,
        daemon_url: str | None,
        env: dict[str, str] | None = None,
        args: list[str] = (),
        base: dict[str, str] | None = None,
    ) -> None:
        """`env` on top of `base` (default: this process's environment)."""
        assert SHELL is not None
        url_args = ["--daemon-url", daemon_url] if daemon_url else []
        self.proc = subprocess.Popen(
            [SHELL, "bridge", *url_args, *args],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            env={**(os.environ if base is None else base), "RUST_LOG": "warn", **(env or {})},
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

    def initialize(self) -> dict[str, Any]:
        res = self.request(
            "initialize",
            {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "blackbox", "version": "1"},
            },
        )
        self.send({"jsonrpc": "2.0", "method": "notifications/initialized"})
        return res["result"]

    def close(self) -> None:
        assert self.proc.stdin is not None
        self.proc.stdin.close()
        self.proc.wait(timeout=10)


def test_bridge_reports_hook_presence_and_leaves_delivery_to_the_hook(live_daemon):
    d = live_daemon.url
    peer = StdioPeer(d, env={"TN_CONSUMER": "claude-rs1"})

    wid = first_workspace(d)

    def status() -> dict[str, Any]:
        params = {"consumer": "claude-rs1", "workspace": wid}
        return httpx.get(f"{d}/api/channel/status", params=params).json()

    try:
        peer.initialize()
        deadline = time.monotonic() + 10
        while status()["status"] != "terminal":
            assert time.monotonic() < deadline, "bridge never reported presence"
            time.sleep(0.05)
        assert status()["mode"] == "hook"
        httpx.post(f"{d}/api/w/{wid}/threads", json={"text": "why?", "anchor": None})
        time.sleep(0.3)
        peer.request("ping")
        assert peer.notifications == []
        assert status()["delivered_up_to"] == 0
        claim = httpx.post(f"{d}/api/channel/claim", json={"consumer": "claude-rs1"}).json()
        assert "why?" in claim["content"]
    finally:
        peer.close()


def _until(cond, what: str, timeout: float = 10) -> None:
    deadline = time.monotonic() + timeout
    while not cond():
        assert time.monotonic() < deadline, what
        time.sleep(0.05)


def _session_env(sid_var: str, sid: str) -> dict[str, str]:
    """A Claude Code session's environment: its id in `sid_var`, no other id or consumer."""
    env = {
        k: v
        for k, v in os.environ.items()
        if k not in ("TN_CONSUMER", "CLAUDE_SESSION_ID", "CLAUDE_CODE_SESSION_ID")
    }
    return {**env, sid_var: sid}


@pytest.fixture
def plain_daemon(tmp_path) -> Iterator[str]:
    """A daemon the shell's bridge reaches directly (not behind the `serve` front, which speaks
    for all its MCP clients as one): its URL."""
    from tests.unit.conftest import _daemon

    url = f"http://127.0.0.1:{_free_port()}"
    with _daemon(url, url, tmp_path) as d:
        yield d.url


def test_a_restarted_claude_code_session_gets_what_the_ended_one_did_not(plain_daemon, tmp_path):
    """ukbj.26: restart Claude Code, then type in the UI before the new session makes an MCP
    call. The ended session's bridge is gone, so it holds nothing back: the new session's first
    prompt hook gets what was sent to the old one and what was sent in between. The session id
    comes from CLAUDE_CODE_SESSION_ID, the variable Claude Code exports (ukbj.23)."""
    d = plain_daemon

    def status(consumer: str, wid: str) -> dict[str, Any]:
        params = {"consumer": consumer, "workspace": wid}
        return httpx.get(f"{d}/api/channel/status", params=params).json()

    old = StdioPeer(d, base=_session_env("CLAUDE_CODE_SESSION_ID", "old-1"))
    try:
        old.initialize()
        res = old.request("tools/call", {"name": "workspace_get", "arguments": {}})["result"]
        assert not res.get("isError"), res
        wid = first_workspace(d)
        # its MCP calls and its bridge are one agent, the one its hook claims as
        _until(lambda: status("claude-old-1", wid)["bound"] == ["claude-old-1"], "never bound")
        r = httpx.post(f"{d}/api/w/{wid}/threads", json={"text": "before the restart"})
        assert r.status_code == 200
    finally:
        old.close()  # the session ends without its prompt hook having run
    _until(lambda: status("claude-old-1", wid)["status"] == "offline", "old bridge never left")
    assert status("claude-old-1", wid)["bound"] == [], "an ended session is no recipient"
    r = httpx.post(f"{d}/api/w/{wid}/threads", json={"text": "while restarting"})
    assert r.status_code == 200
    new = StdioPeer(d, base=_session_env("CLAUDE_CODE_SESSION_ID", "new-1"))
    try:
        new.initialize()
        _until(lambda: status("claude-new-1", wid)["status"] == "terminal", "new bridge never came")
        assert SHELL is not None
        env = {
            **_hook_env(tmp_path, TN_DAEMON_URL=d),
            "CLAUDE_CODE_SESSION_ID": "new-1",
        }
        got = _run([SHELL, "hook", "pending"], env, '{"session_id": "new-1"}')
        assert got.returncode == 0, got.stderr
        assert "before the restart" in got.stdout and "while restarting" in got.stdout, got.stdout
        again = _run([SHELL, "hook", "pending"], env, '{"session_id": "new-1"}')
        assert again.stdout == ""
        assert status("claude-new-1", wid)["undelivered"] == []
    finally:
        new.close()


def test_the_session_id_falls_back_to_claude_session_id(plain_daemon):
    d = plain_daemon
    peer = StdioPeer(d, base=_session_env("CLAUDE_SESSION_ID", "legacy-1"))
    try:
        peer.initialize()
        sessions = lambda: httpx.get(f"{d}/api/channel/sessions").json()["sessions"]
        _until(
            lambda: any(s["consumer"] == "claude-legacy-1" for s in sessions()),
            "the bridge never connected as claude-legacy-1",
        )
    finally:
        peer.close()


def test_bridge_survives_daemon_down_at_start(tmp_path):
    # --no-autostart: the settings URL as is, as `telemetry-nerd bridge --no-autostart` does
    # (an explicit --daemon-url must be healthy, see test_bridge_explicit_unhealthy_url_exits)
    env = {"TN_DATA_DIR": str(tmp_path), "TN_PORT": "9"}  # nothing listens on the discard port
    peer = StdioPeer(None, env=env, args=["--no-autostart"])
    try:
        peer.initialize()
        assert peer.request("tools/list")["result"]["tools"] == []
        res = peer.request("tools/call", {"name": "workspace_get", "arguments": {}})["result"]
        assert res["isError"]
        assert "daemon unreachable" in res["content"][0]["text"]
    finally:
        peer.close()


# --- daemon autostart, hooks (69ix.10, 69ix.12) -------------------------------------------------


def _free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def _hook_env(tmp_path: Path, **extra: str) -> dict[str, str]:
    """A clean settings environment: own data dir and port, no daemon URL or consumer leaking in."""
    env = {
        k: v
        for k, v in os.environ.items()
        if k
        not in (
            "TN_DAEMON_URL",
            "TN_CONSUMER",
            "TN_PUBLIC_URL",
            "TN_HOST",
            "CLAUDE_SESSION_ID",
            "CLAUDE_CODE_SESSION_ID",
        )
    }
    env.update(
        TN_DATA_DIR=str(tmp_path / "data"),
        TN_PORT=str(_free_port()),
        TN_SOURCE_URL="http://127.0.0.1:9",
        RUST_LOG="warn",
    )
    env.update(extra)
    return env


def _run(cmd: list[str], env: dict[str, str], stdin: str = "") -> subprocess.CompletedProcess:
    return subprocess.run(
        cmd, env=env, input=stdin, capture_output=True, text=True, timeout=60, check=False
    )


def _both(hook: list[str], env: dict[str, str], stdin: str = "") -> tuple[tuple, tuple]:
    """(returncode, stdout) of the binary's hook and of the shell's, same env and stdin."""
    assert SHELL is not None
    py = _run([*BIN_HOOK, *hook], env, stdin)
    rs = _run([SHELL, "hook", *hook], env, stdin)
    return (py.returncode, py.stdout), (rs.returncode, rs.stdout)


class StubDaemon:
    """Canned daemon API answers, so the binary's and the shell's hooks see identical responses."""

    def __init__(self) -> None:
        self.routes: dict[str, tuple[int, str]] = {"/api/health": (200, '{"ok": true}')}
        self.seen: list[tuple[str, str, str]] = []  # (method, path, consumer)
        stub = self

        class Handler(BaseHTTPRequestHandler):
            def _answer(self, method: str) -> None:
                parts = urlsplit(self.path)
                consumer = parse_qs(parts.query).get("consumer", [""])[0]
                if method == "POST":
                    body = self.rfile.read(int(self.headers.get("content-length") or 0))
                    consumer = json.loads(body or b"{}").get("consumer", "")
                stub.seen.append((method, parts.path, consumer))
                status, text = stub.routes.get(parts.path, (404, "{}"))
                data = text.encode()
                self.send_response(status)
                self.send_header("content-type", "application/json")
                self.send_header("content-length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

            def do_GET(self) -> None:
                self._answer("GET")

            def do_POST(self) -> None:
                self._answer("POST")

            def log_message(self, *args: Any) -> None:
                pass

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def close(self) -> None:
        self.server.shutdown()
        self.server.server_close()


@pytest.fixture
def stub():
    s = StubDaemon()
    yield s
    s.close()


def _claim(content: Any, seqs: Any = (3, 4)) -> str:
    return json.dumps({"content": content, "seqs": list(seqs), "live": False})


@pytest.mark.parametrize(
    "routes",
    [
        {"/api/channel/claim": (200, _claim("why the dip? «p3»\nsecond line"))},
        {"/api/channel/claim": (200, json.dumps({"content": None, "live": True}))},
        {"/api/channel/claim": (200, _claim(None))},
        {"/api/channel/claim": (409, _claim("x", ()))},
        {"/api/channel/claim": (500, "{}")},
        {"/api/channel/claim": (200, "not json")},
        {"/api/health": (200, '{"ok": false}')},
    ],
    ids=["delivers", "refused", "nothing", "claim-409", "claim-500", "bad-json", "unhealthy"],
)
def test_pending_output_matches_the_binary(stub, tmp_path, routes):
    stub.routes.update(routes)
    env = _hook_env(tmp_path, TN_DAEMON_URL=stub.url)
    py, rs = _both(["pending"], env, '{"session_id": "s-1"}')
    assert rs == py
    assert rs[0] == 0


@pytest.mark.parametrize(
    ("stdin", "extra", "args", "consumer"),
    [
        ('{"session_id": "abc-123", "hook_event_name": "x"}', {}, [], "claude-abc-123"),
        ('{"session_id": 42}', {}, [], "claude-42"),
        ("not json", {}, [], "claude"),
        ('{"session_id": ""}', {}, [], "claude"),
        ('{"session_id": "abc"}', {"TN_CONSUMER": "claude-mine"}, [], "claude-mine"),
        ('{"session_id": "abc"}', {"TN_CONSUMER": "claude-mine"}, ["--consumer", "x"], "x"),
    ],
)
def test_pending_consumer_matches_the_binary(stub, tmp_path, stdin, extra, args, consumer):
    stub.routes["/api/channel/claim"] = (200, _claim("hi"))
    env = _hook_env(tmp_path, TN_DAEMON_URL=stub.url, **extra)
    py, rs = _both(["pending", *args], env, stdin)
    assert rs == py
    consumers = {c for m, p, c in stub.seen if p.startswith("/api/channel/")}
    assert consumers == {consumer}


@pytest.mark.parametrize(
    "summary",
    [
        (200, '{"lessons": {"vm": 2, "prom": 1}, "pending": 3}'),
        (200, '{"lessons": {}, "pending": 0}'),
        (200, '{"lessons": {"vm": 1.0}, "pending": 2.0}'),
        (200, '{"pending": true}'),
        (500, "{}"),
        (200, "not json"),
    ],
    ids=["both", "none", "floats", "bool", "500", "bad-json"],
)
def test_ensure_output_matches_the_binary(stub, tmp_path, summary):
    """The state file points at a healthy daemon: neither spawns, both print the same context."""
    stub.routes["/api/proposals/summary"] = summary
    env = _hook_env(tmp_path)
    data = Path(env["TN_DATA_DIR"])
    data.mkdir()
    (data / "daemon.json").write_text(json.dumps({"url": stub.url, "pid": 0}))
    py, rs = _both(["ensure"], env)
    assert rs == py
    assert rs[0] == 0 and rs[1].startswith(f"Telemetry Nerd workspace: {stub.url}\n")


@pytest.mark.parametrize(
    "health",
    [
        '{"ok": true, "compute": {"state": "not_installed", "reason": "not_installed"}}',
        '{"ok": true, "compute": {"state": "version_mismatch", "reason": "version_mismatch"}}',
        '{"ok": true, "compute": {"state": "disabled", "reason": "disabled", "workers": 0}}',
        '{"ok": true, "compute": {"state": "crash_loop", "reason": "crash_loop"}}',
        '{"ok": true, "compute": {"state": "ready", "workers": 2}}',
        '{"ok": true, "compute": {"state": "idle", "workers": 0}}',
        '{"ok": true, "compute": "weird"}',
    ],
    ids=["not-installed", "mismatch", "off", "crash-loop", "ready", "idle", "bad-block"],
)
def test_ensure_compute_line_matches_the_binary(stub, tmp_path, health):
    """SessionStart says once when compute cannot answer (spec 5.1); both shells word it alike."""
    stub.routes["/api/health"] = (200, health)
    stub.routes["/api/proposals/summary"] = (200, "{}")
    env = _hook_env(tmp_path)
    data = Path(env["TN_DATA_DIR"])
    data.mkdir()
    (data / "daemon.json").write_text(json.dumps({"url": stub.url, "pid": 0}))
    py, rs = _both(["ensure"], env)
    assert rs == py
    lines = rs[1].splitlines()
    if any(k in health for k in ("not_installed", "mismatch", "disabled", "crash_loop")):
        assert len(lines) == 2 and "compute" in lines[1]
    else:
        assert len(lines) == 1


def test_ensure_with_unhealthy_tn_daemon_url_matches_the_binary(tmp_path):
    env = _hook_env(tmp_path, TN_DAEMON_URL="http://127.0.0.1:9")
    py, rs = _both(["ensure"], env)
    assert (
        rs
        == py
        == (
            0,
            (
                "Telemetry Nerd daemon not running: no healthy daemon at "
                "TN_DAEMON_URL=http://127.0.0.1:9\n"
            ),
        )
    )


def test_hooks_reject_invalid_env_like_the_binary(tmp_path):
    env = _hook_env(tmp_path, TN_PORT="70x70")
    for hook in (["ensure"], ["pending"]):
        py, rs = _both(hook, env)
        assert py[0] == rs[0] == 1 and py[1] == rs[1] == ""


def test_pending_against_live_daemon_once(live_daemon, tmp_path):
    env = _hook_env(tmp_path, TN_DAEMON_URL=live_daemon.url)
    wid = first_workspace(live_daemon.url)
    httpx.post(f"{live_daemon.url}/api/w/{wid}/threads", json={"text": "why the dip?"})
    assert SHELL is not None
    first = _run([SHELL, "hook", "pending"], env, '{"session_id": "live-1"}')
    assert first.returncode == 0
    assert first.stdout.startswith('<telemetry-nerd-ui-events seqs="')
    assert "why the dip?" in first.stdout
    again = _run([SHELL, "hook", "pending"], env, '{"session_id": "live-1"}')
    assert (again.returncode, again.stdout) == (0, "")


def _spawn_counter(tmp_path: Path) -> tuple[str, Path]:
    """A TN_DAEMON_CMD that records each spawn, then runs the daemon binary (`serve ...`)."""
    log = tmp_path / "spawns.txt"
    script = tmp_path / "daemon-cli"
    script.write_text(f'#!/bin/sh\necho "$*" >> {log}\nexec {BINARY} "$@"\n')
    script.chmod(0o755)
    return str(script), log


@contextmanager
def _reaped_daemon(env: dict[str, str]) -> Iterator[Path]:
    """Yields the data dir; on exit, stops whatever daemon its daemon.json names."""
    data = Path(env["TN_DATA_DIR"])
    try:
        yield data
    finally:
        try:
            pid = json.loads((data / "daemon.json").read_text())["pid"]
        except (OSError, ValueError, KeyError):
            pid = None
        if pid:
            os.kill(pid, signal.SIGTERM)
            deadline = time.monotonic() + 15
            while time.monotonic() < deadline:
                try:
                    os.kill(pid, 0)
                except ProcessLookupError:
                    break
                time.sleep(0.1)


def test_ensure_autostarts_one_daemon(tmp_path):
    cli, spawns = _spawn_counter(tmp_path)
    env = _hook_env(tmp_path, TN_DAEMON_CMD=cli)
    url = f"http://127.0.0.1:{env['TN_PORT']}"
    assert SHELL is not None
    with _reaped_daemon(env) as data:
        r = _run([SHELL, "hook", "ensure"], env)
        assert (r.returncode, r.stdout) == (0, f"Telemetry Nerd workspace: {url}\n"), r.stderr
        state = json.loads((data / "daemon.json").read_text())
        assert state["url"] == url and state["pid"] > 0
        assert httpx.get(f"{url}/api/health").json()["ok"]
        args = spawns.read_text().split()
        assert args[:3] == ["serve", "--data-dir", str(data)]
        assert args[args.index("--port") + 1] == env["TN_PORT"]
        # the daemon outlives the hook (own session), and a second ensure reuses it
        again = _run([SHELL, "hook", "ensure"], env)
        assert again.stdout == r.stdout
        assert len(spawns.read_text().splitlines()) == 1
        # and so does the binary's hook, against the daemon the shell's started
        py = _run([*BIN_HOOK, "ensure"], env)
        assert py.stdout == r.stdout


def test_concurrent_shell_and_binary_starts_yield_one_daemon(tmp_path):
    """Four shell hooks and two of the binary's at once on an empty data dir: one daemon."""
    cli, _ = _spawn_counter(tmp_path)
    env = _hook_env(tmp_path, TN_DAEMON_CMD=cli)
    assert SHELL is not None
    cmds = [[SHELL, "hook", "ensure"]] * 4 + [[*BIN_HOOK, "ensure"]] * 2
    with _reaped_daemon(env) as data:
        procs = [
            subprocess.Popen(c, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            for c in cmds
        ]
        outs = [p.communicate(timeout=60) for p in procs]
        url = f"http://127.0.0.1:{env['TN_PORT']}"
        assert [o for o, _ in outs] == [f"Telemetry Nerd workspace: {url}\n"] * len(cmds), outs
        # one serve process on this data dir (a loser of the start race exits)
        time.sleep(1)
        serves = [p for p in Path("/proc").iterdir() if p.name.isdigit() and _serves(p, str(data))]
        assert len(serves) == 1, serves


def _serves(proc: Path, data_dir: str) -> bool:
    try:
        argv = (proc / "cmdline").read_bytes().split(b"\0")
    except OSError:
        return False
    return b"serve" in argv and data_dir.encode() in argv


def test_bridge_autostarts_daemon(tmp_path):
    cli, spawns = _spawn_counter(tmp_path)
    env = _hook_env(tmp_path, TN_DAEMON_CMD=cli)
    with _reaped_daemon(env) as data:
        peer = StdioPeer(None, env=env)
        try:
            info = peer.initialize()
            url = f"http://127.0.0.1:{env['TN_PORT']}"
            assert url in info["instructions"]
            names = {t["name"] for t in peer.request("tools/list")["result"]["tools"]}
            assert {"query", "workspace_get"} <= names
            assert json.loads((data / "daemon.json").read_text())["url"] == url
            assert len(spawns.read_text().splitlines()) == 1
        finally:
            peer.close()


def test_bridge_restarts_a_daemon_that_died(tmp_path):
    """69ix.13: the bridge that autostarted the daemon starts it again on the next tool call."""
    cli, spawns = _spawn_counter(tmp_path)
    env = _hook_env(tmp_path, TN_DAEMON_CMD=cli)
    with _reaped_daemon(env) as data:
        peer = StdioPeer(None, env=env)
        try:
            peer.initialize()
            tools = peer.request("tools/list")["result"]["tools"]
            pid = json.loads((data / "daemon.json").read_text())["pid"]
            # a crash (SIGTERM would wait for the bridge's open connections to close)
            os.kill(pid, signal.SIGKILL)
            deadline = time.monotonic() + 15
            while _proc_state(pid) not in ("Z", "X"):
                assert time.monotonic() < deadline, "the daemon did not stop"
                time.sleep(0.1)
            res = peer.request("tools/call", {"name": "workspace_get", "arguments": {}})["result"]
            assert not res.get("isError"), res
            assert len(spawns.read_text().splitlines()) == 2
            assert json.loads((data / "daemon.json").read_text())["pid"] != pid
            # the same daemon version: the same tools, nothing announced
            assert peer.request("tools/list")["result"]["tools"] == tools
            assert not [n for n in peer.notifications if "list_changed" in n.get("method", "")]
        finally:
            peer.close()


def _proc_state(pid: int) -> str:
    try:
        return Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()[0]
    except OSError:
        return "X"


def test_bridge_explicit_unhealthy_url_exits(tmp_path):
    """As `telemetry-nerd bridge --daemon-url`: an explicit URL is never spawned, must be up."""
    assert SHELL is not None
    env = _hook_env(tmp_path)
    for cmd, extra in (
        ([SHELL, "bridge", "--daemon-url", "http://127.0.0.1:9"], {}),
        ([SHELL, "bridge"], {"TN_DAEMON_URL": "http://127.0.0.1:9"}),
    ):
        r = subprocess.run(
            cmd,
            env={**env, **extra},
            input="",
            capture_output=True,
            text=True,
            timeout=10,
            check=False,
        )
        assert (r.returncode, r.stdout) == (1, "")
        assert "daemon not healthy at http://127.0.0.1:9" in r.stderr
    assert not (tmp_path / "data" / "daemon.json").exists()


def test_launcher_routes_hooks_to_the_binary(stub, tmp_path):
    """tn-launch with TN_BIN (69ix.27.1): the binary it names runs the hook, same output as the
    daemon binary's."""
    stub.routes["/api/proposals/summary"] = (200, '{"lessons": {"vm": 2}, "pending": 1}')
    env = _hook_env(tmp_path, TN_DAEMON_URL=stub.url, TN_BIN=str(SHELL))
    rust = _run(["sh", str(ROOT / "scripts/tn-launch"), "ensure"], env)
    python = _run([*BIN_HOOK, "ensure"], env)
    assert (rust.returncode, rust.stdout) == (python.returncode, python.stdout)
    assert "launcher" not in rust.stderr
