"""The count chart show(mark='spc') draws for an event-count series whose baseline is all or
mostly zero (bead i9wz): events per step, the baseline rate and an exact upper limit per judged
step under the departure test's two models, with the departure's own dispersion D."""

from __future__ import annotations

import asyncio

import numpy as np
import pytest

from telemetry_nerd.analysis.count_chart import count_chart, upper_limit
from telemetry_nerd.analysis.diagnostics import departure_from_zero, diagnose
from telemetry_nerd.analysis.stats import binom_tail

M = 60_000


def _sparse(y, n_base, history=None):
    ts = np.arange(y.size, dtype=np.int64) * M
    return ts, diagnose(
        ts, y, M, np.arange(y.size) < n_base, None, events_scale=1.0, history=history
    )


def test_upper_limit_is_the_largest_count_the_exact_test_keeps():
    for b, share, alpha, d in [(5, 1 / 31, 1e-3, 1.0), (0, 1 / 61, 1e-4, 1.0), (12, 0.02, 1e-3, 4.0)]:  # fmt: skip
        u = upper_limit(b, share, alpha, d)
        assert binom_tail(max(1.0, u / d), b / d, share) >= alpha or u == 0
        assert binom_tail(max(1.0, (u + 1) / d), b / d, share) < alpha
    # all-zero baseline, Poisson: p = s^a, so the limit is floor(log alpha / log s)
    assert upper_limit(0, 1 / 61, 1e-4) == 2  # (1/61)^2 = 2.7e-4 >= 1e-4 > (1/61)^3
    assert upper_limit(0, 1 / 1001, 0.01) == 0  # one event after 1000 empty steps is a signal


def test_a_sustained_rise_over_sporadic_errors_draws_a_count_chart():
    """Poisson 0.2 / step for 30 steps, then 5 / step: no MAD envelope; the count chart uses
    the departure's D and B, its limits are per judged step only, and a step above the
    clustered limit is a special cause (one seed: the behaviour, not the rate). 720 steps of
    history at the baseline's rate give the clean spread the clustered model needs (gfs3)."""
    rng = np.random.default_rng(11)
    y = np.r_[rng.poisson(0.2, 30), rng.poisson(5.0, 30)].astype(float)
    hist = (np.arange(-720, 0, dtype=np.int64) * M, rng.poisson(0.2, 720).astype(float))
    _, d = _sparse(y, 30, hist)
    dep = d.departure
    assert d.chart.mode == "insufficient_data" and dep is not None
    cc = count_chart(dep)
    assert cc.alpha_step == pytest.approx(0.01 / 30)
    assert np.all(np.isnan(cc.upper_poisson[:30])) and np.all(np.isfinite(cc.upper_poisson[30:]))
    assert np.all(cc.upper_clustered[30:] >= cc.upper_poisson[30:])  # D >= 1: never tighter
    assert cc.expected == pytest.approx(np.full(60, dep.baseline_mean))  # history included
    assert np.array_equal(cc.events, y)
    flagged = cc.flagged()
    assert flagged and set(flagged) <= set(range(30, 60))
    assert all(y[i] > cc.upper_poisson[i] for i in flagged)
    assert "special_cause" in flagged.values() and not cc.in_control


def test_one_burst_of_clustered_events_is_only_undetermined_per_step():
    """A single burst after a 30-step all-zero baseline: no clean spread, too short a baseline,
    so the clustered model does not apply (insufficient data, gfs3): no clustered limit is
    drawn and the burst is flagged above the Poisson limit only (undetermined)."""
    y = np.r_[np.zeros(30), [0, 0, 40, 0, 0], np.zeros(25)]
    _, d = _sparse(y, 30)
    assert d.departure.status == "insufficient_data"
    cc = count_chart(d.departure)
    assert np.all(np.isnan(cc.upper_clustered))
    assert cc.flagged() == {32: "undetermined"} and cc.in_control


def test_ratio_numerator_limits_follow_each_steps_traffic():
    """For a ratio's numerator each judged step's share is its own traffic against the
    baseline's: a step with ten times the calls may hold more errors under the same rate."""
    n = 40
    base = np.arange(n) < 20
    ts = np.arange(n, dtype=np.int64) * M
    errs = np.r_[np.zeros(17), [1, 0, 1], np.zeros(15), [1], np.zeros(4)].astype(float)
    calls = np.full(n, 100.0)
    calls[30] = 1000.0
    dep = departure_from_zero(ts, errs, base, 1.0, step_ms=M, exposure=calls)
    cc = count_chart(dep)
    assert cc.upper_poisson[30] > cc.upper_poisson[29]
    assert cc.expected[30] == pytest.approx(2 / 2000 * 1000)


