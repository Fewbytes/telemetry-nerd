"""Elasticsearch 8.x and OpenSearch 2.x end to end through the daemon binary (the epic's primary
validation tier; spec: Testing). Dataset rows are read back through tier-2 code
(tests/integration/binary.py)."""

import json

import httpx
import pytest

from tests.integration.binary import ToolError, daemon
from tests.integration.es_seed import GAP_MINUTE, MINUTES, MS, PATTERN, base_ms, seed

pytestmark = pytest.mark.integration

CHECKOUT = {"query_string": {"query": "service.name:checkout"}}


def expr(**doc) -> str:
    return json.dumps(doc)


@pytest.fixture(params=["elasticsearch", "opensearch"])
def cluster(request):
    return request.param, request.getfixturevalue(
        "es_url" if request.param == "elasticsearch" else "os_url"
    )


@pytest.fixture
async def seeded(cluster, tmp_path):
    flavor, url = cluster
    base = base_ms()
    seed(url, base)
    with daemon(tmp_path / "d") as tn:
        out = await tn.call("source_connect", name="es", url=url, flavor=flavor,
                            index_pattern=PATTERN, time_field="@timestamp")  # fmt: skip
        yield {"svc": tn, "connect": out, "base": base, "flavor": flavor, "url": url}


async def rows_of(svc, out: dict) -> tuple[list[dict], list[dict]]:
    """A query answer's dataset rows and series."""
    d = out["dataset"]
    return (await svc.table(d)).to_dicts(), (await svc.table(d, "series")).to_dicts()


def window(base: int) -> dict:
    # query buckets ending base + 1 m .. base + 30 m cover the seeded minutes 0 .. 29
    return {"start": str(base + 60_000), "end": str(base + MINUTES * 60_000), "step": "1m",
            "source": "es"}  # fmt: skip


def ends(base: int) -> list[int]:
    return [base + (m + 1) * 60_000 for m in range(MINUTES)]


async def test_probe_reads_each_flavor(seeded):
    status = seeded["connect"]["status"]
    assert status["reachable"] is True and status["distribution"] == seeded["flavor"]
    assert status["version"] and "flavor_mismatch" not in status and status["indices"] >= 1


async def test_opensearch_connected_as_elasticsearch_reports_the_mismatch(cluster, tmp_path):
    flavor, url = cluster
    if flavor != "opensearch":
        pytest.skip("the mismatch is OpenSearch reached as elasticsearch")
    seed(url, base_ms())
    with daemon(tmp_path / "d") as tn:
        out = await tn.call("source_connect", name="os", url=url, flavor="elasticsearch",
                            index_pattern=PATTERN, time_field="@timestamp")  # fmt: skip
    assert "opensearch" in out["status"]["flavor_mismatch"]


async def test_rate_is_documents_per_second_with_an_interior_zero(seeded):
    svc, base = seeded["svc"], seeded["base"]
    rows, _ = await rows_of(svc, await svc.call("query", expr=expr(query=CHECKOUT), **window(base)))
    got = {r["ts_ms"]: r["avg"] for r in rows}
    assert sorted(got) == ends(base)
    for m, ts in enumerate(ends(base)):
        assert got[ts] == pytest.approx(0.0 if m == GAP_MINUTE else 12 / 60), m


async def test_field_rate_counts_the_field_per_second(seeded):
    svc, base = seeded["svc"], seeded["base"]
    q = expr(query=CHECKOUT, aggs={"n": {"value_count": {"field": "event.duration"}}})
    rows, _ = await rows_of(svc, await svc.call("query", expr=q, **window(base)))
    vals = {r["ts_ms"]: r["avg"] for r in rows}
    assert vals[ends(base)[0]] == pytest.approx(0.2) and vals[ends(base)[GAP_MINUTE]] == 0.0


async def test_stats_is_the_mean_latency_with_its_count(seeded):
    svc, base = seeded["svc"], seeded["base"]
    q = expr(query=CHECKOUT, aggs={"lat": {"stats": {"field": "event.duration"}}})
    got, _ = await rows_of(svc, await svc.call("query", expr=q, **window(base)))
    rows = {r["ts_ms"]: r for r in got}
    assert ends(base)[GAP_MINUTE] not in rows and len(rows) == MINUTES - 1
    r = rows[ends(base)[0]]
    assert (r["count"], r["min"], r["max"]) == (12, 40 * MS, 100 * MS)
    assert r["avg"] == pytest.approx(50 * MS)


