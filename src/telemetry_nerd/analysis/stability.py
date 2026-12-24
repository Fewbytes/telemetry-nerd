"""Is a series stable? Trend, level shifts, stationarity, variance, shape (bead lkn.1).

Pure numpy. Every interval uses the effective sample size (autocorr.tau_int), never raw n;
gaps contribute no pairs and are never interpolated. Closed forms instead of scipy (stats.py);
KPSS critical values from the paper's table.
Design: docs/superpowers/specs/2026-10-02-series-diagnostics-design.md.
"""

from __future__ import annotations

import math
from dataclasses import dataclass, field, replace
from itertools import pairwise

import numpy as np

from telemetry_nerd.analysis.autocorr import ar1, n_eff, tau_int
from telemetry_nerd.analysis.conditions import Condition
from telemetry_nerd.analysis.fraction import wilson
from telemetry_nerd.analysis.spectrum import lomb_scargle
from telemetry_nerd.analysis.stats import (
    MAD_VAR,
    kolmogorov_sf,
    kuiper_sf,
    robust_sigma,
    t_ppf,
    z_of,
)

ALPHA = 0.01
MIN_SEGMENT = 8
MAX_CHANGEPOINTS = 3
PHI_CAP = 0.99  # long-run variance sigma_e / (1 - phi) explodes near a random walk
PHI_SE_CAUTIOUS = 1.0  # the cautious level-shift model: phi this many SEs above its estimate
# fitted mean-model parameters behind a changepoint test's residuals (the AR(1) bias count):
# a step = 2 segment means + its selected boundary; a pulse = 3 means + 2 selected boundaries
K_STEP, K_PULSE = 3, 5
MIN_N_PER_PARAM = 8  # ar1_phi_unbiased: first-order bias correction from n = 8k; below, gain held
SHIFT_METHOD = (
    "Assumes piecewise-constant means with AR(1) noise. CUSUM changepoint (Kolmogorov step / Kuiper pulse null, Bonferroni), AR(1) long-run sigma "
    "of the split residuals; phi bias-corrected (Kendall / Marriott-Pope form, k by simulation: "
    "a mean or a selected boundary each 1; gain held at 8/5 under 8k points). Point model p; "
    "cautious p_cautious: phi + 1 asymptotic SE of raw phi; label and 99% interval rest on it. "
    "Simulated FAR <= 1% at phi <= 0.8, n >= 64; ~2% at phi 0.9, n 64; up to ~3.5% at phi 0.9 under 40 points"
)
# each shift's evidence carries this short form; the series states SHIFT_METHOD once, in
# `stability.shift_method` (pz9o: 3 + 3 shifts repeated ~2.7 KB of the same text)
SHIFT_METHOD_SHORT = (
    "CUSUM changepoint, AR(1) noise, cautious phi; 99% interval "
    "(full method: stability.shift_method)"
)
KPSS_LEVEL = ((0.10, 0.347), (0.05, 0.463), (0.025, 0.574), (0.01, 0.739))
BIMODAL_BC = 5 / 9
HOUR_MS = 3_600_000


# seasonal ---------------------------------------------------------------------
def harmonic_design(t_s: np.ndarray, periods_s: list[float]) -> np.ndarray:
    cols = [np.ones_like(t_s, dtype=float)]
    for p in periods_s:
        w = 2 * np.pi * t_s / p
        cols += [np.sin(w), np.cos(w)]
    return np.column_stack(cols)


@dataclass(frozen=True)
class Harmonics:
    """Sinusoids at given periods fitted by least squares; `curve` excludes the intercept."""

    periods_s: list[float]
    coef: np.ndarray

    def curve(self, t_s: np.ndarray) -> np.ndarray:
        if not self.periods_s:
            return np.zeros_like(t_s, dtype=float)
        return harmonic_design(t_s, self.periods_s)[:, 1:] @ self.coef[1:]

    def amplitudes(self) -> list[float]:
        return [float(math.hypot(self.coef[1 + 2 * i], self.coef[2 + 2 * i])) for i in range(len(self.periods_s))]  # fmt: skip


