# /// script
# requires-python = ">=3.12"
# ///
"""Calibrate binding verdicts (bead czt.4) by seeded simulation.

Run from the repo root: `uv run python scripts/calibrate_verdicts.py [--seeds 400]`.

Synthetic RED (rate, errors, duration) and USE (utilization, saturation) windows from
tests/unit/verdict_sim.py: 1-min steps, 1 h windows, 4 previous windows as the reference. Per
scenario: share of seeds with any role flagged (quiet: the family-wise false-alarm rate at
alpha 5%), the share where the planted role is flagged, its onset error (median |onset - truth|
in minutes) and interval coverage, and for the two-signal scenario how often the order is
claimed correctly / wrongly / left as simultaneous (overlapping onset intervals).

Flagged = status changed (any model); special = the change holds under the cautious dispersion
model (Judgement.holds_cautious: what a special-cause label rests on, principle 16; bead 8jjy).
The clustered nulls draw errors in negative-binomial clusters in every window (now and the
reference), cluster size heterogeneous across windows; the rare one at a rate where the
reference windows often saw no error at all. The born-error scenarios (bead p9gx) give the
reference windows no error at all (an error counter born in now's window). The sparse-reference
scenarios (bead dxy3) give the reference windows ~1-3 errors an hour (often 1-3 events in all
four); their nulls report the errors role in the planted column (no onset). The gauge scenarios
(09qv.4) judge one quantised value role: a reference constant at 3 (no noise, no resolution:
insufficient data, noise_floor), and an integer gauge at 3 read at 2 or 4 in 1% of steps (no
within-window noise: the resolution's floor); on a constant reference the exact level model
judges (a held change: changed, special only under its cautious bound; a blip: insufficient).

`--only TEXT` runs the scenarios whose name contains TEXT; `--jobs N` spreads the seeds over N
processes.
"""

from __future__ import annotations

import argparse
import sys
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from telemetry_nerd.analysis.verdicts import judge_roles
from tests.unit.verdict_sim import (
    EPISODES,
    EPISODES_CLUSTERED,
    HETEROGENEOUS,
    SPARSE_1H,
    SPARSE_3H,
    SPARSE_3H_CLUSTERED,
    SPARSE_3H_VARYING,
    STEP_MS,
    Gauge,
    K,
    Scenario,
    cycles,
    gauge_cycles,
    gauge_inputs,
    red_inputs,
    ts,
    use_inputs,
)