def _null(rng, mu, size, n_base, n_judged, trials, n_hist=720):
    """Share of `trials` unchanged series (Poisson, or negative binomial size `size`; `n_hist`
    steps of the series' history before the range, gfs3) in which any judged step is flagged
    above each limit."""
    n = n_base + n_judged
    ts = np.arange(n, dtype=np.int64) * M
    hts = np.arange(-n_hist, 0, dtype=np.int64) * M
    base = np.arange(n) < n_base
    pois = clus = 0
    for _ in range(trials):
        if size is None:
            y = rng.poisson(mu, n_hist + n).astype(float)
        else:
            y = rng.negative_binomial(size, size / (size + mu), n_hist + n).astype(float)
        hist = (hts, y[:n_hist]) if n_hist else None
        y = y[n_hist:]
        dep = departure_from_zero(ts, y, base, 1.0, step_ms=M, history=hist)
        if dep is None:
            continue
        f = count_chart(dep).flagged()
        pois += bool(f)
        clus += "special_cause" in f.values()
    return pois / trials, clus / trials


@pytest.mark.calibration
@pytest.mark.parametrize(
    ("mu", "size", "n_base", "n_judged"),
    [(0.2, None, 30, 30), (0.4, None, 60, 20), (0.05, None, 60, 60), (0.3, 0.1, 30, 30),
     (0.5, 0.2, 16, 16), (0.2, 0.05, 60, 20), (0.6, 0.5, 30, 10)],
)  # fmt: skip
def test_count_chart_family_wise_false_alarms(mu, size, n_base, n_judged):
    """Calibration (i9wz): no change, sporadic events. The chance that any judged step is
    flagged above the clustered limit (a special cause) stays at or below the nominal 1%
    (Bonferroni over the judged steps, measured 0-0.01% over 10k trials each on the range
    alone; since gfs3 the clustered model needs a clean spread, so the nulls carry 720 steps
    of history from the same process, within the same bound); under a Poisson
    null so does the Poisson limit (measured 0.12-0.45%). Under clustered nulls the Poisson
    limit flags 13-42% of series: why a step above it alone is only undetermined."""
    rng = np.random.default_rng(int(mu * 1000) + n_base + (0 if size is None else 7))
    pois, clus = _null(rng, mu, size, n_base, n_judged, 10_000)
    assert clus <= 0.01, (pois, clus)
    if size is None:
        assert pois <= 0.01, (pois, clus)


def test_round4_born_errors_draw_a_count_chart_in_show(tmp_path):
    """show(mark='spc') on eval round 4's born error series (test_born_round4): the chart was
    insufficient_data (MAD sigma 0); now it is the count chart, the departure's result in its
    text, and the burst flagged only above the Poisson limit (undetermined: the clustered model
    does not apply, insufficient data)."""
    from tests.unit.fakes import make_service
    from tests.unit.test_born_round4 import D2, NOW, PATH, T0, T_END, Round4

    svc = make_service(tmp_path, source=Round4(), clock=lambda: NOW)
    ds = asyncio.run(svc.query(D2, start=str(T0), end=str(T_END), step="60s"))["dataset"]
    asyncio.run(svc.analyze_profiled(ds))  # fetches the live sibling the zero fill needs
    out = svc.diagnostics.panel(ds, None, None)
    s = next(s for s in out["series"] if s["labels"] == PATH[2])
    assert s["mode"] == "counts" and s["reason"]
    c = s["counts"]
    n = len(s["ts"])
    assert len(c["events"]) == len(c["upper_poisson"]) == len(c["expected"]) == n
    # the clustered model does not apply (no clean spread on a short baseline, gfs3): no
    # clustered limit, the Poisson one only
    assert not any(v is not None for v in c["upper_clustered"])
    assert c["status"] == "insufficient_data" and c["source"] == "undetermined"
    assert c["p_clustered"] is None and c["p"] < 0.01 and "Bonferroni" in c["method"]
    assert s["violations"] and {v["source"] for v in s["violations"]} == {"undetermined"}
    assert all(v["rules"] == ["above_poisson_limit"] for v in s["violations"])
    assert s["in_control"] is True
