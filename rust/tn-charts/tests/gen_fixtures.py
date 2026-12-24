# ruff: noqa: B023
"""Fixtures for rust/tn-charts: Python's outputs over varied inputs (orjson only).

Run: uv run python rust/tn-charts/tests/gen_fixtures.py rust/tn-charts/tests/fixtures
"""

import math
import random
import sys
from pathlib import Path

import orjson
import polars as pl
from pydantic import ValidationError

from telemetry_nerd.charts import (
    cautious,
    context_lines,
    derived_bounds,
    indexed,
    mergeability,
    name_facts,
    series_cut,
    spec,
    unit_check,
    units,
    ycontext,
    yview,
)
from telemetry_nerd.charts.dataview import SignalViews, offered_views
from telemetry_nerd.charts.name_facts import Facts, facts_from_name
from telemetry_nerd.model.series import BUCKET_SCHEMA

OUT = Path(sys.argv[1])
OUT.mkdir(parents=True, exist_ok=True)
rng = random.Random(69)


def enc(x):
    """NaN/inf as strings (orjson writes them as null)."""
    if isinstance(x, float):
        if math.isnan(x):
            return "NaN"
        if math.isinf(x):
            return "inf" if x > 0 else "-inf"
        return x
    if isinstance(x, dict):
        return {k: enc(v) for k, v in x.items()}
    if isinstance(x, (list, tuple)):
        return [enc(v) for v in x]
    return x


def write(name, data):
    b = orjson.dumps(data)
    assert len(b) < 2_000_000, (name, len(b))
    (OUT / f"{name}.json").write_bytes(b)
    print(name, len(b))


def facts_d(f: Facts):
    return {
        "unit": f.unit,
        "type": f.type,
        "unit_provenance": f.unit_provenance,
        "statistic": f.statistic,
    }


def errs(e: ValidationError):
    return [{"loc": list(x["loc"]), "type": x["type"], "msg": x["msg"]} for x in e.errors()]


def catch(f):
    try:
        return {"ok": f()}
    except ValueError as e:  # ValidationError is a ValueError
        if isinstance(e, ValidationError):
            return {"validation": errs(e)}
        return {"err": str(e)}


# ---------------------------------------------------------------- names
BASES = [
    "http_requests",
    "tn_demo_latency",
    "node_memory_MemAvailable",
    "cpu_usage",
    "up",
    "queue_depth",
    "rpc.server.duration",
    "traces_spanmetrics_latency",
    "x",
    "a.b.c",
    "error_rate",
    "api_p99",
    "p99",
    "lat_p999",
    "lat_p1000",
    "lat_xp99",
    "temp",
    "disk_io",
]
SUFFIXES = [
    "",
    "_seconds",
    "_milliseconds",
    "_microseconds",
    "_nanoseconds",
    "_bytes",
    "_hertz",
    "_watts",
    "_joules",
    "_volts",
    "_amperes",
    "_celsius",
    "_ratio",
    "_percent",
    "_total",
    "_count",
    "_sum",
    "_bucket",
    "_seconds_total",
    "_seconds_sum",
    "_seconds_bucket",
    "_seconds_count",
    "_bytes_total",
    "_count_total",
    "_sum_total",
    "_bucket_total",
    "_p99",
    "_p95",
    ".seconds",
    "_info",
    "_created",
]
NAMES = sorted(
    {b + s for b in BASES for s in SUFFIXES}
    | {
        "traces_spanmetrics_latency",
        "traces.spanmetrics.latency",
        "",
        "_total",
        "_count",
        "p5",
        "a_p",
        "_p12",
    }
)
write(
    "names",
    [
        {
            "name": n,
            "facts": facts_d(facts_from_name(n)),
            "name_unit": list(name_facts.name_unit(n.replace(".", "_"))),
        }
        for n in NAMES
    ],
)

# ---------------------------------------------------------------- mergeability
STATS = [
    "count",
    "count_below",
    "sum",
    "min",
    "max",
    "mean",
    "ratio",
    "median",
    "percentile",
    "truncated_mean",
    "mad",
    "iqr",
    "bogus",
    "",
]
OPS = [
    "sum",
    "avg",
    "min",
    "max",
    "count_weighted_mean",
    "ratio_of_sums",
    "sum_over_time",
    "max_over_time",
    "avg_over_time",
    "count_over_time",
    "quantile",
    "median_over_time",
    "stddev",
    "x'y",
]
rows = []
for st in STATS:
    for op in OPS:
        for ov in (False, True):
            r = catch(lambda: mergeability.check_aggregation(st, op, override=ov))
            if "ok" in r:
                c = r["ok"]
                r = {"ok": {"forbidden": c.forbidden, "reason": c.reason, "caveat": c.caveat}}
            rows.append({"statistic": st, "op": op, "override": ov, **r})
write(
    "mergeability",
    {
        "checks": rows,
        "kinds": [{"statistic": s, **catch(lambda: mergeability.mergeability(s))} for s in STATS],
        "normalize": {op: mergeability.normalize_op(op) for op in OPS},
    },
)

# ---------------------------------------------------------------- units
CATALOG = {
    "app_requests_total": Facts("count", "counter", "source-metadata", None),
    "app_depth": Facts(None, "gauge", None, None),
    "app_hit_ratio": Facts("ratio", None, "claude", None),
    "app_latency_p99": Facts("s", "gauge", "pack", "percentile"),
    "app_latency_median": Facts("ms", None, "user", "median"),
    "app_mean_ms": Facts("ms", "gauge", "user", "mean"),
    "app_odd": Facts(None, None, None, "weird"),
    "app_bytes": Facts("B", "gauge", "", None),
    "my_counter": Facts("count", "counter", "rule", "count"),
    "summary_q": Facts("s", "summary", "source-metadata", "percentile"),
}


def cat_lookup(m):
    return CATALOG.get(m) or facts_from_name(m)


