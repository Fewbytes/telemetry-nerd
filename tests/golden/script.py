"""The golden corpus script (69ix.22): one scripted agent + UI session over every MCP tool and
every HTTP / websocket route, against a fresh daemon on the fixture source.

Runs with a frozen "now" (golden.FROZEN_NOW_MS) so relative times ("now-2h") are fixed instants.
Steps are named (`id=`); a step's id is its corpus file name, so keep ids stable when editing and
re-record (`scripts/golden.py record`). Ids handed out by the daemon (d1, p3, h1, ...) are
counters: the script reads them from earlier results rather than spelling them, so inserting a
step shifts later ids in the corpus but never breaks the script.
"""

from __future__ import annotations

from typing import Any

import orjson

from telemetry_nerd.devtools.synthetic import exposition
from tests.blackbox.golden import FROZEN_NOW_MS, Session, missing
from tests.golden import scenarios
from tests.golden.code_tables import run_code_tables
from tests.golden.gaps_session import ENV as GAPS_ENV
from tests.golden.gaps_session import run_gaps
from tests.golden.tables_off import run_tables_off
from tests.golden.threads_session import run_threads_off

NOW = FROZEN_NOW_MS
MIN = 60_000
HOUR = 3_600_000
SCOPE = {
    "source": "default",
    "selector": "tn_demo_latency_seconds",
    "start": "now-3h",
    "end": "now-10m",
    "step": "1m",
    "aggregation": "avg",
}
P = "tn_golden"


def _get(obj: Any, *keys: str) -> Any:
    for k in keys:
        if not isinstance(obj, dict):
            return None
        obj = obj.get(k)
    return obj


def _panel(out: Any) -> str | None:
    if isinstance(out, dict):
        p = out.get("panel")
        if isinstance(p, dict):
            return p.get("id")
        return p
    return None


async def run(s: Session) -> None:
    s.import_series(scenarios.littles(f"{P}_littles", NOW - 5 * MIN))
    s.import_series(scenarios.red_use(f"{P}_svc", NOW - 5 * MIN))
    s.import_series(scenarios.seasonal(f"{P}_seasonal", NOW - 10 * MIN))
    s.import_series(scenarios.fleet(f"{P}_fleet", NOW - 305 * MIN))
    s.import_series(scenarios.periodic(f"{P}_periodic", NOW - 5 * MIN))
    s.import_series(scenarios.spc(f"{P}_spc", NOW - 5 * MIN))

    await health_and_sources(s)
    await catalog(s)
    datasets = await queries(s)
    panels = await shows(s, datasets)
    await analysis(s, datasets, panels)
    await panel_http(s, datasets, panels)
    await evidence(s, panels)
    await tables_and_code(s)
    await workspaces(s, panels)
    await channel_and_ws(s)
    await s.get("/api/events", params={"since": "0"}, id="events-final")
    # last: show_binding and binding_verdict fetch their roles concurrently, so which role's
    # dataset takes the lower id varies under load (tolerances.json: canonical_ids); nothing
    # after them reads those ids
    await bindings(s)


async def health_and_sources(s: Session) -> None:
    await s.get("/api/health", id="health")
    await s.tool("source_list", id="source_list")
    await s.tool("source_status", {"name": "default"}, id="source_status")
    await s.get("/api/sources", id="api-sources")
    await s.tool("public_sources", id="public_sources")
    await s.tool(
        "source_connect",
        {"name": "fixture2", "url": s.source_url, "flavor": "prometheus", "resolution": "15s"},
        id="source_connect",
    )
    await s.tool("source_status", {"name": "fixture2"}, id="source_status-fixture2")
    await s.tool("source_disconnect", {"name": "fixture2"}, id="source_disconnect")
    await s.tool("source_status", {"name": "nope"}, id="source_status-unknown")
    # discovery against a server that is not Grafana/Kibana: the refusal text is the contract
    await s.tool("source_discover_grafana", {"url": s.source_url}, id="source_discover_grafana")
    await s.tool("source_discover_kibana", {"url": s.source_url}, id="source_discover_kibana")


async def catalog(s: Session) -> None:
    await s.tool("source_learn", {"source": "default"}, id="source_learn")
    await s.tool(
        "catalog_scan", {"source": "default", "prefix": "tn_demo", "limit": 10}, id="catalog_scan"
    )
    await s.tool("catalog_search", {"query": "latency"}, id="catalog_search")
    await s.tool("catalog_search", {"prefix": f"{P}_svc", "limit": 5}, id="catalog_search-prefix")
    await s.tool("catalog_get", {"metric": "tn_demo_latency_seconds"}, id="catalog_get")
    await s.tool(
        "catalog_write",
        {
            "claims": [
                {
                    "metric": "tn_demo_latency_seconds",
                    "field": "unit",
                    "value": "seconds",
                    "confidence": 0.9,
                    "basis": "golden: name suffix",
                },
                {
                    "metric": f"{P}_svc_http_requests_total",
                    "field": "type",
                    "value": "counter",
                    "confidence": 0.9,
                    "basis": "golden fixture",
                },
                {
                    "metric": f"{P}_svc_disk_utilization_ratio",
                    "field": "bounds",
                    "value": "[0,1]",
                    "confidence": 0.9,
                    "basis": "golden fixture",
                },
            ]
        },
        id="catalog_write",
    )
    await s.tool(
        "catalog_propose",
        {
            "claims": [
                {
                    "metric": "tn_demo_holes_seconds",
                    "field": "bounds",
                    "value": "[0,1]",
                    "confidence": 0.7,
                    "basis": "golden: a bounded latency",
                }
            ]
        },
        id="catalog_propose",
    )
    await s.tool(
        "catalog_relate",
        {
            "claims": [
                {
                    "subject": f"{P}_svc_disk_queue_depth",
                    "kind": "bounded_by",
                    "object": f"{P}_svc_disk_queue_limit",
                    "confidence": 0.8,
                    "basis": "golden fixture",
                }
            ]
        },
        id="catalog_relate",
    )
    await s.tool("catalog_relations", {"source": "default"}, id="catalog_relations")
    await s.tool("catalog_family", {}, id="catalog_family-list")
    await s.tool(
        "catalog_context",
        {
            "files": [
                {
                    "path": "alerts.yaml",
                    "text": (
                        "groups:\n- name: demo\n  rules:\n  - alert: HighLatency\n"
                        "    expr: tn_demo_latency_seconds > 0.5\n    for: 5m\n"
                    ),
                }
            ],
            "dry_run": True,
        },
        id="catalog_context",
    )
    await s.tool("entities", {"kind": "instance", "limit": 10}, id="entities")
    await s.tool("entities", {}, id="entities-default")
    await s.get("/api/catalog", params={"source": "default"}, id="api-catalog")
    await s.get("/api/catalog", id="api-catalog-no-source")
    await s.get(
        "/api/catalog/default/tn_demo_latency_seconds",
        "/api/catalog/{source}/{metric}",
        id="api-catalog-metric",
    )
    await s.get(
        "/api/catalog/default/families/x/members",
        "/api/catalog/{source}/families/{template}/members",
        id="api-catalog-family-members",
    )
    await s.post(
        "/api/catalog/claims",
        body={
            "source": "default",
            "metric": "tn_demo_requests_total",
            "field": "type",
            "value": "counter",
        },
        id="api-catalog-claim",
    )
    await s.post(
        "/api/catalog/families",
        body={"source": "default", "template": "x", "action": "confirm", "basis": "golden"},
        id="api-catalog-families",
    )


async def queries(s: Session) -> dict[str, str]:
    ds: dict[str, str] = {}

    async def q(key: str, args: dict, **kw) -> None:
        out = await s.tool("query", args, id=f"query-{key}", **kw)
        if isinstance(out, dict) and out.get("dataset"):
            ds[key] = out["dataset"]

    await q("latency", {"expr": "tn_demo_latency_seconds", "start": "now-2h", "end": "now-1h"})
    await q(
        "rate",
        {
            "expr": "rate(tn_demo_requests_total[5m])",
            "start": "now-3h",
            "end": "now-10m",
            "step": "1m",
            "question": "request rate",
        },
    )
    await q("holes", {"expr": "tn_demo_holes_seconds", "start": "now-6h", "end": "now"})
    await q(
        "p90",
        {
            "expr": "histogram_quantile(0.9, sum by (le) "
            "(rate(tn_demo_request_duration_seconds_bucket[5m])))",
            "start": "now-3h",
            "end": "now-10m",
            "step": "1m",
        },
    )
    await q(
        "periodic", {"expr": f"{P}_periodic", "start": "now-725m", "end": "now-5m", "step": "1m"}
    )
    await q("spc", {"expr": f"{P}_spc", "start": "now-244m", "end": "now-5m", "step": "1m"})
    await q(
        "seasonal", {"expr": f"{P}_seasonal", "start": "now-1d", "end": "now-10m", "step": "5m"}
    )
    await q(
        "queue",
        {"expr": f"{P}_svc_disk_queue_depth", "start": "now-3h", "end": "now-5m", "step": "1m"},
    )
    await q("fleet", {"expr": f"{P}_fleet", "start": "now-305m", "end": "now-6m", "step": "1m"})
    await q("up", {"expr": "up", "start": "now-1h", "end": "now"})
    await s.tool("query", {"expr": "up", "source": "nope"}, id="query-unknown-source")
    await s.tool("query", {"expr": "sum(", "start": "now-1h"}, id="query-bad-promql")
    await s.post(
        "/api/query",
        body={"expr": "tn_demo_latency_seconds", "start": "now-1h", "end": "now-30m"},
        id="api-query",
    )

    out = await s.tool(
        "query_distribution",
        {
            "selector": "tn_demo_request_duration_seconds_bucket",
            "start": "now-2h",
            "end": "now-10m",
            "step": "5m",
        },
        id="query_distribution",
    )
    if isinstance(out, dict) and out.get("dataset"):
        ds["dist"] = out["dataset"]
    out = await s.tool(
        "query_distribution",
        {
            "selector": "tn_demo_request_duration_seconds_bucket",
            "by": ["instance"],
            "start": "now-2h",
            "end": "now-10m",
            "step": "5m",
        },
        id="query_distribution-by",
    )
    if isinstance(out, dict) and out.get("dataset"):
        ds["dist_by"] = out["dataset"]
    await s.post(
        "/api/query-distribution",
        body={
            "selector": "tn_demo_request_duration_seconds_bucket",
            "start": "now-1h",
            "end": "now-10m",
            "step": "5m",
        },
        id="api-query-distribution",
    )
    if "dist" in ds:
        await s.tool("fraction_over", {"dataset": ds["dist"], "x": 0.1}, id="fraction_over")
        await s.tool(
            "fraction_over",
            {"dataset": ds["dist_by"], "x": 0.25, "by_series": True},
            id="fraction_over-by",
        )
    await s.tool(
        "split_outcome", {"dataset": ds.get("rate", missing("d"))}, id="split_outcome-refused"
    )
    out = await s.tool(
        "split_outcome", {"dataset": ds.get("p90", missing("d"))}, id="split_outcome"
    )
    return ds


async def shows(s: Session, ds: dict[str, str]) -> dict[str, str]:
    panels: dict[str, str] = {}

    async def show(key: str, args: dict) -> None:
        out = await s.tool("show", args, id=f"show-{key}")
        if (p := _panel(out)) is not None:
            panels[key] = p

    lat = ds.get("latency", missing("d"))
    s.raw["latency_dataset"] = lat
    await show("line", {"dataset": lat, "question": "Is latency stable?"})
    await show("line-unit", {"dataset": ds.get("up", lat), "question": "Up?", "unit": "boolean"})
    await show("raw", {"dataset": lat, "question": "Raw samples?", "raw": True})
    await show(
        "bounds",
        {"dataset": ds.get("holes", lat), "question": "Holes?", "bounds_lo": 0, "bounds_hi": 1},
    )
    await show("normal", {"dataset": lat, "question": "Within normal?", "compute": ["normal"]})
    await show("rate", {"dataset": ds.get("rate", lat), "question": "Request rate?"})
    await show("empty-question", {"dataset": lat, "question": ""})
    dist = ds.get("dist", lat)
    for mark in ("heatmap", "percentiles"):
        await show(
            mark, {"dataset": dist, "question": f"Latency distribution ({mark})?", "mark": mark}
        )
    one = [{"start": "now-2h", "end": "now-10m"}]
    two = [{"start": "now-2h", "end": "now-1h"}, {"start": "now-1h", "end": "now-10m"}]
    for mark in ("histogram", "ecdf", "quantile_curve", "ccdf"):
        await show(
            mark,
            {
                "dataset": ds.get("dist_by", dist),
                "question": f"Shape ({mark})?",
                "mark": mark,
                "windows": one,
            },
        )
    await show(
        "qq",
        {
            "dataset": dist,
            "question": "Same distribution before and after?",
            "mark": "qq",
            "windows": two,
        },
    )
    await show("histogram-no-windows", {"dataset": dist, "question": "Shape?", "mark": "histogram"})
    await show(
        "percentiles-q",
        {"dataset": dist, "question": "p50/p99?", "mark": "percentiles", "quantiles": [0.5, 0.99]},
    )
    await show(
        "histogram-windows",
        {"dataset": dist, "question": "Before vs after?", "mark": "histogram", "windows": two},
    )
    per = ds.get("periodic", lat)
    await show("spectrum", {"dataset": per, "question": "Periods?", "mark": "spectrum"})
    await show(
        "spectrogram", {"dataset": per, "question": "Periods over time?", "mark": "spectrogram"}
    )
    await show("spc", {"dataset": ds.get("spc", lat), "question": "In control?", "mark": "spc"})
    await show(
        "seasonal-before-compare",
        {"dataset": ds.get("seasonal", lat), "question": "Like other days?", "mark": "seasonal"},
    )
    await show("queue", {"dataset": ds.get("queue", lat), "question": "Disk queue near limit?"})
    await show("p90", {"dataset": ds.get("p90", lat), "question": "p90 latency?"})
    await show(
        "fleet", {"dataset": ds.get("fleet", lat), "question": "Which pod is off?", "mark": "fleet"}
    )
    await show("bar", {"dataset": lat, "question": "Mean by instance?", "mark": "bar"})
    await s.post("/api/show", body={"dataset": lat, "question": "Via HTTP?"}, id="api-show")
    return panels


async def analysis(s: Session, ds: dict[str, str], panels: dict[str, str]) -> None:
    lat = ds.get("latency", missing("d"))
    await s.tool("analyze", {"dataset": ds.get("spc", lat)}, id="analyze-spc")
    await s.tool("analyze", {"dataset": lat, "baseline": "previous"}, id="analyze-latency")
    await s.tool("spectrum", {"dataset": ds.get("periodic", lat), "top": 3}, id="spectrum")
    out = await s.tool(
        "filter",
        {
            "dataset": ds.get("periodic", lat),
            "kind": "lowpass",
            "period": "30m",
            "reason": "the hourly trend",
        },
        id="filter",
    )
    if isinstance(out, dict) and out.get("dataset"):
        out = await s.tool(
            "show", {"dataset": out["dataset"], "question": "Filtered trend?"}, id="show-filtered"
        )
        if (p := _panel(out)) is not None:
            panels["filtered"] = p
    await s.tool(
        "compare_seasonal",
        {"dataset": ds.get("seasonal", lat), "cycles": ["1d"]},
        id="compare_seasonal",
    )
    out = await s.tool(
        "show",
        {"dataset": ds.get("seasonal", lat), "question": "Like other days?", "mark": "seasonal"},
        id="show-seasonal",
    )
    if (p := _panel(out)) is not None:
        panels["seasonal"] = p
    await s.post(
        "/api/compare-seasonal",
        body={"dataset": ds.get("seasonal", lat)},
        id="api-compare-seasonal",
    )
    await s.tool("fleet", {"dataset": ds.get("fleet", lat)}, id="fleet")
    lit = await s.tool(
        "check_littles_law",
        {
            "arrival_rate": f"{P}_littles_arrivals_total",
            "latency": f"{P}_littles_latency_seconds",
            "concurrency": f"{P}_littles_concurrency",
            "start": "now-65m",
            "end": "now-5m",
            "window": "2m",
            "detail": True,
        },
        id="check_littles_law",
    )
    conc = _get(lit, "datasets", "concurrency")
    if conc:
        out = await s.tool(
            "show",
            {"dataset": conc, "question": "L = lambda W?", "mark": "littles"},
            id="show-littles",
        )
        if (p := _panel(out)) is not None:
            panels["littles"] = p
    await s.tool("operating_profile", {"expr": "tn_demo_latency_seconds"}, id="operating_profile")
    line = panels.get("line", missing("p"))
    await s.tool("set_overlays", {"panel": line, "normal": True, "limit": True}, id="set_overlays")
    await s.tool(
        "show_marginal",
        {"panel": line, "reference": "previous", "reason": "compare with the hour before"},
        id="show_marginal",
    )
    await s.tool(
        "suggest_y_view",
        {
            "panel": line,
            "mode": "data",
            "label": "fit the wiggles",
            "reason": "the normal range flattens the series",
        },
        id="suggest_y_view",
    )
    await s.tool("reframe", {"panel": panels.get("queue", line), "index": 0}, id="reframe")
    await s.tool("reframe", {"panel": line, "index": 5}, id="reframe-out-of-range")
    await s.tool(
        "annotate", {"kind": "event", "at": "now-90m", "label": "deploy"}, id="annotate-event"
    )
    await s.tool(
        "annotate",
        {
            "kind": "region",
            "panel": line,
            "at": "now-100m",
            "until": "now-95m",
            "label": "incident",
        },
        id="annotate-range",
    )
    await s.tool("annotate", {"kind": "event"}, id="annotate-invalid")


