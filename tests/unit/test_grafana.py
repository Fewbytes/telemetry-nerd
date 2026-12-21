"""Grafana front door: discover datasources from a Grafana URL and connect one through
its proxy, with the right backend/flavor detected from buildinfo.

Discovery fixtures recorded by scripts/record_grafana_fixtures.py (trimmed), replayed
with no network. detect_backend is pure and tested directly against the shapes
VERIFIED on the public-sources buildinfo fixtures (tests/fixtures/missing-data/*).
"""

import json

import httpx
import pytest
from mcp import Client
from mcp.types import TextContent

from telemetry_nerd.mcp.server import build_mcp
from telemetry_nerd.sources.base import SourceError, SourceUnavailable
from telemetry_nerd.sources.grafana import detect_backend, discover_datasources, probe_backend
from telemetry_nerd.sources.promql import PromQLSource
from telemetry_nerd.sources.replay import ReplayTransport
from tests.unit.fakes import make_service

FIXTURES = __import__("pathlib").Path(__file__).resolve().parent.parent / "fixtures" / "grafana"


def text(result) -> str:
    block = result.content[0]
    assert isinstance(block, TextContent)
    return block.text


# -- detect_backend: pure, against the shapes VERIFIED on public-sources fixtures --------


def test_detect_backend_from_buildinfo_shapes():
    # grafana-play and cern-openstack buildinfo (tests/fixtures/missing-data/mimir/*)
    data = {"application": "Grafana Mimir", "version": "r411-926f316c", "goVersion": "go1.26.7"}
    assert detect_backend(data) == ("mimir", "prometheus")
    # vm-playground and percona-pmm buildinfo (tests/fixtures/missing-data/victoriametrics/*):
    # no application field, and none of Prometheus/Thanos's revision/branch/goVersion
    assert detect_backend({"version": "2.24.0"}) == ("victoriametrics", "victoriametrics")
    assert detect_backend({"application": "VictoriaMetrics Cluster"}) == (
        "victoriametrics",
        "victoriametrics",
    )
    # prometheus-demo and wikimedia-thanos buildinfo (tests/fixtures/missing-data/*): same
    # shape, no application field; flavor is what matters for querying and is the same
    data = {
        "version": "3.13.0",
        "revision": "40af9c2c",
        "branch": "HEAD",
        "buildUser": "root@x",
        "buildDate": "20260701",
        "goVersion": "go1.26.4",
    }
    assert detect_backend(data) == ("prometheus", "prometheus")
    # an unrecognised application keeps the prometheus flavor
    assert detect_backend({"application": "Cortex"}) == ("mimir", "prometheus")
    backend, flavor = detect_backend({"application": "SomeFutureEngine"})
    assert backend == "somefutureengine" and flavor == "prometheus"


# -- discovery against recorded fixtures (no network) ------------------------------------


@pytest.fixture
def replay_client():
    clients = []

    def make(name: str) -> httpx.AsyncClient:
        client = httpx.AsyncClient(transport=ReplayTransport(FIXTURES / name))
        clients.append(client)
        return client

    yield make


async def test_discover_play_lists_mimir_and_marks_unsupported(replay_client):
    datasources = await discover_datasources(
        "https://play.grafana.org", client=replay_client("play")
    )
    by_name = {d.name: d for d in datasources}
    mimir = by_name["grafanacloud-play-prom"]
    assert mimir.uid == "grafanacloud-prom"
    assert mimir.type == "prometheus"
    assert mimir.backend_hint == "Mimir"
    assert mimir.supported is True
    assert mimir.proxy_url("https://play.grafana.org/") == (
        "https://play.grafana.org/api/datasources/proxy/uid/grafanacloud-prom"
    )

    plain_prom = by_name["grafanacloud-ml-metrics"]
    assert plain_prom.type == "prometheus" and plain_prom.backend_hint is None
    assert plain_prom.supported is True

    unsupported = by_name["AWS IoT SiteWise"]
    assert unsupported.supported is False
    desc = unsupported.describe()
    assert desc["supported"] is False and "not Prometheus" in desc["reason"]

    backend, flavor = await probe_backend(
        "https://play.grafana.org/api/datasources/proxy/uid/grafanacloud-prom",
        client=replay_client("play"),
    )
    assert (backend, flavor) == ("mimir", "prometheus")


async def test_discover_wikimedia_lists_thanos_hint(replay_client):
    datasources = await discover_datasources(
        "https://grafana.wikimedia.org", client=replay_client("wikimedia")
    )
    by_name = {d.name: d for d in datasources}
    thanos = by_name["thanos"]
    assert thanos.uid == "000000026"
    assert thanos.backend_hint == "Thanos"
    assert thanos.supported is True
    grafana_builtin = by_name["-- Grafana --"]
    assert grafana_builtin.supported is False  # type "datasource", not "prometheus"


