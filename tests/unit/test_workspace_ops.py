import asyncio
from typing import ClassVar

import pytest

from telemetry_nerd.model.errors import NotFound
from telemetry_nerd.sources.spec import SourceSpec
from tests.unit.fakes import FakeSource, make_service

FINDING_SCOPE = {
    "source": "default",
    "selector": "up",
    "step": "1m",
    "aggregation": "avg",
    "time_range": {"start_ms": 0, "end_ms": 60_000},
}


def _events(svc, wid, type_):
    with svc.active.using(wid):
        return [e for e in svc.log.since(0) if e.type == type_]


async def test_create_switches_and_old_workspace_is_untouched(tmp_path):
    from telemetry_nerd.workspace.models import FindingIn

    svc = make_service(tmp_path)
    w1 = svc.active.active
    p = svc.ws.workspace.create_panel("q1", {}, [])
    h = svc.ws.objects.create_hypothesis("db is slow", "claude")
    f = svc.ws.objects.create_finding(
        FindingIn(claim="c", scope=FINDING_SCOPE, evidence=[{"kind": "panel", "panel": p.id}]),
        "claude",
    )
    t = svc.ws.objects.create_thread(p.id, None, "user")
    svc.ws.post_message(t.id, "why?", "user")
    svc.set_default_range("now-6h")
    before = svc.ws.snapshot()

    out = await svc.workspaces.create("checkout p99", "why?", "claude")
    assert out["created"] is True
    assert out["previous"] == w1
    assert svc.active.active == out["workspace"]["id"] != w1
    snap = svc.ws.snapshot()
    assert snap["panels"] == [] and snap["findings"] == [] and snap["hypotheses"] == []
    assert snap["threads"] == []
    assert svc.get_default_range() == "now-1h"

    back = await svc.workspaces.switch(w1, "claude")
    assert back["previous"] == out["workspace"]["id"] and "created" not in back
    after = svc.ws.snapshot()
    for key in ("panels", "findings", "hypotheses", "threads"):
        assert after[key] == before[key] != []
    assert [x["id"] for x in after["panels"]] == [p.id]
    assert [x["id"] for x in after["hypotheses"]] == [h.id]
    assert [x["id"] for x in after["findings"]] == [f.id]
    assert [x["id"] for x in after["threads"]] == [t.id]
    assert [x["id"] for x in back["open_threads"]] == [t.id]
    assert svc.get_default_range() == "now-6h"


async def test_switch_events_noop_and_unknown(tmp_path):
    svc = make_service(tmp_path)
    w1 = svc.active.active
    out = await svc.workspaces.create("two", None, "user")
    w2 = out["workspace"]["id"]
    (e,) = _events(svc, w2, "workspace.opened")
    assert (e.klass, e.workspace, e.actor) == ("intentional", w2, "user")
    assert e.payload == {"title": "two", "question": None, "created": True, "from": w1}
    await svc.workspaces.switch(w1, "user")
    (e,) = _events(svc, w1, "workspace.opened")
    assert e.klass == "intentional" and e.payload["from"] == w2 and e.payload["created"] is False
    svc = make_service(tmp_path / "1")
    out = await svc.workspaces.create("two", None, "claude")
    (e,) = _events(svc, out["workspace"]["id"], "workspace.opened")
    assert e.klass == "internal"
    svc = make_service(tmp_path / "2")
    w1 = svc.active.active
    q = svc.active.subscribe()
    out = await svc.workspaces.switch(w1, "user")
    assert out["workspace"]["id"] == out["previous"] == w1
    assert _events(svc, w1, "workspace.opened") == []
    assert q.empty()
    svc = make_service(tmp_path / "3")
    with pytest.raises(NotFound):
        await svc.workspaces.switch("w99", "user")