def fit_harmonics(t_s: np.ndarray, y: np.ndarray, periods_s: list[float]) -> Harmonics:
    if not periods_s:
        return Harmonics([], np.array([float(np.mean(y))]))
    coef, *_ = np.linalg.lstsq(harmonic_design(t_s, periods_s), y, rcond=None)
    return Harmonics(list(periods_s), coef)


# trend ------------------------------------------------------------------------
@dataclass(frozen=True)
class Trend:
    slope_per_h: float
    interval_per_h: tuple[float, float]  # 1 - ALPHA, AR-adjusted
    change: float  # slope x range
    change_interval: tuple[float, float]
    tau: float  # of the residuals: SE inflation factor sqrt(tau)
    n_eff: float
    sigma_resid: float
    sse: float
    significant: bool


def trend(
    pos: np.ndarray, ts_ms: np.ndarray, y: np.ndarray, span_ms: int, hold: float = 1.0
) -> Trend:
    """OLS slope, SE inflated by the residuals' autocorrelation time. `hold`: steps per reading
    (sample-and-hold, 09qv.8): each reading repeated over `hold` steps makes the autocorrelation
    time at least that (the residuals' estimate from a few readings runs low)."""
    t_h = (ts_ms - ts_ms[0]) / HOUR_MS
    tc = t_h - t_h.mean()
    sxx = float(tc @ tc)
    slope = float(tc @ (y - y.mean())) / sxx
    resid = y - y.mean() - slope * tc
    n = y.size
    tau = max(tau_int(pos, resid), float(hold))
    ne = n_eff(n, tau)
    s2 = float(resid @ resid) / max(n - 2, 1)
    se = math.sqrt(s2 / sxx * tau)
    half = t_ppf(1 - ALPHA / 2, max(ne - 2, 1)) * se
    lo, hi = slope - half, slope + half
    span_h = span_ms / HOUR_MS
    return Trend(
        slope, (lo, hi), slope * span_h, (lo * span_h, hi * span_h), tau, ne,
        math.sqrt(s2), float(resid @ resid), not lo <= 0 <= hi,
    )  # fmt: skip


# level shifts -------------------------------------------------------------------
@dataclass(frozen=True)
class Shift:
    index: int  # first sample after the change
    ts_ms: int
    delta: float  # mean after - mean before (adjacent segments)
    interval: tuple[float, float]  # 1 - ALPHA
    p: float  # point model (bias-corrected phi): optimistic, context
    stat: float  # under the cautious model
    n_before: int
    n_after: int
    p_cautious: float  # cautious model (phi + 1 SE): the label rests on it
    #: between exactly constant segments (exact_steps, eh0f): no noise model, p and the
    #: interval are not a test's (p 0, interval [delta, delta])
    exact: bool = False
    flickers: int = 0  # isolated single-point flickers in its two segments (exact only)
    #: the segments hold their levels (most readings exactly at them, 09qv.8): p_cautious is
    #: the held-level model's bound (`exact_level.held_level_bound`), not a noise model's
    held: bool = False


def _split_cusum(y: np.ndarray) -> tuple[int, float]:
    s = np.cumsum(y - y.mean())[:-1]
    lo, hi = MIN_SEGMENT - 1, y.size - MIN_SEGMENT
    k = lo + int(np.argmax(np.abs(s[lo:hi])))
    return k + 1, float(abs(s[k]))


