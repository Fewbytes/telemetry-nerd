"""Fixture generator (run from the repo root: uv run python rust/tn-model/tests/gen/gen_claim.py)."""

import pathlib
import sys

sys.path.insert(0, str(pathlib.Path(__file__).parent))
import random

import corpus as C
from common import run, write

from telemetry_nerd.core import claim_scope as CS
from telemetry_nerd.core import series_interval as SI

# values both engines read alike (lookaround / `{}` are Python-only regex syntax)
C.VALUES = [v for v in C.VALUES if v not in ("(?=a)", "{}")] + [
    "two.lines",
    "a.*",
    "(a|b)",
    "x\\.y",
    "[a-c]+",
    "a(b",
    "x)y",
    "rate(",
    "+",
]
r = random.Random(99)


def m3(ms):
    return [[m.label, m.op, m.value] for m in ms] if ms is not None else None


def node(n):
    if isinstance(n, CS.Leaf):
        return {"leaf": n.expr, "m": m3(n.matchers)}
    if isinstance(n, CS.Num):
        return "num"
    if isinstance(n, CS.Opaque):
        return {"opaque": n.why}
    return {
        "op": n.op,
        "l": node(n.left),
        "r": node(n.right),
        "on": list(n.on) if n.on is not None else None,
        "ignoring": list(n.ignoring) if n.ignoring is not None else None,
        "group": n.group,
    }


def sel_read(x):
    o = CS.read_selector(x)
    return {"m": m3(o.matchers), "why": o.why, "notes": o.notes}


def expr_read(x):
    o = CS.read_expr(x)
    return {
        "alts": None if o.alternatives is None else [m3(a) for a in o.alternatives],
        "why": o.why,
        "notes": o.notes,
    }


def parse(x):
    return node(CS.parse_expr(x))


extras = [
    "x{...} by status_code",
    'x{a="b"} by status_code, pod',
    "x by (pod)",
    "x without pod",
    "x BY foo (",
    "by fo (",
    "x, y, z",
    "a or b",
    "a unless b",
    'sum(x{s="a"}) / sum(y{s="a"})',
    "x offset 5m",
    "x @ start()",
    "x @ 1e3",
    'up{pod="x,y"}',
    'up{pod="q\\"z"}',
    "up{pod='q\\\"z'}",
    "up{job=~`a.i`}",
    '{"metric.name"}',
    '{"metric.name", job="a"}',
    '{__name__=~"u."}',
    '{__name__!="up"}',
    '{msg=~"two.lines"}',
    'x{a=~"[[:alpha:]]"}',
    'x{a=~"\\\\pL"}',
    "1e-3 * x",
    "x - -1",
    "2 ^ 3 ^ x",
    "a / on(job) group_left(x) b",
    "a * ignoring(le) b",
    "a > bool 1",
    "vector(1)",
    "time()",
    "a atan2 b",
    "a AND b",
    "x{",
    "x}",
    "(x",
    "x)",
    "x[5m",
    '"unterminated',
    "",
    "  ",
    "-x",
    "+(x)",
    'label_replace(up{pod="z"}, "x", "$1", "pod", "(.*)")',
    'count_values("v", x)',
    "topk(5, x)",
    "clamp(x, y, 1)",
    'x{a="1"} + on(a) group_right y{b="2"}',
    "rate(x[5m]) by le",
    'sum by(pod)(rate(x{job="a"}[5m]))',
    "abs(x) (y)",
    "x{a='\\n'}",
    'x{a="\\q"}',
    'x{1a="b"}',
    "x{a b}",
    "x{a=b}",
    "x == 1",
    "x != y",
    "a or b, c",
    "max_over_time(x[1h:5m])",
    'x{a="é"} / y',
    "x\n/ y",
    "foo_bar:baz",
    "9x",
    "x 9",
    "inf",
    "NaN",
    "0x1F",
    ".5",
    "1e5",
    "sum without (le) (x)",
    "x and on(a) y",
    "histogram_quantile(0.9, sum by (le) (rate(x_bucket[5m])))",
]
exprs = list(dict.fromkeys(C.corpus(1300, seed=17) + C.shaped(150, seed=4) + extras))
cases = []
for e in exprs:
    cases.append(
        {
            "e": e,
            "sel": run(sel_read, e),
            "expr": run(expr_read, e),
            "parse": run(parse, e),
            "leaf": m3(CS.leaf_matchers(e)),
            "pinned": m3(CS.pinned_matchers(e)),
            "metrics": list(SI.expr_metrics(e)),
        }
    )
