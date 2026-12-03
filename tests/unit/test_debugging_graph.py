"""The debugging graph (design-docs/debugging-toolchain.md section 3): node/edge tables in the
workspace file, linked through `graph_link` and read through `graph_show`."""

from __future__ import annotations

import json

import pytest

from telemetry_nerd.mcp.server import build_mcp
from telemetry_nerd.workspace.graph import GraphError, GraphView

from .fakes import make_service
from .test_mcp import call, text_of


@pytest.fixture
def ws(tmp_path):
    return make_service(tmp_path).ws


def link(ws, from_id, to_id, relation, **kw) -> GraphView:
    return ws.graph_link(from_id, to_id, relation, "claude", **kw)


def statuses(view: GraphView) -> dict[str, str]:
    return {n.id: n.status for n in view.nodes}


def refuse(ws, from_id, to_id, relation, **kw) -> str:
    """The refusal message; the graph is asserted unchanged."""
    before = ws.graph_show()
    with pytest.raises(GraphError) as e:
        link(ws, from_id, to_id, relation, **kw)
    assert ws.graph_show() == before
    return str(e.value)


def test_link_reads_kind_from_hypothesis_object_and_starts_it_proposed(ws):
    h = ws.hypothesis_create("checkout is saturated", "claude")
    view = link(ws, h.id, "s1", "explains", to_kind="symptom")
    assert statuses(view) == {h.id: "proposed", "s1": "recorded"}
    assert [(e.from_id, e.to_id, e.relation) for e in view.edges] == [(h.id, "s1", "explains")]
    assert view.problems == []


def test_repeated_link_adds_no_second_edge(ws):
    link(ws, "h1", "s1", "explains", from_kind="hypothesis", to_kind="symptom")
    view = link(ws, "h1", "s1", "explains")
    assert len(view.edges) == 1


def test_refuting_an_assumption_marks_dependents_stale_through_the_chain(ws):
    # h1 and h2 are two lines sharing a1; h3 hangs off a2, which itself rests on a1; h4 does not
    link(ws, "h1", "a1", "depends_on", from_kind="hypothesis", to_kind="assumption")
    link(ws, "h2", "a1", "depends_on", from_kind="hypothesis")
    link(ws, "a2", "a1", "depends_on", from_kind="assumption")
    link(ws, "h3", "a2", "depends_on", from_kind="hypothesis")
    link(ws, "h4", "a3", "depends_on", from_kind="hypothesis", to_kind="assumption")
    view = link(ws, "f1", "a1", "refutes", from_kind="finding", to_status="refuted")
    assert statuses(view) == {
        "a1": "refuted", "a2": "stale", "a3": "assumed", "f1": "recorded",
        "h1": "stale", "h2": "stale", "h3": "stale", "h4": "proposed",
    }  # fmt: skip


def test_cycle_is_refused(ws):
    link(ws, "h1", "h2", "explains", from_kind="hypothesis", to_kind="hypothesis")
    link(ws, "h2", "h3", "explains", from_kind="hypothesis", to_kind="hypothesis")
    assert "cycle" in refuse(ws, "h3", "h1", "explains", from_kind="hypothesis")


def test_hypothesis_cannot_be_confirmed_without_a_supports_edge(ws):
    link(ws, "h1", "s1", "explains", from_kind="hypothesis", to_kind="symptom")
    assert "nothing supports it" in refuse(ws, "f1", "h1", "refutes", from_kind="finding",
                                           to_status="confirmed")  # fmt: skip
    view = link(ws, "f1", "h1", "supports", from_kind="finding", to_status="confirmed")
    assert statuses(view)["h1"] == "confirmed"


def test_confirmed_hypothesis_needs_every_refutation_answered(ws):
    link(ws, "f1", "h1", "supports", from_kind="finding", to_kind="hypothesis",
         to_status="confirmed")  # fmt: skip
    assert "f2 refutes it" in refuse(ws, "f2", "h1", "refutes", from_kind="finding")
    link(ws, "f3", "f2", "refutes", from_kind="finding", to_kind="finding")
    view = link(ws, "f2", "h1", "refutes")
    assert statuses(view)["h1"] == "confirmed"


def test_depends_on_a_refuted_assumption_is_refused(ws):
    link(ws, "f1", "a1", "refutes", from_kind="finding", to_kind="assumption",
         to_status="refuted")  # fmt: skip
    msg = refuse(ws, "h1", "a1", "depends_on", from_kind="hypothesis")
    assert "h1 depends_on a1, which is refuted" in msg


def test_endpoint_kinds_are_enforced(ws):
    msg = refuse(ws, "h1", "a1", "supports", from_kind="hypothesis", to_kind="assumption")
    assert "supports links evidence/finding to assumption/finding/hypothesis" in msg


def test_unknown_id_without_a_kind_is_refused_naming_the_kinds(ws):
    assert "pass its kind" in refuse(ws, "zz9", "a1", "refutes", to_kind="assumption")


def test_status_must_fit_the_target_kind(ws):
    msg = refuse(ws, "h1", "a1", "depends_on", from_kind="hypothesis", to_kind="assumption",
                 to_status="proposed")  # fmt: skip
    assert "the status of kind assumption is one of assumed" in msg


def test_graph_is_kept_per_workspace(tmp_path):
    svc = make_service(tmp_path)
    link(svc.ws, "h1", "s1", "explains", from_kind="hypothesis", to_kind="symptom")
    with svc.active.using("w2"):
        assert svc.ws.graph_show().nodes == []


async def test_mcp_tools_link_and_show_the_graph(tmp_path):
    mcp = build_mcp(make_service(tmp_path), "http://x")
    ok = await call(mcp, "graph_link", {"from_id": "h1", "to_id": "a1", "relation": "depends_on",
                                        "from_kind": "hypothesis", "to_kind": "assumption"})  # fmt: skip
    assert not ok.is_error
    bad = await call(mcp, "graph_link", {"from_id": "a1", "to_id": "h1", "relation": "depends_on"})
    assert bad.is_error and "depends_on links assumption/hypothesis to assumption" in text_of(bad)
    shown = json.loads(text_of(await call(mcp, "graph_show", {})))
    assert shown == {
        "nodes": [{"id": "a1", "kind": "assumption", "status": "assumed"},
                  {"id": "h1", "kind": "hypothesis", "status": "proposed"}],
        "edges": [{"from": "h1", "to": "a1", "relation": "depends_on"}],
        "problems": [],
    }  # fmt: skip