async def test_grouped_rate_is_one_series_per_status(seeded):
    svc, base = seeded["svc"], seeded["base"]
    q = expr(query=CHECKOUT, aggs={"by_status": {"terms": {"field": "http.response.status_code"}}})
    rows, series = await rows_of(svc, await svc.call("query", expr=q, **window(base)))
    labels = {r["series_id"]: json.loads(r["labels"])["http.response.status_code"]
              for r in series}  # fmt: skip
    per = {(labels[r["series_id"]], r["ts_ms"]): r["avg"] for r in rows}
    assert set(labels.values()) == {"200", "500"}
    assert per[("200", ends(base)[0])] == pytest.approx(10 / 60)
    assert per[("500", ends(base)[0])] == pytest.approx(2 / 60)
    assert per[("500", ends(base)[GAP_MINUTE])] == 0.0


async def test_percentile_is_a_quantile_with_its_count(seeded):
    svc, base = seeded["svc"], seeded["base"]
    q = expr(query=CHECKOUT,
             aggs={"p": {"percentiles": {"field": "event.duration", "percents": [50]}}})  # fmt: skip
    out = await svc.call("query", expr=q, **window(base))
    # a quantile dataset is no tier-2 input: its counts are read from the summary (12 documents
    # in each of the 29 non-empty minutes); its low-count values are not on the wire
    summary = out["summary"]
    assert summary["representation"] == "quantile"
    assert "approximate_percentile" in summary["caveats"]
    [row] = summary["series"]
    assert row["buckets"] == MINUTES - 1 and row["n_total"] == 12 * (MINUTES - 1)


async def test_query_distribution_is_query_chosen_document_counts(seeded):
    svc, base = seeded["svc"], seeded["base"]
    sel = expr(aggs={"lat": {"histogram": {"field": "event.duration", "interval": 25 * MS}}})
    out = await svc.call("query_distribution", selector=sel, by=["service.name"], **window(base))
    assert out["summary"]["buckets"].startswith("fixed-width buckets of")
    assert out["summary"]["buckets"].endswith("chosen by the query; each [lo, hi)")
    rows, series = await rows_of(svc, out)
    columns = (await svc.table(out["dataset"], "columns")).to_dicts()
    labels = {r["series_id"]: json.loads(r["labels"])["service.name"] for r in series}
    first = [(labels[r["series_id"]], r["bucket_lo"], r["bucket_hi"], r["count"])
             for r in rows if r["ts_ms"] == ends(base)[0]]  # fmt: skip
    assert sorted(first) == [
        ("checkout", 25 * MS, 50 * MS, 10.0), ("checkout", 100 * MS, 125 * MS, 2.0),
        ("search", 0.0, 25 * MS, 5.0),
    ]  # fmt: skip
    cols = {(labels[c["series_id"]], c["ts_ms"]): c["n"] for c in columns}
    assert cols[("checkout", ends(base)[GAP_MINUTE])] == 0.0
    assert cols[("search", ends(base)[0])] == 5.0
    f = await svc.call("fraction_over", dataset=out["dataset"], x=50 * MS)
    assert f["compare"] == ">=" and f["series"][0]["exact"] is True
    assert f["series"][0]["fraction"] == pytest.approx(2 / 17, rel=1e-3)  # 4 significant digits


async def test_discover_learns_fields_and_their_declared_units(seeded):
    svc = seeded["svc"]
    out = await svc.call("source_learn", source="es")
    assert out["metrics"] >= 2 and out["name_template_families"] == 0
    entry = await svc.call("catalog_get", metric="event.duration", source="es")
    # the ecs pack (telemetry-nerd-sgb.1) now claims event.duration's unit by exact name,
    # which outranks the source-declared metadata claim seen before that pack existed
    assert entry["resolved"]["unit"] == "ns", entry["claims"].get("unit")
    assert entry["claims"]["unit"][0]["origin"] == "pack", entry["claims"]["unit"]
    found = await svc.call("catalog_search", query="http.response.status_code", source="es")
    assert "http.response.status_code" in {r["metric"] for r in found["results"]}


async def test_an_unmapped_field_is_refused_not_read_as_no_data(seeded):
    svc, base = seeded["svc"], seeded["base"]
    q = expr(aggs={"lat": {"stats": {"field": "event.durationn"}}})
    with pytest.raises(ToolError, match="not in the mapping"):
        await svc.call("query", expr=q, **window(base))


