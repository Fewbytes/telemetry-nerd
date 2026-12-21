"""t2e5.6: a line panel whose metric type is unknown is drawn under the cautious model."""

from __future__ import annotations

import pytest

from telemetry_nerd.charts.cautious import (
    POSSIBLY_COUNTER,
    TYPE_UNDETERMINED,
    caution_messages,
    only_rises,
    type_caution,
)
from telemetry_nerd.charts.name_facts import facts_from_name

from .fakes import NOW, make_service

MINUTE = 60_000


def judge(expr, merge="sample_mean", asserted=None, representation="bucket_agg"):
    return type_caution(
        asserted_type=asserted,
        representation=representation,
        expr=expr,
        merge=merge,
        lookup=facts_from_name,
    )


def test_nothing_says_what_a_bare_gauge_is_so_its_type_is_undetermined_and_not_merged():
    c = judge("queue_depth")
    assert c.undetermined and not c.mergeable
    assert "no type from the caller, the catalog, the source or the metric name" in c.basis


@pytest.mark.parametrize(
    ("expr", "merge", "asserted", "representation"),
    [
        ("queue_depth", "sample_mean", "gauge", "bucket_agg"),  # the caller said so
        ("http_requests_total", "sample_mean", None, "bucket_agg"),  # the name says counter
        ("rate(http_requests_total[5m])", "time_mean", None, "bucket_agg"),  # the expression
        ("histogram_quantile(0.9, x)", "quantile", None, "bucket_agg"),
        ("x", "sample_mean", None, "quantile"),
    ],
)
def test_a_type_from_the_caller_the_name_or_the_expression_is_determined(
    expr, merge, asserted, representation
):
    c = judge(expr, merge, asserted, representation)
    assert not c.undetermined


def test_a_known_percentile_gauge_is_determined_but_never_merged():
    c = judge("api_latency_p99")
    assert not c.undetermined and not c.mergeable


def test_caller_data_without_a_type_is_undetermined():
    c = judge(None)
    assert c.undetermined and not c.mergeable
    assert judge(None, asserted="gauge").mergeable


def test_only_rising_series_look_like_a_counter_and_anything_else_does_not():
    assert only_rises([[1, 2, 2, 5], [0, None, 3, 4]])
    assert not only_rises([[1, 2, 1, 5]])  # falls once
    assert not only_rises([[3, 3, 3]])  # flat: no rise
    assert not only_rises([[1, 2]])  # too short to tell
    assert not only_rises([])


def test_the_notes_say_undetermined_and_name_rate_only_when_every_series_rises():
    c = judge("queue_depth")
    codes = [code for code, _ in caution_messages(c, rises=False, supplied=False)]
    assert codes == [TYPE_UNDETERMINED]
    notes = dict(caution_messages(c, rises=True, supplied=False))
    assert notes[POSSIBLY_COUNTER].startswith("Type unknown, may need rate()")
    assert "rate(...[$__rate_interval])" in notes[POSSIBLY_COUNTER]
    assert "difference it" in dict(caution_messages(c, rises=True, supplied=True))[POSSIBLY_COUNTER]
    assert caution_messages(judge("queue_depth", asserted="gauge"), True, False) == []


def _rising(n: int) -> list[dict]:
    return [
        {
            "label": "hits",
            "ts": [NOW - (n - 1 - i) * MINUTE for i in range(n)],
            "values": [float(i * i) for i in range(n)],
        }
    ]


def test_supplied_series_of_unknown_type_are_served_at_their_own_step_and_labelled(tmp_path):
    svc = make_service(tmp_path)
    shown = svc.plot_inline("How many hits?", _rising(400))
    data = svc.panel_data(shown.panel.id, width_px=40)  # 400 steps on 40 px: LOD would merge
    assert data["effective_step_ms"] == MINUTE
    assert len(data["series"][0]["ts"]) == 400
    notes = {c["code"]: c["message"] for c in data["located"]}
    assert notes[TYPE_UNDETERMINED].startswith("Type undetermined (no type from the caller")
    assert "may be a percentile" in notes[TYPE_UNDETERMINED]
    assert notes[POSSIBLY_COUNTER].startswith("Type unknown, may need rate()")


def test_a_caller_stated_gauge_is_merged_as_before_and_carries_no_caution(tmp_path):
    from telemetry_nerd.core.service import AssertedFacts

    svc = make_service(tmp_path)
    shown = svc.plot_inline("How many hits?", _rising(400), asserted=AssertedFacts("gauge"))
    data = svc.panel_data(shown.panel.id, width_px=40)
    assert data["effective_step_ms"] > MINUTE
    assert not {TYPE_UNDETERMINED, POSSIBLY_COUNTER} & {c["code"] for c in data["located"]}


def test_supplied_panel_without_bounds_or_unit_has_no_y_reference(tmp_path):
    svc = make_service(tmp_path)
    shown = svc.plot_inline("How many hits?", _rising(5))
    y = svc.workspace.get_panel(shown.panel.id).spec["y"]
    assert y["unit"] is None and y["context"] is None and y["asserted_bounds"] is None
    assert any(i.rule == "unit_unknown" or "unit unknown" in i.message for i in shown.issues)