async def test_archive_refused_for_active_and_undone_by_switching(tmp_path):
    svc = make_service(tmp_path)
    with pytest.raises(ValueError, match="switch to another"):
        svc.workspaces.update(svc.active.active, archived=True, actor="user")
    assert not svc.registry.get(svc.active.active).archived
    svc = make_service(tmp_path / "1")
    w1 = svc.active.active
    await svc.workspaces.create("two", None, "user")
    svc.workspaces.update(w1, archived=True, actor="user")
    assert w1 not in [w["id"] for w in svc.workspaces.list()["workspaces"]]
    assert w1 in [w["id"] for w in svc.workspaces.list(include_archived=True)["workspaces"]]
    out = await svc.workspaces.switch(w1, "user")
    assert out["workspace"]["archived"] is False
    assert svc.active.active == w1
    svc = make_service(tmp_path / "2")
    w1 = svc.active.active
    await svc.workspaces.create("two", None, "user")
    svc.workspaces.update(w1, archived=True, actor="user")
    before = len(_events(svc, w1, "workspace.updated"))
    out = await svc.workspaces.switch(w1, "user")
    assert out["workspace"]["archived"] is False and not svc.registry.get(w1).archived
    assert len(_events(svc, w1, "workspace.updated")) == before
    assert len(_events(svc, w1, "workspace.opened")) == 1


async def test_update_list_and_notify(tmp_path):
    svc = make_service(tmp_path)
    w1 = svc.active.active
    svc.workspaces.update(w1, title="renamed", actor="user")
    svc.workspaces.update(w1, title="renamed", actor="user")  # nothing changed
    (e,) = _events(svc, w1, "workspace.updated")
    assert e.payload == {"title": "renamed"} and e.klass == "ambient"
    with pytest.raises(ValueError):
        svc.workspaces.update(w1, title=" ", actor="user")
    from telemetry_nerd.channel.format import describe_event

    svc = make_service(tmp_path / "1")
    w1 = svc.active.active
    svc.workspaces.update(w1, question="why?", actor="user")
    info = svc.workspaces.update(w1, question="", actor="user")
    assert info.question is None and svc.registry.get(w1).question is None
    e = _events(svc, w1, "workspace.updated")[-1]
    assert e.payload == {"question": None}
    assert describe_event(e) == "user cleared the question of w1"
    svc.workspaces.update(w1, title="still", actor="user")  # None leaves the question alone
    assert svc.registry.get(w1).question is None
    svc = make_service(tmp_path / "2")
    for i in range(3):
        await svc.workspaces.create(f"w{i}", None, "claude")
    out = svc.workspaces.list(limit=2)
    assert len(out["workspaces"]) == 2 and out["more"] == 2 and out["active"] == svc.active.active
    svc = make_service(tmp_path / "3")
    q = svc.active.subscribe()
    out = await svc.workspaces.create("two", None, "user")
    frame = q.get_nowait()
    assert frame["kind"] == "workspace" and frame["active"]["id"] == out["workspace"]["id"]
    svc.workspaces.update(out["workspace"]["id"], title="three", actor="user")
    assert q.get_nowait()["active"]["title"] == "three"


async def _connect_vm(svc, name="vm", url="http://vm:8428"):
    await svc.source_connect(SourceSpec(name=name, url=url))


async def test_sources_are_recorded_on_query_and_restored_on_switch(tmp_path):
    svc = make_service(tmp_path)
    w1 = svc.active.active
    w2 = (await svc.workspaces.create("two", None, "claude"))["workspace"]["id"]
    await _connect_vm(svc)
    await svc.query("up", source="vm")
    assert list(svc.registry.sources(w2)) == ["vm"]
    assert svc.registry.sources(w1) == {}
    await svc.source_disconnect("vm")
    assert "vm" not in svc.sources
    back = await svc.workspaces.switch(w1, "claude")
    assert back["sources"] == []
    out = await svc.workspaces.switch(w2, "claude")
    assert out["sources"] == [{"name": "vm", "status": "restored"}]
    assert "vm" in svc.sources
    again = await svc.workspaces.restore_sources(w2)
    assert again == [{"name": "vm", "status": "connected"}]
    svc = make_service(tmp_path / "1")
    await svc.query("up")
    assert svc.registry.sources(svc.active.active) == {}
    svc = make_service(tmp_path / "2")
    await _connect_vm(svc)
    with pytest.raises(Exception, match="step must be positive"):
        await svc.query("up", step="0s", source="vm")
    assert svc.registry.sources(svc.active.active) == {}
    await svc.query("up", source="vm")
    assert list(svc.registry.sources(svc.active.active)) == ["vm"]
    svc = make_service(tmp_path / "3")
    w1 = svc.active.active
    await _connect_vm(svc)
    await svc.query("up", source="vm")
    await svc.source_connect(SourceSpec(name="vm", url="http://moved:8428"), replace=True)
    await svc.query("up", source="vm")
    assert svc.registry.sources(w1)["vm"]["url"] == "http://moved:8428"
    await svc.workspaces.create("two", None, "claude")
    (res,) = (await svc.workspaces.switch(w1, "claude"))["sources"]
    assert res == {"name": "vm", "status": "connected"}  # not a stale 'conflict'


