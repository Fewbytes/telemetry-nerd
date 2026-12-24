"""Acceptance: synthetic series with known structure get the right verdict (seeded)."""

import math
import zlib

import numpy as np
import pytest

from telemetry_nerd.analysis.diagnostics import departure_from_zero, diagnose, new_events
from telemetry_nerd.analysis.spectrum import spectrum
from telemetry_nerd.analysis.stats import binom_sf
from tests.unit.test_autocorr import ar1_series

M = 60_000
N = 1440  # one day at 1m


def run(y, step=M, base_share=0.5, gaps=None):
    ts = np.arange(y.size, dtype=np.int64) * step
    if gaps is not None:
        ts, y = ts[gaps], y[gaps]
    base = ts < ts[0] + base_share * (ts[-1] - ts[0] + step)
    try:
        sp = spectrum(ts, y, step, top=8)
    except ValueError:
        sp = None
    return diagnose(ts, y, step, base, sp)


def noise(seed, n=N):
    return np.random.default_rng(seed).normal(size=n)


@pytest.mark.parametrize("seed", range(5))
def test_white_noise_is_stable(seed):
    d = run(noise(seed))
    assert d.verdict == "stable", d.reasons
    assert d.chart.in_control and d.chart.mode in ("individuals", "ar1_residuals")


@pytest.mark.parametrize("seed", range(5))
def test_ar1_noise_is_not_called_a_drift_or_shift(seed):
    d = run(ar1_series(N, 0.7, seed))
    assert d.verdict in ("stable", "noisy"), d.reasons
    assert "drifting" not in d.also and "level_shifted" not in d.also
    assert d.chart.mode == "ar1_residuals" and d.tau > 3


@pytest.mark.parametrize("seed", range(5))
def test_known_period(seed):
    t = np.arange(N)
    d = run(3 * np.sin(2 * np.pi * t / 60) + noise(seed))
    assert d.verdict == "periodic", d.reasons
    assert abs(d.peaks[0].period_ms - 3_600_000) < 60_000
    assert d.chart.seasonal_periods_s == [pytest.approx(3600, rel=0.02)] and d.chart.in_control


@pytest.mark.parametrize("seed", range(5))
def test_step_change(seed):
    t = np.arange(N)
    d = run(noise(seed) + np.where(t >= 1000, 2.0, 0.0))
    assert d.verdict == "level_shifted", d.reasons
    (s,) = d.shifts
    assert abs(s.index - 1000) <= 5 and s.interval[0] < 2 < s.interval[1]
    assert d.chart.in_control is False


@pytest.mark.parametrize("seed", range(5))
def test_drift(seed):
    t = np.arange(N)
    d = run(noise(seed) + 3 * t / N)
    assert d.verdict == "drifting", d.reasons
    assert d.trend.change_interval[0] < 3 < d.trend.change_interval[1]


def test_period_and_step_together():
    t = np.arange(N)
    d = run(3 * np.sin(2 * np.pi * t / 60) + noise(1) + np.where(t >= 1000, 3.0, 0.0))
    assert d.verdict == "level_shifted" and "periodic" in d.also, d.reasons


def test_insufficient_data():
    d = run(noise(0, 15))
    assert d.verdict == "insufficient_data" and d.reasons == ["15 points < 16"]
    d = run(ar1_series(300, 0.995, 1))
    assert d.verdict == "insufficient_data" and "n_eff" in d.reasons[0]


def test_gaps_are_not_interpolated():
    keep = np.ones(N, bool)
    keep[300:400] = keep[900:950] = False
    t = np.arange(N)
    d = run(noise(2) + np.where(t >= 1000, 2.0, 0.0), gaps=keep)
    assert d.verdict == "level_shifted" and d.n == keep.sum()
    assert d.shifts[0].ts_ms == pytest.approx(1000 * M, abs=5 * M)


