"""The service on an Elasticsearch source: query / query_distribution dispatch (no PromQL)."""

import json

DAY = 86_400_000

QS = {"query_string": {"query": "service.name:checkout"}}
RATE = json.dumps({"query": QS})
STATS = json.dumps({"query": QS, "aggs": {"lat": {"stats": {"field": "event.duration"}}}})
P99 = json.dumps({"query": QS, "aggs": {"p": {"percentiles": {"field": "event.duration",
                                                             "percents": [99]}}}})  # fmt: skip
HIST = json.dumps({"query": QS, "aggs": {"lat": {"histogram": {"field": "event.duration",
                                                              "interval": 25}}}})  # fmt: skip


async def test_tool_descriptions_document_the_es_forms(wire):
    from mcp import Client

    async with Client(wire.target) as c:
        tools = {t.name: t for t in (await c.list_tools()).tools}
    q = tools["query"].description or ""
    assert "Elasticsearch" in q and "percentiles" in q and "value_count" in q
    d = tools["query_distribution"].description or ""
    assert "Elasticsearch" in d and "[lo, hi)" in d
    assert ">=" in (tools["fraction_over"].description or "")
