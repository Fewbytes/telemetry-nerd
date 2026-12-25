"""Catalog tool scenario on the Python daemon: every call's text (orjson only) and the
resulting catalog.db, for tn-mcp/tests/catalog_parity.rs.

Regenerate from the repository root:
    uv run python rust/tn-catalog/tests/gen/scenario.py . rust/tn-mcp/tests/fixtures/catalog_scenario.json <scratch>/python_catalog.db
"""

import asyncio
import sys
from pathlib import Path

import orjson
from mcp import Client

sys.path.insert(0, str(Path(sys.argv[1]).resolve()))
from telemetry_nerd.mcp.server import build_mcp
from telemetry_nerd.model.discovery import Discovery, MetricInfo
from tests.unit.fakes import FakeSource, make_service

ROOT = Path(sys.argv[1]).resolve()
OUT = Path(sys.argv[2]).resolve()
FIX = ROOT / "tests" / "fixtures" / "packs"


def discovery():
    meta = {}
    for f in ("play_k8s_metadata.json", "play_otel_metadata.json"):
        meta |= orjson.loads((FIX / f).read_bytes())
    ms = [
        MetricInfo(n, e[0]["type"] or None, e[0]["help"] or None, e[0]["unit"] or None)
        for n, e in meta.items()
    ]
    hs = {n[: -len("_bucket")]: "classic" for n in meta if n.endswith("_bucket")}
    # a name-template family and a second one to split
    for dag in [f"dag{i}_task{i % 3}" for i in range(30)]:
        ms.append(MetricInfo(f"airflow_ti_finish_{dag}_removed", "gauge", None, None))
        ms.append(MetricInfo(f"batch_jobs_{dag}_queue_seconds", "gauge", "queue wait", "s"))
    ms += [
        MetricInfo("app_inflight", "gauge", "in-flight requests", None),
        MetricInfo("app_requests_total", "counter", "requests served", None),
        MetricInfo("up"),
    ]
    return Discovery(tuple(ms), ("job",), hs, None, 1.0, (), False)


