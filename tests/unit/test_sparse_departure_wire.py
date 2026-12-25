"""analyze's wire for a departure from a mostly-zero baseline (rfv): the evidence names the
sparse baseline, carries its events, and the SPC block says what judged the points instead."""

import numpy as np

from telemetry_nerd.analysis.diagnostics import diagnose
from telemetry_nerd.core.series_diagnostics import SeriesDiagnostics, _departure_wire
from telemetry_nerd.model.time import iso

M = 60_000


def _ev(name, value, interval, method, source=None, **params):
    return {"name": name, "value": value, "method": method, "source": source, **params}


def _sparse_rise():
    rng = np.random.default_rng(11)
    y = np.r_[rng.poisson(0.2, 30), rng.poisson(2.0, 30)].astype(float)
    ts = np.arange(y.size, dtype=np.int64) * M
    return ts, diagnose(ts, y, M, np.arange(y.size) < 30, None, events_scale=1.0)


def test_sparse_departure_wire_names_the_baseline_events():
    _, d = _sparse_rise()
    w = _departure_wire(d.departure, _ev)
    assert w["baseline_events"] == d.departure.baseline_events > 0
    assert w["evidence"]["name"] == "departure_from_sparse_baseline"
    assert w["evidence"]["baseline_events"] == w["baseline_events"]
    assert w["models"]["clustered"]["dispersion_baseline"] is not None
    assert "mostly-zero" in w["evidence"]["method"]


def test_spc_block_says_the_departure_judges_the_points():
    ts, d = _sparse_rise()
    spc = SeriesDiagnostics._spc_summary(d, (0, 30 * M, "stated"), ts, _ev)
    assert spc["mode"] == "insufficient_data" and "over half" in spc["reason"]
    assert spc["judged_by"].startswith("stability.departure")


# --- the series' own earlier history: fetched, part of the baseline, its spread (mfox, n5i0) --

EXPR = "sum(increase(app_errors_total[1m]))"
T0 = 1_800_000_000_000 // M * M  # range start
BURST_AT = range(14, 19)  # steps of the range holding the burst
BURST = [9.0, 14.0, 12.0, 13.0, 13.0]


def test_longer_baseline_says_the_history_was_not_used_or_too_thin():
    from telemetry_nerd.analysis.diagnostics import departure_from_zero
    from telemetry_nerd.core.series_diagnostics import longer_baseline
    from telemetry_nerd.datasets.store import DatasetMeta

    y = np.r_[np.zeros(14), BURST, np.zeros(3)]
    ts = T0 + np.arange(y.size, dtype=np.int64) * M
    meta = DatasetMeta("d1", "default", EXPR, int(ts[0]), int(ts[-1]), M, M)
    rng = np.random.default_rng(10)
    changed = np.r_[rng.poisson(0.02, 690), rng.poisson(0.4, 30)].astype(float)
    for hist, why in [
        (changed, "is not one rate with the range's baseline"),
        (np.zeros(120), "too short"),
    ]:
        hts = T0 - np.arange(hist.size, 0, -1, dtype=np.int64) * M
        dep = departure_from_zero(
            ts, y, np.arange(y.size) < 13, 1.0, step_ms=M, history=(hts, hist)
        )
        assert dep.status == "insufficient_data" and dep.needs_longer_baseline, dep.describe()
        hint = longer_baseline(meta, dep, int(ts[12]))
        assert why in hint["why"] and hint["start"] < iso(int(hts[0]))


RATE_EXPR = "sum(rate(app_errors_total[5m]))"
H = 3_600_000
