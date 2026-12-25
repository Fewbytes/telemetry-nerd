"""Fixture generator (run from the repo root: uv run python rust/tn-model/tests/gen/gen_coverage.py).

claim_coverage over hand-built cases (the shapes of tests/unit/test_coverage_check.py and the
edges of the port: CADENCE unknowns, post-gap spikes, percent rounding, name caps, source-filled
buckets) and seeded random fleets."""

import pathlib
import random
import sys

sys.path.insert(0, str(pathlib.Path(__file__).parent))
import polars as pl
from common import enc, write

from telemetry_nerd.core import claim_scope as CS
from telemetry_nerd.core.coverage_check import claim_coverage
from telemetry_nerd.model.bucket_state import LONG_GAP_MS, STATE_SCHEMA, Flag, State

STEP = 60_000
OK, PARTIAL, EMPTY, ABSENT, UNKNOWN, SUSPECT = (int(s) for s in State)


def rejoin_flags(states, step):
    flags, i = [0] * len(states), 0
    while i < len(states):
        j = i
        while j < len(states) and states[j] == EMPTY:
            j += 1
        bounded = j > i > 0 and j < len(states) and states[i - 1] == states[j] == OK
        if bounded and (j - i) * step >= LONG_GAP_MS:
            flags[i:j] = [int(Flag.LEFT_AND_REJOINED)] * (j - i)
        i = max(j, i + 1)
    return flags


def rows_of(per, step=STEP, obs=None, extra_flags=None, expected=4.0, t0=0):
    rows = []
    for sid, states in per.items():
        fl = rejoin_flags(states, step)
        for i, s in enumerate(states):
            o = obs[sid][i] if obs and sid in obs else (4.0 if s == OK else 0.0)
            f = fl[i] | ((extra_flags or {}).get(sid, {}).get(i, 0))
            rows.append({"ts_ms": t0 + (i + 1) * step, "series_id": sid, "observed": o,
                         "expected": expected, "state": s, "flags": f})  # fmt: skip
    return rows


cases = []


def case(rows, start, end, step=STEP, labels=None, selector=None, metric=None, pinned_expr=None):
    df = pl.DataFrame(rows, schema=STATE_SCHEMA)
    pinned = CS.pinned_matchers(pinned_expr) if pinned_expr else ()
    out = claim_coverage(df, start, end, step, labels=labels, selector=selector, metric=metric,
                         pinned=pinned)  # fmt: skip
    rows = [[x["ts_ms"], x["series_id"], x["observed"], x["expected"], x["state"], x["flags"]]
            for x in rows]  # fmt: skip
    cases.append({"rows": rows, "start": start, "end": end, "step": step, "labels": labels,
                  "selector": selector, "metric": metric, "pinned_expr": pinned_expr,
                  "out": enc([c.model_dump() for c in out])})  # fmt: skip


# --- single series (test_coverage_check.py, first part) ---
def one(states, start, end, obs=None):
    case(rows_of({"a": states}, obs={"a": obs} if obs else None), start, end)


one([OK] * 4, 0, 4 * STEP)
one([OK, UNKNOWN, OK], 0, 3 * STEP)
one([OK, OK, UNKNOWN], 0, 2 * STEP)
one([EMPTY, EMPTY, OK], 0, 3 * STEP)
one([EMPTY, OK, OK, OK], 0, 4 * STEP)
one([OK] * 3, 10 * STEP, 12 * STEP)
one([ABSENT, ABSENT, OK], 0, 2 * STEP)
one([OK, OK], 70_000, 110_000)
one([OK], STEP, 2 * STEP)
# percent rounding: 5/8 = 62.5% -> 62%, 3/8 = 37.5% -> 38%
one([PARTIAL, PARTIAL], 0, 2 * STEP, obs=[2.5, 2.5])
one([PARTIAL, PARTIAL], 0, 2 * STEP, obs=[1.5, 1.5])
one([PARTIAL, OK, OK, OK, OK, OK, OK, OK], 0, 8 * STEP, obs=[3.0] + [4.0] * 7)
one([PARTIAL] * 3, 0, 3 * STEP, obs=[1.0, 2.0, 3.0])

# --- fleets (second part) ---
N = 30
PODS = [f"p{i:02d}" for i in range(20)]
LABELS = {p: {"job": "api", "pod": p} for p in PODS}
SILENT = [OK] * 5 + [EMPTY] * 20 + [OK] * 5
W = (5 * STEP, 25 * STEP)


def fleet(**special):
    return rows_of({p: special.get(p, [OK] * N) for p in PODS})


def check(rows, selector, window=W, labels=LABELS, metric="up"):
    case(rows, *window, labels=labels, selector=selector, metric=metric)


