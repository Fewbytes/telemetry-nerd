"""Per-signal verdicts for a model binding (bead czt.4): did a golden signal move against its
reference cycles, how, and when. Pure numpy, no I/O.

Two detectors per signal, each with a stated alpha:

* **level**: now's window level against a Student-t prediction interval from the reference
  cycles' levels (random effects: their spread, never below their own sampling noise);
* **episode**: a two-sided tabular CUSUM over standardised per-step residuals relative to now's
  own robust level, run without restarts so an episode is one excursion; its threshold h is
  solved from the Brook-Evans ARL so that an in-control window of N blocks raises no episode
  with probability >= 1 - alpha (conservative scenario for the estimated centre and sigma);
  for skewed counts also simulated (negative-binomial at the cautious phi, bead t582).
  A level step at the same phase of every reference window (`recurring_step`, bead vyi2) is
  folded into every window's two levels; now's step size is then judged against the
  reference windows' steps (`step_test`), half the episode alpha each.

Shares (RED errors, the share of requests above a latency threshold) are binomial counts per
step with effective n = n / (phi tau) (Pearson dispersion, autocorrelation); event rates are
quasi-Poisson; everything else is a per-step value. Counts are judged under two dispersion
models (`Dispersion`: typical and cautious); a change is labelled special cause only when it
holds under the cautious one (principle 16, bead 8jjy; `Judgement.holds_cautious`). Onset = Page's estimator (the first block of
the excursion that fired), with an interval reaching back over a block and the rate window's
lookback and forward to the detection. Design:
docs/superpowers/specs/2026-10-02-binding-verdicts-design.md.
"""

from __future__ import annotations

import dataclasses
import functools
import math
from collections.abc import Callable
from dataclasses import dataclass, field

import numpy as np

from telemetry_nerd.analysis.autocorr import ar1, tau_int, widest
from telemetry_nerd.analysis.conditions import Condition
from telemetry_nerd.analysis.exact_level import ExactLevel, exact_level
from telemetry_nerd.analysis.fraction import wilson
from telemetry_nerd.analysis.seasonal import (
    MIN_CYCLES,
    NOISE_FLOOR,
    NOISE_REQUIRED,
    atypical_levels,
    resolution,
)
from telemetry_nerd.analysis.seasonal_dist import logit_share
from telemetry_nerd.analysis.spc import CONSERVATIVE_Z, MEDIAN_SE, cusum_arl
from telemetry_nerd.analysis.stability import ALPHA as CP_ALPHA
from telemetry_nerd.analysis.stability import changepoints
from telemetry_nerd.analysis.stats import (
    MAD_SCALE,
    MAD_VAR,
    binom_tail,
    chi2_isf,
    robust_sigma,
    t_quantile,
    t_sf,
    z_of,
)

CUSUM_K = 0.5
H_MAX = 30.0  # the Brook-Evans chain loses precision beyond (ARL ~ 1e13 at h = 30)
#: expected events per block for the normal approximation of a count residual
MIN_EXPECTED = 5.0
#: blocks needed for the episode detector
MIN_BLOCKS = 8
BLIP_BLOCKS = 2
#: blocks after its peak that close an episode still above 0 at the window's end
END_BLOCKS = 3
NEAR_BOUND = 0.9  # share of the natural bound that counts as "near" it
NEAR_RUN = 3  # steps in a row
#: Bai (1997): 97.5% quantile of the limiting changepoint-location distribution (in
#: (sigma / delta)^2 steps): a 95% interval for a single changepoint
BAI_95 = 11.03
REPORT = 0.95  # level of the reported intervals
MU_Z = 1.0  # now's centre off by this many standard errors in the ARL scenario


# level ------------------------------------------------------------------------------------------
@dataclass(frozen=True)
class Level:
    scale: str  # logit | log | linear
    now: float
    centre: float  # mean of the kept reference levels
    sd: float  # prediction sd of a normal window's level
    df: int
    p: float
    flagged: bool
    previous: list[float]  # kept reference levels
    excluded: list[int]  # reference cycles left out as atypical (indices)
    #: t (Student-t prediction interval) | exact | blend (counts on a sparse reference:
    #: `sparse_level`; p from the exact conditional test, or blended with the t's at weight
    #: t_weight; the effect and its interval stay the t's, descriptive)
    test: str = "t"
    t_weight: float = 1.0

    @property
    def effect(self) -> float:
        return self.now - self.centre

    def half(self, level: float = REPORT) -> float:
        return t_quantile(1 - (1 - level) / 2, self.df) * self.sd

    def normal(self, level: float = 0.90) -> tuple[float, float]:
        h = self.half(level)
        return self.centre - h, self.centre + h

    def effect_interval(self, level: float = REPORT) -> tuple[float, float]:
        h = self.half(level)
        return self.effect - h, self.effect + h

    @property
    def direction(self) -> str:
        return "higher" if self.effect > 0 else "lower"


def level_test(
    l_now: float, v_now: float, l_refs: np.ndarray, v_refs: np.ndarray, alpha: float, scale: str
) -> Level | None:
    """Now's level against the reference levels; None with fewer than MIN_CYCLES kept, or when
    the prediction sd is 0 (no noise to judge by: principle 19's noise_floor; callers check it
    and say so, 09qv.4: a zero sd used to give p = 0)."""
    ok = np.isfinite(l_refs) & np.isfinite(v_refs)
    idx = np.flatnonzero(ok)
    L, V = l_refs[ok], v_refs[ok]
    if L.size < MIN_CYCLES or not math.isfinite(l_now):
        return None
    drop = atypical_levels(L, math.sqrt(float(np.mean(V))))
    keep = np.array([i not in drop for i in range(L.size)])
    L, V = L[keep], V[keep]
    k = int(L.size)
    if k < MIN_CYCLES:
        return None
    m = float(np.mean(L))
    s2 = max(float(np.var(L, ddof=1)), float(np.mean(V)))
    var = s2 * (1 + 1 / k) + max(0.0, v_now - float(np.mean(V)))
    sd = math.sqrt(var)
    if not sd > 0:
        return None
    t = (l_now - m) / sd
    p = min(1.0, 2 * t_sf(abs(t), k - 1))
    return Level(
        scale, l_now, m, sd, k - 1, p, p < alpha, [float(v) for v in L],
        [int(idx[i]) for i in drop],
    )  # fmt: skip


#: the count level test's switch (bead dxy3), in expected independent events (clusters: events
#: / the model's dispersion) per reference window at the reference rate: at most SPARSE_LO
#: the exact conditional test alone, from MIN_EXPECTED (the normal approximation's floor, as
#: the blocks) the logit / log-t alone, between them a log-linear blend of the two p's
SPARSE_LO = 1.0


def exact_count_p(a: float, b: float, share: float, infl: float, alpha: float) -> float:
    """Exact conditional p of now's a events against the reference windows' b (beads p9gx,
    dxy3), as analyze's departure test (analysis.diagnostics.Departure): given the a + b events,
    one rate in every window puts Bin(a + b, s) of them in now, s now's share of the exposure
    (requests for a share, time for a rate). Under a dispersion infl (phi x tau) both counts are
    ~1 / infl as many independent clusters (now at least one when it saw any). Two-sided (twice
    the nearer tail) when the reference holds enough clusters that now's silence could be
    flagged (2 (1 - s)^(b / infl) < alpha); else a rise is the only change these counts can
    show and p is its tail alone (b = 0: p = s^a, p9gx)."""
    ca = max(1.0, a / infl) if a > 0 else 0.0
    cb = b / infl
    up = binom_tail(ca, cb, share)
    if 2 * (1 - share) ** cb >= alpha:
        return up
    return min(1.0, 2 * min(up, binom_tail(cb, ca, 1 - share)))


def sparse_weight(per_window: float) -> float:
    """The t's weight in the count level test (bead dxy3): 0 at <= SPARSE_LO expected clusters
    per reference window, 1 from MIN_EXPECTED, log-linear between."""
    if per_window <= SPARSE_LO:
        return 0.0
    return min(1.0, math.log(per_window / SPARSE_LO) / math.log(MIN_EXPECTED / SPARSE_LO))


def sparse_level(
    lv: Level, a: float, b: float, share: float, infl: float, alpha: float, windows: int
) -> Level:
    """The level test of counts on a sparse reference (beads p9gx, dxy3). The logit / log-t
    needs each window's level near normal and its between-window spread estimable; with a few
    events in all it has neither (continuity-corrected zeros and ones, 2-3 df: 100 events after
    4 empty windows had p ~0.04, ~10 a window after ~1 a window p ~0.2). Below SPARSE_LO
    expected clusters per reference window (b / infl / windows) the p is `exact_count_p` alone;
    from MIN_EXPECTED the t's (lv unchanged); between them p = p_e^(1 - w) x max(p_e, p_t)^w, w =
    `sparse_weight`: continuous in the reference's events, never below p_e (so as valid as the
    exact test), reaching the t's p at the boundary unless the exact is the weaker of the two
    there. Extra assumption where the exact test weighs in: one rate in every window. A few
    events cannot estimate between-window rate variation (the t's random effect); a counter
    whose rate varies a lot between windows in normal operation is the cautious model's to
    absorb only as far as it clusters. The effect and its interval stay the t's, descriptive."""
    w = sparse_weight(b / infl / windows)
    if w >= 1.0:
        return lv
    pe = exact_count_p(a, b, share, infl, alpha)
    p = pe if w == 0.0 else pe ** (1 - w) * max(pe, lv.p) ** w
    return dataclasses.replace(
        lv, p=p, flagged=p < alpha, test="exact" if w == 0.0 else "blend", t_weight=w
    )


