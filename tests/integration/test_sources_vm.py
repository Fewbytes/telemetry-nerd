import pytest

from telemetry_nerd.devtools.synthetic import exposition, push
from telemetry_nerd.model.time import now_ms
from tests.integration.binary import daemon

pytestmark = pytest.mark.integration


async def test_connect_second_source_at_runtime_and_survive_restart(vm_url, tmp_path):
    t0 = (now_ms() - 2 * 3_600_000) // 60_000 * 60_000
    samples = [(t0 + i * 15_000, 1.0) for i in range(240)]
    push(vm_url, exposition("tn_it_rt", {"instance": "a"}, samples))
    # the default points nowhere: only the runtime source can answer
    with daemon(tmp_path / "d") as tn:
        out = await tn.call("source_connect", name="vm", url=vm_url, flavor="victoriametrics")
        assert out["status"]["reachable"] is True
        res = await tn.call(
            "query", expr='tn_it_rt{instance="a"}', start="now-110m", end="now-60m", step="1m",
            source="vm",
        )  # fmt: skip
        assert res["summary"]["series_count"] == 1

    with daemon(tmp_path / "d") as restarted:
        listed = await restarted.call("source_list")
        assert "vm" in {s["name"] for s in listed["sources"]}
        assert (await restarted.call("source_status", name="vm"))["reachable"] is True
        assert (await restarted.call("source_status", name="default"))["reachable"] is False