def ar1_phi_unbiased(phi_hat: float, n: int, k: int) -> float:
    """AR(1) phi corrected for the downward bias of fitting it to the residuals of a mean model
    with k parameters over n samples. The Kendall (1954) / Marriott & Pope (1954) form,
    E[phi_hat] ~ phi - k (1 + 3 phi) / n, solved for phi: (n phi_hat + k) / (n - 3k); k counts
    the demeaned segments, and a boundary chosen from the data counts as one more (calibrated
    by simulation, bead nbz). The solution's gain n / (n - 3k) blows up as n nears 3k, where
    the first-order form no longer holds: below n = 8k (MIN_N_PER_PARAM) the gain is held at
    its value there, 8/5, so a short sub-segment is corrected, not pushed to PHI_CAP."""
    gain = n / max(n - 3 * k, n * (1 - 3 / MIN_N_PER_PARAM))
    return min(gain * (phi_hat + k / n), PHI_CAP)


def _long_run_sigma(pos: np.ndarray, resid: np.ndarray, k: int) -> tuple[float, float]:
    """sigma_e / (1 - phi) of AR(1) residuals of a k-parameter mean model, under two models:
    point (phi bias-corrected, ar1_phi_unbiased) and cautious (that phi plus PHI_SE_CAUTIOUS x
    sqrt((1 - phi^2) / n), the asymptotic SE of a raw phi_hat; the corrected estimate's own SE
    is larger by the gain, so this is a calibrated margin, not a confidence bound: on short
    series phi_hat is noisy and 1 / (1 - phi) convex, so the point sigma is still too small
    too often). (point, cautious); phi <= 0 counts as 0."""
    fit = ar1(pos, resid)
    n = resid.size
    phi = ar1_phi_unbiased(fit.phi, n, k)
    lo = max(phi, 0.0)
    up = min(lo + PHI_SE_CAUTIOUS * math.sqrt((1 - lo * lo) / max(n, 1)), PHI_CAP)
    return fit.sigma_e / (1 - lo), fit.sigma_e / (1 - up)


def _delta(pos, before, after) -> tuple[float, tuple[float, float], float, float]:
    """Mean after - mean before of adjacent segments, its 1 - ALPHA interval (cautious model),
    and the (point, cautious) long-run sigma of the two-segment residuals it rests on."""
    slr, slr_c = _long_run_sigma(pos, np.r_[before - before.mean(), after - after.mean()], K_STEP)
    delta = float(after.mean() - before.mean())
    half = z_of(1 - ALPHA / 2) * slr_c * math.sqrt(1 / before.size + 1 / after.size)
    return delta, (delta - half, delta + half), slr, slr_c


def _split_epidemic(y: np.ndarray) -> tuple[int, int, float] | None:
    """The segment (a, b] whose mean differs most from the rest: the largest |S_b - S_a| of the
    CUSUM S over boundaries with every segment >= MIN_SEGMENT. (a, b, |S_b - S_a|)."""
    n, m = y.size, MIN_SEGMENT
    if n < 3 * m:
        return None
    s = np.r_[0.0, np.cumsum(y - y.mean())]  # s[i]: sum of the first i deviations
    lefts = s[m : n - 2 * m + 1]  # a in [m, n - 2m]
    hi_a = np.maximum.accumulate(lefts)
    lo_a = np.minimum.accumulate(lefts)
    bs = np.arange(2 * m, n - m + 1)  # b in [2m, n - m], a <= b - m
    up, down = s[bs] - lo_a[bs - 2 * m], hi_a[bs - 2 * m] - s[bs]
    j = int(np.argmax(np.maximum(up, down)))
    b = int(bs[j])
    prefix = lefts[: b - 2 * m + 1]
    a = m + int(np.argmin(prefix) if up[j] >= down[j] else np.argmax(prefix))
    return a, b, float(max(up[j], down[j]))