Segments = tuple[tuple[float, float], tuple[float, float]]  # (level, variance) before, after


def step_test(now: Segments, refs: list[Segments], alpha: float, scale: str) -> Level | None:
    """Now's recurring step (its level after the phase minus before, on the link scale)
    against the reference windows' steps at the same phase, as the window level is judged
    (`level_test`: a Student-t prediction interval, random effects): the steps' own spread
    between windows, never below their sampling noise. A batch whose size varies widens it; a
    fixed cron job's step is judged on sampling noise alone."""

    def diff(sg: Segments) -> tuple[float, float]:
        (lb, vb), (la, va) = sg
        return la - lb, vb + va

    d0, v0 = diff(now)
    dr = [diff(sg) for sg in refs]
    return level_test(
        d0, v0, np.array([d for d, _ in dr]), np.array([v for _, v in dr]), alpha, scale
    )


# episodes ---------------------------------------------------------------------------------------
@dataclass(frozen=True)
class Episode:
    side: int  # +1 above now's level, -1 below
    start: int  # first block of the excursion (Page's change-time estimate)
    signal: int  # first block above h
    end: int | None  # block where the excursion peaked; None: still open at the window's end
    peak: float  # largest CUSUM value, in sigma units

    @property
    def blocks(self) -> int | None:
        return None if self.end is None else self.end - self.start + 1


def cusum_paths(z: np.ndarray, k: float = CUSUM_K) -> tuple[np.ndarray, np.ndarray]:
    """Upper and lower tabular CUSUM paths, never restarted. A missing block drains each side
    by k (its in-control drift), as in spc.cusum_signals: nothing is imputed."""
    up, dn = np.zeros(z.size), np.zeros(z.size)
    hi = lo = 0.0
    for i, v in enumerate(z):
        if math.isnan(v):
            hi, lo = max(0.0, hi - k), max(0.0, lo - k)
        else:
            hi, lo = max(0.0, hi + v - k), max(0.0, lo - v - k)
        up[i], dn[i] = hi, lo
    return up, dn


def _excursions(path: np.ndarray, h: float, side: int) -> list[Episode]:
    """Excursions of a CUSUM path above 0 that exceed h. An episode ends at the path's peak
    (after it the residuals average below k: back near now's level, the path only drains); it
    is still open when fewer than END_BLOCKS blocks follow the peak (no evidence it subsided)."""
    out: list[Episode] = []
    start: int | None = None
    peak, at, signal = 0.0, 0, None
    for i, v in enumerate(path):
        if v > 0 and start is None:
            start, peak, at, signal = i, 0.0, i, None
        if start is None:
            continue
        if v > peak:
            peak, at = float(v), i
        if v > h and signal is None:
            signal = i
        if v == 0:
            if signal is not None:
                out.append(Episode(side, start, signal, at, peak))
            start = None
    if start is not None and signal is not None:
        still = path.size - 1 - at < END_BLOCKS
        out.append(Episode(side, start, signal, None if still else at, peak))
    return out


def episodes(z: np.ndarray, h: float) -> list[Episode]:
    up, dn = cusum_paths(z)
    eps = _excursions(up, h, 1) + _excursions(dn, h, -1)
    return sorted(eps, key=lambda e: (e.signal, e.start))


def max_excursion(z: np.ndarray) -> float:
    up, dn = cusum_paths(z)
    return float(max(up.max(initial=0.0), dn.max(initial=0.0)))


def cusum_h(n_blocks: int, alpha: float, mu: float = 0.0, r: float = 1.0) -> float:
    """Smallest h whose two-sided in-control ARL (z ~ N(mu, r^2)) makes an episode within
    n_blocks at most alpha likely: n / ARL <= -ln(1 - alpha) (Poisson count of episodes)."""
    target = max(1, n_blocks) / -math.log1p(-alpha)
    mu, r = round(mu, 3), round(r, 3)
    lo, hi = 0.5, H_MAX
    if cusum_arl(CUSUM_K, hi, mu, r) < target:
        return hi
    for _ in range(30):
        mid = round(0.5 * (lo + hi), 4)
        if cusum_arl(CUSUM_K, mid, mu, r) >= target:
            hi = mid
        else:
            lo = mid
        if hi - lo < 0.01:
            break
    return hi


#: shortest segment (blocks) on either side of a recurring step
STEP_MIN_SEG = 4


@dataclass(frozen=True)
class RecurringStep:
    """A level step at the same phase of every reference window (an hourly cron job, a batch
    whose size varies): part of the reference's shape, not a change (bead vyi2)."""

    at: int  # first block after the step
    stat: float  # sum over the reference windows of their squared standardised steps
    threshold: float  # chi-square bound at the gate's alpha, Bonferroni over the phases scanned
    sizes: list[float]  # per reference window: its step in long-run sigma units


@dataclass
class EpisodeStage:
    episodes: list[Episode]
    h: float
    phi: float  # lag-1 autocorrelation of the reference residuals
    prewhitened: bool
    z: np.ndarray  # now's standardised residuals (before prewhitening), per block
    caveats: list[str] = field(default_factory=list)
    step: RecurringStep | None = None  # folded into every window's own two-level centre


def _concat(series: list[np.ndarray]) -> tuple[np.ndarray, np.ndarray]:
    """Positions and values of several series on one axis, a gap between them (no cross pairs)."""
    pos, vals, off = [], [], 0
    for s in series:
        ok = np.flatnonzero(~np.isnan(s))
        pos.append(ok + off)
        vals.append(s[ok])
        off += s.size + 2
    if not pos:
        return np.array([], np.int64), np.array([])
    return np.concatenate(pos).astype(np.int64), np.concatenate(vals)


def _prewhiten(z: np.ndarray, phi: float) -> np.ndarray:
    prev = np.r_[np.nan, z[:-1]]
    return np.where(np.isnan(prev), np.nan, z - phi * prev)


def _scale(x: np.ndarray, robust: bool) -> float:
    x = x[~np.isnan(x)]
    if x.size < 3:
        return math.nan
    s = robust_sigma(x) if robust else 0.0
    return s if s > 0 else float(np.std(x, ddof=1))


def _two_levels(z: np.ndarray, at: int, centre=np.nanmedian) -> np.ndarray:
    """z around its own level before block `at` and its own level from it on."""
    out = np.array(z, float)
    for x in (slice(0, at), slice(at, None)):
        if np.any(~np.isnan(out[x])):
            out[x] -= centre(out[x])
    return out


def _steps(z: np.ndarray) -> tuple[np.ndarray, np.ndarray]:
    """Per candidate phase tau (STEP_MIN_SEG..n - STEP_MIN_SEG): the step mean(z[tau:]) -
    mean(z[:tau]) and its weight n1 n2 / (n1 + n2) (1 / its variance in sigma^2 units for white
    noise); weight 0 where a side has fewer than STEP_MIN_SEG points."""
    ok = ~np.isnan(z)
    c, s = np.cumsum(ok), np.cumsum(np.where(ok, z, 0.0))
    tau = np.arange(STEP_MIN_SEG, z.size - STEP_MIN_SEG + 1)
    n1, s1 = c[tau - 1], s[tau - 1]
    n2, s2 = c[-1] - n1, s[-1] - s1
    good = (n1 >= STEP_MIN_SEG) & (n2 >= STEP_MIN_SEG)
    n1f, n2f = np.maximum(n1, 1), np.maximum(n2, 1)
    d = np.where(good, s2 / n2f - s1 / n1f, 0.0)
    return d, np.where(good, n1f * n2f / (n1f + n2f), 0.0)


def recurring_step(z_refs: list[np.ndarray], alpha: float) -> RecurringStep | None:
    """A level step at one phase tau in the reference windows, its size free per window.

    The CUSUM assumes no level step within a window and its h is raised above every reference
    window's largest excursion; when every window steps at the same phase (an hourly cron job
    with 'previous' references), now's step outranks all k reference steps about 1 / (k + 1)
    of the time: an unchanged pattern reported as changed (vyi2). Under no step each window's
    standardised step at a fixed tau, d sqrt(w) / sigma_LR, is ~N(0, 1) and independent across
    windows, so their squares sum to chi-square(k); the steps' signs and sizes are free (a batch
    whose size varies, zmx8). The phase is the scan's argmax (per-window robust scale from the
    first differences, insensitive to the step itself); sigma_LR from the reference windows
    around their own two levels at that phase (AR(1), bias-corrected: sigma^2 (1 + phi) /
    (1 - phi)); the bound is Bonferroni over the phases scanned. On verdict_sim's quiet windows
    the gate still fires on 2-2.5% of roles against a nominal 0.8-1.3% (AR(1) understates the
    long-run variance of AR-plus-sampling noise; sigma_LR fitted at the argmax). A false fold
    costs only power (the CUSUM at half its alpha, around two levels): the gate reads the
    reference windows only, so the false-alarm rate given them is unchanged."""
    n = z_refs[0].size if z_refs else 0
    if n < 2 * STEP_MIN_SEG or any(z.size != n for z in z_refs) or len(z_refs) < MIN_CYCLES:
        return None
    per = []
    for z in z_refs:
        sd = _scale(np.diff(z), True) / math.sqrt(2)
        if not math.isfinite(sd) or sd <= 0:
            return None
        d, w = _steps(z)
        per.append((d, w, sd))
    scan = sum(w * d * d / (sd * sd) for d, w, sd in per)
    i = int(np.argmax(scan))
    at = STEP_MIN_SEG + i
    res = [_two_levels(z, at, np.nanmean) for z in z_refs]
    pos, vals = _concat(res)
    if vals.size < MIN_BLOCKS:
        return None
    # AR(1) around the two levels, its small-sample bias (Kendall: -(1 + 3 phi) / n) undone
    r1 = max(0.0, ar1(pos, vals).phi)
    phi = min(0.95, r1 + (1 + 3 * r1) / n)
    var = float(np.sum(vals**2)) / max(1, vals.size - 2 * len(res))
    lr = var * (1 + phi) / (1 - phi)
    if not lr > 0:
        return None
    used = [(d[i], w[i]) for d, w, _ in per if w[i] > 0]
    stat = sum(w * d * d for d, w in used) / lr
    thr = chi2_isf(alpha / scan.size, len(used))
    if stat <= thr:
        return None
    return RecurringStep(at, float(stat), thr, [float(d * math.sqrt(w / lr)) for d, w in used])


