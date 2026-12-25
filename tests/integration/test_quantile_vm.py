import pytest

from telemetry_nerd.devtools.synthetic import exposition, push
from telemetry_nerd.model.time import now_ms
from tests.integration.binary import ToolError, daemon

pytestmark = pytest.mark.integration

# 10 obs/s: 90% <= 0.1s, 9% in (0.1, 1], 1% in (1, 10]
CUMULATIVE = {"0.1": 9.0, "1": 9.9, "10": 10.0, "+Inf": 10.0}


async def test_classic_histogram_p95_with_n(vm_url, tmp_path):
    t0 = (now_ms() - 2 * 3_600_000) // 60_000 * 60_000
    text = "".join(
        exposition(
            "tn_it_lat_seconds_bucket",
            {"le": le, "job": "it"},
            [(t0 + i * 15_000, rate * 15 * i) for i in range(480)],
        )
        for le, rate in CUMULATIVE.items()
    )
    push(vm_url, text)
    with daemon(tmp_path / "d") as tn:
        await tn.call("source_connect", name="vm", url=vm_url, flavor="victoriametrics")
        expr = (
            "histogram_quantile(0.95, sum by (le) "
            "(rate(tn_it_lat_seconds_bucket[$__rate_interval])))"
        )
        q = {"start": "now-100m", "end": "now-40m", "step": "1m", "source": "vm"}
        out = await tn.call("query", expr=expr, **q)
        s = out["summary"]
        assert s["representation"] == "quantile" and s["n_min"] == 200
        [row] = s["series"]
        # rate window = max(4 x 15s, 60s + 15s) = 75s -> n ~ 10/s x 75s = 750 per bucket
        assert row["meaningful_buckets"] == row["buckets"] > 0
        assert 600 <= row["n_total"] / row["buckets"] <= 900
        assert 0.1 < row["min"] <= row["max"] <= 1.0  # p95 lies in the (0.1, 1] bucket

        with pytest.raises(ToolError, match="percentile"):
            await tn.call("query", expr=f"avg({expr})", **q)