async def test_restore_reports_name_conflicts(tmp_path):
    svc = make_service(tmp_path)
    w1 = svc.active.active
    await _connect_vm(svc)
    await svc.query("up", source="vm")
    await svc.workspaces.create("two", None, "claude")
    await svc.source_disconnect("vm")
    await _connect_vm(svc, url="http://other:8428")
    (res,) = (await svc.workspaces.switch(w1, "claude"))["sources"]
    assert res["name"] == "vm" and res["status"] == "conflict" and "another name" in res["hint"]
    assert svc.sources.spec("vm").url == "http://other:8428"  # never overridden
    from tests.unit.fakes import FakeSource

    svc = make_service(tmp_path / "1")
    wid = svc.active.active
    live = FakeSource()
    svc.sources.attach("settings-src", live)  # live, settings-owned: no runtime spec
    assert svc.sources.spec("settings-src") is None
    svc.registry.note_source(wid, "settings-src", {"name": "settings-src", "url": "http://x:1"})
    (res,) = await svc.workspaces.restore_sources(wid)
    assert res["name"] == "settings-src" and res["status"] == "conflict"
    assert "another name" in res["hint"]
    assert svc.sources["settings-src"] is live and svc.sources.spec("settings-src") is None


async def test_restore_failures_noops_and_reconnects(tmp_path, monkeypatch):
    def factory(spec):
        if spec.url.startswith("http://dead"):
            raise RuntimeError("boom")
        from tests.unit.fakes import fake_factory

        return fake_factory(spec)

    svc = make_service(tmp_path, factory=factory)
    w1 = svc.active.active
    svc.registry.note_source(w1, "dead", {"name": "dead", "url": "http://dead:1"})
    await svc.workspaces.create("two", None, "claude")
    (res,) = (await svc.workspaces.switch(w1, "claude"))["sources"]
    assert res["status"] == "failed" and "boom" in res["error"]
    svc = make_service(tmp_path / "1")
    w1 = svc.active.active
    await _connect_vm(svc)
    await svc.query("up", source="vm")
    await svc.source_disconnect("vm")
    calls = []

    async def spy(spec, **kw):
        calls.append(spec.name)

    monkeypatch.setattr(svc.workspaces, "_connect", spy)
    out = await svc.workspaces.switch(w1, "claude")
    assert calls == []  # no network probe on a no-op
    (res,) = out["sources"]
    assert (res["name"], res["status"]) == ("vm", "disconnected")
    assert "source_connect" in res["hint"] and "switch away and back" in res["hint"]
    monkeypatch.undo()
    svc = make_service(tmp_path / "2")
    await _connect_vm(svc)
    await svc.query("up", source="vm")
    wid = svc.active.active
    svc.sources._live.pop("vm")  # spec persisted and recorded, but the source is not live
    assert svc.sources.spec("vm") is not None and "vm" not in svc.sources
    calls = []
    real = svc.workspaces._connect

    async def spy(spec, **kw):
        calls.append((spec.name, kw))
        return await real(spec, **kw)

    monkeypatch.setattr(svc.workspaces, "_connect", spy)
    assert await svc.workspaces.restore_sources(wid) == [{"name": "vm", "status": "restored"}]
    assert calls == [("vm", {"replace": True, "actor": "system"})]
    assert "vm" in svc.sources