async def panel_http(s: Session, ds: dict[str, str], panels: dict[str, str]) -> None:
    """GET /api/panels/{id}/data for every panel the script drew (every kind), then the panel
    controls the UI posts."""
    await s.get("/api/panels", id="api-panels")
    for key, pid in sorted(panels.items()):
        await s.get(f"/api/panels/{pid}/data", "/api/panels/{id}/data", id=f"panel-data-{key}")
    line = panels.get("line", missing("p"))
    await s.get(
        f"/api/panels/{line}/data",
        "/api/panels/{id}/data",
        params={"width": "50"},
        id="panel-data-line-w50",
    )
    await s.get(f"/api/panels/{line}/card", "/api/panels/{id}/card", id="panel-card")
    await s.get(
        f"/api/panels/{missing('p')}/data", "/api/panels/{id}/data", id="panel-data-missing"
    )
    r = "/api/panels/{id}/"
    await s.post(
        f"/api/panels/{line}/y-view", r + "y-view", body={"mode": "data"}, id="api-panel-y-view"
    )
    await s.post(
        f"/api/panels/{line}/y-context",
        r + "y-context",
        body={"lines": []},
        id="api-panel-y-context",
    )
    await s.post(
        f"/api/panels/{line}/overlays",
        r + "overlays",
        body={"normal": False},
        id="api-panel-overlays",
    )
    await s.post(
        f"/api/panels/{line}/marginal",
        r + "marginal",
        body={"reference": "previous"},
        id="api-panel-marginal",
    )
    await s.post(
        f"/api/panels/{panels.get('filtered', line)}/data-view",
        r + "data-view",
        body={"view": "raw"},
        id="api-panel-data-view",
    )
    await s.post(
        f"/api/panels/{line}/point-size",
        r + "point-size",
        body={"size": "L"},
        id="api-panel-point-size",
    )
    await s.post(
        f"/api/panels/{line}/preview",
        r + "preview",
        body={"start": "now-90m", "end": "now-60m"},
        id="api-panel-preview",
    )
    await s.post(
        f"/api/panels/{line}/rescope",
        r + "rescope",
        body={"start": "now-90m", "end": "now-60m"},
        id="api-panel-rescope",
    )
    await s.post(
        f"/api/panels/{panels.get('queue', line)}/reframe",
        r + "reframe",
        body={"index": 0},
        id="api-panel-reframe",
    )
    await s.post(
        f"/api/panels/{panels.get('heatmap', line)}/distribution",
        r + "distribution",
        body={"start_ms": NOW - 2 * HOUR, "end_ms": NOW - HOUR},
        id="api-panel-distribution",
    )
    await s.post(
        f"/api/panels/{panels.get('p90', line)}/split-outcome",
        r + "split-outcome",
        body={},
        id="api-panel-split-outcome",
    )
    await s.get("/api/workspace/default-range", id="api-default-range")
    await s.post(
        "/api/workspace/default-range", body={"default_range": "now-3h"}, id="api-default-range-set"
    )
    await s.post(
        "/api/focus", body={"start_ms": NOW - 2 * HOUR, "end_ms": NOW - HOUR}, id="api-focus"
    )
    await s.post(
        "/api/render-report",
        body={"render_ms": 12, "points": 400, "width_px": 800, "panel": line},
        id="api-render-report",
    )
    await s.post(
        "/api/render-report",
        body={"render_ms": 900, "points": 400, "width_px": 800, "panel": line},
        id="api-render-report-over-budget",
    )


async def evidence(s: Session, panels: dict[str, str]) -> None:
    line = panels.get("line", missing("p"))
    h = await s.tool(
        "hypothesis_create", {"statement": "the cache was cold"}, id="hypothesis_create"
    )
    hid = _get(h, "hypothesis") or missing("h")
    h2 = await s.tool(
        "hypothesis_create",
        {"statement": "a deploy regressed instance c", "scope": SCOPE},
        id="hypothesis_create-scoped",
    )
    await s.tool(
        "hypothesis_create",
        {"statement": "partial scope", "scope": {"source": "default"}},
        id="hypothesis_create-partial-scope",
    )
    hid2 = _get(h2, "hypothesis") or missing("h")
    f = await s.tool(
        "finding_create",
        {
            "claim": "instance c spikes to 1.5s for five minutes",
            "scope": SCOPE,
            "evidence": [{"kind": "panel", "panel": line}],
            "hypothesis": hid2,
            "stance": "for",
        },
        id="finding_create",
    )
    fid = _get(f, "finding") or missing("f")
    await s.tool(
        "finding_create",
        {
            "claim": "the spike is a statistic",
            "scope": SCOPE,
            "evidence": [
                {
                    "kind": "statistic",
                    "dataset": s.raw.get("latency_dataset", missing("d")),
                    "name": "peak_ratio",
                    "value": 0.42,
                    "interval": [0.4, 0.45],
                    "method": "bootstrap",
                }
            ],
        },
        id="finding_create-statistic",
    )
    await s.tool(
        "finding_create",
        {"claim": "no evidence", "evidence": [], "scope": SCOPE},
        id="finding_create-invalid",
    )
    await s.tool(
        "hypothesis_update",
        {"hypothesis": hid, "status": "refuted"},
        id="hypothesis_update-no-finding",
    )
    await s.tool(
        "hypothesis_update",
        {
            "hypothesis": hid2,
            "status": "supported",
            "note": "the finding stands",
            "alternatives_considered": f"{hid}, the cold cache: hit ratio unchanged",
        },
        id="hypothesis_update",
    )
    await s.tool(
        "hypothesis_update",
        {"hypothesis": hid, "hidden": True, "hidden_reason": "duplicate"},
        id="hypothesis_update-hide",
    )
    await s.tool("graph_link", {"from": fid, "to": hid2, "relation": "supports"}, id="graph_link")
    await s.tool("graph_show", id="graph_show")
    await s.tool(
        "gap_create", {"missing_signal": "queue depth", "needed_for": "saturation"}, id="gap_create"
    )
    les = await s.tool(
        "lesson_propose",
        {
            "text": "check up{job} before reading node-exporter gauges",
            "scope": {"source": "default", "service": "node-exporter"},
            "evidence": [fid, line],
        },
        id="lesson_propose",
    )
    lid = _get(les, "lesson") or "l1"
    les2 = await s.tool(
        "lesson_propose",
        {
            "text": "node-exporter never restarts",
            "scope": {"source": "default", "service": "node-exporter"},
            "evidence": [fid],
        },
        id="lesson_propose-2",
    )
    await s.tool(
        "lessons_for", {"source": "default", "services": ["node-exporter"]}, id="lessons_for"
    )
    await s.tool("proposals_list", id="proposals_list")
    await s.get("/api/proposals", id="api-proposals")
    await s.get("/api/proposals/summary", id="api-proposals-summary")
    await s.post(
        f"/api/proposals/{lid}/decide",
        "/api/proposals/{id}/decide",
        body={"decision": "approve"},
        id="api-proposal-decide",
    )
    await s.tool(
        "lesson_refute",
        {"lesson": lid, "evidence": [fid], "reason": "it restarted"},
        id="lesson_refute",
    )
    lid2 = _get(les2, "lesson") or "l2"
    await s.post(
        f"/api/lessons/{lid2}/refute",
        "/api/lessons/{id}/refute",
        body={"evidence": [fid], "reason": "seen restarting"},
        id="api-lesson-refute-proposed",
    )
    await s.post(
        f"/api/proposals/{lid2}/decide",
        "/api/proposals/{id}/decide",
        body={"decision": "approve"},
        id="api-proposal-decide-2",
    )
    await s.post(
        f"/api/lessons/{lid2}/refute",
        "/api/lessons/{id}/refute",
        body={"evidence": [fid], "reason": "seen restarting"},
        id="api-lesson-refute",
    )
    ann = await s.post(
        "/api/annotations",
        body={"kind": "event", "t_start_ms": NOW - 30 * MIN, "label": "user note"},
        id="api-annotation-create",
    )
    aid = _get(ann, "annotation", "id") or _get(ann, "id") or missing("a")
    await s.post(
        f"/api/annotations/{aid}/delete",
        "/api/annotations/{id}/delete",
        body={},
        id="api-annotation-delete",
    )
    await s.post(
        f"/api/hypotheses/{hid2}/status",
        "/api/hypotheses/{id}/status",
        body={"status": "inconclusive", "note": "user doubts it"},
        id="api-hypothesis-status",
    )
    await s.post(
        f"/api/hypotheses/{hid}/hidden",
        "/api/hypotheses/{id}/hidden",
        body={"hidden": False},
        id="api-hypothesis-hidden",
    )
    await s.post(
        f"/api/findings/{fid}/verdict",
        "/api/findings/{id}/verdict",
        body={"verdict": "accepted"},
        id="api-finding-verdict",
    )
    hl = await s.tool(
        "highlight", {"object": line, "note": "look here", "seconds": 30}, id="highlight"
    )
    await s.tool("unhighlight", {"object": line}, id="unhighlight")
    hl = await s.post(
        "/api/highlights", body={"object": line, "note": "user mark"}, id="api-highlight-create"
    )
    hlid = _get(hl, "highlight", "id") or _get(hl, "id") or line
    await s.post(
        f"/api/highlights/{hlid}/clear",
        "/api/highlights/{id}/clear",
        body={},
        id="api-highlight-clear",
    )


async def tables_and_code(s: Session) -> None:
    out = await s.tool(
        "plot_data",
        {
            "question": "Queue length by hour?",
            "kind": "line",
            "unit": "requests",
            "series": [
                {
                    "label": "q",
                    "ts": [NOW - 3 * HOUR, NOW - 2 * HOUR, NOW - HOUR],
                    "values": [3, 5, 4],
                }
            ],
        },
        id="plot_data-line",
    )
    await s.tool(
        "plot_data",
        {
            "question": "Requests by region?",
            "kind": "bar",
            "data": [120, 340, 80],
            "labels": ["eu", "us", "ap"],
        },
        id="plot_data-bar",
    )
    await s.tool(
        "plot_data",
        {
            "question": "Two lines on a shared table?",
            "kind": "line",
            "data": {"ts": [NOW - 2 * HOUR, NOW - HOUR, NOW], "a": [1, 2, None], "b": [2, 1, 3]},
        },
        id="plot_data-table",
    )
    await s.tool(
        "plot_data",
        {
            "question": "Correlation matrix?",
            "kind": "heatmap",
            "data": [[1, 0.2], [0.2, 1]],
            "labels": ["x", "y"],
            "columns": ["x", "y"],
        },
        id="plot_data-heatmap",
    )
    chart = await s.tool(
        "plot_data",
        {
            "question": "Cats?",
            "kind": "line",
            "target": "charts",
            "series": [{"label": "cats", "ts": [NOW - 2 * HOUR, NOW - HOUR], "values": [1, 2]}],
        },
        id="plot_data-charts",
    )
    s.raw["charts_panel"] = _panel(chart)
    await s.tool(
        "plot_data",
        {
            "question": "Latency sample?",
            "kind": "histogram",
            "unit": "seconds",
            "data": [0.1, 0.12, 0.2, 0.25, 0.3, 0.31, 0.5, 0.8, 1.2, 0.15],
        },
        id="plot_data-histogram",
    )
    await s.tool("plot_data", {"question": "bad", "kind": "nope"}, id="plot_data-invalid")
    await s.tool(
        "plot_csv",
        {
            "question": "CPU over time?",
            "unit": "percent",
            "csv": f"ts,cpu\n{NOW - 180_000},10\n{NOW - 120_000},20\n{NOW - 60_000},15\n",
        },
        id="plot_csv",
    )
    t = await s.tool(
        "table_import",
        {
            "name": "deploys",
            "csv": "time,service,version\n2026-01-04T21:00:00Z,api,1.2\n"
            "2026-01-04T22:30:00Z,api,1.3\n",
            "time_column": "time",
            "description": "deploy log",
        },
        id="table_import",
    )
    await s.tool("table_import", {"name": "empty"}, id="table_import-invalid")
    del out, t
    run = await s.tool("run_code", {"code": "print(1 + 1)"}, id="run_code")
    node = _get(run, "code_node") or _get(run, "node") or missing("c")
    await s.tool("code_get", {"code_node": node, "part": "stdout"}, id="code_get")
    await s.tool("rerun_code", {"code_node": node}, id="rerun_code")
    await s.tool(
        "run_code", {"code": "def f():\n    return {}['missing']\nf()"}, id="run_code-failed"
    )
    await s.get("/api/code", id="api-code")
    await s.get(f"/api/code/{node}", "/api/code/{id}", id="api-code-get")
    await s.post(f"/api/code/{node}/rerun", "/api/code/{id}/rerun", body={}, id="api-code-rerun")


async def bindings(s: Session) -> None:
    svc = f"{P}_svc"
    await s.tool("source_learn", {"source": "default"}, id="source_learn-2")
    await s.tool(
        "catalog_bind",
        {
            "kind": "RED",
            "key": f"{svc}:checkout",
            "confidence": 0.8,
            "basis": "golden fixture",
            "join_on": ["service"],
            "roles": {
                "rate": f"{svc}_http_requests_total",
                "errors": f"{svc}_http_requests_total",
                "duration": f"{svc}_http_request_duration_seconds",
            },
        },
        id="catalog_bind-red",
    )
    await s.tool(
        "catalog_bind",
        {
            "kind": "USE",
            "key": f"{svc}:disk",
            "confidence": 0.8,
            "basis": "golden fixture",
            "join_on": ["instance"],
            "roles": {
                "utilization": f"{svc}_disk_utilization_ratio",
                "saturation": f"{svc}_disk_queue_depth",
                "errors": None,
            },
        },
        id="catalog_bind-use",
    )
    sug = await s.tool("binding_suggest", {}, id="binding_suggest")
    first = None
    if isinstance(sug, dict):
        items = sug.get("suggestions") or []
        if items and isinstance(items[0], dict):
            first = items[0].get("id")
    await s.tool(
        "binding_accept", {"id": first or "s1", "basis": "golden: accepted"}, id="binding_accept"
    )
    red = await s.tool(
        "show_binding",
        {"kind": "RED", "key": f"{svc}:checkout", "range": "3h", "error_matcher": 'code=~"5.."'},
        id="show_binding-red",
    )
    await s.tool(
        "show_binding", {"kind": "USE", "key": f"{svc}:disk", "range": "3h"}, id="show_binding-use"
    )
    await s.tool(
        "binding_verdict",
        {"kind": "RED", "key": f"{svc}:checkout", "range": "3h", "error_matcher": 'code=~"5.."'},
        id="binding_verdict",
    )
    group = _get(red, "group")
    if group:
        await s.post(
            f"/api/groups/{group}/reframe",
            "/api/groups/{id}/reframe",
            body={"start_ms": NOW - 2 * HOUR, "end_ms": NOW - 10 * MIN},
            id="api-group-reframe",
        )
        await s.tool("group_close", {"group": group}, id="group_close")
        await s.tool("group_reopen", {"group": group}, id="group_reopen")
        await s.post(
            f"/api/groups/{group}/close", "/api/groups/{id}/close", body={}, id="api-group-close"
        )
        await s.post(
            f"/api/groups/{group}/reopen", "/api/groups/{id}/reopen", body={}, id="api-group-reopen"
        )
    await s.tool("catalog_family", {"family": "tn_demo"}, id="catalog_family")
    await s.tool(
        "catalog_family",
        {"template": "nope_*_x", "action": "confirm"},
        id="catalog_family-no-basis",
    )


