"""Bias test, h: numpy (P seeds of PCG64) vs the Rust kernel (R seeds) over a 96-point grid.
Per point z = (mean_py - mean_rs) / sqrt(var_py / P + var_rs / R): with no bias z ~ N(0, 1)
(a t with ~P - 1 df). Every point draws its own seeds (shared seeds would correlate the
points' errors: common random numbers). Reports the mean z (bias, se ~ 1 / sqrt(96)), its
sd, the share |z| > 2 and the mean relative difference. Run from the repo root with the
kernel installed: `uv run python rust/tn-nullsim/bench/parity2.py [P]`."""

import itertools
import sys

import numpy as np
import tn_nullsim

import telemetry_nerd.analysis.verdicts as V

P, R = int(sys.argv[1]) if len(sys.argv) > 1 else 8, 24
zs, rel = [], []
rng = np.random.default_rng(5)
for pt, (d, mexp, binom, at, pre) in enumerate(
    itertools.product(
        [1.0, 1.5, 3.0, 6.0], [2.0, 5.0, 20.0], [True, False], [None, 30], [False, True]
    )
):
    nb = rng.uniform(800, 1200, 60)
    nb[[7, 41]] = 0.0
    ok = nb > 0
    m = nb * mexp / 1000
    disp, phi, s, r, alpha = min(d, 1.3), 0.3, 1.1, 1.05, 0.05 / 6
    sims = V.null_sims(alpha / 2)
    py = []
    for seed in range(P):
        V.NULL_SEED = 0x7582 + 1000 * pt + seed
        py.append(
            V._null_h(
                V.CountNull(m, nb, ok, d, disp, binom, sims).draw(), at, pre, phi, s, r, alpha
            )
        )
    rs = [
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
            0x1_0000_0000 + 1000 * pt + seed,
            V.MAD_SCALE,
            V.CUSUM_K,
        )
        for seed in range(R)
    ]
    z = (np.mean(py) - np.mean(rs)) / np.sqrt(np.var(py, ddof=1) / P + np.var(rs, ddof=1) / R)
    zs.append(z)
    rel.append((np.mean(py) - np.mean(rs)) / np.mean(py))
zs = np.array(zs)
print(
    f"{len(zs)} points, numpy {P} seeds vs rust {R}: z mean {zs.mean():+.3f} (se {1 / np.sqrt(len(zs)):.3f}), sd {zs.std(ddof=1):.2f}, share |z|>2 {np.mean(abs(zs) > 2):.1%}, max |z| {abs(zs).max():.2f}"
)
print(
    f"relative mean diff (py - rs) / py: mean {np.mean(rel):+.3%}, max |.| {np.max(np.abs(rel)):.3%}"
)
