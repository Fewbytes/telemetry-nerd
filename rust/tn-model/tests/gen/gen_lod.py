# ruff: noqa: B023, PLC3002, RUF007 -- fixture generator: each lambda runs at once, inside the loop
"""Fixture generator (run from the repo root: uv run python rust/tn-model/tests/gen/gen_lod.py)."""

import pathlib
import sys

sys.path.insert(0, str(pathlib.Path(__file__).parent))
import math
import random

import numpy as np
import polars as pl
from common import enc, run, write

from telemetry_nerd.analysis import distlod as D
from telemetry_nerd.analysis import fraction as F
from telemetry_nerd.analysis import outcome as O
from telemetry_nerd.analysis import resample as R
from telemetry_nerd.charts.ycontext import selector_parts
from telemetry_nerd.model.distribution import COLUMN_SCHEMA, DIST_SCHEMA, BucketScheme
from telemetry_nerd.model.series import BUCKET_SCHEMA
from telemetry_nerd.model.time import TimeRange

r = random.Random(77)
LES = [0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 25.0, 50.0, 100.0]


def scheme_rows():
    kind = r.choice(["classic", "custom", "native", "vmrange", "linear", "none", "native"])
    rows = []
    sids = r.sample(["s1", "s2", "s3", "a0"], r.randint(1, 3))
    if kind in ("classic", "custom"):
        edges = sorted(r.sample(LES, r.randint(1, len(LES))))
        sch = BucketScheme(kind, edges=tuple(edges))
        bks = [(-math.inf, edges[0])] + list(zip(edges, edges[1:])) + [(edges[-1], math.inf)]
        if r.random() < 0.1:
            bks.append((edges[-1], edges[-1] * 2))
        if r.random() < 0.1:
            bks.append((edges[0] / 2, edges[0]))
    elif kind == "native":
        sch = BucketScheme("native", schema=r.choice([0, 1, 2, 3]))
        bks = []
        for s in r.sample([0, 1, 2, 3, 4], r.randint(1, 2)):
            for i in range(r.randint(-12, 0), r.randint(1, 30)):
                bks.append((2 ** (i * 2.0**-s), 2 ** ((i + 1) * 2.0**-s)))
        bks.append((-0.001, 0.001))
        if r.random() < 0.3:
            bks.append((-2.0, -1.0))
        if r.random() < 0.2:
            bks.append((8.0, math.inf))
    elif kind == "vmrange":
        sch = BucketScheme("vmrange", per_decade=18)
        bks = [
            (10 ** (k / 18), 10 ** ((k + 1) / 18))
            for k in range(r.randint(-15, 0), r.randint(1, 40))
        ]
        bks.append((0.0, 1e-9))
        if r.random() < 0.2:
            bks.append((1e18, math.inf))
    else:
        sch = (
            BucketScheme(kind, width=1.0, offset=0.0) if kind == "linear" else BucketScheme("none")
        )
        bks = [(float(i), float(i + 1)) for i in range(r.randint(1, 30))]
    for sid in sids:
        for t in range(r.randint(1, 4)):
            ts = 1_700_000_040_000 + t * r.choice([15000, 60000, 7000])
            for lo, hi in r.sample(bks, r.randint(1, min(len(bks), 30))):
                rows.append((ts, sid, lo, hi, r.choice([1.0, 2.0, 0.5, r.random() * 9, 3.0, 0.1])))
    r.shuffle(rows) if r.random() < 0.5 else None
    return sch, rows


def df_rows(rows):
    return pl.DataFrame(
        {
            "ts_ms": [x[0] for x in rows],
            "series_id": [x[1] for x in rows],
            "bucket_lo": [x[2] for x in rows],
            "bucket_hi": [x[3] for x in rows],
            "count": [x[4] for x in rows],
        },
        schema=DIST_SCHEMA,
    )


def cols_from(rows, cover=False):
    keys = {}
    for ts, sid, lo, hi, c in rows:
        keys[(sid, ts)] = keys.get((sid, ts), 0.0) + c
    d = {
        "ts_ms": [k[1] for k in keys],
        "series_id": [k[0] for k in keys],
        "n": [v + r.choice([0.0, 0.5, 3.0]) for v in keys.values()],
    }
    df = pl.DataFrame(d, schema=COLUMN_SCHEMA)
    return df.with_columns(pl.lit(r.randint(1, 2), pl.Int64).alias("cover")) if cover else df


def tl(df):
    return [list(x) for x in df.iter_rows()]


def sch_json(s):
    return {
        "kind": s.kind,
        "edges": list(s.edges),
        "schema": s.schema,
        "per_decade": s.per_decade,
        "width": s.width,
        "offset": s.offset,
    }


