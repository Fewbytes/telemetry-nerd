"""The public source registry: shape, politeness, and connect-by-name (no network)."""

import json

import httpx
import pytest
from mcp import Client
from mcp.types import TextContent

from telemetry_nerd.config import Settings
from telemetry_nerd.core.bootstrap import build_service
from telemetry_nerd.mcp.server import build_mcp
from telemetry_nerd.sources.gate import Gate
from telemetry_nerd.sources.presets import PRESETS
from telemetry_nerd.sources.promql import PromQLSource
from telemetry_nerd.sources.public import (
    PUBLIC_SOURCES,
    load_public_sources,
    load_registry,
    user_registry_file,
)
from tests.unit.fakes import fake_factory, make_service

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


def test_registry_entries_cover_every_backend_and_document_politeness():
    assert set(PUBLIC_SOURCES) == EXPECTED
    assert load_public_sources() == PUBLIC_SOURCES
    assert {s.backend for s in PUBLIC_SOURCES.values()} == {
        "prometheus",
        "thanos",
        "mimir",
        "victoriametrics",
    }  # elasticsearch through a Grafana: a user registry entry (see below)
    for entry in PUBLIC_SOURCES.values():
        assert entry.suggested_use.strip(), entry.name
        assert entry.max_range_s > 0  # documented ceiling for one query's time range
        pol = entry.politeness
        assert pol.max_concurrency <= 2 and pol.min_interval_ms >= 500 and pol.timeout_s >= 30
        spec = entry.to_spec()
        assert (spec.name, spec.url) == (entry.name, entry.url)
        assert spec.politeness == pol.model_copy(update={"max_range_s": entry.max_range_s})
        assert (spec.flavor == "victoriametrics") == (entry.backend == "victoriametrics")
    # legacy presets agree with the registry
    assert PRESETS["play"].url == PUBLIC_SOURCES["grafana-play"].url
    assert PRESETS["wikimedia"].url == PUBLIC_SOURCES["wikimedia-thanos"].url


async def test_politeness_gate_spaces_request_starts():
    """The connect tests below run with no spacing (a mock server); the gate itself, on a fake
    clock: the second start waits out min_interval, a start after the interval does not."""
    now, waits = [0.0], []

    async def sleep(s):
        waits.append(s)
        now[0] += s

    gate = Gate(1, 500, clock=lambda: now[0], sleep=sleep)
    async with gate.slot():
        pass
    now[0] += 0.2
    async with gate.slot():
        pass
    assert waits == [pytest.approx(0.3)]
    now[0] += 1.0
    async with gate.slot():
        pass
    assert len(waits) == 1


def test_nothing_is_connected_by_default(tmp_path):
    svc = build_service(Settings(data_dir=tmp_path, source_url="http://127.0.0.1:9"))
    assert [s["name"] for s in svc.source_list()] == ["default"]


def _offline_factory(spec):
    """A real PromQLSource over a mock server that answers buildinfo (no network)."""

    def handler(request: httpx.Request) -> httpx.Response:
        assert request.url.host in spec.url, "request left the registry URL"
        return httpx.Response(200, json={"status": "success", "data": {"version": "0.0-test"}})

    client = httpx.AsyncClient(transport=httpx.MockTransport(handler))
    # the mock server needs no politeness gap between requests (the spec keeps its politeness)
    fast = spec.politeness.model_copy(update={"min_interval_ms": 0})
    return PromQLSource.from_spec(spec.model_copy(update={"politeness": fast}), client=client)


# a Prometheus-flavored and a VictoriaMetrics-flavored entry: the two connect paths
@pytest.mark.parametrize("name", ["grafana-play", "vm-playground"])
async def test_source_connect_by_name(tmp_path, name):
    svc = make_service(tmp_path, factory=_offline_factory)
    mcp = build_mcp(svc, "http://x")
    async with Client(mcp) as client:
        r = await client.call_tool("source_connect", {"name": name})
    assert not r.is_error, text(r)
    out = json.loads(text(r))
    entry = PUBLIC_SOURCES[name]
    assert out["source"]["url"] == entry.url
    assert out["source"]["flavor"] == entry.to_spec().flavor
    assert out["source"]["politeness"]["max_concurrency"] == entry.politeness.max_concurrency
    assert out["status"]["reachable"] is True
    assert name in svc.sources


