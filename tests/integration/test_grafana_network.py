"""Discover and connect real Grafana datasources over the network (slow, polite).

Run: just test-network -k grafana
Exercises the acceptance criteria directly: list play.grafana.org/grafana.wikimedia.org
datasources, connect the Prometheus one by uid, and check the detected flavor.
"""

import pytest

from tests.integration.binary import daemon

pytestmark = pytest.mark.network

POLITE = {"max_concurrency": 1, "min_interval": "1s", "timeout": "90s"}


async def test_play_mimir_datasource_detected_as_prometheus_flavor(tmp_path):
    with daemon(tmp_path / "d") as tn:
        found = await tn.call("source_discover_grafana", url="https://play.grafana.org")
        mimir = next(d for d in found["datasources"] if d["uid"] == "grafanacloud-prom")
        assert mimir["supported"] is True
        out = await tn.call(
            "source_connect", name="play", grafana="https://play.grafana.org",
            uid="grafanacloud-prom", **POLITE,
        )  # fmt: skip
    assert out["status"]["reachable"] is True, out["status"]
    assert out["backend"] == "mimir" and out["source"]["flavor"] == "prometheus", out


async def test_wikimedia_thanos_datasource_connects(tmp_path):
    with daemon(tmp_path / "d") as tn:
        found = await tn.call("source_discover_grafana", url="https://grafana.wikimedia.org")
        thanos = next(d for d in found["datasources"] if d["uid"] == "000000026")
        assert thanos["supported"] is True
        out = await tn.call(
            "source_connect", name="wikimedia-via-grafana", grafana="https://grafana.wikimedia.org",
            uid="000000026", **POLITE,
        )  # fmt: skip
        await tn.call("source_disconnect", name="wikimedia-via-grafana")
    assert out["status"]["reachable"] is True
