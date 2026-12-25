"""The exec-loop kernel (`telemetry-nerd-compute kernel`, spec 2026-12-24 section 7.3 decision 5):
what a cell answers, and the ingest plan the Rust daemon stores (slow: real kernels)."""

from __future__ import annotations

import json

import pytest
import pytest_asyncio

from telemetry_nerd.kernels.manager import KernelConfig, KernelManager
from telemetry_nerd.mcp.server import build_mcp
from tests.unit.fakes import make_service
from tests.unit.test_mcp import call, text_of
from tests.unit.test_run_code_kernel import BOOTSTRAP

pytestmark = pytest.mark.slow
module_loop = pytest.mark.asyncio(loop_scope="module")


@pytest_asyncio.fixture(loop_scope="module", scope="module")
async def mgr(tmp_path_factory):
    m = KernelManager(KernelConfig(root=tmp_path_factory.mktemp("kernels"), interrupt_grace_s=1))
    yield m
    await m.aclose()


@module_loop
async def test_cells_answer_like_a_notebook(mgr):
    r = await mgr.execute("a", "x = [1, 2]\nx;")
    assert (r.status, r.result) == ("ok", None)  # a trailing ; shows nothing
    r = await mgr.execute("a", "x.append(3)  # a comment\nx")
    assert r.result == "[1, 2, 3]"
    r = await mgr.execute("a", "None")
    assert (r.status, r.result) == ("ok", None)
    r = await mgr.execute("a", "display({'a': 1})\nprint('p', end='')")
    assert r.stdout == "{'a': 1}\np"
    r = await mgr.execute("a", "def f(:\n  pass")
    assert r.status == "error" and r.error.startswith("SyntaxError")
    assert "<cell" in r.traceback and "Traceback" not in r.traceback
    r = await mgr.execute("a", "import sys\nsys.exit(4)")
    assert (r.status, r.error, r.restarted) == ("error", "SystemExit: 4", False)
    r = await mgr.execute("a", "def g():\n    raise KeyError('k')\ng()")
    assert r.error == "KeyError: 'k'"
    # the cell's frames, with their source lines; none of the kernel's own
    assert "raise KeyError('k')" in r.traceback and "loop.py" not in r.traceback
    assert (await mgr.execute("a", "_")).result == "[1, 2, 3]"  # the last result, as `_`


@module_loop
async def test_ingest_plan_is_what_the_python_daemon_stores(tmp_path, mgr):
    svc = make_service(tmp_path, kernels=mgr, runs_root=tmp_path / "runs")
    mcp = build_mcp(svc, "http://x")
    await call(mcp, "query", {"expr": "up", "start": "now-2h", "end": "now-1h"})
    out = json.loads(text_of(await call(mcp, "run_code", {"code": BOOTSTRAP, "inputs": ["d1"]})))
    assert out["status"] == "ok", out
    plan = await mgr.ingest_plan("w1", tmp_path / "runs" / out["code_node"], out["code_node"])
    [o] = plan["outputs"]
    stored = svc.datasets.meta(out["outputs"][0]["dataset"])
    assert o["op"] == "put" and o["name"] == "out1" and plan["issues"] == []
    a = o["args"]
    assert (a["source"], a["expr"], a["step_ms"], a["rng"]) == (
        stored.source, stored.expr, stored.step_ms, [stored.start_ms, stored.end_ms],
    )  # fmt: skip
    assert a["lineage"]["producer"] == stored.producer
    assert a["lineage"]["uncertainty"] == stored.uncertainty
    assert (o["parents"], o["caveats"], o["rows"]) == (stored.parents, stored.source_caveats, 482)
    import polars as pl

    rows = pl.read_ipc(o["tables"]["rows"])
    assert rows.columns == ["ts_ms", "series_id", "avg", "min", "max", "count", "lo", "hi"]
    assert rows.height == 482
