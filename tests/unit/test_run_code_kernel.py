"""run_code end to end with a real IPython kernel (b98.4 acceptance); slow.

query (fixture source) -> run_code (bootstrap CI, tn.put with an interval) -> output ingested
with lineage -> show; failing, timed-out and crashing runs fail their node; evidence citing a
no_uncertainty output is citable, flagged."""

from __future__ import annotations

import json

import pytest
import pytest_asyncio

from telemetry_nerd.kernels.manager import KernelConfig, KernelManager
from telemetry_nerd.mcp.server import build_mcp
from tests.unit.fakes import make_service
from tests.unit.test_mcp import call, text_of

pytestmark = pytest.mark.slow
module_loop = pytest.mark.asyncio(loop_scope="module")

BOOTSTRAP = """
import numpy as np
import polars as pl
import telemetry_nerd.tn as tn

df = tn.dataset("d1").sort("series_id", "ts_ms")
rng = np.random.default_rng(7)
parts = []
for (sid,), g in df.group_by("series_id", maintain_order=True):
    v = g["avg"].to_numpy()
    # 95% bootstrap CI of the mean over a centred 9-bucket window, per bucket
    lo, hi, mean = [], [], []
    for i in range(v.size):
        w = v[max(0, i - 4): i + 5]
        boot = rng.choice(w, (400, w.size)).mean(axis=1)
        mean.append(w.mean()); lo.append(np.quantile(boot, 0.025)); hi.append(np.quantile(boot, 0.975))
    parts.append(g.select("ts_ms", "series_id").with_columns(
        avg=pl.Series(mean), lo=pl.Series(lo), hi=pl.Series(hi)))
out = pl.concat(parts)
name = tn.put(out, like="d1", description="rolling mean, 95% bootstrap CI",
              uncertainty={"method": "bootstrap", "level": 0.95})
print(name, out.height)
"""
BARE = """
import telemetry_nerd.tn as tn
tn.put(tn.dataset("d1").select("ts_ms", "series_id", "avg"), like="d1")
"""


@pytest_asyncio.fixture(loop_scope="module", scope="module")
async def kernels(tmp_path_factory):
    m = KernelManager(KernelConfig(root=tmp_path_factory.mktemp("kernels"), interrupt_grace_s=1))
    yield m
    await m.aclose()


@pytest_asyncio.fixture(loop_scope="module")
async def env(tmp_path, kernels):
    svc = make_service(tmp_path, kernels=kernels, runs_root=tmp_path / "runs")
    mcp = build_mcp(svc, "http://x")
    q = await call(mcp, "query", {"expr": "up", "start": "now-2h", "end": "now-1h"})
    assert json.loads(text_of(q))["dataset"] == "d1"
    return svc, mcp


async def run(mcp, code, **kw) -> dict:
    r = await call(mcp, "run_code", {"code": code, **kw})
    assert not r.is_error, text_of(r)
    return json.loads(text_of(r))


@module_loop
async def test_bootstrap_ci_output_has_lineage_and_shows(env):
    svc, mcp = env
    out = await run(mcp, BOOTSTRAP, inputs=["d1"])
    assert (out["code_node"], out["status"]) == ("c1", "ok"), out
    assert out["stdout"].startswith("out1 ")
    [o] = out["outputs"]
    assert o["dataset"] == "d2" and "uncertainty_status" not in o
    assert o["uncertainty"] == {"method": "bootstrap", "level": 0.95, "kind": "confidence"}
    lo, hi = o["series"][0]["last_interval"]
    assert lo <= o["series"][0]["last"] <= hi
    meta = svc.datasets.meta("d2")
    assert meta.producer["node"] == "c1" and meta.parents == ["d1"]
    assert svc.datasets.interval("d2") is not None
    node = svc.code.get("c1")
    assert node.code == BOOTSTRAP and node.inputs == ["d1"]
    assert [x.dataset for x in node.outputs] == ["d2"]

    s = await call(mcp, "show", {"dataset": "d2", "question": "Rolling mean with its 95% CI?"})
    assert not s.is_error, text_of(s)
    panel = svc.workspace.get_panel(json.loads(text_of(s))["panel"])
    assert panel.dataset_ids == ["d2"]
    # provenance: panel -> dataset -> code node
    assert svc.datasets.meta(panel.dataset_ids[0]).producer["node"] == node.id
    # the panel payload itself: unit from meta, lo/hi as the band, provenance to c1 and d1
    data = svc.panel_data(panel.id, width_px=400)
    (series,) = data["series"][:1]
    assert series["lo"] and series["hi"]
    pairs = [
        (lo, a, hi) for lo, a, hi in zip(series["lo"], series["avg"], series["hi"]) if a is not None
    ]
    assert pairs and all(lo <= a <= hi for lo, a, hi in pairs)
    dmeta = data["dataset"]
    assert dmeta["producer"] == {
        "kind": "code", "node": "c1", "output": "out1", "description": "rolling mean, 95% bootstrap CI",
    }  # fmt: skip
    assert dmeta["parents"] == ["d1"]
    assert dmeta["uncertainty"]["method"] == "bootstrap" and dmeta["uncertainty"]["level"] == 0.95
    assert panel.spec["y"].get("unit") == meta.unit  # declared by the code, or inferred from d1