T = ts()
CLUSTERED = Scenario(error_cluster=5, cluster_sd=0.5)
#: ~5 errors an hour in clusters of ~10: the reference windows often saw none
RARE = Scenario(error_share=5 / (3000 * 60), error_cluster=10, cluster_sd=0.5)
#: ~1 error an hour, independent: the reference windows mostly saw none
RARE_INDEPENDENT = Scenario(error_share=1 / (3000 * 60))
#: the reference windows saw no error (p9gx)
NO_ERRORS = Scenario(error_share=0.0)
SCENARIOS = [
    ("quiet RED", "red", None, {}),
    ("quiet USE", "use", None, {}),
    ("quiet RED, clustered errors (NB, size ~5, log-sd 0.5)", "red", CLUSTERED, {}),
    ("quiet RED, rare clustered errors (~5/h, size ~10)", "red", RARE, {}),
    ("quiet RED, rare independent errors (~1/h)", "red", RARE_INDEPENDENT, {}, RARE_INDEPENDENT),
    ("error burst x10, min 30-37", "red", Scenario(error_burst=(30, 37)), {"errors": 30}),
    ("latency median x1.6 from min 20", "red", Scenario(latency_shift=20), {"duration": 20}),
    (
        "error burst x3, min 30-37",
        "red",
        Scenario(error_burst=(30, 37), error_factor=3),
        {"errors": 30},
    ),
    (
        "latency median x1.2 from min 20",
        "red",
        Scenario(latency_shift=20, latency_factor=1.2),
        {"duration": 20},
    ),
    ("request rate x0.6 from min 30", "red", Scenario(rate_drop=30), {"rate": 30}),
    (
        "latency x1.6 from 20, then errors x10 at 40-47",
        "red",
        Scenario(latency_shift=20, error_burst=(40, 47)),
        {"duration": 20, "errors": 40},
    ),
    (
        "error burst x3, min 30-37, clustered errors",
        "red",
        Scenario(error_burst=(30, 37), error_factor=3, error_cluster=5, cluster_sd=0.5),
        {"errors": 30},
    ),
    (
        "saturation: util 0.97 min 20-40, queue x5 from 22",
        "use",
        Scenario(saturation=(20, 40)),
        {"utilization": 20, "saturation": 22},
    ),
    (
        "errors born: ~10/h in now, none in the reference",
        "red",
        Scenario(error_share=10 / (3000 * 60)),
        {"errors": 0},
        NO_ERRORS,
    ),
    (
        "errors born: ~30/h in now, none in the reference",
        "red",
        Scenario(error_share=30 / (3000 * 60)),
        {"errors": 0},
        NO_ERRORS,
    ),
    (
        "errors born: ~30/h in clusters of ~10 in now, none in the reference",
        "red",
        Scenario(error_share=30 / (3000 * 60), error_cluster=10, cluster_sd=0.5),
        {"errors": 0},
        NO_ERRORS,
    ),
    # sparse references (dxy3): the errors role in the planted column; None: no onset
    ("quiet RED, sparse errors (~3/h)", "red", SPARSE_3H, {"errors": None}, SPARSE_3H),
    (
        "quiet RED, sparse clustered errors (~3/h, size ~3)",
        "red",
        SPARSE_3H_CLUSTERED,
        {"errors": None},
        SPARSE_3H_CLUSTERED,
    ),
    (
        "quiet RED, sparse errors (~3/h) varying between windows (log-sd 0.5)",
        "red",
        SPARSE_3H_VARYING,
        {"errors": None},
        SPARSE_3H_VARYING,
    ),
    (
        "quiet RED, rare independent errors (~1/h), errors role",
        "red",
        SPARSE_1H,
        {"errors": None},
        SPARSE_1H,
    ),
    (
        "errors x10 on a sparse reference: ~1/h -> ~10/h",
        "red",
        Scenario(error_share=10 / (3000 * 60)),
        {"errors": 0},
        SPARSE_1H,
    ),
    (
        "errors x5 on a sparse reference: ~1/h -> ~5/h",
        "red",
        Scenario(error_share=5 / (3000 * 60)),
        {"errors": 0},
        SPARSE_1H,
    ),
    (
        "errors x5 on a sparse reference: ~3/h -> ~15/h",
        "red",
        Scenario(error_share=15 / (3000 * 60)),
        {"errors": 0},
        SPARSE_3H,
    ),
    (
        "errors x3 on a sparse reference: ~3/h -> ~9/h",
        "red",
        Scenario(error_share=9 / (3000 * 60)),
        {"errors": 0},
        SPARSE_3H,
    ),
    # the cautious dispersion's knowledge (09qv.11): errors in episodes as long as a window
    # (the reference often clean while now has one), few reference windows with overdispersed
    # counts whose clustering varies between windows; the errors role in the planted column
    ("quiet RED, errors in hour-long episodes (~30/h in 30% of windows)", "red", EPISODES,
     {"errors": None}, EPISODES),
    ("quiet RED, clustered errors in hour-long episodes (~30/h in 30%, size ~5)", "red",
     EPISODES_CLUSTERED, {"errors": None}, EPISODES_CLUSTERED),
    ("quiet RED, 3 reference windows, clustered errors (size ~5, log-sd 1)", "red",
     HETEROGENEOUS, {"errors": None}, HETEROGENEOUS, 3),
    ("quiet RED, 7 reference windows, clustered errors (size ~5, log-sd 1)", "red",
     HETEROGENEOUS, {"errors": None}, HETEROGENEOUS, 7),
    ("error burst x10, min 30-37, 3 reference windows, clustered (size ~5, log-sd 1)", "red",
     Scenario(error_burst=(30, 37), error_cluster=5, cluster_sd=1.0), {"errors": 30},
     HETEROGENEOUS, 3),
    # quantised gauges (09qv.4): the gauge role in the planted column
    ("gauge constant at 3, then +0.001 from min 30", "gauge", Gauge(at=30, tiny=0.001),
     {"gauge": 30}, Gauge()),
    ("gauge constant at 3, the same constant", "gauge", Gauge(), {"gauge": None}, Gauge()),
    ("quiet integer gauge at 3, +-1 in 1% of steps", "gauge", Gauge(flip=0.01), {"gauge": None},
     Gauge(flip=0.01)),
    ("quiet integer gauge at 3, +-1 in 5% of steps", "gauge", Gauge(flip=0.05), {"gauge": None},
     Gauge(flip=0.05)),
    ("integer gauge (+-1 in 1%) 3 -> 5 from min 30", "gauge", Gauge(flip=0.01, at=30, to=5.0),
     {"gauge": 30}, Gauge(flip=0.01)),
    ("integer gauge (+-1 in 1%) 3 -> 4 over the window", "gauge", Gauge(4.0, flip=0.01),
     {"gauge": None}, Gauge(flip=0.01)),
    ("replicas constant 3 -> 4 over the window", "gauge", Gauge(4.0), {"gauge": None}, Gauge()),
    ("replicas constant 3 -> 4 from min 30", "gauge", Gauge(at=30, to=4.0), {"gauge": 30},
     Gauge()),
    ("gauge constant at 3, a 2-step blip at 4 (min 30-31)", "gauge",
     Gauge(at=30, to=4.0, until=32), {"gauge": None}, Gauge()),
]  # fmt: skip


