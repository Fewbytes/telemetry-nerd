"""Counters born on their first event: absence read as 0 only where a live sibling reports
(eval finding telemetry-nerd-icm; payment-failure shape: span-metrics error series appear on
the first error span, the STATUS_CODE_UNSET sibling of the same service/span is continuous)."""

from __future__ import annotations

import asyncio

import numpy as np
import polars as pl

from telemetry_nerd.analysis.born_counters import (
    born_counter,
    fill_absent,
    fill_born,
    sibling_counts,
    sibling_key,
)
from telemetry_nerd.model.series import BUCKET_SCHEMA, SERIES_SCHEMA, FetchResult, labels_json
from telemetry_nerd.model.series import series_id as sid_of
from telemetry_nerd.model.time import TimeRange

S = 15_000  # step: 15 s
N = 96  # 24 min at 15 s: 14 min before the fault, 5 min fault, 5 min settle
T0 = 1_791_021_600_000  # 2026-10-03T10:00:00Z
ONSET, END = 56, 76  # fault steps [56, 76): the error series exists for < half the window
CALLS = "traces_span_metrics_calls_total"
ERR = f'sum by (service_name) (rate({CALLS}{{status_code="STATUS_CODE_ERROR"}}[1m]))'
OK = f'sum by (service_name) (rate({CALLS}{{status_code!="STATUS_CODE_ERROR"}}[1m]))'
BY_STATUS = (
    f'sum by (status_code) (increase({CALLS}{{service_name="payment",span_name="charge"}}[1m]))'
)


def counter_type(metric: str) -> str | None:
    return "counter" if metric.endswith("_total") else "gauge"


# the rule ------------------------------------------------------------------------------------
def test_born_counter_reads_outcome_matchers_and_groupings():
    err = born_counter(ERR, counter_type)
    assert err is not None and err.outcome == ("status_code",) and err.complement == OK
    kept = born_counter(BY_STATUS, counter_type)
    assert kept is not None and kept.complement is None  # siblings are in the dataset
    regex = born_counter('rate(http_requests_total{code=~"5.."}[5m])', counter_type)
    assert regex is not None and regex.complement == 'rate(http_requests_total{code!~"5.."}[5m])'
    # summed over every outcome, a gauge, a ratio, a non-outcome matcher: absence is missing data
    assert born_counter(f"sum(rate({CALLS}[1m]))", counter_type) is None
    assert born_counter('rate(queue_depth{code="1"}[1m])', counter_type) is None
    assert born_counter(f"{ERR} / {OK}", counter_type) is None
    assert born_counter(f'sum(rate({CALLS}{{service_name="x"}}[1m]))', counter_type) is None
    assert sibling_key({"service_name": "payment", "status_code": "STATUS_CODE_ERROR"}) == (
        ("service_name", "payment"),
    )


