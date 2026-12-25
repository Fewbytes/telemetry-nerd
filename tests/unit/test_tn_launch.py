"""scripts/tn-launch (69ix.27.1, spec 8.4): which telemetry-nerd binary runs, and its download.

Black-box: the launcher runs under `sh` with a controlled PATH and plugin root; the binaries are
shell scripts that print how they were called; the release is a local HTTP server (no network).
"""

from __future__ import annotations

import hashlib
import json
import os
import platform
import shutil
import subprocess
import threading
import time
from collections.abc import Iterator
from dataclasses import dataclass, field
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[2]
LAUNCH = ROOT / "scripts" / "tn-launch"
SH = shutil.which("sh") or "/bin/sh"
SYS_PATH = "/usr/bin:/bin"

_PLATFORMS = {
    ("Linux", "x86_64"): ("x86_64-unknown-linux-musl", "linux-x64"),
    ("Linux", "aarch64"): ("aarch64-unknown-linux-musl", "linux-arm64"),
    ("Darwin", "arm64"): ("aarch64-apple-darwin", "darwin-arm64"),
    ("Darwin", "x86_64"): ("x86_64-apple-darwin", "darwin-x64"),
}
TARGET, NPM_PLATFORM = _PLATFORMS.get((platform.system(), platform.machine()), (None, None))
needs_target = pytest.mark.skipif(TARGET is None, reason="no release target for this platform")


def fake_binary(path: Path, name: str | None = None) -> Path:
    """An executable that prints `<name>: <args> TN_DAEMON=<value>` and exits 0."""
    path.parent.mkdir(parents=True, exist_ok=True)
    label = name or path.name
    path.write_text(f'#!/bin/sh\necho "{label}: $* TN_DAEMON=${{TN_DAEMON:-}}"\n')
    path.chmod(0o755)
    return path


def run(
    *args: str,
    root: Path,
    env: dict[str, str] | None = None,
    path: str = SYS_PATH,
    timeout: float = 30,
) -> subprocess.CompletedProcess[str]:
    full = {
        "PATH": path,
        "CLAUDE_PLUGIN_ROOT": str(root),
        "HOME": str(root / "home"),
        **(env or {}),
    }
    return subprocess.run(
        [SH, str(LAUNCH), *args],
        env=full,
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        timeout=timeout,
        check=False,
    )


@pytest.fixture
def plugin(tmp_path: Path) -> Path:
    """An empty plugin root (no pins, no build, no node_modules)."""
    root = tmp_path / "plugin"
    (root / "scripts").mkdir(parents=True)
    return root


# --- a local release server ------------------------------------------------------------------


@dataclass
class Release:
    url: str
    assets: dict[str, bytes] = field(default_factory=dict)
    requests: list[str] = field(default_factory=list)
    gate: threading.Event = field(default_factory=threading.Event)
    held: set[str] = field(default_factory=set)

    def add(self, version: str, binary: str, body: bytes) -> str:
        self.assets[f"/v{version}/{binary}-{TARGET}"] = body
        return hashlib.sha256(body).hexdigest()


@pytest.fixture
def release() -> Iterator[Release]:
    state = Release(url="")

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self) -> None:
            state.requests.append(self.path)
            if self.path in state.held:
                state.gate.wait(30)
            body = state.assets.get(self.path)
            if body is None:
                self.send_response(404)
                self.end_headers()
                return
            self.send_response(200)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *args: object) -> None:
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    state.url = f"http://127.0.0.1:{server.server_address[1]}"
    t = threading.Thread(target=server.serve_forever, daemon=True)
    t.start()
    yield state
    state.gate.set()
    server.shutdown()
    server.server_close()


def _script(label: str) -> bytes:
    return f'#!/bin/sh\necho "{label}: $* TN_DAEMON=${{TN_DAEMON:-}}"\n'.encode()


