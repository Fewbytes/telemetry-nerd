"""binding_suggest / binding_accept scenarios on the Python daemon (orjson only), for
rust/tn-mcp/tests/catalog_bindings_parity.rs: per world a discovery, claims written before the
calls, and every call's text.

Regenerate from the repository root:
    uv run python rust/tn-catalog/tests/gen/bindings_scenario.py . \
        rust/tn-mcp/tests/fixtures/catalog_bindings.json
"""

import asyncio
import sys
import tempfile
from pathlib import Path

import orjson
from mcp import Client

ROOT = Path(sys.argv[1]).resolve()
sys.path.insert(0, str(ROOT))
from telemetry_nerd.mcp.server import build_mcp
from telemetry_nerd.model.discovery import Discovery, MetricInfo
from tests.unit.fakes import FakeSource, make_service

FIX = ROOT / "tests" / "fixtures" / "packs"


def real(name):
    return orjson.loads((FIX / name).read_bytes())


def infos(meta, native):
    return [
        MetricInfo(n, e[0]["type"], e[0]["help"] or None, e[0]["unit"] or None)
        for n, e in meta.items()
    ], {
        n: ("native" if n in native else "classic")
        for n, e in meta.items()
        if e[0]["type"] == "histogram"
    }


def discovery(*metas, native=("traces_spanmetrics_latency",)):
    ms, hs = [], {}
    for m in metas:
        i, h = infos(m, native)
        ms += i
        hs |= h
    return Discovery(tuple(ms), (), hs, None, 1.0, (), False)


def synthetic(*specs):
    ms = [MetricInfo(n, t, None, None) for n, t in specs]
    return Discovery(
        tuple(ms), (), {n: "classic" for n, t in specs if t == "histogram"}, None, 1.0, (), False
    )


def dump_disc(d):
    return {
        "metrics": [[m.name, m.type, m.help, m.unit] for m in d.metrics],
        "histograms": d.histograms,
        "caveats": list(d.caveats),
        "naming": d.naming,
    }


