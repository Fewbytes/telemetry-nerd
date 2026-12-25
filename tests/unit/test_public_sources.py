"""The public source registry: shape, politeness, the user's registry file, connect-by-name
(no network), against the daemon binary."""

import json
from pathlib import Path

import pytest
from mcp import Client
from mcp.types import TextContent

from tests.blackbox import harness
from tests.unit.conftest import shared_fixture_source

pytestmark = pytest.mark.blackbox

EXPECTED = {
    "grafana-play",
    "wikimedia-thanos",
    "cern-eos",
    "cern-openstack",
    "cern-dbod",
    "percona-pmm",
    "vm-playground",
    "prometheus-demo",
    "promlabs-demo",
}


def text(result) -> str:
    block = result.content[0]
    assert isinstance(block, TextContent)
    return block.text


USER_SOURCES = """
[[source]]
name = "lab"
url = "https://lab.example/grafana/api/datasources/proxy/uid/lab-vm"
backend = "victoriametrics"
flavor = "victoriametrics"
resolution_ms = 15000
max_range = "15d"
suggested_use = "A lab's metrics behind its Grafana"
politeness = { max_concurrency = 1, min_interval_ms = 500, timeout_s = 30 }

[[source]]
name = "lab-logs"
url = "https://lab.example/grafana/api/datasources/proxy/uid/lab-es"
backend = "elasticsearch"
flavor = "elasticsearch"
index_pattern = "access-*"
time_field = "@timestamp"
max_range = "4d"
suggested_use = "The lab's access logs"
politeness = { max_concurrency = 1, min_interval_ms = 500, timeout_s = 30 }

[[source]]
name = "prometheus-demo"
url = "https://mirror.example/prometheus"
backend = "prometheus"
max_range = "1d"
suggested_use = "A user's own entry wins over the built-in one"
politeness = { max_concurrency = 1, min_interval_ms = 500, timeout_s = 30 }
"""


async def _listing(url: str) -> dict:
    async with Client(f"{url}/mcp") as client:
        return json.loads(text(await client.call_tool("public_sources", {})))


def _daemon(tmp_path: Path, env: dict | None = None):
    spec = harness.daemon_spec()
    if harness.is_attached():
        pytest.skip("needs a daemon it can start with its own environment")
    return harness.process_daemon(spec, tmp_path / "d", shared_fixture_source(), env=env)


async def test_registry_entries_cover_every_backend_and_document_politeness(wire):
    sources = (await _listing(wire.url))["sources"]
    assert {s["name"] for s in sources} == EXPECTED
    assert {s["backend"] for s in sources} == {
        "prometheus", "thanos", "mimir", "victoriametrics",
    }  # fmt: skip  # elasticsearch through a Grafana: a user registry entry (below)
    for s in sources:
        assert s["suggested_use"].strip() and s["max_range"], s["name"]
        pol = s["politeness"]
        assert pol["max_concurrency"] <= 2 and pol["min_interval_ms"] >= 500, s["name"]
        assert pol["timeout_s"] >= 30, s["name"]
        assert (s["flavor"] == "victoriametrics") == (s["backend"] == "victoriametrics")


async def test_nothing_is_connected_by_default_and_an_unknown_name_lists_the_registry(wire):
    async with Client(wire.target) as client:
        listed = json.loads(text(await client.call_tool("source_list", {})))
        r = await client.call_tool("source_connect", {"name": "nope"})
    assert [s["name"] for s in listed["sources"]] == ["default"], listed
    assert r.is_error and "grafana-play" in text(r)


async def test_user_registry_file_adds_and_overrides_entries(tmp_path):
    path = tmp_path / "sources.toml"
    path.write_text(USER_SOURCES)
    with _daemon(tmp_path, {"TN_SOURCES_FILE": str(path)}) as d:
        sources = {s["name"]: s for s in (await _listing(d.url))["sources"]}
    assert set(sources) == EXPECTED | {"lab", "lab-logs"}
    assert sources["prometheus-demo"]["url"] == "https://mirror.example/prometheus"
    logs = sources["lab-logs"]
    assert (logs["flavor"], logs["index_pattern"]) == ("elasticsearch", "access-*")


async def test_the_user_registry_file_defaults_under_xdg_config_home(tmp_path):
    cfg = tmp_path / "cfg"
    (cfg / "telemetry-nerd").mkdir(parents=True)
    (cfg / "telemetry-nerd" / "sources.toml").write_text(USER_SOURCES)
    with _daemon(tmp_path, {"XDG_CONFIG_HOME": str(cfg)}) as d:
        names = {s["name"] for s in (await _listing(d.url))["sources"]}
    assert {"lab", "lab-logs"} <= names
