import json

from mcp import Client
from mcp.types import TextContent

URL = "https://play.grafana.org/api/datasources/proxy/uid/grafanacloud-prom"


async def call(mcp, name, args):
    async with Client(mcp) as client:
        return await client.call_tool(name, args)


def text(result) -> str:
    block = result.content[0]
    assert isinstance(block, TextContent)
    return block.text


async def test_connect_list_query_disconnect(wire):
    mcp = wire.target
    r = await call(
        mcp,
        "source_connect",
        {
            "name": "play",
            "url": URL,
            "resolution": "20s",
            "min_interval": "500ms",
            "timeout": "60s",
        },
    )
    assert not r.is_error, text(r)
    out = json.loads(text(r))
    assert out["source"]["resolution_ms"] == 20_000
    assert out["source"]["politeness"] == {
        "max_concurrency": 4,
        "min_interval_ms": 500,
        "timeout_s": 60.0,
        "max_range_s": None,
    }
    assert out["status"]["reachable"] is True

    names = [s["name"] for s in json.loads(text(await call(mcp, "source_list", {})))["sources"]]
    assert names == ["default", "play"]

    q = await call(
        mcp, "query", {"expr": "up", "start": "now-2h", "end": "now-1h", "source": "play"}
    )
    assert not q.is_error, text(q)

    d = await call(mcp, "source_disconnect", {"name": "play"})
    assert json.loads(text(d)) == {"disconnected": "play"}


async def test_unknown_argument_is_rejected_not_ignored(wire):
    """source_connect(resolution_ms=...) used to be dropped silently (the default 15s applied):
    every tool now rejects arguments it does not take, and its schema says so."""
    mcp = wire.target
    r = await call(mcp, "source_connect", {"name": "vm", "url": URL, "resolution_ms": 5000})
    assert r.is_error
    assert "resolution_ms" in text(r)
    names = [s["name"] for s in json.loads(text(await call(mcp, "source_list", {})))["sources"]]
    assert "vm" not in names
    async with Client(mcp) as client:
        tools = (await client.list_tools()).tools
    assert all(t.input_schema.get("additionalProperties") is False for t in tools)
    doc = next(t for t in tools if t.name == "source_connect").description or ""
    for word in ("elasticsearch", "opensearch", "index_pattern", "time_field", "apikey"):
        assert word in doc, word
