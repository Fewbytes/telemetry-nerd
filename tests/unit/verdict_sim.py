"""Seeded synthetic RED / USE windows for binding verdicts (bead czt.4).

Cycle 0 is now, cycles 1..k the reference windows. 1-min steps. Requests ~50/s with a per-cycle
level jitter and AR(1) noise; an error share of 0.2% with per-cycle jitter and AR(1)
overdispersion; lognormal latency (median 80 ms, sigma 0.5) with a jittered median, read as the
share of requests above a fixed edge (~p95); utilization ~0.4 and a queue ~2 with AR(1) noise.
Scenarios inject a change into cycle 0 only.
"""

from __future__ import annotations

import math
from dataclasses import dataclass, field
from statistics import NormalDist

import numpy as np

STEP_MS = 60_000
N = 60
K = 4
T0 = 1_800_000_000_000  # now's first step end
X_SLOW = 0.08 * math.exp(1.645 * 0.5)  # the reference's ~p95
_N = NormalDist()


def _ar(rng: np.random.Generator, n: int, phi: float, sd: float) -> np.ndarray:
    e = rng.normal(0, sd * math.sqrt(1 - phi * phi), n)
    x = np.empty(n)
    x[0] = rng.normal(0, sd)
    for i in range(1, n):
        x[i] = phi * x[i - 1] + e[i]
    return x


@dataclass
class Window:
    requests: np.ndarray
    errors: np.ndarray
    slow: np.ndarray
    rate: np.ndarray  # requests per second
    util: np.ndarray
    queue: np.ndarray
    median_s: np.ndarray = field(repr=False)


@dataclass
class Scenario:
    error_burst: tuple[int, int] | None = None  # [first, last] step, x10 errors
    latency_shift: int | None = None  # from this step, median x1.6
    saturation: tuple[int, int] | None = None  # util -> 0.97, queue x5
    rate_drop: int | None = None  # from this step, requests x rate_factor
    error_factor: float = 10.0
    latency_factor: float = 1.6
    rate_factor: float = 0.6
    error_share: float = 0.002
    #: the error share's per-window jitter (log-sd): its rate variation between windows
    error_jitter: float = 0.1
    #: errors in clusters (e.g. retries of one request): mean cluster size (geometric sizes,
    #: negative-binomial counts), drawn per window lognormal with this log-sd (heterogeneous
    #: clustering across windows); None: independent errors
    error_cluster: float | None = None
    cluster_sd: float = 0.0
    #: from this step, the window's level jitter (rate, error share, latency median) is drawn
    #: again: a level step of random size at the same phase of every window (zmx8: jitter keyed
    #: on clock hours, an hourly batch whose size varies), in now and the references alike
    jitter_step: int | None = None
    #: from this step, rate x step_factor, error share x step_factor, latency median x
    #: step_factor**0.5: a fixed level step (a cron job's load)
    fixed_step: int | None = None
    step_factor: float = 1.0
    #: errors in episodes as long as a window (09qv.11): each window has errors (at
    #: error_share) with this probability, else none; None: every window has them
    error_episode: float | None = None


#: sparse references (bead dxy3): ~1 / ~3 errors an hour (~3000 requests a minute), the four
#: reference windows often holding 1-3 / ~12 events in all; clustered: ~3 an hour in clusters
#: of ~3 (log-sd 0.5 across windows)
SPARSE_1H = Scenario(error_share=1 / (3000 * 60))
SPARSE_3H = Scenario(error_share=3 / (3000 * 60))
SPARSE_3H_CLUSTERED = Scenario(error_share=3 / (3000 * 60), error_cluster=3, cluster_sd=0.5)
#: ~3 an hour whose rate varies between windows (log-sd 0.5): the exact test's one-rate
#: assumption broken
SPARSE_3H_VARYING = Scenario(error_share=3 / (3000 * 60), error_jitter=0.5)
#: errors in episodes as long as a window (09qv.11): ~30 an hour in 30% of the windows, none
#: in the rest (independent, or in clusters of ~5 within an episode)
EPISODES = Scenario(error_share=30 / (3000 * 60), error_episode=0.3)
EPISODES_CLUSTERED = Scenario(
    error_share=30 / (3000 * 60), error_episode=0.3, error_cluster=5, cluster_sd=0.5
)
#: clustered errors whose cluster size varies a lot between windows (log-sd 1), for few
#: reference windows (09qv.11)
HETEROGENEOUS = Scenario(error_cluster=5, cluster_sd=1.0)