check(fleet(p03=SILENT), 'up{pod="p03"}')
check(fleet(p03=SILENT), 'up{pod="p04"}')
check(fleet(p03=SILENT, p11=SILENT), 'up{job="api"}')
check(fleet(**{p: SILENT for p in PODS[:11]}), "up")
check(fleet(**{p: SILENT for p in PODS[:10]}), "up")
born = [ABSENT] * 10 + [OK] * 20
ended = [OK] * 15 + [EMPTY] * 15
check(fleet(p01=born, p02=ended), "up")
check(fleet(p02=[OK] * 27 + [EMPTY] * 3), "up", (0, N * STEP))
check(fleet(p02=[OK] * 8 + [EMPTY] * 22), 'up{pod="p02"}')
check(fleet(p01=[ABSENT] * 20 + [OK] * 10), 'up{pod="p01"}')
unk = fleet(p07=[OK] * 10 + [UNKNOWN] * 5 + [OK] * 15)
check(unk, 'up{pod="p01"}')
check(unk, 'up{pod="p07"}')
check(unk, "up")
head = [UNKNOWN] * 10 + [OK] * 20
check(fleet(**{p: head for p in PODS}), "up", (0, N * STEP))
check(fleet(p03=SILENT), 'up{pod="p03"} / on(pod) other{pod="p03"}')
check(fleet(p03=SILENT), 'label_replace(up{pod="p03"}, "x", "$1", "pod", "(.*)")')
agg = [{"ts_ms": STEP, "series_id": "j", "observed": 4.0, "expected": 4.0, "state": 0, "flags": 0}]
check(agg, 'up{pod="p03"}', (0, STEP), labels={"j": {"job": "api"}}, metric=None)
for sel in ['up{pod="nope"}', 'down{pod="p01"}', "rate(down[5m])", "down OFFSET 5m"]:
    check(fleet(), sel)
check(fleet(), 'up{pod="nope"}', metric=None)
for sel in ['rate(up{pod=~"p0[4-9]"}[5m])', 'sum by (pod) (rate(up{pod!="p03"}[5m]))',
            'up{pod!="p03"} offset 5m', 'max_over_time(up{pod!="p03"}[10m:1m])',
            'up{pod!="p03"} @ 1700000000', 'up{pod=~"p0"}', 'up{pod!~"p0[0-24-9]|p1."}',
            'up{pod="p03", zone="eu"}', 'up{pod!="p03", zone=~".*"}',
            'up{pod!="p03", zone!="x"}']:  # fmt: skip
    check(fleet(p03=SILENT), sel)
gap = [OK] * 8 + [EMPTY] * 6 + [OK] * 16
check(fleet(p05=gap), 'up{pod="p05"}', (0, N * STEP))
check(fleet(p05=[OK] * 8 + [EMPTY] * 2 + [OK] * 20), 'up{pod="p05"}', (0, N * STEP))
check(fleet(p05=gap), "up", (0, N * STEP))
check(fleet(p02=[ABSENT] * 3 + [OK] * 27), "up", (0, N * STEP))
check(fleet(p09=[ABSENT] * 27 + [OK] * 3), "up")

# --- port edges ---
# CADENCE unknowns: counted as missing, named; typical median fills expected
cad = {"p01": {3: int(Flag.CADENCE), 9: int(Flag.CADENCE)}}
cst = [OK] * 3 + [UNKNOWN] + [OK] * 5 + [UNKNOWN] + [OK] * 20
case(rows_of({p: cst if p == "p01" else [OK] * N for p in PODS[:4]}, extra_flags=cad),
     0, N * STEP, labels={p: LABELS[p] for p in PODS[:4]}, selector="up", metric="up")  # fmt: skip
case(rows_of({"p01": cst}, extra_flags=cad), 0, N * STEP)
# CADENCE with no OK/PARTIAL rows (median None) and with expected 0 (median 0.0 -> 1.0)
case(rows_of({"a": [UNKNOWN] * 3}, extra_flags={"a": {0: 32, 1: 32, 2: 32}}), 0, 3 * STEP)
case(rows_of({"a": [OK, UNKNOWN, OK]}, extra_flags={"a": {1: 32}}, expected=0.0), 0, 3 * STEP)
# post-gap spikes, one and several series
pg = {"a": {2: int(Flag.POST_GAP), 3: int(Flag.POST_GAP), 6: int(Flag.POST_GAP)}}
case(rows_of({"a": [OK] * 8}, extra_flags=pg), 0, 8 * STEP)
case(rows_of({"a": [OK] * 8, "b": [OK] * 8}, extra_flags={**pg, "b": {3: 16}}), 0, 8 * STEP,
     labels={"a": {"pod": "a"}, "b": {"pod": "b"}}, selector="up")  # fmt: skip
