"""Vectors for the Rust tn-sources ES port: requests/responses/results of the Python adapter.

Run from the repo root: uv run python <this> <out_dir>
"""

from __future__ import annotations

import asyncio
import datetime
import math
import sys
from pathlib import Path

import httpx
import numpy as np
import orjson

sys.path.insert(0, ".")
from botocore.credentials import Credentials

import telemetry_nerd.sources.sigv4 as sigv4mod
from telemetry_nerd.model.time import TimeRange
from telemetry_nerd.sources import inflight
from telemetry_nerd.sources.base import Limits, SourceError
from telemetry_nerd.sources.esquery import EsQuery
from tests.unit import test_esquery as tq
from tests.unit.es_fake import (
    CAPS,
    RNG,
    START,
    FakeEs,
    es_error,
    fixture,
    search_response,
    tb,
)

OUT = Path(sys.argv[1])
OUT.mkdir(parents=True, exist_ok=True)
M = 60_000


def dumps(x):
    return orjson.dumps(x).decode()


def write(name: str, obj) -> None:
    (OUT / name).write_bytes(orjson.dumps(obj, option=orjson.OPT_INDENT_2))


def err(e: Exception) -> dict:
    return {
        "error": {"class": type(e).__name__, "message": str(e), "hint": getattr(e, "hint", None)}
    }


def fnum(x):
    """floats JSON can carry: +-inf/nan as strings."""
    if isinstance(x, float) and not math.isfinite(x):
        return "nan" if math.isnan(x) else ("inf" if x > 0 else "-inf")
    return x


def fetch_json(r) -> dict:
    return {
        "buckets": [{k: fnum(v) for k, v in row.items()} for row in r.buckets.to_dicts()],
        "series": r.series.to_dicts(),
        "partial": r.partial,
        "failed": [list(f) for f in r.failed],
        "notes": list(r.notes),
    }


def dist_json(d) -> dict:
    s = d.scheme
    return {
        "rows": [{k: fnum(v) for k, v in row.items()} for row in d.rows.to_dicts()],
        "columns": d.columns.to_dicts(),
        "series": d.series.to_dicts(),
        "scheme": {
            "kind": s.kind,
            "edges": list(s.edges),
            "schema": s.schema,
            "per_decade": s.per_decade,
            "width": s.width,
            "offset": s.offset,
        },
        "expr": d.expr,
        "caveats": list(d.caveats),
        "failed": [list(f) for f in d.failed],
    }


def disc_json(d) -> dict:
    return {
        "metrics": [[m.name, m.type, m.help, m.unit, m.provenance, m.resets] for m in d.metrics],
        "label_names": list(d.label_names),
        "histograms": d.histograms,
        "cardinality": d.cardinality,
        "metadata_coverage": d.metadata_coverage,
        "caveats": list(d.caveats),
        "partial": d.partial,
        "origin": d.origin,
        "naming": d.naming,
        "staleness_lookback_ms": d.staleness_lookback_ms,
    }


# ---- adapter scenarios ------------------------------------------------------------------------


class Recorder:
    def __init__(self, handler):
        self.handler = handler
        self.exchanges: list[dict] = []

    def __call__(self, request: httpx.Request) -> httpx.Response:
        resp = self.handler(request)
        self.exchanges.append({
            "method": request.method,
            "path": request.url.path,
            "query": [[k, v] for k, v in request.url.params.multi_items()],
            "content_type": request.headers.get("content-type"),
            "body": request.content.decode(),
            "status": resp.status_code,
            "response": resp.content.decode(),
        })  # fmt: skip
        return resp


SCENARIOS: list[dict] = []


def scenario(name, *, fake=None, handler=None, ctor=None, calls, inflight_limits=None):
    SCENARIOS.append({"name": name, "fake": fake, "handler": handler, "ctor": ctor or {},
                      "calls": calls, "inflight": inflight_limits or {}})  # fmt: skip


async def run_scenario(sc: dict) -> dict:
    from telemetry_nerd.sources.elasticsearch import ElasticsearchSource

    handler = sc["handler"] if sc["handler"] is not None else (sc["fake"] or FakeEs())
    rec = Recorder(handler)
    ctor = dict(sc["ctor"])
    kw = {}
    if "limits" in ctor:
        kw["limits"] = Limits(**ctor["limits"])
    for k in ("flavor", "resolution_ms", "via_grafana_proxy"):
        if k in ctor:
            kw[k] = ctor[k]
    src = ElasticsearchSource("es", "http://es.test:9200", index_pattern="tn-access-*",
                              time_field="@timestamp",
                              client=httpx.AsyncClient(transport=httpx.MockTransport(rec)), **kw)  # fmt: skip
    saved = (inflight.MAX_DOCS, inflight.PAGE)
    inflight.MAX_DOCS = sc["inflight"].get("max_docs", saved[0])
    inflight.PAGE = sc["inflight"].get("page", saved[1])
    results = []
    try:
        for call in sc["calls"]:
            m, args = call[0], call[1:]
            try:
                if m == "probe":
                    out = await src.probe()
                    out.pop("latency_ms", None)
                    results.append({"ok": out})
                elif m == "discover":
                    results.append({"ok": disc_json(await src.discover())})
                elif m in ("fetch", "fetch_values"):
                    expr, (a, b), step = args
                    r = await getattr(src, m)(expr, TimeRange(a, b), step)
                    results.append({"ok": fetch_json(r)})
                elif m == "fetch_histogram":
                    expr, by, (a, b), step = args
                    d = await src.fetch_histogram(expr, by, TimeRange(a, b), step)
                    results.append({"ok": dist_json(d)})
                else:
                    raise AssertionError(m)
            except SourceError as e:
                results.append(err(e))
    finally:
        inflight.MAX_DOCS, inflight.PAGE = saved
    return {"name": sc["name"], "ctor": ctor, "inflight": sc["inflight"], "calls": [
        [c[0], *[list(x) if isinstance(x, tuple) else x for x in c[1:]]] for c in sc["calls"]],
        "results": results, "exchanges": rec.exchanges}  # fmt: skip


