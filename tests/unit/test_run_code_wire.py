"""run_code over the wire (69ix.26): the same answers from the Python daemon and the Rust binary
(`TN_TEST_DAEMON=python`, `TN_TEST_DAEMON=$PWD/rust/target/release/telemetry-nerd`).

query -> run_code with a declared input (bootstrap CI via tn.put, an exact count, a fit and its
prediction) -> outputs ingested with lineage; kernel state across runs; failing and timed-out
runs; rerun_code; code_get paging; GET /api/code, /api/code/{id}, POST /api/code/{id}/rerun.
Slow (a real kernel per daemon)."""

from __future__ import annotations

import json

import pytest

from tests.unit.test_mcp import call, text_of

pytestmark = pytest.mark.slow

INTERVAL = """
import numpy as np
df = tn.dataset("d1").sort("series_id", "ts_ms")
out = df.select("ts_ms", "series_id", "avg").with_columns(
    lo=pl.col("avg") - 0.5, hi=pl.col("avg") + 0.5)
print(tn.put(out, like="d1", uncertainty={"method": "bootstrap", "level": 0.95}))
"""
FIT = """
pred = tn.dataset("d1").select("ts_ms", "series_id", "avg").with_columns(
    lo=pl.col("avg") - 1, hi=pl.col("avg") + 1)
tn.put_fit("linear", {"slope": {"value": 2.0, "interval": [1.5, 2.5]}}, method="OLS",
           diagnostics={"residuals": "flat"}, prediction=pred,
           prediction_meta={"like": "d1", "uncertainty": {"method": "OLS band", "level": 0.95}})
"""


def ok(r) -> dict:
    assert not r.is_error, text_of(r)
    return json.loads(text_of(r))


async def test_run_code_end_to_end(wire):
    if not wire.blackbox:
        pytest.skip("needs a daemon process with tier-2 wired (TN_TEST_DAEMON)")
    mcp = wire.target
    ok(await call(mcp, "query", {"expr": "up", "start": "now-2h", "end": "now-1h"}))
    out = ok(await call(mcp, "run_code", {"code": "x = 41\nprint('hi')\nx + 1"}))
    assert (out["code_node"], out["status"], out["exec_status"]) == ("c1", "ok", "ok")
    assert (out["stdout"], out["result"], out["outputs"]) == ("hi\n", "42", [])
    assert ok(await call(mcp, "run_code", {"code": "x"}))["result"] == "41"

    out = ok(await call(mcp, "run_code", {"code": INTERVAL, "inputs": ["d1"]}))
    assert out["status"] == "ok", out
    (o,) = out["outputs"]
    assert (o["dataset"], o["representation"], o["parents"]) == ("d2", "bucket_agg", ["d1"])
    assert o["uncertainty"] == {"method": "bootstrap", "level": 0.95, "kind": "confidence"}
    assert o["series"] and "last_interval" in o["series"][0]

    out = ok(await call(mcp, "run_code", {"code": FIT, "inputs": ["d1"]}))
    assert out["status"] == "ok", out
    fit, pred = out["outputs"]
    assert (fit["representation"], fit["params"]) == (
        "estimate", {"slope": {"value": 2.0, "interval": [1.5, 2.5]}}
    )  # fmt: skip
    assert pred["parents"][0] == fit["dataset"], "a prediction names its fit first"

    failed = ok(await call(mcp, "run_code", {"code": "1/0"}))
    assert (failed["status"], failed["error"]) == ("failed", "ZeroDivisionError: division by zero")
    assert "<cell" in failed["traceback"]

    slow = ok(await call(mcp, "run_code", {"code": "import time\ntime.sleep(30)", "timeout_s": 1}))
    assert (slow["status"], slow["exec_status"]) == ("failed", "timeout")
    assert ok(await call(mcp, "run_code", {"code": "x"}))["result"] == "41", "state survives"

    again = ok(await call(mcp, "rerun_code", {"code_node": "c1"}))
    assert (again["rerun_of"], again["result"]) == ("c1", "42")

    page = ok(await call(mcp, "code_get", {"code_node": "c1", "part": "code", "limit": 5}))
    assert (page["text"], page["next_offset"], page["total_chars"]) == ("x = 4", 5, 24)
    r = await call(mcp, "code_get", {"code_node": "c1", "part": "nope"})
    assert r.is_error and "must be one of all, stdout, stderr, traceback, code" in text_of(r)
    r = await call(mcp, "rerun_code", {"code_node": "c99"})
    assert r.is_error and "code c99 not found" in text_of(r)
    r = await call(mcp, "run_code", {"code": "1", "inputs": ["d99"]})
    assert r.is_error

    with wire.http() as http:
        nodes = http.get("/api/code").json()
        assert [n["id"] for n in nodes][:3] == ["c1", "c2", "c3"]
        assert "code" not in nodes[0] and nodes[2]["outputs"] == ["d2"]
        full = http.get("/api/code/c1").json()
        assert (full["code"], full["stdout"]) == ("x = 41\nprint('hi')\nx + 1", "hi\n")
        assert http.get("/api/code/c99").status_code == 404
        rerun = http.post("/api/code/c2/rerun", json={})
        assert rerun.status_code == 200, rerun.text
        assert (rerun.json()["rerun_of"], rerun.json()["author"]) == ("c2", "user")