async def test_switch_notifies_before_restoring_sources(tmp_path, monkeypatch):
    """A slow, failing or cancelled source restore must not delay or skip the UI frame."""
    svc = make_service(tmp_path)
    w1 = svc.active.active
    w2 = (await svc.workspaces.create("two", None, "user"))["workspace"]["id"]
    q = svc.active.subscribe()
    for error, target in ((RuntimeError("restore blew up"), w1), (asyncio.CancelledError(), w2)):

        async def boom(wid, error=error):
            raise error

        monkeypatch.setattr(svc.workspaces, "restore_sources", boom)
        with pytest.raises(type(error)):
            await svc.workspaces.switch(target, "user")
        assert svc.active.active == target
        assert q.get_nowait()["active"]["id"] == target


# po6r hardening ----------------------------------------------------------


class _Yielding(FakeSource):
    """A source whose probe yields, so concurrent connects interleave; records closes."""

    closed: ClassVar[list] = []

    async def probe(self):
        await asyncio.sleep(0)
        return await super().probe()

    async def aclose(self):
        self.closed.append(self)


def _yielding_service(tmp_path, monkeypatch):
    monkeypatch.setattr(_Yielding, "closed", [])
    built = []

    def factory(spec):
        built.append(_Yielding(name=spec.name, identity=f"fake|{spec.url}"))
        return built[-1]

    return make_service(tmp_path, factory=factory), built


async def test_concurrent_restores_and_connects_build_and_close_sources_once(tmp_path, monkeypatch):
    svc, built = _yielding_service(tmp_path, monkeypatch)
    w1 = svc.active.active
    await _connect_vm(svc)
    await svc.query("up", source="vm")
    await svc.workspaces.create("two", None, "claude")
    await svc.source_disconnect("vm")
    built.clear()
    a, b = await asyncio.gather(
        svc.workspaces.restore_sources(w1), svc.workspaces.restore_sources(w1)
    )
    assert sorted(r["status"] for r in a + b) == ["connected", "restored"]
    assert len(built) == 1
    svc, _ = _yielding_service(tmp_path / "1", monkeypatch)
    spec = SourceSpec(name="vm", url="http://vm:8428")
    results = await asyncio.gather(
        svc.source_connect(spec), svc.source_connect(spec), return_exceptions=True
    )
    errors = [r for r in results if isinstance(r, Exception)]
    assert len(errors) == 1 and "already exists" in str(errors[0])
    assert len(_Yielding.closed) == 1 and _Yielding.closed[0] is not svc.sources.get("vm")

    class Cancelled(_Yielding):
        async def probe(self):
            raise asyncio.CancelledError

    monkeypatch.setattr(_Yielding, "closed", [])
    svc = make_service(tmp_path / "2", factory=lambda spec: Cancelled(name=spec.name))
    with pytest.raises(asyncio.CancelledError):
        await svc.source_connect(SourceSpec(name="vm", url="http://vm:8428"))
    assert len(_Yielding.closed) == 1 and "vm" not in svc.sources


async def test_open_threads_follow_the_open_definition(tmp_path):
    """Soft-deleted threads and messages count the same way for the count, the list and its text."""
    svc = make_service(tmp_path)
    w1 = svc.active.active
    keep = svc.ws.objects.create_thread(None, None, "user")
    svc.ws.post_message(keep.id, "open?", "user")
    gone = svc.ws.objects.create_thread(None, None, "user")
    svc.ws.post_message(gone.id, "deleted", "user")
    svc.registry._con.execute("UPDATE objects SET deleted = 1 WHERE id = ?", (gone.id,))
    assert [t["id"] for t in svc.ws.open_threads()] == [keep.id]
    assert svc.registry.get(w1).counts["open_threads"] == 1
    svc = make_service(tmp_path / "1")
    t = svc.ws.objects.create_thread(None, None, "user")
    svc.ws.post_message(t.id, "why?", "user")
    reply = svc.ws.objects.add_message(t.id, "because", "claude")
    svc.registry._con.execute("UPDATE objects SET deleted = 1 WHERE id = ?", (reply.id,))
    listed = svc.ws.open_threads()
    assert svc.registry.get(svc.active.active).counts["open_threads"] == len(listed)
    assert all(x["last"] != "because" for x in listed)
