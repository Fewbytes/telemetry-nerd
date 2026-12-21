import json

import pytest
from mcp import Client
from mcp.types import TextContent

from telemetry_nerd.mcp.server import build_mcp
from tests.unit.fakes import FakeSource, NonFiniteSource, make_service


def text_of(result) -> str:
    """Narrow the content union to TextContent (our tools always return text)."""
    block = result.content[0]
    assert isinstance(block, TextContent)
    return block.text


async def call(mcp, name, args):
    async with Client(mcp) as client:
        return await client.call_tool(name, args)


async def test_query_then_show(tmp_path):
    svc = make_service(tmp_path)
    mcp = build_mcp(svc, "http://127.0.0.1:7070")
    q = await call(mcp, "query", {"expr": "up", "start": "now-2h", "end": "now-1h"})
    assert not q.is_error
    out = json.loads(text_of(q))
    assert out["dataset"] == "d1"
    assert out["summary"]["series_count"] == 2

    s = await call(mcp, "show", {"dataset": "d1", "question": "Stable?"})
    assert not s.is_error
    shown = json.loads(text_of(s))
    assert shown["panel"] == "p1"
    assert shown["url"] == "http://127.0.0.1:7070/#/panel/p1"

    # "up" has no inferrable suffix; Claude knows the unit from context and passes it
    s = await call(mcp, "show", {"dataset": "d1", "question": "Up?", "unit": "boolean"})
    assert not s.is_error
    panel = svc.workspace.get_panel(json.loads(text_of(s))["panel"])
    assert panel.spec["y"]["unit"] == "boolean"
    assert panel.spec["y"]["unit_provenance"] == "provided by claude"

    s = await call(mcp, "show", {"dataset": "d1", "question": ""})
    assert s.is_error
    assert "question" in text_of(s)
    q = await call(mcp, "query", {"expr": "up", "source": "nope"})
    assert q.is_error
    assert "hint:" in text_of(q)


async def test_over_budget_chart_is_drawn_and_says_how(tmp_path):
    # 14y: no refusal for many members of one group; the warning says it became a fleet
    mcp = build_mcp(make_service(tmp_path, FakeSource(n_series=8)), "http://x")
    await call(mcp, "query", {"expr": "up", "start": "now-2h", "end": "now-1h"})
    s = await call(mcp, "show", {"dataset": "d1", "question": "Which is slow?"})
    assert not s.is_error
    assert any("drawn as a fleet" in w for w in json.loads(text_of(s))["warnings"])


async def test_rejected_chart_explains_rule(tmp_path):
    src = FakeSource(n_series=8, values={"histogram_count": 250.0, "histogram_quantile": 0.4})
    mcp = build_mcp(make_service(tmp_path, src), "http://x")
    q = "histogram_quantile(0.9, sum by (le, instance) (rate(lat_bucket[5m])))"
    await call(mcp, "query", {"expr": q, "start": "now-2h", "end": "now-1h"})
    s = await call(mcp, "show", {"dataset": "d1", "question": "Which is slow?"})
    assert s.is_error
    assert "series_budget" in text_of(s)


async def test_non_finite_values_yield_strict_json(tmp_path):
    mcp = build_mcp(make_service(tmp_path, NonFiniteSource()), "http://x")
    q = await call(mcp, "query", {"expr": "up", "start": "now-2h", "end": "now-1h"})
    assert not q.is_error
    out = json.loads(text_of(q), parse_constant=lambda c: pytest.fail(c))
    assert "non_finite" in out["summary"]["caveats"]


SCOPE = {
    "source": "default",
    "selector": "up",
    "start": "now-2h",
    "end": "now-1h",
    "step": "1m",
    "aggregation": "avg",
}


async def test_annotate(tmp_path):
    svc = make_service(tmp_path)
    mcp = build_mcp(svc, "http://x")
    r = await call(mcp, "annotate", {"kind": "event", "at": "now-5m", "label": "deploy"})
    assert not r.is_error, text_of(r)
    a = json.loads(text_of(r))["annotation"]
    assert a["label"] == "deploy"
    assert a["t_start_ms"] is not None
    ev = svc.log.since(0)[-1]
    assert ev.actor == "claude" and ev.type == "annotation.created"
    r = await call(mcp, "annotate", {"kind": "event"})
    assert r.is_error
    assert "t_start_ms" in text_of(r)