async def workspaces(s: Session, panels: dict[str, str]) -> None:
    line = panels.get("line", missing("p"))
    await s.tool("workspace_get", id="workspace_get")
    await s.tool("workspace_activity", {"since": 0}, id="workspace_activity")
    await s.get("/api/workspace", id="api-workspace")
    await s.tool("workspace_promote", {"panel": line}, id="workspace_promote-not-charts")
    await s.post(
        f"/api/panels/{line}/promote",
        "/api/panels/{id}/promote",
        body={},
        id="api-panel-promote-not-charts",
    )
    other = panels.get("raw", line)
    await s.tool("panel_close", {"panel": other}, id="panel_close")
    await s.tool("panel_reopen", {"panel": other}, id="panel_reopen")
    await s.post(
        f"/api/panels/{other}/close", "/api/panels/{id}/close", body={}, id="api-panel-close"
    )
    await s.post(
        f"/api/panels/{other}/reopen", "/api/panels/{id}/reopen", body={}, id="api-panel-reopen"
    )
    w = await s.tool(
        "workspace_create", {"title": "second", "question": "what else?"}, id="workspace_create"
    )
    wid = _get(w, "workspace", "id") or _get(w, "workspace") or missing("w")
    home = _get(w, "previous") or missing("w")
    await s.tool("workspace_list", id="workspace_list")
    await s.get("/api/workspaces", id="api-workspaces")
    w3 = await s.post("/api/workspaces", body={"title": "third"}, id="api-workspaces-create")
    wid3 = _get(w3, "workspace", "id") or _get(w3, "id") or missing("w")
    await s.post(
        f"/api/workspaces/{wid3}/update",
        "/api/workspaces/{id}/update",
        body={"title": "third, renamed"},
        id="api-workspaces-update",
    )
    s.view = wid3  # the tab navigates to it (#/w/<wid3>): nothing on the daemon changes
    await s.post(
        f"/api/workspaces/{wid3}/delete",
        "/api/workspaces/{id}/delete",
        body={"confirm": wid3},
        id="api-workspaces-delete-active",
    )
    await s.tool("workspace_switch", {"id": wid}, id="workspace_switch")
    await s.tool("workspace_close", {"id": wid3}, id="workspace_close-other")
    await s.post(
        f"/api/workspaces/{wid3}/delete",
        "/api/workspaces/{id}/delete",
        body={"confirm": wid3},
        id="api-workspaces-delete",
    )
    await s.tool("workspace_update", {"id": wid, "title": "second, renamed"}, id="workspace_update")
    charts = s.raw.get("charts_panel")
    if charts:
        await s.tool("workspace_promote", {"panel": charts}, id="workspace_promote")
    await s.tool("charts_clear", {}, id="charts_clear")
    await s.tool("workspace_switch", {"id": home}, id="workspace_switch-back")
    await s.tool(
        "workspace_delete", {"id": wid, "confirm": "nope"}, id="workspace_delete-unconfirmed"
    )
    await s.tool("workspace_close", {"id": wid}, id="workspace_close")
    await s.tool("workspace_delete", {"id": wid, "confirm": wid}, id="workspace_delete")


async def ws_events(s: Session) -> None:
    """A tab's socket: presence, then subscribe to the workspace it shows from seq 0 (its
    replay), until the presence frame of that subscription."""
    await s.ws(
        "/ws",
        "/ws",
        [{"type": "subscribe", "workspace_id": s.view, "since": 0}],
        until=lambda f: f.get("kind") == "presence" and f.get("workspace_id") == s.view,
        id="ws-events",
    )


async def channel_and_ws(s: Session) -> None:
    t = await s.post("/api/threads", body={"text": "why the dip?"}, id="api-thread-create")
    tid = _get(t, "thread", "id") or _get(t, "id") or missing("t")
    await s.post(
        f"/api/threads/{tid}/messages",
        "/api/threads/{id}/messages",
        body={"text": "around 22:30"},
        id="api-thread-message",
    )
    await s.tool("reply", {"thread": tid, "text": "the cache was cold"}, id="reply")
    await s.get(
        "/api/channel/status",
        params={"consumer": "claude", "workspace": s.view},
        id="api-channel-status",
    )
    await s.get("/api/channel/sessions", id="api-channel-sessions")
    # nobody is bound to the workspace (the script's MCP session is unnamed), so its messages are
    # the pool's, which one session takes (design-docs/workspace-scoping.md section 9): the push
    # bridge is shown them first and goes without an ack (they are pending again), then the
    # hook's claim takes them
    await s.ws(
        "/ws/bridge?consumer=golden",
        "/ws/bridge",
        [{"type": "hello", "mode": "channel"}, {"type": "ready"}],
        until=lambda f: f.get("type") == "deliver",
        id="ws-bridge",
    )
    await s.post("/api/channel/claim", body={"consumer": "claude"}, id="api-channel-claim")
    await ws_events(s)


async def run_compute_off(s: Session) -> None:
    """The same daemon with TN_COMPUTE=off (agent-only mode): every plain panel kind still
    draws and serves its data; every compute tool and opt-in answers compute_unavailable."""
    s.import_series(scenarios.littles(f"{P}_littles", NOW - 5 * MIN))
    s.import_series(scenarios.seasonal(f"{P}_seasonal", NOW - 10 * MIN))
    s.import_series(scenarios.fleet(f"{P}_fleet", NOW - 305 * MIN))
    s.import_series(scenarios.periodic(f"{P}_periodic", NOW - 5 * MIN))
    s.import_series(scenarios.spc(f"{P}_spc", NOW - 5 * MIN))
    await s.get("/api/health", id="health")
    ds: dict[str, str] = {}
    for key, args in (
        ("latency", {"expr": "tn_demo_latency_seconds", "start": "now-2h", "end": "now-1h"}),
        ("periodic", {"expr": f"{P}_periodic", "start": "now-725m", "end": "now-5m", "step": "1m"}),
        ("spc", {"expr": f"{P}_spc", "start": "now-244m", "end": "now-5m", "step": "1m"}),
        ("seasonal", {"expr": f"{P}_seasonal", "start": "now-1d", "end": "now-10m", "step": "5m"}),
        ("fleet", {"expr": f"{P}_fleet", "start": "now-305m", "end": "now-6m", "step": "1m"}),
    ):
        out = await s.tool("query", args, id=f"query-{key}")
        if isinstance(out, dict) and out.get("dataset"):
            ds[key] = out["dataset"]
    out = await s.tool(
        "query_distribution",
        {
            "selector": "tn_demo_request_duration_seconds_bucket",
            "start": "now-2h",
            "end": "now-10m",
            "step": "5m",
        },
        id="query_distribution",
    )
    dist = _get(out, "dataset") or missing("d")
    lat = ds.get("latency", missing("d"))
    panels: dict[str, str] = {}

    async def show(key: str, args: dict) -> None:
        out = await s.tool("show", args, id=f"show-{key}")
        if (p := _panel(out)) is not None:
            panels[key] = p

    one = [{"start": "now-2h", "end": "now-10m"}]
    two = [{"start": "now-2h", "end": "now-1h"}, {"start": "now-1h", "end": "now-10m"}]
    await show("line", {"dataset": lat, "question": "Is latency stable?"})
    await show("normal", {"dataset": lat, "question": "Within normal?", "compute": ["normal"]})
    await show("bar", {"dataset": lat, "question": "Mean by instance?", "mark": "bar"})
    for mark in ("heatmap", "percentiles"):
        await show(mark, {"dataset": dist, "question": f"{mark}?", "mark": mark})
    for mark in ("histogram", "ecdf", "quantile_curve", "ccdf"):
        await show(mark, {"dataset": dist, "question": f"{mark}?", "mark": mark, "windows": one})
    await show("qq", {"dataset": dist, "question": "qq?", "mark": "qq", "windows": two})
    for mark, key in (
        ("spectrum", "periodic"),
        ("spectrogram", "periodic"),
        ("spc", "spc"),
        ("fleet", "fleet"),
        ("seasonal", "seasonal"),
    ):
        await show(mark, {"dataset": ds.get(key, lat), "question": f"{mark}?", "mark": mark})
    await s.tool("analyze", {"dataset": ds.get("spc", lat)}, id="analyze")
    await s.tool("spectrum", {"dataset": ds.get("periodic", lat)}, id="spectrum")
    await s.tool(
        "filter",
        {"dataset": ds.get("periodic", lat), "kind": "lowpass", "period": "30m", "reason": "trend"},
        id="filter",
    )
    await s.tool("compare_seasonal", {"dataset": ds.get("seasonal", lat)}, id="compare_seasonal")
    await s.tool("fleet", {"dataset": ds.get("fleet", lat)}, id="fleet")
    await s.tool(
        "check_littles_law",
        {
            "arrival_rate": f"{P}_littles_arrivals_total",
            "latency": f"{P}_littles_latency_seconds",
            "concurrency": f"{P}_littles_concurrency",
            "start": "now-65m",
            "end": "now-5m",
            "window": "2m",
        },
        id="check_littles_law",
    )
    await s.tool("operating_profile", {"expr": "tn_demo_latency_seconds"}, id="operating_profile")
    line = panels.get("line", missing("p"))
    await s.tool("set_overlays", {"panel": line, "normal": True}, id="set_overlays-normal")
    await s.tool(
        "show_marginal",
        {"panel": line, "reference": "previous", "reason": "hour"},
        id="show_marginal",
    )
    await s.tool("run_code", {"code": "print(1)"}, id="run_code")
    await s.tool(
        "plot_data",
        {
            "question": "Supplied?",
            "kind": "line",
            "series": [{"label": "q", "ts": [NOW - 2 * HOUR, NOW - HOUR], "values": [1, 2]}],
        },
        id="plot_data",
    )
    for key, pid in sorted(panels.items()):
        # a link to a panel elsewhere (the Charts one): the tab asks where it lives, opens that
        # workspace, reads the panel there and comes back
        here = s.view
        if key == "charts":
            at = await s.get(f"/api/objects/{pid}", "/api/objects/{id}", id="api-object-charts")
            s.view = _get(at, "workspace_id") or here
        await s.get(f"/api/panels/{pid}/data", "/api/panels/{id}/data", id=f"panel-data-{key}")
        s.view = here
    await s.get(f"/api/objects/{missing('p')}", "/api/objects/{id}", id="api-object-missing")
    await s.post(
        f"/api/panels/{line}/marginal",
        "/api/panels/{id}/marginal",
        body={"reference": "previous"},
        id="api-panel-marginal",
    )


async def run_ui_layer(s: Session) -> None:
    """The agent-only UI layer (69ix.23, the Rust daemon's P3 slice), TN_COMPUTE=off: data the
    agent supplies (plot_data, plot_csv) and its panels' render core, the workspace and panel
    lifecycle, hypotheses, gaps, the graph and highlights. No source is queried, so any daemon
    that has ported the UI layer replays it without sources. Ordered so that ported-first steps
    never depend on later ones: sources of variation (seqs, counters) only move forward."""
    await s.get("/api/health", id="health")
    await s.tool("workspace_get", id="workspace_get-empty")
    await s.get("/api/workspace", id="api-workspace-empty")
    await s.get("/api/workspaces", id="api-workspaces-empty")
    t0 = NOW - 3 * HOUR
    ts = [t0 + i * MIN for i in range(600)]
    panels: dict[str, str] = {}

    async def plot(key: str, args: dict, tool: str = "plot_data") -> None:
        out = await s.tool(tool, args, id=f"{tool}-{key}")
        if (p := _panel(out)) is not None:
            panels[key] = p

    await plot(
        "line",
        {
            "question": "Queue length by hour?",
            "kind": "line",
            "unit": "requests",
            "series": [
                {
                    "label": "q",
                    "ts": [NOW - 3 * HOUR, NOW - 2 * HOUR, NOW - HOUR],
                    "values": [3, 5, 4],
                }
            ],
        },
    )
    await plot(
        "rising",
        {
            "question": "How does the hit total move?",
            "series": [
                {"label": "hits", "ts": ts, "values": [i * 3 + (i % 2) for i in range(600)]}
            ],
        },
    )
    await plot(
        "gauge",
        {
            "question": "How deep is the queue?",
            "metric_type": "gauge",
            "unit": "jobs",
            "bounds_lo": 0,
            "series": [
                {"label": "queue", "ts": ts[:30], "values": [5 + (i % 4) for i in range(30)]}
            ],
        },
    )
    await plot(
        "two",
        {
            "question": "Two queues?",
            "series": [
                {"label": "b", "ts": ts[:5], "values": [1, 2, 3, 2, 1]},
                {"label": "a", "ts": ts[2:7], "values": [4, 4.5, 5, 4, 3]},
            ],
        },
    )
    cats = [None if (i < 3 or i == 7) else 10 + i for i in range(12)]
    await plot(
        "columns",
        {
            "question": "Which pets were counted when?",
            "data": {"ts": ts[:12], "cats": cats, "dogs": [20 + i for i in range(12)]},
        },
    )
    await plot(
        "matrix",
        {
            "question": "A matrix of two lines?",
            "data": [[ts[i], i, 2 * i] for i in range(6)],
            "columns": ["ts", "x", "y"],
        },
    )
    await plot(
        "iso",
        {
            "question": "ISO stamps?",
            "series": [
                {
                    "label": "v",
                    "ts": ["2026-01-04T20:00:00Z", "2026-01-04T20:05:00Z", "2026-01-04T20:10:00Z"],
                    "values": [1.5, 2.5, 0.5],
                }
            ],
        },
    )
    await plot(
        "bar",
        {
            "question": "Which service errs most?",
            "kind": "bar",
            "labels": ["api", "db", "web"],
            "data": [412, 90, 7],
            "unit": "errors",
        },
    )
    await plot(
        "bar-null",
        {"question": "Requests by region?", "kind": "bar", "data": [120, None, 80],
         "labels": ["eu", "us", "ap"]},
    )  # fmt: skip
    await plot(
        "bar-suspect",
        {"question": "Change against last year?", "kind": "bar", "labels": ["a", "b", "c"],
         "data": [1.2, 0.8, 1.05]},
    )  # fmt: skip
    units = ["North", "South", "East", "West", "Harbour", "Airport"]
    await plot(
        "bar_grouped",
        {
            "question": "How did reports per unit change against 2021?",
            "kind": "bar_grouped",
            "scale": "ratio",
            "labels": units,
            "data": {
                "2024 / 2021": [1.8, 0.62, 1.05, 2.4, 0.9, 1.3],
                "2023 / 2021": [1.4, 0.8, 1.1, 1.9, 0.95, 1.2],
            },
            "intervals": {"2024 / 2021": [[1.5, 2.1], None, None, [2.0, 2.9], None, None]},
            "unit": "count / 2021 count",
        },
    )
    await plot(
        "csv",
        {
            "question": "CPU over time?",
            "unit": "percent",
            "csv": f"ts,cpu,mem\n{NOW - 180_000},10,1\n{NOW - 120_000},,2\n{NOW - 60_000},15,3\n",
        },
        tool="plot_csv",
    )
    await plot(
        "charts",
        {
            "question": "Cats?",
            "kind": "line",
            "target": "charts",
            "series": [{"label": "cats", "ts": [NOW - 2 * HOUR, NOW - HOUR], "values": [1, 2]}],
        },
    )
    # refusals: the text is the contract
    for key, args in (
        ("invalid-kind", {"question": "bad", "kind": "nope"}),
        ("invalid-both", {"question": "both", "series": [], "data": [1]}),
        ("invalid-pie", {"question": "pie", "kind": "pie", "data": [1, 2], "labels": ["a", "b"]}),
        ("invalid-type-on-bar",
         {"question": "typed bar", "kind": "bar", "data": [1], "labels": ["a"],
          "metric_type": "gauge"}),
        ("invalid-ts", {"question": "unordered", "series": [
            {"label": "x", "ts": [NOW, NOW - MIN], "values": [1, 2]}]}),
        ("invalid-length", {"question": "short", "series": [
            {"label": "x", "ts": [NOW - MIN, NOW], "values": [1]}]}),
        ("invalid-nan", {"question": "nan", "series": [
            {"label": "x", "ts": [NOW - MIN, NOW], "values": [1, "x"]}]}),
        ("invalid-bar-labels", {"question": "no labels", "kind": "bar", "data": [1, 2]}),
        ("invalid-ratio", {"question": "zero ratio", "kind": "bar", "scale": "ratio",
                           "data": [0, 2], "labels": ["a", "b"]}),
        ("invalid-scale-line", {"question": "ratio line", "scale": "ratio", "series": [
            {"label": "x", "ts": [NOW - MIN, NOW], "values": [1, 2]}]}),
        
    ):  # fmt: skip
        await s.tool("plot_data", args, id=f"plot_data-{key}")
    await s.tool(
        "plot_csv", {"question": "semicolons", "csv": "ts;a\n1;2\n"}, id="plot_csv-invalid"
    )
    for key, pid in panels.items():
        await s.get(
            f"/api/panels/{pid}/data",
            "/api/panels/{id}/data",
            params={"width": "300"},
            id=f"panel-data-{key}",
        )
    line = panels.get("line", missing("p"))
    await s.get(f"/api/panels/{line}/data", "/api/panels/{id}/data", id="panel-data-line-w800")
    await s.get(
        f"/api/panels/{missing('p')}/data", "/api/panels/{id}/data", id="panel-data-missing"
    )
    await s.get("/api/panels", id="api-panels")
    await s.tool("panel_close", {"panel": line}, id="panel_close")
    await s.tool("panel_reopen", {"panel": line}, id="panel_reopen")
    await s.tool("panel_close", {"panels": [line, missing("p")]}, id="panel_close-unknown")
    await s.tool("panel_close", {}, id="panel_close-none")
    two = panels.get("two", line)
    await s.post(
        f"/api/panels/{two}/close", "/api/panels/{id}/close", body={}, id="api-panel-close"
    )
    await s.post(
        f"/api/panels/{two}/reopen", "/api/panels/{id}/reopen", body={}, id="api-panel-reopen"
    )
    await s.tool("workspace_promote", {"panel": line}, id="workspace_promote-not-charts")
    await s.tool("workspace_get", id="workspace_get")
    await s.tool("workspace_activity", {"since": 0}, id="workspace_activity")
    await s.tool("workspace_activity", id="workspace_activity-default")
    await s.get("/api/workspace", id="api-workspace")
    w = await s.tool(
        "workspace_create", {"title": "second", "question": "what else?"}, id="workspace_create"
    )
    wid = _get(w, "workspace", "id") or missing("w")
    home = _get(w, "previous") or missing("w")
    await s.tool("workspace_create", {"title": "  "}, id="workspace_create-blank")
    await s.tool("workspace_list", id="workspace_list")
    await s.get("/api/workspaces", id="api-workspaces")
    w3 = await s.post("/api/workspaces", body={"title": "third"}, id="api-workspaces-create")
    wid3 = _get(w3, "workspace", "id") or missing("w")
    await s.post(
        f"/api/workspaces/{wid3}/update",
        "/api/workspaces/{id}/update",
        body={"title": "third, renamed"},
        id="api-workspaces-update",
    )
    s.view = wid3  # the tab navigates to it (#/w/<wid3>): nothing on the daemon changes
    await s.post(
        f"/api/workspaces/{wid3}/delete",
        "/api/workspaces/{id}/delete",
        body={"confirm": wid3},
        id="api-workspaces-delete-active",
    )
    await s.tool("workspace_switch", {"id": wid}, id="workspace_switch")
    await s.tool("workspace_switch", {"id": wid}, id="workspace_switch-same")
    await s.tool("workspace_switch", {"id": missing("w")}, id="workspace_switch-unknown")
    await s.tool("workspace_close", {"id": wid3}, id="workspace_close-other")
    await s.get("/api/workspaces", params={"closed": "1"}, id="api-workspaces-closed")
    await s.tool("workspace_list", {"include_closed": True}, id="workspace_list-closed")
    await s.tool("workspace_reopen", {"id": wid3}, id="workspace_reopen")
    await s.tool("workspace_reopen", {"id": wid3}, id="workspace_reopen-open")
    await s.post(
        f"/api/workspaces/{wid3}/close", "/api/workspaces/{id}/close", body={},
        id="api-workspaces-close",
    )  # fmt: skip
    await s.tool("annotate", {"workspace": wid3, "kind": "note", "label": "x"},
                 id="annotate-closed")  # fmt: skip
    await s.post(
        f"/api/workspaces/{wid3}/reopen", "/api/workspaces/{id}/reopen", body={},
        id="api-workspaces-reopen",
    )  # fmt: skip
    await s.tool("workspace_close", {"id": wid3}, id="workspace_close-again")
    await s.post(
        f"/api/workspaces/{wid3}/delete",
        "/api/workspaces/{id}/delete",
        body={"confirm": wid3},
        id="api-workspaces-delete",
    )
    await s.tool("workspace_update", {"id": wid, "title": "second, renamed"}, id="workspace_update")
    await s.tool("workspace_close", {"id": wid}, id="workspace_close-bound")
    await s.tool("workspace_reopen", {"id": wid}, id="workspace_reopen-bound")
    charts = panels.get("charts")
    if charts:
        await s.tool("workspace_promote", {"panel": charts}, id="workspace_promote")
    await s.tool("charts_clear", {"workspace": home}, id="charts_clear-refused")
    await s.tool("charts_clear", {}, id="charts_clear")
    await s.tool("workspace_switch", {"id": home}, id="workspace_switch-back")
    await s.tool("workspace_delete", {"id": wid, "confirm": "nope"}, id="workspace_delete-open")
    await s.tool("workspace_close", {"id": wid}, id="workspace_close")
    await s.tool(
        "workspace_delete", {"id": wid, "confirm": "nope"}, id="workspace_delete-unconfirmed"
    )
    await s.tool("workspace_delete", {"id": wid, "confirm": wid}, id="workspace_delete")
    await evidence_ui(s, line)
    await s.tool("workspace_get", id="workspace_get-final")
    await s.get("/api/health", id="health-final")
    await s.get("/api/events", params={"since": "0"}, id="events-final")
    await ws_events(s)