@module_loop
async def test_failing_and_timed_out_code_fail_the_node(env):
    svc, mcp = env
    out = await run(mcp, "def f():\n    return {}['missing']\nf()")
    assert (out["status"], out["exec_status"]) == ("failed", "error")
    assert "KeyError" in out["error"] and "KeyError" in out["traceback"]
    assert out["outputs"] == []
    out = await run(mcp, "import time\ntime.sleep(60)", timeout_s=1)
    assert (out["status"], out["exec_status"]) == ("failed", "timeout")
    assert svc.code.get(out["code_node"]).duration_s < 30


@module_loop
async def test_crash_fails_the_node_and_reports_lost_state(env):
    _, mcp = env
    assert (await run(mcp, "kept = 1"))["status"] == "ok"
    out = await run(mcp, "import os\nos._exit(3)")
    assert (out["status"], out["exec_status"]) == ("failed", "crashed")
    assert out["restarted"] is True and "variables" in out["note"]
    after = await run(mcp, "kept")
    assert after["status"] == "failed" and "NameError" in after["error"]
    # the daemon side is fine: a re-run of the first node works on the fresh kernel
    again = await call(mcp, "rerun_code", {"code_node": "c1"})
    assert json.loads(text_of(again))["status"] == "ok"


@module_loop
async def test_no_uncertainty_output_is_citable_but_flagged_and_tn_is_bound(env):
    """Spec §5.3 (x2x): unknown uncertainty is not zero trust: cited, and the finding says so.
    1w7: the live run's code used tn.* without importing it and failed with NameError."""
    svc, mcp = env
    out = await run(mcp, BARE.replace("import telemetry_nerd.tn as tn\n", ""), inputs=["d1"])
    [o] = out["outputs"]
    assert o["uncertainty_status"] == "no_uncertainty" and "no_uncertainty" in o["caveats"]
    meta = svc.datasets.meta("d1")
    f = await call(
        mcp,
        "finding_create",
        {
            "claim": "instance i1 sits around 2",
            "scope": {"source": "default", "selector": "up", "start": meta.start_ms,
                      "end": meta.end_ms, "step": "15s", "aggregation": "mean"},
            "evidence": [{"kind": "statistic", "dataset": o["dataset"], "name": "mean",
                          "value": 2.0, "interval": [1.9, 2.1], "method": "mean"}],
        },
    )  # fmt: skip
    assert not f.is_error, text_of(f)
    flags = json.loads(text_of(f))["uncertainty"]
    assert [u["flag"] for u in flags] == ["input_uncertainty_unknown"]
    out = await run(mcp, 'print(tn.dataset("d1").height, pl.__name__, np.__name__)', inputs=["d1"])
    assert out["status"] == "ok", out
    assert out["stdout"].split()[1:] == ["polars", "numpy"]
    # a name the code rebinds stays rebound in later runs
    await run(mcp, "np = 'mine'")
    out = await run(mcp, "print(np)")
    assert out["stdout"].strip() == "mine"


SHARES = """
t = tn.table("accidents")
g = (t.group_by("road_type").agg(n=pl.len(), severe=(pl.col("severity") != "light").sum())
     .sort("road_type"))
p, n, z = g["severe"] / g["n"], g["n"], 1.96
centre = (p + z * z / (2 * n)) / (1 + z * z / n)
half = z * (p * (1 - p) / n + z * z / (4 * n * n)).sqrt() / (1 + z * z / n)
tn.put_table(g.with_columns(share=p, lo=centre - half, hi=centre + half), name="by_road",
             key="road_type", exact=["n", "severe"], intervals={"share": ["lo", "hi"]},
             uncertainty={"method": "Wilson score", "level": 0.95})
print(t.height, t.width)
"""


@module_loop
async def test_imported_parquet_is_read_put_back_and_cited(env, tmp_path):
    """p38i acceptance: a 50k-row parquet imported, read by run_code, a grouped aggregate put
    back with tn.put_table, and a finding citing one of its cells, scoped to the table."""
    import numpy as np
    import pyarrow as pa
    import pyarrow.parquet as pq

    _, mcp = env
    rng = np.random.default_rng(1)
    n = 50_000
    cols = {"road_type": rng.choice(["urban", "rural"], n),
            "severity": rng.choice(["light", "severe"], n, p=[0.85, 0.15])}  # fmt: skip
    cols |= {f"x{i}": rng.normal(size=n) for i in range(68)}
    path = tmp_path / "accidents.parquet"
    pq.write_table(pa.table(cols), path)
    r = await call(mcp, "table_import", {"name": "accidents", "path": str(path)})
    assert not r.is_error, text_of(r)
    imp = json.loads(text_of(r))
    out = await run(mcp, SHARES, inputs=[imp["dataset"]])
    assert out["status"] == "ok", out
    assert out["stdout"].split() == ["50000", "70"]
    [o] = out["outputs"]
    assert o["representation"] == "table" and len(o["preview"]) == 2
    cite, scope = o["cite"], o["scope"]
    assert cite["name"] == "share" and cite["params"]["row"] == {"road_type": "rural"}
    cite["method"] = "Wilson score"
    f = await call(mcp, "finding_create", {
        "claim": f"{cite['value']:.3f} of rural accidents are severe", "scope": scope,
        "evidence": [cite],
    })  # fmt: skip
    assert not f.is_error, text_of(f)
    assert not json.loads(text_of(f)).get("uncertainty")