EXPRS = [
    "rate(tn_demo_latency_seconds_sum[5m])",
    'sum by (job) (http_requests_total{code="200"})',
    "node_memory_MemAvailable_bytes",
    "up",
    "queue_depth",
    "x_bytes / y_seconds",
    "rate(tn_demo_latency_seconds[5m])",
    "rate(tn_calls_total[5m])",
    "irate(tn_calls_total[5m])",
    "deriv(tn_calls_total[5m])",
    "rate(tn_latency_seconds_total[5m])",
    "rate(tn_bytes_total[5m])",
    "sum by (cloud_region)(rate(traces_spanmetrics_calls_total[5m]))",
    "sum(rate(tn_calls_total[5m])) / sum(rate(tn_total[5m]))",
    "increase(tn_calls_total[1h])",
    "delta(tn_latency_seconds_total[1h])",
    "histogram_quantile(0.9, sum by (le) (rate(tn_latency_seconds_bucket[5m])))",
    "rate(tn_calls_total[5m]) / tn_calls_total",
    "traces_spanmetrics_latency",
    "app_requests_total",
    "rate(app_requests_total[5m])",
    "avg(app_latency_p99)",
    "max_over_time(app_latency_p99[1h])",
    "sum by (region) (app_latency_p99)",
    "avg without (pod) (app_latency_median)",
    "app_latency_p99",
    "sum(app_mean_ms)",
    "avg(rate(my_counter[5m]))",
    "sum(my_counter)",
    "count(app_latency_p99)",
    "quantile_over_time(0.9, summary_q[5m])",
    "avg(app_odd)",
    "app_hit_ratio * 100",
    'sum(rate(a_total{code=~"5.."}[5m])) / sum(rate(a_total[5m]))',
    'label_replace(up, "x", "$1", "instance", "(.*)")',
    "sum(app_bytes) + sum(other_bytes)",
    "app_depth",
    "rate(app_depth[5m])",
    "(app_requests_total)",
    "sum(sum(app_latency_p99))",
    "absent(app_requests_total)",
    "sum(increase(app_requests_total[1h]))",
    "rollup_rate(app_requests_total)",
    "foo{bar='baz'} + app_requests_total",
    "`weird` app_requests_total",
    "sum by (le) (x_bucket)",
    "topk(3, app_latency_p99)",
    "sum(rate(x_total[5m])) by (job)",
    "SUM BY (x) (app_latency_p99)",
    "avg_over_time(rate(app_requests_total[5m])[1h:])",
    ")) app_requests_total ((",
    "a:b:c_seconds",
    '1 - rate(node_cpu_seconds_total{mode="idle"}[5m])',
    "histogram_quantile(0.99, rate(app_requests_total[5m]))",
    "",
]
EXPRS += [
    "".join(
        rng.choice(
            [
                "sum(",
                "rate(",
                "avg(",
                "histogram_quantile(0.5, ",
                "max_over_time(",
                "app_requests_total",
                "app_latency_p99",
                "x_seconds",
                "y_bytes_total",
                ")",
                ")",
                " / ",
                " by (a) ",
                "[5m]",
                "my_counter",
                "app_mean_ms",
                "deriv(",
                "app_odd",
                "x_total",
            ]
        )
        for _ in range(rng.randint(1, 9))
    )
    for _ in range(300)
]


def violations(expr, lk, ov):
    def f():
        return [
            {
                "metric": v.metric,
                "op": v.op,
                "statistic": v.statistic,
                "reason": v.reason,
                "caveat": v.caveat,
            }
            for v in units.nonmergeable_uses(expr, lk, override=ov)
        ]

    return catch(f)


rows = []
for e in EXPRS:
    row = {"expr": e}
    for tag, lk in (("rule", facts_from_name), ("cat", cat_lookup)):
        row[tag] = {
            "infer": list(units.infer_unit_with_provenance(e, lk)),
            "raw_counters": units.raw_counters(e, lk),
            "nonagg": units.nonaggregatable_metrics(e, lk),
            "uses": violations(e, lk, False),
            "uses_override": violations(e, lk, True),
        }
    row["metric_names"] = sorted(units.metric_names(e))
    rows.append(row)
write("units", {"catalog": {k: facts_d(v) for k, v in CATALOG.items()}, "rows": rows})

# ---------------------------------------------------------------- cautious
MERGES = ["sample_mean", "time_mean", "sum", "max", "min", "ratio", "quantile", "unknown"]
rows = []
for e in EXPRS[:40] + [None]:
    for merge in ("sample_mean", "quantile", "unknown"):
        for rep in ("bucket_agg", "quantile"):
            for asserted in (None, "", "gauge"):
                for lk in ("cat", "rule", None):
                    look = {"cat": cat_lookup, "rule": facts_from_name, None: None}[lk]
                    c = cautious.type_caution(
                        asserted_type=asserted, representation=rep, expr=e, merge=merge, lookup=look
                    )
                    rows.append(
                        {
                            "asserted": asserted,
                            "rep": rep,
                            "expr": e,
                            "merge": merge,
                            "lookup": lk,
                            "undetermined": c.undetermined,
                            "basis": c.basis,
                            "mergeable": c.mergeable,
                            "messages": [
                                list(m)
                                for m in cautious.caution_messages(
                                    c, rises=merge == "unknown", supplied=rep == "quantile"
                                )
                            ],
                        }
                    )
series_sets = []
for _ in range(300):
    ss = [
        [
            rng.choice([None, round(rng.uniform(0, 10), 1), float(k), math.nan])
            if rng.random() < 0.3
            else float(k + rng.choice([0, 0, 1, -1]))
            for k in range(rng.randint(0, 6))
        ]
        for _ in range(rng.randint(0, 3))
    ]
    series_sets.append({"series": enc(ss), "rises": cautious.only_rises(ss)})
write("cautious", {"rows": rows, "only_rises": series_sets})

