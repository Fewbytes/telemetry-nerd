"""The daemon binary against a real VictoriaMetrics: the source, query and show tools through a
VictoriaMetrics container (its own flavor: vmrange histograms, its rollup semantics), the steps
the golden corpus runs on the promfixture source (69ix.24).

Until the Python daemon was retired (69ix.27.4) this compared every step with it; the session
now runs on the binary alone and every step must answer (no tool error, no HTTP error), with
the datasets and panels it builds. A recorded VictoriaMetrics reference to compare with again
is follow-up work.
"""

from __future__ import annotations

import asyncio
import math
from pathlib import Path

import pytest

from telemetry_nerd.devtools.synthetic import exposition, histogram_text, push
from tests.blackbox.golden import Session, run_session
from tests.blackbox.harness import binary_missing, daemon_spec, is_attached, start_daemon

pytestmark = pytest.mark.integration

#: steps whose answer is a refusal on this data: the seeded series have no outcome label
REFUSED = {"split_outcome"}
MIN = 60_000
HOUR = 60 * MIN


def _spec() -> str:
    spec = daemon_spec()
    if is_attached():
        pytest.skip("TN_TEST_DAEMON names a running daemon: this test starts its own")
    if why := binary_missing(spec):
        pytest.fail(why)
    return spec


def _seed(url: str, now: int) -> None:
    t0 = now - 6 * HOUR
    text = ""
    for inst, base in (("a", 0.05), ("b", 0.08), ("c", 0.2)):
        lat = [
            (t0 + i * 15_000, base * (1 + 0.3 * math.sin(i / 40)) + (0.5 if i % 97 == 0 else 0))
            for i in range(6 * 240)
        ]
        text += exposition("tn_vm_latency_seconds", {"instance": inst, "job": "app"}, lat)
        total, req = 0.0, []
        for i in range(6 * 240):
            total += 10 + 5 * math.sin(i / 30) + (3 if inst == "c" else 0)
            if inst == "b" and i == 700:
                total = 0.0  # a counter reset
            req.append((t0 + i * 15_000, total))
        text += exposition("tn_vm_requests_total", {"instance": inst, "job": "app"}, req)
        holes = [(t0 + i * 15_000, 1.0) for i in range(6 * 240) if not 300 <= i < 420]
        text += exposition("tn_vm_holes", {"instance": inst, "job": "app"}, holes)
    scrapes = [(t0 + i * 15_000, 20 + i % 7, 0.1 + 0.05 * math.sin(i / 50)) for i in range(1440)]
    text += histogram_text("tn_vm_request_duration_seconds", {"job": "app"}, scrapes)
    push(url, text)


async def _script(s: Session) -> None:
    await s.tool("source_list", id="source_list")
    await s.tool("source_status", {"name": "default"}, id="source_status")
    await s.tool(
        "source_connect",
        {"name": "vm2", "url": s.source_url, "flavor": "victoriametrics", "resolution": "15s"},
        id="source_connect",
    )
    await s.tool("source_status", {"name": "vm2"}, id="source_status-vm2")
    queries = {
        "latency": {"expr": "tn_vm_latency_seconds", "start": "now-2h", "end": "now-1h"},
        "rate": {"expr": "rate(tn_vm_requests_total[5m])", "start": "now-3h", "step": "1m"},
        "sum-rate": {"expr": "sum(rate(tn_vm_requests_total[5m]))", "start": "now-4h"},
        "holes": {"expr": "tn_vm_holes", "start": "now-6h", "step": "1m"},
        "p90": {
            "expr": "histogram_quantile(0.9, sum by (le) "
            "(rate(tn_vm_request_duration_seconds_bucket[5m])))",
            "start": "now-3h",
            "step": "1m",
        },
        "vm2": {"expr": "tn_vm_latency_seconds", "start": "now-1h", "source": "vm2"},
        # no bad expression here: on VictoriaMetrics both daemons send rollup() and
        # count_over_time() at once and report whichever error comes back first, so the text
        # names either wrapper (the golden corpus covers query errors on the fixture source)
    }
    ds: dict[str, str] = {}
    for key, args in queries.items():
        out = await s.tool("query", args, id=f"query-{key}")
        if isinstance(out, dict) and out.get("dataset"):
            ds[key] = out["dataset"]
    out = await s.tool(
        "query_distribution",
        {"selector": "tn_vm_request_duration_seconds_bucket", "start": "now-2h", "step": "5m"},
        id="query_distribution",
    )
    dist = out.get("dataset", "d0") if isinstance(out, dict) else "d0"
    await s.tool("fraction_over", {"dataset": dist, "x": 0.25}, id="fraction_over")
    await s.tool("split_outcome", {"dataset": ds.get("p90", "d0")}, id="split_outcome")
    panels: dict[str, str] = {}
    shows = {
        "line": {"dataset": ds.get("latency", "d0"), "question": "Latency?"},
        "rate": {"dataset": ds.get("rate", "d0"), "question": "Rate?"},
        "holes": {"dataset": ds.get("holes", "d0"), "question": "Holes?"},
        "heatmap": {"dataset": dist, "question": "Latency?", "mark": "heatmap"},
        "histogram": {
            "dataset": dist,
            "question": "Shape?",
            "mark": "histogram",
            "windows": [{"start": "now-2h", "end": "now-10m"}],
        },
    }
    for key, args in shows.items():
        out = await s.tool("show", args, id=f"show-{key}")
        if isinstance(out, dict) and isinstance(out.get("panel"), str):
            panels[key] = out["panel"]
    for key, pid in panels.items():
        await s.get(f"/api/panels/{pid}/data", "/api/panels/{id}/data", id=f"panel-data-{key}")
    if "line" in panels:
        await s.get(f"/api/panels/{panels['line']}/card", "/api/panels/{id}/card", id="card")
    await s.tool("source_disconnect", {"name": "vm2"}, id="source_disconnect")


def _run(spec: str, root: Path, vm_url: str, now: int) -> Session:
    env = {"TN_TEST_NOW_MS": str(now), "TN_COMPUTE": "off"}
    with start_daemon(root, vm_url, flavor="victoriametrics", env=env, spec=spec) as daemon:
        return asyncio.run(run_session(daemon, vm_url, _script))


def test_the_daemon_answers_every_step_on_victoriametrics(vm_url, tmp_path):
    spec = _spec()
    from telemetry_nerd.model.time import now_ms

    now = now_ms() // MIN * MIN
    _seed(vm_url, now)
    got = _run(spec, tmp_path / "under-test", vm_url, now)
    failed = [
        f"{st.id}: {st.response}"[:400]
        for st in got.steps
        if (st.kind == "mcp" and st.response["is_error"] and st.id not in REFUSED)
        or (st.kind == "http" and st.response["status"] >= 400)
    ]
    assert not failed, "\n".join(failed)
    ids = {st.id for st in got.steps}
    queries = ("latency", "rate", "sum-rate", "holes", "p90", "vm2")
    assert {f"query-{k}" for k in queries} <= ids
    shows = ("line", "rate", "holes", "heatmap", "histogram")
    assert {f"panel-data-{k}" for k in shows} <= ids, sorted(ids)
    assert "card" in ids