def onset_min(ms: int | None) -> float:
    return np.nan if ms is None else (ms - (T[0] - STEP_MS)) / STEP_MS


def _seed(args: tuple) -> tuple:
    """One seed of one scenario: (any flagged, any special, {role: (flagged, special, onset
    error, covers)}, order cluster ranks of the two planted roles)."""
    seed, kind, sc, null, truth, k = args
    if kind == "gauge":
        res, _, order = judge_roles(gauge_inputs(gauge_cycles(10_000 + seed, sc, null)), T, STEP_MS)
    else:
        cs = cycles(10_000 + seed, sc, k=k, null=null)
        inputs = red_inputs(cs) if kind == "red" else use_inputs(cs)
        res, _, order = judge_roles(inputs, T, STEP_MS)
    anyf = any(r.judgement.status == "changed" for r in res.values())
    anys = any(r.judgement.holds_cautious for r in res.values())
    anyi = any(r.judgement.status == "insufficient" for r in res.values())
    roles = {}
    for role, t in truth.items():
        j = res[role].judgement
        if j.status != "changed":
            roles[role] = (False, False, None, None)
            continue
        e = c = None
        if t is not None and j.onset and j.onset.at_ms is not None:
            e = abs(onset_min(j.onset.at_ms) - t)
            c = onset_min(j.onset.lo_ms) <= t <= onset_min(j.onset.hi_ms)
        roles[role] = (True, j.holds_cautious, e, c)
    ranks = None
    if len(truth) == 2 and all(res[r].judgement.status == "changed" for r in truth):
        a, b = sorted(truth, key=truth.get)  # a truly moved first
        ranks = tuple(next(i for i, c in enumerate(order.clusters) if r in c) for r in (a, b))
    return anyf, anys, anyi, roles, ranks


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--seeds", type=int, default=400)
    ap.add_argument("--only", default="")
    ap.add_argument("--jobs", type=int, default=1)
    args = ap.parse_args()
    print(
        "| scenario | any role flagged | any role special | any role insufficient | planted role(s) flagged | planted special | onset error (min) | onset interval covers | order right / wrong / simultaneous |"
    )
    print("|---|---|---|---|---|---|---|---|---|")
    pool = ProcessPoolExecutor(args.jobs) if args.jobs > 1 else None
    for name, kind, sc, truth, *given in SCENARIOS:
        if args.only not in name:
            continue
        anyf = anys = anyi = 0
        hit = dict.fromkeys(truth, 0)
        hits_c = dict.fromkeys(truth, 0)
        null = sc if isinstance(sc, Scenario) and sc.error_cluster is not None else None
        if null is not None:
            null = Scenario(error_share=sc.error_share, error_cluster=sc.error_cluster,
                            cluster_sd=sc.cluster_sd)  # fmt: skip
        if given:
            null = given[0]
        k = given[1] if len(given) > 1 else K
        err: list[float] = []
        cover = []
        right = wrong = simul = 0
        jobs = [(seed, kind, sc, null, truth, k) for seed in range(args.seeds)]
        out = pool.map(_seed, jobs, chunksize=8) if pool else map(_seed, jobs)
        for f, sp, ins, roles, ranks in out:
            anyf += f
            anys += sp
            anyi += ins
            for role, (fl, spc, e, c) in roles.items():
                hit[role] += fl
                hits_c[role] += spc
                if e is not None:
                    err.append(e)
                    cover.append(c)
            if ranks is not None:
                ca, cb = ranks
                if ca == cb:
                    simul += 1
                elif ca < cb:
                    right += 1
                else:
                    wrong += 1
        n = args.seeds
        hits = ", ".join(f"{r} {100 * h / n:.1f}%" for r, h in hit.items()) or "-"
        hitc = ", ".join(f"{r} {100 * h / n:.1f}%" for r, h in hits_c.items()) or "-"
        oe = f"{np.median(err):.1f}" if err else "-"
        cv = f"{100 * np.mean(cover):.1f}%" if cover else "-"
        od = f"{right} / {wrong} / {simul}" if len(truth) == 2 else "-"
        print(
            f"| {name} | {100 * anyf / n:.1f}% | {100 * anys / n:.1f}% | {100 * anyi / n:.1f}% "
            f"| {hits} | {hitc} | {oe} "
            f"| {cv} | {od} |",
            flush=True,
        )


if __name__ == "__main__":
    main()
