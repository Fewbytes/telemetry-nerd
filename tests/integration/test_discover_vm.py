"""Discovery and the series interval of a real VictoriaMetrics, learned by the daemon."""

import pytest

from telemetry_nerd.devtools.synthetic import exposition, push
from telemetry_nerd.model.time import now_ms
from tests.integration.binary import daemon

pytestmark = pytest.mark.integration


async def test_discover_and_scrape_interval_against_vm(own_vm_url, tmp_path):
    vm_url = own_vm_url
    t0 = (now_ms() - 30 * 60_000) // 15_000 * 15_000
    push(
        vm_url,
        exposition(
            "tn_it_discover", {"instance": "a"}, [(t0 + i * 15_000, 1.0) for i in range(100)]
        ),
    )
    with daemon(tmp_path / "d") as tn:
        await tn.call("source_connect", name="vm", url=vm_url, flavor="victoriametrics")
        learned = await tn.call("source_learn", source="vm")
        found = await tn.call("catalog_search", query="tn_it_discover", source="vm")
        out = await tn.call("query", expr="tn_it_discover", start="now-25m", source="vm")
        meta = await tn.meta(out["dataset"])
    assert "tn_it_discover" in {r["metric"] for r in found["results"]}, found
    assert learned["resolution"]["origin"] == "learned", learned["resolution"]
    assert learned["resolution"]["resolution"] == "15s", learned["resolution"]
    assert meta["resolution_ms"] == 15_000