# ---------------------------------------------------------------- unit_check
UNITS = [
    "ratio",
    "fraction",
    "percentunit",
    "1",
    "s/s",
    "%",
    "percent",
    "pct",
    "percentage",
    "count",
    "req",
    "requests",
    "ops",
    "ns",
    "us",
    "µs",
    "ms",
    "s",
    "sec",
    "seconds",
    "min",
    "h",
    "B",
    "bytes",
    "b",
    "bits",
    "kB",
    "KB",
    "MB",
    "GB",
    "KiB",
    "MiB",
    "GiB",
    "kb",
    "Mb",
    "Gb",
    "count/s",
    "B/s",
    "Bps",
    "bps",
    "req/sec",
    "ms / s",
    " % ",
    "Seconds",
    "MS",
    "PCT",
    "furlongs",
    "",
    "s/s/s",
    "Mbit",
    "°C",
    "kbit/s",
]
rows = []
for p in UNITS:
    for ex in [None, "", "ratio", "%", "s", "ms", "B", "count/s", "furlongs", "MiB", "b"]:
        for why in (None, "inferred from metric name"):
            for dr in (None, (0.0, 0.5), (0.0, 1.0), (0.2, 37.5), (-1.0, 0.5), (0.0, 0.0)):
                if rng.random() < 0.75:
                    continue
                c = unit_check.check_unit(p, ex, why, dr)
                rows.append(
                    {
                        "provided": p,
                        "expected": ex,
                        "why": why,
                        "range": list(dr) if dr else None,
                        "problem": c.problem,
                        "warning": c.warning,
                        "note": c.provenance_note,
                    }
                )
write("unit_check", rows)

# ---------------------------------------------------------------- ycontext
BOUNDS = [
    "≥0",
    "[0,1]",
    "[0,100]",
    "none",
    " [0,1] ",
    "[1,2]",
    "[2,1]",
    "[0, 100]",
    "[-5.5,1e3]",
    "≥-40",
    ">=3",
    "≤10",
    "<= 2.5",
    "[.5,5.]",
    "[1,1]",
    "",
    "x",
    "≥",
    "[0,1",
    "[+1,+2]",
    "[0,1e400]",
    "≥1e-7",
    "[100,599]",
    "≥0.0",
    "[0.0,1.0]",
    "≤-0",
    "[0,inf]",
    "[1E2,2E2]",
]
SELS = [
    "up",
    " up ",
    'up{a="b"}',
    'up {a="b"}',
    "up{}",
    "a:b",
    "1up",
    'up{a="{"}',
    "rate(x_total[5m])",
    'irate( x_total{a="1"} [1m] )',
    "increase(x[1h])",
    "rate(x[5m]) ",
    "rate(sum(x)[5m])",
    "deriv(x[5m])",
    "rate(x{a='b'}[5m])",
    "up\n",
    "rate(x[])",
    'up{a="b"}{c}',
    "\x1cup\x1c",
]
write(
    "ycontext",
    {
        "bounds": [
            {
                "text": b,
                "parse": enc(list(r) if (r := ycontext.parse_bounds(b)) else None),
                "canonical": ycontext.canonical_bounds(b),
                "natural": enc(list(ycontext.natural_range(b))),
            }
            for b in BOUNDS
        ],
        "selectors": [
            {
                "expr": s,
                "parts": list(p) if (p := ycontext.selector_parts(s)) else None,
                "rate": list(r) if (r := ycontext.counter_rate_parts(s)) else None,
            }
            for s in SELS
        ],
    },
)

# ---------------------------------------------------------------- derived_bounds
DB_BOUNDS = {"app_cache_hit_ratio": "[0,1]", "app_odd": None, "x_ratio": "[0,1]"}
NONNEG = {
    "node_cpu_seconds_total",
    "app_errors_total",
    "app_requests_total",
    "mem_used_bytes",
    "mem_limit_bytes",
    "a_total",
    "b_seconds",
    "node_disk_read_errors_total",
    "node_network_receive_bytes_total",
    "api_errors_total",
    "api_request_duration_seconds_sum",
    "foo_errors_total",
    "foo_total",
    "foo_requests_total",
    "foo_bar_total",
    "http_request_errors_total",
    "http_requests_total",
    "x_failed_total",
    "x_total",
    "a_timeouts_request_total",
    "a_request_total",
    "request_errors_total",
    "requests_total",
    "svc_fail_count",
    "svc_count",
}
DB_UNITS = {
    "node_cpu_seconds_total": "s",
    "node_network_receive_bytes_total": "B",
    "api_request_duration_seconds_sum": "s",
    "mem_used_bytes": "B",
    "mem_limit_bytes": "B",
    "a_total": "count",
    "b_seconds": "s",
}
BOUNDED_BY = [("mem_used_bytes", "mem_limit_bytes")]
DB_EXPRS = [
    '1 - rate(node_cpu_seconds_total{mode="idle"}[5m])',
    'rate(node_cpu_seconds_total{mode="idle"}[5m])',
    '1 - avg by (instance) (rate(node_cpu_seconds_total{mode="idle"}[5m]))',
    '1 - sum(rate(node_cpu_seconds_total{mode="idle"}[5m]))',
    '1 - increase(node_cpu_seconds_total{mode="idle"}[5m])',
    "sum(rate(app_errors_total[5m])) / sum(rate(app_requests_total[5m]))",
    'sum(rate(a_total{code=~"5.."}[5m])) / sum(rate(a_total[5m]))',
    "sum by (job) (rate(app_errors_total[5m])) / sum(rate(app_requests_total[5m]))",
    "mem_used_bytes / mem_limit_bytes",
    "mem_limit_bytes / mem_used_bytes",
    "a_total / b_seconds",
    "app_odd / app_requests_total",
    '100 * (1 - rate(node_cpu_seconds_total{mode="idle"}[5m]))',
    "app_cache_hit_ratio * 100",
    "1 - app_cache_hit_ratio",
    "rate(a_total[5m])",
    "1 + app_cache_hit_ratio",
    "2 * app_cache_hit_ratio",
    "sum(app_cache_hit_ratio)",
    "1 -",
    "",
    "rate(node_disk_read_errors_total[5m]) / rate(node_cpu_seconds_total[5m])",
    "rate(node_disk_read_errors_total[5m]) / rate(node_network_receive_bytes_total[5m])",
    "rate(api_errors_total[5m]) / rate(api_request_duration_seconds_sum[5m])",
    "rate(foo_errors_total[5m]) / rate(foo_bar_total[5m])",
    "rate(foo_errors_total[5m]) / rate(foo_total[5m])",
    "rate(foo_errors_total[5m]) / rate(foo_requests_total[5m])",
    'rate(a_total{code="500"}[1m]) / rate(a_total[1h])',
    'rate(a_total{code="500"}[5m]) / rate(a_total[5m])',
    'rate(a_total{code="500"}[5m]) / irate(a_total[5m])',
    '1 - irate(node_cpu_seconds_total{mode="idle"}[5m])',
    "rate(http_request_errors_total[5m]) / rate(http_requests_total[5m])",
    "sum(rate(x_failed_total[5m])) / sum(rate(x_total[5m]))",
    "a_timeouts_request_total / a_request_total",
    "request_errors_total / requests_total",
    "svc_fail_count / svc_count",
    "((1 - app_cache_hit_ratio))",
    "100*x_ratio",
    "x_ratio*100.0",
    "100 * x_ratio * 2",
    "1.0 - x_ratio",
    "1.5 - x_ratio",
    "max(x_ratio) by (job)",
    "min without (a) (x_ratio)",
    "avg(x_ratio) by (a) * 100",
    "-x_ratio",
    "1 - -x_ratio",
    "sum by (a)(rate(a_total{code=\"5\", b = 'x'}[5m])) / sum by (a) (rate(a_total{b='x'}[5m]))",
    'sum by (a)(rate(a_total{code="5"}[5m])) / sum by (A) (rate(a_total[5m]))',
    'rate(a_total{c="1",d="2"}[5 m]) / rate(a_total{d = "2"}[5m])',
    'SUM(rate(a_total{x="1"}[5m])) / sum(rate(a_total[5m]))',
    "(mem_used_bytes) / (mem_limit_bytes)",
    'mem_used_bytes{a="b"} / mem_limit_bytes{a="b"}',
    "x_ratio / 1",
    "1 - (x_ratio",
    "1 - x_ratio)",
    '"a" - x_ratio',
    '100 * "("',
    "rate(node_cpu_seconds_total[5m]) * 100",
    "avg(rate(node_disk_io_time_seconds_total[1m]))",
]
DB_EXPRS += [
    "".join(
        rng.choice(
            [
                "1 - ",
                "100 * ",
                "(",
                ")",
                "sum(",
                "avg(",
                "rate(",
                "irate(",
                "x_ratio",
                "a_total",
                'a_total{code="5"}',
                "[5m]",
                ") / ",
                " by (a) ",
                "mem_used_bytes",
                "/",
                "mem_limit_bytes",
                "*",
                "foo_errors_total",
                "foo_total",
                "node_cpu_seconds_total",
            ]
        )
        for _ in range(rng.randint(1, 10))
    )
    for _ in range(400)
]