# claim_series
LV = ["a", "b", "api", "x,y", 'q"z', "two\nlines", "", "0.99", "payment", "eu", "é"]
claims = []
for i in range(1200):
    lbl = {}
    names = r.sample(
        ["job", "pod", "status_code", "service_name", "le", "msg", "zone", "s", "a"],
        r.randint(0, 4),
    )
    for k in range(r.randint(0, 5)):
        lbl[f"id{r.randint(0, 9)}"] = {n: r.choice(LV) for n in names if r.random() < 0.85}
    sel = r.choice(exprs) if r.random() < 0.85 else None
    metric = r.choice([None, "up", "x", "app_latency_p99", "http_requests_total"])
    pe = r.choice(exprs + [None, None])
    pinned = CS.pinned_matchers(pe)
    o = CS.claim_series(sel, lbl, metric, pinned)
    claims.append(
        {
            "sel": sel,
            "labels": lbl,
            "metric": metric,
            "pinned_expr": pe,
            "r": {
                "ids": o.ids,
                "notes": [list(n) for n in o.notes],
                "mismatch": o.mismatch,
                "kind": o.mismatch_kind,
                "unchecked": o.labels_unchecked,
                "undetermined": o.undetermined,
            },
        }
    )
# query_series_interval with a fake source
import asyncio


class Src:
    def __init__(self, jobs, origin, spac, cached):
        self.resolution_ms = max(jobs.values()) if jobs else 15000
        self.job_resolution_ms = jobs
        self.resolution_origin = origin
        self._sp = spac
        self._cached = cached

    def cached_metric_spacing(self, m, now):
        return 1 if m in self._cached else None

    async def metric_spacing(self, m, now):
        ms, why = self._sp.get(m, (None, "no series"))
        from telemetry_nerd.sources.promql import MetricSpacing

        return MetricSpacing(ms, why, now)


qsi = []
for i in range(300):
    jobs = {
        j: r.choice([5000, 15000, 30000, 60000])
        for j in r.sample(["app", "node", "", "db"], r.randint(0, 3))
    }
    origin = r.choice(["learned", "learned", "configured", None])
    e = r.choice(
        exprs[:400]
        + [
            "a / b",
            "rate(a[5m]) + b + c + d + e",
            "x",
            "sum(rate(x_sum[1m]))/sum(rate(x_count[1m]))",
        ]
    )
    mets = [
        "a",
        "b",
        "c",
        "d",
        "e",
        "x",
        "x_sum",
        "x_count",
        "up",
        "http_requests_total",
        "x_bucket",
    ]
    spac = {
        m: (
            r.choice([None, 5000, 15000, 30000, 60000]),
            r.choice(["jobs app", "jobs node, app", "no samples"]),
        )
        for m in mets
        if r.random() < 0.9
    }
    cached = set(r.sample(mets, r.randint(0, 11)))
    src = Src(jobs, origin, spac, cached)
    ms, prov = asyncio.run(SI.query_series_interval(src, e, 0))
    note = SI.interval_note(prov)
    qsi.append(
        {
            "jobs": jobs,
            "origin": origin,
            "e": e,
            "spac": [[m, s[0], s[1]] for m, s in spac.items()],
            "cached": sorted(cached),
            "source_ms": src.resolution_ms,
            "ms": ms,
            "prov": prov,
            "note": note.message if note else None,
        }
    )
write("claim_scope", {"cases": cases, "claims": claims, "qsi": qsi})