async def test_unreachable_grafana_raises_and_unreachable_buildinfo_falls_back():
    client = httpx.AsyncClient(transport=httpx.MockTransport(lambda r: httpx.Response(404)))
    with pytest.raises(SourceError):
        await discover_datasources("https://nope.example", client=client)
    backend, flavor = await probe_backend("https://x/api/datasources/proxy/uid/u", client=client)
    assert (backend, flavor) == ("prometheus", "prometheus")
    denied = httpx.AsyncClient(transport=httpx.MockTransport(lambda r: httpx.Response(403)))
    with pytest.raises(SourceError, match="HTTP 403") as e:
        await discover_datasources("https://g.example", client=denied)
    assert "auth_env" in (e.value.hint or "")

    def refuse(request):
        raise httpx.ConnectError("connection refused", request=request)

    down = httpx.AsyncClient(transport=httpx.MockTransport(refuse))
    with pytest.raises(SourceUnavailable, match="cannot reach"):
        await discover_datasources("https://g.example", client=down)


# -- MCP tools: source_discover_grafana, source_connect(grafana=, uid=) -------------------


async def test_source_discover_grafana_tool(tmp_path, replay_client, monkeypatch):
    svc = make_service(tmp_path)
    mcp = build_mcp(svc, "http://x")
    client = replay_client("play")

    async def fake_discover(url, auth=None, **kw):
        return await discover_datasources(url, auth, client=client)

    monkeypatch.setattr("telemetry_nerd.mcp.server.discover_datasources", fake_discover)
    async with Client(mcp) as mcp_client:
        r = await mcp_client.call_tool(
            "source_discover_grafana", {"url": "https://play.grafana.org"}
        )
    assert not r.is_error, text(r)
    out = json.loads(text(r))
    assert out["grafana_url"] == "https://play.grafana.org"
    names = {d["name"] for d in out["datasources"]}
    assert "grafanacloud-play-prom" in names and "AWS IoT SiteWise" in names


def _offline_mimir_factory(spec):
    """A real PromQLSource over a mock buildinfo+query server (no network)."""

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/status/buildinfo"):
            return httpx.Response(
                200, json={"status": "success", "data": {"application": "Grafana Mimir"}}
            )
        return httpx.Response(200, json={"status": "success", "data": {"version": "x"}})

    client = httpx.AsyncClient(transport=httpx.MockTransport(handler))
    return PromQLSource.from_spec(spec, client=client)


async def test_source_connect_grafana_uid_detects_flavor_and_builds_proxy_url(
    tmp_path, monkeypatch
):
    from telemetry_nerd.sources.grafana import GrafanaDatasource

    svc = make_service(tmp_path, factory=_offline_mimir_factory)
    mcp = build_mcp(svc, "http://x")

    async def fake_probe_backend(proxy_url, auth=None, **kw):
        assert proxy_url == "https://play.grafana.org/api/datasources/proxy/uid/grafanacloud-prom"
        return "mimir", "prometheus"

    async def fake_discover(url, auth=None, **kw):  # no network: the listing a Grafana returns
        return [GrafanaDatasource(uid="grafanacloud-prom", name="play", type="prometheus")]

    monkeypatch.setattr("telemetry_nerd.mcp.server.discover_datasources", fake_discover)
    monkeypatch.setattr("telemetry_nerd.mcp.server.probe_backend", fake_probe_backend)
    async with Client(mcp) as client:
        r = await client.call_tool(
            "source_connect",
            {
                "name": "play-mimir",
                "grafana": "https://play.grafana.org",
                "uid": "grafanacloud-prom",
            },
        )
    assert not r.is_error, text(r)
    out = json.loads(text(r))
    assert out["backend"] == "mimir"
    assert (
        out["source"]["url"]
        == "https://play.grafana.org/api/datasources/proxy/uid/grafanacloud-prom"
    )
    assert out["source"]["flavor"] == "prometheus"
    assert out["status"]["reachable"] is True
    assert "play-mimir" in svc.sources


def _offline_vm_factory(spec):
    def handler(request: httpx.Request) -> httpx.Response:
        return httpx.Response(200, json={"status": "success", "data": {"version": "x"}})

    client = httpx.AsyncClient(transport=httpx.MockTransport(handler))
    return PromQLSource.from_spec(spec, client=client)


def _offline_es_factory(spec):
    """A real ElasticsearchSource over a mock root+field_caps server (probe() only)."""
    from telemetry_nerd.sources.elasticsearch import ElasticsearchSource

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/_field_caps"):
            return httpx.Response(
                200,
                json={
                    "indices": ["access-logs-1"],
                    "fields": {spec.time_field: {"date": {"aggregatable": True}}},
                },
            )
        return httpx.Response(200, json={"version": {"number": "8.11.0"}})

    client = httpx.AsyncClient(transport=httpx.MockTransport(handler))
    return ElasticsearchSource.from_spec(spec, client=client)