def d(expr):
    r = derived_bounds.derive_bounds(
        expr,
        bounds_of=lambda m: DB_BOUNDS.get(m),
        nonneg=lambda m: m in NONNEG,
        unit_of=lambda m: DB_UNITS.get(m),
        bounded_by=lambda a, b: (a, b) in BOUNDED_BY,
    )
    return (
        None
        if r is None
        else {
            "lo": r.lo,
            "hi": r.hi,
            "bounds": r.bounds,
            "basis": r.basis,
            "unit": r.unit,
            "confidence": r.confidence,
        }
    )


write(
    "derived_bounds",
    {
        "bounds": DB_BOUNDS,
        "nonneg": sorted(NONNEG),
        "units": DB_UNITS,
        "bounded_by": BOUNDED_BY,
        "rows": [{"expr": e, "derived": d(e)} for e in DB_EXPRS],
    },
)

# ---------------------------------------------------------------- context_lines
MATCHERS = [
    "",
    "{}",
    '{a="b"}',
    '{a="b",c=~"d"}',
    ' { a = "b" , c !~ "x\\"y" } ',
    '{a="b",}',
    "{a=b}",
    '{a="b" c="d"}',
    '{job="x",instance="i:1",pod!="p"}',
    "{",
    "x",
    '{a="}"}',
    '{a="b"}\n',
    '{9a="b"}',
    '{a="b",,c="d"}',
]
PARAMS = [
    {},
    {"join_on": ["a"]},
    {"join_on": []},
    {"join_on": ["job", "instance"]},
    {"matchers": {"type": "limit", "a": "z"}},
    {"join_on": ["a"], "matchers": {"x": 1}},
    {"expr": "a_bytes / b_bytes"},
    {"expr": 'sum(a_bytes{x="1"}) - a_bytes_total'},
    {"zero_is_unlimited": True},
    {"expr": "max(x)", "zero_is_unlimited": 1, "join_on": ["c"]},
    {"expr": ""},
    {"expr": "1 + 2"},
    {"expr": "a:b + a + ab + a(1)"},
]
rows = []
for m in MATCHERS:
    row = {"matchers": m, "parsed": [list(x) for x in context_lines.parse_matchers(m)], "lines": []}
    for p in PARAMS:
        row["lines"].append(
            {
                "params": p,
                "line_matchers": context_lines.line_matchers(m, p),
                "line_expr": context_lines.line_expr("tgt_metric", p, m),
            }
        )
    rows.append(row)
QUAL = [
    ("a / b", {"a", "b"}),
    ("ab / a / b_c", {"a", "ab", "b"}),
    ('a{x="1"} + a(b)', {"a", "b"}),
    ("rate(a[5m])", {"rate", "a"}),
    ("1 + 2", set()),
    ("x", set()),
    ("a:b + a", {"a", "a:b"}),
    ("", set()),
    ("é a", {"a"}),
]
SWAP = [
    ("rate(a_total[5m])", "a_total", "b_total"),
    ("a + ab + a_b + a", "a", "z"),
    ("x", "y", "z"),
    ('a{b="a"}', "a", "q"),
    ("", "", "z"),
    ("ab", "", "z"),
    ("foo:bar + foo", "foo", "baz"),
]
write(
    "context_lines",
    {
        "rows": rows,
        "qualify": [
            {"expr": e, "names": sorted(n), "matchers": mm, "out": context_lines.qualify(e, n, mm)}
            for e, n in QUAL
            for mm in ("", '{a="b"}')
        ],
        "swap": [
            {"expr": e, "old": o, "new": n, "out": context_lines.swap_metric(e, o, n)}
            for e, o, n in SWAP
        ],
        "percent": [
            {
                "panel": "p",
                "bound": "b",
                "join_on": j,
                "pct": context_lines.percent_of_limit("p", "b", j),
                "head": context_lines.headroom("p", "b", j),
            }
            for j in (None, [], ["a"], ["a", "b"])
        ],
    },
)

