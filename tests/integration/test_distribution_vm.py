import pytest

from telemetry_nerd.devtools.synthetic import exposition, push
from telemetry_nerd.model.time import now_ms
from tests.integration.binary import daemon

pytestmark = pytest.mark.integration

# observations per second, cumulative by le: 90% <= 0.1s, 9% in (0.1, 1], 1% in (1, 10]
CUMULATIVE = {"0.1": 9.0, "1": 9.9, "10": 10.0, "+Inf": 10.0}


async def test_classic_histogram_distribution_end_to_end(vm_url, tmp_path):
    t0 = (now_ms() - 2 * 3_600_000) // 60_000 * 60_000
    push(vm_url, "".join(
        exposition("tn_it_dist_seconds_bucket", {"le": le, "job": "it"},
                   [(t0 + i * 15_000, rate * 15 * i) for i in range(480)])
        for le, rate in CUMULATIVE.items()
    ))  # fmt: skip
    with daemon(tmp_path / "d") as tn:
        await tn.call("source_connect", name="vm", url=vm_url, flavor="victoriametrics")
        out = await tn.call(
            "query_distribution", selector='tn_it_dist_seconds_bucket{job="it"}',
            start="now-100m", end="now-40m", step="1m", source="vm",
        )  # fmt: skip
        columns = await tn.table(out["dataset"], "columns")
        meta = await tn.meta(out["dataset"])
        counts = await tn.call(
            "query", expr='sum(increase(tn_it_dist_seconds_bucket{job="it",le="+Inf"}[1m]))',
            start=str(meta["start_ms"]), end=str(meta["end_ms"]), step="1m", source="vm",
        )  # fmt: skip
        count_rows = await tn.table(counts["dataset"])
    s = out["summary"]
    assert s["buckets"] == "classic le buckets: 0.1, 1, 10"
    [row] = s["series"]
    assert row["missing_columns"] == 0 and row["low_n_columns"] == 0
    assert row["quantile_buckets"] == {
        "p50": ["-Inf", 0.1],
        "p90": ["-Inf", 0.1],
        "p99": [0.1, 1.0],
    }
    # VictoriaMetrics increase() uses the sample before each window: columns tile exactly
    assert set(columns["n"].to_list()) == {600.0}
    assert {round(v, 6) for v in count_rows["avg"].drop_nulls().to_list()} == {600.0}


VMRANGES = {"1.000e-01...1.136e-01": 5, "1.000e+00...1.136e+00": 1}  # increments per 15s scrape


async def test_vmrange_histogram_distribution(vm_url, tmp_path):
    t0 = (now_ms() - 2 * 3_600_000) // 60_000 * 60_000
    push(vm_url, "".join(
        exposition("tn_it_vm_seconds_bucket", {"vmrange": r, "job": "it"},
                   [(t0 + i * 15_000, float(inc * i)) for i in range(480)])
        for r, inc in VMRANGES.items()
    ))  # fmt: skip
    with daemon(tmp_path / "d") as tn:
        await tn.call("source_connect", name="vm", url=vm_url, flavor="victoriametrics")
        out = await tn.call(
            "query_distribution", selector='tn_it_vm_seconds_bucket{job="it"}',
            start="now-100m", end="now-40m", step="1m", source="vm",
        )  # fmt: skip
        rows = await tn.table(out["dataset"])
        columns = await tn.table(out["dataset"], "columns")
    assert out["summary"]["buckets"].startswith("VictoriaMetrics vmrange, 18 per decade")
    assert set(columns["n"].to_list()) == {24.0}
    assert sorted({(r["bucket_lo"], r["bucket_hi"]) for r in rows.to_dicts()}) == [
        (0.1, 0.1136), (1.0, 1.136)
    ]  # fmt: skip
