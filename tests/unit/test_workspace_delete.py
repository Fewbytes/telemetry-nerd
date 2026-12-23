"""Deleting an archived workspace with the reference sweep (bead m8fh; spec "Delete")."""

import json

import pytest
from starlette.testclient import TestClient

from telemetry_nerd.api.app import create_app
from telemetry_nerd.mcp.server import build_mcp
from telemetry_nerd.model.errors import NotFound
from telemetry_nerd.workspace import sweep
from telemetry_nerd.workspace.models import FindingIn, GapIn
from tests.unit.fakes import make_service
from tests.unit.test_code_ops import PUT_BARE, FakeKernels
from tests.unit.test_mcp_workspaces import call

HOSTS = ["testserver"]


class StoppableKernels(FakeKernels):
    def __init__(self) -> None:
        super().__init__()
        self.stopped: list[str] = []

    async def shutdown(self, workspace_id: str) -> None:
        self.stopped.append(workspace_id)


@pytest.fixture
def kernels():
    return StoppableKernels()


@pytest.fixture
def svc(tmp_path, kernels):
    return make_service(tmp_path, kernels=kernels, runs_root=tmp_path / "runs")


def _scope(svc, dataset):
    meta = svc.datasets.meta(dataset)
    return {
        "source": "default", "selector": "up", "step": "15s", "aggregation": "mean",
        "time_range": {"start_ms": meta.start_ms, "end_ms": meta.end_ms},
    }  # fmt: skip


async def _put_away(svc, wid, actor="claude"):
    """Make another workspace active and archive `wid` (what delete requires)."""
    if svc.active.active == wid:
        await svc.workspaces.create("next", None, actor)
    svc.workspaces.update(wid, archived=True, actor=actor)


def _rows(svc, table, wid):
    (n,) = svc.workspace.connection.execute(
        f"SELECT count(*) FROM {table} WHERE workspace = ?", (wid,)
    ).fetchone()
    return n


async def test_delete_sweeps_datasets_catalog_pointers_run_dirs_and_kernel(svc, kernels):
    w1 = svc.active.active
    shared = (await svc.query("up", "now-2h", "now-1h"))["dataset"]
    private = (await svc.query("up", "now-3h", "now-2h"))["dataset"]
    p_shared = svc.show(shared, "Shared level?").panel
    p_private = svc.show(private, "Private level?").panel
    f = svc.ws.finding_create(
        FindingIn.model_validate({
            "claim": "level", "scope": _scope(svc, private),
            "evidence": [{"kind": "panel", "panel": p_private.id}],
        }),
        "claude",
    )  # fmt: skip
    gap = svc.ws.gap_create(GapIn(missing_signal="x", needed_for="y"), "claude")
    node = await svc.code.run("x = 1")
    run_dir = svc.code.runs.run_dir(node.id)
    assert run_dir.is_dir()
    svc.ws.samples.set_finding("default", "up", "negative", f.id)
    svc.ws.relations.set_binding_gap("catalog", "default", "red", "checkout", "rate", gap.id)

    out = await svc.workspaces.create("w2", None, "claude")
    w2 = out["workspace"]["id"]
    other = svc.ws.workspace.create_panel("Same data here?", {}, [shared])  # in w2
    other_f = svc.ws.objects.create_hypothesis("w2's own", "claude")
    svc.ws.samples.set_finding("default", "up", "decreasing", other_f.id)  # not w1's
    svc.workspaces.update(w1, archived=True, actor="claude")

    res = await svc.workspaces.delete(w1, confirm=w1, actor="user")

    assert res["deleted"] == w1 and res["datasets_kept"] == [shared]
    assert svc.datasets.exists(shared) and not svc.datasets.exists(private)
    assert res["removed"]["datasets"] == 1 and res["removed"]["run_dirs"] == 1
    assert res["removed"]["catalog_pointers"] == 2
    assert svc.ws.samples.finding("default", "up", "negative") is None
    assert svc.ws.relations.binding_gaps("catalog", "default", "red", "checkout") == {}
    assert svc.ws.samples.finding("default", "up", "decreasing") == other_f.id
    assert not run_dir.exists() and kernels.stopped == [w1]
    with pytest.raises(NotFound):
        svc.registry.get(w1)
    for table in ("panels", "objects", "events", "node", "edge"):
        assert _rows(svc, table, w1) == 0, table
    with pytest.raises(NotFound):
        svc.ws.workspace.get_panel(p_shared.id)
    assert svc.ws.workspace.get_panel(other.id).dataset_ids == [shared]
    assert w1 not in [w["id"] for w in svc.workspaces.list(include_archived=True)["workspaces"]]
    # logged where the user is now, ambient for a user delete
    with svc.active.using(w2):
        (e,) = [e for e in svc.log.since(0) if e.type == "workspace.deleted"]
    assert (e.object_id, e.klass, e.payload["title"]) == (w1, "ambient", "Workspace 1")
    with pytest.raises(NotFound):
        await svc.workspaces.delete(w1, confirm=w1, actor="user")


