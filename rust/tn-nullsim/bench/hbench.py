"""h for one count role (60 blocks, 7200 windows): ms per call, numpy path vs the Rust kernel,
interleaved (a shared machine's load hits both alike); min over rounds. Run from the repo
root: `RAYON_NUM_THREADS=1 uv run python rust/tn-nullsim/bench/hbench.py [rounds]`."""

import os
import sys
import time

import numpy as np

import telemetry_nerd.analysis.verdicts as V

kernel = V._nullsim
print("rust kernel:", kernel is not None, "RAYON_NUM_THREADS", os.environ.get("RAYON_NUM_THREADS"))
rounds = int(sys.argv[1]) if len(sys.argv) > 1 else 5
rng = np.random.default_rng(1)
nb = rng.uniform(800, 1200, 60)
ok = np.ones(60, bool)
m = nb * 0.01
alpha = 0.05 / 6
for d, at, pre in [(3.0, None, False), (3.0, 30, True), (1.0, None, True)]:
    args = (
        m.tobytes(),
        nb.tobytes(),
        ok.tobytes(),
        d,
        1.5,
        True,
        V.null_sims(alpha / 2),
        at,
        pre,
        0.3,
        1.1,
        1.05,
        alpha,
    )
    best = {"numpy": 1e9, "rust": 1e9}
    for _ in range(rounds):
        for name, k, reps in [("numpy", None, 3), ("rust", kernel, 20)]:
            if name == "rust" and kernel is None:
                continue
            V._nullsim = k
            t = time.perf_counter()
            for _ in range(reps):
                h = V._count_null_h.__wrapped__(*args)
            best[name] = min(best[name], (time.perf_counter() - t) / reps * 1e3)
    V._nullsim = kernel
    sp = f", x{best['numpy'] / best['rust']:.1f}" if kernel is not None else ""
    print(f"d={d} at={at} pre={pre}: numpy {best['numpy']:.1f} ms, rust {best['rust']:.2f} ms{sp}")