async def test_unknown_name_without_url_lists_the_registry(tmp_path):
    mcp = build_mcp(make_service(tmp_path, factory=_offline_factory), "http://x")
    async with Client(mcp) as client:
        r = await client.call_tool("source_connect", {"name": "nope"})
    assert r.is_error
    assert "grafana-play" in text(r)


@pytest.mark.inprocess  # source_connect probes the URL: only the fake factory skips that
async def test_explicit_url_still_works_and_public_sources_tool_lists_registry(wire):
    mcp = wire.target
    async with Client(mcp) as client:
        r = await client.call_tool("source_connect", {"name": "mine", "url": "http://p:9090"})
        assert not r.is_error, text(r)
        listing = json.loads(text(await client.call_tool("public_sources", {})))
    assert {s["name"] for s in listing["sources"]} == EXPECTED
    one = next(s for s in listing["sources"] if s["name"] == "grafana-play")
    assert one["backend"] == "mimir" and one["max_range"] and one["suggested_use"]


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


@pytest.fixture
def user_registry(tmp_path, monkeypatch):
    path = tmp_path / "sources.toml"
    path.write_text(USER_SOURCES)
    monkeypatch.setenv("TN_SOURCES_FILE", str(path))
    registry = load_registry()
    for name in ("lab", "lab-logs"):
        monkeypatch.setitem(PUBLIC_SOURCES, name, registry[name])
    return path, registry


def test_user_registry_file_adds_and_overrides_entries_and_refuses_a_bad_one(
    tmp_path, monkeypatch, user_registry
):
    path, registry = user_registry
    assert user_registry_file() == path
    assert set(registry) == EXPECTED | {"lab", "lab-logs"}
    assert registry["prometheus-demo"].url == "https://mirror.example/prometheus"
    logs = registry["lab-logs"].to_spec()
    assert (logs.flavor, logs.grafana_proxy, logs.index_pattern) == (
        "elasticsearch",
        True,
        "access-*",
    )
    # no file: the built-in registry alone
    assert load_registry(user=tmp_path / "none.toml") == load_public_sources()
    # a bad file is an error that names it, never skipped
    path.write_text('[[source]]\nname = "x"\n')
    with pytest.raises(ValueError, match="sources.toml"):
        load_registry()
    monkeypatch.delenv("TN_SOURCES_FILE")
    monkeypatch.setenv("XDG_CONFIG_HOME", str(tmp_path / "cfg"))
    assert user_registry_file() == tmp_path / "cfg" / "telemetry-nerd" / "sources.toml"


def test_grafana_override_keeps_the_datasource_path(user_registry):
    _, registry = user_registry
    entry = registry["lab"]
    assert entry.grafana_url == "https://lab.example/grafana"
    spec = entry.to_spec(grafana="http://127.0.0.1:8088/grafana/")
    assert spec.url == "http://127.0.0.1:8088/grafana/api/datasources/proxy/uid/lab-vm"
    assert spec.flavor == "victoriametrics" and spec.resolution_ms == 15_000
    with pytest.raises(ValueError, match="not behind a Grafana"):
        PUBLIC_SOURCES["prometheus-demo"].to_spec(grafana="http://g")


@pytest.mark.parametrize(
    ("name", "flavor"), [("lab", "victoriametrics"), ("lab-logs", "elasticsearch")]
)
async def test_source_connect_a_user_source_at_another_grafana(
    tmp_path, user_registry, name, flavor
):
    seen = []

    def factory(spec):
        seen.append(spec)
        return fake_factory(spec)

    mcp = build_mcp(make_service(tmp_path, factory=factory), "http://x")
    async with Client(mcp) as client:
        r = await client.call_tool(
            "source_connect", {"name": name, "grafana": "http://127.0.0.1:8088/grafana"}
        )
    assert not r.is_error, text(r)
    (spec,) = {s.url: s for s in seen}.values()
    assert spec.url.startswith("http://127.0.0.1:8088/grafana/api/datasources/proxy/uid/lab-")
    assert spec.flavor == flavor