# ---------------------------------------------------------------- buckets helpers


def rand_val():
    r = rng.random()
    if r < 0.08:
        return None
    if r < 0.13:
        return math.nan
    if r < 0.4:
        return float(rng.randint(-3, 9))
    return rng.uniform(-5, 50) * rng.choice([1, 1, 1e-3, 1e4])


def rand_buckets(n_series, n_ts, dense=0.85, nan_avg=True):
    rows = []
    for t in range(n_ts):
        for s in range(n_series):
            if rng.random() > dense:
                continue
            a = rand_val() if nan_avg else rng.uniform(0, 10)
            lo = (
                None
                if a is None or rng.random() < 0.05
                else (a if isinstance(a, float) and math.isnan(a) else a - rng.random())
            )
            hi = (
                None
                if a is None or rng.random() < 0.05
                else (a + rng.random() if not math.isnan(a) else a)
            )
            c = None if rng.random() < 0.1 else rng.randint(0, 400)
            rows.append(
                {
                    "ts_ms": 1000 * t,
                    "series_id": f"s{s}",
                    "avg": a,
                    "min": lo,
                    "max": hi,
                    "count": c,
                }
            )
    rng.shuffle(rows) if rng.random() < 0.3 else None
    return rows


def frame(rows):
    return pl.DataFrame({k: [r[k] for r in rows] for k in BUCKET_SCHEMA}, schema=BUCKET_SCHEMA)


def rows_of(df):
    return df.to_dicts()


# ---------------------------------------------------------------- yview
views_in = [
    {"mode": "data", "label": "d"},
    {"mode": "zero", "label": "z"},
    {"mode": "log", "label": "l"},
    {"mode": "meaningful", "label": "m"},
    {"mode": "band", "label": "b", "lo": 0.3, "hi": 1.5},
    {"mode": "band", "label": "b", "lo": 50, "hi": 60},
    {"mode": "band", "label": "b", "lo": -100, "hi": 1000},
    {"mode": "semantic", "label": "s"},
    {"mode": "typical", "label": "t"},
    {"mode": "auto", "label": "a"},
    {"mode": "indexed", "label": "i", "baseline": "week"},
    {"mode": "reference", "label": "r"},
]
ctxs = [None, {}, {"natural_lo": 0.0}, {"typical": {"lo": 1, "hi": 2, "basis": "x"}}]
stats_rows = []
for k in range(160):
    rows = rand_buckets(rng.randint(1, 3), rng.randint(0, 8))
    rep = rng.choice(["quantile", "bucket_agg"])
    n_min = rng.choice([None, 0, 50, 200, 1000])
    st = yview.value_stats(frame(rows), rep, n_min)
    checks = []
    for v in views_in:
        for c in ctxs:
            if rng.random() < 0.6:
                continue
            ctx = spec.YContext.model_validate(c) if c is not None else None
            r = catch(lambda: yview.check_view(yview.YView.model_validate(v), st, ctx))
            checks.append({"view": v, "ctx": c, **r})
    stats_rows.append(
        {
            "buckets": enc(rows),
            "rep": rep,
            "n_min": n_min,
            "stats": enc(
                {
                    "lo": st.lo,
                    "hi": st.hi,
                    "quantile": st.quantile,
                    "meaningful_lo": st.meaningful_lo,
                    "meaningful_hi": st.meaningful_hi,
                    "low_n": st.low_n,
                }
            ),
            "checks": checks,
        }
    )
write("yview", stats_rows)

# ---------------------------------------------------------------- models
MODELS = {
    c.__name__: c
    for c in (
        spec.BarSpec,
        spec.Window,
        spec.Layer,
        spec.YLimit,
        spec.YReframe,
        spec.YProfile,
        spec.YTypical,
        spec.YContext,
        spec.AssertedBounds,
        spec.AssertedMetricType,
        spec.YAxis,
        spec.Reference,
        spec.Marginal,
        spec.Overlays,
        spec.AutoForm,
        spec.GroupRef,
        spec.ChartSpec,
        yview.YView,
        SignalViews,
    )
}
SCALARS = [
    None,
    True,
    False,
    0,
    1,
    2,
    -1,
    0.0,
    1.0,
    1.5,
    0.95,
    0.5,
    -0.0,
    1e20,
    9.3e18,
    9223372036854775807,
    "",
    " ",
    "x",
    "1",
    " 2 ",
    "2.0",
    "2.5",
    "1_000",
    "inf",
    "nan",
    "-3",
    "true",
    "no",
    "TRUE",
    "on",
    "1e3",
    ".5",
    "5.",
    "0x1",
    [],
    [1],
    {},
    {"a": 1},
    "descending",
    "given",
    "log",
    "linear",
    "band",
    "auto",
    "indexed",
    "window",
    "week",
    "claude",
    "user",
    "main",
    "context",
    "count",
    "density",
    "limit",
    "threshold",
    "bad",
    "lowpass",
    "raw",
    "filtered",
    "overlay",
    "counter",
    "gauge",
    "rate",
    "S",
    "XL",
    "previous",
    "profile",
    "line+envelope",
    "heatmap",
    "bar",
    "qq",
    "percentiles",
    "a" * 41,
    "a" * 161,
    "a\nb",
    [0.5, 0.9],
    [[1, 2], None],
    {"x": [[1, 2]]},
    {"x": [[1, 2, 3]]},
    {"x": [[1]]},
    {"x": "y"},
    [{"start_ms": 1, "end_ms": 2}],
    ["raw", "filtered"],
    [{"mode": "auto", "label": "a"}],
    [{"metric": "m", "hi": 1}],
]
BASE = {
    "BarSpec": {},
    "Window": {"start_ms": 1, "end_ms": 2},
    "Layer": {"mark": "line+envelope", "data": "d1"},
    "YLimit": {"metric": "m", "hi": 3},
    "YReframe": {"title": "t", "reason": "r", "basis": "b", "expr": "e", "kind": "headroom"},
    "YProfile": {"lo": 1, "hi": 2},
    "YTypical": {"lo": 1, "hi": 2, "basis": "b"},
    "YContext": {},
    "AssertedBounds": {"lo": 0},
    "AssertedMetricType": {"type": "gauge"},
    "YAxis": {},
    "Reference": {
        "mode": "week",
        "label": "l",
        "start_ms": 1,
        "end_ms": 2,
        "shift_ms": 3,
        "series": "d2",
    },
    "Marginal": {"reference": "week"},
    "Overlays": {},
    "AutoForm": {"transform": "rate", "source_dataset": "d", "reason": "r"},
    "GroupRef": {"id": "g", "role": "r"},
    "ChartSpec": {"layers": [{"mark": "bar", "data": "d"}]},
    "YView": {"mode": "auto", "label": "a"},
    "SignalViews": {
        "filter": "f",
        "kind": "lowpass",
        "reason": "r",
        "offered": ["overlay", "filtered", "raw"],
        "default": "overlay",
    },
}
cases = []


