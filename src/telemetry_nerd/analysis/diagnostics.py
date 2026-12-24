"""One-call series diagnostics: periodicity, stability, SPC, shape -> verdict (bead lkn.1).

Pure: takes one series (ts on a step grid, gaps allowed) and a baseline mask. Composition only;
the statistics live in spectrum / autocorr / stability / spc.
Design: docs/superpowers/specs/2026-10-02-series-diagnostics-design.md.
"""

from __future__ import annotations

import math
from dataclasses import dataclass, field
from itertools import pairwise

import numpy as np

from telemetry_nerd.analysis.autocorr import (
    dispersion,
    n_eff,
    positions,
    tau_int,
    widest,
    window_dispersion,
)
from telemetry_nerd.analysis.excursion import Excursion, excursion
from telemetry_nerd.analysis.sources import COMMON, SPECIAL, UNDETERMINED, cautious_label, item
from telemetry_nerd.analysis.spc import DECIDING, ControlChart, control_chart
from telemetry_nerd.analysis.spectrum import MIN_POINTS, WINDOW_ARTIFACT, Peak, Spectrum
from telemetry_nerd.analysis.stability import ALPHA as SPC_ALPHA
from telemetry_nerd.analysis.stability import (
    KPSS,
    MIN_SEGMENT,
    Harmonics,
    Period,
    Shape,
    Shift,
    Trend,
    VarianceRatio,
    changepoints,
    confirm_periods,
    exact_steps,
    fit_harmonics,
    kpss,
    shape,
    trend,
    variance_ratio,
)
from telemetry_nerd.analysis.stats import (
    binom_tail,
    chi2_isf,
    poisson_interval,
    robust_sigma,
    z_of,
)

MATERIAL = 0.25  # below this (in sigma) a significant shift / change is only noted as minor
SMALL = 1.0  # below this it is called small
MIN_N_EFF = 10
#: fewest points diagnose judges: one changepoint test (two segments of MIN_SEGMENT). Periods
#: need the spectrum's MIN_POINTS; a shorter series is judged without a period search (e.g.
#: 30 min at 1 m = 31 points, or a counter series born mid-range read as 0 before birth, 7thi)
MIN_DIAGNOSE_POINTS = 2 * MIN_SEGMENT
MAX_PERIODS = 3
VARIANCE_MATERIAL = 1.5
SIGNAL_P = SPC_ALPHA / len(DECIDING)  # a detector's count is significant below this (in_control)
VERDICTS = (
    "insufficient_data", "level_shifted", "transient", "drifting", "periodic", "undetermined",
    "noisy", "stable",
)  # fmt: skip
#: a dispersion estimated from counts clean of the judged steps (the series' own earlier
#: history, the operating profile: mfox, n5i0) is used at its one-sided upper bound at this
#: confidence: a point estimate from a few clusters is too often low (false alarms 1.5-3.5%
#: at 0.01 under clustered nulls; the bound keeps them under 1%)
DISPERSION_CONFIDENCE = 0.95
#: t9he, emxw/gfs3: with no clean spread (the history, the range's baseline and the profile
#: each hold under ~1 cluster or 2 windows of events), the departure's clustered model applies
#: only on a baseline (history + the range's, or the range's alone) of at least this many steps:
#: the judged steps' own D under-states an error episode as long as the judged window (it fills
#: the window evenly), and only a long baseline shows such an episode is rare. Shorter: insufficient
#: data (principle 19). Measured under stationary episode nulls (judged D, 13 / 9 and 16 / 16,
#: 5-10k trials): false alarms up to 1.65% at 60-240 history steps, <= 0.74% from 360
HISTORY_THIN_STEPS = 360


@dataclass
class Diagnosis:
    verdict: str
    also: list[str]
    reasons: list[str]
    n: int
    tau: float
    n_eff: float
    peaks: list[Peak] = field(default_factory=list)  # confirmed periods (spectrum peaks)
    periods: list[Period] = field(default_factory=list)  # their red-noise test
    candidates: list[Peak] = field(default_factory=list)  # white-noise significant
    harmonics: Harmonics | None = None
    trend: Trend | None = None
    shifts: list[Shift] = field(default_factory=list)
    sigma_within: float = math.nan
    kpss: KPSS | None = None
    variance: VarianceRatio | None = None
    shape: Shape | None = None
    chart: ControlChart | None = None
    #: which structure explains the series best: none | trend | step | excursion (a run of
    #: judged points away from the baseline, the centre elsewhere: 7f15)
    model: str = "none"
    caveats: list[str] = field(default_factory=list)
    #: labelled findings (spec §5.4): {source, finding}; measurement-system items are added
    #: from the caveats by the op
    variation: list[dict] = field(default_factory=list)
    #: events after an all-zero or mostly-zero baseline (event counts only, rfv)
    departure: Departure | None = None
    #: judged points against the baseline when no control chart judges them or n_eff < 10
    excursion: Excursion | None = None
    #: level shifts significant only under the changepoint test's point model, not the cautious
    #: one the label rests on (principle 16): context, never a label or the step model
    shifts_undetermined: list[Shift] = field(default_factory=list)

    @property
    def shifted_from(self) -> int | None:
        """Index of the first material level shift (the step model): signals after it belong to
        that special cause."""
        if self.model != "step" or "level_shifted" not in (self.verdict, *self.also):
            return None
        material = [s.index for s in self.shifts if abs(s.delta) >= MATERIAL * self.sigma_within]
        return min(material) if material else None


def _bic(sse: float, n: int, k: int) -> float:
    return n * math.log(max(sse, 1e-300) / n) + k * math.log(n)


def candidate_peaks(sp: Spectrum | None) -> list[Peak]:
    """Peaks significant against white noise and not sampling artefacts, strongest first."""
    if sp is None:
        return []
    good = [p for p in sp.peaks if p.white_significant and p.window <= WINDOW_ARTIFACT]
    return sorted(good, key=lambda p: -p.power)


@dataclass(frozen=True)
class Structure:
    model: str  # none | trend | step
    trend: Trend
    shifts: list[Shift]
    fitted: np.ndarray
    resid: np.ndarray
    undetermined: list[Shift]  # significant under the point model only (changepoints)


def structure(pos, ts_ms, t_s, y, span_ms) -> Structure:
    """Best of constant / linear trend / significant level shifts, by BIC. The step model takes
    the shifts that hold under the changepoint test's cautious model; those only its point model
    sees are kept as undetermined when material against the chosen model's residual sigma
    (none within MIN_SEGMENT of a labelled one).

    Exactly constant segments (exact_steps, eh0f) take the step model outright when the
    changepoint test does not find their boundaries (it has no within-segment variation to
    scale by): their shifts are exact, no noise model; nothing is undetermined. When it does
    (a flicker gives it a variance), its tested shifts stand."""
    n = y.size
    tr = trend(pos, ts_ms, y, span_ms)
    shifts = changepoints(pos, ts_ms, y)
    ex = exact_steps(ts_ms, y)
    if ex is not None and [s.index for s in shifts] != [s.index for s in ex.shifts]:
        return Structure("step", tr, ex.shifts, ex.fitted, y - ex.fitted, [])
    fits = {"none": np.full(n, y.mean())}
    t = t_s - t_s.mean()
    fits["trend"] = y.mean() + (t @ (y - y.mean())) / (t @ t) * t
    if shifts:
        bounds = [0, *[s.index for s in shifts], n]
        fits["step"] = np.concatenate([np.full(b - a, y[a:b].mean()) for a, b in pairwise(bounds)])  # fmt: skip
    k = {"none": 1, "trend": 2, "step": 2 * len(shifts) + 1}
    bics = {m: _bic(float(np.sum((y - f) ** 2)), n, k[m]) for m, f in fits.items()}
    model = min(bics, key=bics.__getitem__)
    resid = y - fits[model]
    sw = robust_sigma(resid) or float(np.std(resid))
    undetermined = [
        u
        for u in changepoints(pos, ts_ms, y, cautious=False)
        if abs(u.delta) >= MATERIAL * sw
        and all(abs(u.index - s.index) >= MIN_SEGMENT for s in shifts)
    ]
    return Structure(model, tr, shifts, fits[model], resid, undetermined)


