"""analyze's wire for a departure from a mostly-zero baseline (rfv): the evidence names the
sparse baseline, carries its events, and the SPC block says what judged the points instead."""

import numpy as np

from telemetry_nerd.analysis.diagnostics import diagnose
from telemetry_nerd.core.series_diagnostics import SeriesDiagnostics, _departure_wire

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