async def evidence_ui(s: Session, line: str) -> None:
    """Hypotheses, gaps, the graph and highlights of the UI layer (no findings: those cite
    datasets a source answered)."""
    h = await s.tool(
        "hypothesis_create", {"statement": "the cache was cold"}, id="hypothesis_create"
    )
    hid = _get(h, "hypothesis") or missing("h")
    h2 = await s.tool(
        "hypothesis_create",
        {"statement": "a deploy regressed instance c", "scope": SCOPE},
        id="hypothesis_create-scoped",
    )
    hid2 = _get(h2, "hypothesis") or missing("h")
    await s.tool(
        "hypothesis_create",
        {"statement": "text scope", "scope": "the checkout service, yesterday"},
        id="hypothesis_create-text-scope",
    )
    await s.tool(
        "hypothesis_create",
        {"statement": "partial scope", "scope": {"source": "default"}},
        id="hypothesis_create-partial-scope",
    )
    await s.tool("hypothesis_create", {"statement": ""}, id="hypothesis_create-empty")
    await s.tool(
        "hypothesis_update",
        {"hypothesis": hid, "status": "refuted"},
        id="hypothesis_update-no-finding",
    )
    await s.tool(
        "hypothesis_update",
        {"hypothesis": hid, "status": "refuted", "reason": "hit ratio unchanged"},
        id="hypothesis_update-refuted",
    )
    await s.tool(
        "hypothesis_update",
        {"hypothesis": hid2, "status": "supported"},
        id="hypothesis_update-unsupported",
    )
    await s.tool(
        "hypothesis_update",
        {"hypothesis": hid, "hidden": True, "hidden_reason": "duplicate"},
        id="hypothesis_update-hide",
    )
    await s.tool(
        "hypothesis_update",
        {"hypothesis": missing("h"), "status": "refuted"},
        id="hypothesis_update-unknown",
    )
    g = await s.tool(
        "gap_create", {"missing_signal": "queue depth", "needed_for": "saturation"}, id="gap_create"
    )
    gid = _get(g, "gap") or missing("g")
    await s.tool(
        "gap_create",
        {
            "missing_signal": "worker queue depth",
            "needed_for": "Little's law",
            "suggestion": {"name": "worker_queue_depth", "type": "gauge", "labels": ["worker"]},
        },
        id="gap_create-suggestion",
    )
    await s.tool("graph_link", {"from": hid2, "to": gid, "relation": "blocked_by"}, id="graph_link")
    await s.tool(
        "graph_link",
        {"from": hid2, "to": "x9", "relation": "supports"},
        id="graph_link-unknown",
    )
    await s.tool("graph_show", id="graph_show")
    await s.post(
        f"/api/hypotheses/{hid2}/status",
        "/api/hypotheses/{id}/status",
        body={"status": "inconclusive", "note": "user doubts it"},
        id="api-hypothesis-status",
    )
    await s.post(
        f"/api/hypotheses/{hid}/hidden",
        "/api/hypotheses/{id}/hidden",
        body={"hidden": False},
        id="api-hypothesis-hidden",
    )
    await s.tool("highlight", {"object": line, "note": "look here", "seconds": 30}, id="highlight")
    await s.tool("unhighlight", {"object": line}, id="unhighlight")
    await s.tool("highlight", {"object": missing("p")}, id="highlight-unknown")
    hl = await s.post(
        "/api/highlights", body={"object": line, "note": "user mark"}, id="api-highlight-create"
    )
    hlid = _get(hl, "highlight", "id") or _get(hl, "id") or line
    await s.post(
        f"/api/highlights/{hlid}/clear", "/api/highlights/{id}/clear", body={},
        id="api-highlight-clear",
    )  # fmt: skip


async def run_sources_query(s: Session) -> None:
    """The Rust daemon's P4 slice (69ix.24), TN_COMPUTE=off: sources (connect, status, list,
    refusals), queries and distributions through the series cache, the tools on their datasets
    (fraction_over, split_outcome), the plain and distribution marks of `show`, their panel data
    and the metric card. Self-contained (its own dataset and panel ids), ordered so the source
    steps (ported first) never depend on later ones."""
    s.import_series(scenarios.red_use(f"{P}_svc", NOW - 5 * MIN))
    await s.get("/api/health", id="health")
    await s.tool("source_list", id="source_list")
    await s.tool("source_status", {"name": "default"}, id="source_status")
    await s.get("/api/sources", id="api-sources")
    await s.tool("public_sources", id="public_sources")
    fixture = {"name": "fixture2", "url": s.source_url, "flavor": "prometheus", "resolution": "15s"}
    await s.tool("source_connect", fixture, id="source_connect")
    await s.tool("source_connect", fixture, id="source_connect-exists")
    await s.tool("source_list", id="source_list-two")
    await s.get("/api/sources", id="api-sources-two")
    await s.tool("source_status", {"name": "fixture2"}, id="source_status-fixture2")
    await s.tool(
        "source_connect", {**fixture, "replace": True, "resolution": "auto"},
        id="source_connect-replace",
    )  # fmt: skip
    await s.tool(
        "source_connect", {"name": "default", "url": s.source_url}, id="source_connect-reserved"
    )
    await s.tool("source_connect", {"name": "nope"}, id="source_connect-no-url")
    await s.tool(
        "source_connect", {"name": "Bad Name", "url": s.source_url}, id="source_connect-bad-name"
    )
    await s.tool(
        "source_connect", {"name": "badurl", "url": "ftp://x"}, id="source_connect-bad-url"
    )
    await s.tool(
        "source_connect",
        {"name": "partial", "url": s.source_url, "oauth_token_url": "https://idp.example/token"},
        id="source_connect-oauth-partial",
    )
    await s.tool(
        "source_connect",
        {"name": "secret", "url": s.source_url, "auth_env": "TN_GOLDEN_NEVER_SET"},
        id="source_connect-missing-secret",
    )
    await s.tool(
        "source_connect",
        {"name": "slow", "url": s.source_url, "timeout": "soon"},
        id="source_connect-bad-duration",
    )
    await s.tool("source_disconnect", {"name": "fixture2"}, id="source_disconnect")
    await s.tool("source_disconnect", {"name": "fixture2"}, id="source_disconnect-unknown")
    await s.tool("source_disconnect", {"name": "default"}, id="source_disconnect-default")
    await s.tool("source_status", {"name": "nope"}, id="source_status-unknown")
    await s.tool("source_list", id="source_list-after")

    ds: dict[str, str] = {}

    async def q(key: str, args: dict) -> None:
        out = await s.tool("query", args, id=f"query-{key}")
        if isinstance(out, dict) and out.get("dataset"):
            ds[key] = out["dataset"]

    await q("latency", {"expr": "tn_demo_latency_seconds", "start": "now-2h", "end": "now-1h"})
    await q(
        "latency-again", {"expr": "tn_demo_latency_seconds", "start": "now-2h", "end": "now-1h"}
    )
    await q(
        "rate",
        {
            "expr": "rate(tn_demo_requests_total[5m])",
            "start": "now-3h",
            "end": "now-10m",
            "step": "1m",
        },
    )
    await q("sum-rate", {"expr": "sum(rate(tn_demo_requests_total[5m]))", "start": "now-1h"})
    await q("holes", {"expr": "tn_demo_holes_seconds", "start": "now-6h", "end": "now"})
    await q(
        "p90",
        {
            "expr": "histogram_quantile(0.9, sum by (le) "
            "(rate(tn_demo_request_duration_seconds_bucket[5m])))",
            "start": "now-3h",
            "end": "now-10m",
            "step": "1m",
        },
    )
    await q(
        "queue",
        {"expr": f"{P}_svc_disk_queue_depth", "start": "now-3h", "end": "now-5m", "step": "1m"},
    )
    await q("up", {"expr": "up", "start": "now-1h", "end": "now"})
    await q("empty", {"expr": "tn_golden_no_such_metric", "start": "now-1h"})
    await s.tool("query", {"expr": "up", "source": "nope"}, id="query-unknown-source")
    await s.tool("query", {"expr": "sum(", "start": "now-1h"}, id="query-bad-promql")
    await s.tool("query", {"expr": "up", "step": "0s"}, id="query-zero-step")
    await s.tool("query", {"expr": "up", "start": "now", "end": "now-1h"}, id="query-backwards")
    await s.tool("query", {"expr": "up", "start": "now-30d", "step": "1s"}, id="query-too-many")
    await s.post(
        "/api/query",
        body={"expr": "tn_demo_latency_seconds", "start": "now-1h", "end": "now-30m"},
        id="api-query",
    )
    await s.post("/api/query", body={"expr": "up", "source": "nope"}, id="api-query-unknown")
    out = await s.tool(
        "query_distribution",
        {
            "selector": "tn_demo_request_duration_seconds_bucket",
            "start": "now-2h",
            "end": "now-10m",
            "step": "5m",
        },
        id="query_distribution",
    )
    dist = _get(out, "dataset") or missing("d")
    out = await s.tool(
        "query_distribution",
        {
            "selector": "tn_demo_request_duration_seconds_bucket",
            "by": ["instance"],
            "start": "now-2h",
            "end": "now-10m",
            "step": "5m",
        },
        id="query_distribution-by",
    )
    dist_by = _get(out, "dataset") or dist
    await s.tool(
        "query_distribution",
        {"selector": "rate(tn_demo_requests_total[5m])"},
        id="query_distribution-not-selector",
    )
    await s.post(
        "/api/query-distribution",
        body={
            "selector": "tn_demo_request_duration_seconds_bucket",
            "start": "now-1h",
            "end": "now-10m",
            "step": "5m",
        },
        id="api-query-distribution",
    )
    await s.tool("fraction_over", {"dataset": dist, "x": 0.1}, id="fraction_over")
    await s.tool(
        "fraction_over", {"dataset": dist_by, "x": 0.25, "by_series": True}, id="fraction_over-by"
    )
    await s.tool(
        "fraction_over",
        {"dataset": ds.get("rate", missing("d")), "x": 1},
        id="fraction_over-not-dist",
    )
    await s.tool(
        "split_outcome", {"dataset": ds.get("rate", missing("d"))}, id="split_outcome-refused"
    )
    await s.tool("split_outcome", {"dataset": ds.get("p90", missing("d"))}, id="split_outcome")

    panels: dict[str, str] = {}

    async def show(key: str, args: dict) -> None:
        out = await s.tool("show", args, id=f"show-{key}")
        if (p := _panel(out)) is not None:
            panels[key] = p

    lat = ds.get("latency", missing("d"))
    await show("line", {"dataset": lat, "question": "Is latency stable?"})
    await show("line-unit", {"dataset": ds.get("up", lat), "question": "Up?", "unit": "boolean"})
    await show("raw", {"dataset": lat, "question": "Raw samples?", "raw": True})
    await show(
        "bounds",
        {"dataset": ds.get("holes", lat), "question": "Holes?", "bounds_lo": 0, "bounds_hi": 1},
    )
    await show("rate", {"dataset": ds.get("rate", lat), "question": "Request rate?"})
    await show("sum-rate", {"dataset": ds.get("sum-rate", lat), "question": "Total rate?"})
    await show("empty-question", {"dataset": lat, "question": ""})
    await show("queue", {"dataset": ds.get("queue", lat), "question": "Disk queue near limit?"})
    await show("p90", {"dataset": ds.get("p90", lat), "question": "p90 latency?"})
    await show("bar", {"dataset": lat, "question": "Mean by instance?", "mark": "bar"})
    await show("empty", {"dataset": ds.get("empty", lat), "question": "Anything?"})
    for mark in ("heatmap", "percentiles"):
        await show(mark, {"dataset": dist, "question": f"Latency ({mark})?", "mark": mark})
    one = [{"start": "now-2h", "end": "now-10m"}]
    two = [{"start": "now-2h", "end": "now-1h"}, {"start": "now-1h", "end": "now-10m"}]
    for mark in ("histogram", "ecdf", "quantile_curve", "ccdf"):
        await show(
            mark, {"dataset": dist_by, "question": f"Shape ({mark})?", "mark": mark, "windows": one}
        )
    await show(
        "qq", {"dataset": dist, "question": "Before and after?", "mark": "qq", "windows": two}
    )
    await show("histogram-no-windows", {"dataset": dist, "question": "Shape?", "mark": "histogram"})
    await show(
        "percentiles-q",
        {"dataset": dist, "question": "p50/p99?", "mark": "percentiles", "quantiles": [0.5, 0.99]},
    )
    await show("spectrum-off", {"dataset": lat, "question": "Periods?", "mark": "spectrum"})
    await show("normal-off", {"dataset": lat, "question": "Normal?", "compute": ["normal"]})
    await show("unknown-dataset", {"dataset": missing("d"), "question": "Missing?"})
    await s.post("/api/show", body={"dataset": lat, "question": "Via HTTP?"}, id="api-show")
    for key, pid in panels.items():
        await s.get(f"/api/panels/{pid}/data", "/api/panels/{id}/data", id=f"panel-data-{key}")
    line = panels.get("line", missing("p"))
    await s.get(
        f"/api/panels/{line}/data", "/api/panels/{id}/data", params={"width": "50"},
        id="panel-data-line-w50",
    )  # fmt: skip
    await s.get(f"/api/panels/{line}/card", "/api/panels/{id}/card", id="panel-card")
    await s.get(
        f"/api/panels/{panels.get('heatmap', line)}/card", "/api/panels/{id}/card",
        id="panel-card-heatmap",
    )  # fmt: skip
    await s.get(
        f"/api/panels/{missing('p')}/card", "/api/panels/{id}/card", id="panel-card-missing"
    )
    await s.tool("workspace_get", id="workspace_get")
    # more of the query pipeline (69ix.24), last so no earlier id moves
    await s.tool(
        "query", {"expr": "up", "start": "now-1h", "question": "  Is it up?  "}, id="query-question"
    )
    await s.tool("query", {"expr": f"code:{missing('c')}/out"}, id="query-code-expr")
    await s.tool("query", {"expr": "up", "step": "soon"}, id="query-bad-step")
    await s.tool(
        "query",
        {
            "expr": "histogram_quantile(0.5, sum by (le) "
            "(rate(tn_demo_request_duration_seconds_bucket[$__rate_interval])))",
            "start": "now-1h",
            "end": "now-10m",
        },
        id="query-p50-rate-interval",
    )
    await s.tool(
        "query", {"expr": "avg_over_time(tn_demo_latency_p99[5m])"}, id="query-nonmergeable"
    )
    await s.tool(
        "query",
        {"expr": "avg_over_time(tn_demo_latency_p99[5m])", "allow_nonmergeable": True},
        id="query-nonmergeable-allowed",
    )
    await s.tool(
        "query",
        {
            "expr": "sum(count_over_time(tn_demo_holes_seconds[1m]))",
            "start": "now-6h",
            "step": "1m",
        },
        id="query-member-gaps",
    )
    await s.tool(
        "query",
        {"expr": "sum(increase(tn_demo_requests_total[1m]))", "start": "now-2h", "step": "1m"},
        id="query-increase-tiles",
    )
    await s.tool(
        "query_distribution",
        {"selector": "tn_demo_request_duration_seconds_bucket", "step": "15s"},
        id="query_distribution-short-step",
    )
    await s.tool(
        "fraction_over",
        {"dataset": dist, "x": 0.3, "start": "now-1h", "end": "now-20m"},
        id="fraction_over-window",
    )
    await s.tool(
        "fraction_over",
        {"dataset": dist, "x": 0.3, "start": "now-10m", "end": "now-1h"},
        id="fraction_over-backwards",
    )
    await s.post(
        "/api/query-distribution",
        body={"selector": "tn_demo_request_duration_seconds_bucket", "by": "instance"},
        id="api-query-distribution-bad-by",
    )
    # catalog_scan (69ix.24): learn, scan, then what the scan wrote, last so no earlier id moves
    await s.tool("catalog_scan", {"prefix": "tn_demo"}, id="catalog_scan-unlearned")
    await s.tool("source_learn", {"source": "default"}, id="scan-source_learn")
    await s.tool("catalog_scan", {"window": "1m"}, id="catalog_scan-short-window")
    await s.tool("catalog_scan", {"window": "soon"}, id="catalog_scan-bad-window")
    await s.tool("catalog_scan", {"source": "nope"}, id="catalog_scan-unknown-source")
    await s.tool(
        "catalog_scan", {"prefix": "tn_demo_req", "limit": 1}, id="catalog_scan-limit"
    )  # fmt: skip
    await s.tool("catalog_scan", {"prefix": "tn_demo", "limit": 10}, id="catalog_scan")
    await s.tool(
        "catalog_scan",
        {"metrics": ["tn_demo_latency_seconds", "tn_golden_nope", "tn_demo_latency_seconds"]},
        id="catalog_scan-fresh",
    )
    await s.tool(
        "catalog_scan",
        {"metrics": ["tn_demo_latency_seconds"], "window": "1h", "refresh": True},
        id="catalog_scan-refresh",
    )
    await s.tool("catalog_scan", {}, id="catalog_scan-hot")
    await s.tool(
        "catalog_scan", {"prefix": f"{P}_svc", "limit": 3, "window": "10m"}, id="catalog_scan-svc"
    )
    await s.tool("catalog_get", {"metric": "tn_demo_latency_seconds"}, id="scan-catalog_get")
    await s.tool("catalog_get", {"metric": "tn_demo_requests_total"}, id="scan-catalog_get-counter")
    await s.tool("catalog_search", {"query": "latency"}, id="scan-catalog_search")
    await s.get("/api/catalog", params={"source": "default"}, id="scan-api-catalog")
    await s.get(f"/api/panels/{line}/card", "/api/panels/{id}/card", id="scan-panel-card")
    await s.get(
        f"/api/panels/{line}/data", "/api/panels/{id}/data", id="scan-panel-data-line"
    )  # fmt: skip
    # entities (69ix.24): the label index per kind, the minute cache and the refusals
    await s.tool("entities", {}, id="entities-service")
    await s.tool("entities", {}, id="entities-service-cached")
    await s.tool("entities", {"kind": "instance", "limit": 2}, id="entities-instance-limit")
    await s.tool(
        "entities",
        {"label": "service", "metric": f"{P}_svc_http_request_duration_seconds_bucket"},
        id="entities-label-metric",
    )
    await s.tool("entities", {"kind": "namespace"}, id="entities-namespace-none")
    await s.tool("entities", {"metric": "tn_golden_no_such_metric"}, id="entities-metric-none")
    await s.tool("entities", {"kind": "pod"}, id="entities-bad-kind")
    await s.tool("entities", {"label": "a-b"}, id="entities-bad-label")
    await s.tool("entities", {"window": "soon"}, id="entities-bad-window")
    await s.tool("entities", {"window": "5m", "recent": "1h"}, id="entities-recent-over-window")
    await s.tool("entities", {"source": "nope"}, id="entities-unknown-source")
    await restore_recorded_sources(s)