#: simulated in-control windows for the count episode threshold (`episode_stage`'s null):
#: ~NULL_TAIL of them beyond the (1 - alpha) quantile, within [NULL_MIN, NULL_MAX]
NULL_TAIL = 30
NULL_MIN, NULL_MAX = 2000, 20000
NULL_SEED = 0x7582

try:  # the optional Rust kernel (rust/tn-nullsim, 69ix.8): the same model, its own RNG stream
    import tn_nullsim as _nullsim  # type: ignore[import-not-found]
except ImportError:  # pragma: no cover - the Python path below
    _nullsim = None


def null_sims(alpha: float) -> int:
    return int(min(NULL_MAX, max(NULL_MIN, math.ceil(NULL_TAIL / alpha))))


def _median_rows(x: np.ndarray) -> np.ndarray:
    """Median per row (no NaN), as a column: the mean of the two middle values of a row sort,
    equal to np.median's and ~4x faster on short rows (np.median's partition at two kth)."""
    n = x.shape[1]
    s = np.sort(x, axis=1)
    lo, hi = (n - 1) // 2, n // 2
    if lo == hi:
        return s[:, lo : lo + 1]
    return (s[:, lo : lo + 1] + s[:, hi : hi + 1]) / 2


def _cusum_peaks(z: np.ndarray, k: float = CUSUM_K) -> np.ndarray:
    """Per row of z (simulated windows x blocks): the largest two-sided CUSUM value, a NaN
    block draining each side by k (`cusum_paths`)."""
    zt = np.nan_to_num(np.ascontiguousarray(z.T), copy=False)  # one block's column per row
    hi = np.zeros(z.shape[0])
    lo = np.zeros(z.shape[0])
    top = np.zeros(z.shape[0])
    for v in zt:
        hi += v
        hi -= k
        np.maximum(hi, 0.0, out=hi)
        lo -= v
        lo -= k
        np.maximum(lo, 0.0, out=lo)
        np.maximum(top, hi, out=top)
        np.maximum(top, lo, out=top)
    return top


def _row_median(x: np.ndarray) -> np.ndarray:
    """Median per row over the columns observed in every row (simulated windows share now's
    pattern of missing blocks), as a column; NaN when none is."""
    cols = ~np.any(np.isnan(x), axis=0)
    if not cols.any():
        return np.full((x.shape[0], 1), np.nan)
    return _median_rows(x if cols.all() else x[:, cols])


def _null_h(
    zs: np.ndarray, at: int | None, pre: bool, phi: float, s: float, r: float, alpha: float
):
    """The (1 - alpha) quantile of the largest CUSUM excursion over simulated in-control now
    windows `zs` (sims x blocks, z_now's units, each centred on its own level as now is; NaN
    where now has no block; consumed: centred in place), run through episode_stage's own
    transforms (recurring-step centring at `at`, prewhitening, the reference scale s, now's own
    spread when wider, the sigma scenario r). The order statistic leaves a 90% one-sided margin
    for the simulation's own noise (1.28 sd of the binomial count of exceedances)."""
    if at is not None:
        for x in (slice(0, at), slice(at, None)):
            part = zs[:, x]
            if part.size:
                part -= np.nan_to_num(_row_median(part))
    if pre:
        prev = np.c_[np.full(zs.shape[0], np.nan), zs[:, :-1]]
        zs = np.where(np.isnan(prev), np.nan, zs - phi * prev)
    w = zs / s
    d = np.diff(w, axis=1)
    sn = MAD_SCALE * _row_median(np.abs(d - _row_median(d)))[:, 0] / math.sqrt(2)
    w /= np.where(np.isfinite(sn) & (sn > 1), sn, 1.0)[:, None]
    if r != 1:
        w *= r
    peaks = _cusum_peaks(w)
    n = peaks.size
    over = n * alpha - 1.28 * math.sqrt(n * alpha * (1 - alpha))
    i = min(n - 1, max(0, math.ceil(n - over) - 1))
    return float(np.partition(peaks, i)[i])


@dataclass(frozen=True, eq=False)
class CountNull:
    """In-control now windows for a count role (`judge_counts`): negative-binomial block counts
    at the reference rate on now's exposure, variance the cautious (largest reference) phi d x
    the mean (events in independent geometric clusters, or a gamma-mixed rate: the same skew
    for a given phi), Poisson at d = 1, capped at the trials (binomial); each centred on its own
    median share as now is (`z_of_cycle`) and standardised at the typical dispersion `disp`.
    `h` is `_null_h` over them, cached on every input it depends on: a role judged again on
    the same counts (another verdict over the same windows) reuses it."""

    m: np.ndarray  # expected events per block (0 where now has no block)
    nb: np.ndarray  # exposure (trials) per block (0 where now has no block)
    ok: np.ndarray  # now's blocks
    d: float
    disp: float
    binomial: bool
    sims: int

    def draw(self) -> np.ndarray:
        """The simulated windows (sims x blocks), z_now's units; NaN where now has no block."""
        m, nb, ok, d = self.m, self.nb, self.ok, self.d
        rng = np.random.default_rng(NULL_SEED)
        shape = (self.sims, nb.size)
        if d > 1 + 1e-6:
            x = rng.negative_binomial(np.maximum(m, 1e-12) / (d - 1), 1 / d, shape)
        else:
            x = rng.poisson(m, shape)
        x = np.where(ok, np.minimum(x, nb) if self.binomial else x, np.nan)
        tot = float(nb.sum())
        pc = _median_rows(x[:, ok] / nb[ok])
        pc = np.where(pc <= 0, np.nansum(x, axis=1, keepdims=True) / tot, pc)
        pc = np.clip(pc, 0.5 / tot, 1 - 1e-9)
        family = "binomial" if self.binomial else "poisson"
        with np.errstate(divide="ignore", invalid="ignore"):  # no block: NaN
            return (x - nb * pc) / np.sqrt(self.disp * _count_var(nb, pc, family))

    def h(self, at: int | None, pre: bool, phi: float, s: float, r: float, alpha: float) -> float:
        key = (self.m.tobytes(), self.nb.tobytes(), self.ok.tobytes(), self.d, self.disp)
        return _count_null_h(*key, self.binomial, self.sims, at, pre, phi, s, r, alpha)


@functools.lru_cache(maxsize=256)
def _count_null_h(
    m: bytes, nb: bytes, ok: bytes, d: float, disp: float, binomial: bool, sims: int,
    at: int | None, pre: bool, phi: float, s: float, r: float, alpha: float,
) -> float:  # fmt: skip
    """`CountNull.h`, its arrays as bytes: the cache key is every input h depends on."""
    mv, nbv = np.frombuffer(m), np.frombuffer(nb)
    okv = np.frombuffer(ok, dtype=bool)
    if _nullsim is not None:
        return float(_nullsim.null_h(
            mv.tolist(), nbv.tolist(), okv.tolist(), d, disp, binomial, sims, at, pre, phi, s, r, alpha, NULL_SEED,
            MAD_SCALE, CUSUM_K,
        ))  # fmt: skip
    zs = CountNull(mv, nbv, okv, d, disp, binomial, sims).draw()
    return _null_h(zs, at, pre, phi, s, r, alpha)


