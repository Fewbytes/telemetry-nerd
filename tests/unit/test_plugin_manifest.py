"""Plugin/marketplace metadata stays in sync with pyproject, and the launcher is wired up."""

from __future__ import annotations

import hashlib
import importlib.util
import json
import platform
import shutil
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[2]
LAUNCH = ROOT / "scripts" / "tn-launch"

_spec = importlib.util.spec_from_file_location("check_version", ROOT / "scripts/check_version.py")
check_version = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(check_version)


def test_versions_in_sync():
    assert check_version.check() == []


def test_tag_must_match_version():
    version = check_version.versions()["pyproject.toml"]
    assert check_version.check(f"v{version}") == []
    assert check_version.check("v999.0.0")


def test_plugin_metadata_complete():
    plugin = json.loads((ROOT / ".claude-plugin/plugin.json").read_text())
    for key in ("name", "version", "description", "homepage", "repository", "keywords"):
        assert plugin[key]
    assert plugin["repository"] == "https://github.com/Fewbytes/telemetry-nerd"
    market = json.loads((ROOT / ".claude-plugin/marketplace.json").read_text())
    assert [p["name"] for p in market["plugins"]] == [plugin["name"], "debugging"]
    assert market["plugins"][0]["source"] == "./"


def test_debugging_plugin_is_standalone():
    # Installable on its own (own manifest + skill under plugins/debugging) and shipped with the
    # main plugin too (triage loads it): one copy, listed as an extra skills path in plugin.json.
    market = json.loads((ROOT / ".claude-plugin/marketplace.json").read_text())
    entry = next(p for p in market["plugins"] if p["name"] == "debugging")
    root = ROOT / entry["source"]
    manifest = json.loads((root / ".claude-plugin/plugin.json").read_text())
    assert manifest["name"] == "debugging"
    assert "version" not in manifest  # the marketplace entry carries it (check_version.py)
    skill = (root / "skills/debugging/SKILL.md").read_text()
    assert skill.startswith("---\nname: debugging\n")
    assert not (ROOT / "skills/debugging").exists()
    main = json.loads((ROOT / ".claude-plugin/plugin.json").read_text())
    assert main["skills"] == ["./skills/", "./plugins/debugging/skills/"]
    assert "the `debugging` skill" in (ROOT / "skills/triage/SKILL.md").read_text()


def test_mcp_and_hooks_use_launcher():
    # Installed / --plugin-dir: the manifest's mcpServers (it replaces a same-named server from the
    # root .mcp.json) uses plain ${CLAUDE_PLUGIN_ROOT}, which Claude Code substitutes. The
    # shell-default form `${CLAUDE_PLUGIN_ROOT:-.}` is not substituted for plugins and resolves to
    # the session cwd (eval finding 981).
    plugin = json.loads((ROOT / ".claude-plugin/plugin.json").read_text())
    pmcp = plugin["mcpServers"]["telemetry-nerd"]
    assert pmcp["args"] == ["${CLAUDE_PLUGIN_ROOT}/scripts/tn-launch", "bridge"]
    mcp = json.loads((ROOT / ".mcp.json").read_text())["mcpServers"]["telemetry-nerd"]
    assert pmcp["env"] == mcp["env"]
    hooks = json.loads((ROOT / "hooks/hooks.json").read_text())["hooks"]
    cmds = [h["command"] for ev in hooks.values() for g in ev for h in g["hooks"]]
    assert cmds and all("scripts/tn-launch" in c for c in cmds)
    assert LAUNCH.stat().st_mode & 0o111


def test_project_mcp_json_launches_from_repo_subdirectory(tmp_path):
    # Dev (this repo as the project, no plugin): the session may start in any subdirectory, so
    # the launcher path is found from git, not from the cwd.
    repo = tmp_path / "repo"
    (repo / "scripts").mkdir(parents=True)
    (repo / "docs").mkdir()
    (repo / "scripts/tn-launch").write_text('echo "launched: $*"\n')
    subprocess.run(["git", "init", "-q", str(repo)], check=True)
    mcp = json.loads((ROOT / ".mcp.json").read_text())["mcpServers"]["telemetry-nerd"]
    r = subprocess.run(
        [mcp["command"], *mcp["args"]],
        cwd=repo / "docs",
        capture_output=True,
        text=True,
        check=False,
    )
    assert (r.returncode, r.stdout) == (0, "launched: bridge\n"), r.stderr