async def test_hypothesis_create_update_and_hide(tmp_path):
    svc = make_service(tmp_path)
    mcp = build_mcp(svc, "http://x")
    h = json.loads(text_of(await call(mcp, "hypothesis_create", {"statement": "cache cold"})))
    assert h["hypothesis"] == "h1"
    u = await call(mcp, "hypothesis_update", {"hypothesis": "h1", "status": "refuted"})
    assert u.is_error and "h1 has no finding against it" in text_of(u)  # aiy
    bad = await call(mcp, "hypothesis_update", {"hypothesis": "h99", "status": "refuted"})
    assert bad.is_error
    bad = await call(mcp, "hypothesis_update", {"hypothesis": "h1"})
    assert bad.is_error and "status, hidden or link" in text_of(bad)
    r = await call(
        mcp, "hypothesis_update",
        {
            "hypothesis": "h1", "status": "refuted", "reason": "hit ratio unchanged",
            "hidden": True, "hidden_reason": "duplicate of h4",
        },
    )  # fmt: skip
    assert json.loads(text_of(r)) == {"hypothesis": "h1", "status": "refuted", "hidden": True}
    h = svc.ws.objects.get_hypothesis("h1")
    # a hide note is never evidence, and a refutation's evidence note is never a hide note
    # (principle 13): the two reasons stay on their own fields, never swapped or merged
    assert (h.status_reason, h.hidden_reason) == ("hit ratio unchanged", "duplicate of h4")
    r = await call(mcp, "hypothesis_update", {"hypothesis": "h1", "hidden": False})
    assert json.loads(text_of(r)) == {"hypothesis": "h1", "hidden": False}
    assert svc.ws.objects.get_hypothesis("h1").hidden_reason is None


async def test_finding_create(tmp_path):
    mcp = build_mcp(make_service(tmp_path), "http://x")
    await call(mcp, "query", {"expr": "up", "start": "now-2h", "end": "now-1h"})
    stat = {"kind": "statistic", "dataset": "d1", "name": "mean", "value": 1.0, "method": "m"}
    r = await call(
        mcp,
        "finding_create",
        {"claim": "up is flat", "scope": SCOPE, "evidence": [stat | {"interval": [0.9, 1.1]}]},
    )
    assert not r.is_error, text_of(r)
    out = json.loads(text_of(r))
    assert out["finding"] == "f1"
    assert out["url"] == "http://x/#/finding/f1"
    # a statistic without an interval is refused with its rule
    r = await call(mcp, "finding_create", {"claim": "c", "scope": SCOPE, "evidence": [stat]})
    assert r.is_error
    assert "no_uncertainty" in text_of(r)
    # spec §5.3 (x2x.1): unknown uncertainty is citable; the result and workspace_get say so
    r = await call(
        mcp,
        "finding_create",
        {
            "claim": "up is about 1",
            "scope": SCOPE,
            "evidence": [stat | {"method": "read off the chart", "uncertainty_unknown": True}],
        },
    )
    assert not r.is_error, text_of(r)
    out = json.loads(text_of(r))
    assert [(u["evidence"], u["flag"]) for u in out["uncertainty"]] == [(0, "uncertainty_unknown")]
    assert "uncertainty unknown" in out["uncertainty"][0]["message"]
    brief = json.loads(text_of(await call(mcp, "workspace_get", {})))
    by_id = {f["id"]: f for f in brief["findings"]}
    assert by_id[out["finding"]]["uncertainty"] == ["uncertainty_unknown"]