def episode_stage(
    z_now: np.ndarray,
    z_refs: list[np.ndarray],
    alpha: float,
    robust: bool,
    fold: bool = True,
    null: Callable[[], CountNull | None] | None = None,
) -> EpisodeStage | None:
    """CUSUM episodes of now's standardised residuals; h for `alpha` over now's blocks, raised
    above every reference cycle's largest excursion (heavy tails).

    `null` (counts): simulated in-control now windows, made on demand (`CountNull`); h is also
    raised to their excursions' (1 - alpha) quantile (`_null_h`, `skewed_counts`): the
    Brook-Evans h assumes normal residuals, clustered or sparse counts are skewed and now's
    median centre sits below their mean (t582).

    A level step at the same phase of every reference window (`recurring_step`, gated at the
    same alpha; `fold`) is part of the reference's shape: every window, now included, is then
    centred on its own level before and after that phase, so the CUSUM looks for episodes
    within those two stretches only, at half the alpha. Now's step at that phase is not an
    episode whatever its size: the caller judges its size against the reference windows' steps
    (`step_test`) with the other half. A step only now has, or at another phase, still is one.
    The gate reads the reference windows only, so the split holds given them."""
    if int(np.sum(~np.isnan(z_now))) < MIN_BLOCKS:
        return None
    same = bool(z_refs) and all(z.size == z_now.size for z in z_refs)
    step = recurring_step(z_refs, alpha) if fold and same else None
    if step is not None:
        alpha /= 2
        z_now = _two_levels(z_now, step.at)
        z_refs = [_two_levels(z, step.at) for z in z_refs]
    pos, vals = _concat(z_refs)
    if vals.size < MIN_BLOCKS:
        return None
    fit = ar1(pos, vals - float(np.mean(vals)))
    pre = fit.significant and fit.phi > 0
    phi = fit.phi if pre else 0.0
    w_refs = [_prewhiten(z, phi) for z in z_refs] if pre else z_refs
    w_now = _prewhiten(z_now, phi) if pre else z_now
    s = _scale(np.concatenate(w_refs), robust)
    if not math.isfinite(s) or s <= 0:
        return None
    w_refs = [w / s for w in w_refs]
    w_now = w_now / s
    caveats = ["recurring_step"] if step else []
    # maximalist: now's own robust spread when it is wider than the reference's (noise that
    # grows with the level, e.g. a share's variance at a higher share). From successive
    # differences: a level shift or an episode adds one or two outliers there, not a spread
    s_now = _scale(np.diff(w_now), True) / math.sqrt(2)
    if math.isfinite(s_now) and s_now > 1:
        w_now = w_now / s_now
        caveats.append("noisier_than_reference")
    n_now = int(np.sum(~np.isnan(w_now)))
    n_ref = int(sum(np.sum(~np.isnan(w)) for w in w_refs))
    # conservative scenario: now's centre (a median of n points) off by its one-sided 95% bound,
    # sigma at its one-sided 95% upper bound from the reference's points
    mu = MU_Z * MEDIAN_SE / math.sqrt(max(1, n_now))
    r = math.exp(CONSERVATIVE_Z * math.sqrt(MAD_VAR / max(1, n_ref)))
    h = cusum_h(n_now, alpha, mu, r)
    sim = null() if null is not None else None
    at = step.at if step is not None else None
    if sim is not None and (h_sim := sim.h(at, pre, phi, s, r, alpha)) > h:
        h = h_sim
        caveats.append("skewed_counts")
    ref_peak = max((max_excursion(w) for w in w_refs), default=0.0)
    if ref_peak > h:
        h = ref_peak * 1.001
        caveats.append("heavy_tails")
    return EpisodeStage(episodes(w_now, h), h, float(phi), pre, z_now, caveats, step)