def _run(*args: str, path: str, root: Path = ROOT, env: dict[str, str] | None = None):
    env = {"PATH": path, "CLAUDE_PLUGIN_ROOT": str(root), **(env or {})}
    return subprocess.run(
        [shutil.which("sh"), str(LAUNCH), *args],
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )


@pytest.fixture
def fake_bin(tmp_path):
    b = tmp_path / "bin"
    b.mkdir()
    tn = b / "telemetry-nerd"
    tn.write_text('#!/bin/sh\necho "installed: $*"\n')
    tn.chmod(0o755)
    return b


def test_launcher_prefers_path_install(fake_bin):
    r = _run("bridge", path=f"{fake_bin}:/usr/bin:/bin")
    assert r.returncode == 0 and r.stdout == "installed: bridge\n"


def test_launcher_fails_loudly_without_install(tmp_path):
    r = _run("bridge", path="/usr/bin:/bin", root=tmp_path)
    assert r.returncode == 127
    assert r.stdout == ""  # stdout is the MCP channel
    assert "uv tool install" in r.stderr


def test_launcher_ensure_hook_never_fails(tmp_path):
    r = _run("ensure", path="/usr/bin:/bin", root=tmp_path)
    assert r.returncode == 0 and "uv tool install" in r.stdout


def test_launcher_falls_back_to_source_checkout(tmp_path):
    b = tmp_path / "bin"
    b.mkdir()
    (b / "uv").write_text('#!/bin/sh\necho "uv $*"\n')
    (b / "uv").chmod(0o755)
    r = _run("bridge", path=f"{b}:/usr/bin:/bin")
    assert r.stdout == f"uv run --directory {ROOT} telemetry-nerd bridge\n"


@pytest.fixture
def fake_runtime(tmp_path):
    """A fake `podman` (or `docker`) that just echoes its argv, like fake_bin for telemetry-nerd."""

    def _make(name):
        b = tmp_path / "bin"
        b.mkdir(exist_ok=True)
        rt = b / name
        rt.write_text('#!/bin/sh\necho "$0 $*"\n')
        rt.chmod(0o755)
        return b

    return _make


