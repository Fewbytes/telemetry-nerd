"""The exact level model (09qv.4, 09qv.29): a value held at one constant, then at another."""

import itertools
import math

import numpy as np
import pytest

from telemetry_nerd.analysis.exact_level import exact_level


def test_held_change_blip_no_change_and_a_reference_that_moves():
    ref = [np.full(40, 5.0)]
    ex = exact_level(ref, np.full(3, 6.0))
    assert ex is not None and ex.status == "changed" and ex.delta == 1 and ex.to_end
    assert ex.from_start and ex.p_cautious == pytest.approx(1 / (math.e * 42))
    assert ex.special(0.01) and not ex.special(0.005)
    ex = exact_level(ref, np.r_[6.0, 6.0, 5.0])
    assert ex is not None and ex.status == "insufficient" and ex.failed.name == "now_held"
    ex = exact_level(ref, np.full(5, 5.0))
    assert ex is not None and ex.status == "no_change"
    # a too-short constant reference states no change
    ex = exact_level([np.full(5, 5.0)], np.full(3, 6.0))
    assert ex is not None and ex.status == "insufficient" and ex.failed.name == "reference_constant"
    # a reference that reads another value, even once: not this model (the noise model judges)
    flick = np.full(40, 5.0)
    flick[10] = 6.0
    assert exact_level([flick], np.full(3, 7.0)) is None
    # gaps never join runs; NaN reference steps are skipped
    assert exact_level(ref, np.r_[6.0, np.nan, 6.0, 6.0]).status == "insufficient"
    assert exact_level([np.r_[np.full(39, 5.0), np.nan]], np.full(3, 6.0)).status == "changed"
    # a run that does not open the window: S still counts every possible start, no gap
    ex = exact_level(ref, np.r_[5.0, 5.0, 6.0, 6.0, 6.0], gap_steps=100)
    assert not ex.from_start and ex.p_cautious == pytest.approx(3 / (math.e * 42))


def _ar(rng, n, phi, sd):
    e = rng.normal(0, sd * math.sqrt(1 - phi * phi), n)
    x = np.empty(n)
    x[0] = rng.normal(0, sd)
    for i in range(1, n):
        x[i] = phi * x[i - 1] + e[i]
    return x


@pytest.mark.calibration
def test_rounded_noise_that_reads_constant_stays_under_the_cautious_bound():
    """The false-alarm risk: stationary noise below the resolution (rounded AR(1), phi 0-0.97,
    sd 0.1-0.5 of a unit, the mode at a cell's centre or off it) that happens to read constant
    through the reference, then a run at another value. Per geometry (analyze's baseline /
    judged steps, verdicts' 4 x 60 and seasonal 7 x 60 reference steps with a 60-step window),
    the changed share stays under the cautious bound S / (e (B + R - 1)) (measured, 2000
    trials: 0.5% / 0.15% at 40 / 3 and 120 / 3, bounds 0.88% / 0.30%; 13.7% at 60 / 60, bound
    34%; 3.4-3.6% at 4 / 7 x 60, bounds 8.8% / 5.1%), and the share labelled special (bound
    under alpha 1%) under 1%."""
    geoms = {"40/3": ([40], 3), "120/3": ([120], 3), "30/30": ([30], 30), "60/60": ([60], 60),
             "4x60/60": ([60] * 4, 60), "7x60/60": ([60] * 7, 60)}  # fmt: skip
    for (g, (refs, J)), phi, sd, c in itertools.product(
        geoms.items(), (0, 0.6, 0.9, 0.97), (0.1, 0.3, 0.5), (10.0, 10.3)
    ):
        rng = np.random.default_rng(7)
        trials = 2000 if J == 3 else 500
        changed = special = 0
        bound = None
        for _ in range(trials):
            x = np.round(c + _ar(rng, sum(refs) + J, phi, sd))
            rs = np.split(x[: sum(refs)], np.cumsum(refs)[:-1])
            ex = exact_level(rs, x[sum(refs) :])
            if ex is not None and ex.status == "changed":
                changed += 1
                special += ex.special(0.01)
                bound = ex.p_cautious
        if bound is None:
            continue
        assert changed / trials <= bound, (g, phi, sd, c, changed, bound)
        assert special / trials <= 0.01, (g, phi, sd, c, special)
