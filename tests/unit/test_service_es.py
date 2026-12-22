"""The service on an Elasticsearch source: query / query_distribution dispatch (no PromQL)."""

import json

import pytest

from telemetry_nerd.analysis.exprkind import min_samples
from telemetry_nerd.catalog.models import Claim
from telemetry_nerd.sources.base import SourceError

from .es_fake import FakeEs, search_response, tb
from .fakes import FakeEsSource, make_service

DAY = 86_400_000

QS = {"query_string": {"query": "service.name:checkout"}}
RATE = json.dumps({"query": QS})
STATS = json.dumps({"query": QS, "aggs": {"lat": {"stats": {"field": "event.duration"}}}})
P99 = json.dumps({"query": QS, "aggs": {"p": {"percentiles": {"field": "event.duration",
                                                             "percents": [99]}}}})  # fmt: skip
HIST = json.dumps({"query": QS, "aggs": {"lat": {"histogram": {"field": "event.duration",
                                                              "interval": 25}}}})  # fmt: skip


@pytest.fixture
def svc_es(tmp_path):
    svc = make_service(tmp_path)
    es = FakeEsSource()
    svc.sources.attach("es", es)
    return svc, es


async def test_a_rate_query_is_a_bucket_agg_dataset_in_es_dsl(svc_es):
    svc, es = svc_es
    out = await svc.query(RATE, start="now-1h", end="now", step="1m", source="es")
    meta = svc.datasets.meta(out["dataset"])
    assert (meta.representation, meta.query_language, meta.expr) == ("bucket_agg", "es_dsl", RATE)
    assert "zero_is_no_documents" in meta.source_caveats
    assert {c for c in es.calls} == {("fetch", RATE)}
    assert out["summary"]["series_count"] == 1
    # a stats aggregation has no zero caveat
    out = await svc.query(STATS, start="now-1h", step="1m", source="es")
    assert "zero_is_no_documents" not in svc.datasets.meta(out["dataset"]).source_caveats


async def test_a_wide_query_is_not_split_into_cache_chunks_so_a_boundary_zero_survives(tmp_path):
    """Before this fix, _query_es routed ES fetches through SeriesCache.get, which splits any
    requested range into fixed 720-bucket chunks and fetches each as its own Elasticsearch
    request: a real interior zero sitting at what would have been a chunk edge became a fake
    leading/trailing bucket for `_interior`'s zero-fill rule and was silently dropped instead of
    reported as 0/s. Bypassing the cache (src.fetch called directly) sends one request for the
    whole range, so the zero is read as a genuine observation and the request count no longer
    scales with the number of 720-bucket chunks the old cache would have used."""
    step_ms = 60_000
    chunk_span_ms = step_ms * 720  # the series cache's old chunk width (12h at a 1m step)
    zero_ts = chunk_span_ms  # would have been the trailing edge of the first old-style chunk

    def handle(body: dict) -> dict:
        window = body["query"]["bool"]["filter"][1]["range"]["@timestamp"]
        gte, lt = window["gte"], window["lt"]
        buckets = []
        t = gte + step_ms
        while t <= lt:
            buckets.append(tb(t - step_ms, 0 if t == zero_ts else 1))
            t += step_ms
        return search_response(buckets)

    fake = FakeEs(search=handle)
    svc = make_service(tmp_path)
    svc.sources.attach("es", fake.source())
    end_ms = chunk_span_ms * 2 + 60 * step_ms  # spans would-be chunks on both sides of the zero
    out = await svc.query(RATE, start="0", end=str(end_ms), step="1m", source="es")
    assert len(fake.searches()) == 1  # one request for the whole range, not one per old chunk
    _, result = svc.datasets.get(out["dataset"])
    row = next(r for r in result.buckets.to_pylist() if r["ts_ms"] == zero_ts)
    assert (row["avg"], row["count"]) == (0.0, 1)


async def test_a_percentile_is_a_quantile_dataset_read_per_query_bucket(svc_es):
    svc, es = svc_es
    out = await svc.query(P99, start="now-1h", step="1m", source="es")
    meta = svc.datasets.meta(out["dataset"])
    assert (meta.representation, meta.quantile, meta.n_min) == ("quantile", 0.99, min_samples(0.99))
    assert "approximate_percentile" in meta.source_caveats
    assert {m for m, _ in es.calls} == {"fetch_values"}


