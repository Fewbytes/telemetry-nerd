"""Fixture generator (run from the repo root: uv run python rust/tn-model/tests/gen/gen_gaps.py)."""

import pathlib
import sys

sys.path.insert(0, str(pathlib.Path(__file__).parent))
import random

import orjson
import polars as pl
from common import run, write
from corpus import corpus

from telemetry_nerd.catalog import family_query as FQ
from telemetry_nerd.model import member_gaps as M
from telemetry_nerd.model.series import BUCKET_SCHEMA, SERIES_SCHEMA, FetchResult

r = random.Random(13)
gaps = []
for _ in range(400):
    step = r.choice([60000, 15000, 30000])
    nser = r.randint(0, 5)
    series, buckets = [], []
    for i in range(nser):
        lb = {"pod": f"p{r.randint(0, 3)}", "job": r.choice(["a", "b", "é"])}
        if r.random() < 0.3:
            lb["zone"] = "z"
        sid = f"s{r.randint(0, 9)}"
        series.append({"series_id": sid, "labels": orjson.dumps(lb).decode()})
        start = r.randint(0, 4)
        for t in range(start, r.randint(start, 15)):
            if r.random() < 0.75:
                buckets.append(
                    {
                        "ts_ms": 1_700_000_000_000 - 1_700_000_000_000 % step + t * step,
                        "series_id": sid,
                        "avg": 1.0,
                        "min": 1.0,
                        "max": 1.0,
                        "count": 1,
                    }
                )
    if r.random() < 0.1:
        buckets.append(
            {
                "ts_ms": 1_700_000_000_000,
                "series_id": "ghost",
                "avg": 1.0,
                "min": 1.0,
                "max": 1.0,
                "count": 1,
            }
        )
    r.shuffle(buckets)
    fr = FetchResult(
        pl.DataFrame(buckets, schema=BUCKET_SCHEMA), pl.DataFrame(series, schema=SERIES_SCHEMA)
    )
    out = M.member_gaps(fr, step)
    gaps.append(
        {
            "buckets": [[b["ts_ms"], b["series_id"]] for b in buckets],
            "series": [[s["series_id"], s["labels"]] for s in series],
            "step": step,
            "r": [g.to_row() for g in out],
            "msg": [M.gap_caveat(g).message for g in out],
        }
    )
pres = [{"e": e, "r": M.presence_expr(e)} for e in corpus(1500, seed=31)]
pres += [
    {"e": e, "r": M.presence_expr(e)}
    for e in [
        '# é comment\nrate(x{a="é"}[5m])',
        'sum(rate(x_sum{service="payment"}[5m]))/sum(rate(x_count[5m]))',
        "x",
        "rate( x [5m])",
        "é + rate(y[1m])",
    ]
]
FAMS = {"airflow_ti_finish_*_removed", "a_*", "x_*_y", "b*c", "two_*_*"}
fam = lambda t: t in FAMS
base = [
    'airflow_ti_finish_*_removed{job="x"}',
    'sum by (dimension) (airflow_ti_finish_*_removed{job="x"})',
    "rate(airflow_ti_finish_*_removed[5m])",
    'up{job="airflow_ti_finish_*_removed"} + airflow_ti_finish_*_removed',
    "a_* / x_*_y",
    "a*b*c",
    "qa_*",
    "rate(a_* [5m])",
    "increase(x_*_y{a='1'}[1h])",
    "two_*_* + 1",
    "unknown_*",
    'sum(rate(a_*{x="a*b"}[5m])) by (le)',
    "[a_*]",
    ":a_*",
    '"a_*"',
    "a_*{}",
    'a_* {b="c", }',
    "avg_over_time(b*c[5m:1m])",
    'rate(a_*{job="x"}[5m]) * on(job) a_*',
    "f(a_*)",
    "a_*{x=`raw*`}",
    "a_*  {x='q\\'s'}",
]
fq = []
for e in base + [
    x.replace("x_bucket", "a_*").replace("http_requests_total", "x_*_y").replace("up", "b*c")
    for x in corpus(400, seed=8)
]:
    for kn in (False, True):
        fq.append({"e": e, "kn": kn, "r": run(FQ.rewrite, e, fam, keeps_names=kn)})
nr = [
    {"t": t, "r": run(FQ.name_regex, t)} for t in ["a_*", "*", "a.b_*_c+d", "two_*_*", "none", "x*"]
]
write("member_gaps", {"gaps": gaps, "presence": pres})
write("family_query", {"rewrite": fq, "name_regex": nr})
