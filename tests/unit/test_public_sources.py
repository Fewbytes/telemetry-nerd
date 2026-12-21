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
from telemetry_nerd.sources.public import PUBLIC_SOURCES, load_public_sources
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
    "devopsdays",
    "devopsdays-logs",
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
        "elasticsearch",
    }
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


async def test_explicit_url_still_works_and_public_sources_tool_lists_registry(tmp_path):
    mcp = build_mcp(make_service(tmp_path), "http://x")
    async with Client(mcp) as client:
        r = await client.call_tool("source_connect", {"name": "mine", "url": "http://p:9090"})
        assert not r.is_error, text(r)
        listing = json.loads(text(await client.call_tool("public_sources", {})))
    assert {s["name"] for s in listing["sources"]} == EXPECTED
    one = next(s for s in listing["sources"] if s["name"] == "grafana-play")
    assert one["backend"] == "mimir" and one["max_range"] and one["suggested_use"]


def test_devopsdays_logs_is_elasticsearch_through_grafana():
    spec = PUBLIC_SOURCES["devopsdays-logs"].to_spec()
    assert spec.flavor == "elasticsearch"
    assert spec.grafana_proxy is True
    assert (spec.index_pattern, spec.time_field) == ("nerdshop-access-*", "@timestamp")
    assert spec.resolution_ms is None


def test_grafana_override_keeps_the_datasource_path():
    entry = PUBLIC_SOURCES["devopsdays"]
    assert entry.grafana_url == "https://tn-workshop.fewbytes.com/grafana"
    spec = entry.to_spec(grafana="http://127.0.0.1:8088/grafana/")
    assert spec.url == "http://127.0.0.1:8088/grafana/api/datasources/proxy/uid/nerdshop-vm"
    assert spec.flavor == "victoriametrics" and spec.resolution_ms == 15_000
    with pytest.raises(ValueError, match="not behind a Grafana"):
        PUBLIC_SOURCES["prometheus-demo"].to_spec(grafana="http://g")


@pytest.mark.parametrize(
    ("name", "flavor"), [("devopsdays", "victoriametrics"), ("devopsdays-logs", "elasticsearch")]
)
async def test_source_connect_devopsdays_at_a_local_grafana(tmp_path, name, flavor):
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
    assert spec.url.startswith("http://127.0.0.1:8088/grafana/api/datasources/proxy/uid/nerdshop-")
    assert spec.flavor == flavor
