"""analyze on a hand-written error ratio whose error series is born at the fault, the shape of
eval round 5's payment-failure run (bead wr6j; tests/fixtures/evals/payment-failure.live-sonnet-5.
{stream.jsonl,snapshot.json}).

The run's analyze(d3, baseline 20:40-21:12) call: d3 = sum by (service_name) (rate(calls{status_
code="STATUS_CODE_ERROR", service_name=~"payment|checkout|frontend"}[1m])) / sum by (service_name)
(rate(calls{service_name=~"payment|checkout|frontend"}[1m])), 20:40-21:40 at 60 s (61 steps). The
stream keeps only the first 300 characters of each result, so the data is reconstructed from
what the run recorded: payment's error series came back too_gappy (16-30 of 61 points: born
before the fault, from a stray error), checkout's and frontend's too_few_points (born at the
fault: paymentFailure 100% 21:28:39-21:33:39); the data ends at the query's "now" ~21:37.

PromQL's division drops every step where the error series does not exist yet, so the ratio is
born at the fault exactly like the error counter (7thi fixed counts, not ratios). analyze now
computes the ratio from its parts: errors / calls at each step where calls > 0, the error
series read as 0 outside its observed lifetime there (its live sibling is the denominator)."""

from __future__ import annotations

import numpy as np
import pytest

from telemetry_nerd.model.time import parse_time

M = 60_000
T0 = parse_time("2026-10-03T20:40:00Z", 0)
T_END = parse_time("2026-10-03T21:40:00Z", 0)
NOW = parse_time("2026-10-03T21:37:20Z", 0)
SEL = 'service_name=~"payment|checkout|frontend"'
CALLS = "traces_span_metrics_calls_total"
NUM = f'sum by (service_name) (rate({CALLS}{{status_code="STATUS_CODE_ERROR",{SEL}}}[1m]))'
DEN = f"sum by (service_name) (rate({CALLS}{{{SEL}}}[1m]))"
D3 = f"{NUM} / {DEN}"
BASE_END = "2026-10-03T21:12:00Z"

SERVICES = ("payment", "checkout", "frontend")
BORN = {  # the error series' first point
    "payment": parse_time("2026-10-03T21:14:00Z", 0),  # a stray error before the fault
    "checkout": parse_time("2026-10-03T21:29:00Z", 0),
    "frontend": parse_time("2026-10-03T21:29:00Z", 0),
}
FAULT = (parse_time("2026-10-03T21:29:00Z", 0), parse_time("2026-10-03T21:34:00Z", 0))
SHARE = {"payment": 0.5, "checkout": 0.3, "frontend": 0.08}  # error share during the fault


def parts(ts):
    """(errors/s, calls/s) per service on the grid `ts`, the error series only from its birth."""
    rng = np.random.default_rng(5)
    out = {}
    for i, svc in enumerate(SERVICES):
        calls = (4.0 + i) * (1 + 0.05 * rng.normal(size=ts.size))
        err = np.zeros(ts.size)
        fault = (ts >= FAULT[0]) & (ts <= FAULT[1])
        err[fault] = SHARE[svc] * calls[fault]
        if svc == "payment":
            err[ts == BORN["payment"]] = 0.02  # the stray error that created the series
        out[svc] = (err, calls, ts >= BORN[svc])
    return out


def test_born_ratio_reading_and_departure_exposure():
    from telemetry_nerd.analysis.born_counters import born_ratio
    from telemetry_nerd.analysis.diagnostics import departure_from_zero

    counter = lambda m: "counter"
    r = born_ratio(D3, counter)
    assert r is not None and (r.numerator, r.denominator) == (NUM, DEN)
    ok = 'sum(rate(a{code!="500"}[1m]))'
    assert born_ratio(f'sum(rate(a{{code="500"}}[1m])) / {ok}', counter) is not None  # complement
    for expr in (
        'sum(rate(a{code="500"}[1m])) / sum(rate(a[5m]))',  # another window
        'sum(rate(a{code="500"}[1m])) / sum(rate(b[1m]))',  # another metric
        'sum(rate(a{code="500"}[1m])) / on(x) sum(rate(a[1m]))',  # vector matching
        'sum(rate(a{code="500"}[1m])) / sum by (x) (rate(a[1m]))',  # another grouping
        'sum(rate(a{code="500",x="1"}[1m])) / sum(rate(a{x="2"}[1m]))',  # another identity
        "sum(rate(a[1m])) / sum(rate(a[1m]))",  # nothing born
        'sum(rate(a{code="500"}[1m])) / 60',
    ):
        assert born_ratio(expr, counter) is None, expr
    assert born_ratio(D3, lambda m: "gauge") is None
    # departure: one error probability per call. With twice the traffic in the judged steps,
    # the judged share of the exposure is 2/3, not 1/2, so the same errors are less surprising
    ts = np.arange(32, dtype=np.int64) * M
    y = np.r_[np.zeros(16), np.full(16, 2.0)]
    base = np.arange(32) < 16
    flat = departure_from_zero(ts, y, base, 1.0, step_ms=M)
    busy = departure_from_zero(ts, y, base, 1.0, step_ms=M, exposure=np.r_[np.ones(16), np.full(16, 2.0)])  # fmt: skip
    assert flat.p == pytest.approx(0.5**32) and busy.p == pytest.approx((2 / 3) ** 32)
    assert flat.status == busy.status == "insufficient_data"  # 16 steps, no spread (gfs3)
