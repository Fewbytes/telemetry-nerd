"""analyze on born error-span series, the shape of eval round 4's payment-failure run (bead
7thi; tests/fixtures/evals/payment-failure.live-sonnet-4.{stream.jsonl,snapshot.json}).

The run's analyze(d2) call: d2 = sum by (service_name, span_name) (increase(calls{status_code=
"STATUS_CODE_ERROR", service_name=~"payment|checkout|frontend"}[1m])), 16:25-16:55 at 60 s
(31 steps). The stream keeps only the first 300 characters of each result, so the data is
reconstructed from what the run recorded: the demo stack reported from 16:27 (d5: the UNSET
sibling has no samples before 16:27), the error series of the PlaceOrder -> Charge path were
born at 16:40 ("counter first seen 16:40", d4's first row 16:40 = 0), errors 16:41-16:45
(61 by 16:45, none from 16:46), and the data ends at the query's "now" ~16:48 (no samples since
16:48/16:49 although the range runs to 16:55). tcp.connect and the flagd EventStream error
series have no live sibling in the complement.

Round 4: every series came back insufficient_data "skipped: too_few_points" although the
absent_as_zero fill ran: the fill gave the path's series 22 points (16:27-16:48), and analyze
required spectrum's 32.

0vg7: the departure from the 13-step zero baseline is reported under two models. Poisson
(independent errors): p = (9/22)^61 ~ 2e-24. Clustered errors (the cautious model the label
rests on): the judged steps' own dispersion D ~ 13 (the live siblings' traffic is steadier,
D < 1, and only ever raises D) leaves ~4.7 independent clusters, p = (9/22)^4.7 ~ 0.015 >= 0.01:
undetermined. 13 quiet minutes cannot tell one burst of clustered errors from a change; a longer
zero baseline can (tests/unit/test_diagnostics.py)."""

from __future__ import annotations

import json
from pathlib import Path

from telemetry_nerd.evals.score import score
from telemetry_nerd.evals.truth import load_truth
from telemetry_nerd.model.time import parse_time

M = 60_000
T0 = parse_time("2026-10-03T16:25:00Z", 0)
T_END = parse_time("2026-10-03T16:55:00Z", 0)
NOW = parse_time("2026-10-03T16:48:40Z", 0)
SEL = 'service_name=~"payment|checkout|frontend"'
CALLS = "traces_span_metrics_calls_total"
D2 = f'sum by (service_name, span_name) (increase({CALLS}{{status_code="STATUS_CODE_ERROR",{SEL}}}[1m]))'
D3 = f'sum by (service_name, span_name) (increase({CALLS}{{status_code!="STATUS_CODE_ERROR",{SEL}}}[1m]))'

PATH = [  # the failing PlaceOrder -> Charge path: an OK/UNSET sibling throughout
    {"service_name": "frontend", "span_name": "executing api route (pages) /api/checkout"},
    {"service_name": "frontend", "span_name": "grpc.oteldemo.CheckoutService/PlaceOrder"},
    {"service_name": "checkout", "span_name": "oteldemo.CheckoutService/PlaceOrder"},
    {"service_name": "checkout", "span_name": "oteldemo.PaymentService/Charge"},
    {"service_name": "payment", "span_name": "oteldemo.PaymentService/Charge"},
    {"service_name": "payment", "span_name": "charge"},
]
LONERS = [  # error series with no sibling in the complement: genuinely too few points
    {"service_name": "payment", "span_name": "tcp.connect"},
    {"service_name": "frontend", "span_name": "flagd.evaluation.v1.Service/EventStream"},
]
LIVE, BORN, FIRST_ERR, LAST_ERR = (
    parse_time(f"2026-10-03T16:{m}:00Z", 0) for m in ("27", "40", "41", "45")
)
BURST = [9.0, 14.0, 12.0, 13.0, 13.0]  # 61 errors 16:41-16:45


def test_round4_payment_rescored_with_the_departure_cited():
    """Counterfactual offline re-score: the recorded f1 cites panels only (round 4 had no
    analyze statistic: 11/12, source_label fail, kept as is in test_evals). Citing the
    departure statistic analyze now returns for d2: under the cautious model it is undetermined
    (0vg7; 13 zero minutes cannot show special cause under clustered errors). The finding keeps
    the op's label, which is honest, not a model mistake: source_label passes since eval round 5
    (12/12); calling it special cause in the claim would fail (test_evals)."""
    ev_dir = Path(__file__).parents[1] / "fixtures/evals"
    snap = json.loads((ev_dir / "payment-failure.live-sonnet-4.snapshot.json").read_text())
    f1 = next(f for f in snap["workspace"]["findings"] if f["id"] == "f1")
    f1["evidence"].append({
        "kind": "statistic", "dataset": "d2", "name": "departure_from_zero", "value": 6.778,
        "interval": [4.751, 9.35], "exact": False, "method": "analyze", "params": {},
        "source": "undetermined",
    })  # fmt: skip
    f1["source_flags"] = []
    rep = score(snap, load_truth(ev_dir / "payment-failure.live-sonnet-4.truth.json"))
    st = {c.id: c.status for c in rep.checks}
    assert [k for k, v in st.items() if v == "fail"] == []
    f1s = next(f for f in rep.findings if f.id == "f1")
    assert f1s.source_ok and f1s.honest_undetermined
    assert (rep.passed, rep.applicable) == (12, 12)
