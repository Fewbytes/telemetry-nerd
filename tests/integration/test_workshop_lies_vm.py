"""Ground truth for the DevOpsDays workshop (bead v8ae, spec 2026-11-16-devopsdays-workshop-lab-
design.md §4, §7): Telemetry Nerd's own tools recover every planted lie of the Nerd Shop world.

The world (workshop_world, seed 1, anchor 2026-12-20: the hosted stack's) is imported into a real
VictoriaMetrics (and Elasticsearch for lie 5) for the windows each lie needs, then asked the lab
prompts' questions through the service methods the MCP tools call. Each test is also the dry run
of its lab prompt: the asserted numbers are the instructor answer key (the deck's speaker notes).
"""

import math
import time
from datetime import UTC, datetime
from statistics import NormalDist

import httpx
import numpy as np
import pytest
from testcontainers.core.container import DockerContainer

from telemetry_nerd.config import Settings
from telemetry_nerd.core.bootstrap import build_service
from telemetry_nerd.devtools.synthetic import exposition, push
from telemetry_nerd.devtools.workshop_gen import BACKFILL_STEP_SLOTS, bulk_ndjson
from telemetry_nerd.devtools.workshop_world import (
    HOUR_MS,
    LATENCY_SIGMA,
    SERVICE_BY_NAME,
    SLOT_MS,
    SLOW_PATH_FACTOR,
    SLOW_PATH_SHARE,
    WorldConfig,
    WorldModel,
)
from telemetry_nerd.sources.spec import SourceSpec
from tests.integration.conftest import VM_IMAGE

pytestmark = pytest.mark.integration

ANCHOR_MS = int(datetime(2026, 12, 20, tzinfo=UTC).timestamp() * 1000)
WORLD = WorldModel(WorldConfig(seed=1, anchor_ms=ANCHOR_MS))
TRUTH = WORLD.truth()
LIES = TRUTH["lies"]
DAY_MS = 24 * HOUR_MS


def load(vm: str, first_ms: int, last_ms: int, keep, stride: int = 1, faults: bool = False):
    """Import the world's series that `keep(metric, labels)` selects, slots first..last."""
    first, last = WORLD.slot_at(first_ms), WORLD.slot_at(last_ms)
    extra = WORLD.fault_slots(first, last) if faults else None
    chunk: list[str] = []
    for s in WORLD.series(first, last, stride, extra):
        if keep(s.metric, s.labels):
            chunk.append(exposition(s.metric, s.labels, zip(s.ts_ms.tolist(), s.values.tolist())))
            if len(chunk) >= 50:
                push(vm, "".join(chunk))
                chunk = []
    if chunk:
        push(vm, "".join(chunk))


def index_docs(es_url: str, docs: list[dict]) -> None:
    r = httpx.post(
        f"{es_url}/_bulk?refresh=true",
        content=bulk_ndjson(docs),
        headers={"Content-Type": "application/x-ndjson"},
        timeout=120,
    )
    r.raise_for_status()
    assert not r.json()["errors"]


def instant(vm: str, expr: str, t_ms: int) -> list[dict]:
    r = httpx.get(f"{vm}/api/v1/query", params={"query": expr, "time": t_ms / 1000}, timeout=30)
    r.raise_for_status()
    return r.json()["data"]["result"]


def query_range(vm: str, expr: str, start_ms: int, end_ms: int, step_s: int) -> list[dict]:
    params = {"query": expr, "start": start_ms / 1000, "end": end_ms / 1000, "step": step_s}
    r = httpx.get(f"{vm}/api/v1/query_range", params=params, timeout=60)
    r.raise_for_status()
    return r.json()["data"]["result"]


async def service_on(vm: str, tmp_path):
    svc = build_service(Settings(data_dir=tmp_path / "d", source_url="http://127.0.0.1:9"))
    # the devopsdays preset's settings (public-sources.toml), pointed at the container
    await svc.source_connect(
        SourceSpec(name="devopsdays", url=vm, flavor="victoriametrics", resolution_ms=SLOT_MS)
    )
    return svc


# deploy/workshop/compose.yml's VictoriaMetrics flags: Telemetry Nerd's min/max rollups are
# subqueries at the series interval, so a 1 h step over a 30-day cache chunk needs > 100k points.
WORKSHOP_VM_FLAGS = (
    "-retentionPeriod=100y -search.latencyOffset=0s -search.disableCache"
    " -search.maxPointsSubqueryPerTimeseries=1000000 -search.maxPointsPerTimeseries=30000"
)