R = (RNG.start_ms, RNG.end_ms)

# probe ---------------------------------------------------------------------------------------
scenario("probe_es8", calls=[["probe"]])
scenario(
    "probe_os2",
    fake=FakeEs(root=fixture("root_os2.json")),
    ctor={"flavor": "opensearch"},
    calls=[["probe"]],
)
scenario("probe_flavor_mismatch", fake=FakeEs(root=fixture("root_os2.json")), calls=[["probe"]])
for i, (root, fl) in enumerate(
    [
        ({"version": {"number": "7.9.3"}}, "elasticsearch"),
        ({"version": {"number": "7.10.2"}}, "elasticsearch"),
        ({"version": {"number": "1.0.0", "distribution": "opensearch"}}, "opensearch"),
        ({"version": {"number": "0.9.0", "distribution": "opensearch"}}, "opensearch"),
        ({"version": {"number": "8"}}, "elasticsearch"),
        ({"version": {}}, "elasticsearch"),
        ({}, "elasticsearch"),
    ]
):
    scenario(f"probe_version_{i}", fake=FakeEs(root=root), ctor={"flavor": fl}, calls=[["probe"]])
scenario("probe_403_root", fake=FakeEs(root=es_error(403, "security_exception",
         "action [cluster:monitor/main] is unauthorized")), calls=[["probe"]])  # fmt: skip
scenario("probe_no_index", fake=FakeEs(indices=()), calls=[["probe"]])
_caps = {k: v for k, v in CAPS.items() if k != "@timestamp"}
_caps["event.created"] = {"date": {"type": "date", "searchable": True, "aggregatable": True}}
scenario("probe_missing_time_field", fake=FakeEs(caps=_caps), calls=[["probe"]])
scenario("probe_time_field_keyword", fake=FakeEs(caps={**CAPS, "@timestamp": {"keyword": {
    "type": "keyword", "aggregatable": True}}}), calls=[["probe"]])  # fmt: skip
scenario("probe_401", handler=lambda r: httpx.Response(401, text="Unauthorized"), calls=[["probe"]])
scenario(
    "probe_non_json",
    handler=lambda r: httpx.Response(200, text="<html>login</html>"),
    calls=[["probe"]],
)
scenario(
    "probe_503",
    handler=lambda r: es_error(503, "master_not_discovered_exception", "no master"),
    calls=[["probe"]],
)
scenario("probe_503_text", handler=lambda r: httpx.Response(503, text="down"), calls=[["probe"]])
scenario("probe_list_body", handler=lambda r: httpx.Response(200, json=[1, 2]), calls=[["probe"]])

# discover ------------------------------------------------------------------------------------
_all = fixture("field_caps_all.json")
scenario(
    "discover_all",
    fake=FakeEs(caps=_all["fields"], indices=tuple(_all["indices"])),
    calls=[["discover"]],
)
scenario("discover_no_numeric", fake=FakeEs(caps={"service.name": CAPS["service.name"],
         "@timestamp": CAPS["@timestamp"]}), calls=[["discover"]])  # fmt: skip
scenario(
    "discover_truncated",
    fake=FakeEs(caps=_all["fields"], indices=tuple(_all["indices"])),
    ctor={"limits": {"max_metrics": 2}},
    calls=[["discover"]],
)
STATS1 = dumps({"aggs": {"lat": {"stats": {"field": "event.duration"}}}})
scenario(
    "discover_clears_cache",
    fake=FakeEs(search=search_response([])),
    calls=[["fetch", STATS1, R, M], ["discover"], ["fetch", STATS1, R, M]],
)