def _chart(ts_ms, y, step_ms, pos, t_s, baseline, harm, reference, profile) -> ControlChart:
    seasonal, cycle = profile if profile is not None else (None, None)
    if reference is None:
        return control_chart(pos, t_s, y, baseline, harm, seasonal, cycle)
    rts, ry = np.asarray(reference[0], np.int64), np.asarray(reference[1], float)
    k = rts.size
    if k == 0:
        return _no_reference(y)
    ts_all = np.r_[rts, ts_ms]
    if np.any(np.diff(ts_all) <= 0):
        raise ValueError("the reference baseline must lie before the series")
    base = np.r_[np.ones(k, bool), np.zeros(y.size, bool)]
    chart = control_chart(
        positions(ts_all, step_ms), (ts_all - ts_all[0]) / 1000.0, np.r_[ry, y], base, harm,
        seasonal, cycle,
    )  # fmt: skip
    return chart.tail(k)


def detector_source(chart: ControlChart, name: str) -> str | None:
    """Source of a detector's signals (spec §5.4). A deciding detector (independent points,
    Poisson-tested) is special cause when its count is significant, else its signals are the
    false alarms common cause produces. The other rules (overlapping windows, no calibrated
    test) follow the chart: common cause in control; out of control they cannot be told apart
    from the special cause on their own (undetermined)."""
    det = chart.outside if name == "outside_limits" else chart.detectors.get(name)
    if det is None or det.count == 0 or chart.in_control is None:
        return None
    if name in DECIDING and det.p is not None:
        return SPECIAL if det.p < SIGNAL_P else COMMON
    return COMMON if chart.in_control else UNDETERMINED


def violation_sources(chart: ControlChart, shifted_from: int | None = None) -> dict[int, str]:
    """Sample index -> source of its SPC signals: special cause when one of its rules is a
    significant deciding detector, or when it lies after a material level shift on an
    out-of-control chart (the shift is the assignable cause); else the weakest label among its
    rules."""
    srcs = {n: detector_source(chart, n) for n in ("outside_limits", *chart.detectors)}
    after = shifted_from if chart.in_control is False else None
    out = {}
    for i, rules in chart.violations().items():
        got = {srcs.get(r) for r in rules}
        if SPECIAL in got or (after is not None and i >= after):
            out[i] = SPECIAL
        else:
            out[i] = UNDETERMINED if UNDETERMINED in got else COMMON
    return out


def _chart_variation(chart: ControlChart, shifted_from: int | None) -> list[dict]:
    if chart.mode == "insufficient_data":
        return []
    out = [item(COMMON, "control limits (baseline centre +- 3 sigma): the common-cause envelope; "
                "points inside it are not to be chased")]  # fmt: skip
    vs = list(violation_sources(chart, shifted_from).values())
    why = {
        COMMON: "no more than the false alarms common cause produces (chart in control)",
        SPECIAL: "beyond what common cause explains (a significant detector, or after the level "
        "shift): investigate",
        UNDETERMINED: "run rules on an out-of-control chart without a significant detector of "
        "their own",
    }
    for src in (SPECIAL, UNDETERMINED, COMMON):
        if k := vs.count(src):
            out.append(item(src, f"{k} point(s) with SPC signals: {why[src]}", points=k))
    return out


def _no_reference(y) -> ControlChart:
    return ControlChart(
        "insufficient_data", "no data in the reference baseline", np.zeros(y.size, bool),
        np.ones(y.size, bool), np.full(y.size, np.nan), math.nan,
    )  # fmt: skip


@dataclass(frozen=True)
class Spread:
    """A dispersion D estimated from event counts clean of the judged steps (mfox, n5i0): the
    series' own earlier history at the same step, or the operating profile's history of the
    expression (the judged hours excluded). D is the larger of the long-run variance-to-mean
    ratio (`dispersion`) and the variance-to-mean ratio of sums over windows as long as the
    judged one (`window_dispersion`: an episode as long as the window is one large sum there,
    whatever the autocorrelation estimate sees), and is used at its one-sided
    DISPERSION_CONFIDENCE upper bound, D x k / chi2_(1-c)(k) on k = events / D independent
    clusters (at most the windows - 1; floored), chi2_(1-c) its lower 1 - c quantile: the
    estimate's own sampling error."""

    upper: float  # the D the cautious model uses
    estimate: float  # point estimate (>= 1)
    clusters: float  # independent clusters it rests on
    n: int  # steps it was estimated on (the profile's own steps for the profile)
    events: int
    window: int  # steps per window of the window-scale ratio


def spread(pos: np.ndarray, events: np.ndarray, window: int) -> Spread | None:
    """The clean dispersion of `events` per step at `pos` (see `Spread`); None when they hold
    fewer than one independent cluster or two complete windows: too few to estimate a spread."""
    x = np.asarray(events, float)
    total = float(x.sum()) if x.size else 0.0
    w = window_dispersion(pos, x, max(1, window))
    if total <= 0 or w is None:
        return None
    est = max(1.0, dispersion(pos, x) or 1.0, w[0])
    k = math.floor(min(total / est, w[1] - 1))
    if k < 1:
        return None
    if k <= 100:  # the chi2 lower 1 - c quantile: exact, else Wilson-Hilferty (within 0.1%)
        q = chi2_isf(DISPERSION_CONFIDENCE, k)
    else:
        q = k * (1 - 2 / (9 * k) + z_of(1 - DISPERSION_CONFIDENCE) * math.sqrt(2 / (9 * k))) ** 3
    upper = est * k / q
    return Spread(upper, est, total / est, int(x.size), round(total), max(1, window))


@dataclass(frozen=True)
class HistoryCheck:
    """Self-check (hczp, like `_baseline_calm`): is the series' earlier history a fair longer
    baseline? A failed one: the event rate of the last `recent_steps` of (history + the range's
    baseline) differs from that of the `earlier_steps` before them (a regime change just before
    the range, or a history whose rate is not the range baseline's), two-sided under the
    clustered model, Bonferroni over the splits tried (`history_check`). The history then neither joins the baseline nor gives a
    spread: joined, a quieter history makes the range look like a rise, a busier one hides it."""

    history_steps: int  # the history's own steps, and its start
    history_start_ms: int
    history_events: int
    recent_steps: int  # the split that failed: the last steps (the range's baseline included)
    recent_events: int
    earlier_steps: int
    earlier_events: int
    dispersion: float
    p: float  # Bonferroni-adjusted, two-sided

    def describe(self) -> str:
        what = (
            "the range's own baseline"
            if self.earlier_steps == self.history_steps
            else f"the last {self.recent_steps} baseline steps (the range's own included)"
        )
        r_rate = self.recent_events / self.recent_steps
        e_rate = self.earlier_events / self.earlier_steps
        return (
            f"{what} saw {self.recent_events} events in {self.recent_steps} steps, the "
            f"{self.earlier_steps} steps before them {self.earlier_events}: a "
            f"{'higher' if r_rate > e_rate else 'lower'} rate (p={self.p:.2g} allowing "
            f"clusters, D={self.dispersion:.3g}; a regime change before the range, or a history "
            "not comparable with it)"
        )