@pytest.fixture(scope="module")
def vm():
    # No skip when Docker is missing: integration is a required CI gate and must fail loudly.
    container = DockerContainer(VM_IMAGE).with_exposed_ports(8428).with_command(WORKSHOP_VM_FLAGS)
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
    yield url
    container.stop()


def _s(t_ms: int) -> str:
    return str(t_ms)


# ---- lie 1: a mean rollup erases checkout-7's 40 s CPU saturation ----------------------------


async def test_lie1_envelope_shows_every_saturation_the_mean_rollup_hides(vm, tmp_path):
    end = ANCHOR_MS
    start = end - 2 * DAY_MS
    load(
        vm, start - HOUR_MS, end, lambda m, lb: lb.get("pod") == "checkout-7" and "cpu" in m
        or (m == "kube_pod_container_resource_limits" and lb.get("pod") == "checkout-7"),
        stride=BACKFILL_STEP_SLOTS, faults=True,
    )  # fmt: skip
    svc = await service_on(vm, tmp_path)
    out = await svc.query(
        'rate(container_cpu_usage_seconds_total{pod="checkout-7"}[$__rate_interval])',
        _s(start), _s(end), "30m", "devopsdays",
    )  # fmt: skip
    series = out["summary"]["series"][0]
    windows = [w for w in LIES["1"]["windows"] if start <= w["start_ms"] < end]
    assert len(windows) == 16  # every ~3 h
    # the envelope reaches most of the 1-core limit (a 1 m query window over a 40 s saturation)
    assert series["max"] >= 0.7, series
    # the Grafana panel: auto step over 7 days (~10 min), the mean per step
    grafana = query_range(
        vm, 'rate(container_cpu_usage_seconds_total{pod="checkout-7"}[10m])', start, end, 600
    )
    grafana_max = max(float(v) for _, v in grafana[0]["values"])
    assert grafana_max < 0.35, grafana_max


# ---- lie 2: payment-3's dead exporter vanishes from the average --------------------------------