# fetch ---------------------------------------------------------------------------------------
QS = {"query_string": {"query": "service.name:checkout"}}
RATE = dumps({"query": QS})
STATS = dumps({"query": QS, "aggs": {"lat": {"stats": {"field": "event.duration"}}}})
COUNT = dumps({"aggs": {"n": {"value_count": {"field": "event.duration"}}}})
SUM = dumps({"aggs": {"s": {"sum": {"field": "event.duration"}}}})
P99 = dumps({"aggs": {"p": {"percentiles": {"field": "event.duration", "percents": [99]}}}})
BY_STATUS_RATE = dumps({"aggs": {"by_status": {"terms": {"field": "http.response.status_code"}}}})
BY_STATUS_STATS = dumps({"aggs": {"by_status": {"terms": {"field": "http.response.status_code"},
                         "aggs": {"lat": {"stats": {"field": "event.duration"}}}}}})  # fmt: skip
HIST = dumps({"aggs": {"h": {"histogram": {"field": "event.duration", "interval": 25}}}})
RATE_BUCKETS = [tb(START - M, 0), tb(START, 120), tb(START + M, 0), tb(START + 2 * M, 60),
                tb(START + 3 * M, 0)]  # fmt: skip

scenario("rate", fake=FakeEs(search=search_response(RATE_BUCKETS)), calls=[["fetch", RATE, R, M]])
scenario(
    "rate_unicode_query",
    fake=FakeEs(search=search_response(RATE_BUCKETS)),
    calls=[["fetch", dumps({"query": {"match": {"msg": "café ☕ \u0007"}}}), R, M]],
)
scenario(
    "rate_offset_range",
    fake=FakeEs(search=search_response(RATE_BUCKETS)),
    calls=[["fetch", RATE, (START + 15_000, START + 75_000), M]],
)
rm = {"derived": {"type": "double", "script": {"source": "emit(doc['event.duration'].value)"}}}
scenario("runtime_mappings", fake=FakeEs(search=search_response([tb(START, 30, s={"value": 300.0})])),
         calls=[["fetch", dumps({"aggs": {"s": {"sum": {"field": "derived"}}},
                                 "runtime_mappings": rm}), R, M]])  # fmt: skip
scenario("field_rate", fake=FakeEs(search=search_response([
    tb(START, 30, n={"value": 30}), tb(START + M, 0, n={"value": 0}),
    tb(START + 2 * M, 6, n={"value": 3})])), calls=[["fetch", COUNT, R, M]])  # fmt: skip
scenario("sum", fake=FakeEs(search=search_response([
    tb(START, 30, s={"value": 300.0}), tb(START + M, 0, s={"value": 0}),
    tb(START + 2 * M, 6, s={"value": 30.0})])), calls=[["fetch", SUM, R, M]])  # fmt: skip
scenario(
    "sum_not_numeric",
    calls=[["fetch", dumps({"aggs": {"s": {"sum": {"field": "service.name"}}}}), R, M]],
)
scenario(
    "stats",
    fake=FakeEs(
        search=search_response(
            [
                tb(
                    START,
                    12,
                    lat={"count": 12, "min": 40.0, "max": 100.0, "avg": 50.0, "sum": 600.0},
                ),
                tb(
                    START + M,
                    4,
                    lat={"count": 0, "min": None, "max": None, "avg": None, "sum": 0.0},
                ),
                tb(
                    START + 2 * M,
                    1,
                    lat={"count": 1, "min": 7.0, "max": 7.0, "avg": 7.0, "sum": 7.0},
                ),
            ]
        )
    ),
    calls=[["fetch", STATS, R, M]],
)
scenario(
    "stats_malformed",
    fake=FakeEs(
        search=search_response(
            [
                tb(START, 12, lat={"count": 12, "min": 40.0, "max": None, "avg": 50.0}),
            ]
        )
    ),
    calls=[["fetch", STATS, R, M]],
)
scenario(
    "percentile",
    fake=FakeEs(
        search=search_response(
            [
                tb(START, 40, p={"values": {"99.0": 812.5}}, __tn_n={"value": 40}),
                tb(START + M, 5, p={"values": {"99.0": None}}, __tn_n={"value": 0}),
            ]
        )
    ),
    calls=[["fetch", P99, R, M], ["fetch_values", P99, R, M]],
)
scenario("percentile_list", fake=FakeEs(search=search_response([
    tb(START, 3, p={"values": [{"key": 99.0, "value": 9.0}]}, __tn_n={"value": 3})])),
    calls=[["fetch_values", P99, R, M]])  # fmt: skip
scenario(
    "grouped_stats",
    fake=FakeEs(search=fixture("search_stats_by_status.json")),
    calls=[["fetch", BY_STATUS_STATS, R, M]],
)


def _terms(*pairs):
    return {"sum_other_doc_count": 0, "buckets": [{"key": k, "doc_count": n} for k, n in pairs]}


scenario(
    "grouped_rate",
    fake=FakeEs(
        search=search_response(
            [
                tb(START, 12, by_status=_terms((200, 10), (500, 2))),
                tb(START + M, 6, by_status=_terms((200, 6))),
            ]
        )
    ),
    calls=[["fetch", BY_STATUS_RATE, R, M]],
)
scenario("truncated_terms", fake=FakeEs(search=search_response([tb(START, 12, by_status={
    "sum_other_doc_count": 3, "buckets": [{"key": 200, "doc_count": 9}]})])),
    calls=[["fetch", BY_STATUS_RATE, R, M]])  # fmt: skip