def _one_split(pos, ts_ms, y, cautious: bool = True) -> Shift | None:
    """The most significant change of `y` against two alternatives, Bonferroni over both (each
    tested at ALPHA / 2, the reported p is 2 x the smaller): one step (CUSUM, Kolmogorov null)
    or a segment that departs and returns, a pulse (largest CUSUM range, Kuiper null). A single
    split misses a pulse in the middle: the unmodelled return inflates the long-run sigma of the
    two-segment residuals. A pulse is reported at whichever of its edges is the stronger single
    change; binary segmentation then finds the other edge. `cautious`: the alternatives are
    ranked by p_cautious, else by p (the point model)."""
    n = y.size
    if n < 2 * MIN_SEGMENT:
        return None
    k, s = _split_cusum(y)
    a, b = y[:k], y[k:]
    delta, interval, slr, slr_c = _delta(pos, a, b)
    best: Shift | None = None
    if slr_c > 0:
        stat = s / (slr_c * math.sqrt(n))
        p_point = kolmogorov_sf(s / (slr * math.sqrt(n)))
        best = Shift(k, int(ts_ms[k]), delta, interval, p_point, stat, int(a.size), int(b.size), kolmogorov_sf(stat))  # fmt: skip
    epi = _split_epidemic(y)
    if epi is not None:
        lo, hi, v = epi
        parts = (y[:lo], y[lo:hi], y[hi:])
        slr3, slr3_c = _long_run_sigma(pos, np.concatenate([p - p.mean() for p in parts]), K_PULSE)
        if slr3_c > 0:
            stat = v / (slr3_c * math.sqrt(n))
            p_c = kuiper_sf(stat)
            p_point = kuiper_sf(v / (slr3 * math.sqrt(n)))
            if best is None or (
                (p_c, p_point) < (best.p_cautious, best.p)
                if cautious
                else (p_point, p_c) < (best.p, best.p_cautious)
            ):
                edge = lo if abs(parts[1].mean() - parts[0].mean()) >= abs(parts[2].mean() - parts[1].mean()) else hi  # fmt: skip
                d, iv, *_ = _delta(pos, y[:edge], y[edge:])
                best = Shift(edge, int(ts_ms[edge]), d, iv, p_point, stat, edge, n - edge, p_c)
    if best is None:
        return None
    return replace(best, p=min(1.0, 2 * best.p), p_cautious=min(1.0, 2 * best.p_cautious))


def changepoints(
    pos: np.ndarray, ts_ms: np.ndarray, y: np.ndarray, cautious: bool = True
) -> list[Shift]:
    """Binary segmentation with the CUSUM test (Kolmogorov null, long-run sigma from AR(1)
    residuals of the split model). At most MAX_CHANGEPOINTS, segments >= MIN_SEGMENT. A shift
    is kept when significant under the cautious long-run sigma (_long_run_sigma): a label rests
    on it (p_cautious); its p (the bias-corrected point model) is context. `cautious=False` keeps the
    shifts significant under the point model instead: for locating a change another test has
    already established, or reporting the undetermined ones, never for a label. On ~3 effective samples (phi 0.9 at n 64) the
    false-alarm rate is still ~2%, not the nominal 1% (simulated, bead nbz)."""
    found: list[Shift] = []
    todo = [(0, y.size)]
    while todo and len(found) < MAX_CHANGEPOINTS:
        a, b = todo.pop(0)
        sh = _one_split(pos[a:b], ts_ms[a:b], y[a:b], cautious)
        if sh is None or (sh.p_cautious if cautious else sh.p) >= ALPHA:
            continue
        k = a + sh.index
        found.append(replace(sh, index=k))
        todo += [(a, k), (k, b)]
    found.sort(key=lambda s: s.index)
    # re-estimate each delta between its neighbouring changepoints
    out = []
    bounds = [0, *[s.index for s in found], y.size]
    for i, sh in enumerate(found):
        before, after = y[bounds[i] : bounds[i + 1]], y[bounds[i + 1] : bounds[i + 2]]
        delta, interval, *_ = _delta(pos[bounds[i] : bounds[i + 2]], before, after)
        out.append(replace(sh, delta=delta, interval=interval, n_before=int(before.size), n_after=int(after.size)))  # fmt: skip
    return out


