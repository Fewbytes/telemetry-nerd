"""catalog_context scenario on the Python daemon: every call's text (orjson only), the events and
catalog.db, for tn-mcp/tests/catalog_context_parity.rs.

Regenerate from the repository root:
    uv run python rust/tn-catalog/tests/gen/context_scenario.py . \
        rust/tn-mcp/tests/fixtures/catalog_context_scenario.json <scratch>/context_catalog.db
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
from tests.unit.test_context_extract import DASH, GO, JS, MD, PY

OUT = Path(sys.argv[2]).resolve()

INFOS = [
    ("shop_http_requests_total", "counter", "requests", None),
    ("shop_queue_depth", "gauge", None, None),
    ("latency_seconds_bucket", None, None, None),
    ("latency_seconds_sum", None, None, None),
    ("latency_seconds_count", None, None, None),
    ("build_info", "gauge", None, None),
    ("payload_bytes_sum", None, None, None),
    ("shop_memory_bytes", "gauge", None, None),
    ("app_requests_total", "counter", None, None),
    ("app_queue_depth", "gauge", None, None),
    ("lat_bucket", None, None, None),
    ("node_filesystem_avail_bytes", "gauge", None, None),
    ("queue_wait_seconds", "gauge", None, "milliseconds"),
    ("http_server_requests_total", "counter", None, None),
    ("http_server_duration_seconds_bucket", None, None, None),
    ("http_server_duration_seconds", None, None, None),
    ("queue_size", None, None, None),
    ("process_memory_bytes", None, None, None),
    ("orders_placed_total", "counter", None, None),
    ("checkout_duration_milliseconds_bucket", None, None, None),
    ("jobs_done_total", "counter", None, None),
    ("job_duration_seconds_bucket", None, None, None),
    ("queue_depth", "gauge", "Items waiting.", None),
    ("request_duration_seconds_bucket", None, None, None),
    ("request_duration_seconds", None, None, None),
    ("x_escaped_total", None, None, None),
    ("raw_go_total", None, None, None),
    ("tick_total", None, None, None),
    ("deep_calls", None, None, None),
    ("weird_name", None, None, None),
    ("md_rows_total", None, None, None),
    ("crlf_gauge", None, None, None),
    ("panel_metric", None, None, None),
]

PY_EDGE = '''"""Edge cases: escapes, concatenation, decorators, nested calls, comprehensions."""
from prometheus_client import Counter, Gauge, Histogram, Summary
import prometheus_client as pc

NAME = "x_" "escaped"
HELP = "Tab\\there, \\x41 \\u00e9 \\101" if False else 'Tab\\there, \\x41 \\u00e9'
X = Counter(NAME, HELP)
TICK = pc.Counter(name="tick", documentation="Ticks\\n with a newline.\\n", unit="")


@decorate(Gauge("deco_gauge", "In a decorator."))
def handler(a, b=Gauge("default_gauge", "In a default."), *args, k: int = 3, **kw) -> Gauge("ret", "r"):
    return [Gauge(n, "comprehension") for n in names if n]


class Metrics(Base, metaclass=Meta):
    DEEP = Gauge("deep_calls", "Deep: " "concatenated.", ["a", "b"], subsystem=None)
    H = Histogram("weird_name", r"raw \\d string", buckets=[True, 1, 2.5e0, 0x10, float("inf"), math.inf, INF])
    S = Summary("s", "s", buckets=[1, -1])
    B = Histogram("b", "b", buckets=[1, "2"])
    L = Gauge("labels", "l", labelnames=("x", NAME), namespace="ns")
    M = Gauge("labels2", "l", ["x", 3])
    D = Gauge(*names)
    E = Gauge("e", **opts)
    lam = lambda: Gauge("in_lambda", "l")
    with open(x) as f, ctx() as (a, b):
        while True:
            try:
                Gauge("in_try", "t")
            except (ValueError, TypeError) as e:
                Gauge("in_except", "e")
            else:
                pass
            finally:
                Counter("in_finally", "f")
            if a:
                Counter("in_if", "i")
            elif b:
                Counter("in_elif", "i")
            else:
                Counter("in_else", "i")
    async def co(self):
        async with lock:
            await Gauge("awaited", "a").set(1)
        async for i in gen():
            yield Gauge("yielded", "y")
    g = (Gauge(i, "gen") for i in range(3))
    d = {k: Gauge("dict_comp", "d") for k in ks}
    s = {Gauge("set_elt", "s"), *more}
    dd = {"k": Gauge("dict_val", "d"), **rest}
    sl = arr[Gauge("slice", "s"):2, ::3]
    w = (y := Gauge("walrus", "w"))
    t = Gauge("unpack", "u"), *rest
    print(f"{x!r:>10} {y=}", Gauge(f"{NAME}_dyn", "dynamic"))
    x: int = Gauge("annotated", "a")
    x += Counter("augmented", "a")
    del a[0], b.c
    assert Gauge("asserted", "a"), Gauge("assert_msg", "m")
    raise Gauge("raised", "r") from Gauge("cause", "c")
global_ = not Gauge("negated", "n") or -Gauge("neg", "n") ** 2 if Gauge("cond", "c") else ~Gauge("inv", "i")
chain = a < Gauge("cmp", "c") <= b is not None in c not in d
'''

PY_OTEL = """
meter = get_meter("x")
a = meter.create_counter("http.server.requests", unit="1", description="Requests.")
b = meter.create_histogram("http.server.duration", unit="s", description="Latency.")
c = meter.create_up_down_counter("queue.size", unit="{item}", description="Items.")
d = meter.create_gauge(name="process.memory", unit="By", description="Resident memory.")
e = meter.create_counter(dynamic_name)
f = meter.create_observable_gauge("obs.g", callbacks=[cb], unit="ms")
g = meter.create_thing("not.an.instrument")
"""

GO_EDGE = """
package m

