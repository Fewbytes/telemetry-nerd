"""Count chart: the control chart of an event-count series whose baseline is all or mostly zero
(bead i9wz, the chart half of rfv).

Over half such a baseline's steps hold 0 events, so its MAD sigma is 0 and the individuals chart
has no envelope (`spc.control_chart` reads insufficient_data). analyze judges the series by the
departure test instead (`diagnostics.Departure`: the exact conditional comparison of the judged
and baseline event rates, Poisson and clustered models). This draws the same comparison one step
at a time: events per step, the events the baseline rate expects in that step, and an exact
upper limit per judged step under each of the departure's two models, with the departure's own
dispersion D (never re-estimated, so the chart and the label rest on the same model).

Per judged step k with a_k events, B baseline events (whole, rounded up as the departure does)
and s_k the step's share of the exposure of (baseline + step) (1 / (n_baseline + 1) for a
counter; the step's traffic share for a ratio's numerator):

- Poisson (independent events): p_k(a) = P(Bin(a + B, s_k) >= a), the conditional two-rate test
  on one step;
- clustered (the cautious model): the same on max(1, a / D) and B / D clusters (incomplete beta).

The upper limit is the largest count with p_k >= alpha_step; a step above it is flagged. The
conditional test is exact (conservative on discrete counts), so under its model's null each
judged step is flagged with probability <= alpha_step. alpha_step = ALPHA / n_judged
(Bonferroni over the judged steps): the chance that any judged step of an unchanged series is
flagged is <= ALPHA = 1% under the model (measured: tests/unit/test_count_chart.py,
-m calibration). A step above the clustered limit is a special cause, above the Poisson limit
only undetermined (the departure's labelling, principle 16: each limit names its model).
"""

from __future__ import annotations

import math
from dataclasses import dataclass

import numpy as np

from telemetry_nerd.analysis.diagnostics import SPC_ALPHA, Departure
from telemetry_nerd.analysis.sources import SPECIAL, UNDETERMINED
from telemetry_nerd.analysis.stats import binom_tail

ABOVE_CLUSTERED = "above_clustered_limit"
ABOVE_POISSON = "above_poisson_limit"

METHOD = (
    "count chart for an all-zero or mostly-zero baseline (MAD sigma 0): events per step against "
    "the baseline rate; per judged step k the exact conditional two-rate test of that step "
    "against the baseline, p = P(Bin(a + B, s_k) >= a) (a the step's events, B the baseline's, "
    "s_k the step's share of the exposure of baseline + step), under (a) Poisson (independent "
    "events) and (b) clustered events on max(1, a/D) and B/D clusters, D the departure test's "
    "dispersion; upper limit = the largest count with p >= alpha / n_judged (Bonferroni over "
    "the judged steps: P(any judged step of an unchanged series flagged) <= alpha = 0.01 under "
    "the model). Above the clustered limit: special cause; above the Poisson limit only: "
    "undetermined"
)


@dataclass(frozen=True)
class CountChart:
    events: np.ndarray  # per plotted sample: events in the step
    expected: np.ndarray  # per plotted sample: events the baseline rate expects in the step
    judged: np.ndarray  # bool per plotted sample
    upper_poisson: np.ndarray  # per plotted sample, nan off the judged steps
    upper_clustered: np.ndarray  # per plotted sample, nan off the judged steps
    alpha_step: float  # per judged step, under each limit's model
    alpha: float  # family-wise over the judged steps (Bonferroni)

    def flagged(self) -> dict[int, str]:
        """{sample index: source} for the judged steps above a limit: special cause above the
        clustered (cautious) limit, undetermined above the Poisson one only."""
        whole = np.floor(self.events + 1e-9)
        out: dict[int, str] = {}
        for i in np.flatnonzero(self.judged):
            if whole[i] > self.upper_clustered[i]:
                out[int(i)] = SPECIAL
            elif whole[i] > self.upper_poisson[i]:
                out[int(i)] = UNDETERMINED
        return out

    @property
    def in_control(self) -> bool:
        return SPECIAL not in self.flagged().values()


def upper_limit(b: float, share: float, alpha: float, d: float = 1.0) -> int:
    """The largest whole count a with P(Bin-tail on max(1, a/d) and b/d clusters, share) >=
    alpha (one step's upper limit; `d` = 1: the Poisson model); 0 when even one event is a
    signal (no events always has p = 1). p falls with a: exponential then binary search."""

    def p(a: int) -> float:
        return binom_tail(max(1.0, a / d), b / d, share)

    if p(1) < alpha:
        return 0
    lo, hi = 1, 2  # p(lo) >= alpha
    while p(hi) >= alpha:
        lo, hi = hi, hi * 2
        if hi > 1 << 40:
            return lo
    while hi - lo > 1:
        mid = (lo + hi) // 2
        if p(mid) >= alpha:
            lo = mid
        else:
            hi = mid
    return lo


def count_chart(dep: Departure, alpha: float = SPC_ALPHA) -> CountChart | None:
    """The count chart of a departure's series (None when the departure carries no per-step
    counts)."""
    if dep.step_events is None or dep.judged_index is None or dep.step_share is None:
        return None
    n = dep.step_events.size
    judged = np.zeros(n, bool)
    judged[dep.judged_index] = True
    a_step = alpha / max(1, dep.n_judged)
    up_p = np.full(n, np.nan)
    up_c = np.full(n, np.nan)
    memo: dict[float, tuple[int, int]] = {}
    b = float(dep.baseline_events)
    # the clustered model did not apply (principle 19): no clustered limit, Poisson flags only
    clustered = dep.failed is None
    for i, s in zip(dep.judged_index, dep.step_share, strict=True):
        key = float(s)
        if key not in memo:
            memo[key] = (
                upper_limit(b, key, a_step),
                upper_limit(b, key, a_step, max(1.0, dep.dispersion)) if clustered else math.nan,
            )
        up_p[i], up_c[i] = memo[key]
    expected = dep.expected if dep.expected is not None else np.full(n, math.nan)
    return CountChart(dep.step_events, expected, judged, up_p, up_c, a_step, alpha)