def model_case(name, data):
    try:
        m = MODELS[name].model_validate(data)
        out = {"dump": enc(m.model_dump())}
        out["dump_exclude_none"] = enc(m.model_dump(exclude_none=True))
    except ValidationError as e:
        out = {"errors": errs(e)}
    cases.append({"model": name, "input": data, **out})


for name, cls in MODELS.items():
    model_case(name, BASE[name])
    model_case(name, {})
    model_case(name, None)
    model_case(name, "x")
    model_case(name, {**BASE[name], "extra_key": 1})
    for field in cls.model_fields:
        for v in SCALARS:
            if rng.random() < 0.5:
                continue
            model_case(name, {**BASE[name], field: v})
        model_case(name, {k: v for k, v in BASE[name].items() if k != field})
# hand-picked
for c in [
    ("YView", {"mode": " band ", "label": " x ", "lo": 1, "hi": 2}),
    ("YView", {"mode": "band", "label": "  ", "lo": 1, "hi": 2, "zz": 1}),
    ("YView", {"mode": "band", "label": "b", "lo": 2, "hi": 1}),
    ("YView", {"mode": "data", "label": "d", "lo": 1, "hi": 2}),
    ("YView", {"mode": "meaningful", "label": "m", "author": "claude"}),
    ("YView", {"mode": "meaningful", "label": "m", "reason": "a\nb", "author": "claude"}),
    ("YView", {"mode": "meaningful", "label": "m", "reason": "  ", "author": "claude"}),
    ("YView", {"mode": "indexed", "label": "i"}),
    ("YView", {"mode": "log", "label": "l", "baseline": "week"}),
    (
        "YView",
        {
            "mode": "indexed",
            "label": "÷ own mean",
            "baseline": "window",
            "id": " v1 ",
            "reason": " r ",
        },
    ),
    ("YView", {"mode": "band", "label": "b", "lo": "inf", "hi": 2}),
    ("YView", {"mode": "band", "label": "b", "lo": None, "hi": 2}),
    ("AssertedBounds", {"lo": 1, "hi": 1}),
    ("AssertedBounds", {}),
    ("AssertedBounds", {"lo": None, "hi": None}),
    ("AssertedBounds", {"lo": 2, "hi": 1, "by": "user"}),
    ("AssertedBounds", {"lo": "nan"}),
    (
        "SignalViews",
        {
            "filter": "f",
            "kind": "lowpass",
            "reason": "r",
            "offered": ["raw"],
            "default": "filtered",
        },
    ),
    (
        "SignalViews",
        {
            "filter": "f",
            "kind": "lowpass",
            "reason": "r",
            "offered": ["raw"],
            "default": "raw",
            "selected": "removed",
        },
    ),
    (
        "SignalViews",
        {"filter": "f", "kind": "lowpass", "reason": "a\nb", "offered": ["raw"], "default": "raw"},
    ),
    ("ChartSpec", {"layers": []}),
    ("ChartSpec", {"layers": None}),
    (
        "ChartSpec",
        {
            "layers": [3],
            "references": {"a": 1},
            "view_questions": {"a": 1},
            "y": None,
            "overlays": None,
        },
    ),
    (
        "ChartSpec",
        {
            "layers": [{"mark": "bar", "data": "d"}],
            "y": {"views": "x", "selected": {"mode": "zero", "label": "x", "q": 1}},
        },
    ),
    (
        "ChartSpec",
        {
            "layers": [{"mark": "heatmap", "data": "d"}],
            "y": {"context": {"limit": {"metric": "m", "hi": 3}}},
        },
    ),
    (
        "ChartSpec",
        {
            "layers": [{"mark": "heatmap", "data": "d"}],
            "y": {"views": [{"mode": "auto", "label": "a"}] * 5},
        },
    ),
    (
        "ChartSpec",
        {
            "layers": [
                {
                    "mark": "pie",
                    "data": 1,
                    "overlap": 0.95,
                    "windows": [{"start_ms": 1}],
                    "quantiles": "x",
                    "top": 3,
                }
            ]
        },
    ),
    (
        "ChartSpec",
        {
            "layers": [
                {
                    "mark": "bar",
                    "data": "d",
                    "overlap": -1,
                    "bar": {
                        "order": "given",
                        "intervals": {"a": [[1, 2], None, [1], "x", [1, 2, 3]]},
                    },
                    "seasonal": {"a": 1.5, "b": [1, None]},
                }
            ]
        },
    ),
    (
        "ChartSpec",
        {
            "layers": [
                {
                    "mark": "line+envelope",
                    "data": "d",
                    "top": {"keep": ["a"], "total": 9, "note": "n"},
                }
            ],
            "references": {
                "week": BASE["Reference"],
                "previous": {**BASE["Reference"], "mode": "previous", "dist": "x"},
            },
            "marginal": {"reference": "week", "author": "claude", "reason": "r"},
            "signal": BASE["SignalViews"],
            "overlays": {"normal": "yes", "ghost": 1},
            "auto": BASE["AutoForm"],
            "group": BASE["GroupRef"],
            "point_size": "XL",
            "view_questions": {"ecdf": "q?", "histogram": "h"},
            "y": {
                "range_mode": "semantic",
                "unit": "s",
                "unit_provenance": "p",
                "label": "L",
                "views": [
                    {
                        "mode": "band",
                        "label": "b",
                        "lo": 1,
                        "hi": 2,
                        "id": "v1",
                        "author": "claude",
                        "reason": "r",
                    }
                ],
                "selected": {"mode": "log", "label": "l"},
                "context": {
                    "natural_lo": 0,
                    "natural_hi": 1,
                    "bounds": "[0,1]",
                    "bounds_origin": "rule",
                    "bounds_basis": "b",
                    "bounds_confidence": 0.6,
                    "lines": [
                        {"metric": "m", "hi": 3, "kind": "threshold", "tone": "warn", "value": 3},
                        {
                            "metric": "a",
                            "hi": 5,
                            "dataset": "d9",
                            "origin": "pack",
                            "confidence": 0.9,
                        },
                        {"metric": "b", "hi": 5},
                    ],
                    "reframes": [BASE["YReframe"]],
                    "profile": {"lo": 0, "hi": 9},
                    "typical": BASE["YTypical"],
                    "notes": ["n1"],
                    "limit": {"metric": "zz", "hi": 1},
                },
                "asserted_bounds": {"lo": 0, "by": "user"},
                "asserted_type": {"type": "counter", "by": "user"},
            },
        },
    ),
    ("YContext", {"limit": {"metric": "m", "hi": 1}, "lines": []}),
    ("YContext", {"limit": {"metric": "m", "hi": 1}, "lines": None}),
    ("YContext", {"limit": {"metric": "m"}}),
    ("YContext", {"limit": {}, "lines": []}),
    ("YContext", {"limit": 0, "lines": []}),
    ("YContext", {"limit": "x"}),
    (
        "YContext",
        {
            "lines": [
                {"metric": "m", "hi": 1, "kind": "threshold"},
                {"metric": "a", "hi": 3},
                {"metric": "b", "hi": 3},
            ]
        },
    ),
    ("Window", {"start_ms": "9223372036854775808", "end_ms": 1}),
    ("Window", {"start_ms": 1.0, "end_ms": "2"}),
    ("Window", {"start_ms": " 7 ", "end_ms": "+2.00"}),
    ("Window", {"start_ms": "1__0", "end_ms": "_1"}),
    ("Window", {"start_ms": "-0", "end_ms": "1_0.0"}),
    (
        "Layer",
        {
            "mark": "bar",
            "data": "d",
            "columns": "abc",
            "quantiles": [1, "0.5", None],
            "windows": None,
        },
    ),
    ("Layer", {"mark": "bar", "data": "d", "bar": None}),
    ("Overlays", {"normal": " true "}),
    ("Overlays", {"normal": 2}),
    ("Overlays", {"normal": 0.5}),
    ("YLimit", {"metric": "m", "hi": "1_0"}),
    ("YLimit", {"metric": "m", "hi": "1e"}),
    ("YLimit", {"metric": "m", "hi": " -1.5e3 "}),
    ("YLimit", {"metric": "m", "hi": "+.5"}),
    ("YLimit", {"metric": "m", "hi": "1._5"}),
    ("YLimit", {"metric": "m", "hi": "1e_5"}),
]:
    model_case(*c)