EXACT_RTOL = 1e-9  # values equal within this share of the series' scale (float rounding)
EXACT_STEP_METHOD = (
    "Exact piecewise-constant segments (no noise model): each segment (>= 8 readings) holds one "
    "value to within float rounding (1e-9 of the series' scale), apart from isolated "
    "single-point flickers (at most 1 per 8 points of the segment, none further from the "
    "segment's value than the smallest step); the step is the difference of the two values, "
    "with no within-segment variation to test it against, so the interval is the value itself. "
    "Two models (09qv.8): typical, the held value is the level (p = 0); cautious, the held "
    "level changes at random times (a wandering value read through a coarse resolution, an "
    "autoscaler's replica count), the label resting on its bound (held_level_bound). Used only "
    "where the CUSUM test (stability.shift_method) does not find these boundaries (it has no "
    "variation to scale by). Segments are counted in readings: a source refreshed less often "
    "than the step (its series interval, or a refresh period seen in the data) holds each "
    "reading over several steps (condition refresh_finer_than_segments)"
)
#: the data shows a refresh period only with this many value changes on one lattice: under
#: no hold, P(every spacing a multiple of some k >= 2) <= sum over primes p^-(changes - 1) ~ 0.009
HOLD_MIN_CHANGES = 8


def hold_period(pos: np.ndarray, y: np.ndarray) -> int:
    return hold_lattice(pos, y)[0]


def hold_lattice(pos: np.ndarray, y: np.ndarray) -> tuple[int, int]:
    """The refresh period, in steps, seen in the data (09qv.8): a gauge refreshed every k steps
    and read every step changes value only at step positions k apart (sample-and-hold). k is
    the gcd of the spacings between value changes when there are >= HOLD_MIN_CHANGES of them
    (fewer cannot tell a lattice from chance) and it is >= 2; else 1. A change counts only
    between consecutive steps (a gap hides where it happened). A source that jitters its
    refresh by a step shows no lattice (1: not detected). Returns (k, phase): readings start at
    the step positions congruent to phase mod k."""
    y = np.asarray(y, float)
    pos = np.asarray(pos, np.int64)
    if y.size < 2:
        return 1, 0
    tol = EXACT_RTOL * max(1.0, float(np.nanmax(np.abs(y))) if np.isfinite(y).any() else 1.0)
    d = np.abs(np.diff(y))
    at = pos[1:][(np.diff(pos) == 1) & (d > tol)]
    if at.size < HOLD_MIN_CHANGES:
        return 1, 0
    k = int(np.gcd.reduce(np.diff(at)))
    return (k, int(at[0] % k)) if k >= 2 else (1, 0)


@dataclass(frozen=True)
class ExactSteps:
    shifts: list[Shift]
    fitted: np.ndarray  # each segment's value
    flickers: int
    #: principle 19 (09qv.8): refresh_finer_than_segments (each segment >= MIN_SEGMENT readings)
    conditions: tuple[Condition, ...] = ()

    @property
    def applies(self) -> bool:
        return all(c.met is not False for c in self.conditions)