@pytest.fixture
def pinned(plugin: Path, release: Release, tmp_path: Path):
    """The plugin pins v9.9.9 of both binaries, served by `release`; the cache is the plugin
    data dir. Returns (env, the download directory)."""
    if TARGET is None:
        pytest.skip("no release target for this platform")
    if not (shutil.which("curl") or shutil.which("wget")):
        pytest.skip("no curl or wget")
    sha = release.add("9.9.9", "telemetry-nerd", _script("downloaded telemetry-nerd"))
    shell_sha = release.add("9.9.9", "tn-shell", _script("downloaded tn-shell"))
    (plugin / "scripts/telemetry-nerd.pins").write_text(
        f"# comment\n9.9.9 other-target 00\n9.9.9 {TARGET} {sha}\n"
    )
    (plugin / "scripts/tn-shell.pins").write_text(f"9.9.9 {TARGET} {shell_sha}\n")
    data = tmp_path / "plugin-data"
    env = {"CLAUDE_PLUGIN_DATA": str(data), "TN_RELEASE_URL": release.url}
    return env, data / "bin" / sha


def wait_until(cond, timeout: float = 20) -> None:
    end = time.monotonic() + timeout
    while not cond():
        if time.monotonic() > end:
            raise AssertionError("timed out")
        time.sleep(0.05)


def no_lock(dl_dir: Path) -> bool:
    return not list(dl_dir.parent.glob(".download-*.lock"))


# --- resolution ------------------------------------------------------------------------------


@pytest.mark.parametrize(
    ("args", "called"),
    [
        (["bridge"], "bridge"),
        (["bridge", "--no-autostart"], "bridge --no-autostart"),
        (["ensure"], "hook ensure"),
        (["pending", "--consumer", "c"], "hook pending --consumer c"),
    ],
)
def test_bridge_and_hooks_run_tn_shell_beside_the_binary(plugin, tmp_path, args, called):
    tn = fake_binary(tmp_path / "dist/telemetry-nerd")
    fake_binary(tmp_path / "dist/tn-shell")
    r = run(*args, root=plugin, env={"TN_BIN": str(tn)})
    assert (r.returncode, r.stdout) == (0, f"tn-shell: {called} TN_DAEMON=rust\n"), r.stderr


def test_other_commands_and_a_lone_binary_run_telemetry_nerd(plugin, tmp_path):
    tn = fake_binary(tmp_path / "dist/telemetry-nerd")
    env = {"TN_BIN": str(tn)}
    assert run("serve", "--port", "1", root=plugin, env=env).stdout == (
        "telemetry-nerd: serve --port 1 TN_DAEMON=rust\n"
    )
    # no tn-shell beside it: telemetry-nerd runs the bridge and hooks itself
    assert (
        run("ensure", root=plugin, env=env).stdout == "telemetry-nerd: hook ensure TN_DAEMON=rust\n"
    )
    assert run("bridge", root=plugin, env=env).stdout == "telemetry-nerd: bridge TN_DAEMON=rust\n"


def test_an_explicit_tn_daemon_is_kept(plugin, tmp_path):
    tn = fake_binary(tmp_path / "dist/telemetry-nerd")
    r = run("bridge", root=plugin, env={"TN_BIN": str(tn), "TN_DAEMON": "python"})
    assert r.stdout == "telemetry-nerd: bridge TN_DAEMON=python\n"


def test_no_python_and_no_path_install_is_used(plugin, tmp_path):
    # a `telemetry-nerd` (the old Python CLI) and `uv` on PATH, a source checkout's pyproject:
    # none of them is a binary the launcher runs
    b = tmp_path / "path"
    fake_binary(b / "telemetry-nerd", "python cli")
    fake_binary(b / "uv")
    fake_binary(b / "python3")
    (plugin / "pyproject.toml").write_text("[project]\n")
    (plugin / "src/telemetry_nerd").mkdir(parents=True)
    for use_source in ("", "1"):
        r = run("bridge", root=plugin, path=f"{b}:{SYS_PATH}", env={"TN_USE_SOURCE": use_source})
        assert r.returncode == 127 and r.stdout == ""
        assert "python cli" not in r.stderr and "uv:" not in r.stderr


def test_source_build_with_tn_use_source_beats_the_npm_package_and_the_pin(plugin, pinned):
    env, _dl_dir = pinned
    fake_binary(plugin / "rust/target/release/telemetry-nerd", "source build")
    assert run("serve", root=plugin, env={**env, "TN_USE_SOURCE": "1"}).stdout.startswith(
        "source build: serve"
    )


def test_source_build_is_used_when_nothing_is_pinned(plugin):
    fake_binary(plugin / "rust/target/release/telemetry-nerd", "source build")
    fake_binary(plugin / "rust/target/release/tn-shell", "source shell")
    assert run("ensure", root=plugin).stdout == "source shell: hook ensure TN_DAEMON=rust\n"