def test_launcher_falls_back_to_container_exec_bridge(fake_runtime, tmp_path):
    b = fake_runtime("podman")
    env = {
        "PATH": f"{b}:/usr/bin:/bin",
        "CLAUDE_PLUGIN_ROOT": str(tmp_path),  # no pyproject.toml here: no source checkout
        "TN_CONTAINER": "telemetry-nerd",
    }
    r = subprocess.run(
        [shutil.which("sh"), str(LAUNCH), "bridge"],
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    assert r.returncode == 0
    assert (
        r.stdout
        == f"{b}/podman exec -i telemetry-nerd telemetry-nerd bridge --daemon-url http://127.0.0.1:7070\n"
    )


def test_launcher_container_exec_passes_through_non_bridge_commands(fake_runtime, tmp_path):
    b = fake_runtime("podman")
    env = {
        "PATH": f"{b}:/usr/bin:/bin",
        "CLAUDE_PLUGIN_ROOT": str(tmp_path),
        "TN_CONTAINER": "telemetry-nerd",
    }
    r = subprocess.run(
        [shutil.which("sh"), str(LAUNCH), "ensure"],
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    assert r.returncode == 0
    assert r.stdout == f"{b}/podman exec -i telemetry-nerd telemetry-nerd ensure\n"


def test_launcher_container_exec_respects_container_env_for_docker(fake_runtime, tmp_path):
    b = fake_runtime("docker")
    env = {
        "PATH": f"{b}:/usr/bin:/bin",
        "CLAUDE_PLUGIN_ROOT": str(tmp_path),
        "TN_CONTAINER": "telemetry-nerd",
        "CONTAINER": "docker",
    }
    r = subprocess.run(
        [shutil.which("sh"), str(LAUNCH), "bridge"],
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    assert r.returncode == 0
    assert "docker exec -i telemetry-nerd telemetry-nerd bridge" in r.stdout


def test_launcher_ignores_tn_container_without_runtime(tmp_path):
    # TN_CONTAINER set but neither podman nor docker on PATH: falls through to the normal
    # fail-loudly path, not a crash. Uses an empty dir rather than the real /usr/bin:/bin --
    # some CI runner images ship podman there, which would find a real runtime and take the
    # TN_CONTAINER branch instead of the fail-loudly one this test checks.
    empty_bin = tmp_path / "empty-bin"
    empty_bin.mkdir()
    env = {
        "PATH": str(empty_bin),
        "CLAUDE_PLUGIN_ROOT": str(tmp_path),
        "TN_CONTAINER": "telemetry-nerd",
    }
    r = subprocess.run(
        [shutil.which("sh"), str(LAUNCH), "bridge"],
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    assert r.returncode == 127
    assert "uv tool install" in r.stderr


def _broken_cli(directory: Path) -> Path:
    directory.mkdir()
    tn = directory / "telemetry-nerd"
    tn.write_text(
        "#!/bin/sh\necho \"ModuleNotFoundError: No module named 'botocore'\" >&2\nexit 1\n"
    )
    tn.chmod(0o755)
    return directory


def test_launcher_skips_broken_path_install_for_a_later_working_one(fake_bin, tmp_path):
    broken = _broken_cli(tmp_path / "stale")
    r = _run("bridge", path=f"{broken}:{fake_bin}:/usr/bin:/bin")
    assert r.returncode == 0 and r.stdout == "installed: bridge\n"
    assert f"skipping broken {broken}/telemetry-nerd" in r.stderr
    assert "No module named 'botocore'" in r.stderr


def test_launcher_ensure_reports_broken_install_in_session_context(tmp_path):
    broken = _broken_cli(tmp_path / "stale")
    r = _run("ensure", path=f"{broken}:/usr/bin:/bin", root=tmp_path)
    assert r.returncode == 0
    assert f"skipping broken {broken}/telemetry-nerd" in r.stdout
    assert "No module named 'botocore'" in r.stdout


def test_launcher_bridge_with_only_broken_install_fails_naming_it(tmp_path):
    broken = _broken_cli(tmp_path / "stale")
    r = _run("bridge", path=f"{broken}:/usr/bin:/bin", root=tmp_path)
    assert r.returncode == 127 and r.stdout == ""
    assert "No module named 'botocore'" in r.stderr


# --- Rust shell route (TN_SHELL=rust, 69ix.10) ----------------------------------------------


def _fake_shell(path: Path, starts: bool = True) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    run = '[ "${1:-}" = --version ] && exit 0\necho "rust: $* launcher=$TN_SHELL_LAUNCHER"'
    path.write_text(f"#!/bin/sh\n{run if starts else 'exit 1'}\n")
    path.chmod(0o755)
    return path


@pytest.mark.parametrize(
    ("args", "routed"),
    [
        (["bridge"], "bridge"),
        (["bridge", "--no-autostart"], "bridge --no-autostart"),
        (["ensure"], "hook ensure"),
        (["pending", "--consumer", "c"], "hook pending --consumer c"),
    ],
)
def test_launcher_routes_to_rust_shell_when_opted_in(fake_bin, tmp_path, args, routed):
    shell = _fake_shell(tmp_path / "tn-shell")
    opt = {"TN_SHELL": "rust", "TN_SHELL_BIN": str(shell)}
    r = _run(*args, path=f"{fake_bin}:/usr/bin:/bin", root=tmp_path, env=opt)
    assert (r.returncode, r.stdout) == (0, f"rust: {routed} launcher={LAUNCH}\n"), r.stderr


def test_launcher_keeps_python_by_default_and_for_other_commands(fake_bin, tmp_path):
    shell = _fake_shell(tmp_path / "tn-shell")
    path = f"{fake_bin}:/usr/bin:/bin"
    assert _run("bridge", path=path, root=tmp_path).stdout == "installed: bridge\n"
    bin_only = {"TN_SHELL_BIN": str(shell)}  # names the binary, does not opt in
    assert _run("bridge", path=path, root=tmp_path, env=bin_only).stdout == "installed: bridge\n"
    forced = {"TN_SHELL": "python", "TN_SHELL_BIN": str(shell)}
    assert _run("bridge", path=path, root=tmp_path, env=forced).stdout == "installed: bridge\n"
    rust = {"TN_SHELL": "rust", "TN_SHELL_BIN": str(shell)}
    assert _run("serve", path=path, root=tmp_path, env=rust).stdout == "installed: serve\n"
    container = {**rust, "TN_CONTAINER": "tn"}
    assert _run("ensure", path=path, root=tmp_path, env=container).stdout == "installed: ensure\n"


def test_launcher_falls_back_to_python_without_a_working_binary(fake_bin, tmp_path):
    path = f"{fake_bin}:/usr/bin:/bin"
    r = _run("ensure", path=path, root=tmp_path, env={"TN_SHELL": "rust"})
    assert r.stdout == "installed: ensure\n"
    assert "tn-shell: no binary" in r.stderr
    broken = _fake_shell(tmp_path / "broken", starts=False)
    r = _run(
        "bridge", path=path, root=tmp_path, env={"TN_SHELL": "rust", "TN_SHELL_BIN": str(broken)}
    )
    assert r.stdout == "installed: bridge\n"
    assert "does not start" in r.stderr


def test_launcher_prefers_a_source_checkout_build(fake_bin, tmp_path):
    _fake_shell(tmp_path / "rust/tn-shell/target/release/tn-shell")
    r = _run("ensure", path=f"{fake_bin}:/usr/bin:/bin", root=tmp_path, env={"TN_SHELL": "rust"})
    assert r.stdout.startswith("rust: hook ensure")


_TARGETS = {
    ("Linux", "x86_64"): "x86_64-unknown-linux-musl",
    ("Linux", "aarch64"): "aarch64-unknown-linux-musl",
    ("Darwin", "arm64"): "aarch64-apple-darwin",
    ("Darwin", "x86_64"): "x86_64-apple-darwin",
}


@pytest.fixture
def release(tmp_path):
    """A pinned release asset served from a file:// URL, and the plugin root pinning it."""
    target = _TARGETS.get((platform.system(), platform.machine()))
    if target is None or not (shutil.which("curl") or shutil.which("wget")):
        pytest.skip("no release target for this platform, or no curl/wget")
    asset = _fake_shell(tmp_path / "releases" / "v9.9.9" / f"tn-shell-{target}")
    sha = hashlib.sha256(asset.read_bytes()).hexdigest()
    root = tmp_path / "plugin"
    (root / "scripts").mkdir(parents=True)
    (root / "scripts/tn-shell.pins").write_text(
        f"# comment\n9.9.9 other-target 00\n9.9.9 {target} {sha}\n"
    )
    env = {
        "TN_SHELL": "rust",
        "TN_SHELL_RELEASE_URL": f"file://{tmp_path / 'releases'}",
        "TN_SHELL_CACHE": str(tmp_path / "cache"),
    }
    return root, env, asset, tmp_path / "cache" / sha / "tn-shell"


def test_launcher_downloads_verifies_and_caches_the_pinned_binary(fake_bin, release):
    root, env, asset, cached = release
    path = f"{fake_bin}:/usr/bin:/bin"
    # the per-prompt hook never downloads: Python until a bridge or ensure has fetched it
    r = _run("pending", path=path, root=root, env=env)
    assert r.stdout == "installed: pending\n" and "not downloaded yet" in r.stderr
    assert not cached.exists()
    r = _run("ensure", path=path, root=root, env=env)
    assert r.stdout.startswith("rust: hook ensure"), r.stderr
    assert cached.read_bytes() == asset.read_bytes()
    asset.unlink()  # from now on, the cache alone
    assert _run("pending", path=path, root=root, env=env).stdout.startswith("rust: hook pending")
    assert list(cached.parent.iterdir()) == [cached]  # no partial download left behind


def test_launcher_refuses_a_binary_whose_sha256_does_not_match_the_pin(fake_bin, release):
    root, env, asset, cached = release
    asset.write_text(asset.read_text() + "# tampered\n")
    r = _run("bridge", path=f"{fake_bin}:/usr/bin:/bin", root=root, env=env)
    assert r.stdout == "installed: bridge\n"
    assert "sha256 mismatch" in r.stderr
    assert not cached.exists()
    assert list(cached.parent.iterdir()) == []