async def test_histogram_unsupported_and_too_fine_queries_are_refused(svc_es):
    svc, es = svc_es
    with pytest.raises(SourceError, match="distribution") as e:
        await svc.query(HIST, start="now-1h", step="1m", source="es")
    assert "query_distribution" in e.value.hint and es.calls == []
    with pytest.raises(SourceError, match="not JSON"):
        await svc.query("rate(http_requests_total[5m])", start="now-1h", source="es")
    with pytest.raises(SourceError, match="finer than"):
        await svc.query(RATE, start="now-1h", step="5s", source="es")


async def test_query_distribution_steps_down_to_the_finest_query_step(svc_es):
    svc, es = svc_es
    # a PromQL source needs >= 2 series intervals per step (increase()); documents need none
    out = await svc.query_distribution(HIST, start="now-1h", step="15s", source="es")
    meta = svc.datasets.meta(out["dataset"])
    assert (meta.representation, meta.query_language) == ("distribution", "es_dsl")
    s = out["summary"]
    assert (
        s["buckets"] == "fixed-width buckets of 25 (offset 0), chosen by the query; each [lo, hi)"
    )
    assert s["counts"].startswith("doc_count per step")
    assert "smaller interval" in s["bucket_resolution"]
    assert "query_chosen_buckets" in s["caveats"]
    assert es.calls == [("fetch_histogram", HIST)]
    # fraction_over on query-chosen buckets is "at or above"
    f = svc.fraction_over(out["dataset"], 25.0)
    assert f["compare"] == ">="
    [s] = f["series"]
    assert s["exact"] is True and s["fraction"] == pytest.approx(0.25)


async def test_promql_queries_are_unchanged_tagged_promql_and_keep_greater_than(tmp_path):
    svc = make_service(tmp_path)
    out = await svc.query("up", start="now-1h", step="1m")
    assert svc.datasets.meta(out["dataset"]).query_language == "promql"
    out = await svc.query_distribution("lat_seconds_bucket", start="now-1h", step="1m")
    assert svc.fraction_over(out["dataset"], 0.1)["compare"] == ">"


async def test_filter_of_an_es_dataset_keeps_its_query_language(svc_es):
    """Regression (telemetry-nerd-1x2c): filter() called datasets.put() without query_language,
    so a filtered ES dataset silently read back as "promql" -- it kept its zero_is_no_documents
    source caveat (carried through lineage, unaffected), but lost the es_dsl-gated catalog-field
    unit lookup in show()."""
    svc, _ = svc_es
    svc.ws.catalog.put_claim(
        "es", "event.duration",
        Claim(field="unit", value="ms", origin="rule", confidence=1.0, ts_ms=0),
    )  # fmt: skip
    out = await svc.query(STATS, start="0", end=str(4 * DAY), step="1m", source="es")
    d = out["dataset"]
    assert svc.datasets.meta(d).query_language == "es_dsl"

    filtered = svc.filter(d, "lowpass", "1h", "trend")["dataset"]
    fmeta = svc.datasets.meta(filtered)
    assert fmeta.query_language == "es_dsl"  # was "promql" (the default) before the fix

    panel = svc.show(filtered, "trend?").panel
    assert panel.spec["y"]["unit"] == "ms"
    assert panel.spec["y"]["unit_provenance"] == "catalog unit of field event.duration"


async def test_tool_descriptions_document_the_es_forms(tmp_path):
    from mcp import Client

    from telemetry_nerd.mcp.server import build_mcp

    async with Client(build_mcp(make_service(tmp_path), "http://x")) as c:
        tools = {t.name: t for t in (await c.list_tools()).tools}
    q = tools["query"].description or ""
    assert "Elasticsearch" in q and "percentiles" in q and "value_count" in q
    d = tools["query_distribution"].description or ""
    assert "Elasticsearch" in d and "[lo, hi)" in d
    assert ">=" in (tools["fraction_over"].description or "")


