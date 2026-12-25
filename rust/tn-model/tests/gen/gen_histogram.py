# ruff: noqa: B023 -- fixture generator: each lambda runs at once, inside the loop
"""Fixture generator (run from the repo root: uv run python rust/tn-model/tests/gen/gen_histogram.py)."""

import pathlib
import sys

sys.path.insert(0, str(pathlib.Path(__file__).parent))
import math
import random

from common import enc, run, write

from telemetry_nerd.analysis import histogram as H
from telemetry_nerd.analysis import quantiles as Q

r = random.Random(42)
LES = [0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1, 2.5, 5, 10]


def le_text(x):
    return r.choice([repr(float(x)), str(x), f"{x:e}", f"{x:g}"])


def ts(i, base):
    return (
        r.choice([base + i * 60, float(base + i * 60), base + i * 60 + 0.0005, f"{base + i * 60}"])
        if r.random() < 0.1
        else base + i * 60
    )


def val(x):
    k = r.random()
    if k < 0.03:
        return "NaN"
    if k < 0.04:
        return "+Inf"
    if k < 0.05:
        return "-Inf"
    return (
        repr(float(x)) if r.random() < 0.5 else (str(int(x)) if float(x).is_integer() else repr(x))
    )


def labelsets(n):
    out = []
    for i in range(n):
        d = {"job": r.choice(["a", "b", "é"])}
        if r.random() < 0.6:
            d["instance"] = f"i{i}"
        if r.random() < 0.2:
            d["zz"] = "1"
        out.append(d)
    return out


def classic(nser, nsteps, base):
    items = []
    for lbl in labelsets(nser):
        les = sorted(r.sample(LES, r.randint(1, len(LES))))
        inf = r.random() < 0.85
        name = r.choice(["lat_bucket", None, "lat_bucket"])

        per_le = {}
        for t in range(nsteps):
            c = 0.0
            for le in les + (["inf"] if inf else []):
                c += r.choice([0, 0, 1, 2, 5, 0.5, r.random() * 3])
                if r.random() < 0.05:
                    c -= r.random() * 2
                per_le.setdefault(le, []).append([ts(t, base), val(c)])
        for le, vs in per_le.items():
            m = dict(lbl)
            if name:
                m["__name__"] = name
            m["le"] = "+Inf" if le == "inf" else le_text(le)
            if r.random() < 0.05:
                vs = vs[: r.randint(0, len(vs))]
            items.append({"metric": m, "values": vs})
    r.shuffle(items)
    return items


def vmrange(nser, nsteps, base):
    items = []
    for lbl in labelsets(nser):
        for k in r.sample(range(-10, 40), r.randint(1, 8)):
            lo, hi = 10 ** (k / 18), 10 ** ((k + 1) / 18)
            vr = f"{lo:.3e}...{hi:.3e}"
            if r.random() < 0.05:
                vr = r.choice(["0...1.000e-09", "1.000e+18...+Inf", "bad", "2...1", "x...1"])
            m = dict(lbl, vmrange=vr)
            items.append(
                {
                    "metric": m,
                    "values": [
                        [ts(t, base), val(r.choice([0, 1, 2, 3.5, 10]))]
                        for t in range(nsteps)
                        if r.random() < 0.9
                    ],
                }
            )
    return items


def native(nser, nsteps, base):
    items = []
    for lbl in labelsets(nser):
        s = r.choice([0, 1, 2, 3, -1])
        custom = r.random() < 0.2
        hs = []
        for t in range(nsteps):
            bs = []
            if r.random() < 0.3:
                bs.append([3, "-0.001", "0.001", str(r.randint(0, 3))])
            for i in sorted(r.sample(range(-8, 12), r.randint(1, 6))):
                if custom:
                    lo, hi = i * 1.5, (i + 1) * 1.5
                else:
                    lo, hi = 2 ** (i * 2**-s), 2 ** ((i + 1) * 2**-s)
                bs.append([0, repr(lo), repr(hi), val(r.choice([0, 1, 2, 4.0004]))])
            cnt = r.choice(
                [
                    str(sum(float(b[3]) for b in bs if b[3] not in ("NaN", "+Inf", "-Inf"))),
                    "8.0008",
                    "NaN",
                    "3",
                ]
            )
            hs.append([ts(t, base), {"count": cnt, "sum": "1", "buckets": bs}])
        items.append({"metric": dict(lbl, __name__="lat"), "histograms": hs})
    return items


def broken():
    return r.choice(
        [
            [{"values": [[1, "1"]]}],
            [{"metric": {"job": "a"}, "values": [[1, "1"]]}],
            [{"metric": {"le": "1"}, "values": [[1, "1"]], "histograms": [[1, {"count": "1"}]]}],
            [
                {"metric": {"le": "1", "__name__": "a"}, "values": [[1, "1"]]},
                {"metric": {"le": "1", "__name__": "b"}, "values": [[1, "1"]]},
            ],
            [{"metric": {"le": "x"}, "values": [[1, "1"]]}],
            [{"metric": {"le": "1"}, "values": []}],
            [{"metric": {"le": "1"}, "values": [[1, "abc"]]}],
        ]
    )


