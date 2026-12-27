"""The `gaps` corpus session (69ix.34, 69ix.47): success paths the other sessions reach only by
their refusal, on the fixture source's front doors (promfixture `frontdoors`, `esfixture`):

* Grafana and Kibana discovery (anonymous and token-authenticated), source_connect(grafana=,
  uid=) onto a Prometheus and an Elasticsearch datasource through Grafana's proxy;
* an Elasticsearch-flavour source connected directly: status, learn, scan, entities' refusal,
  the query forms (rate, terms, stats, percentiles) and query_distribution (histogram, range),
  a panel on one;
* split_outcome and /api/panels/{id}/split-outcome on a histogram with a `code` label;
* a name-template family (app_job_*_seconds): members, the user's confirm, Claude's refused
  override.

Self-contained (its own ids) and compute attached (show draws panels).
"""

from __future__ import annotations

from typing import Any

import orjson

from tests.blackbox.golden import FROZEN_NOW_MS, Session
from tests.golden import scenarios

NOW = FROZEN_NOW_MS
MIN = 60_000
P = "tn_golden"
#: the daemon environment variable holding the fixture Grafana's token (frontdoors.TOKEN)
GRAFANA_TOKEN_ENV = "GOLDEN_GRAFANA_TOKEN"
ENV = {GRAFANA_TOKEN_ENV: "golden-grafana-token"}
ES_RANGE = {"start": "now-1h", "end": "now-10m", "step": "1m"}


def _dataset(out: Any) -> str | None:
    return out.get("dataset") if isinstance(out, dict) else None


def _panel(out: Any) -> str | None:
    if isinstance(out, dict):
        p = out.get("panel")
        return p.get("id") if isinstance(p, dict) else p
    return None


def _es(expr: dict) -> str:
    return orjson.dumps(expr).decode()


async def run_gaps(s: Session) -> None:
    s.import_series(scenarios.outcome_histogram(f"{P}_out", NOW - 5 * MIN))
    s.import_series(scenarios.job_family(NOW - 5 * MIN))
    await discovery(s)
    await elasticsearch(s)
    await outcomes(s)
    await families(s)


async def discovery(s: Session) -> None:
    grafana, kibana = f"{s.source_url}/grafana", f"{s.source_url}/kibana"
    await s.tool("source_discover_grafana", {"url": grafana}, id="discover_grafana-anonymous")
    await s.tool(
        "source_discover_grafana",
        {"url": f"{grafana}/", "auth_env": GRAFANA_TOKEN_ENV},
        id="discover_grafana-token",
    )
    await s.tool(
        "source_discover_grafana",
        {"url": grafana, "auth_env": "GOLDEN_UNSET_TOKEN"},
        id="discover_grafana-unset-env",
    )
    await s.tool("source_discover_kibana", {"url": kibana}, id="discover_kibana")
    await s.tool(
        "source_connect", {"name": "graf", "grafana": grafana, "uid": "fixture"},
        id="source_connect-grafana-prometheus",
    )  # fmt: skip
    await s.tool("source_status", {"name": "graf"}, id="source_status-grafana-prometheus")
    await s.tool(
        "query",
        {"expr": "tn_demo_latency_seconds", "source": "graf", **ES_RANGE},
        id="query-grafana-prometheus",
    )
    await s.tool(
        "source_connect",
        {"name": "graflogs", "grafana": grafana, "uid": "es", "auth_env": GRAFANA_TOKEN_ENV},
        id="source_connect-grafana-es",
    )
    await s.tool("source_status", {"name": "graflogs"}, id="source_status-grafana-es")
    await s.tool(
        "query", {"expr": _es({}), "source": "graflogs", **ES_RANGE}, id="query-grafana-es-rate"
    )
    await s.tool("source_disconnect", {"name": "graf"}, id="source_disconnect-grafana")


