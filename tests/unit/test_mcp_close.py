"""panel_close, group_close, charts_clear: close (reversible bookkeeping), never delete."""

from __future__ import annotations

import json

from telemetry_nerd.mcp.server import build_mcp

from .fakes import NOW, make_service
from .test_mcp import call, text_of

SERIES = [{"label": "cats", "ts": [NOW - 60_000, NOW], "values": [1, 4]}]
SET = [
    {"name": "a", "data": {"ts": [NOW - 60_000, NOW], "v": [1, 2]}},
    {"name": "b", "data": {"ts": [NOW - 60_000, NOW], "v": [3, 4]}},
]


def _charts_id(svc) -> str:
    return svc.registry.ensure_charts().id


async def _plot(mcp, target="charts") -> dict:
    args = {
        "question": "Cats?",
        "series": SERIES,
        **({"target": target} if target == "charts" else {}),
    }
    r = await call(mcp, "plot_data", args)
    assert not r.is_error, text_of(r)
    return json.loads(text_of(r))


async def _group(mcp, target="charts") -> dict:
    args = {"question": "Set?", "set": SET, **({"target": target} if target == "charts" else {})}
    r = await call(mcp, "plot_data", args)
    assert not r.is_error, text_of(r)
    return json.loads(text_of(r))


def _events(svc, kind):
    with svc.active.using(_charts_id(svc)):
        return [e for e in svc.log.tail(500) if e.type == kind]


async def test_panel_close(tmp_path):
    svc = make_service(tmp_path)
    mcp = build_mcp(svc, "http://x")
    a, b, c = (await _plot(mcp))["panel"], (await _plot(mcp))["panel"], (await _plot(mcp))["panel"]
    r = await call(mcp, "panel_close", {"panel": a})
    assert not r.is_error, text_of(r)
    assert json.loads(text_of(r))["closed"] == [a]
    assert svc.workspace.get_panel(a).closed  # kept, not deleted
    assert not svc.workspace.get_panel(b).closed
    with svc.active.using(_charts_id(svc)):
        assert {p["id"] for p in svc.ws.snapshot()["panels"]} == {b, c}
    assert [e.actor for e in _events(svc, "panel.closed")] == ["claude"]
    r = await call(mcp, "panel_close", {"panels": [b, c]})
    assert json.loads(text_of(r))["closed"] == [b, c]
    assert all(svc.workspace.get_panel(p).closed for p in (b, c))
    bad = await call(mcp, "panel_close", {"panel": "p999"})
    assert bad.is_error and "p999" in text_of(bad)
    neither = await call(mcp, "panel_close", {})
    assert neither.is_error and "panel" in text_of(neither)
    # in the active investigation
    p = (await _plot(mcp, target="active"))["panel"]
    r = await call(mcp, "panel_close", {"panel": p})
    assert not r.is_error, text_of(r)
    assert svc.workspace.get_panel(p).closed


async def test_group_close_and_reopen(tmp_path):
    svc = make_service(tmp_path)
    mcp = build_mcp(svc, "http://x")
    out = await _group(mcp)
    r = await call(mcp, "group_close", {"group": out["group"]})
    assert not r.is_error, text_of(r)
    assert svc.ws.group_get(out["group"]).closed
    panels = [v["panel"] for v in out["roles"].values()]
    assert all(svc.workspace.get_panel(p).closed for p in panels)
    assert json.loads(text_of(r))["closed_panels"] == panels
    assert [e.actor for e in _events(svc, "panel_group.closed")] == ["claude"]
    r = await call(mcp, "group_reopen", {"group": out["group"]})
    assert not r.is_error, text_of(r)
    body = json.loads(text_of(r))
    assert body == {"reopened": out["group"], "reopened_panels": panels}
    assert not svc.ws.group_get(out["group"]).closed
    assert not any(svc.workspace.get_panel(p).closed for p in panels)
    assert [e.actor for e in _events(svc, "panel_group.reopened")] == ["claude"]
    bad = await call(mcp, "group_reopen", {"group": "pg999"})
    assert bad.is_error and "pg999" in text_of(bad)


