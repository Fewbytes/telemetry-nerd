"""The daemon's PromQL fetch against a real VictoriaMetrics: the rollup keeps a peak, an
expression is fetched as a subquery (its rows read back through tier-2 code)."""

import pytest

from telemetry_nerd.devtools.synthetic import exposition, push
from telemetry_nerd.model.time import now_ms
from tests.integration.binary import daemon

pytestmark = pytest.mark.integration


def _hour_aligned_t0() -> int:
    return (now_ms() - 3 * 3_600_000) // 3_600_000 * 3_600_000


async def test_rollup_preserves_peak(vm_url, tmp_path):
    t0 = _hour_aligned_t0()
    samples = [(t0 + i * 15_000, 1000.0 if i == 42 else float(i % 4)) for i in range(240)]
    push(vm_url, exposition("tn_it_gauge", {"instance": "a"}, samples))
    with daemon(tmp_path / "d") as tn:
        await tn.call("source_connect", name="vm", url=vm_url, flavor="victoriametrics")
        out = await tn.call(
            "query", expr='tn_it_gauge{instance="a"}', start=str(t0 + 60_000),
            end=str(t0 + 3_540_000), step="1m", source="vm",
        )  # fmt: skip
        rows = (await tn.table(out["dataset"])).to_dicts()
        series = await tn.table(out["dataset"], "series")

    # sample 42 is at t0+630s; the bucket covering (600s, 660s] ends at t0+660s
    spike = next(r for r in rows if r["ts_ms"] == t0 + 660_000)
    assert spike["max"] == 1000.0
    assert spike["avg"] < 1000.0
    # 4 samples per 60s bucket; VM may include the sample on the window edge
    assert all(4 <= r["count"] <= 5 for r in rows)
    assert series.height == 1


async def test_expression_uses_subquery(vm_url, tmp_path):
    t0 = _hour_aligned_t0()
    for inst in ("a", "b"):
        push(
            vm_url,
            exposition(
                "tn_it_sum", {"instance": inst}, [(t0 + i * 15_000, 1.0) for i in range(240)]
            ),
        )
    with daemon(tmp_path / "d") as tn:
        await tn.call("source_connect", name="vm", url=vm_url, flavor="victoriametrics")
        out = await tn.call(
            "query", expr="sum(tn_it_sum)", start=str(t0 + 120_000), end=str(t0 + 3_000_000),
            step="1m", source="vm",
        )  # fmt: skip
        rows = await tn.table(out["dataset"])
        series = await tn.table(out["dataset"], "series")
    assert series.height == 1
    assert set(rows["avg"].to_list()) == {2.0}