write("models", cases)

# ---------------------------------------------------------------- auto_spec / validate
auto = []
for e in [None, *EXPRS[:60]]:
    for unit, prov in ((None, None), ("ms", "provided by claude"), ("", "x")):
        for rep in ("bucket_agg", "distribution"):
            for lk in ("rule", "cat"):
                s = spec.auto_spec(
                    "d1",
                    expr=e,
                    unit=unit,
                    unit_provenance=prov,
                    representation=rep,
                    lookup=facts_from_name if lk == "rule" else cat_lookup,
                )
                auto.append(
                    {
                        "expr": e,
                        "unit": unit,
                        "prov": prov,
                        "rep": rep,
                        "lookup": lk,
                        "dump": s.model_dump(),
                    }
                )
MARKS = list(spec.Mark.__args__)
vals = []


def rand_layer():
    lay = {"mark": rng.choice(MARKS), "data": rng.choice(["a", "b", "c", "nope"])}
    if rng.random() < 0.3:
        lay["windows"] = [{"start_ms": 0, "end_ms": 1}] * rng.randint(0, 5)
    if rng.random() < 0.3:
        lay["columns"] = ["x"] * rng.randint(0, 5)
    if rng.random() < 0.3:
        lay["quantiles"] = rng.sample([0.5, 0.9, 0.95, 0.99, 0.999, 0.97], rng.randint(0, 5))
    if rng.random() < 0.2:
        lay["role"] = "context"
    if rng.random() < 0.2:
        lay["top"] = rng.choice([{}, {"keep": ["x"] * rng.randint(0, 6), "total": 9}])
    if rng.random() < 0.3:
        lay["bar"] = rng.choice(
            [
                {"baseline": 1.0, "scale": "log"},
                {"baseline": 10.0},
                {"scale": "log"},
                {"baseline": -1.5},
                {"baseline": 1e-7},
                {"baseline": 1, "scale": "linear"},
            ]
        )
    return lay


for k in range(800):
    sd = {"layers": [rand_layer() for _ in range(rng.randint(1, 3))]}
    if rng.random() < 0.5:
        sd["y"] = {"unit": "s"}
    counts = {d: rng.choice([1, 2, 3, 5, 6, 12, 13]) for d in ("a", "b", "c") if rng.random() < 0.9}
    reps = rng.choice(
        [
            None,
            {},
            {
                d: rng.choice(["bucket_agg", "distribution", "samples", "quantile"])
                for d in ("a", "b", "c")
                if rng.random() < 0.8
            },
        ]
    )
    s = spec.ChartSpec.model_validate(sd)
    issues = spec.validate(s, counts, reps)
    vals.append(
        {"spec": sd, "counts": counts, "reps": reps, "issues": [i.model_dump() for i in issues]}
    )
