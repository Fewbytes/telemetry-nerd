"""Fixture generator (run from the repo root: uv run python rust/tn-model/tests/gen/gen_samples.py).

scan_series / pool / characteristic_range (analysis/samples.py) over random series: counters with
resets, gauges, constants, integers, negatives, None and non-finite gaps, short and long."""

import math
import pathlib
import random
import sys

sys.path.insert(0, str(pathlib.Path(__file__).parent))
from common import enc, write

from telemetry_nerd.analysis.samples import characteristic_range, pool, scan_series

r = random.Random(17)


def series(kind: str, n: int) -> list:
    out, v = [], r.uniform(0, 100)
    for _ in range(n):
        if kind == "counter":
            v = 0.0 if r.random() < 0.05 else v + r.choice([0, 0, r.uniform(0, 10)])
        elif kind == "gauge":
            v = v + r.gauss(0, 5)
        elif kind == "int":
            v = float(r.randint(-3, 50))
        elif kind == "const":
            v = 7.0
        elif kind == "tiny":
            v = r.uniform(-1e-9, 1e-9) * 10 ** r.randint(-5, 5)
        else:
            v = r.choice([0.1, 0.2, 0.3, 1 / 3, 2.5, -0.5])
        x = v
        p = r.random()
        if p < 0.04:
            x = None
        elif p < 0.05:
            x = r.choice([math.nan, math.inf, -math.inf])
        out.append(x)
    return out


cases = []
for i in range(200):
    groups = [
        series(
            r.choice(["counter", "gauge", "int", "const", "tiny", "mix"]),
            r.choice([0, 1, 2, 5, 9, 10, 11, 25, 31, 60, 121, 300]),
        )
        for _ in range(r.randint(0, 5))
    ]
    per = [scan_series(g) for g in groups]
    st = pool(per)
    flat = [x for g in groups for x in g]
    cr = characteristic_range(flat)
    cases.append(
        {
            "groups": enc(groups),
            "per": enc(per),
            "pool": enc(st),
            "props": [st.counter_like, st.gauge_like, st.grows_only, st.nonnegative, st.verdict],
            "range": enc(cr),
            "claim": enc(cr.claim_value("30m", st.series)) if cr else None,
        }
    )
write("samples", cases)
