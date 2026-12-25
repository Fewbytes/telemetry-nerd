"""A Python daemon's data dir carries over to the binary (spec 2026-12-24 section 7.2, decision 3;
69ix.27.19). `tests/fixtures/data-dir-0.1` is a data dir the Python daemon of release 0.1.1
wrote (the golden `main` session, then checkpointed; gzipped): its workspace.db still holds the
catalog tables, lacks the columns added since (workspaces.kind, panel_data, ...), and its
series.duckdb is DuckDB 1.5.6's storage. The binary migrates the first and reads the second as is.
"""

from __future__ import annotations

import gzip
import json
import shutil
import sqlite3
import subprocess
from pathlib import Path

import anyio
import httpx
import pytest
from mcp import Client
from mcp.types import TextContent

from tests.blackbox import harness

FIXTURE = Path(__file__).resolve().parents[1] / "fixtures" / "data-dir-0.1"
# the 0.1.1 daemon's answers on this dir (`GET /api/panels/<id>/data` 200 without compute)
PLAIN_PANELS = ["p10", "p11", "p12", "p13", "p27", "p6", "p7", "p8", "p9"]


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


async def _show(url: str, dataset: str) -> dict:
    async with Client(f"{url}/mcp") as c:
        r = await c.call_tool(
            "show", {"dataset": dataset, "question": "carried over?", "compute": []}
        )
    block = r.content[0]
    assert isinstance(block, TextContent) and not r.is_error, block
    return json.loads(block.text)


def _tables(db: Path) -> set[str]:
    with sqlite3.connect(db) as con:
        return {r[0] for r in con.execute("SELECT name FROM sqlite_master WHERE type = 'table'")}


def test_a_python_0_1_data_dir_opens_migrated(old_dir: Path):
    spec = harness.daemon_spec()
    with harness.process_daemon(
        spec, old_dir, "http://127.0.0.1:9", env={"TN_COMPUTE": "off"}
    ) as d:
        panels = httpx.get(f"{d.url}/api/panels").json()
        assert len(panels) == 25
        ws = httpx.get(f"{d.url}/api/workspace").json()
        assert ws["workspace"]["id"] == "w1" and ws["workspace"]["kind"] == "investigation"
        assert [h["id"] for h in ws["hypotheses"]] == ["h1", "h2"]
        for p in PLAIN_PANELS:
            r = httpx.get(f"{d.url}/api/panels/{p}/data")
            assert r.status_code == 200, (p, r.text[:300])
        # a dataset with rows, from the DuckDB 1.5.6 file
        out = anyio.run(_show, d.url, "d70")
        data = httpx.get(f"{d.url}/api/panels/{out['panel']}/data")
        assert data.status_code == 200, data.text[:300]
        assert data.json()["series"], data.text[:300]
    assert not list(old_dir.glob("series.duckdb.pre-0.3*")), "the 1.5.6 file was set aside"
    # the catalog moved out of workspace.db into catalog.db
    assert "catalog_metrics" not in _tables(old_dir / "workspace.db")
    with sqlite3.connect(old_dir / "catalog.db") as con:
        assert con.execute("SELECT COUNT(*) FROM catalog_metrics").fetchone()[0] > 0
        assert con.execute("PRAGMA user_version").fetchone()[0] == 1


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