async def elasticsearch(s: Session) -> None:
    es = f"{s.source_url}/es"
    logs = {
        "name": "logs",
        "url": es,
        "flavor": "elasticsearch",
        "index_pattern": "logs-*",
        "time_field": "@timestamp",
    }
    await s.tool("source_connect", logs, id="source_connect-es")
    await s.tool(
        "source_connect", {**logs, "name": "badtime", "time_field": "service"},
        id="source_connect-es-bad-time-field",
    )  # fmt: skip
    await s.tool(
        "source_connect", {**logs, "name": "noindex", "index_pattern": "metrics-*"},
        id="source_connect-es-no-index",
    )  # fmt: skip
    await s.tool(
        "source_connect", {**logs, "name": "os", "flavor": "opensearch"},
        id="source_connect-es-flavor-mismatch",
    )  # fmt: skip
    await s.tool("source_status", {"name": "logs"}, id="source_status-es")
    await s.tool("source_list", id="source_list-es")
    await s.tool("source_learn", {"source": "logs"}, id="source_learn-es")
    await s.tool("catalog_scan", {"source": "logs"}, id="catalog_scan-es")
    await s.tool(
        "catalog_scan", {"source": "logs", "metrics": ["duration_ms", "bytes"], "refresh": True},
        id="catalog_scan-es-metrics",
    )  # fmt: skip
    await s.tool("catalog_get", {"metric": "duration_ms", "source": "logs"}, id="catalog_get-es")
    await s.tool("catalog_search", {"query": "duration", "source": "logs"}, id="catalog_search-es")
    await s.tool("entities", {"source": "logs", "label": "service"}, id="entities-es")

    ds: dict[str, str] = {}

    async def q(key: str, expr: dict, **extra: Any) -> None:
        out = await s.tool(
            "query",
            {"expr": _es(expr), "source": "logs", **ES_RANGE, **extra},
            id=f"query-es-{key}",
        )
        if d := _dataset(out):
            ds[key] = d

    await q("rate", {})
    await q("rate-errors", {"query": {"term": {"status": 500}}})
    await q("terms", {"aggs": {"by_service": {"terms": {"field": "service", "size": 5}}}})
    await q("stats", {"aggs": {"lat": {"stats": {"field": "duration_ms"}}}})
    await q(
        "p99-by-service",
        {
            "aggs": {
                "by_service": {
                    "terms": {"field": "service", "size": 5},
                    "aggs": {"p99": {"percentiles": {"field": "duration_ms", "percents": [99]}}},
                }
            }
        },
    )
    await q("sum", {"aggs": {"b": {"sum": {"field": "bytes"}}}})
    await q("not-numeric", {"aggs": {"lat": {"stats": {"field": "service"}}}})
    await q("unmapped", {"aggs": {"lat": {"stats": {"field": "nope"}}}})
    await q(
        "histogram-refused",
        {"aggs": {"h": {"histogram": {"field": "duration_ms", "interval": 50}}}},
    )
    await q("bad-json", {"aggs": 1})
    if "stats" in ds:
        await s.tool(
            "show", {"dataset": ds["stats"], "question": "How slow are requests?"},
            id="show-es-stats",
        )  # fmt: skip
    if "p99-by-service" in ds:
        await s.tool(
            "show",
            {"dataset": ds["p99-by-service"], "question": "p99 by service?", "unit": "ms"},
            id="show-es-p99",
        )
    for key, agg in (
        ("histogram", {"histogram": {"field": "duration_ms", "interval": 50}}),
        ("range", {"range": {"field": "duration_ms", "ranges": [{"to": 100}, {"from": 100, "to": 300}, {"from": 300}]}}),
    ):  # fmt: skip
        out = await s.tool(
            "query_distribution",
            {"selector": _es({"aggs": {"lat": agg}}), "source": "logs", **ES_RANGE},
            id=f"query_distribution-es-{key}",
        )
        if (d := _dataset(out)) and key == "histogram":
            await s.tool("fraction_over", {"dataset": d, "x": 200}, id="fraction_over-es")
    await s.tool(
        "query_distribution",
        {
            "selector": _es(
                {"aggs": {"lat": {"histogram": {"field": "duration_ms", "interval": 100}}}}
            ),
            "by": ["service"],
            "source": "logs",
            **ES_RANGE,
        },
        id="query_distribution-es-by",
    )


async def outcomes(s: Session) -> None:
    sel = f"{P}_out_rpc_duration_seconds_bucket"
    dist = await s.tool(
        "query_distribution",
        {"selector": sel, "start": "now-1h", "end": "now-10m", "step": "5m"},
        id="query_distribution-outcome",
    )
    if d := _dataset(dist):
        await s.tool("split_outcome", {"dataset": d}, id="split_outcome-distribution")
    p90 = await s.tool(
        "query",
        {
            "expr": f"histogram_quantile(0.9, sum by (le) (rate({sel}[5m])))",
            "start": "now-1h",
            "end": "now-10m",
            "step": "1m",
        },
        id="query-outcome-p90",
    )
    if not (d := _dataset(p90)):
        return
    await s.tool("split_outcome", {"dataset": d}, id="split_outcome-quantile")
    shown = await s.tool("show", {"dataset": d, "question": "p90 latency?"}, id="show-outcome-p90")
    if panel := _panel(shown):
        await s.post(
            f"/api/panels/{panel}/split-outcome",
            "/api/panels/{id}/split-outcome",
            body={},
            id="api-panel-split-outcome",
        )
        await s.get("/api/workspace", id="api-workspace-after-split")


async def families(s: Session) -> None:
    template = "app_job_*_seconds"
    await s.tool("source_learn", {"source": "default"}, id="source_learn-families")
    await s.tool("catalog_family", {}, id="catalog_family-list")
    await s.tool("catalog_family", {"family": template}, id="catalog_family-one")
    await s.tool("catalog_search", {"query": "app_job"}, id="catalog_search-family")
    await s.get(
        "/api/catalog/default/families/app_job_%2A_seconds/members",
        "/api/catalog/{source}/families/{template}/members",
        id="api-catalog-family-members",
    )
    await s.get(
        "/api/catalog/default/app_job_etl_merge_seconds",
        "/api/catalog/{source}/{metric}",
        id="api-catalog-family-member",
    )
    await s.post(
        "/api/catalog/families",
        body={"source": "default", "template": template, "action": "confirm", "basis": "golden"},
        id="api-catalog-families-confirm",
    )
    await s.post(
        "/api/catalog/families",
        body={"source": "default", "template": template, "action": "merge"},
        id="api-catalog-families-bad-action",
    )
    await s.tool(
        "catalog_family",
        {"template": template, "action": "split", "basis": "golden: one job per name"},
        id="catalog_family-split-refused",
    )
    await s.tool("catalog_family", {"family": template}, id="catalog_family-confirmed")
    await s.post(
        "/api/catalog/families",
        body={"source": "default", "template": template, "action": "split"},
        id="api-catalog-families-split",
    )
    await s.tool("catalog_family", {}, id="catalog_family-list-after-split")
    await s.tool("source_learn", {"source": "default"}, id="source_learn-after-split")
    await s.tool("catalog_family", {}, id="catalog_family-list-relearned")