scenario("series_limit", fake=FakeEs(search=search_response([tb(START, 3, by_status={
    "sum_other_doc_count": 0, "buckets": [{"key": 200, "doc_count": 2},
                                          {"key": 500, "doc_count": 1}]})])),
    ctor={"limits": {"max_series": 1}}, calls=[["fetch", BY_STATUS_RATE, R, M]])  # fmt: skip
scenario("too_many_steps", calls=[["fetch", RATE, (START, START + 12_000_000), 1_000]])
scenario(
    "msearch",
    fake=FakeEs(search=search_response(RATE_BUCKETS)),
    ctor={"via_grafana_proxy": True},
    calls=[["fetch", RATE, R, M]],
)
scenario(
    "msearch_unicode",
    fake=FakeEs(search=search_response(RATE_BUCKETS)),
    ctor={"via_grafana_proxy": True},
    calls=[["fetch", dumps({"query": {"match": {"msg": "café"}}}), R, M]],
)
_item_error = {"error": {"type": "index_not_found_exception",
                         "reason": "no such index [tn-access-x]",
                         "root_cause": [{"type": "index_not_found_exception",
                                         "reason": "no such index [tn-access-x]"}]}, "status": 404}  # fmt: skip
scenario(
    "msearch_item_error",
    fake=FakeEs(search=_item_error),
    ctor={"via_grafana_proxy": True},
    calls=[["fetch", RATE, R, M]],
)
scenario(
    "timed_out",
    fake=FakeEs(search=search_response(RATE_BUCKETS, timed_out=True)),
    calls=[["fetch", RATE, R, M]],
)
_failures = [{"shard": 0, "index": "tn-access-1",
              "reason": {"type": "node_disconnected_exception", "reason": "node left"}}]  # fmt: skip
scenario("shard_failures", fake=FakeEs(search=search_response(RATE_BUCKETS, total=2, failed=1,
         failures=_failures)), calls=[["fetch", RATE, R, M]])  # fmt: skip
scenario("timed_out_and_shards", fake=FakeEs(search=search_response(RATE_BUCKETS, timed_out=True,
         total=3, failed=2)), calls=[["fetch", RATE, R, M]])  # fmt: skip
scenario(
    "zero_shards", fake=FakeEs(search=search_response([], total=0)), calls=[["fetch", RATE, R, M]]
)
scenario(
    "unmapped_field",
    fake=FakeEs(caps={k: v for k, v in CAPS.items() if k != "event.duration"}),
    calls=[["fetch", STATS, R, M]],
)
scenario("keyword_not_numeric", calls=[["fetch", dumps({"aggs": {"lat": {"stats": {
    "field": "service.name"}}}}), R, M]])  # fmt: skip
scenario("stats_on_histogram_field", calls=[["fetch", dumps({"aggs": {"lat": {"stats": {
    "field": "latency_hist"}}}}), R, M]])  # fmt: skip
scenario(
    "sum_on_histogram_field",
    fake=FakeEs(search=search_response([tb(START, 30, s={"value": 300.0})])),
    calls=[["fetch", dumps({"aggs": {"s": {"sum": {"field": "latency_hist"}}}}), R, M]],
)
scenario("percentiles_on_histogram_field", fake=FakeEs(search=search_response([
    tb(START, 30, p={"values": {"50.0": 10.0}}, __tn_n={"value": 30})])),
    calls=[["fetch_values", dumps({"aggs": {"p": {"percentiles": {"field": "latency_hist",
                                                                   "percents": [50]}}}}), R, M]])  # fmt: skip
scenario(
    "terms_on_text",
    calls=[["fetch", dumps({"aggs": {"by_msg": {"terms": {"field": "message"}}}}), R, M]],
)
scenario("mapping_conflict", fake=FakeEs(caps={**CAPS, "event.duration": {
    "long": {"type": "long", "aggregatable": True},
    "keyword": {"type": "keyword", "aggregatable": True}}}), calls=[["fetch", STATS, R, M]])  # fmt: skip
scenario(
    "field_cache",
    fake=FakeEs(search=search_response([])),
    calls=[["fetch", STATS, R, M], ["fetch", STATS, R, M]],
)
scenario(
    "unsupported_shape", calls=[["fetch", dumps({"aggs": {"a": {"avg": {"field": "x"}}}}), R, M]]
)
scenario("histogram_in_fetch", calls=[["fetch_values", HIST, R, M]])
scenario(
    "malformed_no_buckets",
    fake=FakeEs(search={"_shards": {"total": 1}}),
    calls=[["fetch", RATE, R, M]],
)
scenario(
    "malformed_time_bucket",
    fake=FakeEs(search=search_response([{"doc_count": 3, "x": 1.5}])),
    calls=[["fetch", RATE, R, M]],
)
scenario(
    "grouping_missing",
    fake=FakeEs(search=search_response([tb(START, 3)])),
    calls=[["fetch", BY_STATUS_RATE, R, M]],
)

