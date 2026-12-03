"""Evidence links as graph edges (design-docs/debugging-toolchain.md section 6): a finding's stance
on a hypothesis is a supports/refutes edge, a finding records the plot and query it cites, and
databases that stored the old id lists on the hypothesis are migrated."""

from __future__ import annotations

import asyncio
import json

import pytest

from telemetry_nerd.workspace.db import open_workspace_db
from telemetry_nerd.workspace.models import FindingIn

from .fakes import make_service
from .test_workspace_service import finding_in


@pytest.fixture
def svc(tmp_path):
    s = make_service(tmp_path)
    asyncio.run(s.query("up", start="now-1h", end="now"))
    return s


def edges(svc) -> set[tuple[str, str, str]]:
    return {(e.from_id, e.to_id, e.relation) for e in svc.ws.graph_show().edges}


def test_finding_stance_is_a_supports_or_refutes_edge(svc):
    h1 = svc.ws.hypothesis_create("surge", "claude")
    h2 = svc.ws.hypothesis_create("slowdown", "claude")
    links = [{"id": h1.id, "stance": "for"}, {"id": h2.id, "stance": "against"}]
    f = svc.ws.finding_create(finding_in(svc, hypotheses=links), "claude")
    assert {(f.id, h1.id, "supports"), (f.id, h2.id, "refutes")} <= edges(svc)
    assert svc.ws.objects.get_hypothesis(h1.id).evidence_for == [f.id]
    assert svc.ws.objects.get_hypothesis(h2.id).evidence_against == [f.id]


def test_status_change_does_not_store_a_stale_copy_of_the_links(svc):
    h = svc.ws.hypothesis_create("surge", "claude")
    f = svc.ws.finding_create(finding_in(svc, hypotheses=[{"id": h.id, "stance": "for"}]), "claude")
    svc.ws.objects.set_hypothesis_hidden(h.id, True, "dup")
    stored = json.loads(
        svc.ws.objects._db.execute("SELECT data FROM objects WHERE id = ?", (h.id,)).fetchone()[0]
    )
    assert stored["evidence_for"] == []
    assert svc.ws.objects.get_hypothesis(h.id).evidence_for == [f.id]


def test_finding_cites_the_query_dataset_that_produced_it(svc):
    f = svc.ws.finding_create(finding_in(svc, dataset="d1"), "claude")
    view = svc.ws.graph_show()
    assert ("d1", f.id, "supports") in edges(svc)
    assert {n.id: n.kind for n in view.nodes}["d1"] == "evidence"
    assert view.problems == []


def test_finding_cites_the_plot_it_shows(svc):
    panel = svc.show("d1", "why?").panel
    data = FindingIn.model_validate(
        {**finding_in(svc).model_dump(), "evidence": [{"kind": "panel", "panel": panel.id}]}
    )
    f = svc.ws.finding_create(data, "claude")
    assert (panel.id, f.id, "supports") in edges(svc)


def test_old_stored_lists_become_edges_and_keep_their_order(tmp_path):
    path = tmp_path / "w.db"
    con = open_workspace_db(path)
    h = {
        "id": "h1", "statement": "s", "status": "proposed", "author": "claude",
        "evidence_for": ["f1", "f3"], "evidence_against": ["f2"],
        "created_at_ms": 1, "updated_at_ms": 1,
    }  # fmt: skip
    con.execute(
        "INSERT INTO objects (id, kind, anchor, deleted, created_at_ms, data, workspace)"
        " VALUES ('h1', 'hypothesis', NULL, 0, 1, ?, 'w1')",
        (json.dumps(h),),
    )
    con.close()

    migrated = open_workspace_db(path)
    assert set(migrated.execute("SELECT from_id, to_id, relation FROM edge")) == {
        ("f1", "h1", "supports"), ("f3", "h1", "supports"), ("f2", "h1", "refutes"),
    }  # fmt: skip
    stored = json.loads(migrated.execute("SELECT data FROM objects").fetchone()[0])
    assert (stored["evidence_for"], stored["evidence_against"]) == ([], [])
    migrated.close()
    again = open_workspace_db(path)  # idempotent
    assert again.execute("SELECT COUNT(*) FROM edge").fetchone() == (3,)
