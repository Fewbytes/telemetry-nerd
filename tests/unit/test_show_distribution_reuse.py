"""show on a dataset and time ranges an open distribution panel already draws switches that
panel's view instead of drawing a duplicate (bead ferf); each view keeps its own question
(bead uqxp)."""

import pytest

from telemetry_nerd.charts.spec import Window
from tests.unit.fakes import make_service


async def _dist(tmp_path):
    svc = make_service(tmp_path)
    out = await svc.query_distribution(
        "lat_bucket", by=["instance"], start="now-2h", end="now-1h", step="1m"
    )
    meta = svc.datasets.meta(out["dataset"])
    a = meta.start_ms + 10 * 60_000
    return svc, out["dataset"], a


def _win(a, minutes=10, label="spike"):
    return Window(start_ms=a, end_ms=a + minutes * 60_000, label=label)


async def test_same_dataset_and_windows_switch_the_open_panels_view(tmp_path):
    svc, ds, a = await _dist(tmp_path)
    first = svc.show(
        ds, "How is checkout latency distributed?", mark="histogram", windows=[_win(a)]
    )
    assert not first.reused
    assert first.panel.spec["view_questions"] == {
        "histogram": "How is checkout latency distributed?"
    }
    # labels do not make another dataset: the same time ranges are the same data
    again = svc.show(
        ds, "How heavy is the latency tail?", mark="ccdf", windows=[_win(a, label="other")]
    )
    assert again.reused and again.panel.id == first.panel.id
    assert [p.id for p in svc.workspace.list_panels()] == [first.panel.id]
    p = svc.workspace.get_panel(first.panel.id)
    assert p.spec["layers"][0]["mark"] == "ccdf"  # the panel now opens on the CCDF
    assert p.spec["view_questions"] == {
        "histogram": "How is checkout latency distributed?",
        "ccdf": "How heavy is the latency tail?",
    }
    assert p.question == "How is checkout latency distributed?"  # the panel's first question
    assert any(i.rule == "reused_panel" for i in again.issues)
    assert svc.panel_data(p.id, 600)["mark"] == "ccdf"
    ev = [e for e in svc.log.since(0) if e.type == "panel.view_switched"]
    assert [(e.object_id, e.payload["view"], e.payload["from"]) for e in ev] == [
        (p.id, "ccdf", "histogram")
    ]
    # a third view; asking the first view again keeps one panel and updates its question
    svc.show(ds, "What is p99?", mark="quantile_curve", windows=[_win(a)])
    back = svc.show(ds, "Where does most latency sit?", mark="histogram", windows=[_win(a)])
    assert back.reused and back.panel.spec["layers"][0]["mark"] == "histogram"
    assert back.panel.spec["view_questions"]["histogram"] == "Where does most latency sit?"
    assert len(svc.workspace.list_panels()) == 1


async def test_other_windows_dataset_closed_panel_or_unit_draw_a_new_panel(tmp_path):
    svc, ds, a = await _dist(tmp_path)
    first = svc.show(ds, "Dist?", mark="histogram", windows=[_win(a)])
    other = svc.show(ds, "Dist later?", mark="ccdf", windows=[_win(a + 20 * 60_000)])
    assert not other.reused and other.panel.id != first.panel.id
    two = svc.show(ds, "Before vs after?", mark="ecdf", windows=[_win(a), _win(a + 20 * 60_000)])
    assert not two.reused and two.panel.id not in (first.panel.id, other.panel.id)
    # Q-Q is a toggle of a two-range panel: reused
    qq = svc.show(ds, "Same shape?", mark="qq", windows=[_win(a), _win(a + 20 * 60_000)])
    assert qq.reused and qq.panel.id == two.panel.id
    # heatmap (mark auto) is not a distribution view toggle
    heat = svc.show(ds, "Over time?")
    assert not heat.reused
    # a closed panel is not reused
    svc.ws.close_panel(first.panel.id, "user")
    fresh = svc.show(ds, "Dist again?", mark="ccdf", windows=[_win(a)])
    assert not fresh.reused and fresh.panel.id != first.panel.id
    # an explicit unit the panel does not carry is another chart
    unit = svc.show(ds, "Dist in s?", mark="ecdf", windows=[_win(a)], unit="ms")
    assert not unit.reused
    # another dataset of the same metric is another panel
    out2 = await svc.query_distribution(
        "lat_bucket", by=["instance"], start="now-2h", end="now-1h", step="1m"
    )
    assert out2["dataset"] != ds
    assert not svc.show(out2["dataset"], "Dist?", mark="histogram", windows=[_win(a)]).reused


async def test_reuse_seeds_view_questions_of_an_older_panel_and_needs_a_question(tmp_path):
    svc, ds, a = await _dist(tmp_path)
    first = svc.show(ds, "Old question?", mark="ecdf", windows=[_win(a)])
    spec = {**first.panel.spec}
    spec.pop("view_questions")  # a panel drawn before views carried questions
    svc.workspace.set_spec(first.panel.id, spec)
    res = svc.show(ds, "Tail?", mark="ccdf", windows=[_win(a)])
    assert res.reused
    assert res.panel.spec["view_questions"] == {"ecdf": "Old question?", "ccdf": "Tail?"}
    with pytest.raises(ValueError, match="explicit question"):
        svc.show(ds, "  ", mark="histogram", windows=[_win(a)])