async def test_charts_clear_closes_every_open_panel_and_group_and_counts(tmp_path):
    svc = make_service(tmp_path)
    mcp = build_mcp(svc, "http://x")
    solo = (await _plot(mcp))["panel"]
    g = await _group(mcp)
    mine = (await _plot(mcp, target="active"))["panel"]  # an investigation panel: untouched
    r = await call(mcp, "charts_clear", {})
    assert not r.is_error, text_of(r)
    assert json.loads(text_of(r)) == {"panels_closed": 3, "groups_closed": 1}
    assert svc.workspace.get_panel(solo).closed and svc.ws.group_get(g["group"]).closed
    assert not svc.workspace.get_panel(mine).closed
    with svc.active.using(_charts_id(svc)):
        snap = svc.ws.snapshot()
        assert snap["panels"] == [] and snap["groups"] == []
    again = await call(mcp, "charts_clear", {})
    assert json.loads(text_of(again)) == {"panels_closed": 0, "groups_closed": 0}
    # an investigation is refused
    r = await call(mcp, "charts_clear", {"workspace": svc.active.active})
    assert r.is_error and "investigation" in text_of(r) and "evidence" in text_of(r)
    assert not svc.workspace.get_panel(mine).closed


async def test_workspace_get_lists_groups_and_closed_panels(tmp_path):
    svc = make_service(tmp_path)
    mcp = build_mcp(svc, "http://x")
    g = await _group(mcp, target="active")
    p = (await _plot(mcp, target="active"))["panel"]
    brief = json.loads(text_of(await call(mcp, "workspace_get", {})))
    (row,) = brief["groups"]
    assert row["id"] == g["group"] and not row.get("closed") and len(row["panels"]) == 2
    await call(mcp, "panel_close", {"panel": p})
    await call(mcp, "group_close", {"group": g["group"]})
    brief = json.loads(text_of(await call(mcp, "workspace_get", {})))
    assert brief["panels"] == []
    assert {c["id"] for c in brief["closed_panels"]} == {
        p,
        *(v["panel"] for v in g["roles"].values()),
    }
    assert brief["groups"][0]["closed"] is True


async def test_close_and_reopen_tool_descriptions(tmp_path):
    mcp = build_mcp(make_service(tmp_path), "http://x")
    from mcp import Client

    async with Client(mcp) as c:
        tools = {t.name: t.description or "" for t in (await c.list_tools()).tools}
    for name in ("panel_close", "group_close", "charts_clear"):
        assert "not delete" in tools[name].lower(), name
        assert "yet" not in tools[name].lower(), name
    assert "panel_reopen" in tools["panel_close"] and "group_reopen" in tools["group_close"]
    assert "reopen" in tools["panel_reopen"].lower() and "reopen" in tools["group_reopen"].lower()


async def test_panel_reopen(tmp_path):
    svc = make_service(tmp_path)
    mcp = build_mcp(svc, "http://x")
    a, b = (await _plot(mcp))["panel"], (await _plot(mcp))["panel"]
    inv = (await _plot(mcp, target="active"))["panel"]
    before = svc.workspace.get_panel(a)
    ok = await call(mcp, "panel_reopen", {"panel": a})  # already open: no-op
    assert not ok.is_error and json.loads(text_of(ok))["reopened"] == [a]
    assert _events(svc, "panel.reopened") == []
    await call(mcp, "panel_close", {"panels": [a, b, inv]})
    bad = await call(mcp, "panel_reopen", {"panels": [b, "p999"]})
    assert bad.is_error and "p999" in text_of(bad)
    assert svc.workspace.get_panel(b).closed  # all or nothing
    neither = await call(mcp, "panel_reopen", {})
    assert neither.is_error and "panel" in text_of(neither)
    # round trip with its data, in the charts page and in the active investigation at once
    r = await call(mcp, "panel_reopen", {"panels": [a, b, inv]})
    assert not r.is_error, text_of(r)
    assert json.loads(text_of(r))["reopened"] == [a, b, inv]
    after = svc.workspace.get_panel(a)
    assert not after.closed and after.dataset_ids == before.dataset_ids
    assert after.spec == before.spec
    assert not svc.workspace.get_panel(inv).closed
    with svc.active.using(_charts_id(svc)):
        assert {p["id"] for p in svc.ws.snapshot()["panels"]} == {a, b}
    assert [e.actor for e in _events(svc, "panel.reopened")] == ["claude", "claude"]