def test_heteroscedastic_noise_is_noisy():
    t = np.arange(N)
    d = run(noise(3) * np.where(t >= N // 2, 3.0, 1.0))
    assert d.verdict == "noisy", d.reasons
    assert any("variance" in r for r in d.reasons)


def test_a_short_series_is_judged_without_a_period_search():
    """< 32 points (e.g. 30 min at 1m = 31): shifts, trend and SPC are judged, periods are not
    searched (the spectrum's minimum), stated as a caveat (7thi)."""
    t = np.arange(31)
    d = run(noise(3, 31) + np.where(t >= 16, 6.0, 0.0))
    assert d.verdict == "level_shifted" and "no_period_search" in d.caveats, d.reasons
    assert not d.peaks and d.shifts[0].ts_ms == 16 * M


def test_baseline_contaminated_by_a_previous_episode_is_flagged_not_calm():
    """telemetry-nerd-k9sn: the default baseline (first half of the range) can hold the tail of
    an earlier, different episode (e.g. a previous scenario's last points still elevated). The
    excursion test is robust to it (median/MAD), but nothing said the baseline wasn't actually
    calm; it should flag `baseline_not_calm`."""
    y = 10 + noise(5)
    y[:30] += 15  # a different episode's tail bleeding into the first 30 of 720 baseline points
    d = run(y)
    assert "baseline_not_calm" in d.caveats
    # only the baseline model sees it (cautious: common cause): a caveat, the condition met
    assert d.conditions[0].name == "baseline_calm" and d.conditions[0].met


def test_a_calm_baseline_is_not_flagged():
    d = run(noise(6))
    assert "baseline_not_calm" not in d.caveats


def test_no_judging_model_is_insufficient_data_not_stable():
    """09qv.3 (principle 19): a constant baseline at a non-zero level (5.0 x 40), then 2 judged
    steps at 6.0. The chart (sigma 0), the excursion test (MAD 0) and the departure test (not
    an event count) all decline; the changepoint tests cannot see 2 points; the exact level
    model needs a run of 3 (09qv.29). Read `stable` before; now insufficient data naming each
    model and why (`judged_by_a_model`)."""
    y = np.r_[np.full(40, 5.0), np.full(2, 6.0)]
    ts = np.arange(y.size, dtype=np.int64) * M
    d = diagnose(ts, y, M, np.arange(y.size) < 40, None)
    assert d.verdict == "insufficient_data", d.reasons
    calm, judged = d.conditions
    assert calm.name == "baseline_calm" and calm.met is None  # untestable: no spread
    assert judged.name == "judged_by_a_model" and judged.met is False
    whys = [
        "changepoint test: 2 judged points < 8",
        "control chart: baseline is constant",
        "excursion test: the baseline has no spread",
        "departure test: not an event count",
        "exact level model: now_held: longest run off the reference's value 2 step(s): blips",
    ]
    for why in whys:
        assert why in judged.observed, judged.observed
    assert any(r.startswith("no model judged the judged points") for r in d.reasons)


def test_a_short_run_held_at_a_new_constant_after_a_constant_baseline_is_an_exact_shift():
    """09qv.29: 5.0 x 40 then 3 x 6.0 (insufficient data under 09qv.3) is an exact level
    change: level_shifted under both of the exact level model's models (p_cautious <= 1 / (e
    42) < 0.01); held, then back: transient (after a longer baseline: S = 4 possible starts). On a 30-step baseline the cautious bound (1 / (e
    32)) is above alpha: undetermined, with the hint. The judged steps equal to the baseline:
    stable (exact constancy)."""

    def run_(y, nb):
        ts = np.arange(y.size, dtype=np.int64) * M
        return diagnose(ts, y, M, np.arange(y.size) < nb, None)

    d = run_(np.r_[np.full(40, 5.0), np.full(3, 6.0)], 40)
    assert d.verdict == "level_shifted", d.reasons
    assert d.reasons[0].startswith("exact level change after a constant baseline: exact level "
                                   "change 1 (5 -> 6)")  # fmt: skip
    assert "p <= 0.0088" in d.reasons[0]
    assert "applied: exact level model" in d.conditions[1].observed
    # 6 judged steps (4 possible starts) need a longer baseline: 4 / (e 202) < 0.01
    d = run_(np.r_[np.full(200, 5.0), np.full(3, 6.0), np.full(3, 5.0)], 200)
    assert d.verdict == "transient", d.reasons
    d = run_(np.r_[np.full(30, 5.0), np.full(3, 6.0)], 30)
    assert d.verdict == "undetermined" and "a longer constant baseline" in d.reasons[0]
    assert run_(np.r_[np.full(40, 5.0), np.full(3, 5.0)], 40).verdict == "stable"
    # a coarser series interval (2 steps a reading): 3 steps are 1.5 readings, a blip
    y = np.r_[np.full(40, 5.0), np.full(3, 6.0)]
    ts = np.arange(y.size, dtype=np.int64) * M
    d = diagnose(ts, y, M, np.arange(y.size) < 40, None, series_interval_ms=2 * M)
    assert d.verdict == "insufficient_data"


def test_sporadic_baseline_errors_and_none_judged_stay_stable():
    """An event count with one baseline event and no judged event (6, too few for the
    changepoint test): no rise under either of the departure test's models (p = 1), so it
    judged the judged points: stable."""
    y = np.zeros(24)
    y[5] = 2
    d = diagnose(
        np.arange(24, dtype=np.int64) * M, y, M, np.arange(24) < 18, None, events_scale=1.0
    )
    assert d.verdict == "stable" and d.conditions[1].observed == "applied: departure test"


def test_a_constant_series_is_judged_by_exact_constancy():
    d = diagnose(np.arange(60, dtype=np.int64) * M, np.full(60, 3.0), M, np.arange(60) < 30, None)
    assert d.verdict == "stable" and "exact constancy" in d.conditions[1].observed
    y = np.r_[np.full(30, 3.0), np.full(20, 3.0) + np.r_[1.0, np.zeros(19)]]
    d = diagnose(np.arange(50, dtype=np.int64) * M, y, M, np.arange(50) < 30, None)
    assert "changepoint test" in d.conditions[1].observed  # 20 judged points: shifts judged


def test_a_material_excursion_inside_the_baseline_makes_stable_insufficient():
    """09qv.3: a separately fetched reference baseline (64 points) whose points 16-27 are 50
    sigma up (an earlier episode), the 30 judged points calm. The cautious model finds the
    excursion and it moves the baseline median 0.29 sigma (>= MATERIAL) and its sigma x1.49:
    the reference is not one common-cause process, so the chart and the excursion test do not
    apply to "no change", and against a reference the changepoint test judges nothing (was
    `stable` with a caveat only). A short spike the median and MAD resist stays a caveat."""
    rng = np.random.default_rng(0)
    ref = 10 + rng.normal(size=64)
    ref[16:28] += 50
    y = 10 + rng.normal(size=30)
    rts, ts = np.arange(64, dtype=np.int64) * M, (np.arange(30) + 100).astype(np.int64) * M
    d = diagnose(ts, y, M, np.zeros(30, bool), None, reference=(rts, ref))
    assert d.verdict == "insufficient_data" and "baseline_not_calm" in d.caveats, d.reasons
    calm, judged = d.conditions
    assert calm.met is False and "moves the baseline median by 0.29 sigma" in calm.observed
    assert not judged.met and "excursion test: the baseline is not calm" in judged.observed
    assert "changepoint test: the judged points are judged against a separate" in judged.observed
    assert any("a baseline on a calm stretch" in r for r in d.reasons)
    y = 10 + np.random.default_rng(0).normal(size=240)
    y[60:63] += 50
    d = diagnose(np.arange(240, dtype=np.int64) * M, y, M, np.arange(240) < 120, None)
    assert d.conditions[0].met and "immaterial" in d.conditions[0].observed
    assert d.verdict != "insufficient_data"


def test_a_shift_only_the_point_model_sees_is_undetermined_not_level_shifted():
    """Principle 16 (nbz): a step significant under the bias-corrected AR(1) phi but not under
    the cautious one (phi + 1 SE) is reported as undetermined context, never the step model."""
    t = np.arange(64)
    d = run(ar1_series(64, 0.6, 1) + np.where(t >= 32, 2.5, 0.0))
    assert d.verdict == "undetermined" and "level_shifted" not in d.also and not d.shifts
    assert "noisy" not in d.also, d.reasons  # the shift explains the chart: not noise
    (u,) = d.shifts_undetermined
    assert u.index == 32 and u.p < 0.01 <= u.p_cautious
    (r,) = [r for r in d.reasons if "point AR(1) model only" in r]
    assert any(v["source"] == "undetermined" and v["finding"] == r for v in d.variation)


# --- departure from an all-zero baseline (event counts) ---------------------------------------

BURST = np.r_[np.zeros(14), [9.0, 14, 12, 13, 13], np.zeros(3)]  # round 4 payment: 61 errors


def zero_base(y, n_base=13, scale=1.0, sibling=None):
    ts = np.arange(y.size, dtype=np.int64) * M
    return diagnose(ts, y, M, np.arange(y.size) < n_base, None, events_scale=scale, sibling=sibling)


def test_round4_burst_without_a_spread_is_insufficient_data():
    """Round-4 payment shape (0vg7): 61 errors in a 5-step burst that ends inside the judged
    window, after 13 zero steps. Poisson p = (9/22)^61 ~ 2e-24. The clustered model has no clean
    spread (no history, no events in the baseline) and 13 steps are too few to show an episode as
    long as the judged window is rare: it does not apply (principle 19, gfs3), so the result is
    insufficient data naming the condition, never the judged steps' own D as a fallback (which
    read p ~ 0.015, undetermined, before emxw/gfs3)."""
    d = zero_base(BURST)
    dep = d.departure
    assert dep is not None and dep.events == 61
    assert (dep.n_baseline, dep.n_judged, dep.index) == (13, 9, 14)
    assert dep.p == pytest.approx((9 / 22) ** 61)
    assert dep.status == "insufficient_data" and dep.source == "undetermined"
    assert not dep.significant and math.isnan(dep.p_clustered)
    (c,) = dep.conditions
    assert c.name == "spread_or_long_baseline" and not c.met and dep.failed == c
    assert "360 baseline steps" in c.required and "13 steps, 0 events" in c.observed
    assert dep.needs_longer_baseline
    assert dep.mean == pytest.approx(61 / 9) and dep.interval[0] < dep.mean < dep.interval[1]
    assert d.verdict == "insufficient_data", d.reasons
    und = [v for v in d.variation if v["source"] == "undetermined" and "departure" in v["finding"]]
    assert und and "under a Poisson model" in und[0]["finding"]
    assert "the clustered model does not apply" in und[0]["finding"]
    assert not [v for v in d.variation if v["source"] == "special_cause"]


def test_a_long_zero_baseline_decides_the_round4_burst():
    """The same burst after 40 zero steps is still too short a baseline without a spread; after
    360 (HISTORY_THIN_STEPS) the clustered model applies on the judged steps' own D, and ~4.7
    clusters all landing in the last 9 of 369 steps is unlikely under no change."""
    y = np.r_[np.zeros(41), BURST[14:]]
    assert zero_base(y, n_base=40).departure.status == "insufficient_data"
    y = np.r_[np.zeros(361), BURST[14:]]
    dep = zero_base(y, n_base=360).departure
    assert dep.dispersion_source == "judged" and dep.n_baseline == 360
    assert [c.met for c in dep.conditions] == [True]
    assert dep.p_clustered == pytest.approx((9 / 369) ** dep.clusters)
    assert dep.status == "special_cause"


def test_round4_burst_with_a_quiet_sibling_stays_insufficient():
    """A steady live sibling (requests, ~13/step, under-dispersed) shows no traffic burstiness:
    it only raises D, it is no spread of the errors' own (errors can cluster beyond their
    traffic: retries), so the clustered model still does not apply."""
    ts = np.arange(BURST.size, dtype=np.int64) * M
    sib = 13.0 + np.random.default_rng(4).normal(scale=1.5, size=ts.size).round()
    d = zero_base(BURST, sibling=(ts, sib))
    dep = d.departure
    assert dep.dispersion_sibling is not None and dep.dispersion_sibling < 1
    assert dep.status == "insufficient_data"


ZERO_HISTORY = (np.arange(-720, 0, dtype=np.int64) * M, np.zeros(720))


def test_a_poisson_burst_after_a_zero_baseline_departs_under_both_models():
    """A clean departure: after 360 range steps without errors, Poisson(5) events every step,
    sibling traffic Poisson too, after 12 h of history without errors (a baseline long enough to
    apply). The judged steps' own dispersion is ~1, so both models agree, also against the
    range's own 360 baseline steps (long enough for the judged D, 1qnq): special cause, a level
    shift, both p values stated."""
    rng = np.random.default_rng(7)
    y = np.r_[np.zeros(360), rng.poisson(5.0, 16).astype(float)]
    ts = np.arange(y.size, dtype=np.int64) * M
    sib = rng.poisson(40.0, y.size).astype(float)
    d = diagnose(
        ts, y, M, np.arange(y.size) < 360, None, events_scale=1.0, sibling=(ts, sib),
        history=(ZERO_HISTORY[0] - 344 * M, ZERO_HISTORY[1]),
    )  # fmt: skip
    dep = d.departure
    assert dep.dispersion < 2.5 and dep.dispersion_sibling is not None
    assert [c.name for c in dep.conditions] == [
        "history_one_rate", "spread_or_long_baseline", "departs_from_range_baseline",
    ]  # fmt: skip
    assert dep.p_range is not None and dep.p_range < 1e-6
    assert dep.p_clustered < 1e-6 and dep.status == "special_cause" and dep.significant
    assert "level_shifted" in [d.verdict, *d.also], d.reasons
    sp = [v for v in d.variation if v["source"] == "special_cause" and "departure" in v["finding"]]
    assert sp and "both models" in sp[0]["finding"] and "p=" in sp[0]["finding"]


def test_a_bursty_sibling_raises_the_dispersion():
    """Traffic burstier than the errors look: thinning passes it on, so D comes from the
    sibling (and is said to)."""
    rng = np.random.default_rng(3)
    y = np.r_[np.zeros(16), rng.poisson(5.0, 16).astype(float)]
    ts = np.arange(y.size, dtype=np.int64) * M
    sib = rng.negative_binomial(0.5, 0.5 / 40.5, y.size).astype(float)  # mean 40, D ~ 80
    dep = departure_from_zero(
        ts, y, np.arange(y.size) < 16, 1.0, sibling=(ts, sib), step_ms=M, history=ZERO_HISTORY
    )
    assert dep.dispersion_source == "sibling" and dep.dispersion == dep.dispersion_sibling
    assert dep.p_clustered > dep.p


def _false_alarms(rng, mu, size, n_base, n_judged, trials):
    """Share of `trials` series of iid negative-binomial counts (mean mu, size r: variance
    mu + mu^2 / r) in which each model flags a departure from zero at 0.01."""
    p = size / (size + mu)
    ys = rng.negative_binomial(size, p, (trials, n_base + n_judged)).astype(float)
    ts = np.arange(n_base + n_judged, dtype=np.int64) * M
    base = np.arange(n_base + n_judged) < n_base
    poisson = clustered = 0
    for y in ys:
        if y[:n_base].any() or not y[n_base:].any():
            continue
        dep = departure_from_zero(ts, y, base, 1.0, step_ms=M)
        poisson += dep.p < 0.01
        clustered += dep.p_clustered < 0.01
    return poisson / trials, clustered / trials


@pytest.mark.calibration
@pytest.mark.parametrize(
    ("mu", "size", "n_base", "n_judged"),
    [(0.3, 0.1, 16, 16), (0.5, 0.2, 13, 9), (1.0, 0.1, 16, 16), (2.0, 0.05, 16, 16)],
)
def test_departure_false_alarms_under_a_clustered_null(mu, size, n_base, n_judged):
    """Calibration: no change, events clustered (iid negative-binomial steps). The Poisson
    model over-flags (above the nominal 1%); the clustered model, which the label rests on,
    stays at or below it."""
    rng = np.random.default_rng(int(mu * 100 + size * 1000 + n_base))
    pois, clus = _false_alarms(rng, mu, size, n_base, n_judged, 20_000)
    assert clus <= 0.01, (pois, clus)
    assert pois > clus


def test_departure_needs_counts_a_zero_baseline_and_enough_events():
    assert zero_base(BURST, scale=None).departure is None  # not an event count: no test
    spread = BURST.copy()
    spread[:13] = np.random.default_rng(1).poisson(6.0, 13)
    assert zero_base(spread).departure is None  # a baseline with a spread: SPC's job
    assert zero_base(BURST, n_base=7).departure is None  # < MIN_SEGMENT baseline steps
    one = np.r_[np.zeros(14), [1.0], np.zeros(7)]
    d = zero_base(one)  # 1 event: (9/22)^1, one rate explains it under either model
    assert d.departure is not None and d.departure.status == "common_cause"
    assert d.departure.p == d.departure.p_clustered == pytest.approx(9 / 22)
    assert d.verdict != "level_shifted"
    assert any(v["source"] == "common_cause" and "zero baseline" in v["finding"]
               for v in d.variation)  # fmt: skip
    # rate(x[1m]) per second at 1m: x 60 events per step; 0.1/s for 5 min = 30 events
    rate = np.r_[np.zeros(14), np.full(5, 0.1), np.zeros(3)]
    assert zero_base(rate, scale=60.0).departure.events == 30


# --- departure from a mostly-zero baseline (sporadic events, rfv) ------------------------------


def test_one_baseline_event_is_tested_by_the_two_rate_comparison():
    """The round-4 burst after a baseline with one stray error (rfv): over half the baseline is
    0, so MAD sigma = 0 and the chart has no limits; the departure test now compares the two
    rates instead of skipping. Poisson p is the exact conditional binomial tail."""
    y = BURST.copy()
    y[3] = 1.0
    d = zero_base(y)
    dep = d.departure
    assert d.chart.mode == "insufficient_data" and d.excursion is None
    assert dep is not None and (dep.events, dep.baseline_events) == (61, 1)
    assert not dep.zero_baseline
    assert dep.p == pytest.approx(binom_sf(61, 62, 9 / 22), rel=1e-9)
    assert dep.p > (9 / 22) ** 61  # the baseline event can only weaken the evidence
    assert dep.status == "insufficient_data"  # 14 steps, ~1 event: no spread (gfs3)
    assert any("mostly-zero baseline" in v["finding"] for v in d.variation)


def test_a_sustained_rise_over_sporadic_errors_is_a_level_shift():
    """Sporadic errors (Poisson 0.2 / step) for 30 steps, then Poisson 2 / step: the baseline
    is mostly zero (no chart, no excursion scale) and the rise is labelled under both models."""
    rng = np.random.default_rng(11)
    y = np.r_[rng.poisson(0.2, 30), rng.poisson(2.0, 30)].astype(float)
    ts = np.arange(y.size, dtype=np.int64) * M
    hist = (np.arange(-720, 0, dtype=np.int64) * M, rng.poisson(0.2, 720).astype(float))
    d = diagnose(ts, y, M, np.arange(60) < 30, None, events_scale=1.0, history=hist)
    dep = d.departure
    assert d.chart.mode == "insufficient_data" and "over half" in d.chart.reason
    assert dep is not None and dep.baseline_events > 0 and dep.dispersion_baseline is not None
    assert dep.status == "special_cause", dep.describe()
    assert "level_shifted" in [d.verdict, *d.also], d.reasons
    sp = [v for v in d.variation if v["source"] == "special_cause" and "mostly-zero" in v["finding"]]  # fmt: skip
    assert sp and "both models" in sp[0]["finding"]


def test_sporadic_errors_at_an_unchanged_rate_are_not_a_departure():
    """No rise under the Poisson model: common cause under any spread (the clustered p only
    grows with D), so no applicability condition is needed (principle 19)."""
    rng = np.random.default_rng(5)
    y = rng.poisson(0.3, 60).astype(float)
    d = zero_base(y, n_base=30)
    assert d.departure is not None and d.departure.status == "common_cause"
    assert "level_shifted" not in [d.verdict, *d.also], d.reasons


def _two_rate(rng, mu, size, n_base, n_judged, trials, rise=1.0, n_hist=0):
    """Share of `trials` series (iid Poisson when size is None, else negative binomial with
    variance mu + mu^2 / size) with the judged mean mu x rise, in which each model flags a
    departure at 0.01 from a mostly-zero baseline (any baseline the test takes); `n_hist` steps
    of the series' history at the baseline's rate before the range."""
    n = n_base + n_judged
    ts = np.arange(n, dtype=np.int64) * M
    hts = np.arange(-n_hist, 0, dtype=np.int64) * M
    base = np.arange(n) < n_base
    mus = np.r_[np.full(n_hist + n_base, mu), np.full(n_judged, mu * rise)]
    poisson = clustered = 0
    for _ in range(trials):
        if size is None:
            y = rng.poisson(mus).astype(float)
        else:
            y = rng.negative_binomial(size, size / (size + mus)).astype(float)
        hist = (hts, y[:n_hist]) if n_hist else None
        y = y[n_hist:]
        dep = departure_from_zero(ts, y, base, 1.0, step_ms=M, history=hist)
        if dep is not None:
            poisson += dep.p < 0.01
            clustered += dep.p_clustered < 0.01
    return poisson / trials, clustered / trials


@pytest.mark.calibration
@pytest.mark.parametrize(
    ("mu", "size", "n_base", "n_judged"),
    [(0.2, None, 30, 30), (0.4, None, 60, 20), (0.3, 0.1, 30, 30), (0.5, 0.2, 16, 16),
     (0.2, 0.05, 60, 20), (0.6, 0.5, 30, 10)],
)  # fmt: skip
@pytest.mark.parametrize("n_hist", [0, 720])
def test_sparse_departure_false_alarms(mu, size, n_base, n_judged, n_hist):
    """Calibration (rfv): no change, sporadic events, Poisson or clustered (negative binomial),
    the range alone or with 720 steps of history. The clustered model the label rests on stays
    at or below the nominal 1%; under a Poisson null so does the exact Poisson model
    (conditional tests are conservative on discrete counts). The range alone mostly reads
    insufficient data since gfs3 (no clean spread on 16-60 steps)."""
    rng = np.random.default_rng(int(mu * 1000) + n_base + (0 if size is None else 7) + n_hist)
    pois, clus = _two_rate(rng, mu, size, n_base, n_judged, 10_000, n_hist=n_hist)
    assert clus <= 0.01, (pois, clus)
    if size is None:
        assert pois <= 0.01, (pois, clus)


@pytest.mark.calibration
@pytest.mark.parametrize(
    ("mu", "size", "rise", "power"),
    [(0.2, None, 10.0, 0.99), (0.2, None, 5.0, 0.8), (0.3, 2.0, 10.0, 0.95),
     (0.3, 0.5, 10.0, 0.7)],
)  # fmt: skip
def test_sparse_departure_power(mu, size, rise, power):
    """Calibration (rfv): a sustained rise of the rate after a mostly-zero 30-step baseline,
    judged over 30 steps, is detected under the clustered model. Since gfs3 the range alone
    (no clean spread on 30 steps) is insufficient data, so the scenario has 720 steps of the
    series' history at the baseline's rate: a clean spread (measured, 2000 trials: before, the
    range alone on the judged D: Poisson x10 100%, x5 83%; negative binomial size 2 x10 99.7%,
    size 0.5 (D ~ 1.6 -> 7) x10 78%)."""
    rng = np.random.default_rng(int(rise * 10) + (0 if size is None else 3))
    _, clus = _two_rate(rng, mu, size, 30, 30, 2_000, rise, n_hist=720)
    assert clus >= power, clus


# --- a clean spread: the series' own earlier history, the operating profile (mfox, n5i0) -----


def _history(y, n=720):
    """Earlier counts at the same 1m step, ending the step before the range (ts 0)."""
    return (np.arange(-n, 0, dtype=np.int64) * M, np.asarray(y, float))


def _burst_dep(history=None, profile_counts=None, y=BURST, n_base=13):
    ts = np.arange(y.size, dtype=np.int64) * M
    return departure_from_zero(
        ts, y, np.arange(y.size) < n_base, 1.0, step_ms=M, history=history,
        profile_counts=profile_counts,
    )  # fmt: skip


def test_round4_burst_without_a_clean_spread_asks_for_a_longer_baseline():
    """n5i0, gfs3: insufficient data without a clean spread is what a longer baseline decides."""
    dep = _burst_dep()
    assert dep.status == "insufficient_data" and dep.failed.name == "spread_or_long_baseline"
    assert dep.needs_longer_baseline and dep.n_history == 0
    assert dep.spread_history is None and dep.spread_profile is None


def test_sparse_history_decides_the_round4_burst():
    """mfox: 12 h of sporadic errors before the range (Poisson 0.05 / step, ~36 events) are a
    longer baseline and a spread clean of the burst: D ~ 1 (its 95% upper bound ~1.6) instead of
    the judged steps' own ~13, so 61 events are ~38 clusters: special cause, D's source said."""
    hist = np.random.default_rng(1).poisson(0.05, 720)
    dep = _burst_dep(_history(hist))
    assert dep.n_history == 720 and dep.n_baseline == 733
    assert dep.history_events == hist.sum() and dep.baseline_events == hist.sum()
    assert dep.dispersion_source == "history" and dep.spread_history is not None
    sp = dep.spread_history
    assert dep.dispersion == sp.upper and 1.0 <= sp.estimate < sp.upper < 2.5
    assert dep.dispersion < dep.dispersion_judged  # the burst's own D is not used
    assert dep.status == "special_cause" and not dep.needs_longer_baseline
    text = dep.describe()
    assert "the series' own earlier history, its 95% upper bound" in text
    assert "the baseline includes 720 earlier steps" in text


def test_a_history_of_bursts_like_it_keeps_the_round4_burst_common_cause():
    """The same burst after a history that saw bursts like it every ~2 h (5 steps x ~12
    errors): the clean spread is theirs (D in the tens), and one more burst in the last 9
    steps is not special cause."""
    h = np.zeros(720)
    for start in range(40, 720, 120):
        h[start : start + 5] = BURST[14:19]
    dep = _burst_dep(_history(h))
    assert dep.dispersion_source == "history" and dep.dispersion > 20
    assert dep.status != "special_cause", dep.describe()


def test_an_all_zero_history_is_a_longer_zero_baseline():
    """No events in 12 h before the range: no spread to estimate (the judged steps' D stays),
    and the burst landing in the last 9 of 742 steps is significant (n5i0). But on the judged
    steps' own D (~13: ~4.7 clusters) it is not against the range's own 13 baseline steps
    ((9/22)^4.7 ~ 0.015): a rate that rose at the range's start would look the same to the
    self-check, so the result is insufficient data (emxw). A Poisson-like rise does not decide
    it either on 13 range steps (1qnq): with no clean spread, D is the judged steps' own, which
    under-states an episode as long as the judged window that began at the range's start; a
    range baseline of 360 steps decides it."""
    dep = _burst_dep(_history(np.zeros(720)))
    assert dep.spread_history is None and dep.dispersion_source == "judged"
    assert dep.zero_baseline and dep.n_baseline == 733
    assert dep.p_clustered == pytest.approx((9 / 742) ** dep.clusters) and dep.p_clustered < 0.01
    assert dep.p_range == pytest.approx((9 / 22) ** dep.clusters) and dep.p_range > 0.01
    assert dep.status == "insufficient_data"
    assert dep.failed.name == "departs_from_range_baseline" and dep.needs_longer_baseline
    steady = _burst_dep(_history(np.zeros(720)), y=np.r_[np.zeros(13), np.full(9, 6.0)])
    assert steady.p_range < 0.01 and steady.status == "insufficient_data"
    assert "360" in steady.failed.observed and not steady.failed.met
    long = _burst_dep(_history(np.zeros(720)), y=np.r_[np.zeros(360), BURST[13:]], n_base=360)
    assert long.p_range < 0.01 and long.status == "special_cause", long.describe()


def test_history_is_ignored_with_a_reference_or_when_too_short():
    hist = np.random.default_rng(1).poisson(0.05, 720)
    ts = np.arange(BURST.size, dtype=np.int64) * M
    ref = departure_from_zero(
        ts, BURST, np.zeros(BURST.size, bool), 1.0, np.zeros(13), step_ms=M,
        history=_history(hist),
    )  # fmt: skip
    assert ref.n_history == 0 and ref.n_baseline == 13
    assert _burst_dep(_history(hist[-5:], 5)).n_history == 0  # < MIN_SEGMENT steps


def test_the_operating_profile_gives_a_clean_spread():
    """The operating profile's hourly error counts (30 days, the judged hours excluded):
    Poisson ~3 / hour, D ~ 1. Hourly windows cover the 9 judged minutes: the spread is the
    profile's, at its upper bound, and the burst is special cause."""
    rng = np.random.default_rng(2)
    hours = np.arange(-720, 0, dtype=np.int64) * 3_600_000
    dep = _burst_dep(profile_counts=(hours, rng.poisson(3.0, 720).astype(float), 3_600_000))
    assert dep.dispersion_source == "profile" and dep.spread_profile is not None
    assert dep.spread_profile.window == 1 and dep.spread_profile.n == 720
    assert dep.dispersion == dep.spread_profile.upper < 1.5
    assert dep.status == "special_cause"
    assert "the operating profile's history" in dep.describe()


def test_a_clean_spread_needs_a_cluster_and_two_windows():
    from telemetry_nerd.analysis.diagnostics import spread

    assert spread(np.arange(100), np.zeros(100), 9) is None  # no events
    assert spread(np.arange(12), np.r_[np.zeros(11), 3.0], 9) is None  # one window
    one = np.zeros(200)
    one[50:55] = 12.0  # one burst: D ~ 60 on ~1 cluster, no window - 1 bound issue
    sp = spread(np.arange(200), one, 9)
    assert sp is None or sp.upper > 5 * sp.estimate  # one cluster: a very wide bound


# hczp: the history's self-check (one rate across history and the range's baseline) ----------
def _rate_change(seed=10, c=30):
    """Errors at Poisson 0.02 / step, then x20 from `c` steps before the range on: no change in
    the range, a regime change in the history's last half hour."""
    rng = np.random.default_rng(seed)
    h = np.r_[rng.poisson(0.02, 720 - c), rng.poisson(0.4, c)].astype(float)
    return h, rng.poisson(0.4, 22).astype(float)


def test_a_history_with_a_regime_change_before_the_range_is_not_the_baseline(monkeypatch):
    """hczp: the history's last 30 steps (and the range) run at x20 its earlier rate. Joined,
    the earlier quiet makes the judged steps look like a rise (the Poisson model calls it,
    undetermined); the self-check sees two rates, the history is not used and says why, and the
    departure falls back to the range alone (the judged steps' own D)."""
    import telemetry_nerd.analysis.diagnostics as diag

    h, y = _rate_change()
    dep = _burst_dep(_history(h), y=y)
    hc = dep.history_check
    assert hc is not None and hc.history_steps == 720 and hc.recent_steps == 91
    assert hc.recent_events > 2 * hc.earlier_events and hc.p < 0.01
    assert dep.n_history == 0 and dep.n_baseline == 13 and dep.spread_history is None
    assert dep.status == "common_cause" and not dep.conditions  # no rise even at D = 1
    text = dep.describe()
    assert "720 earlier steps of history were not used" in text and "higher rate" in text
    # a burst on top: the range alone sees a rise, but the clustered model does not apply
    # (emxw): the rate moved before the range, so neither the history nor the profile is used
    burst = y.copy()
    burst[14:19] += 12
    prof = (np.arange(-720, 0, dtype=np.int64) * 3_600_000, np.full(720, 3.0), 3_600_000)
    dep = _burst_dep(_history(h), y=burst, profile_counts=prof)
    assert dep.p < 0.01 and dep.status == "insufficient_data" and dep.spread_profile is None
    (c,) = dep.conditions
    assert c.name == "history_one_rate" and not c.met and "higher rate" in c.observed
    monkeypatch.setattr(diag, "history_check", lambda *a, **k: None)
    joined = _burst_dep(_history(h), y=y)
    assert joined.n_history == 720 and joined.status == "undetermined"  # what it prevents


def test_the_history_check_passes_one_rate_and_skips_too_few_clusters():
    from telemetry_nerd.analysis.diagnostics import history_check

    rng = np.random.default_rng(3)
    x = rng.poisson(0.1, 733).astype(float)
    assert history_check(np.arange(733), x, 13, 9) is None  # one rate
    assert history_check(np.arange(733), np.zeros(733), 13, 9) is None  # no events
    one = np.zeros(733)
    one[-3] = 2.0  # under one cluster's worth of windows: nothing to compare
    assert history_check(np.arange(733), one, 13, 9) is None
    x[-200:] = rng.poisson(1.0, 200)  # the last 200 steps at x10
    bad = history_check(np.arange(733), x, 13, 9)
    assert bad is not None and bad[0] in (91, 183, 366) and bad[-1] < 0.01


# t9he: thin history (no clean spread, a short joined baseline) ----------------------------------
def test_thin_history_without_a_spread_is_insufficient_data():
    """t9he, emxw: 2 h of history with no errors before the round-4 burst give no spread (no
    cluster to estimate one on) and too short a baseline (133 < 360 steps) to show an episode as
    long as the judged window is rare: the clustered model does not apply, insufficient data
    with a longer baseline to ask for (it was one cluster, undetermined, before emxw)."""
    dep = _burst_dep(_history(np.zeros(120), 120))
    assert dep.n_history == 120 and dep.spread_history is None
    assert dep.status == "insufficient_data" and dep.needs_longer_baseline
    assert dep.failed.name == "spread_or_long_baseline" and "133 steps" in dep.failed.observed
    assert "does not apply" in dep.describe()
    sparse = _burst_dep(_history(np.random.default_rng(1).poisson(0.2, 120), 120))
    assert sparse.dispersion_source == "history"  # a spread: used


def _episodes(rng, trials, n, mean_len, on_share, lam):
    """Stationary on/off error episodes (n5i0's null): an episode lasts a geometric number of
    steps (mean `mean_len`), `on_share` of the steps are in one, Poisson(lam) errors per step
    in an episode, none outside."""
    p_off = 1 / mean_len
    p_on = p_off * on_share / (1 - on_share)
    on = rng.random(trials) < on_share
    states = np.empty((trials, n), bool)
    for i in range(n):
        states[:, i] = on
        u = rng.random(trials)
        on = np.where(on, u >= p_off, u < p_on)
    return rng.poisson(lam * states).astype(float)


def _null(rng, kind, params, trials, n):
    if kind == "episodes":
        return _episodes(rng, trials, n, *params)
    mu, size = params
    if size is None:
        return rng.poisson(mu, (trials, n)).astype(float)
    return rng.negative_binomial(size, size / (size + mu), (trials, n)).astype(float)


def _with_history(rng, kind, params, n_hist, n_base, n_judged, trials, burst=None):
    """Shares of `trials` series (history + baseline + judged, one stationary process; plus
    `burst` (steps, Poisson mean) added at the start of the judged window) flagged at 0.01 by
    the clustered model: with the history, and without it (the range alone)."""
    n = n_hist + n_base + n_judged
    ys = _null(rng, kind, params, trials, n)
    if burst is not None:
        k, lam = burst
        ys[:, n_hist + n_base : n_hist + n_base + k] += rng.poisson(lam, (trials, k))
    ts = np.arange(n_base + n_judged, dtype=np.int64) * M
    base = np.arange(n_base + n_judged) < n_base
    hts = np.arange(-n_hist, 0, dtype=np.int64) * M
    with_h = without = 0
    for y in ys:
        r = y[n_hist:]
        a = departure_from_zero(ts, r, base, 1.0, step_ms=M, history=(hts, y[:n_hist]))
        if a is None:
            continue
        with_h += a.p_clustered < 0.01
        b = departure_from_zero(ts, r, base, 1.0, step_ms=M)
        without += b.p_clustered < 0.01
    return with_h / trials, without / trials


NULLS = [
    ("nb", (0.2, None)), ("nb", (0.3, 0.1)), ("nb", (0.5, 0.2)), ("nb", (1.0, 0.1)),
    ("nb", (2.0, 0.05)), ("episodes", (5, 0.05, 3.0)), ("episodes", (5, 0.1, 2.0)),
    ("episodes", (10, 0.05, 3.0)), ("episodes", (3, 0.03, 5.0)),
]  # fmt: skip


def test_history_spread_is_quiet_under_one_clustered_null():
    """Behaviour (one seed, few trials) of the calibration below."""
    rng = np.random.default_rng(0)
    with_h, _ = _with_history(rng, "episodes", (5, 0.05, 3.0), 720, 13, 9, 300)
    assert with_h <= 0.02


@pytest.mark.calibration
@pytest.mark.parametrize(("kind", "params"), NULLS)
@pytest.mark.parametrize(("n_base", "n_judged"), [(13, 9), (16, 16)])
def test_history_departure_false_alarms(kind, params, n_base, n_judged):
    """Calibration (mfox, n5i0): no change, sporadic events (Poisson, negative binomial, or
    stationary on/off episodes as long as the judged window), 720 steps of the series' own
    history before the range. The clustered model with the history's spread (else the judged
    steps' D on the longer baseline) stays at or below the nominal 1% (measured, 10k trials:
    0.1-0.65% under the iid nulls, 0-0.24% under the episode nulls; with the range-baseline
    condition, emxw, 0-0.05%); under the episode nulls the range alone did not (n5i0: measured
    0.6-2.2% at 13 / 9; insufficient data since gfs3)."""
    rng = np.random.default_rng(zlib.crc32(repr((kind, params, n_base)).encode()))
    with_h, without = _with_history(rng, kind, params, 720, n_base, n_judged, 10_000)
    assert with_h <= 0.01, (with_h, without)


EPISODE_NULLS = [n for n in NULLS if n[0] == "episodes"]


@pytest.mark.calibration
@pytest.mark.parametrize(("kind", "params"), EPISODE_NULLS)
@pytest.mark.parametrize("n_hist", [60, 120, 240])
@pytest.mark.parametrize(("n_base", "n_judged"), [(13, 9), (16, 16)])
def test_thin_history_departure_false_alarms(kind, params, n_hist, n_base, n_judged):
    """Calibration (t9he): the episode nulls with only 60-240 steps of history: too few to
    estimate a spread mostly (under ~1 cluster or 2 windows of events), so the judged steps'
    own D stood in on a joined baseline too short to show the episodes' rarity (measured, 10k
    trials: up to 1.65% false alarms at 0.01, over 1% in 9 of the 24 cases). Thin history
    counted the judged events as one cluster (t9he: 0 in every case); since emxw the clustered
    model does not apply there (insufficient data, 0.25-4% of trials): 0 special cause."""
    rng = np.random.default_rng(zlib.crc32(repr((kind, params, n_base, n_hist)).encode()))
    with_h, without = _with_history(rng, kind, params, n_hist, n_base, n_judged, 10_000)
    assert with_h <= 0.01, (with_h, without)


def _history_check_rate(rng, h_fn, trials):
    """Share of `trials` (history + 13-step baseline + 9 judged, a departure test running) whose
    history fails its self-check (`HistoryCheck`, hczp)."""
    ts = np.arange(22, dtype=np.int64) * M
    base = np.arange(22) < 13
    hts = np.arange(-720, 0, dtype=np.int64) * M
    ran = failed = 0
    for _ in range(trials):
        y = h_fn(rng)
        dep = departure_from_zero(ts, y[720:], base, 1.0, step_ms=M, history=(hts, y[:720]))
        if dep is not None:
            ran += 1
            failed += dep.history_check is not None
    return failed / max(ran, 1)


@pytest.mark.calibration
@pytest.mark.parametrize(("kind", "params"), NULLS)
def test_a_fair_history_passes_its_self_check(kind, params):
    """Calibration (hczp): history, baseline and judged steps from one stationary process (the
    nulls above): the history fails its self-check rarely, so its spread and length are kept
    (measured, 4k trials: 0.2-1.5%)."""
    rng = np.random.default_rng(zlib.crc32(repr(("check", kind, params)).encode()))
    rate = _history_check_rate(rng, lambda r: _null(r, kind, params, 1, 742)[0], 4_000)
    assert rate <= 0.02, rate


@pytest.mark.calibration
@pytest.mark.parametrize(("lo", "hi"), [(0.02, 0.3), (0.05, 0.4)])
@pytest.mark.parametrize(("before", "power"), [(30, 0.6), (120, 0.95)])
def test_a_regime_change_before_the_range_fails_the_self_check(lo, hi, before, power):
    """Calibration (hczp): the Poisson rate rises x15 / x8 `before` steps before the range (and
    stays there): the history fails its self-check (measured, 2k trials: 72% / 68% from 30
    steps before, ~100% from 120; from the range's own start 37%: its 13 baseline steps hold ~4
    events). Joined, such a history made the unchanged range a departure: at 30 steps 1.4% /
    4.7% false alarms at 0.01, with the check 0.9% / 3.05%; with the range-baseline condition
    (emxw) 0 (`test_a_regime_change_at_the_range_start_is_no_departure`)."""
    rng = np.random.default_rng(int(lo * 1000 + hi * 100 + before))

    def h_fn(r):
        return np.r_[r.poisson(lo, 720 - before), r.poisson(hi, before + 22)].astype(float)

    assert _history_check_rate(rng, h_fn, 2_000) >= power


def _regime_alarms(rng, lo, hi, before, trials):
    """Shares of `trials` (720 history + 13-step baseline + 9 judged; Poisson `lo`, then `hi`
    from `before` steps before the range on: the range itself unchanged) flagged special cause
    and read insufficient data by the departure test."""
    ts = np.arange(22, dtype=np.int64) * M
    base = np.arange(22) < 13
    hts = np.arange(-720, 0, dtype=np.int64) * M
    special = insufficient = 0
    for _ in range(trials):
        y = np.r_[rng.poisson(lo, 720 - before), rng.poisson(hi, before + 22)].astype(float)
        dep = departure_from_zero(ts, y[720:], base, 1.0, step_ms=M, history=(hts, y[:720]))
        if dep is not None:
            special += dep.significant
            insufficient += dep.status == "insufficient_data"
    return special / trials, insufficient / trials


def test_a_regime_change_at_the_range_start_is_insufficient_not_special():
    """Behaviour (one seed) of the calibration below: x15 from the range's start; joined, the
    quiet history made it a departure; against the range's own baseline it is none."""
    rng = np.random.default_rng(2)
    special, insufficient = _regime_alarms(rng, 0.02, 0.3, 0, 300)
    assert special == 0 and insufficient > 0.02


@pytest.mark.calibration
@pytest.mark.parametrize(("lo", "hi"), [(0.02, 0.3), (0.05, 0.4), (0.2, 0.4), (0.2, 0.8)])
@pytest.mark.parametrize("before", [0, 10, 30])
def test_a_regime_change_at_the_range_start_is_no_departure(lo, hi, before):
    """Calibration (emxw): the Poisson rate rises x15 / x8 / x2 / x4 at the range's start (or
    10 / 30 steps before it) and stays: the range is unchanged, so a departure is a false alarm.
    The self-check's shortest split, the range's 13 baseline steps, holds a few events and
    passes most such histories; joined, the quieter history made the range a departure (2k
    trials, at 0 / 10 / 30 steps: x15 8.2 / 4.7 / 0.75%, x8 14.4 / 8.8 / 2.45%, x2 4.3 / 3.85 /
    2.35%, x4 13.5 / 10.1 / 2.5%). The departs_from_range_baseline condition (the departure must
    also hold against the range's own baseline at the same D) reads them insufficient data:
    special cause at or below the nominal 1% (measured 0-0.2%)."""
    rng = np.random.default_rng(zlib.crc32(repr(("start", lo, hi, before)).encode()))
    special, _ = _regime_alarms(rng, lo, hi, before, 4_000)
    assert special <= 0.01, special


@pytest.mark.calibration
@pytest.mark.parametrize(
    ("params", "power_without", "power"),
    [((0.2, None), 0.02, 0.98), ((0.3, 1.0), 0.05, 0.95), ((0.3, 0.3), 0.06, 0.9)],
)
def test_history_departure_power(params, power_without, power):
    """Calibration (mfox): a short burst (5 steps, Poisson 10 errors each) right after a
    13-step sparse baseline, judged over 9 steps. On the range alone the judged steps' own D
    (the burst's) left it undetermined almost always (measured 0.5-2.2%); since gfs3 it is
    insufficient data there (no clean spread: 0 special, 98.5-99.7% insufficient). With 720
    steps of history the spread is the history's and the burst is special cause (measured
    98.6-99.7%; 98.35-99.25% since the history's self-check, hczp; 98.0-99.4% with the
    range-baseline condition, emxw, 0.1-0.5% insufficient)."""
    rng = np.random.default_rng(int(params[0] * 100) + (0 if params[1] is None else 9))
    with_h, without = _with_history(rng, "nb", params, 720, 13, 9, 2_000, burst=(5, 10.0))
    assert without <= power_without and with_h >= power, (with_h, without)


# 1qnq: a counter born in the range, its absent history read as 0 (live sibling reporting) ----
def _born(rng, judged, trials, n_base=13, n_judged=9, history=True):
    """Shares of `trials` flagged special cause and read insufficient data: 720 history steps
    of zeros (a counter born in the range, read as 0 from its live sibling; `history` False:
    none fetched, as before 1qnq), then `judged(rng, n_base, n_judged)`: the range's counts."""
    ts = np.arange(n_base + n_judged, dtype=np.int64) * M
    base = np.arange(n_base + n_judged) < n_base
    hist = (np.arange(-720, 0, dtype=np.int64) * M, np.zeros(720)) if history else None
    special = insufficient = 0
    for _ in range(trials):
        y = np.asarray(judged(rng, n_base, n_judged), float)
        dep = departure_from_zero(
            ts, y, base, 1.0, step_ms=M, history=hist, history_zero_steps=720 if history else 0
        )
        if dep is not None:
            special += dep.significant
            insufficient += dep.status == "insufficient_data"
    return special / trials, insufficient / trials


def _born_burst(rng, nb, nj):
    return np.r_[np.zeros(nb), rng.poisson(10.0, 5), np.zeros(nj - 5)]


def test_a_born_burst_on_a_short_range_baseline_is_insufficient_not_special():
    """Behaviour (one seed) of the calibrations below."""
    rng = np.random.default_rng(1)
    special, insufficient = _born(rng, _born_burst, 100)
    assert special == 0 and insufficient == 1
    assert _born(rng, _born_burst, 100, n_base=360)[0] >= 0.95


@pytest.mark.calibration
@pytest.mark.parametrize(
    ("kind", "params"),
    [("nb", (0.1, None)), ("nb", (0.3, None)), ("nb", (1.0, None)), *EPISODE_NULLS],
)
@pytest.mark.parametrize(("n_base", "n_judged"), [(13, 9), (16, 16)])
def test_a_counter_born_at_the_range_start_is_no_departure(kind, params, n_base, n_judged):
    """Calibration (1qnq): a history of zeros (a counter born in the range), then one stationary
    error process from the range's start on (Poisson, or episodes as long as the judged window):
    the range is unchanged, so special cause is a false alarm. Against the joined all-zero
    baseline every such range departs; the range-baseline condition at the judged steps' own D
    alone (no clean spread) let the episode nulls through (measured, 10k trials: 0.4-1.8%); on
    a range baseline of < 360 steps it does not apply: 0 special (4k trials; 0-22% insufficient)."""
    rng = np.random.default_rng(zlib.crc32(repr(("born", kind, params, n_base)).encode()))
    special, _ = _born(
        rng, lambda r, nb, nj: _null(r, kind, params, 1, nb + nj)[0], 4_000, n_base, n_judged
    )
    assert special <= 0.01, special


@pytest.mark.calibration
@pytest.mark.parametrize(("kind", "params"), EPISODE_NULLS[:2])
def test_a_counter_born_at_a_long_range_start_is_no_departure(kind, params):
    """Calibration (1qnq): the same with the hint followed, a range baseline of 360 steps: the
    process starts at the new range start (measured, 2k trials: 0.05-0.35%)."""
    rng = np.random.default_rng(zlib.crc32(repr(("born360", kind, params)).encode()))
    special, _ = _born(rng, lambda r, nb, nj: _null(r, kind, params, 1, nb + nj)[0], 2_000, 360)
    assert special <= 0.01, special


@pytest.mark.calibration
@pytest.mark.parametrize(
    ("name", "judged", "power"),
    [
        ("burst", _born_burst, 0.95),
        ("burst x3", lambda r, nb, nj: np.r_[np.zeros(nb), r.poisson(3.0, 5), np.zeros(nj - 5)],
         0.95),
        ("steady 1", lambda r, nb, nj: np.r_[np.zeros(nb), r.poisson(1.0, nj)], 0.95),
        ("steady 0.5", lambda r, nb, nj: np.r_[np.zeros(nb), r.poisson(0.5, nj)], 0.85),
    ],
)  # fmt: skip
def test_born_counter_departure_power(name, judged, power):
    """Calibration (1qnq): errors on a counter born in the range (a burst of 5 steps, Poisson 10
    or 3 errors each; or a steady Poisson 1 / 0.5 per step over the 9 judged steps). Without a
    history (before 1qnq) and on 13 range steps: 0 special (99-100% insufficient for bursts).
    With the history of zeros: still 0 on 13 range steps (no spread: an error process born at
    the range's start cannot be ruled out; 100% insufficient). With a range baseline of 360
    steps, what the hint asks for and the live sibling reads as 0: 91-100% (1k trials)."""
    rng = np.random.default_rng(zlib.crc32(repr(("born power", name)).encode()))
    short = _born(rng, judged, 1_000)
    assert short[0] == 0, short
    long = _born(rng, judged, 1_000, n_base=360)
    assert long[0] >= power, long


# 1qnq: the new-events claim (a counter born in the range: new since its history window) ------
def _new(y, n_base=13, n_hist=720, window=None, zero=None, hist_y=None):
    """`new_events` on range counts `y` (`n_base` baseline steps) after `n_hist` history steps
    (zeros unless `hist_y`), `zero` of them read as 0 from the live sibling (all by default)."""
    ts = np.arange(y.size, dtype=np.int64) * M
    hist = (
        np.arange(-n_hist, 0, dtype=np.int64) * M,
        np.zeros(n_hist) if hist_y is None else hist_y,
    )
    return new_events(
        ts, np.asarray(y, float), np.arange(y.size) < n_base, 1.0, M, hist,
        n_hist if zero is None else zero, window or n_hist,
    )  # fmt: skip


def test_a_born_burst_on_a_short_range_baseline_reads_new_events_not_dated():
    """1qnq (user decision 2026-12-24): a 5-step burst on a counter absent from its 720 history
    steps while its live sibling reported, on 13 range baseline steps. The dated departure
    stays insufficient (departs_from_range_baseline: a rate that rose at the range's start
    cannot be ruled out), but the events are new: none in the history window. Verdict
    new_events, onset at or before the first event, not dated within the range."""
    y = np.r_[np.zeros(13), np.random.default_rng(1).poisson(10.0, 5), np.zeros(4)].astype(float)
    ts = np.arange(y.size, dtype=np.int64) * M
    d = diagnose(
        ts, y, M, np.arange(y.size) < 13, None, events_scale=1.0, history=ZERO_HISTORY,
        history_zero_steps=720, history_window_steps=720,
    )  # fmt: skip
    assert d.verdict == "new_events" and "insufficient_data" not in d.also, d.reasons
    assert d.departure.status == "insufficient_data"
    assert d.departure.failed.name == "departs_from_range_baseline"
    ne = d.new_events
    assert ne.significant and ne.first_ts_ms == 13 * M and ne.p_clustered < 1e-4
    assert [c.name for c in ne.conditions] == [
        "history_absent_as_zero",
        "sibling_through_history",
        "enough_history",
    ] and all(c.met for c in ne.conditions)
    text = next(r for r in d.reasons if r.startswith("new events"))
    assert "at or before" in text and "not dated within the range" in text
    assert any(v["source"] == "special_cause" and v["finding"] == text for v in d.variation)


def test_new_events_needs_the_absence_read_as_zero_and_enough_history():
    """The claim's conditions (principle 19): a series merely missing from its history (no
    sibling: history_zero_steps 0) is unknown, not new (no claim at all); one present there with
    events, a sibling covering under half the history window, or too few history steps per
    judged step make it insufficient, never special cause."""
    y = np.r_[np.zeros(13), [9.0, 14, 12, 13, 13], np.zeros(4)]
    assert _new(y).significant
    assert _new(y, zero=0) is None  # absent with no sibling: no history of zeros
    ts = np.arange(y.size, dtype=np.int64) * M
    d = diagnose(ts, y, M, np.arange(y.size) < 13, None, events_scale=1.0)
    assert d.new_events is None and d.verdict == "insufficient_data"
    events = np.zeros(720)
    events[100] = 3
    present = _new(y, zero=600, hist_y=events)
    assert present.status == "insufficient_data"
    assert present.failed.name == "history_absent_as_zero"
    gappy = _new(y, window=2000)
    assert gappy.failed.name == "sibling_through_history" and "720 of 2000" in gappy.failed.observed
    short = _new(y, n_hist=360)
    assert short.failed.name == "enough_history" and "requires 666" in short.failed.observed
    wide = _new(np.r_[np.zeros(16), np.full(16, 3.0)], n_base=16)  # 16 judged steps: 1184
    assert wide.failed.name == "enough_history"


def test_a_counter_born_at_the_range_start_is_new_with_its_onset_before_the_judged_window():
    """A counter truly 0 before the range (its sibling reporting), born at the range's start at
    a steady rate: the claim "new" is true. The dated departure does not see a change in the
    range (none happened there); new_events does, with its first event in the range's baseline:
    onset at or before it, never dated in the judged window."""
    rng = np.random.default_rng(4)
    y = rng.poisson(1.0, 22).astype(float)
    ts = np.arange(22, dtype=np.int64) * M
    d = diagnose(
        ts, y, M, np.arange(22) < 13, None, events_scale=1.0, history=ZERO_HISTORY,
        history_zero_steps=720, history_window_steps=720,
    )  # fmt: skip
    assert d.new_events.significant and d.new_events.first_ts_ms < 13 * M
    assert d.verdict == "new_events", d.reasons
    assert d.departure is None or not d.departure.significant


def _new_rate(rng, make, trials, n_base=13, n_judged=9, n_hist=720):
    """Shares of `trials` flagged new_events (special cause) and insufficient: `make(rng)` gives
    (history, range) counts; the counter is absent from its history (read as 0, the sibling
    reporting) only when the history holds no event, else present (no claim)."""
    special = insufficient = 0
    for _ in range(trials):
        h, r = make(rng)
        if h.sum() > 0:
            continue  # the counter existed in its history: present, nothing read as 0
        ne = _new(np.asarray(r, float), n_base, n_hist)
        if ne is not None:
            special += ne.significant
            insufficient += ne.status == "insufficient_data"
    return special / trials, insufficient / trials


def _all_along(kind, params, n_hist, n, trials):
    """`make` for `_new_rate`: `trials` series of one stationary process over history + range
    (drawn at once on the first call)."""
    ys: list = []

    def make(rng):
        if not ys:
            ys.extend(_null(rng, kind, params, trials, n_hist + n)[::-1])
        y = ys.pop()
        return y[:n_hist], y[n_hist:]

    return make


#: rare stationary episodes (mean length, share of steps in one, Poisson errors per step):
#: about one episode per 720 steps, so the history often holds none and the claim is tested
RARE_EPISODES = [(3, 3 / 720, 5.0), (5, 5 / 720, 2.0), (5, 5 / 720, 10.0), (9, 9 / 720, 3.0)]


def test_a_rare_episodic_process_all_along_is_seldom_new():
    """Behaviour (one seed) of the calibration below."""
    rng = np.random.default_rng(2)
    special, _ = _new_rate(rng, _all_along("episodes", RARE_EPISODES[3], 720, 22, 1_000), 1_000)
    assert special <= 0.02


@pytest.mark.calibration
@pytest.mark.parametrize("params", RARE_EPISODES)
def test_new_events_false_alarms_under_a_rare_process_all_along(params):
    """Calibration (1qnq): one stationary error process in rare episodes (shorter than the
    judged window, the clustered model's assumption) running through history and range; its
    counter is absent from the history when no episode fell there, and "new" is then wrong.
    Bound (enough_history, >= 74 history steps per judged step): <= 2J/(eH) <= 1% whatever
    the test; measured with 720 history steps, 13 / 9 (10k trials): 0.38-0.58%. Under the
    departure calibrations' nulls (NULLS) run through history and range the history almost
    never lacks an event: 0-0.1% (4k trials)."""
    rng = np.random.default_rng(zlib.crc32(repr(("new fa", params)).encode()))
    special, _ = _new_rate(rng, _all_along("episodes", params, 720, 22, 10_000), 10_000)
    assert special <= 0.01, special


@pytest.mark.calibration
@pytest.mark.parametrize(
    "params", [(5, 5 / 1200, 3.0), (16, 16 / 1200, 2.0), (16, 16 / 1200, 10.0)]
)
def test_new_events_false_alarms_on_a_wide_judged_window(params):
    """Calibration (1qnq): the same at 16 / 16 judged steps: enough_history needs 1184 history
    steps (with 720: 0 special, 1-1.15% insufficient), so with 1200 (10k trials: 0.43-0.53%)."""
    rng = np.random.default_rng(zlib.crc32(repr(("new fa16", params)).encode()))
    special, _ = _new_rate(
        rng, _all_along("episodes", params, 1200, 32, 10_000), 10_000, 16, 16, 1200
    )
    assert special <= 0.01, special


@pytest.mark.calibration
@pytest.mark.parametrize("mu", [0.02, 0.05, 0.2])
def test_a_series_all_along_with_a_missing_history_is_never_new(mu):
    """Calibration (1qnq): a series that existed all along at a low rate (Poisson), its history
    window missing (no row and no sibling: unknown, not 0) or present with its events: the
    claim is never made (structural: history_zero_steps 0 means no history of zeros)."""
    rng = np.random.default_rng(zlib.crc32(repr(("new missing", mu)).encode()))
    flagged = 0
    for _ in range(2_000):
        y = rng.poisson(mu, 742).astype(float)
        ne = _new(y[720:], zero=0, hist_y=y[:720])  # present (or missing): nothing read as 0
        ts = np.arange(22, dtype=np.int64) * M
        d = diagnose(ts, y[720:], M, np.arange(22) < 13, None, events_scale=1.0)  # missing
        flagged += ne is not None or d.new_events is not None or d.verdict == "new_events"
    assert flagged == 0


@pytest.mark.calibration
@pytest.mark.parametrize(
    ("name", "make", "power"),
    [
        ("burst", lambda r: (np.zeros(720), np.r_[np.zeros(13), r.poisson(10.0, 5), np.zeros(4)]),
         0.95),
        ("burst x3", lambda r: (np.zeros(720), np.r_[np.zeros(13), r.poisson(3.0, 5), np.zeros(4)]),
         0.95),
        ("steady 1", lambda r: (np.zeros(720), np.r_[np.zeros(13), r.poisson(1.0, 9)]), 0.95),
        ("steady 0.5", lambda r: (np.zeros(720), np.r_[np.zeros(13), r.poisson(0.5, 9)]), 0.85),
        ("born at the range start, 1", lambda r: (np.zeros(720), r.poisson(1.0, 22)), 0.95),
        ("born at the range start, 0.3", lambda r: (np.zeros(720), r.poisson(0.3, 22)), 0.5),
    ],
)  # fmt: skip
def test_new_events_power(name, make, power):
    """Calibration (1qnq): errors on a counter absent from its 720 history steps (its sibling
    reporting), 13 range baseline steps: a burst of 5 steps (Poisson 10 / 3), a steady rate
    over the 9 judged steps, or a steady rate from the range's start (the claim is true; the
    departure cannot date it). The dated departure reads 0 special on all of them on 13 range
    steps (aa6ad8a); new_events (1k trials): bursts 100% / 100%, steady 100% / 91.7%, from the
    range's start 98.2% / 62.9% (0% insufficient)."""
    rng = np.random.default_rng(zlib.crc32(repr(("new power", name)).encode()))
    special, _ = _new_rate(rng, make, 1_000)
    assert special >= power, special


def _with_profile(rng, params, n_base, n_judged, trials, hours=168):
    """Share flagged at 0.01 with the operating profile's spread: hourly sums of `hours` h of
    the same 1m process (a week: fewer than the profile's 30 days, so a wider bound)."""
    n = n_base + n_judged
    ts = np.arange(n, dtype=np.int64) * M
    base = np.arange(n) < n_base
    hts = np.arange(-hours, 0, dtype=np.int64) * 3_600_000
    hits = 0
    for _ in range(trials):
        y = _null(rng, "nb", params, 1, n)[0]
        prof = _null(rng, "nb", params, hours, 60).sum(axis=1)
        dep = departure_from_zero(
            ts, y, base, 1.0, step_ms=M, profile_counts=(hts, prof, 3_600_000)
        )
        hits += dep is not None and dep.p_clustered < 0.01
    return hits / trials


@pytest.mark.calibration
@pytest.mark.parametrize("params", [(0.2, None), (0.3, 0.1), (0.5, 0.2), (2.0, 0.05)])
def test_profile_departure_false_alarms(params):
    """Calibration (mfox): no change, the profile's hourly counts from the same iid process:
    the clustered model on the profile's spread stays at or below the nominal 1% (measured, 5k
    trials: 0.02-0.06%)."""
    rng = np.random.default_rng(int(params[0] * 1000) + 5)
    assert _with_profile(rng, params, 13, 9, 5_000) <= 0.01


@pytest.mark.parametrize(("a", "b", "p"), [(5, 3, 0.4), (30, 10, 0.2), (1, 0, 0.3), (12, 40, 0.5)])
def test_binom_tail_matches_the_binomial_at_integers(a, b, p):
    from telemetry_nerd.analysis.stats import binom_tail

    assert binom_tail(a, b, p) == pytest.approx(binom_sf(a, a + b, p), rel=1e-9)
    assert binom_tail(a + 0.5, b, p) <= binom_tail(a, b, p)  # monotone between integers


# eh0f: exactly constant segments (zero within-segment variance) -----------------------------
def _exact(y, n_base=None, **kw):
    y = np.asarray(y, float)
    ts = np.arange(y.size, dtype=np.int64) * M
    n_base = y.size // 2 if n_base is None else n_base
    return diagnose(ts, y, M, np.arange(y.size) < n_base, None, **kw)


def _held_bound(starts, before, run=8):
    return starts / (math.e * (before + run - 1))


@pytest.mark.parametrize("lo, hi", [(0.0, 5.0), (3.0, 5.0), (5.0, 3.0)])
def test_a_noiseless_step_is_an_exact_shift_its_source_on_the_held_level_bound(lo, hi):
    # eh0f's repro: 30 x lo then 30 x hi read insufficient_data + drifting, no shift. The
    # readings changed (exact, p = 0 under the typical model); 09qv.8: a level changing at
    # random times, rare enough that 30 readings saw none, changes in 30 judged readings with
    # P <= 23 / (e 37): undetermined, not special cause
    d = _exact(np.r_[np.full(30, lo), np.full(30, hi)])
    assert d.verdict == "undetermined" and d.also == [], d.reasons
    (s,) = d.shifts
    assert s.exact and s.index == 30 and s.delta == hi - lo and s.interval == (hi - lo, hi - lo)
    assert s.held and s.p == 0 and s.p_cautious == pytest.approx(_held_bound(23, 30))
    assert d.model == "step" and d.shifted_from is None
    assert "drifting" not in d.also and "insufficient_data" not in d.also
    assert any("exact" in r and "no noise model" in r for r in d.reasons), d.reasons
    assert [v["source"] for v in d.variation if "level shift" in v["finding"]] == ["undetermined"]
    # the exact level model does not state the same change again
    assert not any(r.startswith("exact level change") for r in d.reasons), d.reasons
    held = next(c for c in d.conditions if c.name == "noise_within_segments")
    assert held.met is False


@pytest.mark.parametrize("lo, hi", [(0.0, 5.0), (5.0, 3.0)])
def test_a_noiseless_step_after_a_long_constant_baseline_is_a_level_shift(lo, hi):
    # 600 readings held, then a change in 20 judged readings: 13 / (e 607) < 1%
    d = _exact(np.r_[np.full(600, lo), np.full(20, hi)], n_base=600)
    assert d.verdict == "level_shifted" and d.also == [], d.reasons
    (s,) = d.shifts
    assert s.exact and s.p_cautious == pytest.approx(_held_bound(13, 600)) and s.p_cautious < 0.01
    assert d.shifted_from == 600
    # a change inside the baseline could be anywhere in the range: S counts every reading
    d = _exact(np.r_[np.full(300, lo), np.full(320, hi)], n_base=600)
    assert d.verdict == "undetermined", d.reasons
    assert d.shifts[0].p_cautious == pytest.approx(_held_bound(620 - 16 + 1, 300))


def test_a_noiseless_staircase_has_every_step():
    d = _exact(np.r_[np.full(20, 1.0), np.full(20, 2.0), np.full(20, 4.0)])
    assert d.verdict == "undetermined" and "drifting" not in d.also, d.reasons
    assert [(s.index, s.delta, s.exact) for s in d.shifts] == [(20, 1.0, True), (40, 2.0, True)]
    # Bonferroni over the two shifts; the second's hold is its own segment
    assert [s.p_cautious for s in d.shifts] == pytest.approx(
        [min(1, _held_bound(2 * 45, 20)), _held_bound(2 * 23, 20)]
    )


def test_a_sample_and_hold_gauge_is_not_an_exact_step():
    # 09qv.8: refreshed every 10 steps, a 30 / 30 step is 3 then 3 readings: exact_steps does not
    # apply (refresh_finer_than_segments), and no change is claimed from 6 readings
    y = np.r_[np.full(30, 3.0), np.full(30, 5.0)]
    d = _exact(y, series_interval_ms=10 * M)
    cond = next(c for c in d.conditions if c.name == "refresh_finer_than_segments")
    assert cond.met is False and "3 readings" in cond.observed, cond
    assert "sample_and_hold" in d.caveats
    assert d.verdict != "level_shifted" and not any(s.exact for s in d.shifts), d.reasons


def test_a_refresh_period_seen_in_the_data_counts_readings():
    # a gauge refreshed every 12 steps (values change only on that lattice): its readings
    rng = np.random.default_rng(4)
    y = np.repeat(rng.normal(size=20), 12)
    d = _exact(y)
    assert "sample_and_hold" in d.caveats


def test_a_constant_series_stays_stable_without_a_shift():
    d = _exact(np.full(60, 3.0))
    assert d.verdict == "stable" and d.shifts == [] and d.model == "none", d.reasons


def test_a_quantised_staircase_with_a_flicker_is_still_exact():
    # a +-1 flicker on a coarse grid: the CUSUM test misses the staircase, the exact model holds
    y = np.r_[np.full(20, 1.0), np.full(20, 2.0), np.full(20, 4.0)]
    y[[5, 30, 50]] = [2.0, 1.0, 3.0]
    d = _exact(y)
    assert d.verdict == "undetermined", d.reasons  # the held-level bound (60 readings)
    assert [(s.index, s.delta, s.exact, s.flickers) for s in d.shifts] == [
        (20, 1.0, True, 2), (40, 2.0, True, 2),
    ]  # fmt: skip
    assert any("flicker" in r for r in d.reasons)


def test_a_flicker_the_cusum_test_resolves_is_judged_by_the_held_level_model():
    # one flicker gives the changepoint test a variance (its shift, with a p, is the typical
    # model's), but the segments still hold their levels (robust sigma 0): 09qv.8, the label
    # rests on the held-level bound, as an exact step's
    y = np.r_[np.zeros(30), np.full(30, 5.0)]
    y[10] = 1.0
    d = _exact(y)
    assert d.verdict == "undetermined", d.reasons
    (s,) = d.shifts
    assert not s.exact and s.held and s.index == 30 and s.p < 0.01
    assert s.p_cautious == pytest.approx(_held_bound(23, 30))
    # after a long held baseline it is special cause
    y = np.r_[np.zeros(600), np.full(20, 5.0)]
    y[10] = 1.0
    d = _exact(y, n_base=600)
    assert d.verdict == "level_shifted", d.reasons


@pytest.mark.parametrize("seed", range(5))
def test_a_noisy_step_is_unchanged_by_the_exact_model(seed):
    t = np.arange(N)
    d = run(noise(seed) + np.where(t >= 1000, 2.0, 0.0))
    (s,) = d.shifts
    assert not s.exact and s.p_cautious < 0.01 and s.interval[0] < s.interval[1]


@pytest.mark.parametrize("seed", range(5))
def test_low_rate_integer_counts_are_not_exact_steps(seed):
    # sporadic events (mostly 0, isolated 1s and 2s) are not piecewise constant
    y = np.random.default_rng(seed).poisson(0.3, N).astype(float)
    d = run(y)
    assert not any(s.exact for s in d.shifts)


@pytest.mark.filterwarnings("error")
def test_an_exact_step_confirms_no_period_from_its_empty_residual():
    # exact steps leave a residual with no variance: no power, so no red-noise-confirmed period
    # (a 0/0 power once read as fap 0)
    d = run(np.where(np.arange(N) >= 1000, 5.0, 3.0))
    # 1000 held readings, then a change in 720 judged ones: the held-level bound 713 / (e 1007)
    assert d.verdict == "undetermined" and d.also == [] and d.peaks == [], d.reasons


# 09qv.7 / 09qv.8: noise models off their design point ----------------------------------------
# Trials per null: a 1% design rate has a 99% Monte Carlo upper bound of ~2.3% at 400 trials
MC_BOUND = 0.025


def _rates(make, kind, n, trials, seed=11):
    from tests.unit.marginal_sim import findings, run

    rng = np.random.default_rng(seed)
    counts: dict[str, int] = {}
    shifted = 0
    for _ in range(trials):
        d = run(make(kind, rng, n))
        for f in findings(d):
            counts[f] = counts.get(f, 0) + 1
        shifted += bool({"level_shifted", "transient"} & {d.verdict, *d.also})
    return {k: v / trials for k, v in counts.items()}, shifted / trials


def test_a_lognormal_no_change_series_is_not_out_of_control():
    """Behaviour (one seed) of the calibration below: master's chart read 46% of these special
    cause (normal-rate detectors on a skewed marginal)."""
    from tests.unit.marginal_sim import null, run

    d = run(null("lognormal1", np.random.default_rng(2), 480))
    assert d.chart.marginal == "baseline_ranks", d.chart.conditions
    assert any(c.name == "marginal_near_normal" and c.met is False for c in d.conditions)
    assert d.chart.in_control, d.chart.detectors


def test_a_rounded_wandering_series_is_not_a_level_shift():
    """Behaviour (one seed) of the calibration below: a value wandering below its resolution
    reads as rare clean shifts; the segments hold their levels, so the held-level bound
    decides (master: special cause)."""
    from tests.unit.marginal_sim import null, run

    for seed in range(40):
        d = run(null("rar0.97_0.3", np.random.default_rng(seed), 120))
        if d.shifts:
            break
    assert d.shifts and all(s.held for s in d.shifts), d.reasons
    assert "level_shifted" not in [d.verdict, *d.also], d.reasons


@pytest.mark.calibration
@pytest.mark.parametrize("n", [120, 480])
@pytest.mark.parametrize(
    "kind", ["t3", "lognormal1", "poisson1", "poisson3", "round1", "hold10"]
)  # fmt: skip
def test_the_control_chart_on_non_normal_nulls(kind, n):
    """09qv.7: no-change series whose marginal is heavy-tailed, skewed or coarse (half baseline,
    400 seeds). Master's chart, its detectors at normal rates, read special cause in (n 120 /
    480): t3 8.7% / 83%, lognormal(1) 47% / 100%, Poisson(3) 1.5% / 0.7%, a gauge refreshed
    every 10 steps 7% / 98.5%; now <= 1% for each. marginal_near_normal moves them to the
    distribution-free detectors, the held gauge to one point per reading; the chart's
    special-cause share stays under the 1% design level (Monte Carlo bound)."""
    from tests.unit.marginal_sim import null

    rates, _ = _rates(null, kind, n, 400)
    assert rates.get("spc", 0) <= MC_BOUND, rates


@pytest.mark.calibration
@pytest.mark.parametrize("n", [120, 480])
@pytest.mark.parametrize(
    "kind", ["rar0.9_0.3", "rar0.97_0.3", "rar0.9_0.5", "rar0.6_0.3", "hold10"]
)
def test_level_shifts_on_rounded_wandering_and_held_nulls(kind, n):
    """09qv.8: rounded AR(1) (a value wandering below the resolution, as test_exact_level's
    nulls) and sample-and-hold gauges. Master labelled level shifts (exact or CUSUM, special
    cause) in 15-44% of the rounded series at n 120 (15-47% at 480): segments held at their levels gave the
    CUSUM test a sigma from a few flickers. The held-level bound keeps shifts under the 1%
    design level (Monte Carlo bound)."""
    from tests.unit.marginal_sim import null

    rates, shifted = _rates(null, kind, n, 400)
    assert rates.get("shift", 0) <= MC_BOUND and shifted <= MC_BOUND, (rates, shifted)


@pytest.mark.calibration
@pytest.mark.parametrize(
    ("kind", "n", "shift_power", "spc_power"),
    [
        ("step1_normal", 120, 0.7, 0.35), ("step1_normal", 480, 0.95, 0.95),
        ("step0.5_normal", 480, 0.6, 0.3), ("step2_t3", 120, 0.8, 0.8),
        ("step1_t3", 480, 0.75, 0.9), ("step1_ar7", 480, 0.6, 0.25), ("poisx2", 120, 0.85, 0.85),
        ("poisx1.5", 480, 0.9, 0.95), ("lnx3", 120, 0.35, 0.5), ("lnx2", 480, 0.6, 0.75),
    ],
)  # fmt: skip
def test_power_on_change_scenarios(kind, n, shift_power, spc_power):
    """What 09qv.7 / 09qv.8 cost on changes in the judged half (200 seeds): the share labelled
    a level shift or transient is unchanged (the changepoint test decides it); the chart's
    special-cause share, before -> after: a 1 sigma step on normal noise 47% -> 43% (n 120),
    100% (480); 2 sigma on t3 99.5% -> 93.5% (120), 1 sigma on t3 41.5% -> 12.5% (120), 100% ->
    95.5% (480); Poisson 3 -> 6 99% -> 97.5% (120), 3 -> 4.5 63.5% -> 18% (120), 100% -> 99.5%
    (480); lognormal median x2 98.5% -> 14.5% (120; master's chart flagged 47% of lognormal
    nulls), 100% -> 83.5% (480).
    The cost falls on short heavy-tailed or coarse baselines, where the normal-rate detectors'
    alarms were mostly false."""
    from tests.unit.marginal_sim import change

    rates, shifted = _rates(change, kind, n, 200)
    assert shifted >= shift_power and rates.get("spc", 0) >= spc_power, (rates, shifted)