def history_check(
    pos: np.ndarray, x: np.ndarray, n_range: int, window: int, alpha: float = SPC_ALPHA
) -> tuple[int, int, int, int, float, float] | None:
    """The failed split of `HistoryCheck`, or None when the joined baseline (events `x` per
    step at `pos`: the history, then the range's `n_range` baseline steps) reads as one rate.
    Splits: the range's baseline against the history, and the last 1/8, 1/4, 1/2 of the joined
    steps against the rest (each part >= MIN_SEGMENT steps), each the conditional comparison
    of two rates on clusters (`binom_tail`, both directions), D the point estimate of the
    earlier part's own spread (`spread`; the joined baseline's when the earlier part has too
    few events), at least the joined baseline's window-scale ratio; p x 2 x splits < `alpha`
    fails. None too when the joined baseline holds under one cluster (at its window-scale
    ratio) or two windows. Returns (recent steps, recent events, earlier steps, earlier events,
    D, adjusted p).

    Measured (hczp, 720 history + 13 baseline steps, a departure test running): fails 0.2-1.5%
    of fair histories (4k trials; five iid Poisson / negative-binomial, four stationary episode
    nulls); against a rate x15 / x8 (Poisson 0.02 -> 0.3, 0.05 -> 0.4; 2k trials) from 30 steps
    before the range 72% / 68%, from 120 or more ~100%, from the range's own start 37% (13
    baseline steps hold ~4 events: little to go on)."""
    x = np.asarray(x, float)
    pos = np.asarray(pos, np.int64)
    n = int(x.size)
    total = float(x.sum())
    if total <= 0:
        return None
    splits = sorted(
        {L for L in (n_range, n // 8, n // 4, n // 2) if L >= MIN_SEGMENT and n - L >= MIN_SEGMENT}
    )
    wj = window_dispersion(pos, x, max(1, window))
    if wj is None or total < max(1.0, wj[0]):  # under one cluster: nothing to compare
        return None
    w_joined = max(1.0, wj[0])
    sp = spread(pos, x, window)
    d_joined = sp.estimate if sp is not None else w_joined
    worst = None
    for L in splits:
        r = float(x[n - L :].sum())
        e = total - r
        s = L / n
        # D: the earlier part's own spread (a change in the recent part inflates the joined
        # one's long-run D: a step is a long autocorrelation), the joined one's when it has too
        # few events; at least the joined window-scale ratio (an episode in the recent part is
        # a cluster as large as the earlier part's, not as small as the earlier part says)
        se = spread(pos[: n - L], x[: n - L], window)
        d = max(se.estimate if se is not None else d_joined, w_joined)
        hi = binom_tail(r / d, e / d, s)  # recent busier
        lo = binom_tail(e / d, r / d, 1 - s)  # recent quieter
        p = min(1.0, 2 * min(hi, lo) * len(splits))
        if worst is None or p < worst[-1]:
            worst = (L, round(r), n - L, round(e), d, p)
    return worst if worst is not None and worst[-1] < alpha else None


INSUFFICIENT = "insufficient_data"


@dataclass(frozen=True)
class Condition:
    """An applicability condition a model checked before it ran (principle 19)."""

    name: str
    required: str
    observed: str
    met: bool


@dataclass(frozen=True)
class Departure:
    """A rise in the event rate after a baseline that saw none or almost none (an event-count
    series, e.g. an error counter born on its first event and read as 0 before it, or sporadic
    errors, rfv): over half the baseline steps hold 0 events, so its MAD sigma is 0 and the SPC
    chart has no common-cause envelope to judge against (nor the excursion test a scale), and a
    burst shorter than two changepoint segments escapes the changepoint tests. Two models, both
    reported (principle 16: results are model outputs):

    - Poisson (independent events, one rate across baseline and judged steps): given the
      N = A + B events seen (A judged, B baseline), the number judged is Bin(N, s), s the judged
      share of the exposure (n_j / n, n = n_b + n_j steps; the traffic share for a ratio's
      numerator): p = P(Bin(N, s) >= A), the exact conditional comparison of two Poisson rates
      (one-sided: a rise). With B = 0 it is s^A. Exact under its assumption, optimistic when
      events cluster (retries of one request, one fault failing many calls, bursty traffic).
    - clustered (the cautious model): events arrive in independent clusters; the long-run
      variance-to-mean ratio D of the counts (quasi-Poisson phi x integrated autocorrelation
      time) is the clusters' size factor, so ~A / D judged clusters (at least one) and B / D
      baseline ones carry the test: p = P(Bin(A/D + B/D, s) >= A/D), extended to fractional
      clusters by the incomplete beta (s^(A/D) when B = 0). D is the largest of 1 (Poisson),
      the baseline's own D (when it saw events), a clean spread (`Spread`, mfox/n5i0: the
      series' own earlier history, the range's own baseline, the operating profile's) and the
      live sibling's D (the traffic the events are a thinning of: thinning passes on at most its
      burstiness). With no clean spread, on a baseline long enough to apply (below), the judged
      steps' own D stands in for it (they include the departure's own rise and fall, so this
      over-states clustering under no change: a conservative bound). The sibling alone is no
      bound: errors can cluster beyond their traffic (retries), so it only raises D.

    History (the series' earlier counts at the same step, before the range) also lengthens the
    baseline: its steps and events join the baseline's in both models (one rate across them).
    A counter child born on its first event (born_counters) is absent before it: where its live
    sibling reports, that absence is 0 events, in the history as in the range; a series born in
    the range is then a history of zeros (1qnq), never a missing one.

    Applicability (principle 19, emxw/gfs3), checked only when the Poisson model sees a rise (the
    clustered p only grows with D, so a rise Poisson does not see is common cause under any
    spread); a failed condition makes the result insufficient data (p_clustered nan, the
    condition, what it requires and what was observed in `conditions`), never a weaker fallback:

    - history_absent_as_zero (listed, not a gate: the history's zeros are only ever read where
      it holds): where the series is absent from its history, its live sibling reports there.
    - history_one_rate: a fetched history passes its self-check (`HistoryCheck`, hczp). Failed,
      the rate moved before the range: neither the history nor the profile's spread is used.
    - spread_or_long_baseline: a clean spread (history, the range's own baseline, the profile),
      or a baseline of >= HISTORY_THIN_STEPS steps (then the judged steps' own D, its length
      showing an episode as long as the judged window is rare).
    - departs_from_range_baseline (history joined, the clustered p < ALPHA): the clustered test
      at the same D against the range's own baseline alone is significant too, and, D the
      judged steps' own (no clean spread: e.g. an all-zero history), the range's baseline holds
      >= HISTORY_THIN_STEPS steps: that comparison is the range-alone test, which the judged D
      decides only on a long baseline (1qnq: errors in episodes that began at the range's start
      after a history of zeros, a counter born there, read 1-1.8% special without it). The self-check's
      shortest split is the range's baseline, a few events: a rate that rose at the range's start
      passes it, and the quieter history then makes the unchanged range a departure (8-14% false
      alarms at x8-x15, 4% at x2). Against the range's own baseline such a change is no rise.

    The label holds only under the cautious model: special cause when its p < ALPHA,
    undetermined when only the Poisson p is (shown as context), else common cause. Its
    assumption: clusters shorter than the judged window (an error episode as long as the
    window cannot be told from a change by this series alone; a longer baseline can: history
    that saw episodes like it gives their spread, a long one that saw none their rarity)."""

    index: int  # first judged sample with events (descriptive: the test has no split search)
    ts_ms: int
    n_baseline: int
    n_judged: int
    events: int  # judged events, whole (floor: conservative)
    mean: float  # judged mean, the series' units
    interval: tuple[float, float]  # exact Poisson (Garwood) 1 - ALPHA, the series' units
    baseline_events: int  # baseline events, whole (ceil: conservative); 0 = all-zero baseline
    baseline_mean: float  # the series' units
    p: float  # Poisson model (independent events)
    p_clustered: float  # cautious model (clustered events, dispersion D)
    dispersion: float  # D used: max(1, baseline, history | profile (else judged), sibling)
    dispersion_source: str  # poisson_floor | baseline | history | profile | judged | sibling
    dispersion_judged: float
    dispersion_sibling: float | None
    clusters: float  # effective independent judged clusters, A / D (>= 1)
    dispersion_baseline: float | None = None  # None when the baseline saw no events
    #: of n_baseline / baseline_events: the steps and events of the series' earlier history
    n_history: int = 0
    history_events: int = 0
    history_start_ms: int | None = None
    spread_history: Spread | None = None  # clean spreads (None: too few clusters, or none)
    spread_profile: Spread | None = None
    #: the history's failed self-check (hczp): it was not used (n_history 0)
    history_check: HistoryCheck | None = None
    #: the applicability conditions checked (principle 19, emxw/gfs3), in order; a failed one
    #: makes the result insufficient data (p_clustered nan). None are needed when the Poisson
    #: model (D = 1) sees no rise: the clustered p only grows with D
    conditions: tuple[Condition, ...] = ()
    #: the clustered p against the range's own baseline alone, at the same D (history joined)
    p_range: float | None = None
    #: the clean spread of the range's own baseline (no history joined)
    spread_baseline: Spread | None = None
    #: of n_history: steps a counter born on its first event read as 0 events, its live sibling
    #: reporting there (born_counters; all of them when the series was born in the range, 1qnq)
    history_zero_steps: int = 0
    #: the per-step counts the count chart draws (i9wz; `count_chart`): events per plotted
    #: sample (value x events_scale), the judged samples' indices, each judged step's share s_k
    #: of the exposure of (baseline + that step), and per plotted sample the events the
    #: baseline rate expects in that step
    step_events: np.ndarray | None = field(default=None, compare=False, repr=False)
    judged_index: np.ndarray | None = field(default=None, compare=False, repr=False)
    step_share: np.ndarray | None = field(default=None, compare=False, repr=False)
    expected: np.ndarray | None = field(default=None, compare=False, repr=False)

    @property
    def zero_baseline(self) -> bool:
        return self.baseline_events == 0

    @property
    def failed(self) -> Condition | None:
        """The first applicability condition that failed (the result is insufficient data)."""
        return next((c for c in self.conditions if not c.met), None)

    @property
    def status(self) -> str:
        """insufficient_data when a condition failed, else the variation source."""
        return INSUFFICIENT if self.failed is not None else self.source

    @property
    def source(self) -> str:
        """The variation source: undetermined when insufficient (the model did not apply)."""
        if self.failed is not None:
            return UNDETERMINED
        return cautious_label(self.p_clustered < SPC_ALPHA, self.p < SPC_ALPHA)

    @property
    def significant(self) -> bool:
        """Significant under the cautious model (what a label may rest on)."""
        return self.status == SPECIAL

    def describe(self, fmt=lambda v: f"{v:.3g}") -> str:
        """The two model results, each with its model named (never as a fact); a failed
        applicability condition instead of the clustered result."""
        src = {
            "poisson_floor": "no source shows more than Poisson",
            "baseline": "the baseline's own counts",
            "baseline_spread": "the range's own baseline",
            "history": "the series' own earlier history",
            "profile": "the operating profile's history",
            "judged": "the judged steps' own counts, departure included: a conservative bound",
            "sibling": "the live sibling's traffic",
        }[self.dispersion_source]
        if (sp := self.clean_spread) is not None:
            src += (
                f", its {DISPERSION_CONFIDENCE:.0%} upper bound (estimate {fmt(sp.estimate)} on "
                f"~{sp.clusters:.3g} clusters)"
            )
        hist = (
            f"; the baseline includes {self.n_history} earlier steps of the series' history "
            f"({self.history_events} events"
            + (
                f"; {self.history_zero_steps} of them read as 0: the series absent, its live "
                "sibling reporting"
                if self.history_zero_steps
                else ""
            )
            + ")"
            if self.n_history
            else ""
        )
        if (hc := self.history_check) is not None:
            hist += (
                f"; the series' {hc.history_steps} earlier steps of history were not used: "
                + hc.describe()
            )
        if (c := self.failed) is not None:
            return (
                f"under a Poisson model (independent events) p={self.p:.2g}; the clustered model "
                f"does not apply (insufficient data, {c.name}): requires {c.required}; observed "
                f"{c.observed}{hist}"
            )
        rng = (
            f"; against the range's own baseline alone p={self.p_range:.2g}"
            if self.p_range is not None
            else ""
        )
        return (
            f"under a Poisson model (independent events) p={self.p:.2g}; allowing clustered "
            f"events (dispersion D={fmt(self.dispersion)} from {src}; ~{self.clusters:.3g} "
            f"independent clusters) p={self.p_clustered:.2g}{rng}{hist}"
        )

    @property
    def clean_spread(self) -> Spread | None:
        """The clean spread D came from, if it did."""
        return {
            "history": self.spread_history, "profile": self.spread_profile,
            "baseline_spread": self.spread_baseline,
        }.get(self.dispersion_source)  # fmt: skip

    @property
    def needs_longer_baseline(self) -> bool:
        """Insufficient data, or undetermined on the judged steps' own dispersion (no clean
        spread): a longer baseline (earlier start, or history) could decide it (n5i0, emxw)."""
        return self.status == INSUFFICIENT or (
            self.status == UNDETERMINED and self.dispersion_source == "judged"
        )


DEPARTURE_METHOD = (
    "events after an all-zero or mostly-zero baseline (over half its steps 0: MAD sigma 0, no "
    "control limits), two models: (a) Poisson (independent events), the exact conditional test "
    "of one rate across baseline and judged steps: given N = A + B events (A judged, B "
    "baseline), p = P(Bin(N, s) >= A), s = n_judged / n (the judged share of the traffic for a "
    "ratio's numerator); (n_judged / n)^A when B = 0; one-sided (a rise); "
    "(b) clustered events (cautious): the same on A / D judged and B / D baseline clusters "
    "(incomplete beta for fractional clusters), D the long-run variance-to-mean ratio "
    "(quasi-Poisson phi x autocorrelation time) = max(1, the baseline's own D, a clean spread "
    "(the series' own earlier history at the same step, the operating profile's history with "
    "the judged hours excluded: the larger of the long-run D and the variance-to-mean of sums "
    "over windows as long as the judged one, at its one-sided 95% upper bound on events / D "
    "clusters) or, with none, the judged steps' own D (includes the departure: conservative), "
    "the live sibling's D (traffic)), A / D >= 1 cluster; the history's steps and events also "
    "join the baseline's (a counter born on its first event reads as 0 events where it is absent "
    "and its live sibling reports, in the history too: a series born in the range has a history "
    "of zeros); assumes clusters shorter than the judged window. Applicability "
    "(principle 19), checked when (a) sees a rise, a failed one gives insufficient data: the "
    "history reads as one rate with the range's baseline (two-sided comparisons on clusters of "
    "the range's baseline and the last 1/8, 1/4, 1/2 of the joined steps with the rest, "
    "Bonferroni, p >= 0.01); a clean spread or >= 360 baseline steps; with history, (b) also "
    "significant against the range's own baseline alone at the same D (a rate rise at the "
    "range's start), on >= 360 range baseline steps when D is the judged steps' own. The "
    "source label rests on (b): special cause when p_clustered < 0.01, "
    "undetermined when only (a) is; judged mean with its exact Poisson (Garwood) 99% interval"
)


def departure_from_zero(
    ts_ms: np.ndarray,
    y: np.ndarray,
    baseline: np.ndarray,
    events_scale: float,
    reference: np.ndarray | None = None,
    sibling: tuple[np.ndarray, np.ndarray] | None = None,
    step_ms: int | None = None,
    exposure: np.ndarray | None = None,
    reference_ts: np.ndarray | None = None,
    history: tuple[np.ndarray, np.ndarray] | None = None,
    profile_counts: tuple[np.ndarray, np.ndarray, int] | None = None,
    history_zero_steps: int = 0,
) -> Departure | None:
    """`events_scale`: events per step = value x events_scale. `baseline`: bool per sample;
    `reference`: values of a separately fetched baseline (then every sample is judged).
    `sibling` (ts_ms, y): the live sibling's counts (same instrument, another outcome; the
    series' units). `exposure`: per sample, the traffic the events are a share of (a ratio's
    denominator, wr6j): the judged share of it replaces n_judged / n (one error probability per
    call across baseline and judged steps; ignored with a reference). `reference_ts`: the
    reference's timestamps (its dispersion's autocorrelation; None: taken as contiguous).
    `history` (ts_ms, y): the series' own earlier values at the same step, before the range
    (the series' units; ignored with a reference or an exposure): it joins the baseline and
    gives a clean spread. `history_zero_steps`: how many of the history's steps are a counter
    born on its first event read as 0 events where its live sibling reports (born_counters: the
    whole history when the series was born in the range, 1qnq); the result names that reading
    as the condition `history_absent_as_zero`. `profile_counts` (ts_ms, events, step_ms): the operating profile's
    events per profile step, the judged hours excluded: a clean spread. None unless the
    baseline holds >= MIN_SEGMENT points, median and MAD 0 (all or mostly zero: no control
    limits; a baseline with a common-cause spread is the chart's and the excursion test's),
    and the judged steps an event."""
    y = np.asarray(y, float)
    ts_ms = np.asarray(ts_ms, np.int64)
    step = step_ms or (int(np.min(np.diff(ts_ms))) if ts_ms.size > 1 else 1)
    if reference is not None:
        base, judged, idx = np.asarray(reference, float), y, np.arange(y.size)
        bpos = (
            positions(np.asarray(reference_ts, np.int64), step)
            if reference_ts is not None and np.asarray(reference_ts).size == base.size
            else np.arange(base.size)
        )
    else:
        base, judged, idx = y[baseline], y[~baseline], np.flatnonzero(~baseline)
        bpos = positions(ts_ms[baseline], step) if base.size else np.zeros(0, np.int64)
    if base.size < MIN_SEGMENT or judged.size == 0 or events_scale <= 0:
        return None
    if np.any(base < 0) or float(np.median(base)) != 0 or robust_sigma(base) != 0:
        return None
    events = math.floor(float(judged.sum()) * events_scale + 1e-9)
    if events < 1:
        return None
    nj = int(judged.size)
    jts = ts_ms[idx]
    judged_steps = int(positions(jts, step)[-1]) + 1  # the judged window, gaps included
    n_hist, h_events, h_start, h_check, h_zero = 0, 0, None, None, 0
    r_base = base  # the range's own baseline
    if history is not None and reference is None and exposure is None:
        hts, hy = np.asarray(history[0], np.int64), np.asarray(history[1], float)
        ok = np.isfinite(hy) & (hy >= 0) & (hts < ts_ms[0])
        hts, hy = hts[ok], hy[ok]
        if hts.size >= MIN_SEGMENT:
            jb, jpos = np.r_[hy, base], positions(np.r_[hts, ts_ms[baseline]], step)
            h_ev = math.ceil(float(hy.sum()) * events_scale - 1e-9)
            bad = history_check(jpos, jb * events_scale, int(base.size), judged_steps)
            h_zero = min(max(0, int(history_zero_steps)), int(hts.size))
            if bad is None:
                n_hist, h_start, h_events = int(hts.size), int(hts[0]), h_ev
                base, bpos = jb, jpos
            else:  # not comparable: neither a longer baseline nor a spread (hczp)
                h_check = HistoryCheck(int(hts.size), int(hts[0]), h_ev, *bad)
    b_events = math.ceil(float(base.sum()) * events_scale - 1e-9)
    nb = int(base.size)
    # one judged step: its events may all be one cluster
    d_judged = dispersion(positions(jts, step), judged * events_scale) if nj > 1 else None
    d_judged = float(events) if d_judged is None else d_judged
    d_sib = None
    if sibling is not None and np.asarray(sibling[0]).size > 1:
        sts = np.asarray(sibling[0], np.int64)
        d_sib = dispersion(positions(sts, step), np.asarray(sibling[1], float) * events_scale)
    d_base = dispersion(bpos, base * events_scale) if b_events > 0 else None
    sp_hist = spread(bpos, base * events_scale, judged_steps) if n_hist else None
    # the range's own baseline is clean of the judged steps too (emxw: long enough, a spread)
    sp_base = (
        spread(bpos, base * events_scale, judged_steps) if not n_hist and h_check is None else None
    )
    sp_prof = None
    if profile_counts is not None and h_check is None:  # not after a rate change (emxw)
        pts, pev, pstep = profile_counts
        if np.asarray(pts).size > 1 and pstep > 0:
            sp_prof = spread(
                positions(np.asarray(pts, np.int64), pstep), np.asarray(pev, float),
                math.ceil(judged_steps * step / pstep),
            )  # fmt: skip
    clean = {
        **({"history": sp_hist.upper} if sp_hist else {}),
        **({"baseline_spread": sp_base.upper} if sp_base else {}),
        **({"profile": sp_prof.upper} if sp_prof else {}),
    }
    share = nj / (nb + nj)
    if exposure is not None and reference is None:
        ex = np.asarray(exposure, float)
        tot = float(ex.sum())
        if tot > 0 and float(ex[~baseline].sum()) > 0:
            share = float(ex[~baseline].sum()) / tot
    p = binom_tail(events, b_events, share)
    # applicability (principle 19, emxw/gfs3): checked only where the answer depends on them. The
    # clustered p only grows with D (fewer clusters), so a rise the Poisson model (D = 1) does not
    # see is common cause under any spread: no condition is needed for it
    conds: list[Condition] = []
    if p < SPC_ALPHA and h_zero:
        h_steps = n_hist or h_check.history_steps  # type: ignore[union-attr]
        whole = h_zero == h_steps and not h_events
        conds.append(Condition(
            "history_absent_as_zero",
            "where the series is absent before the range, its live sibling (same instrument and "
            "identity labels, another outcome) reports: a counter child born on its first event "
            "(absent until then, or after expiry / a restart) had no event there",
            (f"the series is absent from all {h_steps} history steps (born in the range) and "
             "its live sibling reports at each: read as 0 events" if whole else
             f"{h_zero} of the {h_steps} history steps read as 0 events (the series absent, its "
             "live sibling reporting)"),
            True,
        ))  # fmt: skip
    if p < SPC_ALPHA:
        if h_check is not None:
            conds.append(Condition(
                "history_one_rate", f"the history's self-check passes (p >= {SPC_ALPHA:g})",
                f"p={h_check.p:.2g}: {h_check.describe()}", False,
            ))  # fmt: skip
        else:
            if n_hist:
                conds.append(Condition(
                    "history_one_rate", f"the history's self-check passes (p >= {SPC_ALPHA:g})",
                    f"one rate across {n_hist} history steps and the range's baseline", True,
                ))  # fmt: skip
            what = "history + the range's baseline" if n_hist else "the range's baseline"
            conds.append(Condition(
                "spread_or_long_baseline",
                "a clean spread (the history, the range's baseline or the operating profile "
                "holding >= 1 cluster and 2 windows as long as the judged one), or "
                f">= {HISTORY_THIN_STEPS} baseline steps",
                f"{'a spread from ' + ', '.join(clean) if clean else 'no clean spread'}; {what}: "
                f"{nb} steps, {b_events} events",
                bool(clean) or nb >= HISTORY_THIN_STEPS,
            ))  # fmt: skip
    applies = all(c.met for c in conds)
    # no clean spread on a long baseline (or no rise even at D = 1): the judged steps' own D, a
    # conservative bound, the baseline's length showing an episode as long as the judged window
    # is rare
    src, d = widest({
        "poisson_floor": 1.0, **({"baseline": d_base} if d_base else {}),
        **(clean or {"judged": d_judged}), **({"sibling": d_sib} if d_sib else {}),
    })  # fmt: skip
    clusters = max(1.0, events / d)
    p_c = binom_tail(clusters, b_events / d, share) if applies else math.nan
    if not applies:
        clusters = math.nan  # no clustered result: D is context only
    p_range = None
    if applies and n_hist and p_c < SPC_ALPHA:
        # the check's shortest split is the range's own baseline: a rate that rose at the range's
        # start shows there in a few events at most (emxw), so the departure must also stand
        # against the range's own baseline, at the same D
        r_ev = math.ceil(float(r_base.sum()) * events_scale - 1e-9)
        nr = int(r_base.size)
        p_range = binom_tail(clusters, r_ev / d, nj / (nr + nj))
        # that comparison is the range-alone test at this D: with no clean spread (the judged
        # steps' own D) it applies only on a long range baseline, like spread_or_long_baseline
        # (1qnq: an error process born at the range's start, in episodes as long as the judged
        # window, else reads 1-1.8% special after an all-zero history)
        long_range = bool(clean) or nr >= HISTORY_THIN_STEPS
        conds.append(Condition(
            "departs_from_range_baseline",
            f"the departure also holds against the range's own {nr} baseline steps alone, at "
            f"the same D (p_clustered < {SPC_ALPHA:g}): the self-check cannot show a rate change "
            "at the range's start in so few steps; with no clean spread (D the judged steps' "
            f"own) only on >= {HISTORY_THIN_STEPS} range baseline steps",
            f"p_clustered={p_range:.2g} against {r_ev} events in {nr} steps"
            + ("" if long_range else (
                f"; D is the judged steps' own (no clean spread) and {nr} < "
                f"{HISTORY_THIN_STEPS} steps: an episode as long as the judged window that began "
                "at the range's start cannot be ruled out"
            )),
            p_range < SPC_ALPHA and long_range,
        ))  # fmt: skip
    lo, hi = poisson_interval(events, SPC_ALPHA)
    unit = nj * events_scale
    first = int(idx[int(np.flatnonzero(judged > 0)[0])])
    # per step (the count chart, i9wz): one judged step against the whole baseline
    b_sum = float(base.sum()) * events_scale
    step_share = np.full(nj, 1.0 / (nb + 1))
    expected = np.full(y.size, b_sum / nb)
    if exposure is not None and reference is None:
        ex = np.asarray(exposure, float)
        ex_b = float(ex[baseline].sum())
        if math.isfinite(ex_b) and ex_b > 0:
            ex_j = ex[idx]
            ok = np.isfinite(ex_j) & (ex_j > 0)
            step_share[ok] = ex_j[ok] / (ex_b + ex_j[ok])
            fin = np.isfinite(ex) & (ex >= 0)
            expected[fin] = b_sum / ex_b * ex[fin]
    return Departure(
        first, int(ts_ms[first]), nb, nj, events, float(judged.mean()), (lo / unit, hi / unit),
        b_events, float(base.mean()), p, p_c, d, src, d_judged, d_sib, clusters, d_base,
        n_hist, h_events, h_start, sp_hist, sp_prof, h_check, tuple(conds), p_range, sp_base,
        h_zero, y * events_scale, idx, step_share, expected,
    )  # fmt: skip


def _two_model_reason(source: str, reasons: list[str], var: list[dict], why: dict) -> None:
    """The reason and variation item of a test judged under two models: its source (the
    cautious model's label, or insufficient_data: an undetermined item) picks the text."""
    reasons.append(why[source])
    var.append(item(UNDETERMINED if source == INSUFFICIENT else source, why[source]))


def _baseline_calm(b_ts: np.ndarray, b_pos: np.ndarray, b_y: np.ndarray) -> Excursion | None:
    """Self-check (bead k9sn): is the baseline itself calm? The control limits trust it as the
    common-cause reference, but either end can hold the tail of an earlier, different episode
    (e.g. the previous scenario's last points still elevated). Split the baseline at its
    midpoint both ways (first half as the reference / second half judged, and back) and scan
    each for an excursion (same test as the judged window, bead 7f15: median/MAD, Bonferroni
    over every run), so contamination at either end is caught regardless of which half it falls
    in. None when there are too few baseline points to test (< 2 x MIN_SEGMENT) or neither split
    finds one."""
    n = b_y.size
    if n < 2 * MIN_SEGMENT:
        return None
    mid = n // 2
    for ref_first in (True, False):
        sub = np.zeros(n, bool)
        sub[:mid] = ref_first
        sub[mid:] = not ref_first
        exc = excursion(b_ts, b_pos, b_y, sub)
        if exc is not None and exc.status != COMMON:
            return exc
    return None


def diagnose(
    ts_ms: np.ndarray,
    y: np.ndarray,
    step_ms: int,
    baseline: np.ndarray,
    sp: Spectrum | None,
    fmt=lambda v: f"{v:.3g}",
    fmt_ts=str,
    reference: tuple[np.ndarray, np.ndarray] | None = None,
    profile: tuple[np.ndarray, float] | None = None,
    events_scale: float | None = None,
    sibling: tuple[np.ndarray, np.ndarray] | None = None,
    counts: np.ndarray | None = None,
    exposure: np.ndarray | None = None,
    history: tuple[np.ndarray, np.ndarray] | None = None,
    profile_counts: tuple[np.ndarray, np.ndarray, int] | None = None,
    history_zero_steps: int = 0,
) -> Diagnosis:
    """`baseline`: bool per sample (SPC limits come only from these). `sp`: the series'
    spectrum, or None when the range is too short to resolve any period.

    `reference` (ts_ms, y): a separately fetched baseline (an earlier window, e.g. the same
    hours last week); when given, SPC limits come only from it and every point of the series
    is judged (`baseline` is ignored). `profile` (shape, cycle_s): the operating profile's
    seasonal shape per sample of [reference..., series...], estimated without the series.
    `events_scale`: the series counts events (value x events_scale = events per step, e.g.
    increase() of a counter); then a baseline that saw none is tested for a departure from
    zero (`Departure`); `sibling` (ts_ms, y): the live sibling's counts, a dispersion source
    for its cautious model. `counts` (per sample): the event series behind `y` when `y` is a
    ratio of them (its numerator, wr6j): the departure is tested on it, `events_scale` its
    scale and `exposure` (the denominator, per sample) the traffic it is a share of.
    `history` (ts_ms, y) and `profile_counts` (ts_ms, events, step_ms): the departure test's
    longer baseline and clean spreads (`departure_from_zero`, mfox/n5i0); `history_zero_steps`
    of the history's steps are a born counter's absence read as 0 (1qnq).

    Periods and structure confound each other (a step has 1/f^2 power; a slow cycle looks like
    a shift), so: structure on the raw series -> periods confirmed against red noise on what
    the structure leaves -> structure again on the de-seasonalised series."""
    y = np.asarray(y, float)
    pos = positions(ts_ms, step_ms)
    t_s = (ts_ms - ts_ms[0]) / 1000.0
    n = int(y.size)
    span_ms = int(ts_ms[-1] - ts_ms[0]) + step_ms
    caveats: list[str] = []
    if n < MIN_DIAGNOSE_POINTS:
        return Diagnosis(
            "insufficient_data", [], [f"{n} points < {MIN_DIAGNOSE_POINTS}"], n, math.nan,
            math.nan,
        )  # fmt: skip
    if n < MIN_POINTS:
        sp = None  # too short to resolve a period against red noise: none is searched
        caveats.append("no_period_search")
    tau_raw = tau_int(pos, y)
    cands = candidate_peaks(sp)
    first = structure(pos, ts_ms, t_s, y, span_ms)
    n_freqs = max(1.0, n / 2)
    confirmed = confirm_periods(
        pos, t_s, first.resid, [p.period_ms / 1000 for p in cands], step_ms / 1000, n_freqs
    )[:MAX_PERIODS]
    periods = [c.period_s for c in confirmed]
    peaks = [p for p in cands if p.period_ms / 1000 in periods]
    harm = fit_harmonics(t_s, first.resid, periods)
    yd = y - harm.curve(t_s)
    final = structure(pos, ts_ms, t_s, yd, span_ms) if periods else first
    tr, shifts, model, resid = final.trend, final.shifts, final.model, final.resid
    sigma_within = robust_sigma(resid) or float(np.std(resid))
    tau = tau_int(pos, resid)
    ne = n_eff(n, tau)
    stationarity = kpss(yd)
    vr = variance_ratio(pos, resid)
    sh = shape(y, tau_raw)
    chart = _chart(ts_ms, y, step_ms, pos, t_s, baseline, harm if peaks else None, reference, profile)  # fmt: skip
    if sp is not None:
        caveats += [c for c in sp.caveats if c not in caveats]
    caveats += [c for c in chart.caveats if c not in caveats]
    if reference is not None:
        b_ts = np.asarray(reference[0], np.int64)
        b_y = np.asarray(reference[1], float)
        b_pos = positions(b_ts, step_ms) if b_ts.size else b_ts
    else:
        b_ts, b_pos, b_y = ts_ms[baseline], pos[baseline], y[baseline]
    if (calm := _baseline_calm(b_ts, b_pos, b_y)) is not None and calm.status != COMMON:
        caveats.append("baseline_not_calm")

    labels: list[str] = []
    reasons: list[str] = []
    var: list[dict] = []
    changed = {"insufficient_data", "level_shifted", "transient", "drifting"}
    dep = (
        departure_from_zero(
            ts_ms,
            y if counts is None else np.asarray(counts, float),
            baseline,
            events_scale,
            None if reference is None else reference[1],
            sibling,
            step_ms,
            exposure,
            None if reference is None else reference[0],
            history,
            profile_counts,
            history_zero_steps,
        )
        # a ratio's numerator has no reference counts to test against
        if events_scale and (counts is None or reference is None)
        else None
    )
    departed = dep is not None and dep.significant
    # a departure only the Poisson model sees is not labelled, but not stable or noise either;
    # one whose clustered model did not apply (principle 19) was not tested
    dep_tested = dep is not None and dep.status not in (COMMON, INSUFFICIENT)
    # no chart judges the judged points (short baseline), or the series' residuals look too
    # dependent: test them against the baseline's own variation (an episode that fits neither
    # step nor trend inflates tau through its own rise and fall, 7f15)
    exc = None
    if chart.mode == "insufficient_data" or ne < MIN_N_EFF:
        ref = None
        if reference is not None:
            rts = np.asarray(reference[0], np.int64)
            ref = (positions(rts, step_ms) if rts.size else rts, reference[1])
        exc = excursion(ts_ms, pos, y, baseline, ref)
    exc_special = exc is not None and exc.significant
    exc_tested = exc is not None and exc.status != COMMON
    if exc is not None and exc_special and ne < MIN_N_EFF:
        # the excursion is the structure the residuals still held: their autocorrelation and
        # sigma from what it leaves
        run = np.zeros(n, bool)
        run[exc.start : exc.end] = True
        if reference is None:
            run &= ~baseline
        fitted = np.full(n, exc.centre)
        fitted[run] = float(yd[run].mean())
        resid = yd - fitted
        model = "excursion"
        sigma_within = robust_sigma(resid) or float(np.std(resid))
        tau = tau_int(pos, resid)
        ne = n_eff(n, tau)
    if ne < MIN_N_EFF:
        # the judged points were tested against the baseline (a departure from zero or an
        # excursion, under two models): that is not "insufficient data", whatever the label
        reasons.append(
            f"n_eff {ne:.1f} < {MIN_N_EFF}: {n} points but autocorrelation time {tau:.1f} steps"
            + (": trend, shift and period tests are unreliable; the departure from the "
               + ("zero" if dep and dep.zero_baseline else "mostly-zero")
               + " baseline rests on the event counts alone" if dep_tested else "")
            + (": trend, shift and period tests are unreliable; the excursion test judges the "
               "judged points against the baseline's own variation"
               if exc_tested and not dep_tested else "")
        )  # fmt: skip
        if not (dep_tested or exc_tested):
            labels.append("insufficient_data")
    material = [s for s in shifts if abs(s.delta) >= MATERIAL * sigma_within]
    if material and model == "step":
        labels.append("level_shifted")
        for s in material:
            if s.exact:
                flick = (
                    f", constant apart from {s.flickers} single-point flicker(s)"
                    if s.flickers
                    else ", no within-segment variation"
                )
                reasons.append(
                    f"level shift {fmt(s.delta)} at {fmt_ts(s.ts_ms)}: exact, between constant "
                    f"segments ({s.n_before} then {s.n_after} points{flick}; no noise model, "
                    "no p-value)"
                )
            else:
                reasons.append(
                    f"level shift {fmt(s.delta)} [{fmt(s.interval[0])}, {fmt(s.interval[1])}] at "
                    f"{fmt_ts(s.ts_ms)} ({abs(s.delta) / sigma_within:.1f} sigma"
                    f"{', small' if abs(s.delta) < SMALL * sigma_within else ''}, "
                    f"p={s.p_cautious:.1g})"
                )
            var.append(item(SPECIAL, reasons[-1]))
    for s in shifts:
        if s not in material:
            reasons.append(
                f"minor shift {fmt(s.delta)} at {fmt_ts(s.ts_ms)} (p={s.p_cautious:.1g}, "
                f"{abs(s.delta) / sigma_within:.1f} sigma < {MATERIAL:g})"
            )
            var.append(item(SPECIAL, reasons[-1]))
    # seen by the point model only (principle 16): reported, the source not decided
    undet = [s for s in final.undetermined if abs(s.delta) >= MATERIAL * sigma_within]
    for s in undet:
        _two_model_reason(UNDETERMINED, reasons, var, {UNDETERMINED: (
            f"level shift {fmt(s.delta)} [{fmt(s.interval[0])}, {fmt(s.interval[1])}] at "
            f"{fmt_ts(s.ts_ms)} ({abs(s.delta) / sigma_within:.1f} sigma) under the point AR(1) "
            f"model only (p_point={s.p:.1g}, p_cautious={s.p_cautious:.1g}); on this effective "
            f"sample size (n_eff {ne:.0f}) the source is not decided (a longer range would "
            "decide it)"
        )})  # fmt: skip
    drift_material = abs(tr.change) >= MATERIAL * tr.sigma_resid
    if tr.significant and drift_material and model == "trend":
        labels.append("drifting")
        reasons.append(
            f"trend {fmt(tr.change)} over the range [{fmt(tr.change_interval[0])}, "
            f"{fmt(tr.change_interval[1])}] ({fmt(tr.slope_per_h)}/h, 99%, n_eff {tr.n_eff:.0f})"
        )
        var.append(item(SPECIAL, reasons[-1]))
    elif tr.significant and model == "trend":
        reasons.append(f"minor trend {fmt(tr.change)} over the range (< {MATERIAL:g} sigma)")
        var.append(item(SPECIAL, reasons[-1]))
    if dep is not None:
        units = " in the numerator units of the ratio" if counts is not None else ""
        base_was = (
            f"{dep.n_baseline} baseline steps with none"
            if dep.zero_baseline
            else f"{dep.baseline_events} events in {dep.n_baseline} mostly-zero baseline steps "
            f"(mean {fmt(dep.baseline_mean)} per step{units})"
        )
        what = (
            f"{dep.events} events in {dep.n_judged} judged steps after {base_was} (first at "
            f"{fmt_ts(dep.ts_ms)}; mean {fmt(dep.mean)} [{fmt(dep.interval[0])}, "
            f"{fmt(dep.interval[1])}] per step{units}); {dep.describe(fmt)}"
        )
        if departed and "level_shifted" not in labels:
            labels.append("level_shifted")
        frm = "a zero baseline" if dep.zero_baseline else "a mostly-zero baseline's event rate"
        if dep.status == INSUFFICIENT and not changed & set(labels):
            labels.append("insufficient_data")  # the departure test did not apply
        _two_model_reason(dep.status, reasons, var, {
            INSUFFICIENT: (
                f"departure from {frm} not decided: {what}; a longer baseline (a range starting "
                "earlier, or a stated baseline at the range's own rate) would decide it"
            ),
            SPECIAL: f"departure from {frm} under both models: {what}",
            UNDETERMINED: (
                f"departure from {frm} under the Poisson model only: {what}; one "
                "burst of clustered events cannot be told from a change at this baseline length "
                "(a longer baseline, e.g. a range starting earlier, would decide it)"
            ),
            COMMON: f"events after {frm}, within what one rate explains: {what}",
        })  # fmt: skip
    if exc is not None:
        what = (
            f"{exc.points} judged point(s) {fmt_ts(exc.start_ms)}..{fmt_ts(exc.end_ms)} "
            f"{'then back' if exc.returned else '(still away at the end of the range)'}: mean "
            f"{fmt(exc.mean)} "
            f"vs baseline median {fmt(exc.centre)}, delta {fmt(exc.delta)} "
            f"[{fmt(exc.interval[0])}, {fmt(exc.interval[1])}] ({exc.sigmas:.3g} sigma); "
            f"{exc.describe()}"
        )
        lab = "transient" if exc.returned else "level_shifted"
        if exc_special and lab not in labels:
            labels.append(lab)
        _two_model_reason(exc.status, reasons, var, {
            SPECIAL: f"excursion from the baseline under both models: {what}",
            UNDETERMINED: (
                f"excursion from the baseline under the baseline model only: {what}; the "
                "cautious model (heavier tails, the residuals' own autocorrelation and spread) "
                "explains it as common cause, so the source is not decided (a longer baseline, "
                "e.g. a range starting earlier, would decide it)"
            ),
            COMMON: f"judged points within the baseline's common-cause variation: {what}",
        })  # fmt: skip
    if peaks:
        labels.append("periodic")
        reasons.append(
            "periods "
            + ", ".join(f"{c.period_s:.4g}s (fap {c.fap:.1g} vs red noise)" for c in confirmed)
            + f"; amplitude {', '.join(fmt(a) for a in harm.amplitudes())}"
        )
        var.append(item(COMMON, reasons[-1] + ": a systemic cycle, part of the envelope"))
    # a (even minor) shift or trend explains an out-of-control chart: that is not noise
    structured = (
        dep_tested
        or exc_tested
        or bool(undet)
        or bool({"level_shifted", "drifting"} & set(labels))
        or ((model == "step" and bool(shifts)) or (model == "trend" and tr.significant))
    )
    noisy: list[tuple[str, str]] = []
    if vr is not None and vr.significant and not 1 / VARIANCE_MATERIAL < vr.ratio < VARIANCE_MATERIAL:  # fmt: skip
        noisy.append((SPECIAL, (
            f"variance changes: last/first third scale {vr.ratio:.2g} "
            f"[{vr.interval[0]:.2g}, {vr.interval[1]:.2g}]"
        )))  # fmt: skip
    if "heavy_tails" in sh.flags:
        noisy.append((COMMON, (
            f"heavy tails: excess kurtosis {sh.excess_kurtosis:.2g} "
            f"[{sh.kurtosis_interval[0]:.2g}, {sh.kurtosis_interval[1]:.2g}]"
        )))  # fmt: skip
    if stationarity.p_upper <= 0.01 and not structured:
        noisy.append((COMMON, (
            f"not level-stationary (KPSS {stationarity.stat:.2g}, p <= 0.01) but no single trend or "
            "shift explains it: wandering / red noise"
        )))  # fmt: skip
    if chart.in_control is False and not structured:
        noisy.append((SPECIAL, "out of control against the baseline without a sustained shift"))
    if noisy:
        labels.append("noisy")
        reasons += [r for _, r in noisy]
        var += [item(src, r) for src, r in noisy]
    undecided = bool(undet) or UNDETERMINED in (
        dep.status if dep else None,
        exc.status if exc else None,
    )
    if undecided and not changed & set(labels):
        labels.append("undetermined")  # tested, the models disagree: not "stable"
    if not labels:
        labels.append("stable")
        reasons.append(
            "no trend, shift or period; in control against the baseline"
            if chart.in_control
            else "no trend, shift or period"
        )
        var.append(item(COMMON, reasons[-1]))
    shifted = "level_shifted" in labels and model == "step" and bool(material)
    var += _chart_variation(
        chart,
        min(s.index for s in material) if shifted else (dep.index if departed and dep else None),
    )
    if "bimodal" in sh.flags and "level_shifted" in labels:
        caveats.append("bimodal_from_shift")
    if chart.mode == "insufficient_data" and chart.reason:
        reasons.append(f"SPC: {chart.reason}")
    order = sorted(labels, key=VERDICTS.index)
    return Diagnosis(
        order[0], order[1:], reasons, n, tau, ne, peaks, confirmed, cands, harm if peaks else None, tr, shifts,
        sigma_within, stationarity, vr, sh, chart, model, caveats, var, dep, exc,
        undet,
    )  # fmt: skip