async def test_gap_create_shapes_and_errors(tmp_path):
    mcp = build_mcp(make_service(tmp_path), "http://x")
    r = await call(
        mcp,
        "gap_create",
        {
            "missing_signal": "queue depth",
            "needed_for": "saturation",
            "suggestion": {"name": "queue_depth", "type": "gauge"},
        },
    )
    assert not r.is_error, text_of(r)
    assert json.loads(text_of(r))["gap"] == "g1"
    # the forgiving shapes Claude tries
    for i, args in enumerate(
        [
            {
                "description": "queue depth, needed for saturation",
                "suggestion": "queue_depth:gauge",
            },
            {"missing_signal": "q", "needed_for": "sat", "suggestion": {"metric": "queue_depth"}},
            {
                "missing_signal": "q",
                "needed_for": "sat",
                "suggestion": {"name": "queue_depth", "type": "Gauge", "labels": "a, b"},
            },
        ],
        start=2,
    ):
        r = await call(mcp, "gap_create", args)
        assert not r.is_error, text_of(r)
        assert json.loads(text_of(r))["gap"] == f"g{i}"
    r = await call(mcp, "gap_create", {"missing_signal": "q"})
    assert r.is_error
    msg = text_of(r)
    assert "needed_for" in msg and '"suggestion": {"name"' in msg
    r = await call(
        mcp,
        "gap_create",
        {"missing_signal": "q", "needed_for": "x", "suggestion": {"name": "m", "type": "weird"}},
    )
    assert r.is_error and "Expected" in text_of(r)


async def test_reply_workspace_get_and_activity(tmp_path):
    svc = make_service(tmp_path)
    mcp = build_mcp(svc, "http://x")
    t = svc.ws.ask("why slow?", "user")
    before = json.loads(text_of(await call(mcp, "workspace_get", {})))
    assert [x["id"] for x in before["open_threads"]] == [t.id]
    a = json.loads(text_of(await call(mcp, "workspace_activity", {"since": 0})))
    assert a["events"]
    r = await call(mcp, "reply", {"thread": t.id, "text": "checking"})
    assert not r.is_error, text_of(r)
    assert json.loads(text_of(r))["message"]
    after = json.loads(text_of(await call(mcp, "workspace_get", {})))
    assert after["open_threads"] == []
    bad = await call(mcp, "reply", {"thread": "t99", "text": "x"})
    assert bad.is_error


async def test_highlight_and_unhighlight_tools(tmp_path):
    svc = make_service(tmp_path)
    mcp = build_mcp(svc, "http://x")
    h = svc.ws.hypothesis_create("saturation", "claude")
    r = await call(mcp, "highlight", {"object": h.id, "note": "look", "seconds": 30})
    assert not r.is_error, text_of(r)
    e = [x for x in svc.ws.log.since(0) if x.type == "object.highlighted"][-1]
    assert e.payload == {"note": "look", "ttl_ms": 30_000} and e.actor == "claude"
    await call(mcp, "highlight", {"object": h.id, "seconds": 0})
    e = [x for x in svc.ws.log.since(0) if x.type == "object.highlighted"][-1]
    assert e.payload["ttl_ms"] is None
    default = await call(mcp, "highlight", {"object": h.id})
    assert not default.is_error
    e = [x for x in svc.ws.log.since(0) if x.type == "object.highlighted"][-1]
    assert e.payload["ttl_ms"] == 300_000
    assert not (await call(mcp, "unhighlight", {"object": h.id})).is_error
    assert (await call(mcp, "highlight", {"object": "p99"})).is_error
    assert (await call(mcp, "highlight", {"object": h.id, "seconds": -1})).is_error


async def test_suggest_y_view_and_show_marginal(tmp_path):
    svc = make_service(tmp_path)
    mcp = build_mcp(svc, "http://127.0.0.1:7070")
    ds = json.loads(
        text_of(await call(mcp, "query", {"expr": "up", "start": "now-2h", "end": "now-1h"}))
    )["dataset"]
    pid = json.loads(text_of(await call(mcp, "show", {"dataset": ds, "question": "Up?"})))["panel"]
    args = {"panel": pid, "mode": "zero", "label": "from zero", "reason": "show the dip"}
    out = json.loads(text_of(await call(mcp, "suggest_y_view", args)))
    assert out == {"panel": pid, "view": "v1", "warnings": []}
    bad = await call(mcp, "suggest_y_view", args | {"reason": ""})
    assert bad.is_error and "reason" in text_of(bad)
    log = await call(mcp, "suggest_y_view", args | {"mode": "log", "lo": 1, "hi": 2})
    assert log.is_error and "band" in text_of(log)

    args = {"panel": pid, "reference": "previous", "reason": "did the level shift?"}
    out = json.loads(text_of(await call(mcp, "show_marginal", args)))
    assert out["basis"] == "samples" and out["n"]["now"] > 0 and "not requests" in out["what"]
    bad = await call(mcp, "show_marginal", args | {"reference": "yesterday"})
    assert bad.is_error and "unknown reference" in text_of(bad)