def exact_steps(ts_ms: np.ndarray, y: np.ndarray, interval_steps: float = 1.0) -> ExactSteps | None:
    """A series made of 2..MAX_CHANGEPOINTS + 1 exactly constant segments (eh0f): e.g. 30 x 0
    then 30 x 5, or a 1 -> 2 -> 4 staircase. The changepoint test scales the CUSUM by the long-run
    sigma of the split residuals; with none (zero within-segment variance) it has nothing to
    test against and finds no shift, while the step itself inflates the autocorrelation time of
    a constant or trend fit (n_eff < 10). Between exactly constant segments a step is
    unambiguous in the readings: no noise model is needed, and none is claimed
    (EXACT_STEP_METHOD); whether it is the process's special cause is the held-level model's
    question (`exact_level.held_level_bound`, the caller's: it needs the judged points).

    Quantised gauges: a single point off its segment's value (a +-1 flicker on a coarse grid) is
    tolerated, at most one per MIN_SEGMENT points of the segment and no further from the value
    than the smallest step; two or more consecutive off points, a segment shorter than
    MIN_SEGMENT, or more than MAX_CHANGEPOINTS steps, and it is not this model (None; the noise
    model judges it). Sample-and-hold (09qv.8): `interval_steps`, the series interval (or a
    refresh period seen in the data, `hold_period`) in steps; each segment must hold
    MIN_SEGMENT readings, not steps (condition refresh_finer_than_segments: a gauge refreshed
    every 30 steps holds a 60-step segment over 2 readings). When it fails the result does not
    apply (`applies` False, the condition says why) and the noise model judges."""
    y = np.asarray(y, float)
    n = y.size
    if n < 2 * MIN_SEGMENT or not np.all(np.isfinite(y)):
        return None
    tol = EXACT_RTOL * max(1.0, float(np.max(np.abs(y))))
    brk = np.flatnonzero(np.abs(np.diff(y)) > tol) + 1
    if brk.size == 0:
        return None  # constant: no step
    starts, ends = np.r_[0, brk], np.r_[brk, n]
    # merge runs of >= 2 points holding one value (single-point runs between them: flickers)
    segs: list[list[int]] = []  # [first solid start, value]
    for a, b in zip(starts, ends, strict=True):
        if b - a < 2:
            continue
        if segs and abs(y[a] - segs[-1][1]) <= tol:
            continue
        segs.append([int(a), float(y[a])])
    if not 2 <= len(segs) <= MAX_CHANGEPOINTS + 1:
        return None
    bounds = [0, *[s[0] for s in segs[1:]], n]
    levels = np.array([s[1] for s in segs])
    min_step = float(np.min(np.abs(np.diff(levels))))
    fitted = np.concatenate([np.full(b - a, v) for (a, b), v in zip(pairwise(bounds), levels, strict=True)])  # fmt: skip
    off = np.abs(y - fitted) > tol
    flick = []
    for a, b in pairwise(bounds):
        k = int(off[a:b].sum())
        if b - a < MIN_SEGMENT or k > (b - a) // MIN_SEGMENT:
            return None
        flick.append(k)
    if np.any(off & np.r_[off[1:], False]) or np.any(np.abs(y - fitted)[off] > min_step + tol):
        return None
    shortest = int(min(b - a for a, b in pairwise(bounds)))
    hold = max(1.0, float(interval_steps))
    need = math.ceil(MIN_SEGMENT * hold)
    cond = Condition(
        "refresh_finer_than_segments",
        f"each constant segment >= {MIN_SEGMENT} readings ({need} steps at a series interval of "
        f"{hold:.3g} step(s)): the constancy is the value's, not a slowly refreshed reading's",
        f"shortest segment {shortest} steps ({shortest / hold:.3g} readings)", shortest >= need,
    )  # fmt: skip
    shifts = []
    for i in range(len(segs) - 1):
        a, k, b = bounds[i : i + 3]
        d = float(levels[i + 1] - levels[i])
        shifts.append(Shift(
            k, int(ts_ms[k]), d, (d, d), 0.0, math.inf, k - a, b - k, 0.0, exact=True,
            flickers=flick[i] + flick[i + 1],
        ))  # fmt: skip
    return ExactSteps(shifts, fitted, int(off.sum()), (cond,))


# stationarity -------------------------------------------------------------------
@dataclass(frozen=True)
class KPSS:
    stat: float
    lags: int
    p_upper: float  # p is at most this (table bound); 0.1 means "> 10%"
    reject_5pct: bool