@needs_target
def test_the_npm_platform_package_comes_before_the_download(plugin, pinned, release):
    env, dl_dir = pinned
    pkg = plugin / f"node_modules/telemetry-nerd-{NPM_PLATFORM}/bin"
    fake_binary(pkg / "telemetry-nerd", "npm telemetry-nerd")
    fake_binary(pkg / "tn-shell", "npm tn-shell")
    fake_binary(plugin / "rust/target/release/telemetry-nerd", "source build")
    assert run("bridge", root=plugin, env=env).stdout == "npm tn-shell: bridge TN_DAEMON=rust\n"
    assert run("serve", root=plugin, env=env).stdout.startswith("npm telemetry-nerd: serve")
    assert release.requests == [] and not dl_dir.exists()


@needs_target
def test_an_npm_binary_without_its_exec_bit_is_made_executable(plugin):
    tn = fake_binary(plugin / f"node_modules/telemetry-nerd-{NPM_PLATFORM}/bin/telemetry-nerd")
    tn.chmod(0o644)
    assert run("serve", root=plugin).stdout.startswith("telemetry-nerd: serve")


@needs_target
def test_the_npm_package_of_another_platform_is_ignored(plugin):
    other = "darwin-arm64" if NPM_PLATFORM != "darwin-arm64" else "linux-x64"
    fake_binary(plugin / f"node_modules/telemetry-nerd-{other}/bin/telemetry-nerd")
    assert run("bridge", root=plugin).returncode == 127


def test_without_any_binary_bridge_fails_with_manual_instructions(plugin):
    r = run("bridge", root=plugin)
    assert r.returncode == 127
    assert r.stdout == ""  # stdout is the MCP channel
    for text in ("TN_BIN=", "telemetry-nerd.pins", "gh attestation verify", "docs/install.md"):
        assert text in r.stderr
    assert "uv tool install" not in r.stderr


def test_without_any_binary_ensure_reports_in_session_context_and_pending_is_silent(plugin):
    r = run("ensure", root=plugin)
    assert r.returncode == 0 and "Telemetry Nerd is not available" in r.stdout
    assert "TN_BIN=" in r.stdout
    r = run("pending", root=plugin)
    assert (r.returncode, r.stdout, r.stderr) == (0, "", "")


# --- the container route ---------------------------------------------------------------------


@pytest.fixture
def runtime(tmp_path: Path):
    def make(name: str) -> Path:
        b = tmp_path / "rt"
        b.mkdir(exist_ok=True)
        rt = b / name
        rt.write_text('#!/bin/sh\necho "$(basename "$0") $*"\n')
        rt.chmod(0o755)
        return b

    return make


@pytest.mark.parametrize(
    ("args", "inside"),
    [
        (["bridge"], "telemetry-nerd bridge --daemon-url http://127.0.0.1:7070"),
        (["ensure"], "telemetry-nerd hook ensure"),
        (["pending", "--consumer", "c"], "telemetry-nerd hook pending --consumer c"),
        (["compute", "status"], "telemetry-nerd compute status"),
    ],
)
def test_tn_container_execs_into_the_container(plugin, runtime, args, inside):
    b = runtime("podman")
    r = run(*args, root=plugin, path=f"{b}:{SYS_PATH}", env={"TN_CONTAINER": "tn"})
    assert (r.returncode, r.stdout) == (0, f"podman exec -i tn {inside}\n"), r.stderr


def test_tn_container_with_docker_and_a_daemon_url(plugin, runtime):
    b = runtime("docker")
    env = {"TN_CONTAINER": "tn", "CONTAINER": "docker", "TN_DAEMON_URL": "http://127.0.0.1:9"}
    r = run("bridge", root=plugin, path=f"{b}:{SYS_PATH}", env=env)
    assert r.stdout == "docker exec -i tn telemetry-nerd bridge --daemon-url http://127.0.0.1:9\n"


def test_tn_container_without_a_runtime_falls_through_to_the_error(plugin, tmp_path):
    empty = tmp_path / "empty"
    empty.mkdir()
    r = run("bridge", root=plugin, path=str(empty), env={"TN_CONTAINER": "tn"})
    assert r.returncode == 127
    assert "podman is not on PATH" in r.stderr


