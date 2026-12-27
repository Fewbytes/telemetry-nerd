"""Grafana and Kibana front doors for the golden corpus (69ix.34), mounted by promfixture under
`/grafana` and `/kibana` (the root stays a bare PromQL API, so discovery against it is refused).

Grafana (`/grafana`):

* GET /api/frontend/settings: what an anonymous browser loads (the datasources map);
* GET /api/datasources: the authoritative list; needs `Authorization: Bearer <TOKEN>`
  (401 otherwise);
* /api/datasources/proxy/uid/fixture/...: this server's own PromQL API (a Prometheus datasource);
* /api/datasources/proxy/uid/es/...: the fixture Elasticsearch (an elasticsearch datasource);
* a Loki datasource (listed, unsupported) and Grafana's uid-less `-- Mixed --` pseudo-entry.

Kibana (`/kibana`): GET /api/saved_objects/_find?type=index-pattern, with the fixture
Elasticsearch's `logs-*` pattern, a pattern without a time field and an entry without a title
(skipped by discovery).
"""

from __future__ import annotations

from starlette.applications import Starlette
from starlette.requests import Request
from starlette.responses import JSONResponse, Response
from starlette.routing import Mount, Route
from starlette.types import ASGIApp

from telemetry_nerd.devtools.promfixture.esfixture import TIME_FIELD

#: the bearer token /grafana/api/datasources accepts
TOKEN = "golden-grafana-token"

DATASOURCES = [
    {
        "uid": "fixture",
        "name": "Fixture",
        "type": "prometheus",
        "isDefault": True,
        "jsonData": {"prometheusType": "Prometheus", "httpMethod": "POST"},
    },
    {
        "uid": "es",
        "name": "Logs",
        "type": "elasticsearch",
        "isDefault": False,
        "jsonData": {"database": "logs-*", "timeField": TIME_FIELD},
    },
    {"uid": "loki", "name": "Loki", "type": "loki", "isDefault": False, "jsonData": {}},
]


def grafana_app(prom: ASGIApp, es: ASGIApp) -> Starlette:
    async def settings(request: Request) -> Response:
        ds = {d["name"]: {**d, "meta": {"id": d["type"]}} for d in DATASOURCES}
        ds["-- Mixed --"] = {"name": "-- Mixed --", "type": "datasource", "meta": {}}
        return JSONResponse({"datasources": ds, "buildInfo": {"version": "11.0.0"}})

    async def datasources(request: Request) -> Response:
        if request.headers.get("authorization") != f"Bearer {TOKEN}":
            return JSONResponse({"message": "Unauthorized"}, status_code=401)
        return JSONResponse([{**d, "id": i + 1} for i, d in enumerate(DATASOURCES)])

    return Starlette(
        routes=[
            Route("/api/frontend/settings", settings, methods=["GET"]),
            Route("/api/datasources", datasources, methods=["GET"]),
            Mount("/api/datasources/proxy/uid/fixture", app=prom),
            Mount("/api/datasources/proxy/uid/es", app=es),
        ]
    )


def kibana_app() -> Starlette:
    async def find(request: Request) -> Response:
        if request.query_params.get("type") != "index-pattern":
            return JSONResponse({"saved_objects": [], "total": 0})
        objects = [
            {
                "id": "logs",
                "type": "index-pattern",
                "attributes": {"title": "logs-*", "timeFieldName": TIME_FIELD},
            },
            {"id": "notime", "type": "index-pattern", "attributes": {"title": "lookup-*"}},
            {"id": "untitled", "type": "index-pattern", "attributes": {}},
        ]
        return JSONResponse(
            {"page": 1, "per_page": 1000, "total": len(objects), "saved_objects": objects}
        )

    return Starlette(routes=[Route("/api/saved_objects/_find", find, methods=["GET"])])