var a = prometheus.NewCounter(prometheus.CounterOpts{Name: `raw_go_total`, Help: "Raw \\"quoted\\" help."})
var b = promauto.With(reg).NewGaugeVec(prometheus.GaugeOpts{Namespace: ns, Name: "dyn_ns"}, []string{"l"})
var c = xprometheus.NewGauge(prometheus.GaugeOpts{Name: "not_matched"})
var d = prometheus.NewSummary(prometheus.SummaryOpts{Name: "sum_go", Help: "s", Objectives: map[float64]float64{0.5: 0.05}})
var e = prometheus.NewHistogram(prometheus.HistogramOpts{Name: "h_go", Buckets: []float64{-1, 2.5, 1e3, 1e-2}})
var f = prometheus.NewCounter(prometheus.CounterOpts{
	Name: "unterminated"
func g() {
	meter.Float64ObservableGauge("obs.gauge", metric.WithUnit("By"))
	meter.Int64UpDownCounter("updown", metric.WithDescription("Up \\"and\\" down."))
}
"""

JS_EDGE = """
const a = meter.createCounter('tick', { unit: "1", description: 'Ticks.' });
const b = meter.createUpDownCounter("ud", {description: "it's", unit: 'ms"});
const c = meter.createHistogram(`plain.tpl`, {
  description: "Multi \\" escaped",
  unit: "s",
});
const d = meter.createGauge(name);
const e = foo.createObservableCounter("obs.c", {xunit: "s", unit : 'By'});
"""

MD_EDGE = (
    "| Name | Kind | Notes | More |\r\n"
    "|:--|--:|---|---|\r\n"
    "| `md_rows_total` | COUNTER | short | the longest cell here |\r\n"
    "| crlf_gauge | gauge | same | size |\r\n"
    "  | `panel_metric` | Histogram |  |\r\n"
    "| md_rows_total | summary | x |\n"
    "| ---- |\n"
    "|\n"
    "| weird_name | gauge | tie1 | tie2 |\x0b| deep_calls | gauge |\u2028| `queue_depth` | gauge | Docs say. |"
)


def dash(panels):
    return orjson.dumps({"panels": panels}).decode()


DASH_INGEST = dash(
    [
        {
            "title": "Memory",
            "description": "Resident memory.",
            "fieldConfig": {"defaults": {"unit": "bytes"}},
            "targets": [{"expr": "shop_memory_bytes"}],
        },
        {
            "title": "Rate",
            "fieldConfig": {"defaults": {"unit": "reqps"}},
            "targets": [{"expr": "rate(shop_http_requests_total[5m])"}],
        },
        {
            "title": "Plain reqps",
            "fieldConfig": {"defaults": {"unit": "reqps"}},
            "targets": [{"expr": "app_requests_total"}],
        },
        {
            "title": "Mixed",
            "fieldConfig": {"defaults": {"unit": "s"}},
            "targets": [{"expr": "shop_queue_depth"}, {"expr": "app_queue_depth"}],
        },
        {
            "title": "Aggregated",
            "fieldConfig": {"defaults": {"unit": "s"}},
            "targets": [{"expr": "sum(shop_queue_depth)"}],
        },
        {
            "title": "Unknown unit",
            "fieldConfig": {"defaults": {"unit": "short"}},
            "targets": [{"expr": "app_queue_depth"}],
        },
    ]
)

DASH_EDGE = dash(
    [
        {
            "title": 7,
            "description": "  Seven.  ",
            "yaxes": [{"format": "percentunit"}],
            "targets": [{"expr": "panel_metric"}],
        },
        {
            "title": True,
            "fieldConfig": {"defaults": {"unit": None}},
            "yaxes": [None],
            "targets": [{"expr": "panel_metric"}],
        },
        {"title": None, "fieldConfig": {}, "targets": "not a list"},
        {
            "type": "row",
            "panels": [
                {
                    "title": "Nested",
                    "fieldConfig": {"defaults": {"unit": "µs"}},
                    "targets": [{"expr": 'deep_calls{a="b"}'}, {"expr": "deep_calls"}],
                },
                {"title": "Not here", "description": 5, "targets": [{"expr": "ghost_metric"}]},
                "not a panel",
            ],
        },
        {
            "title": "Rate bytes",
            "description": "ignored for a rate",
            "fieldConfig": {"defaults": {"unit": "Bps"}},
            "targets": [{"expr": "irate(x_escaped_total[1m])"}, {"exprx": "nothing"}, 3],
        },
        {
            "title": "Odd unit",
            "fieldConfig": {"defaults": {"unit": 12}},
            "targets": [{"expr": "tick_total"}],
        },
    ]
)

CALLS = [
    ("catalog_context", {"files": [{"path": "app/metrics.py", "text": PY}], "dry_run": True}),
    ("catalog_context", {"files": []}),
    ("catalog_context", {"files": [{"path": "a.py"}]}),
    ("catalog_context", {"files": [{"path": "a.py", "text": "x"}] * 51}),
    (
        "catalog_context",
        {
            "files": [
                {"path": "weird.rs", "text": "fn main() {}"},
                {"path": "Makefile", "text": "all:"},
                {"path": "e.json", "text": "[]"},
                {"path": "n.JSON", "text": "not json"},
                {"path": "p.json", "text": '{"panels": 3}'},
                {"path": "dir.v2/file", "text": ""},
            ]
        },
    ),
    ("catalog_context", {"files": [{"path": "app/metrics.py", "text": PY}]}),
    ("catalog_context", {"files": [{"path": "app/metrics.py", "text": PY}]}),
    (
        "catalog_context",
        {
            "files": [
                {"path": "metrics.go", "text": GO},
                {"path": "README.md", "text": MD},
                {
                    "path": "app.py",
                    "text": 'from prometheus_client import Counter\nC = Counter("requests", "From code.", namespace="app")\n',
                },
            ]
        },
    ),
    (
        "catalog_context",
        {
            "files": [
                {"path": "otel.py", "text": PY_OTEL},
                {"path": "src/metrics.ts", "text": JS},
                {"path": "d.json", "text": DASH},
            ]
        },
    ),
    ("catalog_context", {"files": [{"path": "dash.json", "text": DASH_INGEST}]}),
    (
        "catalog_context",
        {
            "files": [
                {"path": "edge.py", "text": PY_EDGE},
                {"path": "edge.go", "text": GO_EDGE},
                {"path": "edge.mjs", "text": JS_EDGE},
                {"path": "EDGE.Markdown", "text": MD_EDGE},
                {"path": "edge.json", "text": DASH_EDGE},
            ],
            "dry_run": True,
        },
    ),
    (
        "catalog_context",
        {
            "files": [
                {"path": "edge.py", "text": PY_EDGE},
                {"path": "edge.go", "text": GO_EDGE},
                {"path": "edge.mjs", "text": JS_EDGE},
                {"path": "EDGE.Markdown", "text": MD_EDGE},
                {"path": "edge.json", "text": DASH_EDGE},
            ]
        },
    ),
    # disagreements with declared facts: a dry run reports no findings and files none
    (
        "catalog_context",
        {
            "files": [
                {
                    "path": "q.py",
                    "text": 'from prometheus_client import Gauge\nG = Gauge("http_requests_total", "Requests.", namespace="shop")\n',
                },
                {
                    "path": "w.py",
                    "text": 'from prometheus_client import Gauge\nG = Gauge("queue_wait", "Wait.", unit="seconds")\n',
                },
                {
                    "path": "d.json",
                    "text": dash(
                        [
                            {
                                "title": "P",
                                "fieldConfig": {"defaults": {"unit": "s"}},
                                "targets": [{"expr": "node_filesystem_avail_bytes"}],
                            }
                        ]
                    ),
                },
            ],
            "dry_run": True,
        },
    ),
    ("catalog_context", {"files": [{"path": "app/metrics.py", "text": PY}], "source": "nope"}),
    (
        "catalog_context",
        {
            "files": [
                {"path": "junk.py", "text": "'" * 50},
                {"path": "empty.py", "text": ""},
                {"path": "junk.go", "text": "Counter("},
                {"path": "junk.js", "text": "\x00\x01"},
                {"path": "junk.md", "text": "'" * 50},
            ]
        },
    ),
    ("catalog_get", {"metric": "shop_queue_depth"}),
    ("catalog_get", {"metric": "app_requests_total"}),
    ("catalog_get", {"metric": "panel_metric"}),
]


async def main():
    ms = [MetricInfo(*i) for i in INFOS]
    d = Discovery(tuple(ms), (), {}, None, 1.0, (), False)
    svc = make_service(Path(sys.argv[3]).resolve().parent, FakeSource(name="default", discovery=d))
    mcp = build_mcp(svc, "http://x")
    out = []
    async with Client(mcp) as c:
        await c.call_tool("source_learn", {"source": "default"})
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
    events = [
        {"type": e.type, "actor": e.actor, "object_id": e.object_id, "payload": e.payload}
        for e in svc.ws.log.since(0)
    ]
    target = Path(sys.argv[3]).resolve()
    target.unlink(missing_ok=True)
    svc.ws.catalog.connection.execute(f"VACUUM catalog INTO '{target}'")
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
        keep = rows if t == "catalog_claims" else []
        tables[t] = {
            "count": len(rows),
            "sha256": hashlib.sha256(orjson.dumps(rows)).hexdigest(),
            "rows": keep,
        }
    con.close()
    OUT.write_bytes(
        orjson.dumps(
            {"infos": INFOS, "calls": out, "events": events, "tables": tables},
            option=orjson.OPT_INDENT_2,
        )
    )


asyncio.run(main())