def window(rng: np.random.Generator, sc: Scenario | None = None, n: int = N) -> Window:
    sc = sc or Scenario()
    lam = 50 * math.exp(rng.normal(0, 0.05)) * np.exp(_ar(rng, n, 0.6, 0.03))
    jit = rng.normal(0, [0.05, 0.1, 0.03], (2, 3)) if sc.jitter_step is not None else None
    j_at = sc.jitter_step

    def jump(x: np.ndarray, i: int) -> None:
        if jit is not None:
            x[j_at:] *= math.exp(jit[1, i] - jit[0, i])
        if sc.fixed_step is not None:
            x[sc.fixed_step :] *= sc.step_factor ** (0.5 if i == 2 else 1.0)

    jump(lam, 0)
    if sc.rate_drop is not None:
        lam[sc.rate_drop :] *= sc.rate_factor
    req = rng.poisson(lam * 60).astype(float)
    p = sc.error_share * math.exp(rng.normal(0, sc.error_jitter)) * np.exp(_ar(rng, n, 0.5, 0.2))
    if sc.error_episode is not None and rng.random() >= sc.error_episode:
        p[:] = 0.0
    if sc.error_burst:
        a, b = sc.error_burst
        p[a : b + 1] *= sc.error_factor
    jump(p, 1)
    if sc.error_cluster is None:
        err = rng.binomial(req.astype(int), np.clip(p, 0, 1)).astype(float)
    else:
        size = max(1.0, sc.error_cluster * math.exp(rng.normal(0, sc.cluster_sd)))
        k = rng.binomial(req.astype(int), np.clip(p / size, 0, 1))
        extra = rng.negative_binomial(np.maximum(k, 1), 1 / size) * (k > 0)
        err = np.minimum(k + extra, req).astype(float)
    med = 0.08 * math.exp(rng.normal(0, 0.03)) * np.exp(_ar(rng, n, 0.6, 0.04))
    if sc.latency_shift is not None:
        med[sc.latency_shift :] *= sc.latency_factor
    jump(med, 2)
    p_slow = np.array([1 - _N.cdf((math.log(X_SLOW) - math.log(m)) / 0.5) for m in med])
    slow = rng.binomial(req.astype(int), p_slow).astype(float)
    util = 0.4 + rng.normal(0, 0.03) + _ar(rng, n, 0.7, 0.03)
    queue = 2 * math.exp(rng.normal(0, 0.1)) * np.exp(_ar(rng, n, 0.7, 0.15))
    if sc.saturation:
        a, b = sc.saturation
        util[a : b + 1] = 0.97 + rng.normal(0, 0.01, b + 1 - a)
        queue[a + 2 : b + 1] *= 5
    return Window(req, err, slow, req / 60, np.clip(util, 0, 1), queue, med)


def cycles(
    seed: int, sc: Scenario | None = None, k: int = K, null: Scenario | None = None
) -> list[Window]:
    """Now (`sc`) and k reference windows (`null`: the in-control process, default)."""
    rng = np.random.default_rng(seed)
    return [window(rng, sc)] + [window(rng, null) for _ in range(k)]


def ts(n: int = N) -> np.ndarray:
    return T0 + np.arange(n, dtype=np.int64) * STEP_MS


LOOKBACK_MS = 120_000  # rate() over 3 steps of 1 min: half its excess


def red_inputs(cs: list[Window]):
    from telemetry_nerd.analysis.verdicts import RoleInput

    now, refs = cs[0], cs[1:]
    return {
        "rate": RoleInput("value", now.rate, [r.rate for r in refs], lookback_ms=LOOKBACK_MS),
        "errors": RoleInput(
            "share", (now.errors, now.requests), [(r.errors, r.requests) for r in refs],
            lookback_ms=LOOKBACK_MS,
        ),
        "duration": RoleInput(
            "share", (now.slow, now.requests), [(r.slow, r.requests) for r in refs],
            lookback_ms=LOOKBACK_MS,
        ),
    }  # fmt: skip


def use_inputs(cs: list[Window]):
    from telemetry_nerd.analysis.verdicts import RoleInput

    now, refs = cs[0], cs[1:]
    return {
        "utilization": RoleInput("value", now.util, [r.util for r in refs], bound=1.0),
        "saturation": RoleInput("value", now.queue, [r.queue for r in refs]),
    }


#: a quantised gauge (09qv.4): a replica count or a held queue, reading `base` with each step off
#: by -1 or +1 with probability `flip` (rare readings); from step `at` (to `until`, exclusive: a
#: blip or a burst) it reads `to` (a step of whole units), or `base + tiny` (a change below any
#: resolution the reference shows)
@dataclass
class Gauge:
    base: float = 3.0
    flip: float = 0.0
    at: int | None = None
    to: float | None = None
    tiny: float = 0.0
    until: int | None = None


def gauge(rng: np.random.Generator, g: Gauge, n: int = N) -> np.ndarray:
    x = np.full(n, g.base)
    if g.at is not None:
        x[g.at : g.until] = g.to if g.to is not None else g.base + g.tiny
    if g.flip:
        u = rng.random(n)
        x = x - (u < g.flip / 2) + ((u >= g.flip / 2) & (u < g.flip))
    return x


def gauge_cycles(seed: int, now: Gauge, null: Gauge | None = None, k: int = K) -> list[np.ndarray]:
    """Now (`now`) and k reference windows (`null`; default: now's base and flips, no change)."""
    rng = np.random.default_rng(seed)
    null = null or Gauge(now.base, now.flip)
    return [gauge(rng, now)] + [gauge(rng, null) for _ in range(k)]


def gauge_inputs(cs: list[np.ndarray]):
    from telemetry_nerd.analysis.verdicts import RoleInput

    return {"gauge": RoleInput("value", cs[0], list(cs[1:]))}