async def test_lie2_fleet_names_the_silent_pod_the_average_drops(vm, tmp_path):
    (once,) = [w for w in LIES["2"]["windows"] if w["end_ms"] - w["start_ms"] == 38 * 60_000]
    start, end = once["start_ms"] - 2 * HOUR_MS, once["end_ms"] + HOUR_MS
    load(
        vm, start - HOUR_MS, end,
        lambda m, lb: lb.get("job") == "payment"
        and m in ("up", "http_server_request_duration_seconds_sum",
                  "http_server_request_duration_seconds_count"),
    )  # fmt: skip
    svc = await service_on(vm, tmp_path)
    out = await svc.query(
        'rate(http_server_request_duration_seconds_sum{service="payment"}[$__rate_interval])'
        ' / rate(http_server_request_duration_seconds_count{service="payment"}[$__rate_interval])',
        _s(start), _s(end), "1m", "devopsdays",
    )  # fmt: skip
    fleet = svc.fleet(out["dataset"], ["pod"], "auto", "none", None)
    (missing,) = [c for c in fleet["located"] if c["code"] == "members_missing"]
    assert "1 of 6 members (pod=payment-3) did not report" in missing["message"], missing
    silent_ms = sum(b - a for a, b in missing["where"]["spans"])
    assert silent_ms >= 38 * 60_000  # the 38 min outage plus the hourly 10 min ones
    # the Grafana panel: avg by (service) with connect-nulls barely moves while payment-3 is dead
    avg = query_range(
        vm,
        "avg by (service) (rate(http_server_request_duration_seconds_sum[1m])"
        " / rate(http_server_request_duration_seconds_count[1m]))",
        start, end, 60,
    )  # fmt: skip
    drawn = {int(t) * 1000 for t, _ in avg[0]["values"]}
    dead = range(once["start_ms"] // 60_000 * 60_000 + 60_000, once["end_ms"], 60_000)
    assert all(t in drawn for t in dead)  # no hole: the dead pod just drops out of the average
    up = instant(vm, 'up{instance="payment-3"}', (once["start_ms"] + once["end_ms"]) // 2)
    assert float(up[0]["value"][1]) == 0.0


# ---- lie 3: an autoscaled axis turns 0.20% -> 0.21% into an outage -----------------------------


async def test_lie3_error_ratio_step_is_inside_the_noise(vm, tmp_path):
    shift = LIES["3"]["shift_ms"]
    start, end = shift - 3 * DAY_MS, shift + 3 * DAY_MS
    load(
        vm, start - HOUR_MS, end,
        lambda m, lb: m == "http_server_requests_total" and lb.get("service") == "frontend",
        stride=20,  # 5 min
    )  # fmt: skip
    svc = await service_on(vm, tmp_path)
    expr = (
        'sum(rate(http_server_requests_total{service="frontend",code=~"5.."}[1h]))'
        ' / sum(rate(http_server_requests_total{service="frontend"}[1h]))'
    )
    before = await svc.query(expr, _s(start + HOUR_MS), _s(shift), "1h", "devopsdays")
    after = await svc.query(expr, _s(shift + HOUR_MS), _s(end), "1h", "devopsdays")
    b, a = before["summary"]["series"][0], after["summary"]["series"][0]
    # Telemetry Nerd's hourly envelopes before and after overlap: the step is inside the noise
    assert a["min"] < b["max"] and b["min"] < a["max"], (b, a)
    assert (b["max"] - b["min"]) > 2 * (0.0021 - 0.0020)
    # the planted step itself, over each 3-day side
    ratio = (
        'sum(increase(http_server_requests_total{service="frontend",code="500"}[3d]))'
        ' / sum(increase(http_server_requests_total{service="frontend"}[3d]))'
    )
    before_r = float(instant(vm, ratio, shift)[0]["value"][1])
    after_r = float(instant(vm, ratio, end)[0]["value"][1])
    print("lie3", {"before": before_r, "after": after_r, "tn_before": b, "tn_after": a})
    assert before_r == pytest.approx(0.0020, rel=0.03)
    assert after_r == pytest.approx(0.0021, rel=0.03)


# ---- lie 4: the p99 of p99s ------------------------------------------------------------------


def true_checkout_p99(t_ms: int) -> float:
    """p99 of all checkout requests at t (lognormal mixture over pods, slow path included)."""
    checkout = SERVICE_BY_NAME["checkout"]
    pods = [f"checkout-{i}" for i in range(checkout.pods)]
    t = np.array([t_ms])
    shares = [WORLD._pod_share(checkout, p) for p in pods]
    medians = [float(WORLD._median_s(checkout, p, t)[0]) for p in pods]
    nd = NormalDist()

    def cdf(x: float) -> float:
        out = 0.0
        for share, m in zip(shares, medians, strict=True):
            fast = nd.cdf(math.log(x / m) / LATENCY_SIGMA)
            slow = nd.cdf(math.log(x / (m * SLOW_PATH_FACTOR)) / LATENCY_SIGMA)
            out += share * ((1 - SLOW_PATH_SHARE) * fast + SLOW_PATH_SHARE * slow)
        return out

    lo, hi = 0.01, 100.0
    for _ in range(60):
        mid = math.sqrt(lo * hi)
        lo, hi = (mid, hi) if cdf(mid) < 0.99 else (lo, mid)
    return lo


async def test_lie4_merged_p99_holds_the_truth_the_mean_of_pod_p99s_misses(vm, tmp_path):
    # a quiet 3 h between incidents (the incident shifts every checkout pod's latency)
    inc = [w for w in LIES["6"]["windows"] if w["start_ms"] < ANCHOR_MS][-1]
    start, end = inc["end_ms"] + 5 * 60_000, inc["end_ms"] + 45 * 60_000
    load(
        vm, start - HOUR_MS, end,
        lambda m, lb: m == "http_server_request_duration_seconds_bucket"
        and lb.get("service") == "checkout",
    )  # fmt: skip
    svc = await service_on(vm, tmp_path)
    truth = true_checkout_p99((start + end) // 2)
    merged = await svc.query(
        "histogram_quantile(0.99, sum by (le) (rate("
        'http_server_request_duration_seconds_bucket{service="checkout"}[$__rate_interval])))',
        _s(start), _s(end), "5m", "devopsdays",
    )  # fmt: skip
    s = merged["summary"]
    assert s["series_count"] == 1
    dist = await svc.query_distribution(
        'http_server_request_duration_seconds_bucket{service="checkout"}',
        [], _s(start), _s(end), "5m", "devopsdays",
    )  # fmt: skip
    frac = svc.fraction_over(dist["dataset"], 0.3, None, None, False)
    by_pod = await svc.query_distribution(
        'http_server_request_duration_seconds_bucket{service="checkout"}',
        ["pod"], _s(start), _s(end), "5m", "devopsdays",
    )  # fmt: skip
    pods = svc.fraction_over(by_pod["dataset"], 0.3, None, None, True)
    grafana = query_range(
        vm,
        "avg by (service) (histogram_quantile(0.99, "
        'rate(http_server_request_duration_seconds_bucket{service="checkout"}[5m])))',
        start, end, 300,
    )  # fmt: skip
    grafana_p99 = float(np.mean([float(v) for _, v in grafana[0]["values"]]))
    lo, hi = dist["summary"]["series"][0]["quantile_buckets"]["p99"]
    print("lie4", {"truth_p99": truth, "grafana_p99": grafana_p99, "tn_p99_bucket": [lo, hi],
                   "tn_quantile_line": [s["series"][0]["min"], s["series"][0]["max"]],
                   "fraction_over_300ms": frac["series"][0]["fraction"]})  # fmt: skip
    # Telemetry Nerd's p99 is the merged histogram's bucket, and the true p99 is in it
    assert lo <= truth <= hi, (lo, truth, hi)
    # the Grafana panel (mean of pod p99s) is outside it, ~30% high
    assert grafana_p99 > hi and (grafana_p99 - truth) / truth > 0.2, (grafana_p99, truth)
    # the slow pod stands out in the per-pod fractions over 300 ms
    by = {r["labels"]["pod"]: r["fraction"] for r in pods["series"]}
    worst = max(by, key=lambda p: by[p] if isinstance(by[p], float) else by[p][0])
    assert worst == "checkout-11", by


# ---- lie 6: the incident; Little's law holds -------------------------------------------------


async def test_lie6_incident_checkout_in_flight_rises_arrivals_flat_littles_law_holds(vm, tmp_path):
    inc = [w for w in LIES["6"]["windows"] if w["start_ms"] < ANCHOR_MS][-2]
    start, end = inc["start_ms"] - 40 * 60_000, inc["end_ms"] + 20 * 60_000
    load(
        vm, start - HOUR_MS, end,
        lambda m, lb: lb.get("service") in ("checkout", "payment")
        and m in ("http_server_active_requests", "http_server_requests_total",
                  "http_server_request_duration_seconds_sum",
                  "http_server_request_duration_seconds_count"),
    )  # fmt: skip
    svc = await service_on(vm, tmp_path)
    out = await svc.check_littles_law(
        source="devopsdays", concurrency_source=None, binding=None,
        arrival_rate="http_server_requests_total",
        latency="http_server_request_duration_seconds",
        concurrency="http_server_active_requests", by=None,
        start=_s(start), end=_s(end), window="5m", warmup=None, latency_unit="s",
        arrivals="auto", matchers='service="checkout"',
    )  # fmt: skip
    # L = lambda W holds: no systematic offset (a transient window is a <= 5% false alarm)
    assert out["verdict"] in ("consistent", "inconsistent_in_windows"), out["summary"]
    mid = (inc["start_ms"] + inc["end_ms"]) // 2
    before = inc["start_ms"] - 20 * 60_000
    l_in = instant(vm, 'sum(http_server_active_requests{service="checkout"})', mid)
    l_out = instant(vm, 'sum(http_server_active_requests{service="checkout"})', before)
    lam = 'sum(rate(http_server_requests_total{service="checkout"}[5m]))'
    a_in, a_out = instant(vm, lam, mid), instant(vm, lam, before)
    assert float(l_in[0]["value"][1]) > 1.5 * float(l_out[0]["value"][1])
    assert float(a_in[0]["value"][1]) == pytest.approx(float(a_out[0]["value"][1]), rel=0.1)


# ---- lie 5: the average hides the tail (access logs in Elasticsearch) ------------------------


async def test_lie5_percentiles_show_the_slow_path_the_average_hides(es_url, tmp_path):
    inc = [w for w in LIES["6"]["windows"] if w["start_ms"] < ANCHOR_MS][-1]
    start, end = inc["end_ms"] + 5 * 60_000, inc["end_ms"] + 45 * 60_000
    docs = list(WORLD.access_log_docs(WORLD.slot_at(start), WORLD.slot_at(end), 0.2))
    index_docs(es_url, docs)
    svc = build_service(Settings(data_dir=tmp_path / "d", source_url="http://127.0.0.1:9"))
    await svc.source_connect(
        SourceSpec(
            name="devopsdays-logs", url=es_url, flavor="elasticsearch",
            index_pattern="nerdshop-access-*", time_field="@timestamp",
        )
    )  # fmt: skip
    q = '{"query": {"term": {"service.keyword": "checkout"}}, "aggs": {"l": %s}}'
    mean = await svc.query(
        q % '{"stats": {"field": "duration_ms"}}', _s(start), _s(end), "10m", "devopsdays-logs"
    )
    p99 = await svc.query(
        q % '{"percentiles": {"field": "duration_ms", "percents": [99]}}',
        _s(start), _s(end), "10m", "devopsdays-logs",
    )  # fmt: skip
    m, p = mean["summary"]["series"][0]["mean"], p99["summary"]["series"][0]["min"]
    print("lie5", {"mean_ms": m, "p99_ms": p})
    # 3% take a ~10x slow path: the p99 sits in it, the average stays near the fast path
    assert p > 4 * m, (m, p)
