"""The Charts workspace: ad-hoc graphs placed apart from the active investigation."""

from __future__ import annotations

import json

from telemetry_nerd.mcp.server import build_mcp
from telemetry_nerd.workspace.models import GapIn

from .fakes import NOW, make_service
from .test_mcp import call, text_of

SERIES = [{"label": "cats", "ts": [NOW - 60_000, NOW], "values": [1, 4]}]


def _charts_id(svc) -> str:
    return svc.registry.ensure_charts().id


async def test_charts_target_draws_on_charts_page_newest_first_and_keeps_active_workspace(
    tmp_path,
):
    svc = make_service(tmp_path)
    mcp = build_mcp(svc, "http://x")
    active = svc.active.active
    frames = svc.active.subscribe()  # an open UI socket
    r = await call(mcp, "plot_data", {"question": "Cats?", "series": SERIES, "target": "charts"})
    assert not r.is_error, text_of(r)
    out = json.loads(text_of(r))
    assert out["url"] == f"http://x/#/charts/{out['panel']}"
    # the open UI tab moves to the panel; the Charts page is not "opened"
    assert frames.get_nowait() == {"kind": "view", "hash": f"#/charts/{out['panel']}"}
    assert svc.registry.get(_charts_id(svc)).opened_at_ms == 0
    assert svc.active.active == active
    assert svc.ws.snapshot()["panels"] == []
    assert svc.registry.get(_charts_id(svc)).kind == "charts"
    await call(mcp, "query", {"expr": "up", "start": "now-2h", "end": "now-1h"})
    shown = await call(mcp, "show", {"dataset": "d1", "question": "Up?", "target": "charts"})
    csv = await call(
        mcp, "plot_csv", {"question": "Csv?", "csv": "ts,a\n1000,1\n2000,2\n", "target": "charts"}
    )
    assert not shown.is_error and not csv.is_error, text_of(shown) + text_of(csv)
    assert json.loads(text_of(shown))["url"].startswith("http://x/#/charts/")
    with svc.active.using(_charts_id(svc)):
        assert [p["question"] for p in svc.ws.snapshot()["panels"]] == ["Csv?", "Up?", "Cats?"]
    assert len(svc.registry.list()) == 2  # w1 and the one Charts workspace


async def test_default_target_draws_in_the_active_workspace_without_moving_the_view(
    tmp_path, monkeypatch
):
    opened: list[str] = []
    monkeypatch.setattr("webbrowser.open", opened.append)
    svc = make_service(tmp_path)
    mcp = build_mcp(svc, "http://x")
    frames = svc.active.subscribe()
    r = await call(mcp, "plot_data", {"question": "Cats?", "series": SERIES})
    assert json.loads(text_of(r))["url"] == "http://x/#/panel/p1"
    assert [p["id"] for p in svc.ws.snapshot()["panels"]] == ["p1"]
    assert svc.registry.list() and all(w.kind == "investigation" for w in svc.registry.list())
    assert frames.empty()
    assert opened == []
    promoted = await call(mcp, "workspace_promote", {"panel": "p1"})
    assert promoted.is_error and "not on the Charts page" in text_of(promoted)


async def test_the_charts_page_refuses_findings_gaps_and_archiving(tmp_path):
    svc = make_service(tmp_path)
    cid = _charts_id(svc)
    try:
        svc.workspaces.update(cid, archived=True, actor="user")
    except ValueError as e:
        assert "cannot be archived" in str(e)
    else:
        raise AssertionError("expected a refusal")
    await svc.workspaces.switch(cid, "user")
    for call_it in (
        lambda: svc.ws.hypothesis_create("db is slow", "claude"),
        lambda: svc.ws.gap_create(GapIn(missing_signal="x", needed_for="y"), "claude"),
    ):
        try:
            call_it()
        except ValueError as e:
            assert "workspace_promote" in str(e)
        else:
            raise AssertionError("expected a refusal on the Charts page")


async def test_promote_opens_an_investigation_seeded_with_the_panel(tmp_path, monkeypatch):
    opened: list[str] = []
    monkeypatch.setattr("webbrowser.open", opened.append)
    svc = make_service(tmp_path)
    mcp = build_mcp(svc, "http://x")
    r = await call(mcp, "plot_data", {"question": "Cats?", "series": SERIES, "target": "charts"})
    pid = json.loads(text_of(r))["panel"]
    assert opened == [f"http://x/#/charts/{pid}"]  # no UI tab connected: open the browser
    promoted = await call(mcp, "workspace_promote", {"panel": pid})
    assert not promoted.is_error, text_of(promoted)
    out = json.loads(text_of(promoted))
    assert out["workspace"]["question"] == "Cats?" and svc.active.active == out["workspace"]["id"]
    (copy,) = svc.ws.snapshot()["panels"]
    assert copy["id"] == out["panel"] != pid
    assert copy["question"] == "Cats?"
    original = svc.workspace.get_panel(pid)
    assert copy["dataset_ids"] == original.dataset_ids and not original.closed
    assert svc.registry.get(svc.active.active).kind == "investigation"
