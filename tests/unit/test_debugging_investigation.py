"""Acceptance evidence for the debugging toolchain (design-docs/debugging-toolchain.md section 4,
child 5): an investigation with two parallel lines and two jointly confirmed causes, built only
through `graph_link` and judged by the graph's own checks."""

from __future__ import annotations

import pytest

from telemetry_nerd.workspace.graph import GraphError, GraphView

from .fakes import make_service

SYMPTOM = "checkout-p99-high"
POOL_LINE = "h-db-pool-saturated"
GC_LINE = "h-gc-pauses"
SHARED_ASSUMPTION = "a-traffic-is-normal"


@pytest.fixture
def ws(tmp_path):
    return make_service(tmp_path).ws


def link(ws, from_id, to_id, relation, **kw) -> GraphView:
    return ws.graph_link(from_id, to_id, relation, "claude", **kw)


def statuses(view: GraphView) -> dict[str, str]:
    return {n.id: n.status for n in view.nodes}


def investigate_two_lines(ws) -> GraphView:
    """Two competing hypotheses for one symptom, each with its own assumption and finding, both
    resting on the assumption that traffic is the usual profile. Both are confirmed: the symptom
    has two causes, not one."""
    for line, own_assumption, finding in (
        (POOL_LINE, "a-pool-size-is-default", "f-pool-wait-correlates"),
        (GC_LINE, "a-heap-is-default", "f-gc-pause-correlates"),
    ):
        link(ws, line, SYMPTOM, "explains", from_kind="hypothesis", to_kind="symptom")
        link(ws, line, own_assumption, "depends_on", to_kind="assumption")
        link(ws, line, SHARED_ASSUMPTION, "depends_on", to_kind="assumption")
        link(ws, f"p-{finding}", finding, "supports", from_kind="evidence", to_kind="finding")
        link(ws, finding, line, "supports", from_kind="finding", to_status="confirmed")
    return ws.graph_show()


def test_two_lines_confirm_two_causes_of_one_symptom_and_pass_every_check(ws):
    view = investigate_two_lines(ws)
    assert view.problems == []
    assert statuses(view)[POOL_LINE] == statuses(view)[GC_LINE] == "confirmed"
    explained = {e.from_id for e in view.edges if e.relation == "explains" and e.to_id == SYMPTOM}
    assert explained == {POOL_LINE, GC_LINE}


def test_refuting_the_shared_assumption_marks_both_lines_stale_and_keeps_own_assumptions(ws):
    investigate_two_lines(ws)
    view = link(
        ws, "f-traffic-was-a-spike", SHARED_ASSUMPTION, "refutes",
        from_kind="finding", to_status="refuted",
    )  # fmt: skip
    after = statuses(view)
    assert after[POOL_LINE] == after[GC_LINE] == "stale"
    assert after["a-pool-size-is-default"] == after["a-heap-is-default"] == "assumed"
    assert view.problems == []


def test_a_line_cannot_depend_on_the_refuted_shared_assumption_again(ws):
    investigate_two_lines(ws)
    link(ws, "f-traffic-was-a-spike", SHARED_ASSUMPTION, "refutes",
         from_kind="finding", to_status="refuted")  # fmt: skip
    before = ws.graph_show()
    with pytest.raises(GraphError, match="refuted"):
        link(ws, "h-new-line", SHARED_ASSUMPTION, "depends_on", from_kind="hypothesis")
    assert ws.graph_show() == before