S = "default"
ACCEPT_HTTP = {
    "source": S,
    "id": "littles_law:otel_http",
    "basis": "checked names",
    "key": "http.server",
}
WORLDS = {
    "play": (
        discovery(
            real("play_otel_metadata.json"),
            real("play_k8s_metadata.json"),
            real("wikimedia_node_metadata.json"),
        ),
        [],
        [
            ("binding_suggest", {"limit": 100}),
            ("binding_suggest", {}),
            ("binding_suggest", {"kind": "RED", "limit": 100}),
            ("binding_suggest", {"kind": "USE", "limit": 100}),
            ("binding_suggest", {"kind": "littles_law", "key": "spanmetrics"}),
            ("binding_suggest", {"kind": "RED", "key": "checkout", "limit": 100}),
            ("binding_suggest", {"kind": "RED", "key": "http.server"}),
            ("binding_suggest", {"kind": "USE", "key": "k8s:container-cpu"}),
            ("binding_suggest", {"kind": "USE", "key": "k8s:container-memory"}),
            ("binding_suggest", {"kind": "SLO"}),
            ("binding_suggest", {"limit": 0}),
            ("binding_suggest", {"kind": "littles_law", "key": "http.server"}),
            ("binding_accept", ACCEPT_HTTP),
            ("catalog_relations", {}),
            ("binding_suggest", {"kind": "littles_law", "key": "http.server"}),
            (
                "binding_accept",
                {
                    "source": S,
                    "id": "RED:otel_http",
                    "basis": "b",
                    "overrides": {"duration": "node_load1"},
                },
            ),
            (
                "binding_accept",
                {"source": S, "id": "RED:otel_http", "basis": "b", "overrides": {"nope": None}},
            ),
            (
                "binding_accept",
                {
                    "source": S,
                    "id": "RED:otel_http",
                    "basis": "ms histogram",
                    "overrides": {"duration": "http_server_duration_milliseconds", "errors": None},
                },
            ),
            ("binding_accept", {"source": S, "id": "RED:nope", "basis": "b"}),
            ("binding_accept", {"source": S, "id": "USE:node_cpu", "basis": " "}),
            (
                "binding_accept",
                {"source": S, "id": "USE:node_cpu", "basis": "cpu", "confidence": 0.95},
            ),
            (
                "binding_accept",
                {
                    "source": S,
                    "id": "USE:node_cpu",
                    "basis": "cpu",
                    "confidence": 0.5,
                    "join_on": ["instance", "cpu"],
                },
            ),
            ("binding_suggest", {"kind": "USE", "key": "node:cpu"}),
            ("binding_suggest", {"key": "nothing-here"}),
            ("catalog_relations", {}),
        ],
    ),
    "play_context": (
        discovery(real("wikimedia_node_metadata.json")),
        [
            (
                "node_cpu_seconds_total",
                "description",
                "CPU seconds",
                "context",
                0.6,
                "docs: METRICS.md:1",
            ),
        ],
        [("binding_suggest", {"kind": "USE", "limit": 100})],
    ),
    "play_context_code": (
        discovery(real("wikimedia_node_metadata.json")),
        [
            (
                "node_cpu_seconds_total",
                "description",
                "CPU seconds",
                "context",
                0.6,
                "docs: METRICS.md:1",
            ),
            (
                "node_cpu_seconds_total",
                "type",
                "counter",
                "context",
                0.7,
                "code: node_exporter.py:2",
            ),
        ],
        [("binding_suggest", {"kind": "USE", "limit": 100})],
    ),
    "span_ms_otel": (
        synthetic(
            ("traces_span_metrics_calls_total", "counter"),
            ("traces_span_metrics_duration_milliseconds", "histogram"),
        ),
        [],
        [("binding_suggest", {"kind": "RED"}), ("binding_suggest", {})],
    ),
    "span_ms_alloy": (
        synthetic(
            ("traces_spanmetrics_calls_total", "counter"),
            ("traces_spanmetrics_duration_milliseconds", "histogram"),
        ),
        [],
        [("binding_suggest", {"kind": "RED"})],
    ),
    "span_bare": (
        synthetic(("calls_total", "counter"), ("duration_milliseconds", "histogram")),
        [],
        [("binding_suggest", {"kind": "RED"}), ("binding_suggest", {"limit": 50})],
    ),
    "generic": (
        synthetic(
            ("shop_requests_total", "counter"),
            ("shop_request_errors_total", "counter"),
            ("shop_request_duration_seconds", "histogram"),
            ("shop_request_duration_quantiles", "summary"),
            ("shop_requests_in_flight", "gauge"),
            ("billing_requests_total", "counter"),
            ("billing_request_latency_seconds", "summary"),
            ("up", "gauge"),
            ("my_http_client_requests_total", "counter"),
            ("my_http_server_request_duration_seconds", "histogram"),
            ("x_http_requests_total", "counter"),
            ("x_handler_latency_milliseconds", "histogram"),
        ),
        [],
        [
            ("binding_suggest", {"limit": 100}),
            ("binding_suggest", {"kind": "RED", "key": "shop"}),
            ("binding_suggest", {"kind": "RED", "key": "app"}),
            ("binding_suggest", {"kind": "USE"}),
            ("binding_suggest", {"kind": "USE", "key": "zzz"}),
            ("binding_accept", {"source": S, "id": "RED:app:shop", "basis": "shop", "key": "shop"}),
            ("binding_suggest", {"kind": "RED", "key": "shop"}),
        ],
    ),
    "part_of": (
        synthetic(
            ("api_requests_total", "counter"),
            ("api_request_duration_seconds", "histogram"),
            ("api_bad_responses_total", "counter"),
            ("api_5xx_total", "counter"),
        ),
        [],
        [
            ("binding_suggest", {"kind": "RED"}),
            (
                "catalog_relate",
                {
                    "source": S,
                    "claims": [
                        {
                            "subject": "api_5xx_total",
                            "kind": "part_of",
                            "object": "api_requests_total",
                            "confidence": 0.8,
                            "basis": "5xx are requests",
                        }
                    ],
                },
            ),
            ("binding_suggest", {"kind": "RED"}),
            ("binding_suggest", {"kind": "littles_law"}),
        ],
    ),
    "classic_base": (
        Discovery(
            (
                MetricInfo("shop_requests_total", "counter"),
                *(
                    MetricInfo("shop_request_duration_seconds" + s)
                    for s in ("_bucket", "_sum", "_count")
                ),
            ),
            (),
            {"shop_request_duration_seconds": "classic"},
            None,
            1.0,
            (),
            False,
        ),
        [],
        [("binding_suggest", {"limit": 100})],
    ),
    "ecs": (
        Discovery(
            tuple(
                MetricInfo(n)
                for n in (
                    "event.duration",
                    "http.response.status_code",
                    "event.outcome",
                    "service.name",
                    "url.path",
                )
            ),
            (),
            {},
            None,
            1.0,
            ("cardinality_unavailable",),
            False,
            naming="fields",
        ),
        [],
        [
            ("binding_suggest", {"limit": 100}),
            ("binding_suggest", {"kind": "littles_law", "key": "ecs.http"}),
        ],
    ),
}


async def run(name, disc, claims, calls):
    tmp = Path(tempfile.mkdtemp())
    svc = make_service(tmp, FakeSource(name=S, discovery=disc))
    mcp = build_mcp(svc, "http://x")
    out = []
    async with Client(mcp) as c:
        await c.call_tool("source_learn", {"source": S})
        for metric, field, value, origin, conf, cite in claims:
            svc.ws.catalog_claim(
                S, metric, field, value, origin, "claude", confidence=conf, citation=cite
            )
        for tool, args in calls:
            r = await c.call_tool(tool, args)
            out.append(
                {
                    "tool": tool,
                    "args": args,
                    "is_error": bool(r.is_error),
                    "text": r.content[0].text,
                }
            )
    return {
        "name": name,
        "discovery": dump_disc(disc),
        "claims": [list(x) for x in claims],
        "calls": out,
    }


async def main():
    worlds = [await run(n, *w) for n, w in WORLDS.items()]
    Path(sys.argv[2]).write_bytes(orjson.dumps({"worlds": worlds}, option=orjson.OPT_INDENT_2))


asyncio.run(main())