CALLS = [
    ("catalog_search", {}),
    ("catalog_search", {"query": "cpu throttled"}),
    ("catalog_search", {"query": "memory", "limit": 5}),
    ("catalog_search", {"prefix": "container_", "limit": 7}),
    ("catalog_search", {"needs_review": True, "limit": 10}),
    ("catalog_search", {"query": "zebra unicorn"}),
    ("catalog_search", {"query": "latency", "source": "nope"}),
    ("catalog_get", {"metric": "container_cpu_usage_seconds_total"}),
    ("catalog_get", {"metric": "app_requests_total"}),
    ("catalog_get", {"metric": "nope"}),
    (
        "catalog_write",
        {
            "claims": [
                {
                    "metric": "app_requests_total",
                    "field": "unit",
                    "value": "count",
                    "confidence": 0.8,
                    "basis": "HELP says requests",
                },
                {
                    "metric": "app_inflight",
                    "field": "bounds",
                    "value": "≥0",
                    "confidence": 0.7,
                    "basis": "a count",
                },
                {
                    "metric": "app_inflight",
                    "field": "role",
                    "value": "saturation",
                    "confidence": 0.5,
                    "basis": "in-flight",
                },
                {
                    "metric": "app_inflight",
                    "field": "unit",
                    "value": "bananas",
                    "confidence": 0.5,
                    "basis": "x",
                },
                {
                    "metric": "app_inflight",
                    "field": "unit",
                    "value": "count",
                    "confidence": 1.0,
                    "basis": "x",
                },
                {"metric": "app_inflight", "field": "unit", "value": "count", "confidence": 0.5},
                {"metric": "ghost", "field": "unit", "value": "s", "confidence": 0.5, "basis": "x"},
                {
                    "metric": "container_cpu_usage_seconds_total",
                    "field": "type",
                    "value": "gauge",
                    "confidence": 0.9,
                    "basis": "wrong on purpose",
                },
                {
                    "metric": "app_inflight",
                    "field": "thresholds",
                    "value": [{"value": 100, "label": "limit", "tone": "bad"}],
                    "confidence": 0.6,
                    "basis": "SLO",
                },
                {
                    "metric": "app_inflight",
                    "field": "description",
                    "value": "Requests in flight.",
                    "confidence": 0.6,
                    "basis": "HELP",
                },
            ]
        },
    ),
    ("catalog_get", {"metric": "app_inflight"}),
    ("catalog_get", {"metric": "container_cpu_usage_seconds_total"}),
    (
        "catalog_propose",
        {
            "claims": [
                {
                    "metric": "app_inflight",
                    "field": "unit",
                    "value": "count",
                    "confidence": 0.8,
                    "basis": "HELP",
                },
                {
                    "metric": "app_inflight",
                    "field": "unit",
                    "value": "count",
                    "confidence": 0.8,
                    "basis": "again",
                },
                {
                    "metric": "app_inflight",
                    "field": "bounds",
                    "value": "≥0",
                    "confidence": 0.8,
                    "basis": "x",
                    "evidence": ["f99"],
                },
                {
                    "metric": "app_inflight",
                    "field": "bounds",
                    "value": "≥0",
                    "confidence": 0.8,
                    "basis": "x",
                    "evidence": ["zz"],
                },
                {"metric": "ghost", "field": "unit", "value": "s", "confidence": 0.5, "basis": "x"},
                {
                    "metric": "app_inflight",
                    "field": "unit",
                    "value": "bananas",
                    "confidence": 0.5,
                    "basis": "x",
                },
            ]
        },
    ),
    ("catalog_family", {}),
    ("catalog_family", {"family": "container_cpu"}),
    ("catalog_family", {"template": "airflow_ti_finish_*_removed"}),
    ("catalog_family", {"template": "nothing_here"}),
    ("catalog_family", {"template": "airflow_ti_finish_*_removed", "action": "confirm"}),
    (
        "catalog_family",
        {
            "template": "airflow_ti_finish_*_removed",
            "action": "confirm",
            "basis": "same metric per dag",
        },
    ),
    (
        "catalog_family",
        {"template": "batch_jobs_*_queue_seconds", "action": "split", "basis": "unrelated"},
    ),
    ("catalog_family", {"template": "container_cpu", "action": "confirm", "basis": "x"}),
    ("catalog_family", {"template": "airflow", "action": "confirm", "basis": "x"}),
    (
        "catalog_family",
        {"template": "airflow_ti_finish_*_removed", "action": "explode", "basis": "x"},
    ),
    ("catalog_family", {}),
    ("catalog_get", {"metric": "airflow_ti_finish_*_removed"}),
    ("catalog_get", {"metric": "airflow_ti_finish_dag0_task0_removed"}),
    (
        "catalog_relate",
        {
            "claims": [
                {
                    "subject": "container_cpu_cfs_throttled_periods_total",
                    "kind": "bounded_by",
                    "object": "container_cpu_cfs_periods_total",
                    "confidence": 0.8,
                    "basis": "throttled periods are periods",
                },
                {
                    "subject": "app_inflight",
                    "kind": "correlated",
                    "object": "app_requests_total",
                    "confidence": 0.8,
                    "basis": "x",
                },
                {
                    "subject": "app_inflight",
                    "kind": "correlated",
                    "object": "app_requests_total",
                    "confidence": 0.6,
                    "basis": "seen together",
                },
                {
                    "subject": "app_inflight",
                    "kind": "part_of",
                    "object": "ghost",
                    "confidence": 0.6,
                    "basis": "x",
                },
                {
                    "subject": "app_inflight",
                    "kind": "loves",
                    "object": "up",
                    "confidence": 0.6,
                    "basis": "x",
                },
                {
                    "subject": "app_inflight",
                    "kind": "bounded_by",
                    "object": "up",
                    "confidence": 0.6,
                },
            ]
        },
    ),
    ("catalog_relations", {}),
    ("catalog_relations", {"metric": "app_inflight"}),
    ("catalog_relations", {"kind": "bounded_by"}),
    ("catalog_relations", {"level": "galaxy"}),
    (
        "catalog_bind",
        {
            "kind": "littles_law",
            "key": "api",
            "roles": {
                "arrival_rate": "app_requests_total",
                "concurrency": "app_inflight",
                "latency": None,
            },
            "confidence": 0.7,
            "basis": "same service",
        },
    ),
    (
        "catalog_bind",
        {
            "kind": "littles_law",
            "key": "api",
            "roles": {
                "arrival_rate": "app_requests_total",
                "concurrency": "app_inflight",
                "latency": None,
            },
            "confidence": 0.7,
            "basis": "again",
        },
    ),
    (
        "catalog_bind",
        {
            "kind": "littles_law",
            "key": "api",
            "roles": {"arrival_rate": "ghost"},
            "confidence": 0.7,
            "basis": "x",
        },
    ),
    (
        "catalog_bind",
        {
            "kind": "RED",
            "key": "checkout",
            "roles": {"rate": "app_requests_total", "errors": None, "duration": None},
            "confidence": 0.6,
            "basis": "the app's own",
        },
    ),
    (
        "catalog_bind",
        {
            "kind": "RED",
            "key": " ",
            "roles": {"rate": None, "errors": None, "duration": None},
            "confidence": 0.6,
            "basis": "x",
        },
    ),
    ("catalog_bind", {"kind": "red", "key": " ", "roles": {}, "confidence": 0.7, "basis": "x"}),
    (
        "catalog_bind",
        {"kind": "littles_law", "key": "api", "roles": {}, "confidence": 0.95, "basis": "x"},
    ),
    ("catalog_relations", {}),
    ("catalog_get", {"metric": "app_inflight"}),
    (
        "catalog_relate",
        {
            "claims": [
                {
                    "subject": "app_inflight",
                    "kind": "correlated",
                    "object": "app_requests_total",
                    "confidence": 0.6,
                    "basis": "not really",
                    "retract": True,
                },
            ]
        },
    ),
    ("catalog_relations", {"include_retracted": True}),
    ("catalog_relations", {}),
    ("catalog_search", {"query": "requests"}),
]


