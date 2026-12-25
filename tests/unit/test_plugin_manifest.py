"""Plugin/marketplace metadata stays in sync with pyproject, and the launcher is wired up."""

from __future__ import annotations

import importlib.util
import json
import subprocess
from pathlib import Path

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
