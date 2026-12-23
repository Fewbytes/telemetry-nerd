"""Acceptance: synthetic series with known structure get the right verdict (seeded)."""

import zlib

import numpy as np
import pytest

from telemetry_nerd.analysis.diagnostics import departure_from_zero, diagnose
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


def test_a_calm_baseline_is_not_flagged():
    d = run(noise(6))
    assert "baseline_not_calm" not in d.caveats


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


def test_round4_burst_is_undetermined_under_clustered_events():
    """Round-4 payment shape (0vg7): 61 errors in a 5-step burst that ends inside the judged
    window, after 13 zero steps. Poisson p = (9/22)^61 ~ 2e-24; allowing clustered errors with
    the judged steps' own dispersion (the only error counts there are) the burst is ~4.7
    independent clusters and p = (9/22)^4.7 ~ 0.015 >= 0.01: undetermined, the Poisson p shown
    as context, never labelled a level shift."""
    d = zero_base(BURST)
    dep = d.departure
    assert dep is not None and dep.events == 61
    assert (dep.n_baseline, dep.n_judged, dep.index) == (13, 9, 14)
    assert dep.p == pytest.approx((9 / 22) ** 61)
    assert dep.dispersion_source == "judged" and dep.dispersion_sibling is None
    assert dep.clusters == pytest.approx(61 / dep.dispersion)
    assert dep.p_clustered == pytest.approx((9 / 22) ** dep.clusters)
    assert 0.01 < dep.p_clustered < 0.02 and dep.p < 1e-20
    assert dep.status == "undetermined" and not dep.significant
    assert dep.mean == pytest.approx(61 / 9) and dep.interval[0] < dep.mean < dep.interval[1]
    assert "level_shifted" not in [d.verdict, *d.also] and d.verdict != "stable", d.reasons
    und = [v for v in d.variation if v["source"] == "undetermined" and "departure" in v["finding"]]
    assert und and "under a Poisson model" in und[0]["finding"]
    assert "allowing clustered events" in und[0]["finding"]
    assert not [v for v in d.variation if v["source"] == "special_cause"]


def test_a_longer_zero_baseline_decides_the_round4_burst():
    """The same burst after 40 zero steps instead of 13: D is the judged steps' own (unchanged),
    but ~4.7 clusters all landing in the last 9 of 49 steps is now unlikely under no change."""
    y = np.r_[np.zeros(41), BURST[14:]]
    dep = zero_base(y, n_base=40).departure
    assert dep.dispersion_source == "judged" and dep.n_baseline == 40
    assert dep.p_clustered == pytest.approx((9 / 49) ** dep.clusters)
    assert dep.status == "special_cause"


def test_round4_burst_with_a_quiet_sibling_stays_undetermined():
    """A steady live sibling (requests, ~13/step, under-dispersed) shows no traffic burstiness:
    it only raises D, never lowers it below the errors' own: errors can cluster beyond their
    traffic (retries), so the label still rests on the judged steps' D."""
    ts = np.arange(BURST.size, dtype=np.int64) * M
    sib = 13.0 + np.random.default_rng(4).normal(scale=1.5, size=ts.size).round()
    d = zero_base(BURST, sibling=(ts, sib))
    dep = d.departure
    assert dep.dispersion_sibling is not None and dep.dispersion_sibling < 1
    assert dep.dispersion_source == "judged" and dep.status == "undetermined"


def test_a_poisson_burst_after_a_zero_baseline_departs_under_both_models():
    """A clean departure: from step 16 on, Poisson(5) events every step, sibling traffic
    Poisson too. The judged steps' own dispersion is ~1, so both models agree: special cause,
    a level shift, both p values stated."""
    rng = np.random.default_rng(7)
    y = np.r_[np.zeros(16), rng.poisson(5.0, 16).astype(float)]
    ts = np.arange(y.size, dtype=np.int64) * M
    sib = rng.poisson(40.0, y.size).astype(float)
    d = zero_base(y, n_base=16, sibling=(ts, sib))
    dep = d.departure
    assert dep.dispersion < 2.5 and dep.dispersion_sibling is not None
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
    dep = zero_base(y, n_base=16, sibling=(ts, sib)).departure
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
    assert dep.p_clustered >= dep.p
    assert any("mostly-zero baseline" in v["finding"] for v in d.variation)


