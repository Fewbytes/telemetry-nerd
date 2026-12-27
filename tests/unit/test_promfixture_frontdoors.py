"""promfixture's Grafana/Kibana front doors and fixture Elasticsearch (69ix.34): the answers the
golden `gaps` session relies on."""

from __future__ import annotations

import orjson
from starlette.testclient import TestClient

from telemetry_nerd.devtools.promfixture import esfixture, frontdoors
from telemetry_nerd.devtools.promfixture.dataset import seed
from telemetry_nerd.devtools.promfixture.server import create_app
from telemetry_nerd.devtools.promfixture.store import Store

NOW = 1_767_571_200_000


def _client() -> TestClient:
    store = Store()
    seed(store, NOW, hours=1)
    return TestClient(create_app(store, clock=lambda: NOW))


def test_root_is_not_grafana_but_the_front_doors_are():
    c = _client()
    assert c.get("/api/frontend/settings").status_code == 404
    names = set(c.get("/grafana/api/frontend/settings").json()["datasources"])
    assert names == {"Fixture", "Logs", "Loki", "-- Mixed --"}
    assert c.get("/grafana/api/datasources").status_code == 401
    auth = {"Authorization": f"Bearer {frontdoors.TOKEN}"}
    assert [d["uid"] for d in c.get("/grafana/api/datasources", headers=auth).json()] == [
        "fixture",
        "es",
        "loki",
    ]
    proxied = c.get("/grafana/api/datasources/proxy/uid/fixture/api/v1/status/buildinfo")
    assert proxied.json()["data"]["application"] == "telemetry-nerd-fixture"
    found = c.get("/kibana/api/saved_objects/_find", params={"type": "index-pattern"}).json()
    assert [o["id"] for o in found["saved_objects"]] == ["logs", "notime", "untitled"]


def test_es_search_answers_the_daemons_aggregation_shape():
    c = _client()
    assert c.get("/es/").json()["version"]["number"] == "8.13.0"
    caps = c.get("/es/logs-*/_field_caps", params={"fields": "@timestamp"}).json()
    assert caps == {
        "indices": [esfixture.INDEX],
        "fields": {
            "@timestamp": {
                "date": {
                    "type": "date",
                    "metadata_field": False,
                    "searchable": True,
                    "aggregatable": True,
                }
            }
        },
    }
    assert c.get("/es/metrics-*/_field_caps").status_code == 404
    lo = NOW - 600_000
    body = {
        "size": 0,
        "query": {
            "bool": {
                "filter": [
                    {"match_all": {}},
                    {"range": {"@timestamp": {"gte": lo, "lt": NOW, "format": "epoch_millis"}}},
                ]
            }
        },
        "aggs": {
            "t": {
                "date_histogram": {
                    "field": "@timestamp",
                    "fixed_interval": "60000ms",
                    "offset": "+0ms",
                    "min_doc_count": 0,
                },
                "aggs": {"by": {"terms": {"field": "service"}}},
            }
        },
    }
    out = c.post("/es/logs-*/_search", content=orjson.dumps(body)).json()
    buckets = out["aggregations"]["t"]["buckets"]
    assert [b["key"] for b in buckets] == list(range(lo, NOW, 60_000))
    # one document per service every 15s
    assert all(b["doc_count"] == 8 for b in buckets)
    assert {t["key"]: t["doc_count"] for t in buckets[0]["by"]["buckets"]} == {
        "cart": 4,
        "checkout": 4,
    }
    nd = orjson.dumps({"index": "logs-*"}) + b"\n" + orjson.dumps(body) + b"\n"
    item = c.post("/grafana/api/datasources/proxy/uid/es/_msearch", content=nd).json()
    assert item["responses"][0]["aggregations"] == out["aggregations"]
    bad = c.post("/es/logs-*/_search", content=orjson.dumps({"query": {"fuzzy": {}}}))
    assert bad.status_code == 400
    assert bad.json()["error"]["type"] == "parsing_exception"


def test_es_documents_are_seeded():
    assert esfixture.documents(NOW) == esfixture.documents(NOW + 59_000)
    docs = esfixture.documents(NOW)
    assert len(docs) == 2 * 3 * 3600 // 15
    assert {d["status"] for d in docs} == {200, 500}