async def test_terms_on_a_text_field_points_at_the_keyword_sub_field(seeded):
    svc, base = seeded["svc"], seeded["base"]
    with pytest.raises(ToolError, match="not aggregatable") as e:
        await svc.call(
            "query", expr=expr(aggs={"m": {"terms": {"field": "message"}}}), **window(base)
        )
    assert "message.keyword" in str(e.value).split("hint:", 1)[1]


async def test_a_too_small_terms_size_is_refused(seeded):
    svc, base = seeded["svc"], seeded["base"]
    q = expr(aggs={"s": {"terms": {"field": "service.name", "size": 1}}})
    with pytest.raises(ToolError, match="other terms"):
        await svc.call("query", expr=q, **window(base))


HIST_INDEX = "tn-hist-test"


def _seed_histogram_field(url: str, base: int) -> None:
    """One index with a `histogram`-typed field (pre-aggregated values/counts per document, a
    distinct concept from the query-defined `histogram` *aggregation* used elsewhere in this
    file): proves, against a real cluster, what Elasticsearch actually lets this adapter do with
    it (telemetry-nerd-sgb.10)."""
    httpx.delete(f"{url}/{HIST_INDEX}", timeout=30)
    mapping = {"mappings": {"properties": {
        "@timestamp": {"type": "date"},
        "latency": {"type": "histogram"},
    }}}  # fmt: skip
    httpx.put(f"{url}/{HIST_INDEX}", json=mapping, timeout=30).raise_for_status()
    docs = [
        {"@timestamp": base, "latency": {"values": [1, 5, 10, 20], "counts": [3, 7, 10, 2]}},
        {"@timestamp": base + 60_000, "latency": {"values": [1, 5, 10, 20], "counts": [1, 2, 3, 4]}},
    ]  # fmt: skip
    lines = "".join(
        json.dumps({"index": {"_index": HIST_INDEX}}) + "\n" + json.dumps(d) + "\n" for d in docs
    )
    r = httpx.post(f"{url}/_bulk?refresh=true", content=lines,
                   headers={"Content-Type": "application/x-ndjson"}, timeout=60)  # fmt: skip
    r.raise_for_status()
    assert not r.json()["errors"], r.json()


@pytest.fixture
async def hist_connected(es_url, tmp_path):
    # OpenSearch 2.17 has no `histogram` field type at all (mapper_parsing_exception on PUT
    # mapping: "No handler for type [histogram]"), verified against a real container; this
    # fixture is Elasticsearch-only, not parametrized over `cluster` like the rest of this file.
    base = base_ms()
    _seed_histogram_field(es_url, base)
    with daemon(tmp_path / "d") as tn:
        await tn.call("source_connect", name="hist", url=es_url, flavor="elasticsearch",
                      index_pattern=HIST_INDEX, time_field="@timestamp")  # fmt: skip
        yield tn, base


async def test_discover_reports_a_histogram_typed_field_as_a_histogram_metric(hist_connected):
    svc, _ = hist_connected
    out = await svc.call("source_learn", source="hist")
    assert out["metrics"] == 1
    assert (await svc.call("catalog_get", metric="latency", source="hist"))["metric"] == "latency"


async def test_sum_against_a_histogram_typed_field_is_weighted_by_its_stored_counts(hist_connected):
    svc, base = hist_connected
    # doc 1 weighted sum: 1*3 + 5*7 + 10*10 + 20*2 = 178; over a 60s step, 178/60 avg
    q = expr(aggs={"s": {"sum": {"field": "latency"}}})
    out = await svc.call(
        "query", expr=q, start=str(base), end=str(base + 60_000), step="1m", source="hist"
    )
    rows, _ = await rows_of(svc, out)
    assert rows and rows[0]["avg"] == pytest.approx(178 / 60)


async def test_stats_against_a_histogram_typed_field_is_refused_before_querying(hist_connected):
    svc, base = hist_connected
    q = expr(aggs={"s": {"stats": {"field": "latency"}}})
    with pytest.raises(ToolError, match="pre-aggregated histogram field") as e:
        await svc.call(
            "query", expr=q, start=str(base), end=str(base + 60_000), step="1m", source="hist"
        )
    assert "sum, percentiles, histogram or range" in str(e.value).split("hint:", 1)[1]