def test_a_sustained_rise_over_sporadic_errors_is_a_level_shift():
    """Sporadic errors (Poisson 0.2 / step) for 30 steps, then Poisson 2 / step: the baseline
    is mostly zero (no chart, no excursion scale) and the rise is labelled under both models."""
    rng = np.random.default_rng(11)
    y = np.r_[rng.poisson(0.2, 30), rng.poisson(2.0, 30)].astype(float)
    d = zero_base(y, n_base=30)
    dep = d.departure
    assert d.chart.mode == "insufficient_data" and "over half" in d.chart.reason
    assert dep is not None and dep.baseline_events > 0 and dep.dispersion_baseline is not None
    assert dep.status == "special_cause", dep.describe()
    assert "level_shifted" in [d.verdict, *d.also], d.reasons
    sp = [v for v in d.variation if v["source"] == "special_cause" and "mostly-zero" in v["finding"]]  # fmt: skip
    assert sp and "both models" in sp[0]["finding"]


def test_sporadic_errors_at_an_unchanged_rate_are_not_a_departure():
    rng = np.random.default_rng(5)
    y = rng.poisson(0.3, 60).astype(float)
    d = zero_base(y, n_base=30)
    assert d.departure is not None and d.departure.status == "common_cause"
    assert "level_shifted" not in [d.verdict, *d.also], d.reasons


def _two_rate(rng, mu, size, n_base, n_judged, trials, rise=1.0):
    """Share of `trials` series (iid Poisson when size is None, else negative binomial with
    variance mu + mu^2 / size) with the judged mean mu x rise, in which each model flags a
    departure at 0.01 from a mostly-zero baseline (any baseline the test takes)."""
    n = n_base + n_judged
    ts = np.arange(n, dtype=np.int64) * M
    base = np.arange(n) < n_base
    mus = np.r_[np.full(n_base, mu), np.full(n_judged, mu * rise)]
    poisson = clustered = 0
    for _ in range(trials):
        if size is None:
            y = rng.poisson(mus).astype(float)
        else:
            y = rng.negative_binomial(size, size / (size + mus)).astype(float)
        dep = departure_from_zero(ts, y, base, 1.0, step_ms=M)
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
def test_sparse_departure_false_alarms(mu, size, n_base, n_judged):
    """Calibration (rfv): no change, sporadic events, Poisson or clustered (negative binomial).
    The clustered model the label rests on stays at or below the nominal 1%; under a Poisson
    null so does the exact Poisson model (conditional tests are conservative on discrete
    counts)."""
    rng = np.random.default_rng(int(mu * 1000) + n_base + (0 if size is None else 7))
    pois, clus = _two_rate(rng, mu, size, n_base, n_judged, 10_000)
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
    judged over 30 steps, is detected under the clustered model (measured, 2000 trials: Poisson
    x10 100%, x5 85%; negative binomial size 2 x10 99%, size 0.5 (D ~ 1.6 -> 7) x10 76%: heavy
    clustering costs power, the price of the cautious model)."""
    rng = np.random.default_rng(int(rise * 10) + (0 if size is None else 3))
    _, clus = _two_rate(rng, mu, size, 30, 30, 2_000, rise)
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
    """n5i0: undetermined on the judged steps' own dispersion is what a longer baseline decides."""
    dep = _burst_dep()
    assert dep.status == "undetermined" and dep.dispersion_source == "judged"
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
    but the burst landing in the last 9 of 742 steps is special cause (n5i0)."""
    dep = _burst_dep(_history(np.zeros(720)))
    assert dep.spread_history is None and dep.dispersion_source == "judged"
    assert dep.zero_baseline and dep.n_baseline == 733
    assert dep.p_clustered == pytest.approx((9 / 742) ** dep.clusters)
    assert dep.status == "special_cause"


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
    assert dep.dispersion_source in ("judged", "baseline") and dep.status == "common_cause"
    text = dep.describe()
    assert "720 earlier steps of history were not used" in text and "higher rate" in text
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
def test_thin_history_without_a_spread_counts_the_judged_events_as_one_cluster():
    """t9he: 2 h of history with no errors before the round-4 burst give no spread (no cluster
    to estimate one on) and too short a baseline to show an episode as long as the judged
    window is rare: the burst is one cluster, undetermined, with a longer baseline to ask for.
    The same zeros over 12 h decide it (`test_an_all_zero_history_is_a_longer_zero_baseline`)."""
    dep = _burst_dep(_history(np.zeros(120), 120))
    assert dep.thin_history and dep.n_history == 120 and dep.spread_history is None
    assert dep.dispersion_source == "judged" and dep.dispersion == dep.events
    assert dep.clusters == 1.0 and dep.status == "undetermined" and dep.needs_longer_baseline
    assert "the judged events taken as one cluster" in dep.describe()
    long = _burst_dep(_history(np.zeros(720)))
    assert not long.thin_history and long.status == "special_cause"
    sparse = _burst_dep(_history(np.random.default_rng(1).poisson(0.2, 120), 120))
    assert not sparse.thin_history and sparse.dispersion_source == "history"  # a spread: used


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
    0.1-0.65% under the iid nulls, 0-0.24% under the episode nulls); under the episode nulls the
    range alone does not (n5i0: measured 0.6-2.2% at 13 / 9)."""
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
    trials: up to 1.65% false alarms at 0.01, over 1% in 9 of the 24 cases). Thin history counts
    the judged events as one cluster: at or below the nominal 1% (measured: 0 in every case)."""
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
    4.7% false alarms at 0.01, with the check 0.9% / 3.05%."""
    rng = np.random.default_rng(int(lo * 1000 + hi * 100 + before))

    def h_fn(r):
        return np.r_[r.poisson(lo, 720 - before), r.poisson(hi, before + 22)].astype(float)

    assert _history_check_rate(rng, h_fn, 2_000) >= power