# --- the pinned download -----------------------------------------------------------------------


def test_pending_never_downloads(plugin, pinned, release):
    env, dl_dir = pinned
    r = run("pending", root=plugin, env=env)
    assert (r.returncode, r.stdout, r.stderr) == (0, "", "")
    assert release.requests == [] and not dl_dir.exists()


def test_ensure_starts_the_download_in_the_background_and_returns_at_once(plugin, pinned, release):
    env, dl_dir = pinned
    release.held.add(f"/v9.9.9/telemetry-nerd-{TARGET}")  # the download hangs until released
    t0 = time.monotonic()
    r = run("ensure", root=plugin, env=env)
    assert time.monotonic() - t0 < 10
    assert r.returncode == 0
    assert "downloading the telemetry-nerd v9.9.9 binary" in r.stdout
    wait_until(lambda: release.requests)
    assert not (dl_dir / "telemetry-nerd").exists()
    release.gate.set()
    wait_until(lambda: (dl_dir / "telemetry-nerd").exists() and no_lock(dl_dir))
    assert sorted(p.name for p in dl_dir.iterdir()) == ["telemetry-nerd", "tn-shell"]
    # from now on the cache alone, tn-shell for the hooks
    release.assets.clear()
    assert run("pending", root=plugin, env=env).stdout == (
        "downloaded tn-shell: hook pending TN_DAEMON=rust\n"
    )


