"""Seasonal operating profile in local time (bead 2as.24)."""

import numpy as np
import pytest

from telemetry_nerd.analysis.profile import (
    HOUR_MS,
    band_at,
    local_hours,
    seasonal_profile,
    seasonal_shape,
)

BERLIN = "Europe/Berlin"
# 2026-09-07 00:00 UTC is a Monday; Berlin leaves summer time at 01:00 UTC on 2026-10-25
START = 1_788_739_200_000
DST_END = 1_792_890_000_000


def hours(n: int) -> np.ndarray:
    return START + np.arange(n, dtype=np.int64) * HOUR_MS


def office_load(ts: np.ndarray, tz: str = BERLIN) -> np.ndarray:
    """Human load: busy 08:00-17:59 local on weekdays, quiet otherwise; a little noise."""
    local = local_hours(ts, tz)
    how = (local + 72) % 168
    hod = how % 24
    busy = (how < 120) & (hod >= 8) & (hod < 18)
    noise = np.random.default_rng(7).normal(0, 0.5, ts.size)
    return 10.0 + 20.0 * busy + noise


def widest(s) -> float:
    """The widest band of any hour: where the shifted hours land in UTC buckets."""
    return max(b.hi - b.lo for b in s.buckets if b.level is not None)


def test_local_buckets_hold_a_band_across_a_dst_change_and_are_read_in_local_time():
    ts = hours(24 * 7 * 12)  # 12 weeks: 7 in summer time, 5 in winter time
    x = office_load(ts)
    utc = seasonal_profile(ts, x)
    local = seasonal_profile(ts, x, tz=BERLIN)
    assert utc is not None and local is not None
    assert (utc.tz, local.tz) == ("UTC", BERLIN)
    assert local.period == "hour_of_week"
    # UTC buckets at the office-hour edges mix summer and winter days (an hour apart): the band
    # there spans the whole 20-unit swing. Local buckets never see that shift.
    assert widest(utc) > 15
    assert widest(local) < 4
    assert local.scores["hour_of_week"] < utc.scores["hour_of_week"] / 1.8
    # band_at and seasonal_shape read the profile's timezone
    summer_noon = START + 2 * 24 * HOUR_MS + 10 * HOUR_MS  # Wednesday 12:00 Berlin (UTC+2)
    winter_noon = DST_END + 3 * 24 * HOUR_MS + 10 * HOUR_MS  # Wednesday 12:00 Berlin (UTC+1)
    assert band_at(local, summer_noon) is band_at(local, winter_noon)
    assert band_at(local, summer_noon).level == pytest.approx(30, abs=1)
    night = START + 2 * 24 * HOUR_MS + 1 * HOUR_MS  # Wednesday 03:00 Berlin
    assert band_at(local, night).level == pytest.approx(10, abs=1)
    shape = seasonal_shape(local, np.array([summer_noon, winter_noon, night]))
    assert shape[0] == pytest.approx(shape[1], abs=0.5) and shape[0] > shape[2] + 15


# --- service: the source's timezone ---------------------------------------------------------
