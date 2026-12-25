"""Connect every public registry source by name over the real network (slow, polite).

Run: just test-network -k public  (one probe per source, spaced by the registry's gate)
"""

import tomllib
from pathlib import Path

import pytest

from tests.integration.binary import daemon

pytestmark = pytest.mark.network

REGISTRY = Path(__file__).parents[2] / "src/telemetry_nerd/sources/public-sources.toml"
NAMES = sorted(s["name"] for s in tomllib.loads(REGISTRY.read_text())["source"])


@pytest.mark.parametrize("name", NAMES)
async def test_connect_by_name_reaches_the_public_source(name, tmp_path):
    with daemon(tmp_path / "d") as tn:
        out = await tn.call("source_connect", name=name)
        await tn.call("source_disconnect", name=name)
    assert out["status"]["reachable"] is True