TOO_MANY = {
    "type": "too_many_buckets_exception",
    "reason": "Trying to create too many buckets. Must be less than or equal to: [65536]",
}
FIELDDATA = ("Text fields are not optimised for operations that require per-document field data "
             "like aggregations and sorting, so these operations are disabled by default. Please "
             "use a keyword field instead. Alternatively, set fielddata=true on [message]")  # fmt: skip
for i, resp in enumerate(
    [
        es_error(400, "parsing_exception", "unknown query [query_strin]"),
        es_error(400, "x_content_parse_exception", "[1:10] unknown field [qury]"),
        es_error(
            400,
            "search_phase_execution_exception",
            "all shards failed",
            root=("query_shard_exception", "failed to create query: For input string"),
        ),
        es_error(400, "illegal_argument_exception", FIELDDATA),
        es_error(503, "search_phase_execution_exception", "all shards failed", caused_by=TOO_MANY),
        es_error(400, "too_many_buckets_exception", TOO_MANY["reason"]),
        es_error(429, "circuit_breaking_exception", "[parent] Data too large"),
        es_error(429, "es_rejected_execution_exception", "rejected execution of coordinating"),
        es_error(500, "null_pointer_exception", "boom"),
        es_error(403, "security_exception", "action [indices:data/read/search] is unauthorized"),
        es_error(404, "index_not_found_exception", "no such index [tn-access-x]"),
        httpx.Response(200, text="<html>Sign in</html>"),
        httpx.Response(400, json={"error": "plain string error"}),
        httpx.Response(400, json={"error": {"reason": "no type"}}),
        httpx.Response(418, json={}),
    ]
):
    scenario(f"search_error_{i}", fake=FakeEs(search=resp), calls=[["fetch", RATE, R, M]])

# histogram -----------------------------------------------------------------------------------
SELECTOR = dumps({"query": {"query_string": {"query": "NOT url.path:\"/healthz\""}},
                  "aggs": {"lat": {"histogram": {"field": "event.duration", "interval": 25}}}})  # fmt: skip


def hist(*pairs):
    return {"buckets": [{"key": k, "doc_count": n} for k, n in pairs]}


scenario("hist_ungrouped", fake=FakeEs(search=search_response([
    tb(START - M, 0, lat=hist()), tb(START, 13, lat=hist((0.0, 10), (25.0, 0), (50.0, 3))),
    tb(START + M, 0, lat=hist()), tb(START + 2 * M, 4, lat=hist((25.0, 4)))])),
    calls=[["fetch_histogram", SELECTOR, [], R, M]])  # fmt: skip


def by(*groups):
    return {"sum_other_doc_count": 0,
            "buckets": [{"key": k, "doc_count": sum(n for _, n in h), "lat": hist(*h)}
                        for k, h in groups]}  # fmt: skip


scenario("hist_by_one", fake=FakeEs(search=search_response([
    tb(START, 15, __tn_by=by(("checkout", [(25.0, 10)]), ("search", [(0.0, 5)]))),
    tb(START + M, 10, __tn_by=by(("checkout", [(25.0, 10)])))])),
    calls=[["fetch_histogram", SELECTOR, ["service.name"], R, M]])  # fmt: skip
scenario("hist_offset", fake=FakeEs(search=search_response([tb(START, 2, lat=hist((5.0, 2)))])),
         calls=[["fetch_histogram", dumps({"aggs": {"lat": {"histogram": {
             "field": "event.duration", "interval": 10, "offset": 5}}}}), [], R, M]])  # fmt: skip


def byc(*groups):
    return {"buckets": [{"key": k, "doc_count": sum(n for _, n in h), "lat": hist(*h)}
                        for k, h in groups]}  # fmt: skip


scenario("hist_by_two", fake=FakeEs(search=search_response([tb(START, 15, __tn_by=byc(
    ({"service.name": "checkout", "url.path": "/pay"}, [(25.0, 10)]),
    ({"service.name": "search", "url.path": "/q"}, [(0.0, 5)])))])),
    calls=[["fetch_histogram", SELECTOR, ["service.name", "url.path"], R, M]])  # fmt: skip
scenario("hist_composite_cap", fake=FakeEs(search=search_response([tb(START, 9, __tn_by={"buckets": [
    {"key": {"service.name": "checkout", "url.path": "/pay"}, "doc_count": 9, "lat": hist()}]})])),
    ctor={"limits": {"max_series": 0}},
    calls=[["fetch_histogram", SELECTOR, ["service.name", "url.path"], R, M]])  # fmt: skip
RANGE_SELECTOR = dumps({"aggs": {"r": {"range": {"field": "event.duration",
                        "ranges": [{"to": 25}, {"from": 25, "to": 50}, {"from": 50}]}}}})  # fmt: skip
