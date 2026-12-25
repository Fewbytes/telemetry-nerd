"""panel_close, group_close, charts_clear: close (reversible bookkeeping), never delete."""

from __future__ import annotations


def _charts_id(svc) -> str:
    return svc.registry.ensure_charts().id


def _events(svc, kind):
    with svc.active.using(_charts_id(svc)):
        return [e for e in svc.log.tail(500) if e.type == kind]


async def test_close_and_reopen_tool_descriptions(wire):
    mcp = wire.target
    from mcp import Client

    async with Client(mcp) as c:
        tools = {t.name: t.description or "" for t in (await c.list_tools()).tools}
    for name in ("panel_close", "group_close", "charts_clear"):
        assert "not delete" in tools[name].lower(), name
        assert "yet" not in tools[name].lower(), name
    assert "panel_reopen" in tools["panel_close"] and "group_reopen" in tools["group_close"]
    assert "reopen" in tools["panel_reopen"].lower() and "reopen" in tools["group_reopen"].lower()
