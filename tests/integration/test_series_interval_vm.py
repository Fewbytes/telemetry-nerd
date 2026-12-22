"""Per-query series interval on a real VictoriaMetrics whose jobs differ (bead iui2).

An app job scraped every 5 s and a node job every 30 s: the source learns 30 s (its coarsest
job, wbw), and a query of the app job's metric is read at 5 s, measured by the per-metric probe.
Its own container: the `up` series it imports would change what the shared VM's other tests learn.
"""

import time

import httpx
import pytest

from telemetry_nerd.config import Settings
from telemetry_nerd.core.bootstrap import build_service
from telemetry_nerd.devtools.synthetic import push
from telemetry_nerd.model.time import now_ms
from telemetry_nerd.sources.spec import SourceSpec
from tests.integration.conftest import VM_IMAGE

pytestmark = pytest.mark.integration


@pytest.fixture(scope="module")
def mixed_vm():
    from testcontainers.core.container import DockerContainer

    container = (
        DockerContainer(VM_IMAGE)
        .with_exposed_ports(8428)
        .with_command("-retentionPeriod=100y -search.latencyOffset=0s -search.disableCache")
    )
    container.start()
    url = f"http://{container.get_container_host_ip()}:{container.get_exposed_port(8428)}"
    deadline = time.monotonic() + 30
    while True:
        try:
            if httpx.get(f"{url}/health", timeout=1).status_code == 200:
                break
        except httpx.HTTPError:
            pass
        if time.monotonic() > deadline:
            container.stop()
            raise RuntimeError("VictoriaMetrics did not become healthy")
        time.sleep(0.3)
    end = now_ms() // 1000 * 1000
    lines = []
    for job, every_s, metric in (("app", 5, "app_requests_total"), ("node", 30, "node_cpu_total")):
        for i in range(2):
            for t in range(end - 15 * 60_000, end + 1, every_s * 1000):
                labels = f'job="{job}",instance="{job}-{i}"'
                lines.append(f"up{{{labels}}} 1 {t}\n")
                lines.append(f"{metric}{{{labels}}} {(t - end) / 1000 + 1e6} {t}\n")
    push(url, "".join(lines))
    yield url
    container.stop()


async def test_the_app_job_is_read_at_5s_and_the_node_job_at_30s(mixed_vm, tmp_path):
    svc = build_service(Settings(data_dir=tmp_path / "d", source_url="http://127.0.0.1:9"))
    out = await svc.source_connect(SourceSpec(name="vm", url=mixed_vm, flavor="victoriametrics"))
    assert out["resolution"]["resolution"] == "30s", out["resolution"]
    assert out["resolution"]["measured"]["by_job"] == {"app": "5s", "node": "30s"}

    out = await svc.query(
        "sum(rate(app_requests_total[$__rate_interval]))", start="now-10m", source="vm"
    )
    meta = svc.datasets.meta(out["dataset"])
    assert meta.resolution_ms == 5_000 and meta.step_ms == 5_000, out["summary"]
    assert out["summary"]["series_interval"]["basis"] == "metrics", out["summary"]
    assert out["summary"]["series_count"] == 1
    assert "empty" not in out["summary"]["caveats"]

    out = await svc.query(
        "sum(rate(node_cpu_total[$__rate_interval]))", start="now-10m", source="vm"
    )
    assert svc.datasets.meta(out["dataset"]).resolution_ms == 30_000, out["summary"]

    out = await svc.query(
        "sum(rate(app_requests_total[$__rate_interval])) / sum(rate(node_cpu_total[$__rate_interval]))",
        start="now-10m",
        source="vm",
    )
    assert svc.datasets.meta(out["dataset"]).resolution_ms == 30_000
    assert set(out["summary"]["series_interval"]["by_metric"]) == {
        "app_requests_total",
        "node_cpu_total",
    }
