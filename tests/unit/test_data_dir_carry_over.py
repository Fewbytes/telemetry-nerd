"""An older data dir under the 0.3 binary (docs/upgrading-0.3.md; design workspace-scoping
section 10, "Data"). `tests/fixtures/data-dir-0.1` is a data dir the Python daemon of release 0.1.1
wrote (gzipped): its series.duckdb is DuckDB 1.5.6's storage, which carries over as is; its
workspace.db is not imported (no backwards compatibility in 0.3.0) and is left where it is.
"""

from __future__ import annotations

import gzip
import hashlib
import shutil
import subprocess
from pathlib import Path

import httpx
import pytest

from tests.blackbox import harness

FIXTURE = Path(__file__).resolve().parents[1] / "fixtures" / "data-dir-0.1"


@pytest.fixture
def old_dir(tmp_path: Path) -> Path:
    spec = harness.daemon_spec()
    if harness.is_attached():
        pytest.skip(f"{harness.ENV}={spec}: needs a daemon it can start on a data dir")
    if why := harness.binary_missing(spec):
        pytest.fail(why)
    data = tmp_path / "data"
    data.mkdir()
    for name in ("workspace.db", "series.duckdb"):
        with gzip.open(FIXTURE / f"{name}.gz") as src, (data / name).open("wb") as dst:
            shutil.copyfileobj(src, dst)
    return data


def _digest(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def test_an_old_data_dir_keeps_its_series_and_starts_fresh_workspaces(old_dir: Path):
    old_ws = _digest(old_dir / "workspace.db")
    spec = harness.daemon_spec()
    with harness.process_daemon(
        spec, old_dir, "http://127.0.0.1:9", env={"TN_COMPUTE": "off"}
    ) as d:
        listed = httpx.get(f"{d.url}/api/workspaces").json()["workspaces"]
        # a fresh investigation, none of the old file's
        assert [w["kind"] for w in listed] == ["investigation"]
        assert listed[0]["id"].startswith("w_") and listed[0]["counts"]["panels"] == 0
    assert not list(old_dir.glob("series.duckdb.pre-0.3*")), "the 1.5.6 file was set aside"
    assert _digest(old_dir / "workspace.db") == old_ws, "the 0.2 file is left as it was"
    log = (old_dir / "daemon.log").read_text()
    assert "workspace.db" in log and "0.2" in log, log[-2000:]


def test_a_series_duckdb_in_use_is_never_set_aside(old_dir: Path, tmp_path: Path):
    """A second daemon on the same data dir fails on the DuckDB lock: it must not take the
    running daemon's file for an unreadable one."""
    spec = harness.daemon_spec()
    with harness.process_daemon(spec, old_dir, "http://127.0.0.1:9", env={"TN_COMPUTE": "off"}):
        port = harness.free_port()
        r = subprocess.run(
            [spec, "serve", "--port", str(port), "--data-dir", str(old_dir)],
            env=harness._clean_env({"TN_COMPUTE": "off"}, tmp_path / "second"),
            capture_output=True,
            check=False,
            text=True,
            timeout=60,
        )
        assert r.returncode != 0
        assert "lock" in r.stderr.lower(), r.stderr[-2000:]
        assert (old_dir / "series.duckdb").exists()
        assert not list(old_dir.glob("series.duckdb.pre-0.3*"))