async def test_source_connect_grafana_uid_detects_elasticsearch(tmp_path, monkeypatch):
    from telemetry_nerd.sources.grafana import GrafanaDatasource

    svc = make_service(tmp_path, factory=_offline_es_factory)
    mcp = build_mcp(svc, "http://x")

    async def fake_discover(url, auth=None, **kw):
        return [
            GrafanaDatasource(
                uid="esuid",
                name="cern-es",
                type="elasticsearch",
                index_pattern="access-logs-*",
                time_field="@timestamp",
            )
        ]

    monkeypatch.setattr("telemetry_nerd.mcp.server.discover_datasources", fake_discover)

    async def fail_probe_backend(*a, **kw):
        raise AssertionError("probe_backend must not be called for an ES datasource")

    monkeypatch.setattr("telemetry_nerd.mcp.server.probe_backend", fail_probe_backend)
    async with Client(mcp) as client:
        r = await client.call_tool(
            "source_connect",
            {"name": "cern-es", "grafana": "https://monit-grafana-open.cern.ch", "uid": "esuid"},
        )
    assert not r.is_error, text(r)
    out = json.loads(text(r))
    assert out["backend"] == "elasticsearch"
    assert out["source"]["flavor"] == "elasticsearch"
    assert out["source"]["index_pattern"] == "access-logs-*"
    assert out["source"]["time_field"] == "@timestamp"
    assert out["status"]["reachable"] is True
    assert "cern-es" in svc.sources


async def test_source_connect_grafana_refusals_are_tool_errors(tmp_path, monkeypatch):
    from telemetry_nerd.sources.grafana import GrafanaDatasource

    svc = make_service(tmp_path)
    mcp = build_mcp(svc, "http://x")

    async def fake_discover(url, auth=None, **kw):
        return [GrafanaDatasource(uid="esuid", name="cern-es", type="elasticsearch")]

    monkeypatch.setattr("telemetry_nerd.mcp.server.discover_datasources", fake_discover)
    async with Client(mcp) as client:
        r = await client.call_tool(
            "source_connect",
            {"name": "cern-es", "grafana": "https://g.example", "uid": "esuid"},
        )
        assert r.is_error and "database/timeField" in text(r)  # ES without jsonData
        r = await client.call_tool("source_connect", {"name": "x", "grafana": "https://g.example"})
        assert r.is_error and "uid" in text(r)
        r = await client.call_tool(
            "source_connect",
            {"name": "x", "grafana": "https://g.example", "uid": "u", "url": "http://p:9090"},
        )
        assert r.is_error and "not both" in text(r)


async def test_source_connect_grafana_discovery_failure_falls_back_to_prometheus_path(
    tmp_path, monkeypatch
):
    svc = make_service(tmp_path, factory=_offline_vm_factory)
    mcp = build_mcp(svc, "http://x")

    async def fake_discover(url, auth=None, **kw):
        raise SourceError("listing denied")

    async def fake_probe_backend(proxy_url, auth=None, **kw):
        return "victoriametrics", "victoriametrics"

    monkeypatch.setattr("telemetry_nerd.mcp.server.discover_datasources", fake_discover)
    monkeypatch.setattr("telemetry_nerd.mcp.server.probe_backend", fake_probe_backend)
    async with Client(mcp) as client:
        r = await client.call_tool(
            "source_connect",
            {"name": "vm1", "grafana": "https://g.example", "uid": "vmuid"},
        )
    assert not r.is_error, text(r)
    out = json.loads(text(r))
    assert out["backend"] == "victoriametrics"
    assert out["source"]["flavor"] == "victoriametrics"


def test_datasource_support_and_elasticsearch_jsondata():
    from telemetry_nerd.sources.grafana import UNSUPPORTED_HINT, GrafanaDatasource, _entry

    assert GrafanaDatasource(uid="u", name="es", type="elasticsearch").supported is True
    opensearch = GrafanaDatasource(uid="u2", name="os", type="grafana-opensearch-datasource")
    assert opensearch.supported is True
    loki = GrafanaDatasource(uid="u", name="loki", type="loki")
    assert loki.supported is False
    assert "not Prometheus" in UNSUPPORTED_HINT
    assert "not Elasticsearch/OpenSearch" in UNSUPPORTED_HINT
    desc = loki.describe()
    assert desc["supported"] is False and "not Prometheus" in desc["reason"]
    ds = _entry(
        "u1",
        "es",
        {
            "type": "elasticsearch",
            "jsonData": {"database": "access-logs-*", "timeField": "@timestamp"},
        },
    )
    assert ds is not None
    assert (ds.index_pattern, ds.time_field) == ("access-logs-*", "@timestamp")
    assert _entry(None, "-- Mixed --", {"type": "datasource"}) is None  # built-in pseudo-entry


async def test_discovery_and_probe_use_oauth_headers_when_given():
    captured = []

    def fake(request: httpx.Request) -> httpx.Response:
        captured.append(request.headers.get("Authorization"))
        if request.url.path.endswith("buildinfo"):
            return httpx.Response(200, json={"data": {"version": "2.1.0"}})
        return httpx.Response(200, json=[])

    client = httpx.AsyncClient(transport=httpx.MockTransport(fake))
    oauth = {"Authorization": "Bearer AT0"}
    await discover_datasources(
        "https://grafana.example.com", auth=None, oauth_headers=oauth, client=client
    )
    await probe_backend(
        "https://grafana.example.com/proxy", auth=None, oauth_headers=oauth, client=client
    )
    assert captured == ["Bearer AT0", "Bearer AT0"]