def kpss(y: np.ndarray) -> KPSS:
    """KPSS level-stationarity test (Kwiatkowski et al. 1992), Newey-West long-run variance."""
    n = y.size
    e = y - y.mean()
    s = np.cumsum(e)
    lags = int(12 * (n / 100) ** 0.25)
    lags = min(lags, n - 1)
    lrv = float(e @ e) / n
    for k in range(1, lags + 1):
        lrv += 2 * (1 - k / (lags + 1)) * float(e[k:] @ e[:-k]) / n
    stat = float(s @ s) / (n * n * lrv) if lrv > 0 else 0.0
    p = 0.1
    for level, crit in KPSS_LEVEL:
        if stat >= crit:
            p = level
    return KPSS(stat, lags, p, stat >= KPSS_LEVEL[1][1])


# variance --------------------------------------------------------------------------
@dataclass(frozen=True)
class VarianceRatio:
    ratio: float  # robust scale of the last third / the first third
    interval: tuple[float, float]  # 1 - ALPHA
    significant: bool


def variance_ratio(pos: np.ndarray, resid: np.ndarray, hold: float = 1.0) -> VarianceRatio | None:
    """Robust scale of the last third / the first third. `hold`: steps per reading (as
    `trend`'s): each third's n_eff counts readings at most."""
    n = resid.size
    if n < 6 * MIN_SEGMENT:
        return None
    a, b = resid[: n // 3], resid[-(n // 3) :]
    sa, sb = robust_sigma(a), robust_sigma(b)
    if sa == 0 or sb == 0:
        return None
    na = n_eff(a.size, max(tau_int(pos[: n // 3], a), float(hold)))
    nb = n_eff(b.size, max(tau_int(pos[-(n // 3) :], b), float(hold)))
    r = sb / sa
    half = z_of(1 - ALPHA / 2) * math.sqrt(MAD_VAR / na + MAD_VAR / nb)
    lo, hi = r * math.exp(-half), r * math.exp(half)
    return VarianceRatio(r, (lo, hi), not lo <= 1 <= hi)


# shape ------------------------------------------------------------------------------
@dataclass(frozen=True)
class Shape:
    n: int
    skew: float
    skew_interval: tuple[float, float]
    excess_kurtosis: float
    kurtosis_interval: tuple[float, float]
    zeros: int  # exact
    zero_share_interval: tuple[float, float]
    bimodality: float | None
    flags: list[str] = field(default_factory=list)


def _moments(y: np.ndarray) -> tuple[float, float]:
    d = y - y.mean(axis=-1, keepdims=True)
    m2 = np.mean(d**2, axis=-1)
    safe = np.where(m2 > 0, m2, 1.0)
    g1 = np.where(m2 > 0, np.mean(d**3, axis=-1) / safe**1.5, 0.0)
    g2 = np.where(m2 > 0, np.mean(d**4, axis=-1) / safe**2 - 3, 0.0)
    return g1, g2


def _block_bootstrap(y: np.ndarray, tau: float, reps: int, seed: int) -> np.ndarray:
    """Moving-block resamples (reps x n): blocks of ~2 tau keep the dependence."""
    n = y.size
    block = int(min(max(1, round(2 * tau)), max(1, n // 4)))
    rng = np.random.default_rng(seed)
    starts = rng.integers(0, n - block + 1, size=(reps, -(-n // block)))
    idx = (starts[:, :, None] + np.arange(block)).reshape(reps, -1)[:, :n]
    return y[idx]


def shape(y: np.ndarray, tau: float, reps: int = 400, seed: int = 0) -> Shape:
    """Skew / excess kurtosis with moving-block bootstrap percentile intervals (normal-theory
    SEs sqrt(6/n) are far too narrow for the skewed, heavy-tailed data telemetry is)."""
    n = y.size
    ne = n_eff(n, tau)
    g1, g2 = (float(v) for v in _moments(y))
    b1, b2 = _moments(_block_bootstrap(np.asarray(y, float), tau, reps, seed))
    a = ALPHA / 2
    s_int = (float(np.quantile(b1, a)), float(np.quantile(b1, 1 - a)))
    k_int = (float(np.quantile(b2, a)), float(np.quantile(b2, 1 - a)))
    zeros = int(np.sum(y == 0))
    z = z_of(1 - a)
    share = wilson(zeros / n * ne, ne, z) if zeros else (0.0, wilson(0, ne, z)[1])
    bc = (g1 * g1 + 1) / (g2 + 3 * (n - 1) ** 2 / ((n - 2) * (n - 3))) if n > 3 else None
    flags = []
    if s_int[0] > 0.5 or s_int[1] < -0.5:
        flags.append("skewed")
    if k_int[0] > 1:
        flags.append("heavy_tails")
    if zeros and zeros / n > 0.1:
        flags.append("zero_inflated")
    # BC > 5/9 also fires for any strongly skewed unimodal law (exponential: 0.56); a balanced
    # two-mode mixture is platykurtic, so require negative excess kurtosis too
    if bc is not None and bc > BIMODAL_BC and g2 < 0:
        flags.append("bimodal")
    return Shape(n, g1, s_int, g2, k_int, zeros, share, bc, flags)


# periodicity against red noise --------------------------------------------------------
@dataclass(frozen=True)
class Period:
    period_s: float
    power: float  # GLS share of variance at this period, after removing stronger periods
    phi: float  # AR(1) of the background (residual after all candidate sinusoids)
    fap: float  # against the AR(1) background, over the M independent frequencies searched


def ar1_spectrum(f_hz: float, phi: float, step_s: float) -> float:
    """AR(1) spectral density relative to its mean (white = 1)."""
    return (1 - phi * phi) / (1 + phi * phi - 2 * phi * math.cos(2 * math.pi * f_hz * step_s))


def red_noise_test(
    pos: np.ndarray,
    t_s: np.ndarray,
    y: np.ndarray,
    candidates_s: list[float],
    step_s: float,
    n_freqs: float,
    background_s: list[float] | None = None,
) -> list[Period]:
    """FAP of each candidate period (strongest first) against an AR(1) red-noise background.

    phi comes from the residual after removing the `background_s` sinusoids (default: all
    candidates); each candidate is tested after prewhitening by the stronger candidates that
    passed (fap < ALPHA), so sidelobes of one sinusoid are not counted as more periods.
    Normalised GLS power p at f has p N / (2 S(f)) ~ Exp(1) under the background;
    FAP = 1 - (1 - e^-z)^M (Schulz & Mudelsee's REDFIT idea, closed form)."""
    if not candidates_s:
        return []
    bg = candidates_s if background_s is None else background_s
    full = y - fit_harmonics(t_s, y, bg).curve(t_s)
    phi = max(0.0, ar1(pos, full - full.mean()).phi)
    out: list[Period] = []
    n = y.size
    for p_s in candidates_s:
        kept = [k.period_s for k in out if k.fap < ALPHA]
        r = y - fit_harmonics(t_s, y, kept).curve(t_s)
        f = 1.0 / p_s
        power = float(lomb_scargle(t_s, r - r.mean(), np.array([f]))[0])
        z = power * n / (2 * ar1_spectrum(f, phi, step_s))
        if z <= 0:  # no power (a residual with no variance): nothing stands out
            fap = 1.0
        else:
            fap = float(-np.expm1(n_freqs * np.log1p(-math.exp(-z)))) if z < 700 else 0.0
        out.append(Period(p_s, power, phi, fap))
    return out


def confirm_periods(
    pos: np.ndarray,
    t_s: np.ndarray,
    y: np.ndarray,
    candidates_s: list[float],
    step_s: float,
    n_freqs: float,
) -> list[Period]:
    """Keep candidate periods that stand out from an AR(1) red-noise background.

    The white-noise FAP (Baluev) calls any long-period wandering significant; see
    `red_noise_test` for the background model and prewhitening."""
    return [p for p in red_noise_test(pos, t_s, y, candidates_s, step_s, n_freqs) if p.fap < ALPHA]