mv, rt, wh = [], [], []
for _ in range(170):
    sch, rows = scheme_rows()
    df = df_rows(rows)
    mr = r.choice([1, 2, 3, 4, 5, 8, 10, 0, 50])
    mv.append(
        {
            "rows": enc(rows),
            "scheme": enc(sch_json(sch)),
            "max_rows": mr,
            "r": run(lambda: (lambda o: [tl(o[0]), o[1]])(D.merge_values(df, sch, mr))),
        }
    )
    cols = cols_from(rows, cover=True)
    k = r.choice([60000, 120000, 300000, 45000])
    rt.append(
        {
            "rows": enc(rows),
            "cols": tl(cols),
            "k": k,
            "r": run(lambda: (lambda o: [tl(o[0]), tl(o[1])])(D.rebucket_time(df, cols, k))),
        }
    )
    cols2 = cols_from(rows)
    step = r.choice([15000, 60000, 7000])
    a = 1_700_000_040_000 + r.randint(-60000, 60000)
    b = a + r.randint(0, 200000)
    wh.append(
        {
            "rows": enc(rows),
            "cols": tl(cols2),
            "step": step,
            "start": a,
            "end": b,
            "r": run(D.window_histogram, df, cols2, step, a, b),
        }
    )


# resample
def buckets():
    out = []
    for sid in r.sample(["a", "b", "c"], r.randint(1, 3)):
        for i in range(r.randint(1, 12)):
            ts = (
                r.choice([0, 1_700_000_000_000])
                + i * r.choice([15000, 60000, 10000])
                + r.choice([0, 0, 1, -1])
            )

            def v():
                k = r.random()
                return None if k < 0.12 else math.nan if k < 0.2 else r.uniform(-5, 100)

            out.append(
                {
                    "ts_ms": ts,
                    "series_id": sid,
                    "avg": v(),
                    "min": v(),
                    "max": v(),
                    "count": None if r.random() < 0.1 else r.randint(0, 20),
                }
            )
    return out


rb = []
KINDS = ["sample_mean", "time_mean", "sum", "max", "min", "ratio", "quantile", "unknown"]
for _ in range(330):
    bs = buckets()
    df = pl.DataFrame(bs, schema=BUCKET_SCHEMA)
    kind = r.choice(KINDS)
    k = r.choice([60000, 120000, 300000, 30000])
    rb.append(
        {
            "buckets": enc(bs),
            "k": k,
            "kind": kind,
            "r": run(lambda: [enc(list(x)) for x in R.rebucket(df, k, kind).iter_rows()]),
        }
    )
rb.append(
    {
        "buckets": [],
        "k": 60000,
        "kind": "bogus",
        "r": run(
            lambda: [
                list(x)
                for x in R.rebucket(
                    pl.DataFrame([], schema=BUCKET_SCHEMA), 60000, "bogus"
                ).iter_rows()
            ]
        ),
    }
)
cs = []
for _ in range(400):
    step = r.choice([15000, 60000, 1000, 7000])
    a = r.randint(0, 10**9)
    rng = TimeRange(a, a + r.randint(1, 10**8))
    w = r.choice([0, 1, 100, 800, 1500])
    kind = r.choice(KINDS)
    ck = r.random() < 0.7
    cap = r.choice([100, 2000, 50])

    def req():
        try:
            return {"ok": R.require_mergeable("spc", kind, step, rng, cap, ck)}
        except R.NotApplicable as e:
            return {"na": str(e), "cond": e.condition}

    cs.append(
        {
            "step": step,
            "start": rng.start_ms,
            "end": rng.end_ms,
            "w": w,
            "kind": kind,
            "ck": ck,
            "cap": cap,
            "coarse": R.coarse_step(step, rng, w),
            "cond": R.mergeable_over_time(kind, ck),
            "req": req(),
        }
    )
mr = []
for _ in range(300):
    n = r.randint(1, 30)
    ts = sorted(r.randint(0, 10**7) for _ in range(n))
    num = [r.uniform(0, 10) if r.random() > 0.05 else math.nan for _ in range(n)]
    den = [r.uniform(0, 10) for _ in range(n)]
    k = r.choice([60000, 300000, 1000000])
    o = R.merge_ratio_parts(np.array(ts), np.array(num), np.array(den), k)
    mr.append(
        {
            "ts": ts,
            "num": enc(num),
            "den": enc(den),
            "k": k,
            "r": enc([o[0].tolist(), o[1].tolist(), o[2].tolist()]),
        }
    )