async def restore_recorded_sources(s: Session) -> None:
    """workspace_switch restores the runtime sources a workspace recorded (pyg7): restored after
    a disconnect, connected when live (also on the no-op switch, which probes nothing), conflict
    when reconfigured since, disconnected on a no-op switch to a dead one. Last in its session
    so no earlier id moves."""
    rec = {"name": "recorded", "url": s.source_url, "flavor": "prometheus", "resolution": "15s"}
    await s.tool("source_connect", rec, id="restore-source_connect")
    await s.tool(
        "query", {"expr": "up", "source": "recorded", "start": "now-1h"}, id="restore-query"
    )
    out = await s.tool("workspace_create", {"title": "elsewhere"}, id="restore-workspace_create")
    home = _get(out, "previous") or missing("w")
    away = _get(out, "workspace", "id") or missing("w")
    await s.tool("workspace_switch", {"id": home}, id="restore-switch-connected")
    await s.tool("workspace_switch", {"id": home}, id="restore-switch-same")
    await s.tool("workspace_switch", {"id": away}, id="restore-switch-away")
    await s.tool("source_disconnect", {"name": "recorded"}, id="restore-source_disconnect")
    await s.tool("workspace_switch", {"id": home}, id="restore-switch-restored")
    await s.tool("source_list", id="restore-source_list")
    await s.tool("workspace_switch", {"id": away}, id="restore-switch-away-again")
    await s.tool(
        "source_connect", {**rec, "replace": True, "resolution": "1m"}, id="restore-reconfigure"
    )
    await s.tool("source_disconnect", {"name": "recorded"}, id="restore-source_disconnect-dead")
    await s.tool("workspace_switch", {"id": home}, id="restore-switch-same-disconnected")


async def run_catalog_y(s: Session) -> None:
    """The y context of catalogued metrics (69ix.24), TN_COMPUTE=off: the catalog's bounds,
    limit lines fetched under the panel's labels, reframings and the metric card, after a learn.
    Self-contained, so its dataset and panel ids do not depend on the main session."""
    s.import_series(scenarios.red_use(f"{P}_svc", NOW - 5 * MIN))
    s.import_series(scenarios.replicas(NOW - 5 * MIN))
    await s.tool("source_learn", {"source": "default"}, id="source_learn")
    await s.tool(
        "catalog_write",
        {
            "claims": [
                {
                    "metric": f"{P}_svc_disk_utilization_ratio",
                    "field": "bounds",
                    "value": "[0,1]",
                    "confidence": 0.9,
                    "basis": "golden fixture",
                },
                {
                    "metric": f"{P}_svc_http_requests_total",
                    "field": "type",
                    "value": "counter",
                    "confidence": 0.9,
                    "basis": "golden fixture",
                },
            ]
        },
        id="catalog_write",
    )
    await s.tool(
        "catalog_relate",
        {
            "claims": [
                {
                    "subject": f"{P}_svc_disk_queue_depth",
                    "kind": "bounded_by",
                    "object": f"{P}_svc_disk_queue_limit",
                    "confidence": 0.8,
                    "basis": "golden fixture",
                }
            ]
        },
        id="catalog_relate",
    )
    ds: dict[str, str] = {}
    window = {"start": "now-3h", "end": "now-5m", "step": "1m"}
    for key, expr in (
        ("queue", f"{P}_svc_disk_queue_depth"),
        ("util", f"{P}_svc_disk_utilization_ratio"),
        ("rate", f"rate({P}_svc_http_requests_total[5m])"),
        ("latency", "tn_demo_latency_seconds"),
        ("missing-limit", f'{P}_svc_disk_queue_depth{{instance="nope"}}'),
    ):
        out = await s.tool("query", {"expr": expr, **window}, id=f"query-{key}")
        if isinstance(out, dict) and out.get("dataset"):
            ds[key] = out["dataset"]
    panels: dict[str, str] = {}
    for key, dataset in ds.items():
        out = await s.tool(
            "show", {"dataset": dataset, "question": f"{key} near its limit?"}, id=f"show-{key}"
        )
        if (p := _panel(out)) is not None:
            panels[key] = p
    for key, pid in panels.items():
        await s.get(f"/api/panels/{pid}/data", "/api/panels/{id}/data", id=f"panel-data-{key}")
    for key in ("queue", "util"):
        if key in panels:
            await s.get(
                f"/api/panels/{panels[key]}/card", "/api/panels/{id}/card", id=f"panel-card-{key}"
            )
    # a pack bound the source does not export: one gap, raised once however often it is charted
    out = await s.tool(
        "query",
        {"expr": "kube_deployment_status_replicas_available", **window},
        id="query-replicas",
    )
    if isinstance(out, dict) and out.get("dataset"):
        for n in (1, 2):
            await s.tool(
                "show",
                {"dataset": out["dataset"], "question": "are replicas missing?"},
                id=f"show-replicas-{n}",
            )
    await s.tool("workspace_get", id="workspace_get")
    await s.get("/api/workspace", id="api-workspace")


async def run_panel_ops(s: Session) -> None:
    """The panel controls the UI posts (69ix.24), TN_COMPUTE=off: y views (indexed against a
    fetched previous window), y context, overlays (the ghost fetches last week), data views,
    point size, preview, rescope, reframe (route and tool), the distribution of a selection,
    split-outcome and the workspace default range. Self-contained: its own ids."""
    s.import_series(scenarios.red_use(f"{P}_svc", NOW - 5 * MIN))
    s.import_series(scenarios.fleet(f"{P}_fleet", NOW - 305 * MIN))
    await s.tool("source_learn", {"source": "default"}, id="source_learn")
    await s.tool(
        "catalog_relate",
        {
            "claims": [
                {
                    "subject": f"{P}_svc_disk_queue_depth",
                    "kind": "bounded_by",
                    "object": f"{P}_svc_disk_queue_limit",
                    "confidence": 0.8,
                    "basis": "golden fixture",
                }
            ]
        },
        id="catalog_relate",
    )
    ds: dict[str, str] = {}
    window = {"start": "now-3h", "end": "now-5m", "step": "1m"}
    for key, args in (
        ("queue", {"expr": f"{P}_svc_disk_queue_depth", **window}),
        ("latency", {"expr": "tn_demo_latency_seconds", **window}),
        ("many", {"expr": f"{P}_fleet", "start": "now-305m", "end": "now-6m", "step": "1m"}),
        (
            "p90",
            {
                "expr": "histogram_quantile(0.9, sum by (le) "
                "(rate(tn_demo_request_duration_seconds_bucket[5m])))",
                **window,
            },
        ),
    ):
        out = await s.tool("query", args, id=f"query-{key}")
        if isinstance(out, dict) and out.get("dataset"):
            ds[key] = out["dataset"]
    out = await s.tool(
        "query_distribution",
        {
            "selector": "tn_demo_request_duration_seconds_bucket",
            "start": "now-2h",
            "end": "now-10m",
            "step": "5m",
        },
        id="query_distribution",
    )
    if (d := _get(out, "dataset")) is not None:
        ds["dist"] = d
    panels: dict[str, str] = {}
    for key, args in (
        ("queue", {"dataset": ds.get("queue", missing("d")), "question": "Queue near its limit?"}),
        ("latency", {"dataset": ds.get("latency", missing("d")), "question": "Is latency stable?"}),
        ("many", {"dataset": ds.get("many", missing("d")), "question": "CPU by instance?"}),
        ("p90", {"dataset": ds.get("p90", missing("d")), "question": "p90 latency?"}),
        ("heatmap", {"dataset": ds.get("dist", missing("d")), "question": "Latency spread?"}),
    ):
        out = await s.tool("show", args, id=f"show-{key}")
        if (p := _panel(out)) is not None:
            panels[key] = p
    line = panels.get("latency", missing("p"))
    queue = panels.get("queue", line)
    heat = panels.get("heatmap", line)
    r = "/api/panels/{id}/"

    async def post(pid: str, route: str, body: Any, id: str) -> Any:
        return await s.post(f"/api/panels/{pid}/{route}", r + route, body=body, id=id)

    for key, body in (
        ("data", {"mode": "data"}),
        ("zero", {"mode": "zero"}),
        ("log", {"mode": "log"}),
        ("band", {"mode": "band", "lo": 0, "hi": 0.5}),
        ("band-outside", {"mode": "band", "lo": 100, "hi": 200}),
        ("semantic", {"mode": "semantic"}),
        ("meaningful", {"mode": "meaningful"}),
        ("indexed-window", {"mode": "indexed", "baseline": "window"}),
        ("indexed-previous", {"mode": "indexed", "baseline": "previous"}),
        ("indexed-week", {"mode": "indexed", "baseline": "week"}),
        ("auto", {"mode": "auto"}),
        ("suggestion-missing", {"suggestion": "v9"}),
        ("nothing", {}),
        ("bad-mode", {"mode": 5}),
        ("bad-lo", {"mode": "band", "lo": True}),
        ("unknown-mode", {"mode": "sideways"}),
    ):
        await post(line, "y-view", body, f"y-view-{key}")
    await post(heat, "y-view", {"mode": "data"}, "y-view-heatmap")
    await post(panels.get("many", line), "y-view", {"mode": "indexed", "baseline": "window"},
               "y-view-many-indexed")  # fmt: skip
    await post(missing("p"), "y-view", {"mode": "data"}, "y-view-missing")
    await s.post(
        f"/api/panels/{line}/y-view", r + "y-view", body="x", id="y-view-not-object"
    )  # fmt: skip
    await post(line, "y-context", {}, "y-context")
    await post(queue, "y-context", {}, "y-context-queue")
    await post(heat, "y-context", {}, "y-context-heatmap")
    for key, body in (
        ("nothing", {}),
        ("bad", {"limit": "yes"}),
        ("limit-off", {"limit": False}),
        ("ghost", {"ghost": True}),
        ("ghost-off", {"ghost": False, "limit": True}),
        ("normal", {"normal": True}),
        ("normal-off", {"normal": False}),
    ):
        await post(line, "overlays", body, f"overlays-{key}")
    await post(heat, "overlays", {"limit": True}, "overlays-heatmap")
    await s.get(f"/api/panels/{line}/data", r + "data", id="panel-data-ghost")
    await post(line, "data-view", {"view": "raw"}, "data-view-not-filtered")
    await post(line, "data-view", {}, "data-view-no-view")
    for key, body in (("L", {"size": "L"}), ("bad", {"size": "XXL"}), ("auto", {"size": None})):
        await post(line, "point-size", body, f"point-size-{key}")
    await post(heat, "point-size", {"size": "S"}, "point-size-heatmap")
    await post(line, "preview", {"start": "now-90m", "end": "now-60m"}, "preview")
    await post(line, "preview", {"start": "now-90m", "end": "now-60m", "width": 60}, "preview-w60")
    await post(heat, "preview", {"start": "now-90m", "end": "now-60m"}, "preview-heatmap")
    await post(line, "preview", {"start": "soon", "end": "now"}, "preview-bad-start")
    await post(line, "preview", {"start": "now-1h"}, "preview-no-end")
    await post(line, "rescope", {"start": "now-90m", "end": "now-60m"}, "rescope")
    await post(panels.get("many", line), "rescope", {"start": "now-250m", "end": "now-200m"},
               "rescope-many")  # fmt: skip
    await post(heat, "rescope", {"start": "now-90m", "end": "now-60m"}, "rescope-heatmap")
    await post(line, "rescope", {"start": "now", "end": "now-1h"}, "rescope-backwards")
    await post(queue, "reframe", {"index": 0}, "reframe")
    await post(queue, "reframe", {"index": 7}, "reframe-out-of-range")
    await post(queue, "reframe", {"index": True}, "reframe-bool-index")
    await post(line, "reframe", {"index": 0}, "reframe-none")
    await s.tool("reframe", {"panel": queue, "index": 1}, id="reframe-tool")
    await s.tool("reframe", {"panel": queue, "index": -1}, id="reframe-tool-negative")
    await s.tool("reframe", {"panel": missing("p"), "index": 0}, id="reframe-tool-missing")
    sel = {"start_ms": NOW - 90 * MIN, "end_ms": NOW - 60 * MIN}
    await post(heat, "distribution", sel, "distribution")
    await post(heat, "distribution", {**sel, "baseline": "none"}, "distribution-no-baseline")
    await post(
        heat, "distribution", {"start_ms": NOW - 115 * MIN, "end_ms": NOW - 100 * MIN},
        "distribution-widened",
    )  # fmt: skip
    await post(panels.get("p90", line), "distribution", sel, "distribution-from-quantile")
    await post(line, "distribution", sel, "distribution-no-histogram")
    await post(heat, "distribution", {"start_ms": NOW - HOUR, "end_ms": NOW - 2 * HOUR},
               "distribution-backwards")  # fmt: skip
    await post(heat, "distribution", {"start_ms": "x", "end_ms": NOW}, "distribution-bad-start")
    await post(panels.get("p90", line), "split-outcome", {}, "split-outcome")
    await post(line, "split-outcome", {}, "split-outcome-no-histogram")
    await post(missing("p"), "split-outcome", {}, "split-outcome-missing")
    await s.get("/api/workspace/default-range", id="default-range")
    for key, value in (("3h", "now-3h"), ("future", "now+1h"), ("bad", "soon")):
        await s.post(
            "/api/workspace/default-range", body={"default_range": value}, id=f"default-range-{key}"
        )
    await s.post("/api/workspace/default-range", body={}, id="default-range-missing")
    await s.get("/api/workspace/default-range", id="default-range-after")
    await s.get("/api/panels", id="api-panels")
    await s.get("/api/events", id="api-events")
    await s.tool("workspace_get", id="workspace_get")