@pytest.mark.calibration
@pytest.mark.parametrize(
    ("params", "power_without", "power"),
    [((0.2, None), 0.02, 0.98), ((0.3, 1.0), 0.05, 0.95), ((0.3, 0.3), 0.06, 0.9)],
)
def test_history_departure_power(params, power_without, power):
    """Calibration (mfox): a short burst (5 steps, Poisson 10 errors each) right after a
    13-step sparse baseline, judged over 9 steps. On the range alone the judged steps' own D
    (the burst's) leaves it undetermined almost always (measured 0.5-2.2%); with 720 steps of
    history the spread is the history's and the burst is special cause (measured 98.6-99.7%;
    98.35-99.25% since the history's self-check, hczp, sets a few fair histories aside)."""
    rng = np.random.default_rng(int(params[0] * 100) + (0 if params[1] is None else 9))
    with_h, without = _with_history(rng, "nb", params, 720, 13, 9, 2_000, burst=(5, 10.0))
    assert without <= power_without and with_h >= power, (with_h, without)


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
def _exact(y):
    y = np.asarray(y, float)
    ts = np.arange(y.size, dtype=np.int64) * M
    return diagnose(ts, y, M, np.arange(y.size) < y.size // 2, None)


@pytest.mark.parametrize("lo, hi", [(0.0, 5.0), (3.0, 5.0), (5.0, 3.0)])
def test_a_noiseless_step_is_an_exact_level_shift(lo, hi):
    # the bead's repro: 30 x lo then 30 x hi read insufficient_data + drifting, no shift
    d = _exact(np.r_[np.full(30, lo), np.full(30, hi)])
    assert d.verdict == "level_shifted" and d.also == [], d.reasons
    (s,) = d.shifts
    assert s.exact and s.index == 30 and s.delta == hi - lo and s.interval == (hi - lo, hi - lo)
    assert d.model == "step" and d.shifted_from == 30
    assert "drifting" not in d.also and "insufficient_data" not in d.also
    assert any("exact" in r and "no noise model" in r for r in d.reasons), d.reasons


def test_a_noiseless_staircase_has_every_step():
    d = _exact(np.r_[np.full(20, 1.0), np.full(20, 2.0), np.full(20, 4.0)])
    assert d.verdict == "level_shifted" and "drifting" not in d.also, d.reasons
    assert [(s.index, s.delta, s.exact) for s in d.shifts] == [(20, 1.0, True), (40, 2.0, True)]


def test_a_constant_series_stays_stable_without_a_shift():
    d = _exact(np.full(60, 3.0))
    assert d.verdict == "stable" and d.shifts == [] and d.model == "none", d.reasons


def test_a_quantised_staircase_with_a_flicker_is_still_exact():
    # a +-1 flicker on a coarse grid: the CUSUM test misses the staircase, the exact model holds
    y = np.r_[np.full(20, 1.0), np.full(20, 2.0), np.full(20, 4.0)]
    y[[5, 30, 50]] = [2.0, 1.0, 3.0]
    d = _exact(y)
    assert d.verdict == "level_shifted", d.reasons
    assert [(s.index, s.delta, s.exact, s.flickers) for s in d.shifts] == [
        (20, 1.0, True, 2), (40, 2.0, True, 2),
    ]  # fmt: skip
    assert any("flicker" in r for r in d.reasons)


def test_a_flicker_the_cusum_test_resolves_keeps_its_tested_shift():
    # one flicker gives the changepoint test a variance: its shift (with a p) stands
    y = np.r_[np.zeros(30), np.full(30, 5.0)]
    y[10] = 1.0
    d = _exact(y)
    assert d.verdict == "level_shifted", d.reasons
    (s,) = d.shifts
    assert not s.exact and s.index == 30 and s.p_cautious < 0.01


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
    assert d.verdict == "level_shifted" and d.also == [] and d.peaks == [], d.reasons