from telemetry_nerd.model.discovery import Discovery, MetricInfo


def learn_duration_unit(svc, unit="ms"):
    svc.ws.catalog_learn("es", Discovery(
        metrics=(MetricInfo("event.duration", None, None, unit),), label_names=(), histograms={},
        cardinality=None, metadata_coverage=1.0, caveats=(), partial=False, naming="fields",
    ))  # fmt: skip


async def test_show_on_es_datasets_takes_units_from_the_catalog_and_never_auto_rates(svc_es):
    svc, es = svc_es
    learn_duration_unit(svc)  # declares a conflicting ms unit; the ecs pack's ns claim still wins
    out = await svc.query(STATS, start="now-1h", step="1m", source="es")
    res = svc.show(out["dataset"], "How slow is checkout?")
    assert res.panel.spec["y"]["unit"] == "ns"
    assert "event.duration" in res.panel.spec["y"]["unit_provenance"]
    # rate forms are unitless and accept a given unit
    out = await svc.query(RATE, start="now-1h", step="1m", source="es")
    assert svc.show(out["dataset"], "How busy is checkout?").panel.spec["y"].get("unit") is None
    given = svc.show(out["dataset"], "How busy is checkout?", unit="req/s")
    assert given.panel.spec["y"]["unit"] == "req/s"
    assert not [i for i in given.issues if i.rule == "raw_counter"]
    # show_auto never rewrites an ES query as a rate
    calls = len(es.calls)
    res = await svc.show_auto(out["dataset"], "How busy is checkout?")
    assert res.panel.spec.get("auto") is None and len(es.calls) == calls


async def test_operating_profiles_work_on_es_sources_but_not_on_a_histogram(svc_es):
    svc, _ = svc_es
    out = await svc.operating_profile(RATE, source="es")
    assert out["kind"] == "rate" and out["expr"] == RATE
    with pytest.raises(SourceError, match="no single operating range"):
        await svc.operating_profile(HIST, source="es")


async def test_normal_band_and_analyze_on_an_es_dataset(svc_es):
    svc, _ = svc_es
    out = await svc.query(RATE, start="now-1h", step="1m", source="es")
    panel = svc.show(out["dataset"], "How busy is checkout?", compute=["normal"]).panel
    normal = svc.panel_data(panel.id, 800)["overlays"]["normal"]
    assert normal["available"] is False
    assert "not computed yet" in normal["reason"]
    # analyze says the profile has no cycle
    res = await svc.analyze_profiled(out["dataset"])
    assert res["seasonal_centre"]["status"] == "not_seasonal"
    assert "no daily/weekly cycle" in res["seasonal_centre"]["reason"]


async def test_catalog_scan_on_es_queries_each_field_as_a_stats_aggregation(tmp_path):
    """A catalogued ES name is a document field: the scan sends a stats aggregation on it, not
    the bare name as a query; a histogram-mapped field has no per-document values and is skipped."""
    from telemetry_nerd.model.discovery import Discovery, MetricInfo

    class Fields(FakeEsSource):
        async def discover(self) -> Discovery:
            return Discovery(
                (MetricInfo("event.duration", "gauge"), MetricInfo("latency.hist", "histogram")),
                (), {}, None, 1.0, ("cardinality_unavailable",), False, naming="fields",
            )  # fmt: skip

    svc = make_service(tmp_path)
    es = Fields()
    svc.sources.attach("es", es)
    await svc.learn("es")
    out = await svc.scan_metrics("es", ["event.duration", "latency.hist"])
    assert [s["metric"] for s in out["scanned"]] == ["event.duration"] and not out["failed"]
    assert es.calls == [
        ("fetch", json.dumps({"aggs": {"v": {"stats": {"field": "event.duration"}}}}))
    ]
    assert "histogram field" in out["skipped"][0]["reason"]
    # per-step aggregates of a document field: monotonicity says nothing about counter vs gauge
    assert out["scanned"][0]["verdict"].startswith("n/a")
    claims = svc.ws.catalog_entry("es", "event.duration").claims.get("type", [])
    assert not [c for c in claims if c.origin == "stats"]