async def run_lessons(s: Session) -> None:
    """The learning loop (69ix.24), TN_COMPUTE=off: lessons proposed against panel evidence
    (the scope guard and every refusal), catalog proposals, the user's decisions, lessons_for,
    refutation and the Proposals view. Self-contained, so its ids do not depend on the main
    session; findings are not created (they are their own card), so refutations by Claude
    cover the refusals only."""
    s.import_series(scenarios.red_use(f"{P}_svc", NOW - 5 * MIN))
    await s.tool("source_learn", {"source": "default"}, id="source_learn")
    window = {"start": "now-3h", "end": "now-5m", "step": "1m"}
    panels: dict[str, str] = {}
    for key, expr in (
        ("checkout", f'{P}_svc_http_requests_in_flight{{service="checkout"}}'),
        ("all", f"{P}_svc_http_requests_in_flight"),
        ("cart", f'rate({P}_svc_http_requests_total{{service="cart"}}[5m])'),
    ):
        out = await s.tool("query", {"expr": expr, **window}, id=f"query-{key}")
        if isinstance(out, dict) and out.get("dataset"):
            shown = await s.tool(
                "show", {"dataset": out["dataset"], "question": f"{key} load?"}, id=f"show-{key}"
            )
            if (pid := _panel(shown)) is not None:
                panels[key] = pid
    checkout, every, cart = (panels.get(k, missing("p")) for k in ("checkout", "all", "cart"))
    svc = {"source": "default", "service": "checkout"}
    await s.tool("proposals_list", id="proposals_list-empty")
    await s.get("/api/proposals/summary", id="api-proposals-summary-empty")

    async def propose(sid: str, **args: Any) -> Any:
        return await s.tool("lesson_propose", args, id=f"lesson_propose-{sid}")

    ls1 = await propose(
        "service",
        text="for checkout, read in-flight next to the request rate",
        scope=svc,
        evidence=[checkout],
    )
    ls2 = await propose(
        "source-partial",
        text="in-flight gauges move with the request rate",
        scope={"source": "default", "metric_family": f"{P}_svc_http_*"},
        evidence=[every, checkout, checkout],
        expires="90d",
    )
    ls3 = await propose(
        "date",
        text="cart rate is steady",
        scope={"source": "default", "service": "cart"},
        evidence=[cart],
        expires="2026-06-01",
    )
    await propose(
        "beyond-evidence",
        text="every service has steady load",
        scope={"source": "default"},
        evidence=[checkout, cart],
    )
    await propose(
        "other-service",
        text="cart load follows checkout",
        scope={"source": "default", "service": "cart"},
        evidence=[checkout],
    )
    await propose(
        "family-mismatch",
        text="node gauges lag",
        scope={**svc, "metric_family": "node_*"},
        evidence=[checkout],
    )
    await propose(
        "label-not-pinned",
        text="pods differ",
        scope={**svc, "labels": {"pod": "checkout-1"}},
        evidence=[checkout],
    )
    await propose(
        "other-source",
        text="elsewhere too",
        scope={"source": "elsewhere"},
        evidence=[every],
    )
    await propose(
        "duplicate",
        text="FOR CHECKOUT, read in-flight next to the request rate",
        scope=svc,
        evidence=[checkout],
    )
    await propose("no-evidence", text="a hunch", scope=svc, evidence=[])
    await propose(
        "missing-evidence", text="a hunch", scope=svc, evidence=[missing("p"), missing("f")]
    )
    await propose("bad-evidence-id", text="a hunch", scope=svc, evidence=[missing("d"), "x"])
    await propose("blank-text", text="   ", scope=svc, evidence=[checkout])
    await propose("long-text", text="x" * 501, scope=svc, evidence=[checkout])
    await propose("bad-expires", text="a hunch", scope=svc, evidence=[checkout], expires="soon")
    await propose("far-expires", text="a hunch", scope=svc, evidence=[checkout], expires="1000d")
    await propose(
        "past-expires", text="a hunch", scope=svc, evidence=[checkout], expires="2025-01-01"
    )
    await propose(
        "bad-scope",
        text="a hunch",
        scope={"service": " ", "labels": {"job": "x"}, "region": "eu"},
        evidence=[checkout],
    )
    await propose(
        "bad-scope-label",
        text="a hunch",
        scope={"source": "", "metric_family": 3, "labels": {"region": "eu"}},
        evidence=[checkout],
    )
    await propose(
        "bad-scope-label-value",
        text="a hunch",
        scope={"source": "default", "labels": {"pod": ""}},
        evidence=[checkout],
    )
    await propose(
        "bad-scope-label-type",
        text="a hunch",
        scope={"source": "default", "labels": {"pod": 1}},
        evidence=[checkout],
    )

    cps = await s.tool(
        "catalog_propose",
        {
            "claims": [
                {
                    "metric": f"{P}_svc_http_requests_in_flight",
                    "field": "unit",
                    "value": "requests",
                    "confidence": 0.8,
                    "basis": "in-flight requests",
                    "evidence": [checkout],
                },
                {
                    "metric": f"{P}_svc_http_requests_total",
                    "field": "type",
                    "value": "counter",
                    "confidence": 0.9,
                    "basis": "the _total suffix",
                },
                {
                    "metric": f"{P}_svc_http_request_duration_seconds_count",
                    "field": "description",
                    "value": "requests served",
                    "confidence": 0.7,
                    "basis": "the histogram count",
                },
            ]
        },
        id="catalog_propose",
    )
    cp = [r.get("proposal") for r in (_get(cps, "results") or []) if isinstance(r, dict)]
    cp1, cp2, cp3 = (cp + [missing("cp")] * 3)[:3]
    lid1, lid2, lid3 = (_get(x, "lesson") or missing("ls") for x in (ls1, ls2, ls3))

    await s.tool(
        "lessons_for", {"source": "default", "services": ["checkout"]}, id="lessons_for-none"
    )
    await s.tool("proposals_list", id="proposals_list")
    await s.tool("proposals_list", {"status": "proposed"}, id="proposals_list-proposed")
    await s.get("/api/proposals", id="api-proposals")
    await s.get("/api/proposals", params={"status": "proposed"}, id="api-proposals-proposed")
    await s.get("/api/proposals/summary", id="api-proposals-summary")

    async def decide(sid: str, pid: str, body: Any) -> Any:
        return await s.post(
            f"/api/proposals/{pid}/decide", "/api/proposals/{id}/decide", body=body,
            id=f"api-decide-{sid}",
        )  # fmt: skip

    await decide(
        "lesson-edit",
        lid1,
        {"decision": "approve", "text": "for checkout, read in-flight with the rate",
         "expires": "30d", "comment": "  tightened  "},
    )  # fmt: skip
    await decide("lesson-again", lid1, {"decision": "reject"})
    await decide("lesson-approve", lid2, {"decision": "approve", "text": None, "comment": ""})
    await decide("lesson-reject", lid3, {"decision": "reject", "comment": "not shown"})
    await decide("bad-decision", lid3, {"decision": "maybe"})
    await decide("missing-decision", lid3, {})
    await decide("bad-comment", lid3, {"decision": "reject", "comment": 3})
    await decide("unknown-kind", "zz1", {"decision": "reject"})
    await decide("unknown-lesson", missing("ls"), {"decision": "reject"})
    await decide("unknown-proposal", missing("cp"), {"decision": "reject"})
    await decide("proposal-approve", cp1, {"decision": "approve"})
    await decide("proposal-edit", cp2, {"decision": "approve", "value": "gauge", "comment": "ok"})
    await decide("proposal-reject", cp3, {"decision": "reject", "comment": "vague"})
    await decide("proposal-again", cp1, {"decision": "reject"})
    await s.tool(
        "catalog_get", {"metric": f"{P}_svc_http_requests_in_flight"}, id="catalog_get-approved"
    )
    await s.tool("catalog_get", {"metric": f"{P}_svc_http_requests_total"}, id="catalog_get-edited")
    await s.get(f"/api/panels/{checkout}/card", "/api/panels/{id}/card", id="panel-card-unit")

    await s.tool("lessons_for", {"source": "default", "services": ["checkout"]}, id="lessons_for")
    await s.tool(
        "lessons_for",
        {"source": "default", "services": [" checkout ", ""],
         "metric_families": [f"{P}_svc_http_*"], "labels": {"pod": "x"}},
        id="lessons_for-family",
    )  # fmt: skip
    await s.tool("lessons_for", {"source": "default", "services": ["cart"]}, id="lessons_for-cart")
    await s.tool("lessons_for", {"source": "elsewhere"}, id="lessons_for-other-source")

    async def refute(sid: str, **args: Any) -> Any:
        return await s.tool("lesson_refute", args, id=f"lesson_refute-{sid}")

    await refute("panel", lesson=lid1, evidence=[checkout], reason="it moved")
    await refute("no-evidence", lesson=lid1, evidence=[], reason="it moved")
    await refute("missing", lesson=lid1, evidence=[missing("f")], reason="it moved")
    await refute("blank-reason", lesson=lid1, evidence=[missing("f")], reason=" ")
    await refute("rejected", lesson=lid3, evidence=[missing("f")], reason="it moved")
    await refute("unknown", lesson=missing("ls"), evidence=[missing("f")], reason="it moved")
    await refute("bad-id", lesson=lid1, evidence=["q1"], reason="it moved")

    async def refute_http(sid: str, lid: str, body: Any) -> Any:
        return await s.post(
            f"/api/lessons/{lid}/refute", "/api/lessons/{id}/refute", body=body,
            id=f"api-refute-{sid}",
        )  # fmt: skip

    await refute_http("missing-reason", lid1, {})
    await refute_http("rejected", lid3, {"reason": "never held"})
    await refute_http(
        "ok", lid1, {"reason": "  in-flight led the rate  ", "evidence": [missing("f")]}
    )
    await refute_http("again", lid1, {"reason": "again"})
    await refute_http("unknown", missing("ls"), {"reason": "x"})

    await s.tool(
        "lessons_for", {"source": "default", "services": ["checkout"]}, id="lessons_for-after"
    )
    await s.tool("proposals_list", id="proposals_list-after")
    await s.tool("proposals_list", {"status": "refuted"}, id="proposals_list-refuted")
    await s.get("/api/proposals", id="api-proposals-after")
    await s.get("/api/proposals", params={"status": "approved"}, id="api-proposals-approved")
    await s.get("/api/proposals/summary", id="api-proposals-summary-after")
    await s.tool("workspace_activity", id="workspace_activity")
    await s.get("/api/events", params={"since": "0"}, id="events")