scenario("hist_range", fake=FakeEs(search=search_response([tb(START, 13, r={"buckets": [
    {"to": 25, "doc_count": 10}, {"from": 25, "to": 50, "doc_count": 0},
    {"from": 50, "doc_count": 3}]})])), calls=[["fetch_histogram", RANGE_SELECTOR, [], R, M]])  # fmt: skip
scenario("hist_not_histogram", calls=[["fetch_histogram", STATS1, [], R, M]])
scenario("hist_truncated_groups", fake=FakeEs(search=search_response([
    tb(START, 9, __tn_by={"sum_other_doc_count": 4, "buckets": []})])),
    calls=[["fetch_histogram", SELECTOR, ["service.name"], R, M]])  # fmt: skip
scenario("hist_partial", fake=FakeEs(search=search_response([tb(START, 1, lat=hist((0.0, 1)))],
         timed_out=True)), calls=[["fetch_histogram", SELECTOR, [], R, M]])  # fmt: skip
scenario(
    "hist_no_leaves",
    fake=FakeEs(search=search_response([tb(START, 1)])),
    calls=[["fetch_histogram", SELECTOR, [], R, M]],
)

# in_flight -----------------------------------------------------------------------------------


def _form(**params):
    body = {"field": "event.duration", "unit": "ns", "timestamp": "end", **params}
    return dumps({"query": QS, "aggs": {"l": {"in_flight": body}}})


def _docs(pairs):
    return [{"fields": {"@timestamp": [str(t)], "event.duration": [d]}} for t, d in pairs]


def _cluster(pairs, page_extra=0):
    def search(body):
        rng = body["query"]["bool"]["filter"][1]["range"]["@timestamp"]
        inside = [(t, d) for t, d in pairs if rng["gte"] <= t < rng["lt"]]
        if body.get("size", 0) == 0:
            h = body["aggs"]["__tn_time"]["date_histogram"]
            step = int(h["fixed_interval"][:-2])
            keys = range(rng["gte"], rng["lt"], step)
            return search_response(
                [tb(k, sum(1 for t, _ in inside if k <= t < k + step)) for k in keys]
            )
        resp = search_response([])
        resp["hits"]["hits"] = _docs(inside) + _docs(inside[:1]) * page_extra
        return resp

    return FakeEs(search=search)


PAIRS = [(START + 30_000, 20_000 * 10**6), (START + 90_000, 90_000 * 10**6),
         (START + 150_000, 30_000 * 10**6)]  # fmt: skip
scenario("inflight_basic", fake=_cluster(PAIRS), calls=[["fetch", _form(max_duration="2m"), R, M]])
scenario(
    "inflight_undercount", fake=_cluster(PAIRS), calls=[["fetch", _form(max_duration="30s"), R, M]]
)
scenario(
    "inflight_missing",
    fake=_cluster([*PAIRS, (START + 100_000, None)]),
    calls=[["fetch", _form(max_duration="2m"), R, M]],
)
scenario(
    "inflight_start",
    fake=_cluster([(START + 10_000, 20_000 * 10**6), (START + 61_000, 5 * 10**9)]),
    calls=[["fetch", _form(max_duration="30s", timestamp="start"), R, M]],
)
scenario(
    "inflight_cap",
    fake=_cluster(PAIRS),
    inflight_limits={"max_docs": 2},
    calls=[["fetch", _form(max_duration="2m"), R, M]],
)
scenario(
    "inflight_full_page",
    fake=_cluster(PAIRS, page_extra=4),
    inflight_limits={"max_docs": 100, "page": 4},
    calls=[["fetch", _form(max_duration="2m"), R, M]],
)
rng = np.random.default_rng(11)
_ts = (START - 60_000 + rng.uniform(0, 300_000, 400)).astype(np.int64)
_dur = rng.exponential(2_000, 400)
_pairs = sorted((int(t), float(d) * 10**6) for t, d in zip(_ts, _dur, strict=True))
scenario(
    "inflight_random", fake=_cluster(_pairs), calls=[["fetch", _form(max_duration="1m"), R, 10_000]]
)


async def main() -> None:
    out = [await run_scenario(sc) for sc in SCENARIOS]
    write("es_scenarios.json", out)


asyncio.run(main())

# ---- EsQuery vectors ----------------------------------------------------------------------------

