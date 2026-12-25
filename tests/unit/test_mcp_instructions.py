async def test_analyze_docstring_names_the_absent_as_zero_caveat(wire):
    from mcp import Client

    async with Client(wire.target) as c:
        tools = {t.name: t for t in (await c.list_tools()).tools}
    assert "absent_as_zero" in (tools["analyze"].description or "")