# per-step data -> blocks ------------------------------------------------------------------------
def block_sums(x: np.ndarray, b: int) -> np.ndarray:
    """Sums over consecutive blocks of b steps; a block with no observed step is NaN."""
    if b <= 1:
        return x.astype(float)
    nb = -(-x.size // b)
    pad = np.full(nb * b, np.nan)
    pad[: x.size] = x
    m = pad.reshape(nb, b)
    seen = np.sum(~np.isnan(m), axis=1)
    return np.where(seen > 0, np.nansum(m, axis=1), np.nan)


@dataclass(frozen=True)
class Onset:
    at_ms: int | None  # None: before the window (the whole window differs)
    lo_ms: int | None
    hi_ms: int
    basis: str  # cusum | changepoint | before_window | recurring_step


@dataclass
class Judgement:
    """One signal (or member) against its reference."""

    kind: str  # share | count | value
    status: str  # changed | no_change | insufficient
    level: Level | None = None
    stage: EpisodeStage | None = None
    direction: str | None = None  # higher | lower
    pattern: str | None = None  # level | shift | blip | burst | sustained
    onset: Onset | None = None
    block: int = 1  # steps per block
    n_eff_now: float | None = None
    now_value: float | None = None  # now's share / rate / mean on the natural scale
    now_interval: tuple[float, float] | None = None
    reasons: list[str] = field(default_factory=list)
    caveats: list[str] = field(default_factory=list)
    extra: dict = field(default_factory=dict)
    #: counts only: the dispersion two ways (`Dispersion`) and the level test under the
    #: cautious one (principle 16)
    dispersion: Dispersion | None = None
    level_cautious: Level | None = None
    #: counts: the reference's expected clusters per window under the typical model (dxy3)
    sparse_per_window: float | None = None
    #: a recurring step folded into the episode stage (`EpisodeStage.step`): now's step size
    #: against the reference windows' (`step_test`; counts: under the cautious dispersion)
    step_level: Level | None = None
    #: the applicability conditions checked (principle 19, 09qv.4: noise_floor); a failed one
    #: makes the status insufficient (the level model did not apply), never a fallback
    conditions: list[Condition] = field(default_factory=list)
    #: values on a constant reference (09qv.4): the exact level model, which judged instead of
    #: the noise model (`exact_level`), and whether its change holds under its cautious model
    exact: ExactLevel | None = None
    exact_special: bool = False
    #: counts (09qv.11): the typical model saw a change but the cautious one did not apply
    #: (`DISPERSION_ESTIMABLE` failed): status insufficient, the typical result as context
    flagged_typical: bool = False

    @property
    def failed(self) -> Condition | None:
        """The first applicability condition that failed (the model did not apply)."""
        return next((c for c in self.conditions if c.met is False), None)

    @property
    def episodes(self) -> list[Episode]:
        return self.stage.episodes if self.stage else []

    @property
    def holds_cautious(self) -> bool:
        """A change that holds under the cautious model: what a special-cause label may rest
        on. Values: their scale is the reference's own (no dispersion model), so any change; on
        a constant reference the exact level model's change, when its cautious model (level
        changes at random times: `ExactLevel.p_cautious`) holds it too. Counts: an episode (the CUSUM's scale is the reference residuals' own, at its 95% upper
        bound, and its h holds for negative-binomial counts at the cautious phi: `_null_h`) or
        the level flagged under the cautious dispersion. A count change with no cautious
        dispersion (`DISPERSION_ESTIMABLE` unmet) is insufficient, never changed (09qv.11)."""
        if self.status != "changed":
            return False
        if self.exact is not None:
            return self.exact_special
        if (
            self.dispersion is None
            or self.episodes
            or (self.step_level and self.step_level.flagged)
        ):
            return True
        return bool(self.level_cautious and self.level_cautious.flagged)


def _shift(cp_y: np.ndarray, side: int | None) -> tuple[int, int, object] | None:
    """The first significant single changepoint (stability.changepoints) in direction `side`
    (any when None): (block, Bai 95% half-width in blocks, the shift). Significant under the
    changepoint test's point model (p): it only dates a change the level / episode tests
    already established (the label rests on them), and the cautious long-run sigma would miss
    the onset of a clear step on a short, autocorrelated window. Its interval (hence Bai's)
    is still the cautious one."""
    pos = np.flatnonzero(~np.isnan(cp_y))
    if pos.size == 0:
        return None
    for sh in changepoints(pos.astype(np.int64), pos.astype(np.int64), cp_y[pos], cautious=False):
        if sh.delta == 0 or (side is not None and (sh.delta > 0) != (side > 0)):
            continue
        half = (sh.interval[1] - sh.interval[0]) / 2
        slr = half / (z_of(1 - CP_ALPHA / 2) * math.sqrt(1 / sh.n_before + 1 / sh.n_after))
        return int(pos[sh.index]), math.ceil(BAI_95 * (slr / abs(sh.delta)) ** 2) + 1, sh
    return None


def _finish(j: Judgement, ts: np.ndarray, step_ms: int, lookback_ms: int, cp_y: np.ndarray):
    """Direction, pattern and onset from the detectors.

    An episode relative to now's own (median) level that opens at the window's start, on the
    other side of the change, means the change covers most of the window: now's median is
    past it. Then the onset is the window's single changepoint (Bai's interval), not an
    excursion of noise around the new level."""
    lv, eps, sl = j.level, j.episodes, j.step_level
    if not (lv and lv.flagged) and not eps and not (sl and sl.flagged):
        j.status = "no_change"
        return j
    j.status = "changed"
    b, n = j.block, ts.size
    block_ms = b * step_ms

    def start_of(i: int) -> int:
        return int(ts[min(i * b, n - 1)]) - step_ms

    def end_of(i: int) -> int:
        return int(ts[min((i + 1) * b, n) - 1])

    side = (1 if lv.effect > 0 else -1) if lv and lv.flagged else None
    first = eps[0] if eps else None
    past = first is not None and first.start <= 1 and (side is None or first.side != side)
    if past and first is not None and (cp := _shift(cp_y, -first.side)) is not None:
        blk, hw, _ = cp
        side = -first.side
        at = start_of(blk)
        hi = min(int(ts[-1]), at + hw * block_ms)
        j.onset = Onset(at, at - hw * block_ms - lookback_ms, hi, "changepoint")
        j.direction, j.pattern = ("higher" if side > 0 else "lower"), "shift"
        return j
    if side is None and first is None and sl is not None and j.stage and j.stage.step:
        # only now's recurring step differs: a shift at the reference windows' phase
        at = start_of(j.stage.step.at)
        j.onset = Onset(at, at - block_ms - lookback_ms, end_of(j.stage.step.at), "recurring_step")
        j.direction, j.pattern = ("higher" if sl.effect > 0 else "lower"), "shift"
        return j
    if side is None:
        side = first.side if first else 1
    j.direction = "higher" if side > 0 else "lower"
    mine = [e for e in eps if e.side == side]
    if mine:
        e = mine[0]
        at = start_of(e.start)
        j.onset = Onset(at, at - block_ms - lookback_ms, end_of(e.signal), "cusum")
        if e.end is None:
            j.pattern = "sustained"
        elif (e.blocks or 0) <= BLIP_BLOCKS:
            j.pattern = "blip"
        else:
            j.pattern = "burst"
        return j
    if (cp := _shift(cp_y, side)) is not None:
        blk, hw, _ = cp
        at = start_of(blk)
        hi = min(int(ts[-1]), at + hw * block_ms)
        j.onset = Onset(at, at - hw * block_ms - lookback_ms, hi, "changepoint")
        j.pattern = "shift"
        return j
    j.onset = Onset(None, None, int(ts[0]) - step_ms, "before_window")
    j.pattern = "level"
    return j


# shares and counts ------------------------------------------------------------------------------
@dataclass(frozen=True)
class Dispersion:
    """The variance inflation of a count window over binomial (Poisson) independence, two
    ways (principle 16: results are model outputs; the label rests on the cautious one).

    - typical: the reference cycles' median Pearson dispersion phi (>= 1): now is as dispersed
      as a typical reference window; independence (phi = 1) when none can estimate it;
    - cautious (09qv.11): an upper bound on now's dispersion from the reference windows alone
      (`cautious_dispersion`): the larger of the noisiest of >= MIN_CYCLES reference phis (now
      may be as dispersed as the noisiest normal window) and the reference's pooled per-step
      dispersion at its one-sided DISPERSION_UPPER confidence bound, its degrees of freedom
      the independent clusters the reference saw (a few events cannot bound their clustering).
      None when the reference cannot bound it (`DISPERSION_ESTIMABLE`: events in fewer than 2
      reference windows, or under one cluster): the cautious model does not apply, and a
      change only the typical model sees is insufficient data (principle 19), never labelled.
      The judged window's own dispersion is never the cautious one: it is a single window's
      (one draw of a dispersion that varies between windows), a change inflates it, and no
      within-window dispersion sees an episode as long as the window (09qv.11; analyze's
      departure, emxw, needs a long baseline for it).

    No request sibling: a share is binomial given the requests per step, so traffic burstiness
    is conditioned out (only errors clustering beyond their requests, e.g. retries, inflate it).
    Both are the variance inflation (phi x tau): the reference phis times the autocorrelation
    time tau of the reference residuals (1 without them); the pooled bound carries its own tau."""

    typical: float  # phi x tau
    cautious: float | None  # phi x tau; None: not estimable (DISPERSION_ESTIMABLE failed)
    source: str  # reference_max | reference_upper | poisson_floor | not_estimable
    tau: float
    reference: list[float]  # per reference cycle with events (block phis)
    #: the reference's pooled per-step dispersion (phi x tau), its upper bound and the
    #: independent clusters (its degrees of freedom) behind it; None: no pooled estimate
    pooled: float | None = None
    upper: float | None = None
    clusters: float | None = None
    windows: int = 0  # reference windows with events


DISPERSION_SOURCE = {
    "reference_max": "the noisiest reference window",
    "reference_upper": "the reference windows' pooled dispersion at its upper confidence bound",
    "poisson_floor": "independence (no source shows more)",
    "not_estimable": "nothing: the reference cannot bound it",
}
#: one-sided confidence of the pooled dispersion's upper bound (as analyze's clean spread,
#: analysis.diagnostics.DISPERSION_CONFIDENCE)
DISPERSION_UPPER = 0.95
DISPERSION_ESTIMABLE = "dispersion_estimable"
DISPERSION_REQUIRED = (
    f"an upper bound on the dispersion from the reference windows alone: events in >= 2 "
    f"reference windows and >= 1 independent cluster (the pooled dispersion's "
    f"{DISPERSION_UPPER:.0%} upper bound; with >= {MIN_CYCLES} windows estimating it, also the "
    "noisiest of them)"
)


def _chi2_lower(k: int, c: float = DISPERSION_UPPER) -> float:
    """The chi-square(k) quantile with probability c above it: exact to k = 100, else
    Wilson-Hilferty (within 0.1%), as analysis.diagnostics.spread."""
    if k <= 100:
        return chi2_isf(c, k)
    return k * (1 - 2 / (9 * k) + z_of(1 - c) * math.sqrt(2 / (9 * k))) ** 3


def pooled_dispersion(
    refs: list[tuple[np.ndarray, np.ndarray]], family: str
) -> tuple[float, float, float] | None:
    """The reference windows' pooled per-step dispersion and its upper confidence bound
    (09qv.11): Pearson residuals of every window with events around its own share (rate),
    phi = their sum of squares over the sum of (steps - 1), x the integrated autocorrelation
    time of the pooled residuals; its one-sided DISPERSION_UPPER upper bound est x k /
    chi2_{1 - c}(k) on k = min(the degrees of freedom, the events / est) independent
    clusters (the same bound as analyze's clean spread: a few events bound the clustering
    loosely). Windows with no event say nothing about clustering (their emptiness is the
    level test's between-window variation). (phi x tau, upper, clusters); None with events
    in fewer than 2 windows or under 1 cluster."""
    pos, vals, df, events, off, windows = [], [], 0, 0.0, 0, 0
    for a, n in refs:
        a, n = np.asarray(a, float), np.asarray(n, float)
        ok = ~np.isnan(a) & ~np.isnan(n) & (n > 0)
        A, N = float(a[ok].sum()), float(n[ok].sum())
        if ok.sum() >= 2 and A > 0 and not (family == "binomial" and A >= N):
            nv = n[ok]
            p = A / N
            pos.append(np.flatnonzero(ok) + off)
            vals.append((a[ok] - nv * p) / np.sqrt(_count_var(nv, p, family)))
            df += int(ok.sum()) - 1
            events += A
            windows += 1
        off += a.size + 2
    if windows < 2:
        return None
    r = np.concatenate(vals)
    tau = tau_int(np.concatenate(pos).astype(np.int64), r) if r.size >= 8 else 1.0
    est = max(1.0, float(np.sum(r**2)) / df) * tau
    k = math.floor(round(min(df, events / est), 3))  # 4 events at phi 1.00002: 4 clusters
    if k < 1:
        return None
    return est, est * k / _chi2_lower(k), events / est


def _count_var(n: np.ndarray, p: float, family: str) -> np.ndarray:
    """Binomial (n trials) or Poisson (n exposure) variance of the counts at share (rate) p."""
    return n * p * (1 - p) if family == "binomial" else n * p


def _link(a: float, n: float, family: str, infl: float) -> tuple[float, float]:
    """(level, variance) of a window's share (logit) or rate (log) on effective counts."""
    if family == "binomial":
        return logit_share(a / infl, n / infl)
    return math.log((a + 0.5) / n), infl / (a + 0.5)


def cautious_dispersion(
    typical: float,
    phis: list[float],
    tau: float,
    refs: list[tuple[np.ndarray, np.ndarray]],
    family: str,
) -> Dispersion:
    """The two dispersion models (`Dispersion`): `typical` (phi x tau) and the cautious upper
    bound from the reference windows alone (09qv.11), the widest of independence (the typical
    model), the noisiest of >= MIN_CYCLES block phis x tau and the pooled per-step bound
    (`pooled_dispersion`); not estimable (cautious None) with neither of the last two."""
    pooled = pooled_dispersion(refs, family)
    cands = {"poisson_floor": typical}
    if len(phis) >= MIN_CYCLES:
        cands["reference_max"] = max(1.0, max(phis)) * tau
    if pooled is not None:
        cands["reference_upper"] = pooled[1]
    windows = sum(1 for a, _ in refs if float(np.nansum(a)) > 0)
    stats = pooled if pooled is not None else (None, None, None)
    if len(cands) == 1:
        return Dispersion(typical, None, "not_estimable", tau, phis, *stats, windows)
    src, infl_c = widest(cands)
    return Dispersion(typical, float(infl_c), src, tau, phis, *stats, windows)


def judge_counts(
    now: tuple[np.ndarray, np.ndarray],
    refs: list[tuple[np.ndarray, np.ndarray]],
    ts: np.ndarray,
    step_ms: int,
    *,
    family: str = "binomial",
    alpha_level: float,
    alpha_episode: float,
    lookback_ms: int = 0,
) -> Judgement:
    """Events a_t out of n_t per step: binomial (n = trials) or Poisson (n = exposure, s)."""
    kind = "share" if family == "binomial" else "count"
    j = Judgement(kind, "insufficient")
    a0, n0 = (np.asarray(x, float) for x in now)
    ok0 = ~np.isnan(a0) & ~np.isnan(n0) & (n0 > 0)
    A0, N0 = float(a0[ok0].sum()), float(n0[ok0].sum())
    rs = []
    for a, n in refs:
        a, n = np.asarray(a, float), np.asarray(n, float)
        ok = ~np.isnan(a) & ~np.isnan(n) & (n > 0)
        if ok.sum() >= max(2, ok0.sum() // 2):
            rs.append((np.where(ok, a, np.nan), np.where(ok, n, np.nan)))
    if N0 <= 0:
        j.reasons.append(
            "no requests in the window" if kind == "share" else "no data in the window"
        )
        return j
    if len(rs) < MIN_CYCLES:
        j.reasons.append(f"{len(rs)} usable reference windows (< {MIN_CYCLES})")
        return j
    A_r = sum(float(np.nansum(a)) for a, _ in rs)
    N_r = sum(float(np.nansum(n)) for _, n in rs)
    p_ref = A_r / N_r
    if A_r == 0 and A0 == 0:
        j.status = "no_change"
        j.now_value, j.now_interval = 0.0, None
        j.reasons.append("no events in the window or the reference windows (exact)")
        return j
    # blocks: >= MIN_EXPECTED events per block at the reference rate, for the normal residual
    med_n = float(np.nanmedian(np.concatenate([n for _, n in rs])))
    e_step = max(p_ref, 0.5 / N_r) * med_n
    b = max(1, math.ceil(MIN_EXPECTED / e_step)) if e_step > 0 else a0.size
    a0[~ok0], n0[~ok0] = np.nan, np.nan

    def dispersions(b: int):
        """Per reference cycle: its block sums, Pearson residuals and phi (cycles with events)."""
        blocks = [(block_sums(a, b), block_sums(n, b)) for a, n in rs]
        phis, resid = [], []
        for ab, nb in blocks:
            ok = ~np.isnan(ab) & ~np.isnan(nb) & (nb > 0)
            p = float(ab[ok].sum() / nb[ok].sum())
            if p <= 0 or (family == "binomial" and p >= 1) or ok.sum() < 3:
                resid.append(np.full(ab.size, np.nan))
                continue
            r = np.where(ok, (ab - nb * p) / np.sqrt(_count_var(nb, p, family)), np.nan)
            phis.append(float(np.nansum(r**2)) / (ok.sum() - 1))
            resid.append(r)
        return blocks, phis, resid

    # dispersion and autocorrelation from the reference cycles
    blocks, phis, resid = dispersions(b)
    # clustered events (bead 8jjy): per-step residuals of clustered counts are skewed (the
    # median block far below the mean), now's CUSUM drifts on them and the 4-7 reference peaks
    # are too few to guard it (FAR 14% under negative-binomial errors). Coarsening to
    # MIN_EXPECTED clusters per block (events / the cautious phi) fixed that at a cost: phi also
    # carries rate jitter, so phi ~1.2-2 already halved the blocks (x3 burst 97% -> 80%; amid
    # clustered errors < 8 blocks, no episode test). Instead the blocks stay and the CUSUM's h
    # is simulated under the cautious phi (`null` below, t582)
    j.block = b
    ab0, nb0 = block_sums(a0, b), block_sums(n0, b)
    disp = max(1.0, float(np.median(phis))) if phis else 1.0
    pos, vals = _concat([r / math.sqrt(disp) for r in resid])
    tau = tau_int(pos, vals) if vals.size >= 8 else 1.0
    infl = disp * tau
    # cautious dispersion (Dispersion, 09qv.11): an upper bound from the reference windows alone
    j.dispersion = dp = cautious_dispersion(infl, [float(v) for v in phis], tau, rs, family)
    estimable = dp.cautious is not None
    src, infl_c = dp.source, dp.cautious if dp.cautious is not None else math.nan
    scale = "logit" if family == "binomial" else "log"

    def level_at(inf: float) -> Level | None:
        # Var(total) = phi tau x the binomial (Poisson) variance: phi and tau both from blocks
        lv_refs = [_link(float(np.nansum(a)), float(np.nansum(n)), family, inf) for a, n in rs]
        l0, v0 = _link(A0, N0, family, inf)
        return level_test(
            l0, v0, np.array([x for x, _ in lv_refs]), np.array([v for _, v in lv_refs]),
            alpha_level, scale,
        )  # fmt: skip

    j.level = level_at(infl)
    if estimable:
        j.level_cautious = j.level if infl_c == infl else level_at(infl_c)
    # a sparse reference (p9gx, dxy3): the exact conditional test, alone or blended with the t
    s0 = N0 / (N0 + N_r)
    j.sparse_per_window = A_r / infl / len(rs)
    if j.level is not None:
        j.level = sparse_level(j.level, A0, A_r, s0, infl, alpha_level, len(rs))
    if j.level_cautious is not None:
        j.level_cautious = sparse_level(j.level_cautious, A0, A_r, s0, infl_c, alpha_level, len(rs))
    # counts carry their own sampling variance (the continuity-corrected link's, > 0 even with
    # no events), and a reference with none goes to the exact conditional test (p9gx, dxy3)
    j.conditions.append(Condition(
        NOISE_FLOOR, NOISE_REQUIRED,
        f"counts: {'binomial' if family == 'binomial' else 'Poisson'} sampling variance x the "
        f"dispersion; the reference saw {A_r:g} events"
        + (" (the exact conditional test)" if j.level is not None and j.level.test != "t" else ""),
        True,
    ))  # fmt: skip
    j.n_eff_now = N0 / infl if family == "binomial" else A0 / infl
    j.now_value = A0 / N0
    if family == "binomial":
        j.now_interval = wilson(A0 / infl, N0 / infl)
    else:
        h = 1.96 * math.sqrt(max(A0, 0.5) * infl) / N0
        j.now_interval = (max(0.0, A0 / N0 - h), A0 / N0 + h)
    if disp > 1.5:
        j.caveats.append("overdispersed")
    if j.level is None:
        j.reasons.append("fewer than 3 typical reference windows")
    # episodes: Pearson residuals around now's own robust level (median block share)
    nblocks = int(np.sum(~np.isnan(nb0)))
    if nblocks >= MIN_BLOCKS:

        def z_of_cycle(ab: np.ndarray, nb: np.ndarray) -> np.ndarray:
            ok = ~np.isnan(ab) & ~np.isnan(nb) & (nb > 0)
            if ok.sum() < 3:
                return np.full(ab.size, np.nan)
            pc = float(np.median(ab[ok] / nb[ok]))
            if pc <= 0:
                pc = float(ab[ok].sum() / nb[ok].sum())
            pc = min(max(pc, 0.5 / float(nb[ok].sum())), 1 - 1e-9)
            return np.where(ok, (ab - nb * pc) / np.sqrt(disp * _count_var(nb, pc, family)), np.nan)

        z0 = z_of_cycle(ab0, nb0)

        def null() -> CountNull | None:
            """In-control now windows at the cautious phi (`CountNull`); None when they are no
            more skewed than Poisson at MIN_EXPECTED events (what the blocks assume): the normal
            h stands."""
            if not estimable:  # no cautious null: the role is insufficient if it changed
                return None
            # the cautious phi: the noisiest reference block phi, or the pooled bound (its
            # long-run inflation, tau included: at least the block phi it stands for)
            pooled = src == "reference_upper" or not phis
            d = max(1.0, infl_c) if pooled else max(1.0, max(phis))
            ok = ~np.isnan(ab0) & ~np.isnan(nb0) & (nb0 > 0)
            nb = np.where(ok, nb0, 0.0)
            m = nb * p_ref
            if (2 * d - 1) / math.sqrt(d * float(np.median(m[ok]))) <= 1 / math.sqrt(MIN_EXPECTED):
                return None
            # sized for half the alpha: a folded recurring step halves the stage's
            sims = null_sims(alpha_episode / 2)
            return CountNull(m, nb, ok, d, disp, family == "binomial", sims)

        j.stage = episode_stage(
            z0, [z_of_cycle(a, n) for a, n in blocks], alpha_episode, False, null=null
        )
        if j.stage:
            j.caveats += j.stage.caveats
        if j.stage and j.stage.step:
            cut = j.stage.step.at * b

            def segs(a: np.ndarray, n: np.ndarray) -> Segments:
                lv = []
                for x in (slice(0, cut), slice(cut, None)):
                    A, N = float(np.nansum(a[x])), float(np.nansum(n[x]))
                    # no exposure on a side: a NaN level (left out, or no test for now)
                    ok = N > 0 and estimable
                    lv.append(_link(A, N, family, infl_c) if ok else (math.nan, math.nan))
                return lv[0], lv[1]

            j.step_level = step_test(
                segs(a0, n0), [segs(a, n) for a, n in rs], alpha_episode / 2, scale
            )
    else:
        j.caveats.append("few_events_for_onsets")
    if j.level is None and j.stage is None:
        return j
    cp = j.stage.z if j.stage else np.full(1, np.nan)
    j = _finish(j, ts, step_ms, lookback_ms, cp)
    return _cautious_condition(j, A_r, len(rs))


def _cautious_condition(j: Judgement, events: float, windows: int) -> Judgement:
    """Principle 19 for the cautious dispersion model (09qv.11), as analyze's departure checks
    its clustered model (emxw): checked only where the answer depends on it. A change the
    typical model does not see is no change under any larger dispersion (the level's p and the
    CUSUM's h only grow with it), so no condition is needed for it. A change it does see rests
    on the cautious model (principle 16); when the reference cannot bound the dispersion
    (`DISPERSION_ESTIMABLE`) that model did not apply: insufficient data naming the condition
    (not undetermined, which is two applicable models disagreeing), the typical model's
    result kept as context (`flagged_typical`, its level, episodes and onset)."""
    dp = j.dispersion
    if j.status != "changed" or dp is None:
        return j
    if dp.cautious is not None:
        obs = (
            f"{len(dp.reference)} reference windows estimate a block dispersion; pooled "
            f"dispersion {dp.pooled:.3g} on ~{dp.clusters:.3g} independent clusters in "
            f"{dp.windows} windows, its {DISPERSION_UPPER:.0%} upper bound {dp.upper:.3g}"
            if dp.pooled is not None and dp.upper is not None and dp.clusters is not None
            else f"{len(dp.reference)} reference windows estimate a block dispersion"
        )
        j.conditions.append(Condition(DISPERSION_ESTIMABLE, DISPERSION_REQUIRED, obs, True))
        return j
    if events <= 0:
        obs = f"no event in the {windows} reference windows"
    elif dp.windows < 2:
        obs = f"{events:g} events in the {windows} reference windows, all in one of them"
    else:
        obs = f"{events:g} events in the {windows} reference windows: under one independent cluster"
    c = Condition(DISPERSION_ESTIMABLE, DISPERSION_REQUIRED, obs, False)
    j.conditions.append(c)
    j.status = "insufficient"
    j.flagged_typical = True
    j.reasons.append(
        f"insufficient data ({c.name}): the typical model (dispersion {dp.typical:.3g}) sees a "
        f"change, the cautious one, which a label rests on, does not apply: it requires "
        f"{c.required}; observed {obs} (hint: a reference with more windows, or longer ones, "
        "that saw events)"
    )
    return j


# values ---------------------------------------------------------------------------------------
def _exact_finish(
    j: Judgement, ex: ExactLevel, ts: np.ndarray, step_ms: int, lookback_ms: int
) -> Judgement:
    """Direction, pattern and onset of the exact level model's change (09qv.4): the held run's
    first step; held from the window's start to its end: a level (no onset inside the window);
    from inside to the end: a shift; ended inside: a burst."""
    assert ex.start is not None and ex.end is not None
    j.status = "changed"
    j.direction = "higher" if ex.delta > 0 else "lower"
    a = ex.start
    if ex.from_start and ex.to_end:
        j.pattern = "level"
        j.onset = Onset(None, None, int(ts[0]) - step_ms, "before_window")
    else:
        j.pattern = "shift" if ex.to_end else "burst"
        at = int(ts[a]) - step_ms
        lo = int(ts[a - 1]) - step_ms if a > 0 else at - step_ms
        j.onset = Onset(at, lo - lookback_ms, int(ts[a]), "exact_level")
    j.reasons.append(ex.describe())
    return j


def noise_floor(j: Judgement, mad: float, GR: list[np.ndarray], scale: str) -> float | None:
    """Principle 19's noise_floor for a value's level test (09qv.4), recorded in j.conditions:
    the variance floor of a window's level (on the link scale), None when the condition fails.

    With noise within the windows (`mad`, the robust sigma of the reference windows' residuals
    around their own levels, > 0) the windows' levels carry their sampling noise (sigma^2 tau /
    n) and the floor is 0: the test as before (a quantised signal whose noise spans several
    steps of its resolution dithers: its rounding errors are near independent and average out).
    Without it (most steps sit exactly at their window's level: a held or quantised gauge, a
    replica count; the MAD of such readings is 0 until the noise reaches about half a step) the
    sampling noise is a few rare readings off the level (sigma falls back to their sd), treated
    as continuous noise averaging over n steps, and k identical windows give a sd of 0 (p = 0
    for any change). A gauge at 3 with a rare reading at 2 or 4 (1% of steps) was flagged in 5%
    of quiet windows at alpha 1%, a constant one for any change. The floor is then the
    resolution's: q,
    the smallest step between the reference's distinct values (1 for a gauge reporting
    integers), bounds what the windows' levels can show, and the variation of true levels within
    one step cannot be seen; its variance, a uniform over one step, q^2 / 12 (Sheppard), is a
    floor on each window's level, not divided by the window's steps: a level held between two
    readings rounds the same way at every step, so the rounding errors do not average out. The
    floor is absolute (in the metric's own units, on the link scale) and comes from the data: a
    relative floor (a fraction of the level) would be an invented constant with no measurement
    behind it. With one distinct value in every reference window there is neither noise nor a
    resolution: the condition fails (the window identical to it is an exact no change, the
    caller's to say)."""
    if mad > 0:
        j.conditions.append(Condition(
            NOISE_FLOOR, NOISE_REQUIRED,
            f"noise within the reference windows: robust sigma {mad:.3g} ({scale} scale)", True,
        ))  # fmt: skip
        return 0.0
    q = resolution(np.concatenate(GR))
    if q is None:
        vals = np.concatenate([x[np.isfinite(x)] for x in GR])
        v = float(np.exp(vals[0])) if scale == "log" else float(vals[0])
        j.conditions.append(Condition(
            NOISE_FLOOR, NOISE_REQUIRED,
            f"every reference window constant at {v:g}: no noise and no resolution", False,
        ))  # fmt: skip
        return None
    qs = f"x{math.exp(q):.4g}" if scale == "log" else f"{q:.3g}"
    j.conditions.append(Condition(
        NOISE_FLOOR, NOISE_REQUIRED,
        f"no noise within the reference windows (robust sigma 0: most steps at their window's "
        f"level); their resolution {qs} (the smallest step between their values): each window's "
        "level variance at least q^2 / 12",
        True,
    ))  # fmt: skip
    return q * q / 12


def judge_values(
    now: np.ndarray,
    refs: list[np.ndarray],
    ts: np.ndarray,
    step_ms: int,
    *,
    alpha_level: float,
    alpha_episode: float,
    lookback_ms: int = 0,
    phase_aligned: bool = False,
    interval_steps: float = 1.0,
    gap_steps: int = 0,
) -> Judgement:
    """A per-step value (rate, utilization, queue length, concurrency) against the reference
    windows. Log scale when every value is > 0, else linear. With day/week references the
    within-window shape (median over the cycles, leave-one-out for each cycle) is removed first.
    A reference held at one value (no noise: noise_floor fails) is judged by the exact level
    model (`exact_level`; `interval_steps` the series interval in steps, `gap_steps` the steps
    between the last reference window and now)."""
    j = Judgement("value", "insufficient")
    y0 = np.asarray(now, float)
    rs = [np.asarray(r, float) for r in refs]
    n0 = int(np.sum(~np.isnan(y0)))
    rs = [r for r in rs if np.sum(~np.isnan(r)) >= max(2, n0 // 2)]
    if n0 < 3:
        j.reasons.append("fewer than 3 points in the window")
        return j
    if len(rs) < MIN_CYCLES:
        j.reasons.append(f"{len(rs)} usable reference windows (< {MIN_CYCLES})")
        return j
    allv = np.concatenate([y0[~np.isnan(y0)], *[r[~np.isnan(r)] for r in rs]])
    scale = "log" if np.all(allv > 0) else "linear"
    g = np.log if scale == "log" else (lambda x: x)
    G0, GR = g(y0), [g(r) for r in rs]
    k = len(GR)

    def shape(excl: int | None) -> np.ndarray:
        if not phase_aligned:
            return np.zeros(y0.size)
        mats = [x - np.nanmedian(x) for i, x in enumerate(GR) if i != excl]
        with np.errstate(all="ignore"):
            s = np.nanmedian(np.vstack(mats), axis=0)
        return np.nan_to_num(s)

    d0 = G0 - shape(None)
    w_refs = []
    for i, x in enumerate(GR):
        d = x - shape(i)
        w_refs.append(d - np.nanmedian(d))
    pooled = np.concatenate([w[~np.isnan(w)] for w in w_refs])
    sigma = _scale(pooled, True)
    pos, vals = _concat(w_refs)
    tau = tau_int(pos, vals) if vals.size >= 8 and np.std(vals) > 0 else 1.0
    if not math.isfinite(sigma) or sigma <= 0:
        sigma = 0.0
    floor = noise_floor(j, robust_sigma(pooled) if pooled.size else 0.0, GR, scale)
    if floor is None:  # a constant reference: no noise to judge by; the exact model (09qv.4)
        j.now_value = float(np.nanmean(y0))
        j.caveats.append("constant_reference")
        ex = exact_level(rs, y0, interval_steps, gap_steps)
        assert ex is not None  # the reference reads one value
        j.exact, j.exact_special = ex, ex.special(alpha_level)
        j.conditions += ex.conditions
        j.caveats += ex.caveats
        if ex.status == "changed":
            return _exact_finish(j, ex, ts, step_ms, lookback_ms)
        j.status = "no_change" if ex.status == "no_change" else "insufficient"
        if ex.status == "no_change":
            j.reasons.append(ex.describe())
        else:
            f = ex.failed
            assert f is not None
            j.reasons.append(
                f"insufficient data ({f.name}): the level test does not apply (noise_floor: "
                f"{j.conditions[0].observed}) nor the exact level model, it requires "
                f"{f.required}; observed {f.observed} (hint: a reference with more windows, or a "
                "longer one, that shows the signal's variation)"
            )
        return j
    lv = [
        (float(np.nanmean(x)), max(floor, sigma**2 * tau / max(1, int(np.sum(~np.isnan(x))))))
        for x in GR
    ]
    l0 = float(np.nanmean(G0))
    v0 = max(floor, sigma**2 * tau / n0)
    j.level = level_test(
        l0, v0, np.array([a for a, _ in lv]), np.array([b for _, b in lv]), alpha_level, scale
    )
    j.now_value = float(np.nanmean(y0))
    j.n_eff_now = n0 / tau
    if sigma > 0:
        se = sigma * math.sqrt(tau / n0)
        lo, hi = l0 - 1.96 * se, l0 + 1.96 * se
        j.now_interval = (math.exp(lo), math.exp(hi)) if scale == "log" else (lo, hi)
        z0 = (d0 - np.nanmedian(d0)) / sigma
        j.stage = episode_stage(
            z0, [w / sigma for w in w_refs], alpha_episode, True, fold=not phase_aligned
        )
        if j.stage:
            j.caveats += j.stage.caveats
        if j.stage and j.stage.step:
            cut = j.stage.step.at
            # the segments' sampling noise: the reference residuals around their own two levels
            # (the window-level sigma and tau carry the step itself)
            two = [_two_levels(x, cut, np.nanmean) for x in GR]
            sg2 = _scale(np.concatenate(two), True) ** 2
            pos2, vals2 = _concat(two)
            tau2 = tau_int(pos2, vals2) if vals2.size >= 8 and np.std(vals2) > 0 else 1.0

            def segs(x: np.ndarray) -> Segments:
                lv = []
                for part in (x[:cut], x[cut:]):
                    m = int(np.sum(~np.isnan(part)))
                    lv.append((float(np.nanmean(part)), sg2 * tau2 / m) if m else (math.nan,) * 2)
                return lv[0], lv[1]

            j.step_level = step_test(segs(G0), [segs(x) for x in GR], alpha_episode / 2, scale)
    else:
        j.caveats.append("constant_reference")
    if j.level is None and j.stage is None:
        if k < MIN_CYCLES:
            j.reasons.append("fewer than 3 typical reference windows")
        return j
    cp = j.stage.z if j.stage else np.full(1, np.nan)
    return _finish(j, ts, step_ms, lookback_ms, cp)


# bounds ---------------------------------------------------------------------------------------
@dataclass(frozen=True)
class NearBound:
    bound: float
    threshold: float
    steps: int  # steps at or above the threshold
    runs: list[tuple[int, int]]  # [first, last] step index of runs >= NEAR_RUN


def near_bound(y: np.ndarray, bound: float, frac: float = NEAR_BOUND) -> NearBound:
    """Runs of >= NEAR_RUN steps at or above frac x bound (exact counts; a rule, not a test)."""
    thr = frac * bound
    hot = np.nan_to_num(np.asarray(y, float), nan=-math.inf) >= thr
    runs, start = [], None
    for i, h in enumerate(np.r_[hot, False]):
        if h and start is None:
            start = i
        elif not h and start is not None:
            if i - start >= NEAR_RUN:
                runs.append((start, i - 1))
            start = None
    return NearBound(bound, thr, int(hot.sum()), runs)


# ordering -------------------------------------------------------------------------------------
@dataclass(frozen=True)
class Order:
    order: list[str]  # roles by onset estimate (before-window first)
    clusters: list[list[str]]  # roles whose onset intervals overlap, in order
    first: str | None  # a single first mover, when its interval clears every later one


def order_onsets(onsets: dict[str, Onset]) -> Order:
    """Order changed roles by onset; overlapping intervals are one cluster (not ordered)."""
    if not onsets:
        return Order([], [], None)

    def lo(o: Onset) -> float:
        return -math.inf if o.lo_ms is None else float(o.lo_ms)

    def at(o: Onset) -> float:
        return -math.inf if o.at_ms is None else float(o.at_ms)

    roles = sorted(onsets, key=lambda r: (at(onsets[r]), onsets[r].hi_ms, r))
    clusters: list[list[str]] = []
    reach = -math.inf
    for r in roles:
        o = onsets[r]
        if clusters and lo(o) <= reach:
            clusters[-1].append(r)
            reach = max(reach, float(o.hi_ms))
        else:
            clusters.append([r])
            reach = float(o.hi_ms)
    first = clusters[0][0] if len(clusters[0]) == 1 else None
    return Order(roles, clusters, first)


# a binding: the family ------------------------------------------------------------------------
@dataclass
class RoleInput:
    """One role's data on now's step grid: kind share | count -> (a, n) arrays per cycle; value
    -> y arrays. `members` (value roles judged per member): {member: (now, refs)}."""

    kind: str
    now: object = None
    refs: list = field(default_factory=list)
    members: dict[str, tuple[object, list]] | None = None
    lookback_ms: int = 0
    phase_aligned: bool = False
    bound: float | None = None  # natural bound (utilization 1 or 100; a saturation limit)
    #: the exact level model (values on a constant reference, 09qv.4): the series interval in
    #: steps, and the steps between the last reference window and now
    interval_steps: float = 1.0
    gap_steps: int = 0


@dataclass
class RoleResult:
    judgement: Judgement
    alpha_level: float
    alpha_episode: float
    member: str | None = None  # per-member role: the member the judgement is
    members: list[tuple[str, Judgement]] = field(default_factory=list)
    near: dict[str, NearBound] = field(default_factory=dict)  # per member (or "" for the total)


@dataclass(frozen=True)
class Family:
    alpha: float
    roles: int
    per_role: float
    per_detector: float


def family(alpha: float, roles: int) -> Family:
    """Bonferroni over the judged roles; each role's budget split between its two detectors."""
    m = max(1, roles)
    return Family(alpha, m, alpha / m, alpha / (2 * m))


def _judge_one(inp: RoleInput, now, refs, ts, step_ms, a: float) -> Judgement:
    if inp.kind == "value":
        return judge_values(
            now, refs, ts, step_ms, alpha_level=a, alpha_episode=a,
            lookback_ms=inp.lookback_ms, phase_aligned=inp.phase_aligned,
            interval_steps=inp.interval_steps, gap_steps=inp.gap_steps,
        )  # fmt: skip
    return judge_counts(
        now, refs, ts, step_ms, family="binomial" if inp.kind == "share" else "poisson",
        alpha_level=a, alpha_episode=a, lookback_ms=inp.lookback_ms,
    )  # fmt: skip


def _rank(j: Judgement) -> tuple:
    """Representative member: changed first, earliest onset, then strongest level evidence."""
    on = j.onset.at_ms if j.onset and j.onset.at_ms is not None else -math.inf
    return (j.status != "changed", on if j.status == "changed" else 0, j.level.p if j.level else 1)


def judge_roles(
    inputs: dict[str, RoleInput], ts: np.ndarray, step_ms: int, alpha: float = 0.05
) -> tuple[dict[str, RoleResult], Family, Order]:
    """Every role against its reference at family-wise alpha, and the order of the onsets."""
    fam = family(alpha, len(inputs))
    out: dict[str, RoleResult] = {}
    for role, inp in inputs.items():
        if inp.members:
            a = fam.per_detector / len(inp.members)
            js = [
                (m, _judge_one(inp, now, refs, ts, step_ms, a))
                for m, (now, refs) in inp.members.items()
            ]
            best = min(js, key=lambda x: _rank(x[1]))
            res = RoleResult(best[1], a, a, best[0], js)
            nows = {m: now for m, (now, _) in inp.members.items()}
        else:
            a = fam.per_detector
            res = RoleResult(_judge_one(inp, inp.now, inp.refs, ts, step_ms, a), a, a)
            nows = {"": inp.now}
        if inp.bound is not None and inp.kind == "value":
            res.near = {m: near_bound(np.asarray(y, float), inp.bound) for m, y in nows.items()}
        out[role] = res
    onsets = {
        r: res.judgement.onset
        for r, res in out.items()
        if res.judgement.status == "changed" and res.judgement.onset is not None
    }
    return out, fam, order_onsets(onsets)


# latency threshold ------------------------------------------------------------------------------
#: the latency threshold: the reference's ~p95 bucket edge
SLOW_SHARE = 0.05
MIN_OVER = 20  # expected observations above the threshold per reference window


def share_threshold(
    refs: list, edges: np.ndarray, target: float = SLOW_SHARE
) -> tuple[float | None, bool]:
    """From the reference windows only (never from now): the common bucket edge whose pooled
    share above is nearest `target` (log distance) among edges with >= MIN_OVER observations
    above per window; else the nearest with fewer (second value False). `refs`: window
    histograms (analysis.seasonal_dist.Hist)."""
    refs = [h for h in refs if h.n > 0]
    if not refs or edges.size == 0:
        return None, False
    n = sum(h.n for h in refs)
    cands = []
    for e in edges:
        a = sum(h.over(e) for h in refs)
        if 0 < a < n:
            cands.append((abs(math.log((a / n) / target)), a / len(refs) >= MIN_OVER, float(e)))
    if not cands:
        return None, False
    enough = [c for c in cands if c[1]]
    pick = min(enough or cands)
    return pick[2], bool(enough)
