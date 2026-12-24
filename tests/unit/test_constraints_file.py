"""constraints.txt is uv.lock's runtime pins, so `uv tool install -c constraints.txt` gives users
the versions the tests ran on (jesb: a bare `uv tool install` ignores the lock and once installed
duckdb 2.x while the lock still pinned 1.5.6)."""

from __future__ import annotations

import itertools
import re
import shlex
import shutil
import subprocess
from pathlib import Path

from packaging.markers import Marker

ROOT = Path(__file__).resolve().parents[2]

#: Environments a marker is evaluated in. uv versions print the same marker in different but
#: equivalent forms (iyt8: the line's uv 0.12 vs 0.14), so markers compare by meaning.
_GRID = {
    "implementation_name": ["cpython", "pypy", "PyPy"],
    "platform_python_implementation": ["CPython", "PyPy"],
    "sys_platform": ["linux", "darwin", "win32", "cygwin", "emscripten"],
    "platform_machine": ["x86_64", "aarch64", "arm64", "AMD64"],
    "python_version": ["3.12", "3.13", "3.14"],
}


def _truth(marker: str) -> tuple[bool, ...]:
    m = Marker(marker)
    envs = (dict(zip(_GRID, v, strict=True)) for v in itertools.product(*_GRID.values()))
    return tuple(m.evaluate(env) for env in envs)


def _pins(text: str) -> list[tuple[str, tuple[bool, ...] | None]]:
    """Each pin as (name==version, the marker's truth table over _GRID, or None)."""
    out = []
    for line in text.splitlines():
        if not line or line.startswith("#"):
            continue
        pin, _, marker = (part.strip() for part in line.partition(";"))
        out.append((re.sub(r"\s+", "", pin).lower(), _truth(marker) if marker else None))
    return out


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