# source filled
case(rows_of({"a": [OK] * 3}, extra_flags={"a": {1: int(Flag.SOURCE_FILLED)}}), 0, 3 * STEP)
# no labels given, several series; more than MAX_NAMED silent
many = {f"s{i:02d}": SILENT if i < 14 else [OK] * N for i in range(30)}
case(rows_of(many), *W)
case(rows_of(many), *W, labels={s: {"instance": s, "job": "x"} for s in many}, selector="up")
# every series ABSENT in the window: none alive
case(rows_of({"a": [ABSENT] * 10 + [OK] * 5, "b": [ABSENT] * 10 + [OK] * 5}), 0, 5 * STEP)
# many distinct rejoin sets
rj = {f"r{i:02d}": [OK] * (2 + i) + [EMPTY] * 6 + [OK] * (22 - i) for i in range(12)}
case(rows_of(rj), 0, N * STEP)
case(rows_of({"a": [OK] * 8 + [EMPTY] * 6 + [OK] * 16}), 0, N * STEP,
     labels={"a": {}}, selector="up")  # fmt: skip
# identity label fallback (no known identity label): most distinct values
case(rows_of({"x": born, "y": [OK] * N, "z": [OK] * N}), 0, N * STEP,
     labels={"x": {"shard": "1", "job": "a"}, "y": {"shard": "2", "job": "a"},
             "z": {"shard": "3", "job": "b"}}, selector="up")  # fmt: skip
case(rows_of({"x": [OK] * 15 + [EMPTY] * 15}), 0, N * STEP,
     labels={"x": {"shard": "1"}}, selector="up")  # fmt: skip
case(rows_of({"x": [OK] * 15 + [EMPTY] * 15}), 0, N * STEP,
     labels={"x": {"shard": "1", "host": "h"}}, selector="up")  # fmt: skip
# pinned matchers
check(fleet(p03=SILENT), 'up{pod="p03"}')
case(fleet(p03=SILENT), *W, labels=LABELS, selector='up{pod="p03"}', metric="up",
     pinned_expr='sum by (pod) (up{job="api"})')  # fmt: skip

# --- seeded random ---
r = random.Random(39)
SELECTORS = [None, "up", 'up{pod="p1"}', 'up{pod=~"p[0-2]"}', 'up{job="b"}', 'up{zone="z"}',
             "down", 'sum(rate(up{pod!="p0"}[5m]))', 'label_replace(up, "a", "b", "c", "d")',
             'up{pod="p1"} / on(pod) up{pod="p1"}']  # fmt: skip
for _ in range(500):
    step = r.choice([60_000, 15_000, 30_000])
    n = r.randint(1, 30)
    nser = r.choice([1, 1, 2, 3, 5, 8, 14])
    per, extra, obs = {}, {}, {}
    labels = {}
    for k in range(nser):
        sid = f"s{k}"
        lb = {"pod": f"p{r.randint(0, 3)}", "job": r.choice(["a", "b"])}
        if r.random() < 0.3:
            lb["zone"] = "z"
        if r.random() < 0.1:
            lb = {}
        labels[sid] = lb
        states, cur = [], r.choice([OK, OK, ABSENT, EMPTY])
        while len(states) < n:
            states += [cur] * r.randint(1, 8)
            cur = r.choices([OK, PARTIAL, EMPTY, ABSENT, UNKNOWN, SUSPECT], [6, 2, 3, 1, 1, 1])[0]
        states = states[:n]
        per[sid] = states
        o, ef = [], {}
        for i, s in enumerate(states):
            o.append(4.0 if s == OK else float(r.randint(1, 3)) if s == PARTIAL else 0.0)
            f = 0
            if s == UNKNOWN and r.random() < 0.5:
                f |= int(Flag.CADENCE)
            if s == PARTIAL and r.random() < 0.2:
                f |= int(Flag.CADENCE)
            if r.random() < 0.08:
                f |= int(Flag.POST_GAP)
            if r.random() < 0.01:
                f |= int(Flag.SOURCE_FILLED)
            if r.random() < 0.03:
                f |= int(Flag.LEFT_AND_REJOINED)
            if f:
                ef[i] = f
        obs[sid], extra[sid] = o, ef
    rows = rows_of(per, step=step, obs=obs, extra_flags=extra, t0=1_700_000_000_000 // step * step)
    r.shuffle(rows)
    t0 = 1_700_000_000_000 // step * step
    a = t0 + r.randint(-3, n) * step + r.choice([0, 0, 0, step // 3])
    b = a + r.randint(0, n) * step + r.choice([0, 0, step // 2])
    sel = r.choice(SELECTORS)
    case(rows, a, b, step=step, labels=None if r.random() < 0.15 else labels, selector=sel,
         metric=r.choice(["up", None]),
         pinned_expr=r.choice([None, None, 'up{job="a"}']))  # fmt: skip

write("coverage_check", {"cases": cases})