EXPRS = [t for t, _ in tq.REFUSALS]
EXPRS += [
    dumps({"query": QS}),
    "{}",
    STATS,
    COUNT,
    SUM,
    P99,
    HIST,
    BY_STATUS_RATE,
    BY_STATUS_STATS,
    dumps({"aggregations": tq.STATS}),
    dumps({"aggs": {"p": {"percentiles": {"field": "x", "percents": [99.9]}}}}),
    dumps({"aggs": {"h": {"histogram": {"field": "x", "interval": 25, "offset": 5}}}}),
    dumps(
        {
            "aggs": {
                "r": {
                    "range": {
                        "field": "x",
                        "ranges": [{"to": 25}, {"from": 25, "to": 50}, {"from": 50}],
                    }
                }
            }
        }
    ),
    dumps(
        {
            "aggs": {
                "r": {"range": {"field": "x", "ranges": [{"to": 25}, {"from": 25}], "keyed": True}}
            }
        }
    ),
    dumps({"aggs": {"r": {"range": {"field": "x", "ranges": []}}}}),
    dumps({"aggs": {"r": {"range": {"field": "x", "ranges": [{}]}}}}),
    dumps({"aggs": {"r": {"range": {"field": "x", "ranges": [{"from": "a"}]}}}}),
    dumps(
        {
            "query": QS,
            "runtime_mappings": {"derived": {"type": "long", "script": {"source": "emit(1)"}}},
        }
    ),
    dumps({"runtime_mappings": {}}),
    dumps({"runtime_mappings": {"derived": {"script": {"source": "emit(1)"}}}}),
    dumps(
        {
            "aggs": {"s": {"stats": {"field": "derived"}}},
            "runtime_mappings": {"derived": {"type": "double"}},
        }
    ),
    dumps(
        {
            "aggs": {
                "g": {
                    "composite": {
                        "sources": [
                            {"svc": {"terms": {"field": "service.name"}}},
                            {"st": {"terms": {"field": "code"}}},
                        ],
                        "size": 100,
                    }
                }
            }
        }
    ),
    dumps(
        {
            "aggs": {
                "g": {
                    "composite": {
                        "sources": [
                            {"a": {"terms": {"field": "s"}}},
                            {"b": {"terms": {"field": "c"}}},
                            {"c": {"terms": {"field": "u"}}},
                        ],
                        "size": 10,
                    },
                    "aggs": tq.STATS,
                }
            }
        }
    ),
    dumps({"aggs": {"g": {"composite": {"sources": [{"a": {"terms": {"field": "x"}}}]}}}}),
    dumps(
        {
            "aggs": {
                "g": {
                    "composite": {
                        "sources": [
                            {"a": {"terms": {"field": "x"}}},
                            {"b": {"terms": {"field": "y"}}},
                        ],
                        "after": {},
                    }
                }
            }
        }
    ),
    dumps(
        {
            "aggs": {
                "g": {
                    "composite": {
                        "sources": [
                            {"a": {"date_histogram": {"field": "x"}}},
                            {"b": {"terms": {"field": "y"}}},
                        ]
                    }
                }
            }
        }
    ),
    dumps(
        {
            "aggs": {
                "l": {"in_flight": {"field": "event.duration", "unit": "ns", "timestamp": "end"}}
            }
        }
    ),
    dumps(
        {
            "aggs": {
                "l": {
                    "in_flight": {
                        "field": "d",
                        "unit": "s",
                        "timestamp": "start",
                        "max_duration": "30s",
                    }
                }
            }
        }
    ),
    dumps({"aggs": {"l": {"in_flight": {"field": "d", "timestamp": "end"}}}}),
    dumps({"aggs": {"l": {"in_flight": {"field": "d", "unit": "ns", "timestamp": "middle"}}}}),
    dumps(
        {
            "aggs": {
                "l": {
                    "in_flight": {
                        "field": "d",
                        "unit": "ns",
                        "timestamp": "end",
                        "max_duration": "soon",
                    }
                }
            }
        }
    ),
    dumps(
        {
            "aggs": {
                "l": {
                    "in_flight": {
                        "field": "d",
                        "unit": "ns",
                        "timestamp": "end",
                        "max_duration": 30,
                    }
                }
            }
        }
    ),
    dumps(
        {
            "aggs": {
                "l": {
                    "in_flight": {
                        "field": "d",
                        "unit": "ns",
                        "timestamp": "end",
                        "max_duration": "0s",
                    }
                }
            }
        }
    ),
    dumps(
        {
            "aggs": {
                "l": {"in_flight": {"field": "d", "unit": "ns", "timestamp": "end", "bucket": 1}}
            }
        }
    ),
    dumps(
        {
            "aggs": {
                "t": {
                    "terms": {"field": "h"},
                    "aggs": {"l": {"in_flight": {"field": "d", "unit": "ns", "timestamp": "end"}}},
                }
            }
        }
    ),
    dumps({"aggs": {"a": {"stats": {"field": "x"}, "meta": {"m": 1}}}}),
    dumps({"aggs": {"a": {"stats": {"field": "x"}, "terms": {"field": "y"}}}}),
    dumps({"aggs": {"a": 5}}),
    dumps({"aggs": {"a": {"stats": 5}}}),
    dumps({"aggs": None}),
    dumps({"query": None}),
    dumps(
        {
            "aggs": {
                "t": {
                    "terms": {"field": "s", "size": 50},
                    "aggs": {"n": {"value_count": {"field": "u"}}},
                }
            }
        }
    ),
    dumps({"aggs": {"a": {"stats": {"field": ""}}}}),
    dumps({"aggs": {"p": {"percentiles": {"field": "x", "percents": [True]}}}}),
    dumps({"aggs": {"h": {"histogram": {"field": "x", "interval": 5, "offset": None}}}}),
    dumps({"size": 0, "from": 1}),
    "",
    "[1, 2",
]