def dist(d):
    return {
        "rows": [list(x) for x in d.rows.iter_rows()],
        "columns": [list(x) for x in d.columns.iter_rows()],
        "series": [list(x) for x in d.series.iter_rows()],
        "scheme": {
            "kind": d.scheme.kind,
            "edges": list(d.scheme.edges),
            "schema": d.scheme.schema,
            "per_decade": d.scheme.per_decade,
            "width": d.scheme.width,
            "offset": d.scheme.offset,
        },
        "expr": d.expr,
        "caveats": list(d.caveats),
    }


cases = []
qcases = []
for i in range(420):
    k = r.random()
    base = 1_700_000_000
    ns, nt = r.randint(1, 3), r.randint(1, 5)
    if k < 0.4:
        res = classic(ns, nt, base)
    elif k < 0.6:
        res = vmrange(ns, nt, base)
    elif k < 0.85:
        res = native(ns, nt, base)
    elif k < 0.92:
        res = classic(1, nt, base) + native(1, nt, base)
    else:
        res = broken()
    src = r.choice(["default", "vm"])
    out = run(lambda: dist(H.from_matrix(src, res, "e")))
    cases.append({"source": src, "result": res, "r": out})
    if "ok" in out and i % 2 == 0:
        d = H.from_matrix(src, res, "e")
        qs = r.choice([[0.5, 0.9, 0.99], [0.5], [0.25, 0.75, 0.5, 0.25], [0.9, 0.999]])
        # low n gates: scale up some counts via the n of columns
        qcases.append(
            {
                "rows": out["ok"]["rows"],
                "columns": out["ok"]["columns"],
                "qs": qs,
                "r": run(lambda: Q.column_quantiles(d.rows, d.columns, qs)),
            }
        )
qcases.append(
    {
        "rows": [],
        "columns": [],
        "qs": [1.5],
        "r": run(lambda: Q.column_quantiles(d.rows.clear(), d.columns.clear(), [1.5])),
    }
)
# quantile_bucket
qb = []
for _ in range(1500):
    n = r.randint(0, 8)
    bs = []
    for _ in range(n):
        lo = r.choice([-math.inf, r.uniform(-5, 5), 0.0])
        hi = r.uniform(-5, 5) if lo == -math.inf else lo + r.choice([1.0, 0.5, math.inf])
        bs.append((lo, hi, r.choice([0.0, 1.0, r.random() * 10, 0.1, -1.0, 0.3])))
    q = r.choice([0.5, 0.9, 0.99, 0.999, r.random(), 0.0, 1.0])
    qb.append({"buckets": enc(bs), "q": q, "r": run(Q.quantile_bucket, bs, q)})
cum = []
for _ in range(1500):
    d = {}
    for le in r.sample(LES + [math.inf, 0.0, -1.0], r.randint(0, 6)):
        d[float(le)] = r.choice(
            [None, r.random() * 10, float(r.randint(0, 10)), math.nan, math.inf, 5.0]
        )
    cum.append({"cum": enc(list(d.items())), "r": run(H.cumulative_to_buckets, d)})
pairs = []
for _ in range(800):
    s = r.choice([0, 1, 2, 3, 4, -1, -2, 8])
    ps = [
        (2 ** (i * 2.0**-s), 2 ** ((i + 1) * 2.0**-s))
        for i in r.sample(range(-20, 20), r.randint(0, 4))
    ]
    if r.random() < 0.2:
        ps.append((-ps[0][1], -ps[0][0]) if ps else (0.0, 1.0))
    if r.random() < 0.1:
        ps.append((1.0, 3.0))
    if r.random() < 0.05:
        ps.append((1.0, math.inf))
    if r.random() < 0.1:
        ps.append((0.0, 0.001))
    if r.random() < 0.1:
        ps.append((2.0, 2.0))
    pairs.append({"pairs": enc(ps), "r": run(H.native_schema, ps)})
vm = [
    {"t": t, "r": run(H.parse_vmrange, t)}
    for t in [
        "1.000e+00...1.136e+00",
        "0...1.000e-09",
        "1.000e+18...+Inf",
        "bad",
        "2...1",
        "x...1",
        "1...1",
        " 1 ... 2 ",
        "1_0...2_0",
        "nan...1",
        "-Inf...0",
        "1.2...3...4",
    ]
]
hexpr = []
for sel in ['lat_bucket{job="a"}', "  x_bucket \n", "x"]:
    for by in [
        [],
        ["region"],
        ["le"],
        ["vmrange"],
        ["a-b"],
        [""],
        ["job\n"],
        ["é"],
        ["_x", "y9"],
        ["9a"],
    ]:
        for step in [60000, 15000, 90000, 3600000, 1500]:
            hexpr.append(
                {"selector": sel, "by": by, "step": step, "r": run(H.histogram_expr, sel, by, step)}
            )
write(
    "histogram",
    {
        "from_matrix": cases,
        "column_quantiles": qcases,
        "quantile_bucket": qb,
        "cumulative": cum,
        "native_schema": pairs,
        "parse_vmrange": vm,
        "histogram_expr": hexpr,
    },
)
