import json

from mcp import Client
from mcp.types import TextContent


def text_of(result) -> str:
    """Narrow the content union to TextContent (our tools always return text)."""
    block = result.content[0]
    assert isinstance(block, TextContent)
    return block.text


async def call(mcp, name, args):
    async with Client(mcp) as client:
        return await client.call_tool(name, args)


SCOPE = {
    "source": "default",
    "selector": "up",
    "start": "now-2h",
    "end": "now-1h",
    "step": "1m",
    "aggregation": "avg",
}


async def test_finding_create(wire):
    mcp = wire.target
    q = await call(mcp, "query", {"expr": "up", "start": "now-2h", "end": "now-1h"})
    dataset = json.loads(text_of(q))["dataset"]
    stat = {"kind": "statistic", "dataset": dataset, "name": "mean", "value": 1.0, "method": "m"}
    r = await call(
        mcp,
        "finding_create",
        {"claim": "up is flat", "scope": SCOPE, "evidence": [stat | {"interval": [0.9, 1.1]}]},
    )
    assert not r.is_error, text_of(r)
    out = json.loads(text_of(r))
    assert out["finding"].startswith("f_")
    wid = json.loads(text_of(await call(mcp, "workspace_get", {})))["workspace"]["id"]
    assert out["url"] == f"{wire.url}/#/w/{wid}/f/{out['finding']}"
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


async def test_gap_create_shapes_and_errors(wire):
    mcp = wire.target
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
    gaps = [json.loads(text_of(r))["gap"]]
    assert gaps[0].startswith("g_")
    # the forgiving shapes Claude tries
    for args in [
        {"description": "queue depth, needed for saturation", "suggestion": "queue_depth:gauge"},
        {"missing_signal": "q", "needed_for": "sat", "suggestion": {"metric": "queue_depth"}},
        {
            "missing_signal": "q",
            "needed_for": "sat",
            "suggestion": {"name": "queue_depth", "type": "Gauge", "labels": "a, b"},
        },
    ]:
        r = await call(mcp, "gap_create", args)
        assert not r.is_error, text_of(r)
        gaps.append(json.loads(text_of(r))["gap"])
    assert sorted(set(gaps)) == gaps, "each a new gap, its id after the last one's"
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


async def test_suggest_y_view_and_show_marginal(wire):
    mcp = wire.target
    ds = json.loads(
        text_of(await call(mcp, "query", {"expr": "up", "start": "now-2h", "end": "now-1h"}))
    )["dataset"]
    pid = json.loads(text_of(await call(mcp, "show", {"dataset": ds, "question": "Up?"})))["panel"]
    args = {"panel": pid, "mode": "zero", "label": "from zero", "reason": "show the dip"}
    out = json.loads(text_of(await call(mcp, "suggest_y_view", args)))
    assert out.pop("workspace_id").startswith("w_"), "R6: the answer names its workspace"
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
