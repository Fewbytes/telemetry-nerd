"""analyze's wire for a departure from a mostly-zero baseline (rfv): the evidence names the
sparse baseline, carries its events, and the SPC block says what judged the points instead."""

import asyncio

import numpy as np

from telemetry_nerd.analysis.diagnostics import diagnose
from telemetry_nerd.core.series_diagnostics import SeriesDiagnostics, _departure_wire
from telemetry_nerd.model.time import iso
from tests.unit.fakes import FakeSource, make_service
from tests.unit.test_born_counters import _table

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


class SparseErrors(FakeSource):
    """Sporadic errors (Poisson 0.05 / minute, fixed per minute whatever the query), and the
    round-4 burst in the range's steps 14-18."""

    def __init__(self, history: bool = True):
        super().__init__(name="default", n_series=1)
        self.ranges: list[tuple[int, int]] = []
        self.history = history

    async def fetch(self, expr, rng, step_ms):
        self.calls += 1
        self.ranges.append((rng.start_ms, rng.end_ms))
        ts = np.arange(rng.start_ms, rng.end_ms + 1, step_ms)
        if not self.history:
            ts = ts[ts >= T0]
        y = np.array([np.random.default_rng(int(t // M)).poisson(0.05) for t in ts], float)
        for k, v in zip(BURST_AT, BURST, strict=True):
            y[ts == T0 + k * M] += v
        return _table([({}, ts, y)])

    fetch_values = fetch


def _analyze(tmp_path, history=True):
    src = SparseErrors(history)
    svc = make_service(tmp_path, source=src, clock=lambda: T0 + 60 * M)
    d = asyncio.run(svc.query(EXPR, start=str(T0), end=str(T0 + 21 * M), step="60s"))["dataset"]
    out = asyncio.run(svc.analyze_profiled(d, baseline_end=str(T0 + 13 * M)))
    return src, d, out


def test_analyze_fetches_the_history_and_says_the_spread_came_from_it(tmp_path):
    src, _, out = _analyze(tmp_path)
    assert (T0 - 720 * M, T0 - M) in src.ranges  # 720 steps before the range, same step
    (s,) = out["series"]
    dep = s["stability"]["departure"]
    assert dep["history"]["steps"] == 720 and dep["n_baseline"] == 733
    assert dep["history"]["start"] == iso(T0 - 720 * M)
    cl = dep["models"]["clustered"]
    assert cl["dispersion_source"] == "history" and cl["dispersion_history"]["confidence"] == 0.95
    assert cl["dispersion"] == cl["dispersion_history"]["upper"] < cl["dispersion_judged"]
    assert dep["source"] == "special_cause" and "longer_baseline" not in dep
    assert dep["evidence"]["params"]["dispersion_source"] == "history"
    assert dep["evidence"]["params"]["history_steps"] == 720
    assert "the series' own earlier history" in dep["summary"]
    assert "level_shifted" in [s["verdict"], *s["also"]]


def test_without_history_the_departure_asks_for_an_earlier_start(tmp_path):
    """n5i0: no history to fetch (the series did not exist before the range): undetermined on
    the judged steps' own D, with a structured hint to analyze over an earlier start."""
    _, _, out = _analyze(tmp_path, history=False)
    (s,) = out["series"]
    dep = s["stability"]["departure"]
    assert "history" not in dep and dep["source"] == "undetermined"
    hint = dep["longer_baseline"]
    assert hint["start"] == iso(T0 - 720 * M) == hint["baseline_start"]
    assert hint["baseline_end"] == iso(T0 + 13 * M) and hint["step"] == "1m"
    assert "judged steps themselves" in hint["why"]


RATE_EXPR = "sum(rate(app_errors_total[5m]))"
H = 3_600_000


class ProfiledErrors(SparseErrors):
    """The same errors read as a per-second rate; at the profile's hourly step a sporadic
    ~3 errors / hour (Poisson, fixed per hour). No history before the range at 1m."""

    async def fetch(self, expr, rng, step_ms):
        if step_ms < H:
            res = await SparseErrors.fetch(self, expr, rng, step_ms)
            b = res.buckets
            cols = {n: b.column(n).to_pylist() for n in b.schema.names}
            for k in ("avg", "min", "max"):
                cols[k] = [v / 60 for v in cols[k]]
            return _table([({}, np.array(cols["ts_ms"]), np.array(cols["avg"]))])
        self.calls += 1
        ts = np.arange(rng.start_ms, rng.end_ms + 1, step_ms)
        y = np.array([np.random.default_rng(int(t // H)).poisson(3.0) for t in ts], float)
        return _table([({}, ts, y / 3600)])

    fetch_values = fetch


def test_the_operating_profile_spread_is_used_and_named(tmp_path):
    src = ProfiledErrors(history=False)
    svc = make_service(tmp_path, source=src, clock=lambda: T0 + 60 * M)
    asyncio.run(svc.profiles.ensure("default", RATE_EXPR))
    d = asyncio.run(svc.query(RATE_EXPR, start=str(T0), end=str(T0 + 21 * M), step="60s"))
    out = asyncio.run(svc.analyze_profiled(d["dataset"], baseline_end=str(T0 + 13 * M)))
    (s,) = out["series"]
    dep = s["stability"]["departure"]
    cl = dep["models"]["clustered"]
    assert cl["dispersion_source"] == "profile", cl
    prof = cl["dispersion_profile"]
    assert prof["window_steps"] == 1 and prof["steps"] > 600 and prof["upper"] < 1.5
    assert dep["source"] == "special_cause" and "longer_baseline" not in dep
    assert "the operating profile's history" in dep["summary"]