async def test_a_parent_of_a_dataset_used_elsewhere_stays(svc):
    w1 = svc.active.active
    d1 = (await svc.query("up", "now-2h", "now-1h"))["dataset"]
    svc.show(d1, "Raw?")
    (child,) = (await svc.code.run(PUT_BARE.replace("d1", d1), [d1])).outputs
    out = await svc.workspaces.create("w2", None, "claude")
    with svc.active.using(out["workspace"]["id"]):
        svc.ws.workspace.create_panel("Derived?", {}, [child.dataset])
    svc.workspaces.update(w1, archived=True, actor="claude")
    res = await svc.workspaces.delete(w1, confirm=w1, actor="claude")
    assert res["datasets_kept"] == [d1, child.dataset]
    assert svc.datasets.exists(d1) and svc.datasets.exists(child.dataset)


async def test_refusals_leave_everything(svc):
    w1 = svc.active.active
    with pytest.raises(ValueError, match="active workspace"):
        await svc.workspaces.delete(w1, confirm=w1, actor="user")
    out = await svc.workspaces.create("w2", None, "claude")
    w2 = out["workspace"]["id"]
    with pytest.raises(ValueError, match="archive it first"):
        await svc.workspaces.delete(w1, confirm=w1, actor="user")
    svc.workspaces.update(w1, archived=True, actor="user")
    for confirm in (None, "", w2):
        with pytest.raises(ValueError, match="irreversible"):
            await svc.workspaces.delete(w1, confirm=confirm, actor="user")
    charts = svc.registry.ensure_charts().id
    with pytest.raises(ValueError, match="Charts"):
        await svc.workspaces.delete(charts, confirm=charts, actor="user")
    with pytest.raises(NotFound):
        await svc.workspaces.delete("w99", confirm="w99", actor="user")
    assert svc.registry.get(w1).archived


async def test_cited_from_another_workspace_is_named_then_deleted_on_confirm(svc):
    """Delete is delete: a citation from elsewhere is named in the confirm prompt, does not
    stop a confirmed delete, and the citing workspace still reads with the id dangling."""
    w1 = svc.active.active
    d = (await svc.query("up", "now-2h", "now-1h"))["dataset"]
    p = svc.show(d, "Level?").panel
    out = await svc.workspaces.create("w2", None, "claude")
    w2 = out["workspace"]["id"]
    f = svc.ws.finding_create(
        FindingIn.model_validate({
            "claim": "cites w1", "scope": _scope(svc, d),
            "evidence": [{"kind": "panel", "panel": p.id}],
        }),
        "claude",
    )  # fmt: skip
    svc.workspaces.update(w1, archived=True, actor="user")
    with pytest.raises(ValueError, match=rf"irreversible; .*{f.id} in {w2} cites {p.id}"):
        await svc.workspaces.delete(w1, confirm=None, actor="user")
    assert svc.registry.get(w1).archived
    res = await svc.workspaces.delete(w1, confirm=w1, actor="user")
    assert res["deleted"] == w1 and res["cited_by_total"] >= 1
    assert any(f.id in c for c in res["cited_by"])
    with pytest.raises(NotFound):
        svc.registry.get(w1)
    (edges,) = svc.workspace.connection.execute(
        "SELECT count(*) FROM edge WHERE from_id = ? OR to_id = ?", (p.id, p.id)
    ).fetchone()
    assert edges == 0
    # the citing finding stays, its evidence id dangling; w2 still renders
    assert svc.ws.objects.get_finding(f.id).id == f.id
    snap = svc.ws.snapshot()
    assert f.id in json.dumps(snap)


