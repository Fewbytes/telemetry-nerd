"""Call one MCP tool over streamable HTTP and print its text result.

uv run python scripts/mcp_call.py --url http://127.0.0.1:7071/mcp TOOL '{"json":"args"}'
Exit code 1 on a tool error (the error text goes to stderr).
TN_AGENT (env) names the calling agent (the X-TN-Agent header): its workspace binding is the
one the call acts in (design-docs/workspace-scoping.md section 3); without it the daemon binds
this client as a fresh or shared session.
"""

from __future__ import annotations

import argparse
import asyncio
import json
import os
import sys
from pathlib import Path

from mcp import Client
from mcp.client.session import ClientSession
from mcp.client.streamable_http import create_mcp_http_client, streamable_http_client
from mcp.types import TextContent


async def _call(url: str, tool: str, args: dict, agent: str | None):
    if not agent:
        async with Client(url) as client:
            return await client.call_tool(tool, args)
    async with (
        create_mcp_http_client(headers={"X-TN-Agent": agent}) as http,
        streamable_http_client(url, http_client=http) as streams,
        ClientSession(streams[0], streams[1]) as session,
    ):
        await session.initialize()
        return await session.call_tool(tool, args)


async def main() -> int:
    p = argparse.ArgumentParser()
    p.add_argument("--url", required=True)
    p.add_argument("tool")
    p.add_argument("args", nargs="?", default="{}", help="JSON, or @path to read it from a file")
    a = p.parse_args()
    raw = await asyncio.to_thread(Path(a.args[1:]).read_text) if a.args.startswith("@") else a.args
    res = await _call(a.url, a.tool, json.loads(raw), os.environ.get("TN_AGENT"))
    text = "\n".join(c.text for c in res.content if isinstance(c, TextContent))
    if res.is_error:
        print(text, file=sys.stderr)
        return 1
    print(text)
    return 0


if __name__ == "__main__":
    sys.exit(asyncio.run(main()))
