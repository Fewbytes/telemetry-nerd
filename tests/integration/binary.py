"""The daemon binary for integration tests: started on a data dir, reached over MCP only.

    with daemon(tmp_path / "d") as tn:
        await tn.call("source_connect", name="vm", url=vm_url, flavor="victoriametrics")
        out = await tn.call("query", expr="up", start="now-1h", source="vm")
        meta = await tn.meta(out["dataset"])      # the stored DatasetMeta, through tier-2 code
        rows = await tn.table(out["dataset"])     # its rows as a polars frame

`meta` and `table` read a dataset the way tier-2 code does (run_code, `tn.meta`/`tn.dataset`):
the wire has no raw-rows route, and the store is the daemon's. The default source points nowhere
(`http://127.0.0.1:9`): a test connects the sources it uses."""

from __future__ import annotations

import json
import tempfile
from collections.abc import Iterator, Mapping
from contextlib import contextmanager
from pathlib import Path
from typing import Any

import polars as pl
import pytest
from mcp import Client
from mcp.types import TextContent

from tests.blackbox import harness

NOWHERE = "http://127.0.0.1:9"


class ToolError(Exception):
    """A tool answered with an error; the message is its text."""


def text_of(result) -> str:
    block = result.content[0]
    assert isinstance(block, TextContent)
    return block.text


class Tn:
    def __init__(self, url: str) -> None:
        self.url = url

    async def call(self, tool: str, **args: Any) -> Any:
        async with Client(f"{self.url}/mcp") as client:
            r = await client.call_tool(tool, {k: v for k, v in args.items() if v is not None})
        if r.is_error:
            raise ToolError(text_of(r))
        return json.loads(text_of(r))

    async def _code(self, code: str, inputs: list[str]) -> str:
        out = await self.call("run_code", code=code, inputs=inputs)
        if out["status"] != "ok":
            raise ToolError(out.get("traceback") or out.get("error") or str(out))
        return out.get("stdout", "")  # absent when the code printed nothing

    async def meta(self, dataset: str) -> dict:
        return json.loads(
            await self._code(f"import json\nprint(json.dumps(tn.meta({dataset!r})))", [dataset])
        )

    async def table(self, dataset: str, table: str = "rows") -> pl.DataFrame:
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "t.arrow"
            await self._code(
                f"tn.dataset({dataset!r}, {table!r}).write_ipc({str(path)!r})", [dataset]
            )
            return pl.read_ipc(path, memory_map=False)


@contextmanager
def daemon(
    data_dir: Path, source_url: str = NOWHERE, *, flavor: str = "prometheus",
    env: Mapping[str, str] | None = None,
) -> Iterator[Tn]:  # fmt: skip
    """The daemon binary (TN_TEST_DAEMON or the release build) on `data_dir`; the same dir
    again is a restart."""
    spec = harness.daemon_spec()
    if harness.is_attached():
        pytest.skip(f"{harness.ENV}={spec}: an integration test starts its own daemon")
    if why := harness.binary_missing(spec):
        pytest.fail(why)
    with harness.process_daemon(spec, data_dir, source_url, flavor=flavor, env=env) as d:
        yield Tn(d.url)