async def test_an_interrupted_delete_finishes_when_run_again(svc, monkeypatch):
    w1 = svc.active.active
    d = (await svc.query("up", "now-2h", "now-1h"))["dataset"]
    svc.show(d, "Level?")
    node = await svc.code.run("x = 1")
    await _put_away(svc, w1)

    def crash(*a, **k):
        raise RuntimeError("daemon killed")

    real = sweep.delete_rows
    monkeypatch.setattr(sweep, "delete_rows", crash)
    with pytest.raises(RuntimeError):
        await svc.workspaces.delete(w1, confirm=w1, actor="user")
    # the files and datasets went first; the workspace is still there, archived, and whole
    assert not svc.datasets.exists(d) and not svc.code.runs.run_dir(node.id).exists()
    assert svc.registry.get(w1).archived and _rows(svc, "panels", w1) == 1
    monkeypatch.setattr(sweep, "delete_rows", real)
    res = await svc.workspaces.delete(w1, confirm=w1, actor="user")
    assert res["deleted"] == w1 and res["removed"]["panels"] == 1
    assert res["removed"]["datasets"] == 0  # already gone
    with pytest.raises(NotFound):
        svc.registry.get(w1)


async def test_switching_to_a_workspace_being_deleted_is_refused(svc):
    w1 = svc.active.active
    await _put_away(svc, w1)
    svc.workspaces._deleting.add(w1)
    with pytest.raises(ValueError, match="being deleted"):
        await svc.workspaces.switch(w1, "user")
    with pytest.raises(ValueError, match="being deleted"):
        svc.workspaces.update(w1, archived=False, actor="user")


async def test_http_route(tmp_path):
    service = make_service(tmp_path)
    w1 = service.active.active
    with TestClient(create_app(service, allowed_hosts=HOSTS)) as client:
        w2 = client.post("/api/workspaces", json={"title": "next"}).json()["workspace"]["id"]
        r = client.post(f"/api/workspaces/{w1}/delete", json={"confirm": w1})
        assert r.status_code == 400 and "archive it first" in r.json()["error"]
        client.post(f"/api/workspaces/{w1}/update", json={"archived": True})
        r = client.post(f"/api/workspaces/{w1}/delete", json={})
        assert r.status_code == 400 and "irreversible" in r.json()["error"]
        r = client.post(f"/api/workspaces/{w1}/delete", json={"confirm": w1})
        assert r.status_code == 200 and r.json()["deleted"] == w1
        r = client.post(f"/api/workspaces/{w1}/delete", json={"confirm": w1})
        assert r.status_code == 404
        listed = client.get("/api/workspaces?archived=1").json()["workspaces"]
        assert [w["id"] for w in listed] == [w2]


async def test_mcp_tool(tmp_path):
    svc = make_service(tmp_path)
    mcp = build_mcp(svc, "http://x")
    w1 = svc.active.active
    await _put_away(svc, w1)
    out = json.loads(await call(mcp, "workspace_delete", {"id": w1, "confirm": w1}))
    assert out["deleted"] == w1 and set(out["removed"]) == {
        "panels", "objects", "events", "datasets", "run_dirs", "catalog_pointers",
        "edges_elsewhere",
    }  # fmt: skip
    assert len(json.dumps(out)) < 2048
