"""Conformance: the spec's traces (tests/conformance/traces) replayed against the daemon binary
(tests/conformance/replay.py; design-docs/workspace-scoping.md section 11). Regenerate the traces
with `just conformance-traces` (needs quint: node or a container). TN_CONFORMANCE_TRACES=<dir>
replays another set (a longer one: `just conformance-traces --keep 40 --out <dir>`)."""

import os

from pathlib import Path

import orjson
import pytest

from tests.blackbox import harness
from tests.conformance.replay import replay

pytestmark = pytest.mark.blackbox

TRACES = sorted(
    Path(os.environ.get("TN_CONFORMANCE_TRACES") or Path(__file__).parent / "traces").glob("*.json")
)


@pytest.mark.parametrize("path", TRACES, ids=[p.stem for p in TRACES])
async def test_trace_replays(path: Path, tmp_path: Path) -> None:
    if harness.is_attached():
        pytest.skip("the replay starts (and crashes) its own daemon")
    if why := harness.binary_missing(harness.daemon_spec()):
        pytest.fail(why)
    await replay(orjson.loads(path.read_bytes()), tmp_path)
