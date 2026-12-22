"""Per-query series interval on a source whose jobs scrape at different intervals (bead iui2).

The learned source resolution is the coarsest job's (wbw): on a 5 s app job + 30 s node job
source the app job was read at 30 s. A query now reads at the coarsest series interval of the
metrics it names, measured once per metric, and at the source's when any is unknown.
"""

import httpx
import pytest
import respx

from telemetry_nerd.core.series_interval import MAX_SPACING_PROBES, expr_metrics
from telemetry_nerd.model.time import TimeRange
from telemetry_nerd.sources.base import SourceError
from telemetry_nerd.sources.promql import (
    METRIC_PROBE_LAG_MS,
    METRIC_UNKNOWN_TTL_MS,
    MetricSpacing,
    PromQLSource,
)
from tests.unit.fakes import NOW, FakeSource, make_service

BASE = "http://vm.test"
JOBS = {"app": 5_000, "node": 30_000}


class MixedSource(FakeSource):
    """A source learned at 30 s (coarsest job) whose app job is scraped every 5 s."""

    def __init__(self, spacing: dict[str, int | None], **kw):
        super().__init__(resolution_ms=30_000, **kw)
        self.resolution_origin = "learned"
        self.job_resolution_ms = dict(JOBS)
        self.spacing = spacing  # metric -> ms (None: unknown)
        self.probed: list[str] = []
        self.fetched_at: list[int | None] = []
        self._cache: dict[str, MetricSpacing] = {}

    def cached_metric_spacing(self, metric, now_ms):
        return self._cache.get(metric)

    async def metric_spacing(self, metric, now_ms):
        if metric in self._cache:
            return self._cache[metric]
        self.probed.append(metric)
        ms = self.spacing.get(metric)
        job = {5_000: "app 5s", 30_000: "node 30s"}.get(ms or 0, "")
        got = MetricSpacing(ms, f"job {job}" if ms else f"no samples of {metric}", now_ms)
        self._cache[metric] = got
        return got

    async def fetch(self, expr, rng: TimeRange, step_ms, resolution_ms=None):
        self.fetched_at.append(resolution_ms)
        res = await super().fetch(expr, rng, step_ms)
        return res


SPACING = {"app_requests_total": 5_000, "node_cpu_seconds_total": 30_000}


async def test_the_fine_job_s_metric_is_read_at_its_own_5s():
    src = MixedSource(SPACING)
    svc = make_service(None, src)
    out = await svc.query("sum(rate(app_requests_total[$__rate_interval]))", start="now-10m")
    meta = svc.datasets.meta(out["dataset"])
    assert meta.resolution_ms == 5_000 and meta.step_ms == 5_000  # auto step follows it
    assert "[20s]" in meta.expr  # $__rate_interval: 4 x 5 s, not 4 x 30 s
    assert set(src.fetched_at) == {5_000}  # the subquery step (and member gaps) at 5 s
    si = out["summary"]["series_interval"]
    assert si["series_interval"] == "5s" and si["basis"] == "metrics"
    assert si["by_metric"] == {"app_requests_total": "5s (job app 5s)"}
    assert "app 5s, node 30s" in si["why"]
    assert "fake_resolution" not in out["summary"]["caveats"]
    # the panel says which interval and why
    data = svc.panel_data(svc.show(out["dataset"], "App load?").panel.id, width_px=2000)
    [note] = [c for c in data["located"] if c["code"] == "series_interval"]
    assert note["severity"] == "info" and "5s series interval" in note["message"]
    assert "app_requests_total 5s" in note["message"]


async def test_the_coarse_job_s_metric_and_a_mix_of_both_read_at_30s():
    src = MixedSource(SPACING)
    svc = make_service(None, src)
    out = await svc.query("rate(node_cpu_seconds_total[$__rate_interval])", start="now-10m")
    meta = svc.datasets.meta(out["dataset"])
    assert meta.resolution_ms == 30_000 and meta.step_ms == 30_000
    assert out["summary"]["series_interval"]["basis"] == "metrics"
    out = await svc.query(
        "sum(rate(app_requests_total[$__rate_interval])) / "
        "sum(rate(node_cpu_seconds_total[$__rate_interval]))",
        start="now-10m",
    )
    meta = svc.datasets.meta(out["dataset"])
    assert meta.resolution_ms == 30_000 and "[2m]" in meta.expr
    assert set(out["summary"]["series_interval"]["by_metric"]) == set(SPACING)
    assert src.probed == ["node_cpu_seconds_total", "app_requests_total"]  # each once: cached
    assert set(src.fetched_at) == {None}  # the source's own interval: the plain fetch