async def run_findings(s: Session) -> None:
    """Findings (69ix.39), TN_COMPUTE=off: finding_create over panels, datasets, statistics and
    catalog claims, every argument shape and refusal finding_in reads, the claim-scope check
    (beyond evidence, scope_note), the verdict route, linking findings to hypotheses after the
    fact and the hypothesis gates that read findings (supported, refuted, a rejected finding).
    Self-contained, so its ids do not depend on the main session."""
    s.import_series(scenarios.red_use(f"{P}_fnd", NOW - 5 * MIN))
    await s.tool("source_learn", {"source": "default"}, id="source_learn")
    window = {"start": "now-3h", "end": "now-5m", "step": "1m"}
    panels: dict[str, str] = {}
    datasets: dict[str, str] = {}
    for key, expr, draw in (
        ("checkout", f'{P}_fnd_http_requests_in_flight{{service="checkout"}}', True),
        ("cart", f'{P}_fnd_http_requests_in_flight{{service="cart"}}', True),
        ("all", f"{P}_fnd_http_requests_in_flight", True),
        ("undrawn", f'rate({P}_fnd_http_requests_total{{service="cart"}}[5m])', False),
    ):
        out = await s.tool("query", {"expr": expr, **window}, id=f"query-{key}")
        if isinstance(out, dict) and out.get("dataset"):
            datasets[key] = out["dataset"]
            if draw:
                shown = await s.tool(
                    "show", {"dataset": out["dataset"], "question": f"{key} load?"},
                    id=f"show-{key}",
                )  # fmt: skip
                if (pid := _panel(shown)) is not None:
                    panels[key] = pid
    checkout, cart, every = (panels.get(k, missing("p")) for k in ("checkout", "cart", "all"))
    d_checkout = datasets.get("checkout", missing("d"))
    d_undrawn = datasets.get("undrawn", missing("d"))
    sel = f'{P}_fnd_http_requests_in_flight{{service="checkout"}}'
    scope = {"source": "default", "selector": sel, "start": "now-3h", "end": "now-5m",
             "step": "1m", "aggregation": "raw"}  # fmt: skip
    h1 = _get(await s.tool(
        "hypothesis_create",
        {"statement": "checkout in-flight requests rose in a burst", "scope": scope},
        id="hypothesis_create-checkout",
    ), "hypothesis") or missing("h")  # fmt: skip
    h2 = _get(await s.tool(
        "hypothesis_create", {"statement": "cart load drove the checkout burst"},
        id="hypothesis_create-cart",
    ), "hypothesis") or missing("h")  # fmt: skip
    h3 = _get(await s.tool(
        "hypothesis_create", {"statement": "the network was slow"}, id="hypothesis_create-vague"
    ), "hypothesis") or missing("h")  # fmt: skip

    async def fc(sid: str, **args: Any) -> Any:
        return await s.tool("finding_create", args, id=f"finding_create-{sid}")

    f1 = _get(await fc(
        "panel",
        claim="checkout in-flight requests tripled for fifteen minutes",
        scope=scope,
        evidence=[{"kind": "panel", "panel": checkout}],
        hypotheses=[{"id": h1, "stance": "for"}],
    ), "finding") or missing("f")  # fmt: skip
    f2 = _get(await fc(
        "flat-scope",
        claim="cart in-flight stayed flat",
        source="default",
        selector=f'{P}_fnd_http_requests_in_flight{{service="cart"}}',
        range=["now-3h", "now-5m"],
        step="1m",
        evidence=cart,
    ), "finding") or missing("f")  # fmt: skip
    await fc("dataset-id", claim="checkout load rose", scope=scope, evidence=d_checkout)
    await fc(
        "ids-text", claim="checkout load rose", scope=scope, evidence=f"{checkout}, {checkout}"
    )
    await fc("dataset-kind", claim="checkout load rose", scope=scope,
             evidence={"kind": "dataset", "id": d_checkout})  # fmt: skip
    await fc("refs-dict", claim="checkout load rose", scope=scope,
             evidence={"panel": [checkout], "dataset": d_checkout})  # fmt: skip
    await fc("json-text", claim="checkout load rose", scope=orjson.dumps(scope).decode(),
             evidence=orjson.dumps([{"kind": "panel", "panel": checkout}]).decode(),
             hypotheses=orjson.dumps({h1: "for"}).decode())  # fmt: skip
    await fc("legacy-link", claim="checkout load rose again", scope=scope,
             evidence=[checkout], hypothesis=h1, stance=" FOR ")  # fmt: skip
    await fc(
        "statistic",
        claim="checkout in-flight peaked near 20",
        scope=scope,
        evidence=[{"dataset": d_checkout, "name": "peak", "value": 19.5, "interval": [18, 21],
                   "method": "max over the window"}],
    )  # fmt: skip
    await fc(
        "statistic-unknown",
        claim="checkout in-flight averaged 7",
        scope=scope,
        evidence=[{"kind": "statistic", "dataset": d_checkout, "name": "mean", "value": 7,
                   "uncertainty_unknown": "yes", "method": "mean", "source": "common_cause"}],
    )  # fmt: skip
    await fc(
        "statistic-exact",
        claim="checkout had 360 samples",
        scope=scope,
        evidence=[{"kind": "statistic", "dataset": d_checkout, "name": "samples", "value": "360",
                   "exact": True, "method": "count", "params": {"n": 360}}],
    )  # fmt: skip
    await fc(
        "catalog-claim",
        claim="sources disagree on the unit",
        scope=scope,
        evidence=[{"metric": f"{P}_fnd_http_requests_in_flight", "field": "unit",
                   "origins": ["context", "pack"], "source": "default"}],
    )  # fmt: skip
    await fc(
        "answers",
        claim="checkout load is what the panel asked",
        scope=scope,
        evidence=[checkout],
        answers_panel=checkout,
        caveats=["short window"],
    )
    await fc("beyond-evidence", claim="checkout and cart both spiked", scope=scope,
             evidence=[checkout])  # fmt: skip
    await fc("scope-note", claim="checkout and cart both spiked", scope=scope,
             evidence=[checkout], scope_note="cart read off the dashboard")  # fmt: skip
    await fc("pooled", claim="checkout in-flight rose", scope=scope, evidence=[every])
    # refusals of shape and validation
    bad = {
        "no-evidence": {"evidence": []},
        "hypothesis-id": {"evidence": h1},
        "finding-id": {"evidence": f1},
        "code-id": {"evidence": {"kind": "code", "id": missing("c")}},
        "not-an-id": {"evidence": "the panel"},
        "undrawn-dataset": {"evidence": d_undrawn},
        "dataset-extra": {"evidence": {"kind": "dataset", "dataset": d_checkout, "name": "x"}},
        "ambiguous": {"evidence": {"foo": 1, "panel": checkout}},
        "kind-not-str": {"evidence": {"kind": 3}},
        "bad-kind": {"evidence": {"kind": "foo"}},
        "no-uncertainty": {"evidence": {"dataset": d_checkout, "name": "m", "value": 1,
                                        "method": "x"}},
        "p95-no-n": {"evidence": {"dataset": d_checkout, "name": "p95", "value": 1,
                                  "interval": [0, 2], "method": "x"}},
        "p99-small-n": {"evidence": {"dataset": d_checkout, "name": "latency p99", "value": 1,
                                     "interval": [0, 2], "method": "x", "params": {"n": 10}}},
        "median-q": {"evidence": {"dataset": d_checkout, "name": "a quantile", "value": 1,
                                  "interval": [0, 2], "method": "x"}},
        "exact-fraction": {"evidence": {"dataset": d_checkout, "name": "m", "value": 1.5,
                                        "exact": True, "method": "x"}},
        "interval-order": {"evidence": {"dataset": d_checkout, "name": "m", "value": 1,
                                        "interval": [2, 0], "method": "x"}},
        "interval-3": {"evidence": {"dataset": d_checkout, "name": "m", "value": 1,
                                    "interval": [0, 1, 2], "method": "x"}},
        "bad-values": {"evidence": {"kind": "statistic", "dataset": d_checkout, "name": "",
                                    "value": "abc", "exact": "maybe", "method": "",
                                    "params": [], "source": "luck", "extra": 1}},
        "no-method": {"evidence": {"dataset": d_checkout, "name": "m", "value": 1,
                                   "exact": True}},
        "claim-origins": {"evidence": {"kind": "claim", "source": "default", "metric": "m",
                                       "field": "unit", "origins": ["pack"]}},
        "panel-extra": {"evidence": {"kind": "panel", "panel": checkout, "note": "x"}},
        "missing-panel": {"evidence": missing("p")},
        "unknown-claim-metric": {"evidence": {"kind": "claim", "source": "default",
                                              "metric": "nope", "field": "unit",
                                              "origins": ["a", "b"]}},
        "unknown-dataset": {"evidence": {"dataset": missing("d"), "name": "m", "value": 1,
                                         "exact": True, "method": "x"}},
        "missing-hypothesis": {"evidence": [checkout], "hypotheses": [{"id": missing("h"),
                                                                        "stance": "for"}]},
        "missing-answers": {"evidence": [checkout], "answers_panel": missing("p")},
    }  # fmt: skip
    for sid, args in bad.items():
        await fc(sid, claim="checkout load rose", scope=scope, **args)
    for sid, sc in {
        "scope-missing": {"source": "default", "selector": sel},
        "scope-unknown": {**scope, "window": "1h"},
        "scope-twice": {**scope, "range": ["now-2h", "now-5m"]},
        "scope-bad-step": {**scope, "step": "0s"},
        "scope-order": {**scope, "start": "now-5m", "end": "now-3h"},
        "scope-baseline": {**scope, "baseline": ["now-6h", "now-4h"]},
        "scope-text": "checkout",
    }.items():
        await fc(sid, claim="checkout load rose", scope=sc, evidence=[checkout])
    await fc("flat-conflict", claim="checkout load rose", scope=scope, step="5m",
             evidence=[checkout])  # fmt: skip
    for sid, h in {
        "hyp-no-stance": [{"id": h1}],
        "hyp-bad-stance": [{"id": h1, "stance": "maybe"}],
        "hyp-map": {h1: "for", h3: "against"},
        "hyp-both": [{"id": h1, "stance": "for"}, {"id": h1, "stance": "against"}],
        "hyp-empty-id": [{"id": " ", "stance": "for"}],
    }.items():
        await fc(sid, claim="checkout load rose", scope=scope, evidence=[checkout], hypotheses=h)
    await fc("stance-alone", claim="checkout load rose", scope=scope, evidence=[checkout],
             stance="for")  # fmt: skip
    await fc("legacy-disagrees", claim="checkout load rose", scope=scope, evidence=[checkout],
             hypothesis=h1, stance="against", hypotheses=[{"id": h1, "stance": "for"}])  # fmt: skip
    await fc("empty-claim", claim="", scope=scope, evidence=[checkout])
    # linking after the fact and the hypothesis gates
    await s.tool("hypothesis_update", {"hypothesis": h2, "status": "refuted"},
                 id="hypothesis_update-refuted-no-finding")  # fmt: skip
    await s.tool("hypothesis_update",
                 {"hypothesis": h2, "link": [{"finding": f2, "stance": "against"}],
                  "status": "refuted"}, id="hypothesis_update-link-refuted")  # fmt: skip
    await s.tool("hypothesis_update", {"hypothesis": h2, "link": [{"finding": f2, "stance": "for"}]},
                 id="hypothesis_update-link-opposite")  # fmt: skip
    await s.tool("hypothesis_update",
                 {"hypothesis": h2, "link": [{"finding": f2, "stance": "against"}]},
                 id="hypothesis_update-link-again")  # fmt: skip
    await s.tool("hypothesis_update",
                 {"hypothesis": h2, "link": [{"finding": missing("f"), "stance": "against"}]},
                 id="hypothesis_update-link-missing")  # fmt: skip
    await s.tool("hypothesis_update", {"hypothesis": h1, "status": "supported"},
                 id="hypothesis_update-supported-no-alternatives")  # fmt: skip
    await s.tool("hypothesis_update", {"hypothesis": h3, "status": "supported",
                                       "alternatives_considered": "cart: flat"},
                 id="hypothesis_update-supported-vague")  # fmt: skip
    await s.tool("hypothesis_update", {"hypothesis": h1, "status": "supported",
                                       "alternatives_considered": f"{h2}, cart load: flat ({f2})"},
                 id="hypothesis_update-supported")  # fmt: skip
    # verdicts
    await s.post(f"/api/findings/{f2}/verdict", "/api/findings/{id}/verdict",
                 body={"verdict": "rejected", "comment": "wrong service"},
                 id="api-finding-verdict-rejected")  # fmt: skip
    await s.post(f"/api/findings/{f1}/verdict", "/api/findings/{id}/verdict",
                 body={"verdict": "accepted"}, id="api-finding-verdict")  # fmt: skip
    await s.post(f"/api/findings/{f1}/verdict", "/api/findings/{id}/verdict",
                 body={"verdict": "great"}, id="api-finding-verdict-bad")  # fmt: skip
    await s.post(f"/api/findings/{f1}/verdict", "/api/findings/{id}/verdict",
                 body={"verdict": "accepted", "comment": 3}, id="api-finding-verdict-comment")  # fmt: skip
    await s.post(f"/api/findings/{f1}/verdict", "/api/findings/{id}/verdict",
                 body={}, id="api-finding-verdict-missing")  # fmt: skip
    await s.post(f"/api/findings/{missing('f')}/verdict", "/api/findings/{id}/verdict",
                 body={"verdict": "accepted"}, id="api-finding-verdict-unknown")  # fmt: skip
    await s.tool("hypothesis_update", {"hypothesis": h2, "status": "inconclusive"},
                 id="hypothesis_update-inconclusive-rejected")  # fmt: skip
    await s.tool("hypothesis_update", {"hypothesis": h2, "status": "refuted"},
                 id="hypothesis_update-refuted-rejected")  # fmt: skip
    await s.tool("lesson_propose", {"text": "checkout bursts show in in-flight first",
                                    "scope": {"source": "default", "service": "checkout"},
                                    "evidence": [f1, checkout]}, id="lesson_propose-finding")  # fmt: skip
    # a scan contradicting a curated claim files a finding (69ix.48)
    await s.post(
        "/api/catalog/claims",
        body={"source": "default", "metric": f"{P}_fnd_http_requests_total", "field": "type",
              "value": "gauge"},
        id="api-catalog-claim-gauge",
    )  # fmt: skip
    await s.tool(
        "catalog_scan", {"metrics": [f"{P}_fnd_http_requests_total"], "window": "1h"},
        id="catalog_scan-contradiction",
    )  # fmt: skip
    await s.tool(
        "catalog_scan", {"metrics": [f"{P}_fnd_http_requests_total"], "window": "1h",
                         "refresh": True}, id="catalog_scan-contradiction-again",
    )  # fmt: skip
    await s.tool("workspace_get", id="workspace_get")
    await s.tool("graph_show", id="graph_show")
    await s.get("/api/workspace", id="api-workspace")
    await s.tool("workspace_activity", id="workspace_activity")
    await s.get("/api/events", params={"since": "0"}, id="events")


async def run_bindings_off(s: Session) -> None:
    """show_binding and panel groups (69ix.44, 69ix.42), TN_COMPUTE=off: confirmed RED, USE and
    Little's law bindings drawn as panel groups (the Little's law check needs compute, so its
    role is an error card here; without a concurrency role it is a gap), a binding_suggest
    proposal, matchers, the refusals, then a group reframed, closed and reopened by tool and
    route, and the workspace after. Self-contained, so its ids do not depend on the main session.
    Roles are fetched concurrently: steps from the first drawn group on compare ids up to a
    consistent renaming (tolerances.json)."""
    svc = f"{P}_svc"
    s.import_series(scenarios.red_use(svc, NOW - 5 * MIN))
    await s.tool("source_learn", {"source": "default"}, id="source_learn")

    async def show(sid: str, **args: Any) -> Any:
        return await s.tool("show_binding", args, id=f"show_binding-{sid}")

    red = {"kind": "RED", "key": f"{svc}:checkout"}
    await show("no-args")
    await show("unknown", kind="RED", key="nope")
    await show("unknown-suggestion", suggestion="s999")
    await show("unknown-source", source="elsewhere", kind="RED", key="nope")
    await s.tool("group_close", {"group": missing("pg")}, id="group_close-unknown")
    await s.tool("group_reopen", {"group": missing("pg")}, id="group_reopen-unknown")
    for action in ("close", "reopen", "reframe"):
        await s.post(
            f"/api/groups/{missing('pg')}/{action}", f"/api/groups/{{id}}/{action}",
            body={"start_ms": NOW - HOUR, "end_ms": NOW}, id=f"api-group-{action}-unknown",
        )  # fmt: skip

    def bind(sid: str, kind: str, key: str, join_on: list[str], **roles: str | None) -> Any:
        return s.tool(
            "catalog_bind",
            {"kind": kind, "key": key, "confidence": 0.8, "basis": "golden fixture",
             "join_on": join_on, "roles": roles},
            id=f"catalog_bind-{sid}",
        )  # fmt: skip

    await bind(
        "red", "RED", f"{svc}:checkout", ["service"], rate=f"{svc}_http_requests_total",
        errors=f"{svc}_http_requests_total", duration=f"{svc}_http_request_duration_seconds",
    )  # fmt: skip
    await bind(
        "use", "USE", f"{svc}:disk", ["instance"], utilization=f"{svc}_disk_utilization_ratio",
        saturation=f"{svc}_disk_queue_depth", errors=None,
    )  # fmt: skip
    littles = {
        "arrival_rate": f"{svc}_http_requests_total",
        "latency": f"{svc}_http_request_duration_seconds",
    }
    await bind(
        "littles", "littles_law", f"{svc}:littles", ["service"], **littles,
        concurrency=f"{svc}_http_requests_in_flight",
    )  # fmt: skip
    await bind(
        "littles-partial", "littles_law", f"{svc}:partial", ["service"], **littles,
        concurrency=None,
    )  # fmt: skip
    sug = await s.tool("binding_suggest", {"kind": "RED"}, id="binding_suggest")
    first = None
    if isinstance(sug, dict):
        items = sug.get("suggestions") or []
        if items and isinstance(items[0], dict):
            first = items[0].get("id")
    accepted = await s.tool(
        "binding_accept", {"id": first or "s1", "basis": "golden: accepted"}, id="binding_accept"
    )
    accepted_key = _get(accepted, "binding", "key") or "nope"
    await show("bad-matchers", **red, matchers={"bad-label": "x"})
    await show("bad-step", **red, step="0s")
    await show("bad-step-text", **red, step="soon")
    await show("bad-range", **red, start="now", end="now-1h")

    got = await show("red", **red, range="3h", error_matcher='code=~"5.."')
    await show("red-probe", **red, range="3h")
    await show("red-matchers", **red, range="2h", step="2m", matchers={"service": "checkout"})
    await show("use", kind="USE", key=f"{svc}:disk", range="3h")
    await show("littles", kind="littles_law", key=f"{svc}:littles", range="1h")
    await show("littles-partial", kind="littles_law", key=f"{svc}:partial", range="1h")
    await show("accepted", kind="RED", key=accepted_key, range="1h")
    await show("suggestion", suggestion=first or "s1", range="3h")
    await show("suggestion-key", suggestion=first or "s1", key="nope")

    group = _get(got, "group") or missing("pg")
    await s.post(
        f"/api/groups/{group}/reframe", "/api/groups/{id}/reframe",
        body={"start_ms": NOW - 2 * HOUR, "end_ms": NOW - 10 * MIN}, id="api-group-reframe",
    )  # fmt: skip
    for sid, body in (
        ("float", {"start_ms": NOW - 2 * HOUR, "end_ms": float(NOW)}),
        ("reversed", {"start_ms": NOW, "end_ms": NOW - HOUR}),
        ("bool", {"start_ms": True, "end_ms": NOW}),
        ("missing", {}),
    ):
        await s.post(
            f"/api/groups/{group}/reframe", "/api/groups/{id}/reframe", body=body,
            id=f"api-group-reframe-{sid}",
        )  # fmt: skip
    await s.tool("group_close", {"group": group}, id="group_close")
    await s.tool("group_close", {"group": group}, id="group_close-again")
    await s.tool("workspace_get", id="workspace_get-closed")
    await s.tool("group_reopen", {"group": group}, id="group_reopen")
    await s.tool("group_reopen", {"group": group}, id="group_reopen-again")
    await s.post(
        f"/api/groups/{group}/close", "/api/groups/{id}/close", body={}, id="api-group-close"
    )
    await s.get("/api/workspace", id="api-workspace-closed")
    await s.post(
        f"/api/groups/{group}/reopen", "/api/groups/{id}/reopen", body={}, id="api-group-reopen"
    )
    await s.post(
        f"/api/groups/{group}/reopen", "/api/groups/{id}/reopen", body={},
        id="api-group-reopen-again",
    )  # fmt: skip
    await s.tool("workspace_get", id="workspace_get")
    await s.get("/api/workspace", id="api-workspace")

    # a group of another workspace: the tools act on the bound one; a tab showing the new one
    # is refused the old one's group (409, naming where it is)
    await s.tool("workspace_create", {"title": "elsewhere"}, id="workspace_create")
    await s.tool("group_close", {"group": group}, id="group_close-foreign")
    await s.tool("group_reopen", {"group": group}, id="group_reopen-foreign")
    await s.post(
        f"/api/groups/{group}/close", "/api/groups/{id}/close", body={},
        id="api-group-close-foreign",
    )  # fmt: skip
    await s.post(
        f"/api/groups/{group}/reopen", "/api/groups/{id}/reopen", body={},
        id="api-group-reopen-foreign",
    )  # fmt: skip
    await s.tool("workspace_get", id="workspace_get-foreign")
    # binding_verdict is a model: with no compute attached it refuses (agent-only mode)
    await s.tool("binding_verdict", {**red, "range": "1h"}, id="binding_verdict-off")