F = "airflow_ti_finish_*_removed"
ROUTES = [
    ("GET", "/api/catalog?source=default", None),
    ("GET", "/api/catalog?source=default&q=cpu&limit=5", None),
    ("GET", "/api/catalog?source=default&sort=weakest&limit=10", None),
    ("GET", "/api/catalog?source=default&sort=conflicts&limit=10", None),
    ("GET", "/api/catalog?source=default&conflicts=1", None),
    ("GET", f"/api/catalog?source=default&members=1&family={F}&limit=7", None),
    ("GET", "/api/catalog?source=default&reviewed=no&limit=3&offset=2", None),
    ("GET", "/api/catalog?source=default&reviewed=yes&limit=3", None),
    ("GET", "/api/catalog?source=default&origin=claude", None),
    ("GET", "/api/catalog?source=default&max_confidence=0.6&limit=20", None),
    ("GET", "/api/catalog?source=default&prefix=container_&limit=200", None),
    ("GET", "/api/catalog?source=default&removed=true", None),
    ("GET", "/api/catalog?source=default&findings=yes", None),
    ("GET", "/api/catalog", None),
    ("GET", "/api/catalog?source=default&reviewed=maybe", None),
    ("GET", "/api/catalog?source=default&limit=abc", None),
    ("GET", "/api/catalog?source=default&max_confidence=high", None),
    ("GET", "/api/catalog?source=default&sort=zzz", None),
    ("GET", f"/api/catalog/default/families/{F}/members?limit=5&offset=3", None),
    ("GET", f"/api/catalog/default/families/{F}/members?offset=-4", None),
    ("GET", "/api/catalog/default/families/nope/members", None),
    ("GET", "/api/catalog/default/app_inflight", None),
    ("GET", f"/api/catalog/default/{F}", None),
    ("GET", "/api/catalog/default/airflow_ti_finish_dag0_task0_removed", None),
    ("GET", "/api/catalog/default/container_cpu_usage_seconds_total", None),
    ("GET", "/api/catalog/default/ghost", None),
    (
        "POST",
        "/api/catalog/claims",
        {"source": "default", "metric": "app_inflight", "field": "unit", "value": "count"},
    ),
    (
        "POST",
        "/api/catalog/claims",
        {"source": "default", "metric": "app_inflight", "field": "bounds", "value": "[0,100]"},
    ),
    (
        "POST",
        "/api/catalog/claims",
        {"source": "default", "metric": "ghost", "field": "unit", "value": "s"},
    ),
    (
        "POST",
        "/api/catalog/claims",
        {"source": "default", "metric": "app_inflight", "field": "unit"},
    ),
    (
        "POST",
        "/api/catalog/claims",
        {"source": "default", "metric": "app_inflight", "field": "unit", "value": "bananas"},
    ),
    (
        "POST",
        "/api/catalog/claims",
        {"source": "default", "metric": 3, "field": "unit", "value": "s"},
    ),
    (
        "POST",
        "/api/catalog/families",
        {"source": "default", "template": F, "action": "split", "basis": "not one metric"},
    ),
    ("POST", "/api/catalog/families", {"source": "default", "template": F, "action": "explode"}),
    (
        "POST",
        "/api/catalog/families",
        {"source": "default", "template": "nope", "action": "confirm"},
    ),
    ("GET", "/api/catalog/default/app_inflight", None),
    ("GET", "/api/catalog?source=default&limit=100", None),
    ("GET", "/api/catalog/default/airflow_ti_finish_dag0_task0_removed", None),
]