async def test_an_unknown_metric_or_an_unread_expression_falls_back_to_the_source_s():
    src = MixedSource(SPACING)
    svc = make_service(None, src)
    out = await svc.query("app_requests_total + job:rule:rate1m", start="now-10m")
    meta = svc.datasets.meta(out["dataset"])
    assert meta.resolution_ms == 30_000
    si = out["summary"]["series_interval"]
    assert si["basis"] == "source" and si["series_interval"] == "30s"
    assert "job:rule:rate1m: no samples" in si["why"] and "coarsest job" in si["why"]
    # a selector naming no single metric may read any job: not narrowed
    out = await svc.query('{job="app"}', start="now-10m")
    assert svc.datasets.meta(out["dataset"]).resolution_ms == 30_000
    assert "names no single metric" in out["summary"]["series_interval"]["why"]


async def test_probes_are_capped_per_query():
    many = [f"m{k}" for k in range(MAX_SPACING_PROBES + 1)]
    src = MixedSource(dict.fromkeys(many, 5_000))
    svc = make_service(None, src)
    out = await svc.query(" + ".join(many), start="now-10m")
    assert src.probed == []  # no probe storm: the source's interval instead
    assert svc.datasets.meta(out["dataset"]).resolution_ms == 30_000
    assert "more than" in out["summary"]["series_interval"]["why"]


async def test_a_source_with_one_interval_is_not_probed_and_says_nothing():
    src = MixedSource(SPACING)
    src.job_resolution_ms = {"app": 30_000, "node": 30_000}
    svc = make_service(None, src)
    out = await svc.query("rate(app_requests_total[$__rate_interval])", start="now-10m")
    assert src.probed == [] and "series_interval" not in out["summary"]
    assert svc.datasets.meta(out["dataset"]).resolution_ms == 30_000
    plain = make_service(None, FakeSource())  # no per-metric measurement at all
    out = await plain.query("up", start="now-10m")
    assert "series_interval" not in out["summary"]


def test_expr_metrics_reads_every_selector_or_none():
    assert expr_metrics("sum(rate(a[5m])) / on() group_left b")[0] == ["a", "b"]
    assert expr_metrics("histogram_quantile(0.9, sum by (le) (rate(h_bucket[1m])))")[0] == [
        "h_bucket"
    ]
    assert expr_metrics('label_replace(up, "a", "$1", "b", "(.*)")')[0] is None
    assert expr_metrics('{__name__=~"a|b"}')[0] is None
    assert expr_metrics("vector(1)")[0] is None


# --- PromQLSource.metric_spacing: one cached probe per metric ---------------------------------
def _counts(by_metric: dict[str, list[tuple[str | None, int]]]):
    """A VM answering `min by (job) (count_over_time({__name__="m"}[5m]))` from by_metric."""
    seen: list[dict] = []

    def answer(request: httpx.Request) -> httpx.Response:
        q, t = request.url.params["query"], request.url.params.get("time")
        seen.append({"query": q, "time": t})
        metric = q.split('"')[1]
        rows = [
            {"metric": {"job": j} if j else {}, "value": [0, str(c)]}
            for j, c in by_metric.get(metric, [])
        ]
        return httpx.Response(
            200, json={"status": "success", "data": {"resultType": "vector", "result": rows}}
        )

    return answer, seen


def _learned() -> PromQLSource:
    src = PromQLSource("vm", BASE)
    src.resolution_ms, src.resolution_origin = 30_000, "learned"
    src.job_resolution_ms = dict(JOBS)
    return src