# --- verdicts: binding_verdict (69ix.50) ------------------------------------------------------
async def run_verdicts(s: Session) -> None:
    """binding_verdict beyond the main session's one RED call (69ix.50): its refusals, a panel
    group judged (the roles' datasets are the group's panels'; its roles get verdict badges, seen
    in the workspace), USE, Little's law with and without concurrency (the model_check), a
    binding_suggest proposal and an asked reference scheme (the agent-only refusal is
    bindings_off's last step). Self-contained. Roles and reference windows are fetched concurrently: ids
    compare up to a consistent renaming (tolerances.json)."""
    svc = f"{P}_svc"
    s.import_series(scenarios.red_use(svc, NOW - 5 * MIN))
    await s.tool("source_learn", {"source": "default"}, id="source_learn")

    async def verdict(sid: str, **args: Any) -> Any:
        return await s.tool("binding_verdict", args, id=f"binding_verdict-{sid}")

    red = {"kind": "RED", "key": f"{svc}:checkout"}
    await verdict("no-args")
    await verdict("unknown", kind="RED", key="nope")
    await verdict("unknown-group", group=missing("pg"))
    await verdict("unknown-source", source="elsewhere", kind="RED", key="nope")
    await verdict("bad-reference", **red, reference="yesterday")
    await verdict("bad-alpha", **red, alpha=0.5)
    await verdict("bad-alpha-zero", **red, alpha=0)

    def bind(sid: str, kind: str, key: str, join_on: list[str], **roles: str | None) -> Any:
        return s.tool(
            "catalog_bind",
            {"kind": kind, "key": key, "confidence": 0.8, "basis": "golden fixture",
             "join_on": join_on, "roles": roles},
            id=f"catalog_bind-{sid}",
        )  # fmt: skip

    await bind(
        "red", "RED", f"{svc}:checkout", ["service"], rate=f"{svc}_http_requests_total",
        errors=f"{svc}_http_requests_total", duration=f"{svc}_http_request_duration_seconds",
    )  # fmt: skip
    await bind(
        "use", "USE", f"{svc}:disk", ["instance"], utilization=f"{svc}_disk_utilization_ratio",
        saturation=f"{svc}_disk_queue_depth", errors=None,
    )  # fmt: skip
    littles = {
        "arrival_rate": f"{svc}_http_requests_total",
        "latency": f"{svc}_http_request_duration_seconds",
    }
    await bind(
        "littles", "littles_law", f"{svc}:littles", ["service"], **littles,
        concurrency=f"{svc}_http_requests_in_flight",
    )  # fmt: skip
    await bind(
        "littles-partial", "littles_law", f"{svc}:partial", ["service"], **littles,
        concurrency=None,
    )  # fmt: skip
    await verdict("bad-range", **red, start="now", end="now-1h")
    await verdict("bad-step", **red, step="0s")
    await verdict("bad-profile", **red, reference="profile")
    await verdict("bad-tz", **red, reference="day", tz="Mars/Olympus")
    await verdict("red", **red, range="1h", error_matcher='code=~"5.."')
    await verdict("red-day", **red, range="1h", reference="day", tz="Europe/Berlin")
    await verdict(
        "red-matchers", **red, range="2h", step="2m", matchers={"service": "checkout"},
        alpha=0.1,
    )  # fmt: skip
    await verdict("use", kind="USE", key=f"{svc}:disk", range="1h")
    await verdict("littles", kind="littles_law", key=f"{svc}:littles", range="1h")
    await verdict("littles-partial", kind="littles_law", key=f"{svc}:partial", range="1h")
    sug = await s.tool("binding_suggest", {"kind": "RED"}, id="binding_suggest")
    first = None
    if isinstance(sug, dict):
        items = sug.get("suggestions") or []
        if items and isinstance(items[0], dict):
            first = items[0].get("id")
    await verdict("suggestion", suggestion=first or "s1", range="1h")

    got = await s.tool(
        "show_binding", {**red, "range": "1h", "error_matcher": 'code=~"5.."'},
        id="show_binding-red",
    )  # fmt: skip
    group = _get(got, "group") or missing("pg")
    # the group's own range, step and matchers: start/end given here are not used
    await verdict("group", group=group, start="now-6h")
    await s.tool("workspace_get", id="workspace_get")
    await s.get("/api/workspace", id="api-workspace")
    await s.tool("workspace_create", {"title": "elsewhere"}, id="workspace_create")
    await verdict("group-foreign", group=group)
    # show_binding's Little's law check with compute attached (69ix.60): check_littles_law over
    # the group's window, by join_on, drawn with the littles mark as the check role; without a
    # concurrency signal the check is a gap (compute or not)
    lit = await s.tool(
        "show_binding", {"kind": "littles_law", "key": f"{svc}:littles", "range": "1h"},
        id="show_binding-littles",
    )  # fmt: skip
    if pid := _get(lit, "roles", "check", "panel"):
        await s.get(f"/api/panels/{pid}/data", "/api/panels/{id}/data", id="panel-data-littles")
    await s.tool(
        "show_binding", {"kind": "littles_law", "key": f"{svc}:partial", "range": "1h"},
        id="show_binding-littles-partial",
    )  # fmt: skip


# --- context_off: repo context (69ix.45) ------------------------------------------------------
CTX_COLLECTOR = """\
receivers:
  otlp: {protocols: {grpc: {}}}
processors:
  metricstransform/rename:
    transforms:
      - include: http.server.duration
        action: update
        new_name: http.server.request.duration
        operations:
          - action: experimental_scale_value
            experimental_scale: 0.001
      - include: ^queue\\.(.*)$
        match_type: regexp
        action: update
        new_name: jobs.queue.$${1}
      - include: rpc.latency
        match_type: regexp
        operations: [{action: experimental_scale_value, experimental_scale: 1000}]
      - include: "(unclosed"
        match_type: regexp
        action: insert
        new_name: x
  transform:
    metric_statements:
      - context: metric
        statements:
          - set(unit, "s") where name == "http.server.duration"
          - set(name, "cache.hit.ratio") where metric.name == "cache.ratio"
          - delete_key(attributes, "x")
          - 42
exporters:
  prometheus:
    namespace: acme
  prometheusremotewrite/raw:
    endpoint: http://x
    add_metric_suffixes: false
  otlp: {endpoint: y}
service: {}
"""
CTX_RELABEL = """\
global: {scrape_interval: 15s}
scrape_configs:
  - job_name: app
    metric_relabel_configs:
      - source_labels: [__name__]
        regex: "app_(.*)"
        target_label: __name__
        replacement: "acme_${1}"
      - source_labels: [env]
        action: drop
        regex: dev
      - source_labels: __name__
        regex: "legacy_(?P<rest>.*)_total"
        target_label: __name__
        replacement: "shop_\\\\g<rest>_total"
      - {source_labels: [__name__], regex: "(", target_label: __name__}
  - job_name: other
remote_write:
  - url: http://rw
    write_relabel_configs:
      - {source_labels: [__name__], regex: "shop_(.*)_seconds", target_label: __name__, action: replace}
"""
# YAML 1.1 as safe_load reads it: on/off/yes/no booleans, 0o17 a string but 017 octal, 1:30
# sexagesimal, ~ null, a timestamp, anchors, aliases, merge keys, a duplicate key
CTX_YAML11 = """\
defaults: &defaults
  add_metric_suffixes: off
  namespace: base
exporters:
  prometheus:
    <<: *defaults
    namespace: on
  prometheus/octal: {namespace: 0o17, add_metric_suffixes: no}
  prometheus/int: {namespace: 017}
  prometheus/sexagesimal: {namespace: 1:30, add_metric_suffixes: No}
  prometheus/null: {namespace: ~}
  prometheus/when: {namespace: 2001-12-14t21:59:43.10-05:00}
  prometheus/dup: {namespace: first, namespace: second}
  prometheus/quoted: {namespace: "yes", add_metric_suffixes: "false"}
  prometheusremotewrite: *defaults
processors:
  transform:
    metric_statements:
      - statements: [!!str 1.5, [1, yes, ~, 1.5e+20, .inf], {a: 2001-12-14}, !!binary aGk=]
      - ~
"""
CTX_GO = """\
package metrics

var (
	requests = promauto.NewCounterVec(prometheus.CounterOpts{
		Namespace: "shop",
		Name:      "orders_total",
		Help:      "Orders placed.",
	}, []string{"code"})
	latency = promauto.NewHistogram(prometheus.HistogramOpts{
		Name:    "shop_checkout_seconds",
		Help:    "Checkout latency.",
		Buckets: []float64{\u0660.\u0665, 1, \uff12.5},
	})
)

func init() {
	meter.Float64Histogram("http.server.duration", metric.WithUnit("ms"), metric.WithDescription("Server latency."))
	meter.Int64UpDownCounter("queue.size", metric.WithUnit("{item}"), metric.WithDescription("Items queued."))
	meter.Float64Gauge("cache.ratio", metric.WithUnit("1"), metric.WithDescription("Cache hits."))
}
"""
CTX_PY = """\
from prometheus_client import Counter, Gauge, Histogram
NS = "app"
JOBS = Counter("jobs", "Jobs run.", namespace=NS)
LEGACY = Counter("legacy_refunds_total", "Refunds issued.")
DEPTH = Gauge(f"{NS}_depth", "dynamic")
meter = get_meter("x")
rpc = meter.create_histogram("rpc.latency", unit="ms", description="RPC latency.")
"""
CTX_JS = """\
const c = meter.createCounter('ui.clicks', { unit: '1', description: 'Clicks.' });
const d = meter.createHistogram(`ui.${x}`, {});
"""


def _dashboard(panels: list[str]) -> str:
    return '{"title": "Shop", "panels": [' + ", ".join(panels) + "]}"


CTX_DASH = _dashboard(
    [
        (
            '{"title": "Memory", "description": "Resident set.", "fieldConfig": {"defaults": {"unit":'
            ' "bytes"}}, "targets": [{"expr": "tn_ctx_memory_bytes"}]}'
        ),
        (
            '{"title": 12345678901234567890123, "yaxes": [{"format": "reqps"}], "targets": [{"expr":'
            ' "rate(acme_jobs_total[5m])"}, {"expr": "rate(acme_jobs_total{job=\\"a\\"}[1m])"}]}'
        ),
        (
            '{"type": "row", "panels": [{"title": "Nested", "description": "  Queue depth.  ",'
            ' "fieldConfig": {"defaults": {"unit": null}}, "yaxes": [null], "targets": [{"expr":'
            ' "shop_queue_depth"}, {"refId": "B"}]}], "title": NaN}'
        ),
        (
            '{"title": [1, "a"], "fieldConfig": {"defaults": {"unit": 7}}, "targets": [{"expr":'
            ' "tn_ctx_memory_bytes"}], "title": "Dup \\u00e9\\ud83d\\ude00"}'
        ),
        '{"title": "Two", "targets": [{"expr": "a_b"}, {"expr": "c_d"}]}',
        '"not a panel"',
        '{"title": "No targets", "targets": "x"}',
    ]
)
CTX_MD = """\
| Metric | Type | Description |
|---|---|---|
| `tn_ctx_memory_bytes` | gauge | Resident memory of the process. |
| `shop_orders_total` | counter | Orders, by code. |
"""


async def run_context_off(s: Session) -> None:
    """Repo context (69ix.45), TN_COMPUTE=off: catalog_context over collector and relabel YAML
    (YAML 1.1 scalars, anchors, merge keys, malformed files, values Python fails on), Python, Go
    and JavaScript sources, Grafana dashboards and markdown, dry runs and a write. Self-contained:
    its own series."""
    end = NOW - 5 * MIN
    pts = [(end - i * MIN, 1.0 + i % 7) for i in range(30)][::-1]
    for name in (
        "acme_http_server_request_duration_seconds_bucket",
        "acme_http_server_request_duration_seconds_sum",
        "acme_http_server_request_duration_seconds_count",
        "http_server_request_duration_bucket",
        "acme_jobs_total",
        "shop_orders_total",
        "shop_refunds_total",
        "shop_queue_depth",
        "acme_jobs_queue_size",
        "cache_hit_ratio",
        "tn_ctx_memory_bytes",
        "rpc_latency_milliseconds_bucket",
    ):
        labels = {"le": "1"} if name.endswith("_bucket") else {}
        s.import_series(exposition(name, labels, pts))
    await s.tool("source_learn", {"source": "default"}, id="source_learn")

    async def ctx(sid: str, files: list[tuple[str, str]], dry_run: bool = True) -> Any:
        return await s.tool(
            "catalog_context",
            {"files": [{"path": p, "text": t} for p, t in files], "dry_run": dry_run},
            id=f"catalog_context-{sid}",
        )

    await ctx("collector", [("otel/collector.yaml", CTX_COLLECTOR), ("server.go", CTX_GO)])
    await ctx("relabel", [("prometheus.yml", CTX_RELABEL), ("app.py", CTX_PY)])
    await ctx("yaml11", [("otel/edge.yaml", CTX_YAML11), ("server.go", CTX_GO)])
    await ctx(
        "malformed",
        [
            ("a.yaml", "a: [unclosed"),
            ("b.yml", "name: x\nreplicas: 3\n"),
            ("c.yaml", "- a\n- b\n"),
            ("d.yaml", "a:\n\tb: 1\n"),
            ("e.yaml", "a: *nope\n"),
            ("f.yaml", "a: !!foo x\n"),
            ("g.yaml", "a: 1\n---\nb: 2\n"),
            ("h.yaml", ""),
            ("i.yaml", "a: 'unterminated\n"),
            ("j.yml", "key: value\n  bad: indent\n"),
            ("k.yaml", 'a: "\\x"\n'),
            ("l.yaml", "? [a, b]\n: c\n"),
        ],
    )
    # where Python's own code fails on a value: the same error text
    await ctx("crash-processors-list", [("p.yaml", "processors: [a]\n")])
    await ctx("crash-int-key", [("p.yaml", "processors: {1: {}}\n")])
    await ctx("crash-iterate-int", [("p.yaml", "scrape_configs: 3\n")])
    await ctx("value-bad-date", [("p.yaml", "a: 2001-02-30\n")])
    await ctx("crash-bool-tag", [("p.yaml", "a: !!bool maybe\n")])
    await ctx(
        "crash-description",
        [("d.json", _dashboard(['{"description": 5, "targets": [{"expr": "shop_queue_depth"}]}']))],
    )
    await ctx(
        "crash-unit-list",
        [
            (
                "d.json",
                _dashboard(
                    [
                        '{"fieldConfig": {"defaults": {"unit": ["s"]}}, "targets": [{"expr": "shop_queue_depth"}]}'
                    ]
                ),
            )
        ],
    )
    await ctx("crash-nested-panels", [("d.json", _dashboard(['{"panels": 3}']))])
    await ctx(
        "sources",
        [
            ("app.py", CTX_PY),
            ("server.go", CTX_GO),
            ("web/ui.ts", CTX_JS),
            ("grafana/shop.json", CTX_DASH),
            ("grafana/empty.json", '{"panels": []}'),
            ("grafana/list.json", "[1, 2]"),
            ("grafana/bad.json", "{"),
            ("README.md", CTX_MD),
            ("main.rs", "fn main() {}"),
        ],
    )
    await ctx(
        "mixed",
        [
            ("otel/collector.yaml", CTX_COLLECTOR),
            ("prometheus.yml", CTX_RELABEL),
            ("app.py", CTX_PY),
            ("server.go", CTX_GO),
            ("grafana/shop.json", CTX_DASH),
            ("README.md", CTX_MD),
        ],
        dry_run=False,
    )
    for metric in (
        "acme_jobs_total",
        "acme_http_server_request_duration_seconds_sum",
        "tn_ctx_memory_bytes",
    ):
        await s.get(
            f"/api/catalog/default/{metric}",
            "/api/catalog/{source}/{metric}",
            id=f"api-catalog-{metric}",
        )
    await s.tool("workspace_activity", id="workspace_activity")


SESSIONS = {
    "main": (run, {}),
    "compute_off": (run_compute_off, {"TN_COMPUTE": "off"}),
    "ui_layer": (run_ui_layer, {"TN_COMPUTE": "off"}),
    "sources_query": (run_sources_query, {"TN_COMPUTE": "off"}),
    "catalog_y": (run_catalog_y, {"TN_COMPUTE": "off"}),
    "panel_ops": (run_panel_ops, {"TN_COMPUTE": "off"}),
    "lessons": (run_lessons, {"TN_COMPUTE": "off"}),
    "findings_off": (run_findings, {"TN_COMPUTE": "off"}),
    "bindings_off": (run_bindings_off, {"TN_COMPUTE": "off"}),
    "context_off": (run_context_off, {"TN_COMPUTE": "off"}),
    "verdicts": (run_verdicts, {}),
    "threads_off": (run_threads_off, {"TN_COMPUTE": "off"}),
    "tables_off": (run_tables_off, {"TN_COMPUTE": "off"}),
    "gaps": (run_gaps, GAPS_ENV),
    "code_tables": (run_code_tables, {}),
}