def parsed(q: EsQuery) -> dict:
    return {"form": q.form, "metric_name": q.metric_name, "metric": q.metric, "field": q.field,
            "group_name": q.group_name, "group": q.group, "group_kind": q.group_kind,
            "group_fields": list(q.group_fields), "q": q.q, "interval": q.interval,
            "offset": q.offset, "edges": list(q.edges), "unit_ms": q.unit_ms,
            "timestamp": q.timestamp, "max_duration_ms": q.max_duration_ms,
            "runtime_mappings": q.runtime_mappings,
            "fields": [list(f) for f in q.fields()]}  # fmt: skip


vectors = []
for text in EXPRS:
    try:
        q = EsQuery.parse(text)
    except SourceError as e:
        vectors.append({"expr": text, **err(e)})
        continue
    v = {"expr": text, "parsed": parsed(q),
         "body": q.body(TimeRange(START + 15_000, START + 255_000), 60_000, "@timestamp", 12.5),
         "body_text": httpx.Request("POST", "http://x", json=q.body(RNG, 60_000, "@timestamp", 30.0)).content.decode()}  # fmt: skip
    if q.form in ("histogram", "range", "stats", "rate"):
        v["with_group_1"] = q.with_group(["service.name"], 501).body(RNG, 60_000, "ts", 30.0)
        v["with_group_2"] = q.with_group(["service.name", "url.path"], 501).body(
            RNG, 60_000, "ts", 30.0
        )
    if q.form == "in_flight":
        v["count_body"] = q.in_flight_count_body(
            START - 7_000, START + 60_000, 10_000, "@timestamp", 30.0
        )
        v["docs_body"] = q.in_flight_docs_body(START, START + 60_000, 10_000, "@timestamp", 30.0)
    vectors.append(v)
write("esquery.json", vectors)

# ---- inflight derive vectors -------------------------------------------------------------------
rng = np.random.default_rng(3)
cases = []
for n, step in [(1, 1000), (5, 1000), (300, 1000), (2000, 250)]:
    start = 1_700_000_000_000 + rng.uniform(0, 20_000, n)
    end = start + rng.exponential(800, n)
    grid = np.arange(1_700_000_001_000, 1_700_000_020_001, step, dtype=np.int64)
    got = inflight.derive(start, end, grid, step)
    cases.append({"start": start.tolist(), "end": end.tolist(), "grid": grid.tolist(), "step": step,
                  "ends": got.ends.tolist(), "avg": got.avg.tolist(), "min": got.min.tolist(),
                  "max": got.max.tolist()})  # fmt: skip
write("inflight_derive.json", cases)

# ---- SigV4 vectors -----------------------------------------------------------------------------
FIXED = datetime.datetime(2026, 12, 24, 13, 45, 7, tzinfo=datetime.UTC)
import botocore.auth

botocore.auth.get_current_datetime = lambda: FIXED
sig_cases = []
for creds, method, url, headers, body, params in [
    (("AKIAFAKE", "secretfake", None), "GET", "http://es.test:9200/", {}, b"", None),
    (
        ("AKIAFAKE", "secretfake", "sessiontoken123"),
        "POST",
        "http://es.test:9200/idx/_search",
        {},
        b'{"a":1}',
        None,
    ),
    (
        ("AKIAFAKE", "secretfake", None),
        "GET",
        "http://es.test:9200/tn-access-*/_field_caps",
        {"User-Agent": "tn"},
        b"",
        {"fields": "*", "include_unmapped": "false"},
    ),
    (
        ("AKIAFAKE", "secretfake", None),
        "POST",
        "https://search-x.us-east-1.es.amazonaws.com/logs-*/_search",
        {"User-Agent": "tn", "Content-Type": "application/json"},
        b'{"size":0,"q":"caf\\u00e9"}',
        None,
    ),
    (
        ("AKIAFAKE", "secretfake", None),
        "POST",
        "https://search-x.us-east-1.es.amazonaws.com:443/_msearch",
        {"Content-Type": "application/x-ndjson", "X-Extra": "  a   b  "},
        b'{"index": "x"}\n{}\n',
        None,
    ),
    (("AK2", "sk2/+=", "tok"), "GET", "http://ES.Test:80/a/b/../c//d/", {}, b"", {"q": "a b&c/é~"}),
]:
    signer = sigv4mod.Signer("us-east-1", Credentials(*creds))
    out = signer.sign(method, url, headers, body, params=params)
    sig_cases.append({"creds": list(creds), "region": "us-east-1", "method": method, "url": url,
                      "headers": [[k, v] for k, v in headers.items()], "body": body.decode(),
                      "params": [[k, v] for k, v in (params or {}).items()],
                      "now_ms": int(FIXED.timestamp() * 1000),
                      "signed": out})  # fmt: skip
write("sigv4.json", sig_cases)
print("ok", len(SCENARIOS), len(vectors), len(cases), len(sig_cases))
