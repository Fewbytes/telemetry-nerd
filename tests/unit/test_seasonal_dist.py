"""Seasonal comparison for latency (bead lkn.7): the histogram per cycle, never percentiles."""

import asyncio

import numpy as np
import pytest

from telemetry_nerd.analysis.seasonal_dist import (
    Hist,
    common_edges,
    compare_tail,
    default_threshold,
    snap,
)
from tests.unit.seasonal_dist_sim import LE, run, scenario
from tests.unit.test_seasonal import DAY, MON, H


def test_default_and_requested_thresholds():
    now, cyc = scenario(1, 4, 50_000, 0.05)
    edges = common_edges([now, *cyc])
    assert set(edges) <= set(LE)
    x, enough = default_threshold(cyc, edges)
    assert x == 0.25 and enough  # median 80 ms, sigma 0.6: ~3% above 250 ms, 0.1% above 500 ms
    edges = np.array([0.1, 0.25, 0.5])
    assert snap(0.3, edges) == 0.25 and snap(0.25, edges) == 0.25 and snap(0.45, edges) == 0.5


def test_usual_unusual_atypical_and_insufficient_cycles():
    c = run(3, 4, 50_000, 0.0)
    assert c.verdict == "usual", c.reasons
    assert len(c.kept) == 4 and c.share.p_interval[0] < c.share.value < c.share.p_interval[1]
    slow = run(3, 4, 50_000, 0.0, tail=0.05)
    assert slow.verdict == "unusual" and slow.direction == "higher", slow.reasons
    assert slow.shape > max(slow.shape_previous)
    rng = np.random.default_rng(5)
    now, cyc = scenario(5, 5, 50_000, 0.0)
    from tests.unit.seasonal_dist_sim import window_hist

    cyc[1] = window_hist(rng, 2, 50_000, 0.0, tail=0.2)  # an incident in the reference
    c = compare_tail(now, cyc, 0.25, "1w")
    assert [(h.j, why) for h, why in c.excluded] == [(2, "atypical")]
    assert c.verdict == "usual", c.reasons
    now, cyc = scenario(2, 3, 2_000, 0.05)
    cyc[0] = Hist(1, 0, 0, np.array([]), np.array([]), np.array([]), 0.0)
    c = compare_tail(now, cyc, 0.25, "1d")
    assert c.verdict == "insufficient_history" and "2 usable" in c.reasons[0]
    assert [why for _, why in c.excluded] == ["missing"]


@pytest.mark.calibration
def test_share_band_calibration_and_false_alarms():
    cov = alarms = 0
    seeds = 60
    for s in range(seeds):
        c = run(70_000 + s, 4, 2_000, 0.05)
        cov += c.share.normal[0] <= c.share.value <= c.share.normal[1]
        alarms += c.verdict == "unusual"
    print(f"coverage {cov / seeds:.3f} (nominal 0.90), false alarms {alarms}/{seeds}")
    assert 0.8 <= cov / seeds <= 0.98
    assert alarms <= 2


# --- end to end over a fake source -----------------------------------------------------------
SAT = MON + 5 * DAY + 8 * H


P99 = "histogram_quantile(0.99, sum by (le) (rate(http_request_duration_seconds_bucket[5m])))"


def _p99(svc, start, hours=6):
    out = asyncio.run(svc.query(P99, start=str(start), end=str(start + hours * H), step="5m"))
    return out["dataset"]