@respx.mock
async def test_metric_spacing_takes_its_jobs_learned_interval_and_caches_it():
    answer, seen = _counts(
        {
            "app_requests_total": [("app", 60)],  # 5 m / 5 s
            "process_cpu_seconds_total": [("app", 59), ("node", 10)],  # in both jobs
            "job:rule:rate1m": [("app", 5)],  # a 1 m rule carrying the app job label
            "pushed": [(None, 30)],  # a job with no learned interval
        }
    )
    route = respx.get(f"{BASE}/api/v1/query").mock(side_effect=answer)
    src = _learned()
    got = await src.metric_spacing("app_requests_total", NOW)
    assert (got.ms, got.why) == (5_000, "job app 5s")
    assert seen[0]["query"] == (
        'min by (job) (count_over_time({__name__="app_requests_total"}[5m]))'
    )
    assert float(seen[0]["time"]) == (NOW - METRIC_PROBE_LAG_MS) / 1000
    assert (await src.metric_spacing("process_cpu_seconds_total", NOW)).ms == 30_000
    rule = await src.metric_spacing("job:rule:rate1m", NOW)
    assert rule.ms is None and "recording rule" in rule.why  # never read finer than its 1 m
    assert "no learned series interval" in (await src.metric_spacing("pushed", NOW)).why
    calls = route.call_count
    assert (await src.metric_spacing("app_requests_total", NOW + 1)).ms == 5_000
    assert route.call_count == calls  # cached per metric
    # an unknown one is probed again after a while (the metric may appear)
    await src.metric_spacing("pushed", NOW + METRIC_UNKNOWN_TTL_MS + 1)
    assert route.call_count == calls + 1


@respx.mock
async def test_a_failed_probe_is_not_cached_and_unlearned_jobs_do_not_probe():
    route = respx.get(f"{BASE}/api/v1/query").mock(return_value=httpx.Response(503))
    src = _learned()
    got = await src.metric_spacing("app_requests_total", NOW)
    assert got.ms is None and "probe failed" in got.why
    assert src.cached_metric_spacing("app_requests_total", NOW) is None
    route.reset()
    fresh = PromQLSource("vm", BASE)  # assumed resolution: nothing learned per job
    assert (await fresh.metric_spacing("x", NOW)).ms is None and route.call_count == 0


def test_the_subquery_step_follows_the_query_s_interval():
    src = _learned()
    assert src.build_queries("sum(rate(x[20s]))", 5_000, 5_000)["rollup"] == (
        "rollup((sum(rate(x[20s])))[5s:5s])"
    )
    assert src.build_queries("sum(x)", 60_000)["rollup"] == "rollup((sum(x))[1m:30s])"


# --- check_littles_law and query_distribution follow it too (bead 6jtf) ----------------------
LITTLES = {
    "app_requests_total": 5_000, "app_request_duration_seconds_sum": 5_000,
    "app_request_duration_seconds_count": 5_000, "app_in_flight": 5_000,
    "node_in_flight": 30_000, "app_latency_bucket": 5_000, "node_latency_bucket": 30_000,
}  # fmt: skip
APP_ROLES = {
    "arrival_rate": "app_requests_total", "latency": "app_request_duration_seconds",
    "concurrency": "app_in_flight",
}  # fmt: skip


def _mixed_vm(spacing=LITTLES) -> MixedSource:
    src = MixedSource(spacing)
    src.flavor = "victoriametrics"  # counters as increase() tiles of the series interval
    return src


async def _littles(src, **roles):
    svc = make_service(None, src)
    out = await svc.check_littles_law(
        start="now-1h", end="now", window="5m", **{**APP_ROLES, **roles}
    )
    return svc, out


async def test_littles_on_the_fine_job_s_metrics_sub_steps_at_5s():
    src = _mixed_vm()
    svc, out = await _littles(src)
    assert out["substep"] == "15s"  # 5 m / 20, a multiple of 5 s (30 s before)
    si = out["series_interval"]
    assert si["series_interval"] == "5s" and si["basis"] == "metrics"
    assert set(si["by_metric"]) == {
        "app_requests_total", "app_request_duration_seconds_sum",
        "app_request_duration_seconds_count", "app_in_flight",
    }  # fmt: skip
    # tiles of the series interval, each query read at it (the tiles partition the counters)
    arr = svc.datasets.meta(out["datasets"]["arrival_rate"])
    assert "increase(app_requests_total[5s])" in arr.expr and arr.resolution_ms == 5_000
    assert set(src.fetched_at) == {5_000}
    window = next(a for a in out["assumptions"] if a["name"] == "window_alignment")
    assert "increase() over 5s tiles" in window["detail"]


