"""Fixture generator (run from the repo root: uv run python rust/tn-model/tests/gen/gen_observed.py)."""

import pathlib
import sys

sys.path.insert(0, str(pathlib.Path(__file__).parent))
import random

from common import run, write
from corpus import corpus, shaped

from telemetry_nerd.sources.observed import counts_are_observed, observed_count_query

r = random.Random(5)
exprs = corpus(2500, seed=21) + shaped(300, seed=9)
extra = [
    "x * 1e-3",
    "x / 1e+3",
    "-x",
    "+x",
    "1e3 * x",
    "x - -1",
    "2 * -x",
    "(a / b) * c",
    "avg(a / b)",
    "abs(a / b)",
    "sum by (job) (rate(a[5m]) / rate(b[5m]))",
    "a + b + c + d + e",
    "a/b/c/d",
    "histogram_quantile(0.9, sum by (le) (rate(x_bucket[5m])))",
    "x offset 5m",
    "x @ 100",
    "clamp(x, 0, 1)",
    "clamp(x, y, 1)",
    "topk(5, x)",
    "sum(x) by (job)",
    "sum by (job) (x) by (a)",
    "count_over_time(x[5m:1m])",
    "x[5m]",
    '{job="a"}',
    "1",
    "1 + 2",
    "inf",
    "nan * x",
    "0x1F * x",
    "x 1e",
    "1.e5 - x",
    ".5e-3+x",
    "x_e-3",
    "a1e-3",
    "foo:bar_e+1 * 2",
]
exprs += extra
cases = [
    {
        "expr": e,
        "step": (s := r.choice(["1m", "5m", "30s", "1h"])),
        "r": run(observed_count_query, e, s),
        "obs": run(counts_are_observed, e),
    }
    for e in exprs
]
write("observed", cases)
