"""A counter born in the range has no history of its own: absent before its first event. Where
its live sibling reports in the history window, that absence is 0 events (born_counters), so
the departure test gets a history of zeros, named as the condition `history_absent_as_zero`
(1qnq). The zeros rule out one error process all along, not one that began at the range's
start: on a short range baseline the result stays insufficient data (departs_from_range_baseline,
D the judged steps' own), and the hint's earlier start decides it."""

from __future__ import annotations

import asyncio

import numpy as np

from telemetry_nerd.model.time import iso
from tests.unit.fakes import FakeSource, make_service
from tests.unit.test_born_counters import _table

M = 60_000
T0 = 1_800_000_000_000 // M * M
CALLS = "app_calls_total"
ERR = f'sum by (service_name) (increase({CALLS}{{status_code="ERR"}}[1m]))'
OK = f'sum by (service_name) (increase({CALLS}{{status_code!="ERR"}}[1m]))'
LB = {"service_name": "pay"}
BORN = T0 + 1000 * M  # the error series' first point (range steps from here)


class BornErrors(FakeSource):
    """The ERR child exists from BORN on, Poisson(2) errors per step; the OK sibling reports
    everywhere (`sibling_from`: from that time on only). `zero_child`: the ERR child existed
    before too, at 0 (a constant zero history, not an absent one)."""

    def __init__(self, sibling_from: int | None = None, zero_child: bool = False):
        super().__init__(name="default", n_series=1)
        self.sibling_from = sibling_from
        self.zero_child = zero_child

    async def fetch(self, expr, rng, step_ms):
        self.calls += 1
        ts = np.arange(rng.start_ms, rng.end_ms + 1, step_ms)
        if expr == ERR:
            t = ts if self.zero_child else ts[ts >= BORN]
            y = np.array(
                [np.random.default_rng(int(x // M)).poisson(2.0) if x >= BORN else 0 for x in t],
                float,
            )
            return _table([(LB, t, y)] if t.size else [])
        t = ts if self.sibling_from is None else ts[ts >= self.sibling_from]
        return _table([(LB, t, np.full(t.size, 40.0))] if t.size else [])

    fetch_values = fetch


def _dep(tmp_path, start, n_base, src):
    svc = make_service(tmp_path, source=src, clock=lambda: BORN + 60 * M)
    end = BORN + 8 * M
    d = asyncio.run(svc.query(ERR, start=str(start), end=str(end), step="60s"))["dataset"]
    out = asyncio.run(svc.analyze_profiled(d, baseline_end=str(BORN)))
    (s,) = out["series"]
    assert s["stability"]["departure"]["n_baseline"] >= n_base
    return s, s["stability"]["departure"]


def test_a_counter_born_in_the_range_has_a_history_of_zeros(tmp_path):
    s, dep = _dep(tmp_path, BORN - 13 * M, 13, BornErrors())
    h = dep["history"]
    assert h["used"] and h["events"] == 0 and h["absent_as_zero"] == h["steps"] == 720
    assert "live sibling" in h["absent_note"]
    names = [(c["condition"], c["met"]) for c in dep["conditions"]]
    assert names == [
        ("history_absent_as_zero", True), ("history_one_rate", True),
        ("spread_or_long_baseline", True), ("departs_from_range_baseline", False),
    ]  # fmt: skip
    assert "absent from all 720 history steps" in dep["conditions"][0]["observed"]
    assert dep["status"] == "insufficient_data"  # (the changepoint test may still see a shift)
    assert "judged steps' own" in dep["insufficient"]["observed"]
    assert "read as 0: the series absent" in dep["summary"]
    hint = dep["longer_baseline"]
    assert "counter born in the range" in hint["why"] and hint["baseline_start"] < h["start"]
    # its own claim (user decision 2026-12-24): the errors are new, the onset not dated
    ne = s["stability"]["new_events"]
    assert ne["status"] == ne["source"] == ne["evidence"]["source"] == "special_cause"
    assert "new_events" in [s["verdict"], *s["also"]] or s["verdict"] == "level_shifted"
    assert ne["first_event"] == iso(BORN) and ne["history"]["steps"] == 720
    assert [(c["condition"], c["met"]) for c in ne["conditions"]] == [
        ("history_absent_as_zero", True), ("sibling_through_history", True),
        ("enough_history", True),
    ]  # fmt: skip
    assert "not dated within the range" in ne["summary"] and "at or before" in ne["summary"]


def test_an_earlier_start_decides_the_born_counter(tmp_path):
    """The hint followed: 360 range steps where the series is absent and the sibling reports
    read as 0 events, a range baseline long enough for the judged steps' own D."""
    s, dep = _dep(tmp_path, BORN - 400 * M, 400, BornErrors())
    assert dep["status"] == "special_cause", dep["summary"]
    assert [c["met"] for c in dep["conditions"]] == [True, True, True, True]
    assert "level_shifted" in [s["verdict"], *s["also"]]


def test_no_sibling_in_the_history_leaves_it_unknown(tmp_path):
    """The sibling reports only from the range's start: the history is unknown, not zero."""
    s, dep = _dep(tmp_path, BORN - 13 * M, 13, BornErrors(sibling_from=BORN - 13 * M))
    assert "history" not in dep and "new_events" not in s["stability"]  # unknown, never new
    assert s["verdict"] != "new_events"
    assert dep["insufficient"]["condition"] == "spread_or_long_baseline"
    assert dep["conditions"][0]["condition"] != "history_absent_as_zero"


def test_a_constant_zero_history_is_used_not_skipped(tmp_path):
    """The child existed before the range at 0 errors per step: a history of zeros too (it
    was skipped as a constant series before 1qnq), not read from the sibling."""
    s, dep = _dep(tmp_path, BORN - 13 * M, 13, BornErrors(zero_child=True))
    assert "new_events" not in s["stability"]  # present at 0, not absent: the departure's
    h = dep["history"]
    assert h["used"] and h["events"] == 0 and h["steps"] == 720 and "absent_as_zero" not in h
    assert dep["conditions"][0]["condition"] == "history_one_rate"
    assert h["start"] == iso(BORN - 13 * M - 720 * M)
