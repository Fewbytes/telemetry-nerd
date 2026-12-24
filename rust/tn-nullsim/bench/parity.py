"""h: Python (numpy PCG64) vs Rust (tn_nullsim) over a grid, against the simulation's own sd
(sd of h over 12 Rust seeds at each point)."""

import itertools

import numpy as np
import tn_nullsim

import telemetry_nerd.analysis.verdicts as V

rows = []
rng = np.random.default_rng(5)
for d, mexp, binom, at, pre in itertools.product(
    [1.0, 1.5, 3.0, 6.0], [2.0, 5.0, 20.0], [True, False], [None, 30], [False, True]
):
    nb = rng.uniform(800, 1200, 60)
    nb[[7, 41]] = 0.0
    ok = nb > 0
    m = nb * mexp / 1000
    disp, phi, s, r, alpha = min(d, 1.3), 0.3, 1.1, 1.05, 0.05 / 6
    sims = V.null_sims(alpha / 2)
    args = (m, nb, ok, d, disp, binom, sims, at, pre, phi, s, r, alpha)
    zs = V.CountNull(m, nb, ok, d, disp, binom, sims).draw()
    h_py = V._null_h(zs, at, pre, phi, s, r, alpha)
    hs = [
        tn_nullsim.null_h(
            m.tolist(),
            nb.tolist(),
            ok.tolist(),
            d,
            disp,
            binom,
            sims,
            at,
            pre,
            phi,
            s,
            r,
            alpha,
            seed,
            V.MAD_SCALE,
            V.CUSUM_K,
        )
        for seed in range(0x7582, 0x7582 + 12)
    ]
    h_rs, sd = hs[0], float(np.std(hs, ddof=1))
    rows.append((d, mexp, binom, at, pre, h_py, h_rs, sd, np.mean(hs)))
rel = [abs(a - b) / a for *_, a, b, _, _ in rows]
zsc = [abs(a - b) / sd for *_, a, b, sd, _ in rows]
zmean = [(a - mu) / sd for *_, a, b, sd, mu in rows]
print(
    f"{len(rows)} points; max |h_py - h_rs| / h_py = {max(rel):.3%} (median {np.median(rel):.3%})"
)
print(
    f"sim sd of h / h: median {np.median([sd / b for *_, b, sd, _ in rows]):.3%}, max {max(sd / b for *_, b, sd, _ in rows):.3%}"
)
print(
    f"|h_py - h_rs| / sd: max {max(zsc):.2f}, median {np.median(zsc):.2f}, share > 2: {np.mean(np.array(zsc) > 2):.1%} (two independent draws: sqrt(2) sd)"
)
print(
    f"(h_py - mean of 12 rust seeds) / sd: mean {np.mean(zmean):+.2f}, max |.| {max(map(abs, zmean)):.2f}"
)
worst = max(rows, key=lambda r: abs(r[5] - r[6]) / r[7])
print(
    "worst point (d, m, binomial, at, pre, h_py, h_rs, sd):",
    [round(x, 4) if isinstance(x, float) else x for x in worst[:8]],
)
