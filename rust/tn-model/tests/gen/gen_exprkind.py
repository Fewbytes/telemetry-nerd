"""Fixture generator (run from the repo root: uv run python rust/tn-model/tests/gen/gen_exprkind.py)."""

import pathlib
import sys

sys.path.insert(0, str(pathlib.Path(__file__).parent))
import random

from common import run, write
from corpus import corpus

from telemetry_nerd.analysis import exprkind as ek
from telemetry_nerd.analysis import mergekind as mk
from telemetry_nerd.charts.mergeability import check_aggregation
from telemetry_nerd.charts.name_facts import Facts
from telemetry_nerd.charts.units import nonmergeable_uses

r = random.Random(11)
from corpus import shaped

exprs = corpus(1150, seed=3) + shaped(350)
cases = []
for e in exprs:
    step = r.choice([15000, 60000, 300000, 3600000, 0, 90000])
    res = r.choice([15000, 60000, 5000, 30000])
    c = {
        "expr": e,
        "step": step,
        "res": res,
        "analyze": run(ek.analyze, e),
        "range_windows_ms": run(ek.range_windows_ms, e),
        "expand": run(ek.expand, e, step, res),
        "histogram_source": run(ek.histogram_source, e),
        "looks_like_histogram": run(ek.looks_like_histogram, e),
        "has_division": run(ek.has_division, e),
        "split_ratio": run(ek.split_ratio, e),
        "counter_rate_source": run(ek.counter_rate_source, e),
        "rate_functions": run(ek.rate_functions, e),
        "events_per_step": run(ek.events_per_step, e, step),
        "strip_comments": run(ek._strip_comments, e),
        "peel_parens": run(ek._peel_parens, e),
        "merge_kind": run(mk.merge_kind, e, step, res),
        "merge_kind_tile": run(mk.merge_kind, e, 60000, 60000),
        "nonmergeable": run(nonmergeable_uses, e),
        "nonmergeable_override": run(nonmergeable_uses, e, override=True),
    }
    if e.isascii():
        c["mask_strings"] = run(ek._mask_strings, e)
    cases.append(c)
stats = {
    "x": "percentile",
    "up": "mean",
    "x_bucket": "max",
    "http_requests_total": "count",
    "a:b:rate5m": "ratio",
    "foo_p95": "bogus",
}
look = lambda n: Facts(None, None, None, stats.get(n))
for c in cases[:800]:
    c["nonmergeable_custom"] = run(nonmergeable_uses, c["expr"], look)
qs = [
    0.5,
    0.9,
    0.95,
    0.99,
    0.999,
    0.0,
    1.0,
    -0.1,
    0.25,
    0.75,
    0.9999,
    0.123456789,
    1e-9,
    0.3,
    0.7,
    0.8,
    0.85,
    0.97,
    0.98,
    0.995,
]
qs += [r.random() for _ in range(300)]
mins = [{"q": q, "r": run(ek.min_samples, q)} for q in qs]
ops = [
    "sum",
    "avg",
    "max",
    "min",
    "sum_over_time",
    "max_over_time",
    "count_over_time",
    "avg_over_time",
    "count_weighted_mean",
    "ratio_of_sums",
    "quantile",
    "stddev",
]
statsl = [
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
]
checks = [
    {"statistic": s, "op": o, "override": ov, "r": run(check_aggregation, s, o, override=ov)}
    for s in statsl
    for o in ops
    for ov in (False, True)
]
write("exprkind", {"cases": cases, "min_samples": mins, "checks": checks})
