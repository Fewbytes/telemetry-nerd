import json

from mcp import Client
from mcp.types import TextContent


async def call(mcp, name, args=None):
    async with Client(mcp) as client:
        r = await client.call_tool(name, args or {})
    block = r.content[0]
    assert isinstance(block, TextContent)
    return block.text


async def test_create_makes_new_workspace_active_with_no_panels(wire):
    mcp = wire.target
    question = "q" * 121
    home = json.loads(await call(mcp, "workspace_get"))["workspace"]["id"]
    out = json.loads(await call(mcp, "workspace_create", {"title": "p99", "question": question}))
    assert out["workspace"]["title"] == "p99" and out["previous"] == home
    assert out["workspace"]["question"] == question  # the whole question it stored
    assert out["url"] == wire.url and len(json.dumps(out)) < 2048
    brief = json.loads(await call(mcp, "workspace_get"))
    assert brief["workspace"]["id"] == out["workspace"]["id"] != home
    assert brief["panels"] == []
    async with Client(mcp) as c:
        r = await c.call_tool("workspace_create", {"title": "t" * 121})
    assert r.is_error and "120" in r.content[0].text  # type: ignore[union-attr]


async def test_switch_and_update_results_are_compact_and_next_call_sees_new_workspace(wire):
    mcp = wire.target
    async with Client(mcp) as c:
        r = await c.call_tool("workspace_switch", {"id": "w_zzzzzzzzzzzzzzzz"})
    assert r.is_error
    assert "hint" in r.content[0].text  # type: ignore[union-attr]
    home = json.loads(await call(mcp, "workspace_create", {"title": "second"}))["previous"]
    out = await call(mcp, "workspace_switch", {"id": home})
    assert len(out) < 2048 and json.loads(out)["url"] == wire.url
    assert json.loads(await call(mcp, "workspace_get"))["workspace"]["id"] == home
    upd = await call(mcp, "workspace_update", {"id": home, "title": "renamed", "question": "why?"})
    assert json.loads(upd)["workspace"]["title"] == "renamed"
    out = json.loads(await call(mcp, "workspace_update", {"id": home, "question": ""}))
    assert out["workspace"]["question"] is None
    async with Client(mcp) as c:
        r = await c.call_tool("workspace_update", {"id": home, "archived": True})
    assert r.is_error  # the active workspace cannot be archived
