"""Live: operating profiles through the wikimedia -> wikimedia-1h pairing (bead 2as.23).

Run: just test-network -k wikimedia_profile   (~10 s, ~8 narrow requests, 1 at a time,
>= 1 s apart: interactive volume only, Wikimedia's robots.txt disallows crawling).
"""

import pytest

from tests.integration.binary import daemon

pytestmark = pytest.mark.network

GAUGE = 'node_load1{site="eqiad",instance="wdqs1018:9100"}'
GRAFANA = "https://grafana.wikimedia.org/api/datasources/proxy/uid"
POLITE = {"max_concurrency": 1, "min_interval": "1s", "timeout": "90s"}


async def test_gauge_profile_from_the_paired_1h_datasource(tmp_path):
    with daemon(tmp_path / "d") as tn:
        # the same Thanos through its 1h-downsampled datasource: long windows read from there
        await tn.call(
            "source_connect", name="wikimedia-1h", url=f"{GRAFANA}/PA7DE9A562EF40E24",
            resolution="1h", **POLITE,
        )  # fmt: skip
        await tn.call(
            "source_connect", name="wikimedia", url=f"{GRAFANA}/000000026",
            profile_source="wikimedia-1h", **POLITE,
        )  # fmt: skip
        p = await tn.call("operating_profile", expr=GAUGE, source="wikimedia")
    assert p["profiled_from"] == "wikimedia-1h" and p["kind"] == "level", p
    assert p["series_total"] == 1 and p["pooled"]["n"] >= 700
    pooled = p["pooled"]
    assert pooled["min"] <= pooled["p50"] <= pooled["max"]
    assert pooled["envelope_hi"] >= pooled["p995"]
