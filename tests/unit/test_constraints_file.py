"""constraints.txt is uv.lock's runtime pins, so `uv tool install -c constraints.txt` gives users
the versions the tests ran on (jesb: a bare `uv tool install` ignores the lock and once installed
duckdb 2.x while the lock still pinned 1.5.6)."""

from __future__ import annotations

import shlex
import shutil
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


def _pins(text: str) -> list[str]:
    return [line for line in text.splitlines() if line and not line.startswith("#")]


def test_constraints_file_matches_the_lock():
    path = ROOT / "constraints.txt"
    header = path.read_text().splitlines()[1].lstrip("# ").strip()
    cmd = shlex.split(header)
    assert cmd[:2] == ["uv", "export"] and "--frozen" in cmd and "--no-dev" in cmd
    # the same export, to stdout: no file written
    out_ix = cmd.index("-o")
    cmd = cmd[:out_ix] + cmd[out_ix + 2 :]
    uv = shutil.which("uv")
    assert uv, "uv is needed to check constraints.txt against uv.lock"
    exported = subprocess.run(
        [uv, *cmd[1:]], cwd=ROOT, capture_output=True, text=True, check=True
    ).stdout
    assert _pins(path.read_text()) == _pins(exported), (
        f"constraints.txt is out of date with uv.lock: run `{header}`"
    )