# lod
ld = []
for _ in range(90):
    bs = buckets()
    df = pl.DataFrame(bs, schema=BUCKET_SCHEMA)
    step = r.choice([15000, 60000])
    rng = TimeRange(1_700_000_000_000, 1_700_000_000_000 + r.randint(1, 10**7))
    w = r.choice([1, 10, 100, 1000])
    kind = r.choice(KINDS)
    ld.append(
        {
            "buckets": enc(bs),
            "step": step,
            "start": rng.start_ms,
            "end": rng.end_ms,
            "w": w,
            "kind": kind,
            "r": run(
                lambda: (lambda o: [[enc(list(x)) for x in o[0].iter_rows()], o[1]])(
                    R.lod(df, step, rng, w, kind)
                )
            ),
        }
    )
# fraction
fr = []
for _ in range(1200):
    s = r.choice([0.0, 1.0, r.uniform(0, 50), 3.5, -1.0, math.nan])
    n = r.choice([0.0, 10.0, r.uniform(0, 100), -1.0, 1e-9, 1e6, math.nan, math.inf])
    z = r.choice([F.Z95, 1.0, 2.5758])
    fr.append({"s": enc(s), "n": enc(n), "z": z, "r": enc(F.wilson(s, n, z))})
fo = []
for _ in range(1200):
    m = r.randint(0, 8)
    los, his, cs_ = [], [], []
    for _ in range(m):
        lo = r.choice([-math.inf, r.uniform(-5, 5), 0.0, 1.0])
        hi = r.uniform(-5, 5) if lo == -math.inf else lo + r.choice([1.0, 0.5, math.inf])
        los.append(lo)
        his.append(hi)
        cs_.append(r.choice([0.0, 1.0, r.random() * 10, 0.1, -1.0, 2.0]))
    x = r.choice([0.0, 1.0, 0.5, r.uniform(-6, 6), math.inf, -math.inf])
    o = F.fraction_over(los, his, cs_, x)
    fo.append(
        {
            "lo": enc(los),
            "hi": enc(his),
            "c": enc(cs_),
            "x": enc(x),
            "r": None
            if o is None
            else enc(
                {
                    "n": o.n,
                    "above": o.above,
                    "inside": o.inside,
                    "bucket": o.bucket,
                    "exact": o.exact,
                    "lo": o.lo,
                    "hi": o.hi,
                }
            ),
        }
    )
# outcome
vals = [
    "200",
    "201",
    "301",
    "404",
    "500",
    "503",
    "5xx",
    "2xx",
    "ok",
    "OK",
    " Ok ",
    "error",
    "true",
    "false",
    "1",
    "0",
    "",
    "none",
    "None",
    "timeout",
    "weird",
    "ERR",
    "199",
    "600",
    "50",
    "5000",
    "٥٠٠",
    "canceled",
    "DEADLINE_EXCEEDED",
    "Σ",
    "succeeded",
]
oc = [
    {"label": l, "value": v, "r": O.classify_value(l, v)}
    for l in O.OUTCOME_LABELS + ("other",)
    for v in vals
]
cl = []
for _ in range(150):
    l = r.choice(O.OUTCOME_LABELS)
    vs = [r.choice(vals) for _ in range(r.randint(0, 8))]
    cl.append({"label": l, "values": vs, "r": enc(O.classify(l, vs))})
cand = []
names = list(O.OUTCOME_LABELS) + ["job", "instance", "le"]
for _ in range(60):
    ln = r.sample(names, r.randint(0, 6))
    cand.append({"names": ln, "r": O.candidate_labels(ln)})
sels = [
    "x",
    'x{job="a"}',
    ' x { job="a" , } ',
    '{job="a"}',
    "rate(x[5m])",
    'x{a="{"}',
    "a:b_c",
    '  lat_bucket{le="1"}\n',
    "x{}",
    "9x",
    "x y",
]
am = []
for s in sels:
    for vs in [("200",), ("a.b", "c|d"), (), ("x y", "#", "tab\t", "a-b", "é")]:
        am.append({"sel": s, "values": list(vs), "r": run(O.add_matcher, s, "status_code", vs)})
sp = [{"e": s, "r": enc(selector_parts(s))} for s in sels + ["x\n", "x{\n}", ""]]
write("distlod", {"merge_values": mv, "rebucket_time": rt, "window_histogram": wh})
write("resample", {"rebucket": rb, "conditions": cs, "merge_ratio_parts": mr, "lod": ld})
write(
    "fraction_outcome",
    {
        "wilson": fr,
        "fraction_over": fo,
        "classify_value": oc,
        "classify": cl,
        "candidates": cand,
        "add_matcher": am,
        "selector_parts": sp,
    },
)