async def test_littles_with_a_30s_gauge_reads_all_four_at_30s():
    src = _mixed_vm()
    svc, out = await _littles(src, concurrency="node_in_flight")
    assert out["substep"] == "30s"
    assert out["series_interval"]["series_interval"] == "30s"
    arr = svc.datasets.meta(out["datasets"]["arrival_rate"])
    # never a 5 s subquery step under 30 s tiles (overlapping tiles): the check's grid pins it
    assert "increase(app_requests_total[30s])" in arr.expr and arr.resolution_ms == 30_000
    assert set(src.fetched_at) == {None}


async def test_littles_with_an_unknown_metric_falls_back_to_the_source_s():
    src = _mixed_vm({**LITTLES, "app_in_flight": None})
    _, out = await _littles(src)
    assert out["substep"] == "30s"
    si = out["series_interval"]
    assert si["basis"] == "source" and "app_in_flight: no samples" in si["why"]


async def test_littles_on_a_one_interval_source_is_unchanged():
    src = _mixed_vm()
    src.job_resolution_ms = {"app": 30_000, "node": 30_000}
    _, out = await _littles(src)
    assert out["substep"] == "30s" and "series_interval" not in out and src.probed == []


async def test_query_distribution_on_the_fine_job_s_histogram_steps_at_10s():
    src = _mixed_vm()
    svc = make_service(None, src)
    out = await svc.query_distribution("app_latency_bucket", start="now-10m", step="10s")
    meta = svc.datasets.meta(out["dataset"])
    assert meta.step_ms == 10_000 and meta.resolution_ms == 5_000  # floor 2 x 5 s, not 2 x 30 s
    si = out["summary"]["series_interval"]
    assert si["series_interval"] == "5s" and si["by_metric"] == {
        "app_latency_bucket": "5s (job app 5s)"
    }
    auto = await svc.query_distribution("app_latency_bucket", start="now-10m")
    assert svc.datasets.meta(auto["dataset"]).step_ms == 10_000


async def test_query_distribution_on_a_30s_or_unknown_histogram_keeps_two_source_intervals():
    src = _mixed_vm({**LITTLES, "app_latency_bucket": None})
    svc = make_service(None, src)
    with pytest.raises(SourceError, match=r"two series intervals \(1m\)"):
        await svc.query_distribution("node_latency_bucket", start="now-10m", step="10s")
    out = await svc.query_distribution("app_latency_bucket", start="now-10m", step="1m")
    assert svc.datasets.meta(out["dataset"]).resolution_ms == 30_000
    si = out["summary"]["series_interval"]
    assert si["basis"] == "source" and "app_latency_bucket: no samples" in si["why"]


async def test_littles_across_two_sources_takes_the_coarser_and_pins_the_finer_to_it():
    sig = _mixed_vm()
    svc = make_service(None, sig)
    conc = _mixed_vm()
    conc.name = "nodes"
    svc.sources.attach("nodes", conc)
    out = await svc.check_littles_law(
        start="now-1h", end="now", window="5m", concurrency_source="nodes",
        **{**APP_ROLES, "concurrency": "node_in_flight"},
    )  # fmt: skip
    assert out["substep"] == "30s"
    si = out["series_interval"]
    assert si["series_interval"] == "30s" and si["basis"] == "sources"
    assert si["by_source"]["default"]["series_interval"] == "5s"
    assert si["by_source"]["nodes"]["series_interval"] == "30s"
    arr = svc.datasets.meta(out["datasets"]["arrival_rate"])
    assert "[30s]" in arr.expr and arr.resolution_ms == 30_000
    assert "the check's grid with the other source" in arr.series_interval["why"]