def test_absence_is_filled_only_where_a_live_sibling_reports():
    alive = np.arange(10)
    ts = np.array([3, 4, 6, 7])  # born at 3, a gap at 5, last seen at 7
    f = fill_absent(ts, np.array([1.0, 2.0, 3.0, 4.0]), alive)
    assert list(f.ts) == [0, 1, 2, 3, 4, 6, 7, 8, 9]  # 5 stays a gap: present-but-gap
    assert list(f.y) == [0, 0, 0, 1, 2, 3, 4, 0, 0] and (f.lead, f.trail) == (3, 2)
    alive = np.array([2, 8, 9])  # the instrument was down at 0, 1 (sibling absent too)
    f = fill_absent(np.array([3, 4]), np.array([1.0, 1.0]), alive)
    assert list(f.ts) == [2, 3, 4, 8, 9] and (f.lead, f.trail) == (1, 2)
    # a row at step 2 exists but has no finite value (an explicit NaN, already dropped from
    # `ts`/`y` by the caller): the lifetime starts there, not at the first finite point (3), so
    # the sibling reporting at 2 must not be read as 0 events
    alive = np.arange(10)
    ts = np.array([3, 4, 6, 7])
    f = fill_absent(ts, np.array([1.0, 2.0, 3.0, 4.0]), alive, lifetime=(2, 7))
    assert list(f.ts) == [0, 1, 3, 4, 6, 7, 8, 9]  # 2 is excluded: still a gap, not filled
    assert (f.lead, f.trail) == (2, 2)
    # a restart drops the lazily created error child; the sibling is re-created at once (it has
    # traffic), the error child only on the next error: absence after the last point is 0
    ts = np.arange(10)
    series = {
        "e": ({"status_code": "ERROR", "job": "a"}, ts[:6], np.ones(6)),
        "o": ({"status_code": "UNSET", "job": "a"}, ts, np.full(10, 5.0)),
        "other": ({"status_code": "UNSET", "job": "b"}, ts, np.full(10, 5.0)),
    }
    out, filled = fill_born(series)
    assert set(filled) == {"e"} and filled["e"].trail == 4 and filled["e"].lead == 0
    assert list(out["e"][2]) == [1.0] * 6 + [0.0] * 4
    # "e"'s first finite value is at step 1, but it already had a row (an explicit NaN) at
    # step 0: without `lifetimes`, the live sibling reporting at step 0 would read as 0 events
    ts = np.arange(10)
    series = {
        "e": ({"status_code": "ERROR", "job": "a"}, ts[1:6], np.ones(5)),
        "o": ({"status_code": "UNSET", "job": "a"}, ts, np.full(10, 5.0)),
    }
    out, filled = fill_born(series, lifetimes={"e": (0, 5)})
    assert 0 not in out["e"][1]  # step 0 is excluded: still a gap, not filled
    assert filled["e"].lead == 0 and filled["e"].trail == 4
    ts = np.arange(5, 10)
    out, filled = fill_born({"e": ({"status_code": "ERROR"}, ts, np.ones(5))})
    assert not filled and list(out["e"][1]) == list(ts)
    # a sibling of another identity (another service) proves nothing about this one
    out, filled = fill_born(
        {"e": ({"status_code": "ERROR", "svc": "a"}, ts, np.ones(5))},
        {"o": ({"status_code": "UNSET", "svc": "b"}, np.arange(10))},
    )
    assert not filled
    ts = np.arange(4)
    series = {
        "e": ({"status_code": "ERROR", "svc": "a"}, ts[2:], np.ones(2)),
        "u": ({"status_code": "UNSET", "svc": "a"}, ts, np.full(4, 3.0)),
        "x": ({"status_code": "UNSET", "svc": "b"}, ts, np.full(4, 50.0)),
    }
    fetched = {"o": ({"status_code": "OK", "svc": "a"}, ts[1:], np.full(3, 2.0))}
    got = sibling_counts(series, fetched)
    assert list(got["e"][0]) == [0, 1, 2, 3] and list(got["e"][1]) == [3.0, 5.0, 5.0, 5.0]
    assert list(got["u"][0]) == [1, 2, 3] and list(got["u"][1]) == [2.0, 3.0, 3.0]  # e + o
    assert "x" not in got  # no sibling of its own identity


# end to end: analyze ---------------------------------------------------------------------------
def _table(rows: list[tuple[dict, np.ndarray, np.ndarray]], source="default") -> FetchResult:
    ts_all, sid_all, y_all, sids, labs = [], [], [], [], []
    for labels, ts, y in rows:
        sid = sid_of(source, labels)
        sids.append(sid)
        labs.append(labels_json(labels))
        ts_all += [int(t) for t in ts]
        sid_all += [sid] * len(ts)
        y_all += [float(v) for v in y]
    n = len(ts_all)
    b = pl.DataFrame(
        {"ts_ms": ts_all, "series_id": sid_all, "avg": y_all, "min": y_all, "max": y_all,
         "count": [4] * n},
        schema=BUCKET_SCHEMA,
    )  # fmt: skip
    return FetchResult(b, pl.DataFrame({"series_id": sids, "labels": labs}, schema=SERIES_SCHEMA))


def _ok_rate(n, seed=1):
    return 3.0 + np.random.default_rng(seed).normal(scale=0.2, size=n)


def _err_rate(n, seed=2):
    return 2.0 + np.random.default_rng(seed).normal(scale=0.2, size=n)


def _query(svc, expr):
    rng = TimeRange(T0, T0 + (N - 1) * S)
    out = asyncio.run(svc.query(expr, start=str(rng.start_ms), end=str(rng.end_ms), step="15s"))
    return out["dataset"]

    # at ONSET - 1 stays a gap, it is not re-counted as one more filled-zero step