def test_bridge_waits_for_the_running_download(plugin, pinned, release):
    env, _dl_dir = pinned
    asset = f"/v9.9.9/telemetry-nerd-{TARGET}"
    release.held.add(asset)
    assert run("ensure", root=plugin, env=env).returncode == 0
    wait_until(lambda: release.requests)
    full = {"PATH": SYS_PATH, "CLAUDE_PLUGIN_ROOT": str(plugin), "HOME": str(plugin), **env}
    bridge = subprocess.Popen(
        [SH, str(LAUNCH), "bridge"],
        env=full,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    time.sleep(1.5)
    assert bridge.poll() is None  # waiting, not downloading a second copy
    release.gate.set()
    out, err = bridge.communicate(timeout=30)
    assert out == "downloaded tn-shell: bridge TN_DAEMON=rust\n", err
    assert "waiting up to 120 s" in err
    assert release.requests.count(asset) == 1


def test_bridge_downloads_itself_when_no_download_runs(plugin, pinned, release):
    env, dl_dir = pinned
    r = run("bridge", root=plugin, env=env)
    assert r.stdout == "downloaded tn-shell: bridge TN_DAEMON=rust\n", r.stderr
    assert sorted(p.name for p in dl_dir.iterdir()) == ["telemetry-nerd", "tn-shell"]
    assert no_lock(dl_dir)


def test_bridge_gives_up_after_tn_download_timeout(plugin, pinned, release):
    env, dl_dir = pinned
    # a live process holds the lock and never finishes
    holder = subprocess.Popen(["sleep", "30"])
    try:
        lock = dl_dir.parent / f".download-{dl_dir.name}.lock"
        lock.mkdir(parents=True)
        (lock / "pid").write_text(f"{holder.pid}\n")
        t0 = time.monotonic()
        r = run("bridge", root=plugin, env={**env, "TN_DOWNLOAD_TIMEOUT": "2"})
        assert time.monotonic() - t0 < 15
        assert r.returncode == 127 and r.stdout == ""
        assert "did not arrive within 2 s" in r.stderr
        assert release.requests == []
    finally:
        holder.kill()
        holder.wait()


def test_a_stale_lock_is_taken_over(plugin, pinned, release):
    env, dl_dir = pinned
    dead = subprocess.Popen(["true"])
    dead.wait()
    lock = dl_dir.parent / f".download-{dl_dir.name}.lock"
    lock.mkdir(parents=True)
    (lock / "pid").write_text(f"{dead.pid}\n")
    r = run("bridge", root=plugin, env=env)
    assert r.stdout == "downloaded tn-shell: bridge TN_DAEMON=rust\n", r.stderr
    assert no_lock(dl_dir)


def test_a_binary_whose_sha256_does_not_match_the_pin_is_refused(plugin, pinned, release):
    env, dl_dir = pinned
    release.assets[f"/v9.9.9/telemetry-nerd-{TARGET}"] += b"# tampered\n"
    r = run("bridge", root=plugin, env=env)
    assert r.returncode == 127 and r.stdout == ""
    assert "sha256 mismatch" in r.stderr
    assert list(dl_dir.iterdir()) == []  # nothing cached, no .part left
    assert no_lock(dl_dir)


def test_a_tampered_tn_shell_is_dropped_and_telemetry_nerd_runs_the_bridge(plugin, pinned, release):
    env, dl_dir = pinned
    release.assets[f"/v9.9.9/tn-shell-{TARGET}"] += b"# tampered\n"
    r = run("bridge", root=plugin, env=env)
    assert r.stdout == "downloaded telemetry-nerd: bridge TN_DAEMON=rust\n"
    assert "sha256 mismatch" in r.stderr and "continuing without tn-shell" in r.stderr
    assert [p.name for p in dl_dir.iterdir()] == ["telemetry-nerd"]


def test_a_failed_download_is_an_error_with_instructions(plugin, pinned, release):
    env, _dl_dir = pinned
    release.assets.clear()  # 404
    r = run("bridge", root=plugin, env=env)
    assert r.returncode == 127
    assert "download failed" in r.stderr and "TN_BIN=" in r.stderr
    assert "releases/tag/v9.9.9" in r.stderr


def test_tn_download_0_turns_the_download_off(plugin, pinned, release):
    env, _dl_dir = pinned
    r = run("bridge", root=plugin, env={**env, "TN_DOWNLOAD": "0"})
    assert r.returncode == 127 and "TN_DOWNLOAD=0" in r.stderr
    assert release.requests == []


def test_fetch_binary_downloads_in_the_foreground(plugin, pinned, release):
    env, dl_dir = pinned
    r = run("fetch-binary", root=plugin, env=env)
    assert r.returncode == 0
    assert r.stdout == f"telemetry-nerd v9.9.9: {dl_dir}/telemetry-nerd\n"
    assert (dl_dir / "tn-shell").exists()


def test_the_cache_falls_back_to_xdg_without_claude_plugin_data(plugin, pinned, tmp_path):
    env, dl_dir = pinned
    env = {k: v for k, v in env.items() if k != "CLAUDE_PLUGIN_DATA"}
    xdg = tmp_path / "xdg"
    r = run("bridge", root=plugin, env={**env, "XDG_CACHE_HOME": str(xdg)})
    assert r.returncode == 0, r.stderr
    assert (xdg / "telemetry-nerd/bin" / dl_dir.name / "telemetry-nerd").exists()


# --- the plugin manifest -------------------------------------------------------------------------


def test_plugin_has_no_top_level_bin_and_declares_its_hosts():
    # claude.ai and Cowork refuse a plugin with a top-level bin/ directory
    assert not (ROOT / "bin").exists()
    plugin = json.loads((ROOT / ".claude-plugin/plugin.json").read_text())
    hosts = plugin["network"]["hosts"]
    assert "github.com" in hosts and "release-assets.githubusercontent.com" in hosts


def test_launcher_is_posix_sh():
    dash = shutil.which("dash")
    if dash is None:
        pytest.skip("no dash")
    r = subprocess.run([dash, "-n", str(LAUNCH)], capture_output=True, text=True, check=False)
    assert r.returncode == 0, r.stderr
    assert LAUNCH.read_text().startswith("#!/bin/sh\n")
    assert os.access(LAUNCH, os.X_OK)


def test_a_cached_plugin_finds_its_data_dir_without_claude_plugin_data(
    plugin, pinned, release, tmp_path
):
    # Bash tool commands (/telemetry-nerd:start runs `sh .../tn-launch ensure`) get no
    # CLAUDE_PLUGIN_DATA: the launcher derives it from the cache layout, so it finds the same
    # download the hooks made instead of fetching another
    env, dl_dir = pinned
    plugins = tmp_path / "claude/plugins"
    root = plugins / "cache/telemetry-nerd/telemetry-nerd/0.3.0"
    shutil.copytree(plugin, root)
    env = {k: v for k, v in env.items() if k != "CLAUDE_PLUGIN_DATA"}
    r = run("fetch-binary", root=root, env=env)
    assert r.returncode == 0, r.stderr
    data = plugins / "data/telemetry-nerd-telemetry-nerd/bin" / dl_dir.name
    assert (data / "telemetry-nerd").exists()