write(
    "spec",
    {
        "auto": auto,
        "validate": vals,
        "offered": {k: offered_views(k) for k in ("lowpass", "highpass", "bandpass", "x")},
    },
)

# ---------------------------------------------------------------- series_cut
LABELSETS = [
    [{"pod": f"p{k}", "service": "checkout"} for k in range(6)],
    [{"service_name": s} for s in ["checkout", "payment", "frontend"]],
    [{"pod": f"p{k}", "service": "c", "__name__": f"m{k}"} for k in range(3)],
    [{"pod": "a", "code": "500"}, {"pod": "b", "code": "200"}],
    [{"pod": "a"}],
    [],
    [{"instance": "a", "pod": "x"}, {"instance": "b", "pod": "x"}],
    [{"instance": "a", "pod": "x"}, {"instance": "a", "pod": "y"}],
    [{"instance": "a", "pod": "x"}, {"instance": "b", "pod": "y"}],
    [{"instance": "a", "pod": "x"}, {"instance": "b", "pod": "x"}, {"instance": "b", "pod": "y"}],
    [{"host": "a"}, {"host": "b"}, {}],
    [{"cpu": "0", "__name__": "x"}, {"cpu": "1", "__name__": "x"}],
    [{"cpu": "0", "__name__": "x"}, {"cpu": "1"}],
    [{"a": "1"}, {"a": "1"}],
    [{"node": "n1", "device": "d"}, {"node": "n2", "device": "e"}],
]
members = [{"labels": ls, "member": series_cut.member_label(ls)} for ls in LABELSETS]
ranks = []
for k in range(120):
    rows = rand_buckets(rng.randint(1, 9), rng.randint(0, 12), nan_avg=True)
    sids = sorted({r["series_id"] for r in rows} | {f"s{j}" for j in range(rng.randint(0, 10))})
    ranks.append({"buckets": enc(rows), "sids": sids, "rank": series_cut.rank(frame(rows), sids)})
nm = []
for ls in LABELSETS + [[{"a": "1", "b": "2"}, {"a": "1", "b": "3"}, {}], [{"x": 'é"', "y": "1"}]]:
    labels = {f"s{k}": lb for k, lb in enumerate(ls)}
    sids = list(labels) + ["missing"]
    nm.append({"labels": labels, "sids": sids, "names": series_cut.names(sids, labels)})
notes = []
for k in range(30):
    keep = [f"k{j}" for j in range(rng.randint(0, 6))]
    other = [f'{{o="{j}"}}' for j in range(rng.randint(0, 25))]
    notes.append(
        {
            "keep": keep,
            "other": other,
            "note": series_cut.cut_note(keep, other, 5),
            "listed": series_cut.listed(other),
        }
    )
folds = []
for k in range(150):
    rows = rand_buckets(rng.randint(1, 7), rng.randint(0, 10))
    sids = sorted({r["series_id"] for r in rows})
    keep = rng.sample(sids, rng.randint(0, len(sids))) if sids else []
    out = series_cut.fold(frame(rows), keep)
    folds.append({"buckets": enc(rows), "keep": keep, "out": enc(rows_of(out))})


def payload_rows():
    out = []
    for s in range(rng.randint(0, 8)):
        ts = sorted(rng.sample(range(20), rng.randint(0, 8)))

        def col(intish=False):
            return [
                rng.choice([None, math.nan, rng.randint(-5, 30), rng.uniform(-5, 30)])
                if not intish
                else rng.choice([None, rng.randint(0, 9), rng.randint(0, 9), 1.5])
                for _ in ts
            ]

        out.append(
            {
                "id": f"s{s}",
                "labels": {"a": str(s)},
                "ts": ts,
                "avg": col(),
                "min": col(),
                "max": col(),
                "count": col(True),
            }
        )
    return out


splits = []
for k in range(200):
    series = payload_rows()
    ids = [s["id"] for s in series]
    keep = rng.sample(ids + ["ghost"], rng.randint(0, len(ids)))
    other = [f"n{j}" for j in range(rng.randint(0, 14))]
    splits.append(
        {
            "series": enc(series),
            "keep": keep,
            "other": other,
            "out": enc(series_cut.split(series, keep, other)),
        }
    )
write(
    "series_cut",
    {
        "members": members,
        "rank": ranks,
        "names": nm,
        "notes": notes,
        "fold": folds,
        "split": splits,
    },
)

# ---------------------------------------------------------------- indexed
wb = []
for k in range(24):
    n_ts = rng.choice([1, 3, 10, 60, 200, 700])
    rows = rand_buckets(rng.randint(1, 4), n_ts)
    wb.append({"buckets": enc(rows), "out": enc(indexed.window_baselines(frame(rows)))})
ci = []
for k in range(250):
    cur = rand_buckets(rng.randint(1, 4), rng.randint(0, 8), dense=0.9)
    ref = rand_buckets(rng.randint(1, 4), rng.randint(0, 8), dense=0.8)
    if rng.random() < 0.3 and ref:
        ref = ref + rng.sample(ref, min(3, len(ref)))  # duplicate cells
    baseline = rng.choice(["window", "week", "previous"])
    rep = rng.choice(["quantile", "bucket_agg"])
    n_min = rng.choice([None, 50, 200])
    with_ref = rng.random() < 0.85
    names_ = {"s0": 'instance="a"', "s2": "{b}"}
    r = catch(
        lambda: indexed.check_index(
            baseline, rep, n_min, frame(cur), frame(ref) if with_ref else None, names_
        )
    )
    ci.append(
        {
            "cur": enc(cur),
            "ref": enc(ref) if with_ref else None,
            "baseline": baseline,
            "rep": rep,
            "n_min": n_min,
            "names": names_,
            **r,
        }
    )
sh = rand_buckets(2, 3)
write(
    "indexed",
    {
        "window": wb,
        "check": ci,
        "shifted": {"in": enc(sh), "out": enc(rows_of(indexed.shifted(frame(sh), 7)))},
    },
)