async def main():
    svc = make_service(
        Path(sys.argv[3]).resolve().parent, FakeSource(name="default", discovery=discovery())
    )
    mcp = build_mcp(svc, "http://x")
    out = []
    async with Client(mcp) as c:
        res = await c.call_tool("source_learn", {"source": "default"})
        learned = orjson.loads(res.content[0].text)
        for name, args in CALLS:
            r = await c.call_tool(name, args)
            out.append(
                {
                    "tool": name,
                    "args": args,
                    "is_error": bool(r.is_error),
                    "text": r.content[0].text,
                }
            )

    def all_events():
        return [
            {"type": e.type, "actor": e.actor, "object_id": e.object_id, "payload": e.payload}
            for e in svc.ws.log.since(0)
        ]

    events = all_events()
    target = Path(sys.argv[3]).resolve()
    target.unlink(missing_ok=True)
    svc.ws.catalog.connection.execute(f"VACUUM catalog INTO '{target}'")
    from starlette.testclient import TestClient

    from telemetry_nerd.api.app import create_app

    routes = []
    with TestClient(create_app(svc, allowed_hosts=["testserver"])) as client:
        for method, path, body in ROUTES:
            r = client.get(path) if method == "GET" else client.post(path, json=body)
            routes.append(
                {
                    "method": method,
                    "path": path,
                    "body": body,
                    "status": r.status_code,
                    "json": r.json(),
                }
            )
    route_events = all_events()
    import hashlib
    import sqlite3

    con = sqlite3.connect(target)
    tables = {}
    for (t,) in con.execute("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name"):
        n = len(con.execute(f"SELECT * FROM {t} LIMIT 1").description)
        rows = [
            list(r)
            for r in con.execute(
                f"SELECT * FROM {t} ORDER BY " + ", ".join(str(i + 1) for i in range(n))
            )
        ]
        keep = (
            rows
            if t != "catalog_claims"
            else [
                r
                for r in rows
                if r[1].startswith(("app_", "airflow_ti_finish_*", "container_cpu_"))
            ]
        )
        tables[t] = {
            "count": len(rows),
            "sha256": hashlib.sha256(orjson.dumps(rows)).hexdigest(),
            "rows": keep,
        }
    con.close()
    OUT.write_bytes(
        orjson.dumps(
            {
                "learned": learned,
                "calls": out,
                "events": events,
                "tables": tables,
                "routes": routes,
                "route_events": route_events,
            }
        )
    )


asyncio.run(main())
